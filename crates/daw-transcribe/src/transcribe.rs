use std::sync::atomic::AtomicBool;

use daw_core::{MidiControlKind, PPQ, clamp_bpm, snap_tick};

use daw_engine::fft::fft_magnitudes;

use super::{AudioBuffer, Result, StemKind, check_cancelled, msg};

#[cfg(feature = "onnx")]
use crate::stems::ensure_model;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TranscribedNote {
    pub pitch: u8,
    pub velocity: u8,
    pub start_secs: f64,
    pub end_secs: f64,
    /// Detector strength in 0..=1, not a calibrated probability.
    pub confidence: Option<f32>,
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
    /// Non-fatal provenance note (e.g. neural backend fell back to DSP),
    /// surfaced in the import review as a warning.
    pub warning: Option<String>,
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
            onset_threshold: 0.38,
            frame_threshold: 0.25,
            min_note_secs: 0.05,
        }
    }
}

impl TranscriptionConfig {
    /// The spectral detector and OaF have different activation scales from Basic Pitch.
    #[must_use]
    pub fn import_defaults(kind: StemKind) -> Self {
        if !cfg!(feature = "onnx") || kind == StemKind::Drums {
            return Self::default();
        }
        let (onset_threshold, frame_threshold) = match kind {
            StemKind::Bass => (0.75, 0.65),
            StemKind::Piano => (0.60, 0.25),
            StemKind::Vocals => (0.50, 0.40),
            _ => (0.60, 0.50),
        };
        Self {
            onset_threshold,
            frame_threshold,
            ..Self::default()
        }
    }

    /// Preserve the user's sensitivity adjustments relative to each detector's defaults.
    pub(super) fn relative_to(self, base: Self, target: Self) -> Self {
        if base == target {
            return self;
        }
        Self {
            onset_threshold: target.onset_threshold * (self.onset_threshold / base.onset_threshold),
            frame_threshold: target.frame_threshold * (self.frame_threshold / base.frame_threshold),
            ..self
        }
        .sanitized()
    }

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
    /// Infer onsets from frame-activation jumps (Basic Pitch path only).
    pub infer_onsets: bool,
    /// Run the residual-energy recovery pass for notes with no onset peak.
    pub residual_pass: bool,
    /// Multipliers on the global TranscriptionConfig thresholds.
    pub onset_scale: f32,
    pub frame_scale: f32,
    pub end_scale: f32,
    /// Per-stem minimum note length override (seconds).
    pub min_note_secs: Option<f64>,
    /// The onset curve was derived from activation rises (no onset model):
    /// a rise only re-articulates a held note after a real decay, or a
    /// slow attack ramp is cut into many short notes.
    pub onsets_from_rise: bool,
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
            infer_onsets: false,
            residual_pass: false,
            onset_scale: 1.0,
            frame_scale: 1.0,
            end_scale: 1.0,
            min_note_secs: None,
            onsets_from_rise: false,
        }
    }
}

impl DecodeOptions {
    #[must_use]
    pub const fn for_stem(kind: StemKind) -> Self {
        match kind {
            StemKind::Bass => Self {
                min_pitch: 21,
                max_pitch: 57,
                monophonic: true,
                suppress_harmonics: true,
                extract_pitch_bend: true,
                min_rearticulate_secs: 0.04,
                infer_onsets: false,
                residual_pass: false,
                onset_scale: 0.65,
                frame_scale: 0.75,
                end_scale: 1.0,
                min_note_secs: None,
                onsets_from_rise: false,
            },
            StemKind::Vocals => Self {
                min_pitch: 36,
                max_pitch: 96,
                monophonic: false,
                suppress_harmonics: true,
                extract_pitch_bend: true,
                min_rearticulate_secs: 0.04,
                infer_onsets: false,
                residual_pass: false,
                onset_scale: 0.7,
                frame_scale: 0.8,
                end_scale: 0.85,
                min_note_secs: None,
                onsets_from_rise: false,
            },
            StemKind::Guitar => Self {
                min_pitch: 33,
                max_pitch: 96,
                monophonic: false,
                suppress_harmonics: true,
                extract_pitch_bend: true,
                min_rearticulate_secs: 0.045,
                infer_onsets: false,
                residual_pass: false,
                onset_scale: 0.8,
                frame_scale: 0.85,
                end_scale: 1.0,
                min_note_secs: None,
                onsets_from_rise: false,
            },
            StemKind::Piano => Self {
                min_pitch: 21,
                max_pitch: 108,
                monophonic: false,
                suppress_harmonics: true,
                extract_pitch_bend: false,
                min_rearticulate_secs: 0.04,
                infer_onsets: false,
                residual_pass: false,
                onset_scale: 0.85,
                frame_scale: 0.9,
                end_scale: 1.0,
                min_note_secs: None,
                onsets_from_rise: false,
            },
            StemKind::Other => Self {
                min_pitch: 21,
                max_pitch: 108,
                monophonic: false,
                suppress_harmonics: true,
                extract_pitch_bend: true,
                min_rearticulate_secs: 0.05,
                infer_onsets: false,
                residual_pass: false,
                onset_scale: 0.85,
                frame_scale: 0.9,
                end_scale: 1.0,
                min_note_secs: None,
                onsets_from_rise: false,
            },
            StemKind::Drums => Self {
                min_pitch: 33,
                max_pitch: 103,
                monophonic: false,
                suppress_harmonics: true,
                extract_pitch_bend: false,
                min_rearticulate_secs: 0.055,
                infer_onsets: false,
                residual_pass: false,
                onset_scale: 1.0,
                frame_scale: 1.0,
                end_scale: 1.0,
                min_note_secs: None,
                onsets_from_rise: false,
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
    aligned_performance(notes, tempo, beat_phase_secs, quantize_strength, false)
}

pub(super) fn aligned_performance(
    notes: &[TranscribedNote],
    tempo: &daw_core::TempoMap,
    beat_phase_secs: f64,
    quantize_strength: f32,
    preserve_strum: bool,
) -> Vec<(u8, u8, u64, u64)> {
    align_with_curves(
        notes,
        tempo,
        beat_phase_secs,
        quantize_strength,
        preserve_strum,
        &mut [],
    )
}

pub(super) fn align_with_curves(
    notes: &[TranscribedNote],
    tempo: &daw_core::TempoMap,
    beat_phase_secs: f64,
    quantize_strength: f32,
    preserve_strum: bool,
    controls: &mut [(f64, MidiControlKind, i16, u64)],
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
    // Filter degenerate notes instead of manufacturing phantom notes at 0.
    let valid: Vec<&TranscribedNote> = notes
        .iter()
        .filter(|n| {
            n.start_secs.is_finite()
                && n.end_secs.is_finite()
                && n.end_secs > n.start_secs
                && n.start_secs >= 0.0
        })
        .collect();
    // Shift by the full beat phase for every stem. Audio stems, pitch
    // bends, and the tempo map all take the same `-shift`, so nothing
    // may pad its own stem here or the stems import out of sync with
    // each other. Notes lying wholly before beat 1 are dropped (their
    // shifted end is at/past tick 0); partially pre-beat notes are
    // clamped to start at tick 0.
    let mut out: Vec<(u8, u8, u64, u64)> = Vec::with_capacity(valid.len());
    // Apply one timing correction to all strings in a strum. Do not
    // collapse the individual attacks or quantize their releases.
    let mut anchor = None::<(f64, i64)>;
    let mut pitches = 0u128;
    for note in valid {
        if note.end_secs - shift <= 0.0 {
            continue;
        }
        let raw_start = (note.start_secs - shift).max(0.0);
        let raw_end = (note.end_secs - shift).max(raw_start);
        let orig_start = tempo.seconds_to_tick(raw_start);
        let orig_end = tempo.seconds_to_tick(raw_end);
        let orig_dur = orig_end.saturating_sub(orig_start);

        let start = if strength > 0.0 {
            let snapped = snap_tick(orig_start, QUANTIZE_STEP_TICKS);
            let blended =
                orig_start as f64 + (snapped as f64 - orig_start as f64) * f64::from(strength);
            blended.round().max(0.0) as u64
        } else {
            orig_start
        };
        // Blend the END tick with the same strength (continuous at every
        // strength; no magic >=0.99 duration snap).
        let end_blended = if strength > 0.0 {
            let snapped_end = snap_tick(orig_end, QUANTIZE_STEP_TICKS);
            let blended =
                orig_end as f64 + (snapped_end as f64 - orig_end as f64) * f64::from(strength);
            (blended.round() as u64).max(start + 1)
        } else {
            orig_end
        };
        let (start, end_blended) = if preserve_strum && strength > 0. {
            let key = 1u128 << note.pitch.min(127);
            let delta = if let Some((at, delta)) = anchor
                && (0.0..=0.085).contains(&(raw_start - at))
                && pitches & key == 0
            {
                delta
            } else {
                let delta = start as i64 - orig_start as i64;
                anchor = Some((raw_start, delta));
                pitches = 0;
                delta
            };
            pitches |= key;
            (
                orig_start.saturating_add_signed(delta),
                orig_end.saturating_add_signed(delta),
            )
        } else {
            (start, end_blended)
        };
        let mut dur = end_blended.saturating_sub(start).max(1);
        if orig_dur >= 60 {
            dur = dur.max(60);
        }
        if strength > 0. && !controls.is_empty() {
            let first = controls.partition_point(|c| c.0 < note.start_secs.max(shift));
            for (at, kind, value, tick) in controls[first..]
                .iter_mut()
                .take_while(|c| c.0 <= note.end_secs)
            {
                if *kind != MidiControlKind::PitchBend
                    || (*at == note.start_secs && *value == 0)
                    || (*at == note.end_secs && *value != 0)
                {
                    continue;
                }
                let ratio = (*at - shift - raw_start) / (raw_end - raw_start).max(1e-9);
                *tick = start.saturating_add((ratio * dur as f64).round() as u64);
            }
        }
        out.push((note.pitch.min(127), note.velocity.clamp(1, 127), start, dur));
    }
    out.sort_by_key(|&(pitch, _, start, _)| (start, pitch));
    // Resolve same-pitch collisions created by snapping (and pre-existing
    // overlaps): merge duplicates at the same tick (keep louder), trim a
    // note's end to the next same-pitch start.
    // Track the last emitted index per pitch: in polyphonic material the
    // previous entry in `merged` is another chord tone, which would hide
    // an overlapping note of the same pitch from the trim pass.
    let mut merged: Vec<(u8, u8, u64, u64)> = Vec::with_capacity(out.len());
    let mut last_by_pitch: [Option<usize>; 128] = [None; 128];
    for note in out {
        let pitch_slot = note.0.min(127) as usize;
        if let Some(prev_index) = last_by_pitch[pitch_slot]
            && let Some(prev) = merged.get_mut(prev_index)
            && prev.0 == note.0
            && note.2 < prev.2 + prev.3
        {
            if note.2 == prev.2 {
                if note.1 > prev.1 {
                    *prev = note;
                }
                continue;
            }
            prev.3 = note.2 - prev.2;
        }
        last_by_pitch[pitch_slot] = Some(merged.len());
        merged.push(note);
    }
    merged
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
    let best_bpm = (best_bin + 60) as f64;
    // Refine off the 1-BPM bin grid: median of interval BPMs folded into
    // the winning octave neighborhood.
    let mut folded: Vec<f64> = Vec::new();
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
            while bpm > best_bpm * 1.5 {
                bpm *= 0.5;
            }
            while bpm < best_bpm / 1.5 {
                bpm *= 2.0;
            }
            if (bpm - best_bpm).abs() <= best_bpm * 0.06 {
                folded.push(bpm);
            }
        }
    }
    if folded.len() >= 3 {
        folded.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let median = folded[folded.len() / 2];
        return Some(clamp_bpm((median * 100.0).round() / 100.0));
    }
    Some(clamp_bpm(best_bpm))
}

/// Estimates `(bpm, beat_phase_secs)` directly from a rhythmic audio buffer (e.g. Drums + Bass)
/// using onset-strength autocorrelation + beat-grid phase correlation.
/// Scoring uses mean-centered, normalized autocorrelation over an extended
/// 40..240 BPM range with parabolic sub-frame refinement of both lag and
/// phase, and a prominence gate so near-silent bleed cannot yield a
/// spurious tempo.
#[must_use]
pub fn estimate_tempo_and_phase(audio: &AudioBuffer) -> Option<(f64, f64)> {
    let sr = audio.sample_rate;
    let mono = audio.mono();
    if sr == 0 || mono.len() < sr as usize * 2 {
        return None;
    }
    let hop = ((f64::from(sr) / 100.0).round() as usize).max(1);
    let frame_secs = hop as f64 / f64::from(sr);
    let n_frames = mono.len() / hop;
    if n_frames < 200 {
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
    // Mean-center for normalized correlation (negative values allowed).
    for v in &mut flux {
        *v -= mean_flux;
    }
    let mut prefix_sq = vec![0.0_f64; n_frames + 1];
    for (i, &v) in flux.iter().enumerate() {
        prefix_sq[i + 1] = prefix_sq[i] + v * v;
    }
    let norm_corr = |lag: usize| -> f64 {
        if lag == 0 || lag >= n_frames {
            return 0.0;
        }
        let num: f64 = (lag..n_frames).map(|i| flux[i] * flux[i - lag]).sum();
        let den_a = prefix_sq[n_frames] - prefix_sq[lag];
        let den_b = prefix_sq[n_frames - lag];
        let den = (den_a * den_b).sqrt();
        if den <= 1e-12 { 0.0 } else { num / den }
    };
    let score = |lag: usize| -> f64 {
        let mut sc = norm_corr(lag);
        if lag * 2 < n_frames {
            sc += 0.5 * norm_corr(lag * 2);
        }
        let bpm = 60.0 / (lag as f64 * frame_secs);
        let prior = (-0.5 * ((bpm / 118.0).log2() / 0.90).powi(2)).exp();
        sc * (0.85 + 0.15 * prior)
    };

    // Lags covering 40..240 BPM.
    let min_lag = ((60.0 / (240.0 * frame_secs)).ceil() as usize).max(1);
    let max_lag = ((60.0 / (40.0 * frame_secs)).floor() as usize).min(n_frames / 2);
    if min_lag >= max_lag {
        return None;
    }
    let mut best_lag = min_lag;
    let mut best_score = f64::NEG_INFINITY;
    for lag in min_lag..=max_lag {
        let sc = score(lag);
        if sc > best_score {
            best_score = sc;
            best_lag = lag;
        }
    }
    if !best_score.is_finite() || best_score <= 0.03 {
        return None;
    }

    // Parabolic sub-frame refinement of the lag on the scoring function.
    let refined_lag = if best_lag > min_lag && best_lag < max_lag {
        let (a, b, c) = (score(best_lag - 1), score(best_lag), score(best_lag + 1));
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
    let bpm = clamp_bpm(60.0 / (refined_lag * frame_secs));
    let period_frames = 60.0 / (bpm * frame_secs);
    let period_secs = 60.0 / bpm;

    // Beat-grid phase: normalized mean peak flux at beat positions, with
    // parabolic sub-frame refinement (circular neighbors).
    let phase_steps = (period_frames.round() as usize).max(1);
    let phase_score = |phase: usize| -> f64 {
        let mut sum = 0.0_f64;
        let mut count = 0.0_f64;
        let mut t = phase as f64;
        while (t.round() as usize) < n_frames {
            let idx = t.round() as usize;
            let lo = idx.saturating_sub(1);
            let hi = (idx + 1).min(n_frames - 1);
            sum += flux[lo..=hi].iter().copied().fold(f64::MIN, f64::max);
            count += 1.0;
            t += period_frames;
        }
        if count > 0.0 {
            sum / count
        } else {
            f64::NEG_INFINITY
        }
    };
    let mut best_phase = 0_usize;
    let mut best_phase_score = f64::NEG_INFINITY;
    let mut phase_scores = Vec::with_capacity(phase_steps);
    for phase in 0..phase_steps {
        let sc = phase_score(phase);
        phase_scores.push(sc);
        if sc > best_phase_score {
            best_phase_score = sc;
            best_phase = phase;
        }
    }
    let phase_offset = if phase_steps >= 3 {
        let prev = phase_scores[(best_phase + phase_steps - 1) % phase_steps];
        let cur = phase_scores[best_phase];
        let next = phase_scores[(best_phase + 1) % phase_steps];
        let denom = prev - 2.0 * cur + next;
        if denom.abs() > 1e-9 {
            (0.5 * (prev - next) / denom).clamp(-0.5, 0.5)
        } else {
            0.0
        }
    } else {
        0.0
    };
    let beat_phase_secs = ((best_phase as f64 + phase_offset) * frame_secs).rem_euclid(period_secs);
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
    activations_to_notes_impl(
        note_frames,
        onset_frames,
        n_frames,
        pitches_per_frame,
        frame_secs,
        midi_offset,
        config,
        opts,
        None,
    )
}

/// Decoder core. `frame_times`, when supplied (Basic Pitch stitching),
/// gives the true sample-accurate time of each frame; otherwise frames are
/// uniform at `frame_secs` spacing (spectral path).
#[allow(clippy::too_many_arguments)]
fn activations_to_notes_impl(
    note_frames: &[f32],
    onset_frames_in: &[f32],
    n_frames: usize,
    pitches_per_frame: usize,
    frame_secs: f64,
    midi_offset: u8,
    config: &TranscriptionConfig,
    opts: &DecodeOptions,
    frame_times: Option<&[f64]>,
) -> Vec<TranscribedNote> {
    let config = config.sanitized();
    if n_frames == 0 || pitches_per_frame == 0 || frame_secs <= 0.0 {
        return Vec::new();
    }
    let onset_thr = config.onset_threshold * opts.onset_scale;
    let frame_thr = config.frame_threshold * opts.frame_scale;
    let end_thr = frame_thr * 0.8 * opts.end_scale;
    let min_note = opts
        .min_note_secs
        .map_or(config.min_note_secs, |v| v.clamp(0.01, 1.0));
    let at = |frames: &[f32], frame: usize, pitch: usize| -> f32 {
        frames
            .get(frame * pitches_per_frame + pitch)
            .copied()
            .unwrap_or(0.0)
    };
    let t_of = |frame: usize| -> f64 {
        match frame_times {
            Some(times) if frame < times.len() => times[frame],
            _ => frame as f64 * frame_secs,
        }
    };

    // Inferred onsets (upstream Basic Pitch trick): rescaled positive
    // frame-activation diffs, max-combined with the model's onset head, so
    // repeated/legato notes with weak onset heads still re-articulate.
    let eff_holder: Option<Vec<f32>> = if opts.infer_onsets && !onset_frames_in.is_empty() {
        let mut eff = onset_frames_in.to_vec();
        let max_onset = eff.iter().copied().fold(0.0_f32, f32::max);
        let mut diffs = vec![0.0_f32; n_frames * pitches_per_frame];
        let mut max_diff = 0.0_f32;
        for frame in 1..n_frames {
            for pitch in 0..pitches_per_frame {
                let d =
                    (at(note_frames, frame, pitch) - at(note_frames, frame - 1, pitch)).max(0.0);
                diffs[frame * pitches_per_frame + pitch] = d;
                max_diff = max_diff.max(d);
            }
        }
        if max_onset > 0.0 && max_diff > 0.0 {
            let scale = max_onset / max_diff;
            for (slot, diff) in eff.iter_mut().zip(&diffs) {
                *slot = (*slot).max(*diff * scale);
            }
        }
        Some(eff)
    } else {
        None
    };
    let onset_frames: &[f32] = eff_holder.as_deref().unwrap_or(onset_frames_in);

    let is_onset_peak = |frame: usize, pitch: usize| -> (bool, f32) {
        if onset_frames.is_empty() {
            let cur = at(note_frames, frame, pitch);
            let prev = if frame > 0 {
                at(note_frames, frame - 1, pitch)
            } else {
                0.0
            };
            return (cur >= onset_thr && cur > prev + 0.08, cur);
        }
        let cur = at(onset_frames, frame, pitch);
        if cur < onset_thr {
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
        // First frame of a plateau counts (broad onsets), not the last.
        (
            cur >= prev && cur >= next && (frame == 0 || cur > prev),
            cur,
        )
    };

    let min_reart_frames =
        ((opts.min_rearticulate_secs.max(min_note) / frame_secs).ceil() as usize).max(2);
    // Energy tolerance: consecutive below-end-threshold frames before a
    // note actually ends (upstream: 11 frames ≈ 128 ms), backdated to the
    // first below-threshold frame.
    let piano = opts.infer_onsets && !opts.residual_pass;
    let tolerance = if piano { 0.06 } else { 0.128 };
    let tol_frames = ((tolerance / frame_secs).round() as usize).clamp(1, 16);

    #[derive(Clone, Copy)]
    struct Active {
        start: usize,
        sum: f64,
        count: usize,
        below: usize,
        first_below: usize,
        restart_at: Option<usize>,
        /// Highest activation since the note (re)started, and the lowest
        /// since that peak: without an onset head a "fresh onset" must
        /// follow a real decay, not just another frame of the attack ramp.
        peak: f32,
        trough: f32,
    }
    // Rise-only onsets (no onset head, e.g. the DSP transcriber) fire on
    // every frame of a slow attack; require a dip below this share of the
    // note's peak before a rise counts as a re-articulation.
    let needs_dip = onset_frames.is_empty() || opts.onsets_from_rise;
    const REARTICULATE_DIP: f32 = 0.7;

    let mut notes: Vec<TranscribedNote> = Vec::new();
    for pitch_index in 0..pitches_per_frame {
        let pitch = pitch_for(midi_offset, pitch_index);
        if pitch < opts.min_pitch || pitch > opts.max_pitch {
            continue;
        }
        let mut active: Option<Active> = None;
        for frame in 0..n_frames {
            let note_act = at(note_frames, frame, pitch_index);
            let (onset_peak, onset_act) = is_onset_peak(frame, pitch_index);
            let Some(mut a) = active else {
                let strong_onset = onset_peak && note_act >= frame_thr;
                let certain = note_act >= 0.92 && onset_act >= onset_thr * 0.55;
                if strong_onset || certain {
                    active = Some(Active {
                        start: frame,
                        sum: f64::from(note_act.max(0.0)),
                        count: 1,
                        below: 0,
                        first_below: frame,
                        restart_at: None,
                        peak: note_act,
                        trough: note_act,
                    });
                }
                continue;
            };
            if note_act > a.peak {
                a.peak = note_act;
                a.trough = note_act;
            } else {
                a.trough = a.trough.min(note_act);
            }
            let decayed = !needs_dip || a.trough < a.peak * REARTICULATE_DIP;
            if onset_peak
                && decayed
                && frame.saturating_sub(a.start) >= min_reart_frames
                && note_act >= end_thr
            {
                // Fresh onset while active: re-articulate the repeated note.
                // Respect the requested minimum on repeated notes too.
                push_note(
                    &mut notes,
                    pitch,
                    t_of(a.start),
                    t_of(frame),
                    a.sum / a.count.max(1) as f64,
                    min_note,
                );
                active = Some(Active {
                    start: frame,
                    sum: f64::from(note_act.max(0.0)),
                    count: 1,
                    below: 0,
                    first_below: frame,
                    restart_at: None,
                    peak: note_act,
                    trough: note_act,
                });
            } else if note_act
                < (if piano {
                    end_thr.max(a.peak * 0.55)
                } else {
                    end_thr
                })
            {
                if a.below == 0 {
                    a.first_below = frame;
                }
                a.below += 1;
                if onset_peak && frame.saturating_sub(a.start) >= min_reart_frames {
                    a.restart_at = Some(frame);
                }
                if a.below >= tol_frames {
                    let restart_at = a.restart_at;
                    push_note(
                        &mut notes,
                        pitch,
                        t_of(a.start),
                        t_of(a.first_below),
                        a.sum / a.count.max(1) as f64,
                        min_note,
                    );
                    active = restart_at.filter(|&rf| rf > a.start).map(|rf| Active {
                        start: rf,
                        sum: f64::from(note_act.max(0.0)),
                        count: 1,
                        below: 0,
                        first_below: rf,
                        restart_at: None,
                        peak: note_act,
                        trough: note_act,
                    });
                } else {
                    active = Some(a);
                }
            } else {
                a.below = 0;
                a.restart_at = None;
                a.sum += f64::from(note_act.max(0.0));
                a.count += 1;
                active = Some(a);
            }
        }
        if let Some(a) = active {
            // Trailing below-threshold frames never extend the note.
            let end_frame = if a.below > 0 { a.first_below } else { n_frames };
            push_note(
                &mut notes,
                pitch,
                t_of(a.start),
                t_of(end_frame),
                a.sum / a.count.max(1) as f64,
                min_note,
            );
        }
    }

    // Residual-energy recovery (melodia-style): sustained regions with no
    // onset peak still become notes; emitted spans (and their ±1-semitone
    // neighbours) are marked covered so leakage does not re-emit.
    if opts.residual_pass {
        let frame_of_secs = |secs: f64| -> usize {
            match frame_times {
                Some(times) => times.partition_point(|&t| t < secs),
                None => (secs / frame_secs).round() as usize,
            }
        };
        let mut covered = vec![false; n_frames * pitches_per_frame];
        for note in &notes {
            let Some(pitch_idx) = note.pitch.checked_sub(midi_offset) else {
                continue;
            };
            let pitch_idx = usize::from(pitch_idx);
            if pitch_idx >= pitches_per_frame {
                continue;
            }
            let s = frame_of_secs(note.start_secs).min(n_frames);
            let e = frame_of_secs(note.end_secs).min(n_frames);
            for f in s..e {
                covered[f * pitches_per_frame + pitch_idx] = true;
            }
        }
        for pitch_index in 0..pitches_per_frame {
            let pitch = pitch_for(midi_offset, pitch_index);
            if pitch < opts.min_pitch || pitch > opts.max_pitch {
                continue;
            }
            let mut frame = 0_usize;
            while frame < n_frames {
                let idx = frame * pitches_per_frame + pitch_index;
                if covered[idx] || at(note_frames, frame, pitch_index) < frame_thr {
                    frame += 1;
                    continue;
                }
                let seg_start = frame;
                let mut sum = 0.0_f64;
                let mut count = 0_usize;
                while frame < n_frames
                    && !covered[frame * pitches_per_frame + pitch_index]
                    && at(note_frames, frame, pitch_index) >= frame_thr
                {
                    sum += f64::from(at(note_frames, frame, pitch_index).max(0.0));
                    count += 1;
                    frame += 1;
                }
                let seg_end = frame;
                let (ss, es) = (t_of(seg_start), t_of(seg_end));
                if es - ss >= min_note && count > 0 {
                    push_note(&mut notes, pitch, ss, es, sum / count as f64, min_note);
                    for pf in
                        pitch_index.saturating_sub(1)..=(pitch_index + 1).min(pitches_per_frame - 1)
                    {
                        for ff in seg_start..seg_end {
                            covered[ff * pitches_per_frame + pf] = true;
                        }
                    }
                }
            }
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
        notes = enforce_monophonic(notes, min_note);
    }
    notes
}

fn prune_harmonic_ghosts(notes: Vec<TranscribedNote>) -> Vec<TranscribedNote> {
    const HARMONICS: [i16; 4] = [12, 19, 24, 28];
    let mut keep = vec![true; notes.len()];
    for (i, candidate) in notes.iter().enumerate() {
        // Decoder output is onset-sorted. Restrict comparisons to one attack.
        let first = notes.partition_point(|n| n.start_secs < candidate.start_secs - 0.04);
        for (j, other) in notes.iter().enumerate().skip(first) {
            if other.start_secs > candidate.start_secs + 0.04 {
                break;
            }
            if i == j || !keep[j] {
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

pub(super) fn enforce_monophonic(
    mut notes: Vec<TranscribedNote>,
    min_note_secs: f64,
) -> Vec<TranscribedNote> {
    if notes.len() <= 1 {
        return notes;
    }
    fn score(note: &TranscribedNote) -> f32 {
        f32::from(note.velocity) * (note.duration_secs().min(2.0) as f32).sqrt()
    }
    notes.sort_by(|a, b| {
        a.start_secs
            .partial_cmp(&b.start_secs)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(b.velocity.cmp(&a.velocity))
    });
    let mut out: Vec<TranscribedNote> = Vec::with_capacity(notes.len());
    for note in notes {
        // A predecessor truncated below half the minimum length by this
        // note's start is dropped outright (never a veto, never a stub).
        let stub = out.last().is_some_and(|prev| {
            (note.start_secs - prev.start_secs) >= 0.03
                && prev.end_secs > note.start_secs
                && (note.start_secs - prev.start_secs) < min_note_secs * 0.5
        });
        if stub {
            out.pop();
            out.push(note);
            continue;
        }
        if let Some(prev) = out.last_mut() {
            if (note.start_secs - prev.start_secs).abs() < 0.03 {
                // Simultaneous cluster: keep the stronger note.
                if score(&note) > score(prev) {
                    *prev = note;
                }
                continue;
            }
            if prev.end_secs > note.start_secs {
                prev.end_secs = note.start_secs;
            }
        }
        out.push(note);
    }
    out.retain(|n| n.duration_secs() >= min_note_secs);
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
    if pads.len() < 6 || lead.len() < 6 {
        return None;
    }
    // Evidence gate: only split on positive two-layer evidence. A single
    // wide-range instrument (solo lead, arp, pad voicings) must stay merged
    // — a wrong split audibly fragments one melody across two patches.
    let median_of = |ns: &[TranscribedNote]| -> f64 {
        let mut v: Vec<f64> = ns.iter().map(|n| n.duration_secs()).collect();
        v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        v[v.len() / 2]
    };
    let median_pitch_of = |ns: &[TranscribedNote]| -> i32 {
        let mut v: Vec<i32> = ns.iter().map(|n| i32::from(n.pitch)).collect();
        v.sort_unstable();
        v[v.len() / 2]
    };
    // Count shares (not duration-weighted: short lead notes against long
    // chord pads would never reach a duration share threshold).
    let pad_share = pads.len() as f64 / notes.len().max(1) as f64;
    let lead_share = lead.len() as f64 / notes.len().max(1) as f64;
    let pitch_gap = (median_pitch_of(&lead) - median_pitch_of(&pads)).abs();
    let (pad_med_dur, lead_med_dur) = (median_of(&pads), median_of(&lead));
    let dur_ratio_ok = lead_med_dur > 0.0 && pad_med_dur / lead_med_dur >= 1.8;
    if pad_share >= 0.20 && lead_share >= 0.20 && pitch_gap >= 7 && dur_ratio_ok {
        Some((pads, lead))
    } else {
        None
    }
}

fn pitch_for(midi_offset: u8, pitch_index: usize) -> u8 {
    let pitch = u16::from(midi_offset).saturating_add(pitch_index as u16);
    pitch.min(127) as u8
}

/// Compare a piano fundamental with both neighbouring semitones over
/// overlapping windows. Follow a ringing string until it fades, another
/// key dominates, or the same key is struck again.
pub(super) fn follow_piano_releases(
    notes: &mut [TranscribedNote],
    samples: &[f32],
    cancel: &AtomicBool,
) -> super::Result<()> {
    let mut next = [samples.len(); 128];
    for note in notes.iter_mut().rev() {
        check_cancelled(cancel)?;
        let pitch = note.pitch.min(127) as usize;
        let start = ((note.start_secs * 22050.) as usize).min(samples.len());
        let end = ((note.end_secs * 22050.) as usize).min(samples.len());
        let limit = next[pitch].min(end + 33075);
        next[pitch] = start;
        let freq = 440. * 2f64.powf((pitch as f64 - 69.) / 12.);
        let width = ((22050. * 22. / freq) as usize).clamp(1024, 4096);
        if start + width > limit || end + 441 >= limit {
            continue;
        }
        let level = |pos: usize, offset: f64| {
            let coeff =
                2. * (std::f64::consts::TAU * freq * 2f64.powf(offset / 12.) / 22050.).cos();
            let (mut a, mut b) = (0., 0.);
            for &x in &samples[pos..pos + width] {
                (a, b) = (f64::from(x) + coeff * a - b, a);
            }
            (a * a + b * b - coeff * a * b).max(0.)
        };
        let floor = (level(start, 0.) * 0.015).max(1e-6);
        let mut pos = end.saturating_sub(width / 2).max(start);
        while pos + width <= limit {
            let power = level(pos, 0.);
            if power < floor || power < 2. * level(pos, -1.).max(level(pos, 1.)) {
                break;
            }
            note.end_secs = note.end_secs.max((pos + width / 2) as f64 / 22050.);
            pos += 441;
        }
    }
    Ok(())
}

/// Blend attack energy at the detected fundamental with model strength.
/// A pitch-selective measurement prevents a simultaneous loud chord from
/// assigning the same velocity to every voice. Normalize within this stem.
fn refine_dynamics(notes: &mut [TranscribedNote], samples: &[f32]) {
    let mut levels = Vec::with_capacity(notes.len());
    let mut peak = 0.0_f32;
    for n in notes.iter() {
        let start = ((n.start_secs * 22050.) as usize).min(samples.len());
        let end = ((n.end_secs * 22050.) as usize)
            .min(samples.len())
            .min(start + 1764);
        let freq = 440.0 * 2.0_f64.powf((f64::from(n.pitch) - 69.) / 12.);
        let coeff = 2.0 * (std::f64::consts::TAU * freq / 22050.).cos();
        let (mut a, mut b) = (0., 0.);
        for &x in &samples[start..end] {
            (a, b) = (f64::from(x) + coeff * a - b, a);
        }
        let level =
            ((a * a + b * b - coeff * a * b).max(0.).sqrt() / (end - start).max(1) as f64) as f32;
        peak = peak.max(level);
        levels.push(level);
    }
    if peak > 1e-6 {
        for (n, level) in notes.iter_mut().zip(levels) {
            let attack = 127. * (level / peak).sqrt();
            n.velocity = (0.45 * f32::from(n.velocity) + 0.55 * attack)
                .round()
                .clamp(1., 127.) as u8;
        }
    }
}

fn push_note(
    notes: &mut Vec<TranscribedNote>,
    pitch: u8,
    start_secs: f64,
    end_secs: f64,
    mean_act: f64,
    min_secs: f64,
) {
    if !start_secs.is_finite() || !end_secs.is_finite() || end_secs - start_secs < min_secs {
        return;
    }
    let mean = if mean_act.is_finite() {
        mean_act.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let velocity = (1.0 + 126.0 * mean).round().clamp(1.0, 127.0) as u8;
    notes.push(TranscribedNote {
        pitch: pitch.min(127),
        velocity,
        start_secs,
        end_secs,
        confidence: Some(mean as f32),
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
            warning: None,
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
        StemKind::Drums => {
            let (notes, warning) = transcribe_drums_auto(audio, config, cancel, progress)?;
            Ok(MelodicOutput {
                notes,
                control_events: Vec::new(),
                warning,
            })
        }
        _ => melodic.transcribe_stem_melodic(kind, audio, config, cancel, progress),
    }
}

/// Repairs two decoder habits on a sung line. A held note is split into
/// back-to-back fragments at vibrato swings, and the slide into a pitch
/// becomes a short note one or two semitones away. Same-pitch fragments
/// merge unless loudness dips at the boundary (a consonant or breath marks
/// a new syllable). A note under 200 ms joins a longer neighbour it touches.
/// On ten Children's Song Dataset songs this raised note F1 from 0.39 to 0.63
/// (tuning half) and from 0.33 to 0.56 (held-out half).
pub(crate) fn consolidate_sung_notes(
    notes: Vec<TranscribedNote>,
    mono: &[f32],
    sample_rate: u32,
) -> Vec<TranscribedNote> {
    const HOP_SECS: f64 = 0.01;
    const JOIN_GAP: f64 = 0.035;
    const DIP_RATIO: f32 = 0.5;
    const GLIDE_MAX_SECS: f64 = 0.2;
    if notes.len() < 2 || sample_rate == 0 {
        return notes;
    }
    let hop = ((f64::from(sample_rate) * HOP_SECS).round() as usize).max(1);
    // The exact hop: 220 samples at 22.05 kHz is 9.977 ms, not 10.
    let hop_secs = hop as f64 / f64::from(sample_rate);
    let envelope: Vec<f32> = mono
        .chunks(hop)
        .map(|c| (c.iter().map(|x| x * x).sum::<f32>() / c.len() as f32).sqrt())
        .collect();
    let window = |a: f64, b: f64| -> &[f32] {
        let i = ((a.max(0.0) / hop_secs) as usize).min(envelope.len());
        let j = ((b.max(0.0) / hop_secs) as usize)
            .max(i + 1)
            .min(envelope.len());
        &envelope[i.min(j)..j]
    };
    let peak = |w: &[f32]| w.iter().copied().fold(0.0_f32, f32::max);
    let new_syllable = |prev_start: f64, boundary: f64| {
        let low = window(boundary - 0.06, boundary + 0.03);
        let left = window(prev_start.max(boundary - 0.15), boundary - 0.02);
        let right = window(boundary, boundary + 0.15);
        !low.is_empty()
            && !left.is_empty()
            && !right.is_empty()
            && low.iter().copied().fold(f32::INFINITY, f32::min)
                < DIP_RATIO * peak(left).min(peak(right))
    };
    let sort = |notes: &mut Vec<TranscribedNote>| {
        notes.sort_by(|a, b| {
            a.start_secs
                .total_cmp(&b.start_secs)
                .then(a.end_secs.total_cmp(&b.end_secs))
                .then(a.pitch.cmp(&b.pitch))
        });
    };
    let merge = |mut notes: Vec<TranscribedNote>| {
        sort(&mut notes);
        let mut out: Vec<TranscribedNote> = Vec::with_capacity(notes.len());
        for note in notes {
            let recent = out.len().saturating_sub(6);
            let prev = (recent..out.len()).rev().find(|&k| {
                out[k].pitch == note.pitch && note.start_secs - out[k].end_secs <= JOIN_GAP
            });
            if let Some(k) = prev
                && !new_syllable(out[k].start_secs, note.start_secs)
            {
                let prev = &mut out[k];
                prev.end_secs = prev.end_secs.max(note.end_secs);
                prev.velocity = prev.velocity.max(note.velocity);
                prev.confidence = match (prev.confidence, note.confidence) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (a, b) => a.or(b),
                };
                continue;
            }
            out.push(note);
        }
        out
    };
    let mut notes = merge(notes);
    let mut dropped = vec![false; notes.len()];
    for i in 0..notes.len() {
        let short = notes[i];
        let length = short.duration_secs();
        if length >= GLIDE_MAX_SECS {
            continue;
        }
        let candidate = |j: usize, notes: &[TranscribedNote]| {
            let n = notes[j];
            j != i
                && !dropped[j]
                && (1..=2).contains(&n.pitch.abs_diff(short.pitch))
                && n.duration_secs() >= 1.5 * length
        };
        let near = i.saturating_sub(4)..(i + 5).min(notes.len());
        // Joining the previous note first scored better on held-out songs
        // (F1 0.556 against 0.521 when slides into the next note went first).
        if let Some(j) = near.clone().find(|&j| {
            candidate(j, &notes)
                && short.start_secs > notes[j].start_secs
                && short.start_secs <= notes[j].end_secs + 0.03
        }) {
            notes[j].end_secs = notes[j].end_secs.max(short.end_secs);
            dropped[i] = true;
        } else if let Some(j) = near.clone().find(|&j| {
            candidate(j, &notes)
                && short.start_secs < notes[j].start_secs
                && short.end_secs >= notes[j].start_secs - 0.03
        }) {
            notes[j].start_secs = short.start_secs;
            dropped[i] = true;
        }
    }
    let kept = notes
        .into_iter()
        .zip(dropped)
        .filter_map(|(n, d)| (!d).then_some(n))
        .collect();
    merge(kept)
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
        guitar: bool,
        audio: &AudioBuffer,
        config: &TranscriptionConfig,
        opts: &DecodeOptions,
        cancel: &AtomicBool,
        progress: &dyn Fn(f32),
    ) -> Result<MelodicOutput> {
        let downmix;
        let mono = if let [single] = audio.channels.as_slice() {
            single.as_slice()
        } else {
            downmix = audio.mono();
            &downmix
        };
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

            let activation = &mut note_frames[frame * PITCH_COUNT..(frame + 1) * PITCH_COUNT];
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
                    let hi = ((bin * 1.015).ceil() as usize).min(fft_size / 2 - 1);
                    let lo = ((bin * 0.985).floor() as usize).min(hi);
                    // A neighbouring pitch can share the skirt of a strong peak.
                    // Demand a distinct maximum inside the pitch band.
                    let magnitude = (lo.max(1)..=hi.min(spec.len() - 2))
                        .filter(|&b| {
                            pitch <= LOW_HIGH_SPLIT_MIDI
                                || spec[b] >= spec[b - 1] && spec[b] > spec[b + 1]
                        })
                        .fold(0.0_f32, |acc, b| acc.max(spec[b]))
                        * scale_norm;
                    *slot = magnitude;
                    local_peak = local_peak.max(magnitude);
                }
            }
            frame_peaks.push(local_peak);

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

        for (frame, activation) in note_frames
            .as_chunks_mut::<PITCH_COUNT>()
            .0
            .iter_mut()
            .enumerate()
        {
            check_cancelled(cancel)?;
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
            // Low band: adjacent semitones sit only ~3 bins apart in the
            // long window while its Hann main lobe spans ~4, so a bass note
            // leaks into both neighbours. Keep a low pitch only where it is
            // a spectral peak among its neighbours; attenuate the shoulders.
            {
                let snapshot = *activation;
                let low_count = usize::from(LOW_HIGH_SPLIT_MIDI - LOWEST_PITCH) + 1;
                for index in 0..low_count.min(PITCH_COUNT) {
                    let below = index.checked_sub(1).map_or(0.0, |i| snapshot[i]);
                    let above = snapshot.get(index + 1).copied().unwrap_or(0.0);
                    if snapshot[index] < below.max(above) {
                        activation[index] *= 0.3;
                    }
                }
            }
            // Cancel harmonic overtones from a snapshot (single application,
            // total subtraction capped per bin), gated on the stem options.
            if opts.suppress_harmonics {
                let snapshot = *activation;
                for base in 0..PITCH_COUNT {
                    let fund = snapshot[base];
                    if fund < 0.18 {
                        continue;
                    }
                    for &(interval, atten) in
                        &[(12_usize, 0.55_f32), (19, 0.35), (24, 0.30), (28, 0.22)]
                    {
                        if let Some(harm) = activation.get_mut(base + interval) {
                            // A plucked octave often has its own attack. Avoid cancelling
                            // the same upper string against several lower strings.
                            let sub = (fund * atten).min(snapshot[base + interval] * 0.9);
                            if guitar && snapshot[base + interval] > fund * 0.8 {
                                *harm = harm.min(snapshot[base + interval] - sub * 0.45);
                                continue;
                            }
                            *harm = (*harm - sub).max(0.0);
                        }
                    }
                }
            }
            for (pitch_index, &value) in activation.iter().enumerate() {
                let rise = (value - prev_activation[pitch_index]).max(0.0);
                // Low-band spectra refresh every 2nd hop, so per-frame rises
                // are half-rate: scale them up to the high band's cadence.
                let onset_scale = if LOWEST_PITCH + pitch_index as u8 <= LOW_HIGH_SPLIT_MIDI {
                    2.0
                } else {
                    1.0
                };
                onset_frames[frame * PITCH_COUNT + pitch_index] =
                    (rise * 2.8 * onset_scale).clamp(0.0, 1.0);
                prev_activation[pitch_index] = value;
            }
        }

        progress(1.0);
        let opts = DecodeOptions {
            onsets_from_rise: true,
            ..*opts
        };
        let mut notes = activations_to_notes_with_options(
            &note_frames,
            &onset_frames,
            n_frames,
            PITCH_COUNT,
            frame_secs,
            LOWEST_PITCH,
            config,
            &opts,
        );
        refine_low_onsets(&mut notes, mono, audio.sample_rate);
        if audio.sample_rate == 22050 && !opts.monophonic {
            refine_dynamics(&mut notes, mono);
        }
        let minimum = config.sanitized().min_note_secs;
        notes.retain(|n| n.duration_secs() >= minimum);
        Ok(MelodicOutput {
            notes,
            control_events: Vec::new(),
            warning: None,
        })
    }
}

/// Low notes are pitched from a 16,384-sample window (~0.74 s at
/// 22.05 kHz), centred on each frame, so their activation starts rising up
/// to half a window *before* the note sounds: unrefined, bass onsets land
/// 100-370 ms early. Pitch stays from the long window; timing comes from a
/// short (1,024-sample, ~46 ms) energy envelope: the strongest energy rise
/// between the detected start and half a long window later becomes the
/// onset. Notes without a clear rise (>= +3 dB) are left alone.
fn refine_low_onsets(notes: &mut [TranscribedNote], mono: &[f32], sample_rate: u32) {
    const ENV_HOP: usize = 256;
    const ENV_WIN: usize = 1_024;
    const MIN_RISE: f32 = 2.0; // energy ratio, +3 dB
    if sample_rate == 0 || mono.len() < ENV_WIN || notes.is_empty() {
        return;
    }
    let frames = mono.len() / ENV_HOP;
    let energy: Vec<f32> = (0..frames)
        .map(|f| {
            let start = (f * ENV_HOP).saturating_sub(ENV_WIN / 2);
            let end = (start + ENV_WIN).min(mono.len());
            mono[start..end].iter().map(|s| s * s).sum::<f32>() + 1e-9
        })
        .collect();
    let secs_per_frame = ENV_HOP as f64 / f64::from(sample_rate);
    // The long window's half span, scaled to this sample rate.
    let search = (FFT_SIZE_LOW / 2).div_ceil(ENV_HOP);
    for note in notes.iter_mut().filter(|n| n.pitch <= LOW_HIGH_SPLIT_MIDI) {
        let from = ((note.start_secs / secs_per_frame).round() as usize).max(1);
        let to = (from + search).min(frames);
        let latest = ((note.end_secs / secs_per_frame) as usize).min(to);
        let best = (from..latest)
            .map(|f| (f, energy[f] / energy[f - 1]))
            .max_by(|a, b| a.1.total_cmp(&b.1));
        if let Some((frame, rise)) = best
            && rise >= MIN_RISE
        {
            // The envelope window is centred: its rise peaks about a
            // quarter window before the sound's own onset.
            let onset = (frame as f64 + (ENV_WIN / 4) as f64 / ENV_HOP as f64) * secs_per_frame;
            if onset > note.start_secs && onset < note.end_secs - 0.02 {
                note.start_secs = onset;
            }
        }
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
        Ok(Self::run_with_options(
            false,
            audio,
            config,
            &DecodeOptions::default(),
            cancel,
            progress,
        )?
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
        Self::run_with_options(
            kind == StemKind::Guitar,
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

    let hop = (sample_rate as usize * 256 / 22050).max(1);
    const BANDS: usize = 5;
    let n_blocks = mono.len().div_ceil(hop);

    let mut dc = OnePoleState::new(sample_rate, 30.);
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
        let sample = sample - dc.step(sample);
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

        let b = index / hop;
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
    // Per-band LOCAL peaks (+/-4 s sliding max): a whole-track global peak
    // (one loud crash) must not silence quiet verses in that band.
    let win_blocks = ((4.0 * sample_rate as f64) / hop as f64).round() as usize;
    let mut local_peaks = vec![[0.0_f32; BANDS]; n_blocks];
    for band in 0..BANDS {
        let col: Vec<f32> = flux.iter().map(|e| e[band]).collect();
        let smax = sliding_window_max(&col, win_blocks);
        for block in 0..n_blocks {
            local_peaks[block][band] = smax[block];
        }
    }

    let thresh = 0.14 + 0.34 * config.onset_threshold;
    // Fixed ~45 ms refractory, independent of the melodic min-note setting
    // (which otherwise silently destroys hats/16ths at high slider values).
    let base_refract = (((0.045 * f64::from(sample_rate)) as usize) / hop).max(1);
    let refract = [
        base_refract,
        base_refract.max(4),
        base_refract,
        (base_refract * 3).max(12),
        (base_refract * 3 / 4).max(1),
    ];
    let open_hat_window = ((0.14 * f64::from(sample_rate)) as usize / hop).max(4);
    let crash_window = ((0.24 * f64::from(sample_rate)) as usize / hop).max(8);

    let mut last_hit: [Option<usize>; BANDS] = [None; BANDS];
    let mut notes = Vec::new();

    for block in 0..n_blocks {
        if block.is_multiple_of(32) {
            progress(block as f32 / n_blocks.max(1) as f32);
        }
        let start_secs = block as f64 * hop as f64 / f64::from(sample_rate);
        // Relative band peaks alone promote tiny leakage to a full hit on
        // isolated tracks. Compare the first two blocks of each attack.
        let next = (block + 1).min(n_blocks - 1);
        let sub = energies[block][0] + energies[next][0];
        let snap = snare_snap[block] + snare_snap[next];
        let body = snare_body[block] + snare_body[next];
        let bright = energies[block][4] + energies[next][4];
        // A resonant snare can leak strongly into the sub band.
        // Count cycles after the transient to distinguish its higher body.
        let kick_body = || {
            let start = ((block + 1) * hop).min(mono.len());
            let end = ((block + 4) * hop).min(mono.len());
            let mut low = OnePoleState::new(sample_rate, 120.);
            let mut low2 = OnePoleState::new(sample_rate, 100.);
            let mut dc = OnePoleState::new(sample_rate, 40.);
            let mut sign = 0.;
            let mut crossings = 0;
            for &x in &mono[start..end] {
                let y = low2.step(low.step(x - dc.step(x)));
                if y * sign < 0. {
                    crossings += 1;
                }
                sign = y;
            }
            crossings <= 9
        };
        // 1. Kick (36)
        if is_band_peak(
            &flux,
            block,
            0,
            local_peaks[block][0],
            means[0],
            thresh,
            last_hit[0],
            refract[0],
        ) && sub > snap * 3.0
            && sub > body * 0.35
            && kick_body()
        {
            last_hit[0] = Some(block);
            let ratio = (flux[block][0] / local_peaks[block][0]).sqrt();
            notes.push(drum_hit(36, ratio, start_secs, 0.14));
        }

        // 2. Snare (38) — require both body and snap wire energy so hats/kicks don't false-trigger.
        if is_band_peak(
            &flux,
            block,
            2,
            local_peaks[block][2],
            means[2],
            // The body/snap test below rejects cross-band leakage, so
            // allow softer snare transients under a loud backbeat.
            thresh * 0.85,
            last_hit[2],
            refract[2],
        ) && snare_snap[block] > 1e-7
            && body > snap * 0.18
            && snap > sub * 0.015
        {
            last_hit[2] = Some(block);
            let ratio = (flux[block][2] / local_peaks[block][2]).sqrt();
            notes.push(drum_hit(38, ratio, start_secs, 0.14));
        }

        // 3. Tom (41/45) — evaluated concurrently with kick/snare, but the
        // tom band must dominate both the kick sub-band (leakage proxy) and
        // the snare snap, or kick/snare hits read as toms.
        if is_band_peak(
            &flux,
            block,
            1,
            local_peaks[block][1],
            means[1],
            thresh * 1.25,
            last_hit[1],
            refract[1],
        ) && snare_snap[block] < energies[block][1] * 0.5
            && flux[block][1] > flux[block][0] * 0.5
            && energies[block][1] > energies[block][0] * 0.35
        {
            last_hit[1] = Some(block);
            let ratio = (flux[block][1] / local_peaks[block][1]).sqrt();
            let pitch = if energies[block][0] > energies[block][1] * 0.45 {
                41 // Low Tom
            } else {
                45 // Mid Tom
            };
            notes.push(drum_hit(pitch, ratio, start_secs, 0.16));
        }

        // 4. Crash (49) — strong high-mid burst with sustained wash.
        if is_band_peak(
            &flux,
            block,
            3,
            local_peaks[block][3],
            means[3],
            (thresh * 1.35).min(0.85),
            last_hit[3],
            refract[3],
        ) {
            let tail_idx = (block + crash_window).min(n_blocks - 1);
            let sustains = energies[tail_idx][3] > energies[block][3] * 0.18;
            if sustains {
                last_hit[3] = Some(block);
                let ratio = (flux[block][3] / local_peaks[block][3]).sqrt();
                notes.push(drum_hit(49, ratio, start_secs, 0.35));
            }
        }

        // 5. Hi-Hat (42 Closed / 46 Open) — fires concurrently with kick or snare!
        if is_band_peak(
            &flux,
            block,
            4,
            local_peaks[block][4],
            means[4],
            thresh * 0.95,
            last_hit[4],
            refract[4],
        ) && bright > sub * 0.00055
            && (sub > 10. * snap || bright > snap * 0.23)
        {
            // A snare produces broad-band noise. Require the bright
            // transient to decay faster than its body, or dominate it.
            let tail = (block + 3).min(n_blocks - 1);
            if body > snap * 0.5
                && sub < 10. * snap
                && energies[tail][4] * body > 1.1 * bright * snare_body[tail]
            {
                continue;
            }
            last_hit[4] = Some(block);
            let ratio = (flux[block][4] / local_peaks[block][4]).sqrt();
            // Open vs closed from the MEDIAN hat-band energy over
            // +60..140 ms (a single tail block is noise-dominated and
            // lands on the next 16th hat in dense patterns).
            let open_start =
                block + ((0.06 * f64::from(sample_rate)) / hop as f64).round() as usize;
            let open_end = (block + open_hat_window).min(n_blocks - 1);
            let open = if open_start < open_end {
                let mut tail: Vec<f32> = energies[open_start..=open_end]
                    .iter()
                    .map(|e| e[4])
                    .collect();
                tail.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                let median = tail[tail.len() / 2];
                median > energies[block][4] * 0.22
            } else {
                false
            };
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

/// Sliding-window maximum over `values` with the given radius (in samples),
/// via a monotonic deque — O(n).
fn sliding_window_max(values: &[f32], radius: usize) -> Vec<f32> {
    use std::collections::VecDeque;
    let mut out = vec![0.0_f32; values.len()];
    let mut dq: VecDeque<usize> = VecDeque::new();
    let mut right = 0_usize;
    for i in 0..values.len() {
        let target_right = (i + radius + 1).min(values.len());
        while right < target_right {
            while dq.back().is_some_and(|&b| values[b] <= values[right]) {
                dq.pop_back();
            }
            dq.push_back(right);
            right += 1;
        }
        while dq.front().is_some_and(|&b| b + radius < i) {
            dq.pop_front();
        }
        out[i] = values[dq.front().copied().unwrap_or(i)];
    }
    out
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
    // Ratio is threshold-relative (hits only exist above ~0.3), so rescale
    // above the floor: soft ghost hits can now be quiet.
    let scaled = ((ratio - 0.25) / 0.75).clamp(0.0, 1.0).powf(0.7);
    let velocity = (15.0 + 112.0 * scaled).round().clamp(1.0, 127.0) as u8;
    TranscribedNote {
        pitch,
        velocity,
        start_secs,
        end_secs: start_secs + dur_secs,
        confidence: Some(ratio.clamp(0., 1.)),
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
#[cfg_attr(not(feature = "onnx"), allow(dead_code))]
fn extract_contour_pitch_bends(
    notes: &[TranscribedNote],
    contour: &[f32],
    n_frames: usize,
    frame_secs: f64,
    midi_offset: u8,
    frame_times: Option<&[f64]>,
) -> Vec<(f64, MidiControlKind, i16)> {
    const BINS_PER_FRAME: usize = 264;
    if notes.is_empty() || contour.len() < n_frames * BINS_PER_FRAME || frame_secs <= 0.0 {
        return Vec::new();
    }
    let mut events: Vec<(f64, MidiControlKind, i16)> = Vec::new();
    let mut last_emitted: i16 = 0;
    let t_of = |frame: usize| -> f64 {
        match frame_times {
            Some(times) if frame < times.len() => times[frame],
            _ => frame as f64 * frame_secs,
        }
    };

    for (note_idx, note) in notes.iter().enumerate() {
        // A single channel bend lane cannot represent overlapping notes:
        // suppress bends for any note that overlaps another (upstream
        // drop_overlapping_pitch_bends behavior).
        let overlaps_other = notes.iter().enumerate().any(|(j, other)| {
            j != note_idx && other.start_secs < note.end_secs && note.start_secs < other.end_secs
        });
        if overlaps_other {
            continue;
        }
        let Some(pitch_idx) = note.pitch.checked_sub(midi_offset) else {
            continue;
        };
        let pitch_idx = usize::from(pitch_idx);
        if pitch_idx >= 88 {
            continue;
        }
        let center = pitch_idx * 3 + 1;
        let lo_bin = center.saturating_sub(15);
        let hi_bin = (center + 15).min(BINS_PER_FRAME - 1);
        let start_f = match frame_times {
            Some(times) => times.partition_point(|&t| t < note.start_secs),
            None => (note.start_secs / frame_secs).floor() as usize,
        }
        .min(n_frames);
        let end_f = match frame_times {
            Some(times) => times.partition_point(|&t| t <= note.end_secs),
            None => (note.end_secs / frame_secs).ceil() as usize,
        }
        .min(n_frames);
        if end_f <= start_f + 1 {
            continue;
        }

        let mut prev_bend = 0_i16;
        let mut last_emit_frame: Option<usize> = None;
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
            let min_interval_ok = last_emit_frame.is_none_or(|lf| frame.saturating_sub(lf) >= 2);
            if (bend.abs_diff(prev_bend) >= 200 && min_interval_ok)
                || (frame == start_f && bend.abs() >= 180)
            {
                events.push((t_of(frame), MidiControlKind::PitchBend, bend));
                prev_bend = bend;
                last_emitted = bend;
                last_emit_frame = Some(frame);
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

    pub struct BasicPitchTranscriber {
        last_note: Mutex<Option<String>>,
        /// Cached session, loaded once per transcriber (per pipeline run)
        /// instead of rebuilding + re-optimizing the graph per stem.
        session: Mutex<Option<ort::session::Session>>,
    }

    /// Basic Pitch outputs: (note activations, onset activations, pitch contour).
    type NoteOnsetContour = (Vec<f32>, Vec<f32>, Option<Vec<f32>>);

    impl Default for BasicPitchTranscriber {
        fn default() -> Self {
            Self {
                last_note: Mutex::new(None),
                session: Mutex::new(None),
            }
        }
    }

    /// Leading + trailing half-overlap padding. The trailing pad is what
    /// lets the last window cover the song's final ~174 ms.
    fn padded_input(mono: &[f32]) -> Vec<f32> {
        std::iter::once(vec![0.0; OVERLAP_SAMPLES / 2])
            .chain(std::iter::once(mono.to_vec()))
            .chain(std::iter::once(vec![0.0; OVERLAP_SAMPLES / 2]))
            .flatten()
            .collect()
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
            kind: StemKind,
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
            let mut session_guard = self
                .session
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if session_guard.is_none() {
                *session_guard = Some(super::super::stems::load_onnx_session(&model_path)?);
            }
            let session = session_guard.as_mut().expect("session just loaded");
            let input_name = session.inputs().first().map_or_else(
                || "serving_default_input_2:0".to_owned(),
                |input| input.name().to_owned(),
            );
            let mono = &audio.channels[0];
            let padded = padded_input(mono);

            let mut note_all: Vec<f32> = Vec::new();
            let mut onset_all: Vec<f32> = Vec::new();
            let mut contour_all: Vec<f32> = Vec::new();
            let mut frame_times: Vec<f64> = Vec::new();
            let needs_contour = DecodeOptions::for_stem(kind).extract_pitch_bend;
            let mut has_contour = false;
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
                if valid_contour.is_some() {
                    has_contour = true;
                }
                for frame in strip..frames_here - strip {
                    note_all.extend_from_slice(&note[frame * 88..(frame + 1) * 88]);
                    onset_all.extend_from_slice(&onset[frame * 88..(frame + 1) * 88]);
                    // Zero-fill invalid/missing contour windows so frame
                    // alignment is preserved (one bad window must not kill
                    // bends for the whole song).
                    if needs_contour {
                        match valid_contour {
                            Some(c) => {
                                contour_all.extend_from_slice(&c[frame * 264..(frame + 1) * 264]);
                            }
                            None => contour_all.extend(std::iter::repeat_n(0.0_f32, 264)),
                        }
                    }
                    // Sample-accurate time: window start + frame offset,
                    // minus the 3840-sample left pad. Without this, stitching
                    // (142 frames kept per 36164-sample hop) drifts later by
                    // ~8.5 ms per window.
                    let padded_pos = window_start + frame * BP_FFT_HOP;
                    frame_times.push((padded_pos as f64 - (OVERLAP_SAMPLES / 2) as f64) / 22_050.0);
                    total_frames += 1;
                }
                progress(0.3 + 0.7 * end as f32 / padded.len().max(1) as f32);
                if end >= padded.len() {
                    break;
                }
                window_start += HOP_SAMPLES;
            }

            let duration_secs = mono.len() as f64 / 22_050.0;
            let keep_by_time = frame_times.partition_point(|&t| t <= duration_secs);
            let keep = keep_by_time.min(total_frames);
            note_all.truncate(keep * 88);
            onset_all.truncate(keep * 88);
            contour_all.truncate(keep * 264);
            frame_times.truncate(keep);
            let frame_secs = BP_FFT_HOP as f64 / 22_050.0;
            // A piano attack should have an onset. Recovering notes from
            // residual energy alone turns ringing strings into repeated keys.
            let mut bp_opts = DecodeOptions::for_stem(kind);
            bp_opts.infer_onsets = true;
            bp_opts.residual_pass = kind != StemKind::Piano;
            // End pitched notes closer to the last supported frame. Preserve
            // the more forgiving release for a fading vocal.
            if bp_opts.end_scale >= 1.0 {
                bp_opts.end_scale = 1.15;
            }

            let mut notes = activations_to_notes_impl(
                &note_all,
                &onset_all,
                keep,
                88,
                frame_secs,
                LOWEST_PITCH,
                config,
                &bp_opts,
                Some(&frame_times),
            );
            super::refine_dynamics(&mut notes, mono);
            let control_events = if bp_opts.extract_pitch_bend && has_contour {
                extract_contour_pitch_bends(
                    &notes,
                    &contour_all,
                    keep,
                    frame_secs,
                    LOWEST_PITCH,
                    Some(&frame_times),
                )
            } else {
                Vec::new()
            };
            Ok(MelodicOutput {
                notes,
                control_events,
                warning: None,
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
            .unwrap_or(1);
        let onset_index = by_name("statefulpartitionedcall:2", "contour")
            .or_else(|| by_name("onset", "note"))
            .unwrap_or(2);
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
            match self.transcribe_onnx(audio, config, kind, cancel, progress) {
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
                    let note =
                        format!("Basic Pitch unavailable ({err}); built-in spectral fallback used");
                    *self
                        .last_note
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(note.clone());
                    // A failed neural load must not leave the spectral detector
                    // using thresholds calibrated for neural activations.
                    let fallback = config.relative_to(
                        TranscriptionConfig::import_defaults(kind),
                        TranscriptionConfig::default(),
                    );
                    let mut out = SpectralMelodicTranscriber
                        .transcribe_stem_melodic(kind, audio, &fallback, cancel, progress)?;
                    out.warning = Some(note);
                    Ok(out)
                }
            }
        }
    }

    pub fn local_melodic_transcriber() -> Box<dyn MelodicTranscriber> {
        Box::new(BasicPitchTranscriber::new())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn padded_input_keeps_a_trailing_half_overlap() {
            let mono = vec![0.25_f32; 39_990];
            let padded = padded_input(&mono);
            assert_eq!(padded.len(), 39_990 + OVERLAP_SAMPLES);
            assert!(
                padded[padded.len() - OVERLAP_SAMPLES / 2..]
                    .iter()
                    .all(|&s| s == 0.0),
                "trailing half-overlap must be silence"
            );
        }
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
pub const OAF_DRUMS_MODEL_SHA256: &str =
    "23d4b05ce7e9715bdb4396823d68bc886e8a958fa9f6266c0f7132b78098b521";
// GM pitches for the eight Onsets & Frames Drums outputs. Measured against
// MDB Drums annotations: output 5 fires on hi-hats (262 of 274 peaks), output 2
// on toms and kicks, output 6 on crashes. Outputs 3 and 7 stay at zero in this
// export, so their pitches are nominal.
#[cfg(feature = "onnx")]
const OAF_DRUM_PITCHES: [u8; 8] = [36, 38, 48, 53, 51, 42, 49, 75];
/// Hi-hat output index. Its activations are weaker than the other classes,
/// usually 0.05 to 0.3 on a clear hat, so it gets a lower threshold.
#[cfg(feature = "onnx")]
const OAF_HAT_INDEX: usize = 5;

/// Uses Magenta Onsets & Frames Drums ONNX when compiled with `--features onnx`,
/// falling back cleanly to the built-in multi-band drum detector on any error.
/// Returns `(notes, warning)` where `warning` is `Some` exactly when the
/// DSP fallback ran (the reason is included, never swallowed).
pub fn transcribe_drums_auto(
    audio: &AudioBuffer,
    config: &TranscriptionConfig,
    cancel: &AtomicBool,
    progress: &dyn Fn(f32),
) -> Result<(Vec<TranscribedNote>, Option<String>)> {
    #[cfg(feature = "onnx")]
    {
        match transcribe_drums_onnx(audio, config, cancel, progress) {
            Ok(mut notes) => {
                let dsp = transcribe_drums(audio, config, cancel, &|_| {})?;
                merge_dsp_hats(&mut notes, &dsp);
                Ok((notes, None))
            }
            Err(super::AudioToMidiError::Cancelled) => Err(super::AudioToMidiError::Cancelled),
            Err(err) => {
                let notes = transcribe_drums(audio, config, cancel, progress)?;
                Ok((
                    notes,
                    Some(format!(
                        "OAF drums unavailable ({err}); DSP drum detector used"
                    )),
                ))
            }
        }
    }
    #[cfg(not(feature = "onnx"))]
    {
        let notes = transcribe_drums(audio, config, cancel, progress)?;
        Ok((
            notes,
            Some(
                "OAF drums unavailable (ONNX disabled in this build); DSP drum detector used"
                    .to_owned(),
            ),
        ))
    }
}

/// First and end frame kept from one drum chunk: 1 s (100 frames) is
/// stripped from each interior seam, 1.9 s is kept per 2 s chunk, and the
/// final chunk keeps everything after its left strip.
#[cfg(any(feature = "onnx", test))]
fn drum_chunk_keep_range(start: usize, n_frames: usize, is_last: bool) -> (usize, usize) {
    let keep_start = if start == 0 { 0 } else { 100 };
    let keep_end = if is_last {
        n_frames
    } else {
        n_frames.min(1900)
    };
    (keep_start.min(n_frames), keep_end)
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
        // A custom override URL is trusted as-is (dev/self-hosted models);
        // the pinned default download is always verified.
        if std::env::var("OVERDAW_DRUMS_ONNX_URL")
            .ok()
            .is_none_or(|value| value.trim().is_empty())
        {
            Some(OAF_DRUMS_MODEL_SHA256)
        } else {
            None
        },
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

    let mut onset_all: Vec<f32> = Vec::new();
    let mut vel_all: Vec<f32> = Vec::new();
    let mut total_frames = 0_usize;
    let mut start = 0_usize;
    let expected_total = prepared.len() / 441 + 1;

    loop {
        check_cancelled(cancel)?;
        let end = (start + CHUNK_SAMPLES).min(prepared.len());
        let slice = &prepared[start..end];
        if slice.len() < 2_049 {
            // Too short to infer, but its duration still belongs to the
            // song: pad silence instead of silently truncating the tail.
            let tail = expected_total.saturating_sub(total_frames);
            onset_all.extend(std::iter::repeat_n(0.0_f32, tail * 8));
            vel_all.extend(std::iter::repeat_n(0.0_f32, tail * 8));
            total_frames = expected_total;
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
        let base_frame = start / 441;
        let is_last = end >= prepared.len();
        // Strip 1 s of overlap on each interior seam: keep 0..1900 on the
        // first chunk, 100..1900 on interior chunks, and 100..end on the
        // final chunk. Chunk starts advance by exactly 1800 frames, so the
        // kept ranges stay contiguous without duplicating seam frames.
        let (keep_start, keep_end) = drum_chunk_keep_range(start, n_frames, is_last);
        let first_global = base_frame.saturating_add(keep_start).min(expected_total);
        let gap = first_global.saturating_sub(total_frames);
        if gap > 0 {
            // A short previous chunk must not shift later hits: pad silence.
            onset_all.extend(std::iter::repeat_n(0.0_f32, gap * 8));
            vel_all.extend(std::iter::repeat_n(0.0_f32, gap * 8));
            total_frames = first_global;
        }
        for frame in keep_start..keep_end {
            let global = base_frame.saturating_add(frame);
            if global < total_frames {
                continue;
            }
            if global > total_frames {
                let gap = global - total_frames;
                onset_all.extend(std::iter::repeat_n(0.0_f32, gap * 8));
                vel_all.extend(std::iter::repeat_n(0.0_f32, gap * 8));
                total_frames = global;
            }
            onset_all.extend_from_slice(&onsets[frame * 8..(frame + 1) * 8]);
            vel_all.extend_from_slice(&vels[frame * 8..(frame + 1) * 8]);
            total_frames += 1;
        }
        progress(0.25 + 0.75 * end as f32 / prepared.len().max(1) as f32);
        if end >= prepared.len() {
            // Keep the full song length even when the final chunk was short.
            let expected = expected_total;
            let tail = expected.saturating_sub(total_frames);
            if tail > 0 {
                onset_all.extend(std::iter::repeat_n(0.0_f32, tail * 8));
                vel_all.extend(std::iter::repeat_n(0.0_f32, tail * 8));
                total_frames = expected;
            }
            break;
        }
        start += HOP_SAMPLES;
    }

    // Local peak-picking per drum class with refractory spacing.
    let threshold = config.onset_threshold.clamp(0.2, 0.85);
    let refract = ((0.045 * FRAMES_PER_SEC).round() as usize).max(2);
    let mut notes = Vec::new();
    for (drum_idx, &pitch) in OAF_DRUM_PITCHES.iter().enumerate() {
        let mut last: Option<usize> = None;
        for frame in 0..total_frames {
            let p = onset_all[frame * 8 + drum_idx];
            let class_threshold = if drum_idx == OAF_HAT_INDEX {
                (threshold * 0.15).max(0.03)
            } else {
                threshold
            };
            if p < class_threshold {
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
                confidence: Some(p.clamp(0., 1.)),
                pitch_bend: None,
            });
        }
    }
    // The tom output also answers most kicks. A tom hit on a kick is
    // almost always the kick: 133 tom hits for 10 real toms on MDB Drums,
    // 8 after this filter.
    let kicks: Vec<f64> = notes
        .iter()
        .filter(|n| n.pitch == OAF_DRUM_PITCHES[0])
        .map(|n| n.start_secs)
        .collect();
    notes.retain(|n| {
        n.pitch != OAF_DRUM_PITCHES[2] || !kicks.iter().any(|k| (k - n.start_secs).abs() <= 0.03)
    });
    sort_drum_hits(&mut notes);
    Ok(notes)
}

#[cfg(any(feature = "onnx", test))]
fn sort_drum_hits(notes: &mut [TranscribedNote]) {
    notes.sort_by(|a, b| {
        a.start_secs
            .partial_cmp(&b.start_secs)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.pitch.cmp(&b.pitch))
    });
}

/// Adds the band-split detector's hi-hats where the model found none within
/// 50 ms. The model misses most quiet or dense hats; on MDB Drums this
/// raised hi-hat F1 from 0.39 to 0.63 without changing kick or snare.
#[cfg(any(feature = "onnx", test))]
fn merge_dsp_hats(model: &mut Vec<TranscribedNote>, dsp: &[TranscribedNote]) {
    let is_hat = |p: u8| matches!(p, 42 | 44 | 46);
    let model_hats: Vec<f64> = model
        .iter()
        .filter(|n| is_hat(n.pitch))
        .map(|n| n.start_secs)
        .collect();
    model.extend(dsp.iter().copied().filter(|n| {
        is_hat(n.pitch) && !model_hats.iter().any(|t| (t - n.start_secs).abs() <= 0.05)
    }));
    sort_drum_hits(model);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    #[test]
    fn sung_fragments_merge_unless_loudness_dips() {
        let note = |pitch, start_secs, end_secs| TranscribedNote {
            pitch,
            velocity: 80,
            start_secs,
            end_secs,
            confidence: None,
            pitch_bend: None,
        };
        // 3 s at 1 kHz: steady, except silence from 1.00 to 1.05 s.
        let sr = 1_000;
        let mono: Vec<f32> = (0..3 * sr)
            .map(|i| {
                if (1_000..1_050).contains(&i) {
                    0.0
                } else {
                    0.5
                }
            })
            .collect();
        let notes = vec![
            note(60, 0.10, 0.40), // vibrato split: merges with the next
            note(60, 0.40, 0.70),
            note(64, 0.70, 1.00), // new syllable after the dip: stays apart
            note(64, 1.05, 1.40),
            note(66, 1.40, 1.50), // touches 64: joins it as a fall
            note(67, 1.50, 1.95),
            note(71, 1.95, 2.05), // slide into 72: absorbed
            note(72, 2.05, 2.60),
        ];
        let got: Vec<(u8, f64, f64)> = consolidate_sung_notes(notes, &mono, sr as u32)
            .iter()
            .map(|n| (n.pitch, n.start_secs, n.end_secs))
            .collect();
        assert_eq!(
            got,
            vec![
                (60, 0.10, 0.70),
                (64, 0.70, 1.00),
                (64, 1.05, 1.50),
                (67, 1.50, 1.95),
                (72, 1.95, 2.60)
            ]
        );
    }

    #[test]
    fn dsp_hats_fill_only_where_the_model_has_none() {
        let hit = |pitch, start_secs| TranscribedNote {
            pitch,
            velocity: 90,
            start_secs,
            end_secs: start_secs + 0.1,
            confidence: None,
            pitch_bend: None,
        };
        let mut model = vec![hit(36, 0.0), hit(42, 0.5)];
        let dsp = [hit(36, 0.25), hit(42, 0.52), hit(46, 1.0), hit(38, 1.0)];
        merge_dsp_hats(&mut model, &dsp);
        let got: Vec<(u8, f64)> = model.iter().map(|n| (n.pitch, n.start_secs)).collect();
        assert_eq!(got, vec![(36, 0.0), (42, 0.5), (46, 1.0)]);
    }

    #[test]
    fn aligned_notes_shift_by_full_phase_and_clamp_pickups() {
        // Beat 1 at 0.40 s, 120 BPM (0.5 s per beat, 960 ticks). A stem
        // whose earliest notes are pickups must take the same full
        // shift as a later-entering stem: a pickup crossing beat 1
        // clamps to tick 0, a pickup lying wholly before beat 1 is
        // dropped (no 1-tick phantom at tick 0), and the 1.20 s note
        // lands at 0.80 s = 1536 ticks in both stems.
        let tempo = daw_core::TempoMap::constant(120.0);
        let stem_a = vec![
            TranscribedNote {
                pitch: 60,
                velocity: 100,
                start_secs: 0.05,
                end_secs: 0.55,
                confidence: None,
                pitch_bend: None,
            },
            TranscribedNote {
                pitch: 62,
                velocity: 100,
                start_secs: 0.05,
                end_secs: 0.30,
                confidence: None,
                pitch_bend: None,
            },
            TranscribedNote {
                pitch: 64,
                velocity: 100,
                start_secs: 1.20,
                end_secs: 1.45,
                confidence: None,
                pitch_bend: None,
            },
        ];
        let stem_b = vec![TranscribedNote {
            pitch: 40,
            velocity: 100,
            start_secs: 1.20,
            end_secs: 1.45,
            confidence: None,
            pitch_bend: None,
        }];
        let notes_a = notes_to_midi_notes_aligned(&stem_a, &tempo, 0.40, 0.0);
        let notes_b = notes_to_midi_notes_aligned(&stem_b, &tempo, 0.40, 0.0);
        assert!(
            notes_a.iter().all(|n| n.0 != 62),
            "wholly pre-beat pickup is dropped, not clamped to a phantom: {notes_a:?}"
        );
        assert_eq!(notes_a[0].0, 60);
        assert_eq!(
            notes_a[0].2, 0,
            "partial pickup clamps to tick 0, not padded"
        );
        assert_eq!(notes_a[1].2, 1536);
        assert_eq!(notes_b[0].2, 1536, "both stems share one global shift");
    }

    #[test]
    fn aligned_notes_trim_same_pitch_behind_chord_tones() {
        // Overlapping same-pitch notes separated by another pitch in the
        // chord: the second MIDI 60 must trim the first, even though it
        // is not the last entry in sort order.
        let tempo = daw_core::TempoMap::constant(120.0);
        let stem = vec![
            TranscribedNote {
                pitch: 60,
                velocity: 100,
                start_secs: 0.0,
                end_secs: 1.0,
                confidence: None,
                pitch_bend: None,
            },
            TranscribedNote {
                pitch: 64,
                velocity: 100,
                start_secs: 0.1,
                end_secs: 0.3,
                confidence: None,
                pitch_bend: None,
            },
            TranscribedNote {
                pitch: 60,
                velocity: 90,
                start_secs: 0.5,
                end_secs: 1.0,
                confidence: None,
                pitch_bend: None,
            },
        ];
        let notes = notes_to_midi_notes_aligned(&stem, &tempo, 0.0, 0.0);
        let first = notes.iter().find(|n| n.0 == 60).expect("MIDI 60 present");
        assert_eq!(first.2 + first.3, 960, "first note trimmed at second start");
    }

    #[test]
    fn melodic_presets_respect_minimum_length() {
        for kind in StemKind::ALL.into_iter().filter(|k| k.is_melodic()) {
            let opts = DecodeOptions::for_stem(kind);
            let decode = |min_note_secs| {
                activations_to_notes_with_options(
                    &[0.95; 10],
                    &[1., 0., 0., 0., 0., 0., 0., 0., 0., 0.],
                    10,
                    1,
                    0.01,
                    48,
                    &TranscriptionConfig {
                        min_note_secs,
                        ..Default::default()
                    },
                    &opts,
                )
            };
            assert_eq!(decode(0.05).len(), 1, "{kind:?}");
            assert!(decode(0.2).is_empty(), "{kind:?}");
        }
    }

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
        // Velocity derives from the MEAN frame activation over the note
        // ((0.6*5 + 0.8)/6), not the onset spike.
        let mean_act = (0.6 * 5.0 + 0.8) / 6.0;
        assert_eq!(n.velocity, (1.0_f32 + 126.0 * mean_act).round() as u8);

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
            confidence: None,
            pitch_bend: None,
        }];
        let straight = notes_to_midi_notes(&notes, 120.0, false);
        assert_eq!(straight[0].2, 979);
        let quantized = notes_to_midi_notes(&notes, 120.0, true);
        assert_eq!(quantized[0].2, 960, "start snapped to the 16th grid");
        assert!(quantized[0].3 >= 120, "minimum 32nd duration");
        assert_eq!(quantized[0].0, 60);

        // Degenerate spans are filtered out (no phantom notes at tick 0);
        // out-of-range pitch/velocity on a valid note still clamp.
        let degenerate = vec![TranscribedNote {
            pitch: 200,
            velocity: 0,
            start_secs: 0.5,
            end_secs: 0.5,
            confidence: None,
            pitch_bend: None,
        }];
        for quantize in [false, true] {
            let out = notes_to_midi_notes(&degenerate, 120.0, quantize);
            assert!(out.is_empty(), "degenerate note filtered: {out:?}");
        }
        let clamped = vec![TranscribedNote {
            pitch: 200,  // clamped to 127
            velocity: 0, // clamped to 1
            start_secs: 0.5,
            end_secs: 0.56,
            confidence: None,
            pitch_bend: None,
        }];
        for quantize in [false, true] {
            let out = notes_to_midi_notes(&clamped, 120.0, quantize);
            assert_eq!(out.len(), 1);
            assert_eq!(out[0].0, 127);
            assert_eq!(out[0].1, 1);
            assert!(out[0].3 >= 60, "duration {}", out[0].3);
        }
    }

    #[test]
    fn spectral_bass_sustained_low_sine_triggers_at_defaults() {
        // Regression: low pitches (MIDI <= 57) use the 16384 FFT updated
        // every 2nd hop, which historically never crossed the default
        // onset threshold for sustained tones.
        let sr = 22_050_u32;
        let frames = (sr * 2) as usize;
        let mono: Vec<f32> = (0..frames)
            .map(|i| 0.5 * (2.0 * std::f32::consts::PI * 55.0 * i as f32 / sr as f32).sin())
            .collect();
        let audio = AudioBuffer::new(sr, vec![mono]);
        let cancel = AtomicBool::new(false);
        let out = SpectralMelodicTranscriber
            .transcribe_stem_melodic(
                StemKind::Bass,
                &audio,
                &TranscriptionConfig::default(),
                &cancel,
                &|_| {},
            )
            .unwrap();
        assert!(
            out.notes
                .iter()
                .any(|n| (32..=34).contains(&(n.pitch as i32))),
            "55 Hz (MIDI 33) sustained tone detected at defaults: {:?}",
            out.notes
        );
    }

    #[test]
    fn tempo_and_phase_from_click_train() {
        // Clicks at 90 BPM starting 0.37 s in, 12 s long.
        let sr = 44_100_u32;
        let secs = 12.0_f64;
        let mut mono = vec![0.0_f32; (sr as f64 * secs) as usize];
        let period = 60.0 / 90.0;
        let mut t = 0.37_f64;
        while t < secs {
            let idx = (t * sr as f64) as usize;
            for (off, amp) in [(0_usize, 0.9_f32), (10, 0.5), (20, 0.25)] {
                if idx + off < mono.len() {
                    mono[idx + off] += amp * (if off == 0 { 1.0 } else { -0.5 });
                }
            }
            t += period;
        }
        let audio = AudioBuffer::new(sr, vec![mono]);
        let (bpm, phase) = estimate_tempo_and_phase(&audio).expect("tempo estimated");
        assert!((bpm - 90.0).abs() < 1.5, "bpm {bpm}");
        let phase_err = (phase - 0.37).abs().min((phase + period - 0.37).abs());
        assert!(phase_err < 0.03, "phase {phase} (err {phase_err})");
    }

    #[test]
    fn split_other_layers_rejects_single_wide_layer() {
        let mk = |pitch: u8, start: f64, dur: f64| TranscribedNote {
            pitch,
            velocity: 90,
            start_secs: start,
            end_secs: start + dur,
            confidence: None,
            pitch_bend: None,
        };
        // Pure wide-range arp: all short notes — must not split.
        let arp: Vec<_> = (0..24)
            .map(|i| mk(55 + (i % 12) as u8, i as f64 * 0.13, 0.1))
            .collect();
        assert!(split_other_layers(&arp).is_none(), "pure arp stays merged");
        // Pure sustained pad chords: all long — must not split.
        let pad: Vec<_> = (0..8)
            .flat_map(|i| {
                [48_u8, 52, 55, 59]
                    .iter()
                    .map(move |&p| mk(p, i as f64 * 2.0, 1.8))
                    .collect::<Vec<_>>()
            })
            .collect();
        assert!(split_other_layers(&pad).is_none(), "pure pad stays merged");
        // Genuine two layers: low long pad + high short lead.
        let mut mixed = pad.clone();
        for i in 0..16 {
            mixed.push(mk(72 + (i % 5) as u8, i as f64 * 0.5 + 0.1, 0.18));
        }
        assert!(
            split_other_layers(&mixed).is_some(),
            "pad + lead evidence splits"
        );
    }

    #[test]
    fn chord_doublings_survive_polyphonic_decode() {
        // C-major voicing with octave/fifth doublings at equal velocity:
        // harmonic pruning must not delete the doublings (velocity ratio
        // gate) and both doublings must be retained.
        let (frames, pitches) = (40_usize, 88_usize);
        let mut note = vec![0.0_f32; frames * pitches];
        let mut onset = vec![0.0_f32; frames * pitches];
        for &midi in &[48_u8, 55, 60, 64, 67, 72] {
            let idx = usize::from(midi - 21);
            for f in 2..20 {
                note[f * pitches + idx] = 0.6;
            }
            onset[2 * pitches + idx] = 0.9;
        }
        let notes = activations_to_notes_with_options(
            &note,
            &onset,
            frames,
            pitches,
            0.025,
            21,
            &TranscriptionConfig::default(),
            &DecodeOptions::for_stem(StemKind::Piano),
        );
        let got: Vec<u8> = notes.iter().map(|n| n.pitch).collect();
        for want in [48_u8, 55, 60, 64, 67, 72] {
            assert!(got.contains(&want), "chord tone {want} retained: {got:?}");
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
        use super::basic_pitch_impl::{HOP_SAMPLES, OVERLAP_SAMPLES, WINDOW_SAMPLES};
        assert_eq!(WINDOW_SAMPLES, 43_844);
        assert_eq!(OVERLAP_SAMPLES, 30 * 256);
        assert_eq!(HOP_SAMPLES, 43_844 - 7_680);
        assert_eq!(HOP_SAMPLES, 36_164);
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
            confidence: None,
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
    fn contour_bends_use_fractional_frame_times() {
        // Audit #7: deriving frames from `secs / frame_secs` ignored the
        // stitched frame_times, so long songs read bends from the wrong
        // (later) part of the contour.
        let frames = 300_usize;
        let mut contour = vec![0.0_f32; frames * 264];
        let note = TranscribedNote {
            pitch: 60,
            velocity: 100,
            start_secs: 2.0,
            end_secs: 2.1,
            confidence: None,
            pitch_bend: None,
        };
        let center = 60 * 3 + 1 + 15;
        for frame in 100..106 {
            contour[frame * 264 + center] = 1.0;
        }
        // 20 ms per frame instead of the nominal 10 ms.
        let times: Vec<f64> = (0..frames).map(|i| i as f64 * 0.02).collect();
        let events = extract_contour_pitch_bends(&[note], &contour, frames, 0.01, 0, Some(&times));
        assert!(!events.is_empty());
        for (secs, kind, value) in events {
            if kind == MidiControlKind::PitchBend && value != 0 {
                assert!(
                    (2.0..=2.1).contains(&secs),
                    "bend emitted at {secs}, outside the note (frame_times ignored)"
                );
            }
        }
    }

    #[test]
    fn drum_chunk_bounds_strip_one_second_per_interior_seam() {
        // Audit #15: interior seams kept overlap frames / duplicated hits.
        assert_eq!(drum_chunk_keep_range(0, 2_001, false), (0, 1_900));
        assert_eq!(drum_chunk_keep_range(793_800, 1_799, false), (100, 1_799));
        assert_eq!(drum_chunk_keep_range(793_800, 1_799, true), (100, 1_799));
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
