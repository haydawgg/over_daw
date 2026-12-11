use std::sync::atomic::AtomicBool;

use daw_core::{MidiControlKind, PPQ, clamp_bpm, snap_tick};

use crate::fft::fft_magnitudes;

use super::{AudioBuffer, Result, StemKind, check_cancelled, msg};

#[cfg(feature = "onnx")]
use crate::audio_to_midi::stems::ensure_model;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TranscribedNote {
    pub pitch: u8,
    pub velocity: u8,
    pub start_secs: f64,
    pub end_secs: f64,
    pub pitch_bend: Option<i16>,
}

impl TranscribedNote {
    #[must_use]
    pub fn duration_secs(self) -> f64 {
        (self.end_secs - self.start_secs).max(0.0)
    }
}

#[derive(Debug, Clone, Default)]
pub struct MelodicOutput {
    pub notes: Vec<TranscribedNote>,
    pub control_events: Vec<(f64, MidiControlKind, i16)>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TranscriptionConfig {
    pub onset_threshold: f32,
    pub frame_threshold: f32,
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

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DecodeOptions {
    pub min_pitch: u8,
    pub max_pitch: u8,
    pub monophonic: bool,
    pub suppress_harmonics: bool,
    pub extract_pitch_bend: bool,
    pub min_rearticulate_secs: f64,
}

impl Default for DecodeOptions {
    fn default() -> Self {
        Self {
            min_pitch: 21,
            max_pitch: 108,
            monophonic: false,
            suppress_harmonics: true,
            extract_pitch_bend: false,
            min_rearticulate_secs: 0.055,
        }
    }
}

impl DecodeOptions {
    #[must_use]
    pub const fn for_stem(kind: StemKind) -> Self {
        match kind {
            StemKind::Bass => Self {
                min_pitch: 24,
                max_pitch: 62,
                monophonic: true,
                suppress_harmonics: true,
                extract_pitch_bend: true,
                min_rearticulate_secs: 0.05,
            },
            StemKind::Vocals => Self {
                min_pitch: 43,
                max_pitch: 88,
                monophonic: true,
                suppress_harmonics: true,
                extract_pitch_bend: true,
                min_rearticulate_secs: 0.06,
            },
            StemKind::Guitar => Self {
                min_pitch: 40,
                max_pitch: 88,
                monophonic: false,
                suppress_harmonics: true,
                extract_pitch_bend: true,
                min_rearticulate_secs: 0.05,
            },
            StemKind::Piano => Self {
                min_pitch: 21,
                max_pitch: 108,
                monophonic: false,
                suppress_harmonics: true,
                extract_pitch_bend: false,
                min_rearticulate_secs: 0.045,
            },
            StemKind::Other | StemKind::Drums => Self {
                min_pitch: 33,
                max_pitch: 103,
                monophonic: false,
                suppress_harmonics: true,
                extract_pitch_bend: false,
                min_rearticulate_secs: 0.055,
            },
        }
    }
}

#[must_use]
pub fn seconds_to_tick(secs: f64, bpm: f64) -> u64 {
    if !secs.is_finite() || secs <= 0.0 {
        return 0;
    }
    (secs * clamp_bpm(bpm) * f64::from(PPQ) / 60.0).round() as u64
}

const QUANTIZE_STEP_TICKS: u64 = 240;

#[must_use]
pub fn notes_to_midi_notes(
    notes: &[TranscribedNote],
    bpm: f64,
    quantize: bool,
) -> Vec<(u8, u8, u64, u64)> {
    notes_to_midi_notes_with_tempo(notes, &daw_core::TempoMap::constant(bpm), quantize)
}

#[must_use]
pub fn notes_to_midi_notes_with_tempo(
    notes: &[TranscribedNote],
    tempo: &daw_core::TempoMap,
    quantize: bool,
) -> Vec<(u8, u8, u64, u64)> {
    notes_to_midi_notes_aligned(notes, tempo, 0.0, if quantize { 1.0 } else { 0.0 })
}

#[must_use]
pub fn notes_to_midi_notes_aligned(
    notes: &[TranscribedNote],
    tempo: &daw_core::TempoMap,
    beat_phase_secs: f64,
    quantize_strength: f32,
) -> Vec<(u8, u8, u64, u64)> {
    let shift = if beat_phase_secs.is_finite() && beat_phase_secs > 0.0 {
        beat_phase_secs
    } else {
        0.0
    };
    let strength = if quantize_strength.is_finite() {
        quantize_strength.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let mut out: Vec<(u8, u8, u64, u64)> = Vec::with_capacity(notes.len());
    for note in notes {
        let raw_start = (note.start_secs - shift).max(0.0);
        let raw_end = (note.end_secs - shift).max(raw_start);
        let orig_start = tempo.seconds_to_tick(raw_start);
        let orig_end = tempo.seconds_to_tick(raw_end);
        let orig_dur = orig_end.saturating_sub(orig_start).max(60);

        let start = if strength > 0.0 {
            let snapped = snap_tick(orig_start, QUANTIZE_STEP_TICKS);
            let blended =
                orig_start as f64 + (snapped as f64 - orig_start as f64) * f64::from(strength);
            blended.round().max(0.0) as u64
        } else {
            orig_start
        };
        let dur = if strength >= 0.99 {
            snap_tick(orig_dur, QUANTIZE_STEP_TICKS / 2).max(120)
        } else {
            orig_dur
        };
        out.push((
            note.pitch.min(127),
            note.velocity.clamp(1, 127),
            start,
            dur.max(1),
        ));
    }
    out.sort_by_key(|&(pitch, _, start, _)| (start, pitch));
    out
}

/// Estimates BPM using pairwise onset-interval histogram voting (much more robust than
/// adjacent deltas when 16th-note hats or syncopation are present).
#[must_use]
pub fn estimate_bpm(onsets_secs: &[f64]) -> Option<f64> {
    let mut onsets: Vec<f64> = onsets_secs
        .iter()
        .copied()
        .filter(|secs| secs.is_finite() && *secs >= 0.0)
        .collect();
    onsets.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    onsets.dedup_by(|later, earlier| (*later - *earlier).abs() < 0.03);
    if onsets.len() < 3 {
        return None;
    }

    // 1-BPM bins across 60..=180 BPM.
    let mut hist = [0.0_f64; 121];
    for i in 0..onsets.len() {
        for &later in onsets.iter().skip(i + 1).take(12) {
            let dt = later - onsets[i];
            if dt > 2.5 {
                break;
            }
            if dt < 0.22 {
                continue;
            }
            let mut bpm = 60.0 / dt;
            while bpm > 180.0 {
                bpm *= 0.5;
            }
            while bpm < 60.0 {
                bpm *= 2.0;
            }
            let bin = (bpm.round() as usize).clamp(60, 180) - 60;
            // Gentle perceptual prior centered near 118 BPM.
            let prior = (-0.5 * ((bpm / 118.0).log2() / 0.65).powi(2)).exp();
            hist[bin] += prior;
            if bin > 0 {
                hist[bin - 1] += prior * 0.45;
            }
            if bin + 1 < hist.len() {
                hist[bin + 1] += prior * 0.45;
            }
        }
    }

    let (best_bin, &best_score) = hist
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal))?;
    if best_score <= 0.0 {
        return None;
    }
    Some(clamp_bpm((best_bin + 60) as f64))
}

/// Estimates `(bpm, beat_phase_secs)` directly from a rhythmic audio buffer (e.g. Drums + Bass)
/// using onset-strength autocorrelation + beat-grid phase correlation.
#[must_use]
pub fn estimate_tempo_and_phase(audio: &AudioBuffer) -> Option<(f64, f64)> {
    let sr = audio.sample_rate;
    let mono = audio.mono();
    if sr == 0 || mono.len() < sr as usize * 2 {
        return None;
    }
    const ENV_HZ: usize = 100;
    let hop = (sr as usize / ENV_HZ).max(1);
    let n_frames = mono.len() / hop;
    if n_frames < ENV_HZ * 2 {
        return None;
    }

    // Half-wave rectified log-energy onset envelope.
    let mut log_energy = Vec::with_capacity(n_frames);
    for frame in 0..n_frames {
        let slice = &mono[frame * hop..(frame + 1) * hop];
        let e = slice.iter().map(|s| s * s).sum::<f32>() / slice.len() as f32;
        log_energy.push((1.0 + 1_000.0 * e).ln());
    }
    let mut flux = vec![0.0_f64; n_frames];
    let mut mean_flux = 0.0_f64;
    for i in 1..n_frames {
        let diff = f64::from((log_energy[i] - log_energy[i - 1]).max(0.0));
        flux[i] = diff;
        mean_flux += diff;
    }
    mean_flux /= n_frames as f64;
    if mean_flux <= 1e-6 {
        return None;
    }
    for v in &mut flux {
        *v = (*v - mean_flux * 0.5).max(0.0);
    }

    // Autocorrelate over lags covering 60..=180 BPM (33..=100 frames at 100 Hz).
    let min_lag = (ENV_HZ * 60 / 180).max(1);
    let max_lag = (ENV_HZ * 60 / 60).min(n_frames / 2);
    if min_lag >= max_lag {
        return None;
    }

    let mut best_lag = min_lag;
    let mut best_score = 0.0_f64;
    for lag in min_lag..=max_lag {
        let mut corr = 0.0_f64;
        for i in lag..n_frames {
            corr += flux[i] * flux[i - lag];
        }
        // Reinforce 2x (half-bar) and 4x (bar) periodicity.
        let mut harmonic_corr = corr;
        if lag * 2 < n_frames {
            let mut c2 = 0.0_f64;
            for i in (lag * 2)..n_frames {
                c2 += flux[i] * flux[i - lag * 2];
            }
            harmonic_corr += 0.5 * c2;
        }
        let bpm = 60.0 * ENV_HZ as f64 / lag as f64;
        let prior = (-0.5 * ((bpm / 118.0).log2() / 0.60).powi(2)).exp();
        let score = harmonic_corr * prior;
        if score > best_score {
            best_score = score;
            best_lag = lag;
        }
    }
    if best_score <= 0.0 {
        return None;
    }

    // Refine BPM to 0.5 BPM resolution via parabolic interpolation around `best_lag`.
    let refined_lag = if best_lag > min_lag && best_lag < max_lag {
        let eval = |l: usize| -> f64 { (l..n_frames).map(|i| flux[i] * flux[i - l]).sum() };
        let (a, b, c) = (eval(best_lag - 1), eval(best_lag), eval(best_lag + 1));
        let denom = a - 2.0 * b + c;
        let offset = if denom.abs() > 1e-9 {
            (0.5 * (a - c) / denom).clamp(-0.5, 0.5)
        } else {
            0.0
        };
        best_lag as f64 + offset
    } else {
        best_lag as f64
    };
    let bpm = clamp_bpm(((60.0 * ENV_HZ as f64 / refined_lag) * 2.0).round() * 0.5);
    let period_frames = 60.0 * ENV_HZ as f64 / bpm;

    // Find the beat-grid phase maximizing onset alignment.
    let phase_steps = (period_frames.round() as usize).max(1);
    let mut best_phase = 0_usize;
    let mut best_phase_score = -1.0_f64;
    for phase in 0..phase_steps {
        let mut score = 0.0_f64;
        let mut t = phase as f64;
        while (t.round() as usize) < n_frames {
            let idx = t.round() as usize;
            let lo = idx.saturating_sub(1);
            let hi = (idx + 1).min(n_frames - 1);
            let peak = flux[lo..=hi].iter().copied().fold(0.0_f64, f64::max);
            score += peak;
            t += period_frames;
        }
        if score > best_phase_score {
            best_phase_score = score;
            best_phase = phase;
        }
    }
    let beat_phase_secs = (best_phase as f64 / ENV_HZ as f64).min(60.0 / bpm);
    Some((bpm, beat_phase_secs))
}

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
    activations_to_notes_with_options(
        note_frames,
        onset_frames,
        n_frames,
        pitches_per_frame,
        frame_secs,
        midi_offset,
        config,
        &DecodeOptions::default(),
    )
}

#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn activations_to_notes_with_options(
    note_frames: &[f32],
    onset_frames: &[f32],
    n_frames: usize,
    pitches_per_frame: usize,
    frame_secs: f64,
    midi_offset: u8,
    config: &TranscriptionConfig,
    opts: &DecodeOptions,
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
    let is_onset_peak = |frame: usize, pitch: usize| -> (bool, f32) {
        if onset_frames.is_empty() {
            let cur = at(note_frames, frame, pitch);
            let prev = if frame > 0 {
                at(note_frames, frame - 1, pitch)
            } else {
                0.0
            };
            return (cur >= config.onset_threshold && cur > prev + 0.08, cur);
        }
        let cur = at(onset_frames, frame, pitch);
        if cur < config.onset_threshold {
            return (false, cur);
        }
        let prev = if frame > 0 {
            at(onset_frames, frame - 1, pitch)
        } else {
            0.0
        };
        let next = if frame + 1 < n_frames {
            at(onset_frames, frame + 1, pitch)
        } else {
            0.0
        };
        (cur >= prev && cur > next, cur)
    };

    let min_reart_frames = ((opts.min_rearticulate_secs / frame_secs).round() as usize).max(2);
    let mut notes = Vec::new();
    for pitch_index in 0..pitches_per_frame {
        let pitch = pitch_for(midi_offset, pitch_index);
        if pitch < opts.min_pitch || pitch > opts.max_pitch {
            continue;
        }
        let mut active: Option<(usize, f32)> = None;
        for frame in 0..n_frames {
            let note_act = at(note_frames, frame, pitch_index);
            let (onset_peak, onset_act) = is_onset_peak(frame, pitch_index);
            match active {
                None => {
                    let strong_onset = onset_peak && note_act >= config.frame_threshold;
                    let certain = note_act >= 0.92 && onset_act >= config.onset_threshold * 0.55;
                    if strong_onset || certain {
                        active = Some((frame, note_act.max(onset_act)));
                    }
                }
                Some((start, peak)) => {
                    let peak = peak.max(note_act);
                    if note_act < config.frame_threshold * 0.8 {
                        push_note(&mut notes, pitch, start, frame, frame_secs, peak, &config);
                        active = None;
                        if onset_peak && note_act >= config.frame_threshold {
                            active = Some((frame, note_act.max(onset_act)));
                        }
                    } else if onset_peak && frame.saturating_sub(start) >= min_reart_frames {
                        // Fresh onset peak while pitch is still active: re-articulate repeated note.
                        push_note(&mut notes, pitch, start, frame, frame_secs, peak, &config);
                        active = Some((frame, note_act.max(onset_act)));
                    } else {
                        active = Some((start, peak));
                    }
                }
            }
        }
        if let Some((start, peak)) = active {
            push_note(
                &mut notes, pitch, start, n_frames, frame_secs, peak, &config,
            );
        }
    }

    notes.sort_by(|a, b| {
        a.start_secs
            .partial_cmp(&b.start_secs)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.pitch.cmp(&b.pitch))
    });

    if opts.suppress_harmonics {
        notes = prune_harmonic_ghosts(notes);
    }
    if opts.monophonic {
        notes = enforce_monophonic(notes, config.min_note_secs);
    }
    notes
}

fn prune_harmonic_ghosts(notes: Vec<TranscribedNote>) -> Vec<TranscribedNote> {
    const HARMONICS: [i16; 4] = [12, 19, 24, 28];
    let mut keep = vec![true; notes.len()];
    for (i, candidate) in notes.iter().enumerate() {
        for (j, other) in notes.iter().enumerate() {
            if i == j || !keep[j] {
                continue;
            }
            if (candidate.start_secs - other.start_secs).abs() > 0.04 {
                continue;
            }
            let interval = i16::from(candidate.pitch) - i16::from(other.pitch);
            if HARMONICS.contains(&interval)
                && f32::from(candidate.velocity) < f32::from(other.velocity) * 0.72
                && candidate.end_secs <= other.end_secs + 0.08
            {
                keep[i] = false;
                break;
            }
        }
    }
    notes
        .into_iter()
        .zip(keep)
        .filter_map(|(note, k)| k.then_some(note))
        .collect()
}

fn enforce_monophonic(mut notes: Vec<TranscribedNote>, min_note_secs: f64) -> Vec<TranscribedNote> {
    if notes.len() <= 1 {
        return notes;
    }
    // Prefer louder note when multiple pitches trigger at nearly the same instant.
    notes.sort_by(|a, b| {
        a.start_secs
            .partial_cmp(&b.start_secs)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(b.velocity.cmp(&a.velocity))
    });
    let mut out: Vec<TranscribedNote> = Vec::with_capacity(notes.len());
    for note in notes {
        if let Some(prev) = out.last_mut() {
            if (note.start_secs - prev.start_secs).abs() < 0.03 {
                // Simultaneous note: keep the stronger one (already sorted first).
                continue;
            }
            if prev.end_secs > note.start_secs {
                prev.end_secs = note.start_secs;
                if prev.duration_secs() < min_note_secs * 0.5 {
                    if note.velocity >= prev.velocity {
                        *prev = note;
                    }
                    continue;
                }
            }
        }
        out.push(note);
    }
    out
}

/// Splits a dense `"Other"` melodic stem into `(pad_notes, lead_notes)` when it clearly contains
/// both sustained lower chords and an active upper melody.
#[must_use]
pub fn split_other_layers(
    notes: &[TranscribedNote],
) -> Option<(Vec<TranscribedNote>, Vec<TranscribedNote>)> {
    if notes.len() < 16 {
        return None;
    }
    let mut pitches: Vec<u8> = notes.iter().map(|n| n.pitch).collect();
    pitches.sort_unstable();
    let p25 = pitches[pitches.len() / 4];
    let p75 = pitches[pitches.len() * 3 / 4];
    if p75.saturating_sub(p25) < 10 {
        return None;
    }
    let split_pitch = pitches[pitches.len() * 3 / 5];
    let mut pads = Vec::new();
    let mut lead = Vec::new();
    for &note in notes {
        if note.pitch >= split_pitch && note.duration_secs() < 0.75 {
            lead.push(note);
        } else {
            pads.push(note);
        }
    }
    if pads.len() >= 6 && lead.len() >= 6 {
        Some((pads, lead))
    } else {
        None
    }
}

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

    fn transcribe_stem_melodic(
        &self,
        kind: StemKind,
        audio: &AudioBuffer,
        config: &TranscriptionConfig,
        cancel: &AtomicBool,
        progress: &dyn Fn(f32),
    ) -> Result<MelodicOutput> {
        let _ = kind;
        let notes = self.transcribe_melodic(audio, config, cancel, progress)?;
        Ok(MelodicOutput {
            notes,
            control_events: Vec::new(),
        })
    }
}

pub fn transcribe_stem(
    kind: StemKind,
    audio: &AudioBuffer,
    melodic: &dyn MelodicTranscriber,
    config: &TranscriptionConfig,
    cancel: &AtomicBool,
    progress: &dyn Fn(f32),
) -> Result<Vec<TranscribedNote>> {
    Ok(transcribe_stem_detailed(kind, audio, melodic, config, cancel, progress)?.notes)
}

pub fn transcribe_stem_detailed(
    kind: StemKind,
    audio: &AudioBuffer,
    melodic: &dyn MelodicTranscriber,
    config: &TranscriptionConfig,
    cancel: &AtomicBool,
    progress: &dyn Fn(f32),
) -> Result<MelodicOutput> {
    match kind {
        StemKind::Drums => Ok(MelodicOutput {
            notes: transcribe_drums_auto(audio, config, cancel, progress)?,
            control_events: Vec::new(),
        }),
        _ => melodic.transcribe_stem_melodic(kind, audio, config, cancel, progress),
    }
}

pub struct SpectralMelodicTranscriber;

const FFT_SIZE_LOW: usize = 16_384;
const FFT_SIZE_HIGH: usize = 4_096;
const FFT_HOP: usize = 512;
const LOWEST_PITCH: u8 = 21;
const PITCH_COUNT: usize = 88;
const LOW_HIGH_SPLIT_MIDI: u8 = 57;

impl SpectralMelodicTranscriber {
    fn run_with_options(
        audio: &AudioBuffer,
        config: &TranscriptionConfig,
        opts: &DecodeOptions,
        cancel: &AtomicBool,
        progress: &dyn Fn(f32),
    ) -> Result<MelodicOutput> {
        let mono = audio.mono();
        if audio.sample_rate == 0 || mono.is_empty() {
            return Err(msg("cannot transcribe empty audio"));
        }
        let frame_secs = FFT_HOP as f64 / f64::from(audio.sample_rate);
        let n_frames = mono.len().div_ceil(FFT_HOP);
        let mut note_frames = vec![0.0_f32; n_frames * PITCH_COUNT];
        let mut onset_frames = vec![0.0_f32; n_frames * PITCH_COUNT];

        let hann = |n: usize| -> Vec<f32> {
            (0..n)
                .map(|i| {
                    let phase = 2.0 * std::f32::consts::PI * i as f32 / (n - 1) as f32;
                    0.5 - 0.5 * phase.cos()
                })
                .collect()
        };
        let win_low = hann(FFT_SIZE_LOW);
        let win_high = hann(FFT_SIZE_HIGH);
        let mut buf_low = vec![0.0_f32; FFT_SIZE_LOW];
        let mut buf_high = vec![0.0_f32; FFT_SIZE_HIGH];
        let mut spec_low = vec![0.0_f32; FFT_SIZE_LOW / 2];
        let mut spec_high = vec![0.0_f32; FFT_SIZE_HIGH / 2];

        let mut raw: Vec<Vec<f32>> = Vec::with_capacity(n_frames);
        let mut frame_peaks: Vec<f32> = Vec::with_capacity(n_frames);
        let mut last_progress = -1.0_f32;

        for frame in 0..n_frames {
            check_cancelled(cancel)?;
            let center = frame * FFT_HOP;

            // Update high-resolution bass spectrum every 2nd hop (46 ms at 22.05 kHz).
            if frame.is_multiple_of(2) {
                let half = FFT_SIZE_LOW / 2;
                for (i, slot) in buf_low.iter_mut().enumerate() {
                    let idx = center.saturating_add(i).checked_sub(half);
                    let sample = idx.and_then(|j| mono.get(j).copied()).unwrap_or(0.0);
                    *slot = sample * win_low[i];
                }
                fft_magnitudes(&buf_low, &mut spec_low);
            }

            let half_hi = FFT_SIZE_HIGH / 2;
            let mut rms = 0.0_f32;
            for (i, slot) in buf_high.iter_mut().enumerate() {
                let idx = center.saturating_add(i).checked_sub(half_hi);
                let sample = idx.and_then(|j| mono.get(j).copied()).unwrap_or(0.0);
                *slot = sample * win_high[i];
                rms += sample * sample;
            }
            rms = (rms / FFT_SIZE_HIGH as f32).sqrt();
            fft_magnitudes(&buf_high, &mut spec_high);

            let mut activation = vec![0.0_f32; PITCH_COUNT];
            let mut local_peak = 0.0_f32;
            if rms > 1e-5 {
                let sr = audio.sample_rate as f32;
                for (pitch_index, slot) in activation.iter_mut().enumerate() {
                    let pitch = LOWEST_PITCH + pitch_index as u8;
                    if pitch < opts.min_pitch || pitch > opts.max_pitch {
                        continue;
                    }
                    let freq = 440.0 * 2.0_f32.powf((f32::from(pitch) - 69.0) / 12.0);
                    let (spec, fft_size, scale_norm) = if pitch <= LOW_HIGH_SPLIT_MIDI {
                        (&spec_low, FFT_SIZE_LOW, 0.25_f32)
                    } else {
                        (&spec_high, FFT_SIZE_HIGH, 1.0_f32)
                    };
                    let bin = freq * fft_size as f32 / sr;
                    let lo = (bin * 0.985).floor() as usize;
                    let hi = ((bin * 1.015).ceil() as usize).min(fft_size / 2 - 1);
                    let magnitude = (lo..=hi).fold(0.0_f32, |acc, b| acc.max(spec[b])) * scale_norm;
                    *slot = magnitude;
                    local_peak = local_peak.max(magnitude);
                }
            }
            frame_peaks.push(local_peak);
            raw.push(activation);

            let value = frame as f32 / n_frames.max(1) as f32 * 0.75;
            if last_progress < 0.0 || value - last_progress >= 0.01 {
                progress(value);
                last_progress = value;
            }
        }

        let global_peak = frame_peaks.iter().copied().fold(0.0_f32, f32::max);
        if global_peak <= 0.0 {
            return Ok(MelodicOutput::default());
        }

        // Local sliding-window normalization (prevents loud choruses from silencing verses)
        // plus iterative multi-harmonic template cancellation (+12, +19, +24, +28).
        let norm_radius = ((1.5 / frame_secs).round() as usize).max(4);
        let floor_peak = global_peak * 0.14;
        let mut prev_activation = vec![0.0_f32; PITCH_COUNT];

        for (frame, activation) in raw.iter_mut().enumerate() {
            let lo = frame.saturating_sub(norm_radius);
            let hi = (frame + norm_radius + 1).min(n_frames);
            let local_max = frame_peaks[lo..hi]
                .iter()
                .copied()
                .fold(floor_peak, f32::max);
            let scale = 1.0 / local_max;
            for value in activation.iter_mut() {
                *value = (*value * scale).clamp(0.0, 1.0);
            }
            // Cancel harmonic overtones from low to high fundamentals.
            for base in 0..PITCH_COUNT {
                let fund = activation[base];
                if fund < 0.18 {
                    continue;
                }
                for &(interval, atten) in
                    &[(12_usize, 0.55_f32), (19, 0.35), (24, 0.30), (28, 0.22)]
                {
                    if let Some(harm) = activation.get_mut(base + interval) {
                        *harm = (*harm - fund * atten).max(0.0);
                    }
                }
            }
            for (pitch_index, &value) in activation.iter().enumerate() {
                note_frames[frame * PITCH_COUNT + pitch_index] = value;
                let rise = (value - prev_activation[pitch_index]).max(0.0);
                onset_frames[frame * PITCH_COUNT + pitch_index] = (rise * 2.8).clamp(0.0, 1.0);
                prev_activation[pitch_index] = value;
            }
        }

        progress(1.0);
        Ok(MelodicOutput {
            notes: activations_to_notes_with_options(
                &note_frames,
                &onset_frames,
                n_frames,
                PITCH_COUNT,
                frame_secs,
                LOWEST_PITCH,
                config,
                opts,
            ),
            control_events: Vec::new(),
        })
    }
}

impl MelodicTranscriber for SpectralMelodicTranscriber {
    fn label(&self) -> &'static str {
        "Built-in multi-res spectral transcription"
    }

    fn transcribe_melodic(
        &self,
        audio: &AudioBuffer,
        config: &TranscriptionConfig,
        cancel: &AtomicBool,
        progress: &dyn Fn(f32),
    ) -> Result<Vec<TranscribedNote>> {
        Ok(
            Self::run_with_options(audio, config, &DecodeOptions::default(), cancel, progress)?
                .notes,
        )
    }

    fn transcribe_stem_melodic(
        &self,
        kind: StemKind,
        audio: &AudioBuffer,
        config: &TranscriptionConfig,
        cancel: &AtomicBool,
        progress: &dyn Fn(f32),
    ) -> Result<MelodicOutput> {
        Self::run_with_options(
            audio,
            config,
            &DecodeOptions::for_stem(kind),
            cancel,
            progress,
        )
    }
}

/// Multi-band independent drum detector:
/// - Evaluates Kick (36), Low/Mid Tom (41/45), Snare (38), Closed/Open Hat (42/46), and Crash (49)
///   **concurrently** so simultaneous hits (kick+hat, snare+hat) are preserved.
/// - Does not discard the opening 20 ms (preserves beat-1 downbeats).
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
    const BANDS: usize = 5;
    let n_blocks = mono.len().div_ceil(HOP);

    let mut lp120 = OnePoleState::new(sample_rate, 120.0);
    let mut lp320 = OnePoleState::new(sample_rate, 320.0);
    let mut lp600 = OnePoleState::new(sample_rate, 600.0);
    let mut lp1800 = OnePoleState::new(sample_rate, 1_800.0);
    let mut lp5500 = OnePoleState::new(sample_rate, 5_500.0);
    let mut lp9000 = OnePoleState::new(sample_rate, 9_000.0);

    // Bands: 0 = sub kick (<120), 1 = tom (120..320), 2 = snare body+snap, 3 = crash (3k..9k), 4 = hat (>5.5k)
    let mut energies = vec![[0.0_f32; BANDS]; n_blocks];
    let mut snare_body = vec![0.0_f32; n_blocks];
    let mut snare_snap = vec![0.0_f32; n_blocks];

    for (index, &sample) in mono.iter().enumerate() {
        if index.is_multiple_of(8_192) {
            check_cancelled(cancel)?;
        }
        let f120 = lp120.step(sample);
        let f320 = lp320.step(sample);
        let f600 = lp600.step(sample);
        let f1800 = lp1800.step(sample);
        let f5500 = lp5500.step(sample);
        let f9000 = lp9000.step(sample);

        let kick = f120;
        let tom = f320 - f120;
        let s_body = f600 - f120;
        let s_snap = f5500 - f1800;
        let crash = f9000 - f1800;
        let hat = sample - f5500;

        let b = index / HOP;
        energies[b][0] += kick * kick;
        energies[b][1] += tom * tom;
        energies[b][2] += s_body * s_body * 0.4 + s_snap * s_snap;
        energies[b][3] += crash * crash;
        energies[b][4] += hat * hat;
        snare_body[b] += s_body * s_body;
        snare_snap[b] += s_snap * s_snap;
    }

    let flux: Vec<[f32; BANDS]> = energies
        .iter()
        .enumerate()
        .map(|(block, energy)| {
            let prev = if block == 0 {
                [0.0; BANDS]
            } else {
                energies[block - 1]
            };
            std::array::from_fn(|band| (energy[band] - prev[band]).max(0.0))
        })
        .collect();

    let mut peaks = [0.0_f32; BANDS];
    let mut means = [0.0_f32; BANDS];
    for entry in &flux {
        for band in 0..BANDS {
            peaks[band] = peaks[band].max(entry[band]);
            means[band] += entry[band];
        }
    }
    if peaks.iter().all(|&p| p <= 1e-12) {
        return Ok(Vec::new());
    }
    for m in &mut means {
        *m /= n_blocks.max(1) as f32;
    }

    let thresh = 0.14 + 0.34 * config.onset_threshold;
    let min_gap_secs = config.min_note_secs.max(0.045);
    let base_refract = (((min_gap_secs * f64::from(sample_rate)) as usize) / HOP).max(1);
    let refract = [
        base_refract,
        base_refract.max(4),
        base_refract,
        (base_refract * 3).max(12),
        (base_refract * 3 / 4).max(1),
    ];
    let open_hat_window = ((0.14 * f64::from(sample_rate)) as usize / HOP).max(4);
    let crash_window = ((0.24 * f64::from(sample_rate)) as usize / HOP).max(8);

    let mut last_hit: [Option<usize>; BANDS] = [None; BANDS];
    let mut notes = Vec::new();

    for block in 0..n_blocks {
        if block.is_multiple_of(32) {
            progress(block as f32 / n_blocks.max(1) as f32);
        }
        let start_secs = block as f64 * HOP as f64 / f64::from(sample_rate);
        let mut kick_here = false;
        let mut snare_here = false;

        // 1. Kick (36)
        if is_band_peak(
            &flux,
            block,
            0,
            peaks[0],
            means[0],
            thresh,
            last_hit[0],
            refract[0],
        ) {
            kick_here = true;
            last_hit[0] = Some(block);
            let ratio = (flux[block][0] / peaks[0]).sqrt();
            notes.push(drum_hit(36, ratio, start_secs, 0.14));
        }

        // 2. Snare (38) — require both body and snap wire energy so hats/kicks don't false-trigger.
        if is_band_peak(
            &flux,
            block,
            2,
            peaks[2],
            means[2],
            thresh * 1.05,
            last_hit[2],
            refract[2],
        ) && snare_snap[block] > 1e-7
            && snare_body[block] > snare_snap[block] * 0.08
        {
            snare_here = true;
            last_hit[2] = Some(block);
            let ratio = (flux[block][2] / peaks[2]).sqrt();
            notes.push(drum_hit(38, ratio, start_secs, 0.14));
        }

        // 3. Tom (41/45) — only when not already masked by a simultaneous kick or snare.
        if !kick_here
            && !snare_here
            && is_band_peak(
                &flux,
                block,
                1,
                peaks[1],
                means[1],
                thresh * 1.25,
                last_hit[1],
                refract[1],
            )
            && snare_snap[block] < energies[block][1] * 0.5
        {
            last_hit[1] = Some(block);
            let ratio = (flux[block][1] / peaks[1]).sqrt();
            let pitch = if energies[block][0] > energies[block][1] * 0.45 {
                41 // Low Tom
            } else {
                45 // Mid Tom
            };
            notes.push(drum_hit(pitch, ratio, start_secs, 0.16));
        }

        // 4. Crash (49) — strong high-mid burst with sustained wash.
        let mut crash_here = false;
        if is_band_peak(
            &flux,
            block,
            3,
            peaks[3],
            means[3],
            (thresh * 1.35).min(0.85),
            last_hit[3],
            refract[3],
        ) {
            let tail_idx = (block + crash_window).min(n_blocks - 1);
            let sustains = energies[tail_idx][3] > energies[block][3] * 0.18;
            if sustains {
                crash_here = true;
                last_hit[3] = Some(block);
                let ratio = (flux[block][3] / peaks[3]).sqrt();
                notes.push(drum_hit(49, ratio, start_secs, 0.35));
            }
        }

        // 5. Hi-Hat (42 Closed / 46 Open) — fires concurrently with kick or snare!
        if !crash_here
            && is_band_peak(
                &flux,
                block,
                4,
                peaks[4],
                means[4],
                thresh * 0.95,
                last_hit[4],
                refract[4],
            )
        {
            last_hit[4] = Some(block);
            let ratio = (flux[block][4] / peaks[4]).sqrt();
            let tail_idx = (block + open_hat_window).min(n_blocks - 1);
            let open = energies[tail_idx][4] > energies[block][4] * 0.22;
            let (pitch, dur) = if open { (46, 0.25) } else { (42, 0.08) };
            notes.push(drum_hit(pitch, ratio, start_secs, dur));
        }
    }

    notes.sort_by(|a, b| {
        a.start_secs
            .partial_cmp(&b.start_secs)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.pitch.cmp(&b.pitch))
    });
    progress(1.0);
    Ok(notes)
}

#[allow(clippy::too_many_arguments)]
fn is_band_peak<const N: usize>(
    flux: &[[f32; N]],
    block: usize,
    band: usize,
    peak: f32,
    mean: f32,
    thresh_ratio: f32,
    last_hit: Option<usize>,
    refract: usize,
) -> bool {
    if peak <= 1e-12 {
        return false;
    }
    let val = flux[block][band];
    if val <= mean * 2.0 {
        return false;
    }
    let ratio = (val / peak).sqrt();
    if ratio < thresh_ratio {
        return false;
    }
    let local_max = (block == 0 || val >= flux[block - 1][band])
        && (block + 1 >= flux.len() || val >= flux[block + 1][band]);
    local_max && last_hit.is_none_or(|last| block.saturating_sub(last) >= refract)
}

fn drum_hit(pitch: u8, ratio: f32, start_secs: f64, dur_secs: f64) -> TranscribedNote {
    let velocity = (42.0 + 85.0 * ratio.clamp(0.0, 1.0)).clamp(1.0, 127.0) as u8;
    TranscribedNote {
        pitch,
        velocity,
        start_secs,
        end_secs: start_secs + dur_secs,
        pitch_bend: None,
    }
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

/// Extracts smoothed MIDI PitchBend (±2 semitones) events from Basic Pitch's 264-bin contour
/// activation map (`3` bins/semitone, centered at `pitch_index * 3 + 1`).
#[allow(dead_code)]
fn extract_contour_pitch_bends(
    notes: &[TranscribedNote],
    contour: &[f32],
    n_frames: usize,
    frame_secs: f64,
    midi_offset: u8,
) -> Vec<(f64, MidiControlKind, i16)> {
    const BINS_PER_FRAME: usize = 264;
    if notes.is_empty() || contour.len() < n_frames * BINS_PER_FRAME || frame_secs <= 0.0 {
        return Vec::new();
    }
    let mut events: Vec<(f64, MidiControlKind, i16)> = Vec::new();
    let mut last_emitted: i16 = 0;

    for note in notes {
        let Some(pitch_idx) = note.pitch.checked_sub(midi_offset) else {
            continue;
        };
        let pitch_idx = usize::from(pitch_idx);
        if pitch_idx >= 88 {
            continue;
        }
        let center = pitch_idx * 3 + 1;
        let lo_bin = center.saturating_sub(5);
        let hi_bin = (center + 5).min(BINS_PER_FRAME - 1);
        let start_f = ((note.start_secs / frame_secs).floor() as usize).min(n_frames);
        let end_f = ((note.end_secs / frame_secs).ceil() as usize).min(n_frames);
        if end_f <= start_f + 1 {
            continue;
        }

        let mut prev_bend = 0_i16;
        for frame in start_f..end_f {
            let base = frame * BINS_PER_FRAME;
            let mut w_sum = 0.0_f64;
            let mut offset_sum = 0.0_f64;
            for bin in lo_bin..=hi_bin {
                let w = f64::from(contour[base + bin].max(0.0));
                if w > 0.15 {
                    w_sum += w;
                    offset_sum += w * (bin as f64 - center as f64);
                }
            }
            if w_sum <= 0.25 {
                continue;
            }
            let avg_bins = offset_sum / w_sum;
            // Basic Pitch: 3 bins = 1 semitone; ±2 semitones = ±8192 ticks => 4096/3 ticks/bin.
            let raw = (avg_bins * (4096.0 / 3.0)).round() as i32;
            let bend = raw.clamp(-8_192, 8_191) as i16;
            if bend.abs_diff(prev_bend) >= 140 || (frame == start_f && bend.abs() >= 180) {
                events.push((frame as f64 * frame_secs, MidiControlKind::PitchBend, bend));
                prev_bend = bend;
                last_emitted = bend;
            }
        }
        if last_emitted != 0 {
            events.push((note.end_secs, MidiControlKind::PitchBend, 0));
            last_emitted = 0;
        }
    }
    events
}

pub const BASIC_PITCH_MODEL_URL: &str = "https://raw.githubusercontent.com/spotify/basic-pitch/v0.4.0/basic_pitch/saved_models/icassp_2022/nmp.onnx";
pub const BASIC_PITCH_MODEL_FILE: &str = "nmp.onnx";
pub const BASIC_PITCH_MODEL_SHA256: &str =
    "2c3c1d144bfa61ad236e92e169c13535c880469a12a047d4e73451f2c059a0ec";

#[cfg(feature = "onnx")]
mod basic_pitch_impl {
    use super::*;
    use std::path::PathBuf;
    use std::sync::Mutex;

    const BP_FFT_HOP: usize = 256;
    pub(super) const WINDOW_SAMPLES: usize = 22_050 * 2 - BP_FFT_HOP;
    pub(super) const OVERLAP_FRAMES: usize = 30;
    pub(super) const OVERLAP_SAMPLES: usize = OVERLAP_FRAMES * BP_FFT_HOP;
    pub(super) const HOP_SAMPLES: usize = WINDOW_SAMPLES - OVERLAP_SAMPLES;

    pub(super) fn source_frame_count(samples: usize) -> usize {
        samples * (22_050 / BP_FFT_HOP) / 22_050
    }

    pub struct BasicPitchTranscriber {
        last_note: Mutex<Option<String>>,
    }

    /// Basic Pitch outputs: (note activations, onset activations, pitch contour).
    type NoteOnsetContour = (Vec<f32>, Vec<f32>, Option<Vec<f32>>);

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
            opts: &DecodeOptions,
            cancel: &AtomicBool,
            progress: &dyn Fn(f32),
        ) -> Result<MelodicOutput> {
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
            let mut contour_all: Vec<f32> = Vec::new();
            let mut has_contour = true;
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
                let (note, onset, contour) = extract_note_onset_contour(&outputs)?;
                let frames_here = note.len() / 88;
                if frames_here <= OVERLAP_FRAMES {
                    return Err(msg(format!(
                        "Basic Pitch returned only {frames_here} frames (need more than {OVERLAP_FRAMES})"
                    )));
                }
                let strip = OVERLAP_FRAMES / 2;
                let valid_contour = contour.as_ref().filter(|c| c.len() == frames_here * 264);
                if valid_contour.is_none() {
                    has_contour = false;
                }
                for frame in strip..frames_here - strip {
                    note_all.extend_from_slice(&note[frame * 88..(frame + 1) * 88]);
                    onset_all.extend_from_slice(&onset[frame * 88..(frame + 1) * 88]);
                    if has_contour && let Some(c) = valid_contour {
                        contour_all.extend_from_slice(&c[frame * 264..(frame + 1) * 264]);
                    }
                    total_frames += 1;
                }
                progress(0.3 + 0.7 * end as f32 / padded.len().max(1) as f32);
                if end >= padded.len() {
                    break;
                }
                window_start += HOP_SAMPLES;
            }

            let source_frames = source_frame_count(mono.len());
            let keep = source_frames.min(total_frames);
            note_all.truncate(keep * 88);
            onset_all.truncate(keep * 88);
            if has_contour {
                contour_all.truncate(keep * 264);
            }
            let frame_secs = BP_FFT_HOP as f64 / 22_050.0;
            let notes = activations_to_notes_with_options(
                &note_all,
                &onset_all,
                keep,
                88,
                frame_secs,
                LOWEST_PITCH,
                config,
                opts,
            );
            let control_events = if opts.extract_pitch_bend && has_contour {
                extract_contour_pitch_bends(&notes, &contour_all, keep, frame_secs, LOWEST_PITCH)
            } else {
                Vec::new()
            };
            Ok(MelodicOutput {
                notes,
                control_events,
            })
        }
    }

    fn extract_note_onset_contour(
        outputs: &ort::session::SessionOutputs<'_>,
    ) -> Result<NoteOnsetContour> {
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
        let contour_index =
            by_name("statefulpartitionedcall:0", "onset").or_else(|| by_name("contour", "onset"));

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
        if note.is_empty()
            || onset.is_empty()
            || !note.len().is_multiple_of(88)
            || onset.len() != note.len()
        {
            return Err(msg(format!(
                "unexpected Basic Pitch output sizes (note {}, onset {}); expected equal multiples of 88",
                note.len(),
                onset.len()
            )));
        }
        let contour = contour_index
            .filter(|&idx| idx < outputs.len() && idx != note_index && idx != onset_index)
            .and_then(|idx| take(idx).ok());
        Ok((note, onset, contour))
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
            Ok(self
                .transcribe_stem_melodic(StemKind::Other, audio, config, cancel, progress)?
                .notes)
        }

        fn transcribe_stem_melodic(
            &self,
            kind: StemKind,
            audio: &AudioBuffer,
            config: &TranscriptionConfig,
            cancel: &AtomicBool,
            progress: &dyn Fn(f32),
        ) -> Result<MelodicOutput> {
            let opts = DecodeOptions::for_stem(kind);
            match self.transcribe_onnx(audio, config, &opts, cancel, progress) {
                Ok(out) => {
                    *self
                        .last_note
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
                    Ok(out)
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
                    SpectralMelodicTranscriber
                        .transcribe_stem_melodic(kind, audio, config, cancel, progress)
                }
            }
        }
    }

    pub fn local_melodic_transcriber() -> Box<dyn MelodicTranscriber> {
        Box::new(BasicPitchTranscriber::new())
    }
}

#[cfg(feature = "onnx")]
pub use basic_pitch_impl::local_melodic_transcriber;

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

pub const OAF_DRUMS_MODEL_URL: &str =
    "https://huggingface.co/thebluescreen/oaf-drums-onnx/resolve/main/oaf_drums.onnx";
pub const OAF_DRUMS_MODEL_FILE: &str = "oaf_drums.onnx";
// Eight trained GM drum pitches of Magenta Onsets & Frames Drums (E-GMD):
// kick, snare, toms, closed hi-hat, ride, ride bell/cowbell, crash, clave.
#[cfg(feature = "onnx")]
const OAF_DRUM_PITCHES: [u8; 8] = [36, 38, 48, 42, 51, 53, 49, 75];

/// Uses Magenta Onsets & Frames Drums ONNX when compiled with `--features onnx`,
/// falling back cleanly to the built-in multi-band drum detector on any error.
pub fn transcribe_drums_auto(
    audio: &AudioBuffer,
    config: &TranscriptionConfig,
    cancel: &AtomicBool,
    progress: &dyn Fn(f32),
) -> Result<Vec<TranscribedNote>> {
    #[cfg(feature = "onnx")]
    {
        match transcribe_drums_onnx(audio, config, cancel, progress) {
            Ok(notes) => return Ok(notes),
            Err(super::AudioToMidiError::Cancelled) => {
                return Err(super::AudioToMidiError::Cancelled);
            }
            Err(_) => {}
        }
    }
    transcribe_drums(audio, config, cancel, progress)
}

#[cfg(feature = "onnx")]
fn transcribe_drums_onnx(
    audio: &AudioBuffer,
    config: &TranscriptionConfig,
    cancel: &AtomicBool,
    progress: &dyn Fn(f32),
) -> Result<Vec<TranscribedNote>> {
    let config = config.sanitized();
    let prepared = if audio.sample_rate == 44_100 {
        audio.mono()
    } else {
        super::ingest::resample_with_cancel(audio, 44_100, 1, Some(cancel))?.mono()
    };
    if prepared.len() < 2_049 {
        return Ok(Vec::new());
    }
    let model_path = ensure_model(
        OAF_DRUMS_MODEL_FILE,
        OAF_DRUMS_MODEL_URL,
        Some("OVERDAW_DRUMS_ONNX_URL"),
        None,
        cancel,
        &|frac| progress(frac * 0.25),
    )?;
    let mut session = super::stems::load_onnx_session(&model_path)?;
    let input_name = session
        .inputs()
        .first()
        .map_or_else(|| "waveform".to_owned(), |input| input.name().to_owned());

    // Process in 20 s chunks with 2 s overlap (1 s stripped at interior seams).
    const CHUNK_SAMPLES: usize = 44_100 * 20;
    const OVERLAP_SAMPLES: usize = 44_100 * 2;
    const HOP_SAMPLES: usize = CHUNK_SAMPLES - OVERLAP_SAMPLES;
    const FRAMES_PER_SEC: f64 = 100.0;
    const STRIP_FRAMES: usize = 100;

    let mut onset_all: Vec<f32> = Vec::new();
    let mut vel_all: Vec<f32> = Vec::new();
    let mut total_frames = 0_usize;
    let mut start = 0_usize;

    loop {
        check_cancelled(cancel)?;
        let end = (start + CHUNK_SAMPLES).min(prepared.len());
        let slice = &prepared[start..end];
        if slice.len() < 2_049 {
            break;
        }
        let chunk: Vec<f32> = slice.iter().map(|s| s.clamp(-1.0, 1.0)).collect();
        let tensor = ort::value::TensorRef::from_array_view((
            vec![1_i64, chunk.len() as i64],
            chunk.as_slice(),
        ))
        .map_err(|err| msg(format!("OaF drums tensor failed: {err}")))?;
        let outputs = session
            .run(ort::inputs![input_name.as_str() => tensor])
            .map_err(|err| msg(format!("OaF drums inference failed: {err}")))?;
        if outputs.len() < 2 {
            return Err(msg("OaF drums model returned fewer than 2 outputs"));
        }
        let onset_idx = outputs
            .iter()
            .position(|(name, _)| name.to_ascii_lowercase().contains("onset"))
            .unwrap_or(0);
        let vel_idx = outputs
            .iter()
            .position(|(name, _)| name.to_ascii_lowercase().contains("vel"))
            .unwrap_or(1);
        let (_, onsets) = outputs[onset_idx]
            .try_extract_tensor::<f32>()
            .map_err(|err| msg(format!("OaF drums onset output invalid: {err}")))?;
        let (_, vels) = outputs[vel_idx]
            .try_extract_tensor::<f32>()
            .map_err(|err| msg(format!("OaF drums velocity output invalid: {err}")))?;

        let n_frames = (onsets.len() / 8).min(vels.len() / 8);
        let from = if start == 0 {
            0
        } else {
            STRIP_FRAMES.min(n_frames)
        };
        let to = if end >= prepared.len() {
            n_frames
        } else {
            n_frames.saturating_sub(STRIP_FRAMES).max(from)
        };
        for frame in from..to {
            onset_all.extend_from_slice(&onsets[frame * 8..(frame + 1) * 8]);
            vel_all.extend_from_slice(&vels[frame * 8..(frame + 1) * 8]);
            total_frames += 1;
        }
        progress(0.25 + 0.75 * end as f32 / prepared.len().max(1) as f32);
        if end >= prepared.len() {
            break;
        }
        start += HOP_SAMPLES;
    }

    // Local peak-picking per drum class with refractory spacing.
    let threshold = config.onset_threshold.clamp(0.2, 0.85);
    let refract = ((config.min_note_secs.max(0.04) * FRAMES_PER_SEC).round() as usize).max(2);
    let mut notes = Vec::new();
    for (drum_idx, &pitch) in OAF_DRUM_PITCHES.iter().enumerate() {
        let mut last: Option<usize> = None;
        for frame in 0..total_frames {
            let p = onset_all[frame * 8 + drum_idx];
            if p < threshold {
                continue;
            }
            let prev = if frame > 0 {
                onset_all[(frame - 1) * 8 + drum_idx]
            } else {
                0.0
            };
            let next = if frame + 1 < total_frames {
                onset_all[(frame + 1) * 8 + drum_idx]
            } else {
                0.0
            };
            if p < prev || p <= next {
                continue;
            }
            if last.is_some_and(|l| frame.saturating_sub(l) < refract) {
                continue;
            }
            last = Some(frame);
            let v = vel_all[frame * 8 + drum_idx].clamp(0.08, 1.0);
            let velocity = (v * 127.0).round().clamp(1.0, 127.0) as u8;
            let start_secs = frame as f64 / FRAMES_PER_SEC;
            notes.push(TranscribedNote {
                pitch,
                velocity,
                start_secs,
                end_secs: start_secs + 0.14,
                pitch_bend: None,
            });
        }
    }
    notes.sort_by(|a, b| {
        a.start_secs
            .partial_cmp(&b.start_secs)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.pitch.cmp(&b.pitch))
    });
    Ok(notes)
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
        // Velocity derives from the onset peak (0.9) under onset peak-picking.
        assert_eq!(n.velocity, (1.0_f32 + 126.0 * 0.9).round() as u8);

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
            // Strength-1.0 quantization floors durations at a 32nd (120
            // ticks); the unquantized path floors them at a 64th (60).
            let min_duration = if quantize { 120 } else { 60 };
            assert!(out[0].3 >= min_duration, "duration {}", out[0].3);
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
        // Batch 1 assigns fixed per-piece durations (closed hat is short).
        assert!(notes.iter().all(|n| n.duration_secs() >= 0.04));
        let kick = notes.iter().find(|n| n.pitch == 36).unwrap();
        assert!(
            kick.duration_secs() > 0.1,
            "kick duration {}",
            kick.duration_secs()
        );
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
        // Nothing far from the melody: a broken spectrum (e.g. a wrong FFT
        // butterfly) still "finds" both pitches amid dozens of junk notes.
        assert!(
            pitches
                .iter()
                .all(|&p| p.abs_diff(69) <= 1 || p.abs_diff(72) <= 1),
            "only the melody (±1 semitone) is transcribed, got {pitches:?}"
        );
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
        // Batch 1 keeps genuine beat-1 hits, so the stream-start block may
        // classify the steady tone; the intro after that must stay silent
        // until the first kick at 0.4 s.
        assert!(
            low_notes
                .iter()
                .all(|note| note.start_secs < 0.02 || note.start_secs > 0.05),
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
