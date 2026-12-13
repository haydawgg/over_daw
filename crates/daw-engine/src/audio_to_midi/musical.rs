use daw_core::{TempoPoint, clamp_bpm, normalize_tempo_points};

use super::{AudioBuffer, StemKind, StemTranscription, TranscribedNote};

const NOTE_NAMES: [&str; 12] = [
    "C", "C♯", "D", "E♭", "E", "F", "F♯", "G", "A♭", "A", "B♭", "B",
];

// Krumhansl-Schmuckler pitch-class key profiles.
const MAJOR_PROFILE: [f64; 12] = [
    6.35, 2.23, 3.48, 2.33, 4.38, 4.09, 2.52, 5.19, 2.39, 3.66, 2.29, 2.88,
];
const MINOR_PROFILE: [f64; 12] = [
    6.33, 2.68, 3.52, 5.38, 2.60, 3.53, 2.54, 4.75, 3.98, 2.69, 3.34, 3.17,
];
const MAJOR_SCALE: [u8; 7] = [0, 2, 4, 5, 7, 9, 11];
const MINOR_SCALE: [u8; 7] = [0, 2, 3, 5, 7, 8, 10];

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KeyEstimate {
    pub root: u8,
    pub minor: bool,
    pub confidence: f32,
    /// Absolute K-S correlation of the winning key (prune gate uses this).
    pub correlation: f32,
    /// Margin over the runner-up key (prune gate uses this; ties refuse).
    pub margin: f32,
}

impl KeyEstimate {
    #[must_use]
    pub fn label(self) -> String {
        let name = NOTE_NAMES[usize::from(self.root % 12)];
        if self.minor {
            format!("{name} Minor")
        } else {
            format!("{name} Major")
        }
    }

    #[must_use]
    pub fn contains_pitch(self, pitch: u8) -> bool {
        let degree = (pitch % 12 + 12 - (self.root % 12)) % 12;
        if self.minor {
            // Allow harmonic/melodic minor leading tone (11) as musical.
            MINOR_SCALE.contains(&degree) || degree == 11
        } else {
            MAJOR_SCALE.contains(&degree)
        }
    }
}

/// Estimates the global musical key across all melodic stems via Krumhansl-Schmuckler correlation.
#[must_use]
pub fn detect_key(stems: &[StemTranscription]) -> Option<KeyEstimate> {
    let mut hist = [0.0_f64; 12];
    let mut total = 0.0_f64;
    for stem in stems {
        if stem.kind == StemKind::Drums || stem.role.is_drum() {
            continue;
        }
        let stem_weight = match stem.kind {
            StemKind::Bass => 1.8,
            StemKind::Piano | StemKind::Guitar => 1.25,
            StemKind::Vocals => 0.9,
            StemKind::Other => 1.0,
            StemKind::Drums => 0.0,
        };
        for note in &stem.notes {
            let w = stem_weight
                * note.duration_secs().clamp(0.05, 2.0)
                * (f64::from(note.velocity) / 127.0);
            hist[usize::from(note.pitch % 12)] += w;
            total += w;
        }
    }
    if total < 0.5 {
        return None;
    }

    let corr = |profile: &[f64; 12], root: usize| -> f64 {
        let mean_x = hist.iter().sum::<f64>() / 12.0;
        let mean_y = profile.iter().sum::<f64>() / 12.0;
        let mut num = 0.0;
        let mut dx2 = 0.0;
        let mut dy2 = 0.0;
        for pc in 0..12 {
            let x = hist[(pc + root) % 12] - mean_x;
            let y = profile[pc] - mean_y;
            num += x * y;
            dx2 += x * x;
            dy2 += y * y;
        }
        if dx2 <= 1e-12 || dy2 <= 1e-12 {
            -1.0
        } else {
            num / (dx2 * dy2).sqrt()
        }
    };

    let mut best = (0_u8, false, f64::NEG_INFINITY);
    let mut second = f64::NEG_INFINITY;
    for root in 0..12_usize {
        for (minor, profile) in [(false, &MAJOR_PROFILE), (true, &MINOR_PROFILE)] {
            let score = corr(profile, root);
            if score > best.2 {
                second = best.2;
                best = (root as u8, minor, score);
            } else if score > second {
                second = score;
            }
        }
    }
    if best.2 <= 0.15 {
        return None;
    }
    let margin = (best.2 - second).max(0.0);
    let confidence = ((best.2 * 0.7 + margin * 1.5) as f32).clamp(0.0, 1.0);
    Some(KeyEstimate {
        root: best.0,
        minor: best.1,
        confidence,
        correlation: best.2 as f32,
        margin: margin as f32,
    })
}

/// Remove quiet copies only when pitch, attack and release agree. Similar-level
/// unisons, independently articulated lines and intentional same-stem layers stay.
pub(super) fn remove_stem_bleed(stems: &mut [StemTranscription]) -> usize {
    let mut removed = 0;
    for index in 0..stems.len() {
        let (before, rest) = stems.split_at_mut(index);
        let (stem, after) = rest.split_first_mut().unwrap();
        if stem.is_drum {
            continue;
        }
        let count = stem.notes.len();
        stem.notes.retain(|n| {
            !before.iter().chain(after.iter()).any(|other| {
                if other.is_drum
                    || other.kind == stem.kind
                    || other.profile.rms_db < stem.profile.rms_db + 9.0
                {
                    return false;
                }
                let start = other
                    .notes
                    .partition_point(|m| m.start_secs < n.start_secs - 0.035);
                other.notes[start..]
                    .iter()
                    .take_while(|m| m.start_secs <= n.start_secs + 0.035)
                    .any(|m| {
                        n.pitch == m.pitch
                            && (n.end_secs - m.end_secs).abs() <= 0.08
                            && (other.profile.rms_db >= stem.profile.rms_db + 18.0
                                || n.velocity <= m.velocity)
                    })
            })
        });
        if count != stem.notes.len() {
            // Keep reset events at retained note ends, never a removed note's bend.
            stem.control_events.retain(|&(time, kind, value)| {
                if kind != daw_core::MidiControlKind::PitchBend {
                    return true;
                }
                let stop = stem.notes.partition_point(|n| n.start_secs <= time);
                stop > 0
                    && (time < stem.notes[stop - 1].end_secs
                        || (value == 0 && time == stem.notes[stop - 1].end_secs))
            });
            removed += count - stem.notes.len();
        }
    }
    removed
}

/// Softly prunes isolated, short, low-velocity out-of-key bleed glitches while keeping real
/// chromatic passing notes and intentional blue notes intact.
pub fn cleanup_melodic_notes(
    kind: StemKind,
    notes: &mut Vec<TranscribedNote>,
    key: Option<KeyEstimate>,
    prune_out_of_key_bleed: bool,
) {
    if notes.is_empty() {
        return;
    }
    notes.sort_by(|a, b| {
        a.start_secs
            .partial_cmp(&b.start_secs)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.pitch.cmp(&b.pitch))
    });

    // Durations before step 1 truncation (prune judges these, so a
    // truncated fragment of a long note is not mistaken for a glitch).
    let orig_durs: Vec<(f64, u8, f64)> = notes
        .iter()
        .map(|n| (n.start_secs, n.pitch, n.duration_secs()))
        .collect();

    // 1. Clean tiny same-pitch overlaps (<25 ms).
    for i in 0..notes.len() {
        let pitch = notes[i].pitch;
        let end = notes[i].end_secs;
        for next in notes.iter().skip(i + 1) {
            if next.start_secs > end {
                break;
            }
            if next.pitch == pitch && next.start_secs < end {
                notes[i].end_secs = next.start_secs.max(notes[i].start_secs + 0.015);
                break;
            }
        }
    }

    // 2. Cap guitar to 6 physical strings (keep 6 strongest voices at any onset cluster).
    if kind == StemKind::Guitar {
        enforce_max_polyphony(notes, 6);
    }

    // 3. Soft out-of-key bleed pruning — only on an absolute fit with a
    // clear margin over the runner-up (a tied/ambiguous key must not prune).
    let prune_key = key.filter(|k| k.correlation >= 0.6 && k.margin >= 0.08);
    if prune_out_of_key_bleed && let Some(key) = prune_key {
        let snapshot = notes.clone();
        let mut keep = vec![true; notes.len()];
        for (i, n) in snapshot.iter().enumerate() {
            if key.contains_pitch(n.pitch) {
                continue;
            }
            // Only prune short/quiet notes that truly overlap (>=20 ms,
            // onset-coincident within 30 ms — the bleed-ghost signature) a
            // louder in-key semitone neighbour. Abutting chromatic passing
            // tones are sequential music, not bleed.
            let orig_dur = orig_durs
                .iter()
                .find(|(st, p, _)| *st == n.start_secs && *p == n.pitch)
                .map_or_else(|| n.duration_secs(), |x| x.2);
            let short_and_quiet = orig_dur < 0.085 && n.velocity < 56;
            let clashes = snapshot.iter().enumerate().any(|(j, other)| {
                if i == j
                    || !key.contains_pitch(other.pitch)
                    || other.pitch.abs_diff(n.pitch) != 1
                    || other.velocity <= n.velocity.saturating_add(12)
                {
                    return false;
                }
                let overlap = other.end_secs.min(n.end_secs) - other.start_secs.max(n.start_secs);
                overlap >= 0.02 && (other.start_secs - n.start_secs).abs() <= 0.03
            });
            if short_and_quiet && clashes {
                keep[i] = false;
            }
        }
        let mut idx = 0;
        notes.retain(|_| {
            let k = keep[idx];
            idx += 1;
            k
        });
    }
}

fn enforce_max_polyphony(notes: &mut Vec<TranscribedNote>, max_voices: usize) {
    if notes.len() <= max_voices {
        return;
    }
    let mut keep = vec![true; notes.len()];
    for i in 0..notes.len() {
        if !keep[i] {
            continue;
        }
        let t = notes[i].start_secs + 0.005;
        let mut active: Vec<(usize, u8, u8, f32)> = Vec::new();
        for (j, n) in notes.iter().enumerate() {
            if keep[j] && n.start_secs <= t && n.end_secs > t {
                let score = f32::from(n.velocity) * (n.duration_secs() as f32).sqrt();
                active.push((j, n.velocity, n.pitch, score));
            }
        }
        if active.len() > max_voices {
            // Keep highest scores; on ties keep the lowest pitch (root).
            active.sort_by(|a, b| {
                b.3.partial_cmp(&a.3)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then(a.2.cmp(&b.2))
            });
            for &(drop_idx, _, _, _) in active.iter().skip(max_voices) {
                keep[drop_idx] = false;
            }
        }
    }
    let mut idx = 0;
    notes.retain(|_| {
        let k = keep[idx];
        idx += 1;
        k
    });
}

/// Extracts variable tempo points (`daw_core::TempoPoint`) every 4 bars across a song so live
/// recordings that drift in tempo stay locked to the arrangement grid.
#[must_use]
pub fn extract_tempo_points(
    audio: &AudioBuffer,
    base_bpm: f64,
    beat_phase_secs: f64,
    beats_per_bar: u8,
) -> Vec<TempoPoint> {
    let base_bpm = clamp_bpm(base_bpm);
    let sr = audio.sample_rate;
    let mono = audio.mono();
    if sr == 0 || mono.len() < sr as usize * 12 {
        return Vec::new();
    }

    const ENV_HZ: usize = 100;
    let hop = (sr as usize / ENV_HZ).max(1);
    let n_frames = mono.len() / hop;

    let mut log_e = Vec::with_capacity(n_frames);
    for f in 0..n_frames {
        let slice = &mono[f * hop..(f + 1) * hop];
        let e = slice.iter().map(|s| s * s).sum::<f32>() / slice.len() as f32;
        log_e.push((1.0 + 1_000.0 * e).ln());
    }
    let mut flux = vec![0.0_f64; n_frames];
    for i in 1..n_frames {
        flux[i] = f64::from((log_e[i] - log_e[i - 1]).max(0.0));
    }

    let bpb = f64::from(beats_per_bar.max(1));
    let bar_ticks = u64::from(daw_core::PPQ) * u64::from(beats_per_bar.max(1));
    let frame_secs = hop as f64 / f64::from(sr);
    let window_secs = 4.0 * bpb * 60.0 / base_bpm;
    let win_frames = (window_secs / frame_secs).round() as usize;
    let min_lag_abs = ((60.0 / (240.0 * frame_secs)).ceil() as usize).max(1);
    let max_lag_abs = (60.0 / (20.0 * frame_secs)).floor() as usize;
    if win_frames < min_lag_abs * 2 || n_frames < win_frames * 2 {
        return Vec::new();
    }

    // Mean-centered flux for normalized correlation; the rectified copy
    // retains the absolute-energy gate for silent segments.
    let rectified = flux.clone();
    let mean_flux = flux.iter().sum::<f64>() / flux.len().max(1) as f64;
    for v in &mut flux {
        *v -= mean_flux;
    }

    let mut points: Vec<TempoPoint> = Vec::new();
    let mut active_bpm = base_bpm;
    let mut cursor_secs = beat_phase_secs.max(0.0) + window_secs;
    let mut bar_index = 4_u64;
    // A drift candidate must be confirmed by the next window before it is
    // emitted (kills single-window lag-quantization zigzag).
    let mut pending: Option<(f64, u64)> = None;

    while ((cursor_secs + window_secs) / frame_secs) as usize <= n_frames {
        let start = (cursor_secs / frame_secs) as usize;
        let end = (start + win_frames).min(n_frames);
        let seg = &flux[start..end];
        let seg_energy: f64 = rectified[start..end].iter().sum();
        if seg_energy > 1.0 && seg.len() > min_lag_abs * 2 {
            // Search ±15% around the ACTIVE tempo's lag.
            let center_lag = 60.0 / (active_bpm * frame_secs);
            let min_lag = ((center_lag * 0.85).floor() as usize)
                .clamp(min_lag_abs, max_lag_abs)
                .min(seg.len() - 1);
            let max_lag = ((center_lag * 1.15).ceil() as usize)
                .clamp(min_lag, max_lag_abs)
                .min(seg.len() - 1);
            if min_lag < max_lag {
                let mut prefix_sq = vec![0.0_f64; seg.len() + 1];
                for (i, &v) in seg.iter().enumerate() {
                    prefix_sq[i + 1] = prefix_sq[i] + v * v;
                }
                let norm_corr = |lag: usize| -> f64 {
                    if lag == 0 || lag >= seg.len() {
                        return 0.0;
                    }
                    let num: f64 = (lag..seg.len()).map(|i| seg[i] * seg[i - lag]).sum();
                    let den_a = prefix_sq[seg.len()] - prefix_sq[lag];
                    let den_b = prefix_sq[seg.len() - lag];
                    let den = (den_a * den_b).sqrt();
                    if den <= 1e-12 { 0.0 } else { num / den }
                };
                let base_lag = (center_lag.round() as usize).clamp(min_lag, max_lag);
                let base_score = norm_corr(base_lag);
                let mut scores: Vec<f64> = Vec::with_capacity(max_lag - min_lag + 1);
                let mut best_idx = 0_usize;
                let mut best_score = f64::NEG_INFINITY;
                for lag in min_lag..=max_lag {
                    let sc = norm_corr(lag);
                    if sc > best_score {
                        best_score = sc;
                        best_idx = lag - min_lag;
                    }
                    scores.push(sc);
                }
                let prominent = best_score >= 0.25 && best_score >= 1.15 * base_score;
                if prominent {
                    let best_lag = min_lag + best_idx;
                    let refined_lag = if best_idx > 0 && best_idx + 1 < scores.len() {
                        let (a, b, c) =
                            (scores[best_idx - 1], scores[best_idx], scores[best_idx + 1]);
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
                    let local_bpm =
                        clamp_bpm((60.0 / (refined_lag * frame_secs) * 10.0).round() / 10.0);
                    if (local_bpm - active_bpm).abs() >= 1.5 {
                        match pending {
                            Some((pending_bpm, pending_bar))
                                if (local_bpm - pending_bpm).abs() < 1.5 =>
                            {
                                points.push(TempoPoint {
                                    tick: pending_bar.saturating_mul(bar_ticks),
                                    bpm: local_bpm,
                                });
                                active_bpm = local_bpm;
                                pending = None;
                            }
                            _ => pending = Some((local_bpm, bar_index)),
                        }
                    } else {
                        pending = None;
                    }
                } else {
                    pending = None;
                }
            }
        }
        // Advance to the next window using the tempo map actually emitted so
        // far, anchored at the detected beat phase. Reusing the pre-update
        // BPM ignored a change confirmed at the window start and let the
        // detection grid drift away from the project's bar grid.
        let next_bar = bar_index.saturating_add(4);
        let emitted = daw_core::TempoMap::new(base_bpm, &points);
        cursor_secs = beat_phase_secs.max(0.0) + emitted.tick_to_seconds(next_bar * bar_ticks);
        bar_index = next_bar;
    }

    normalize_tempo_points(&mut points);
    points
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio_to_midi::profile::{InstrumentRole, StemProfile};

    fn note(pitch: u8, velocity: u8, start: f64, end: f64) -> TranscribedNote {
        TranscribedNote {
            pitch,
            velocity,
            start_secs: start,
            end_secs: end,
            confidence: None,
            pitch_bend: None,
        }
    }

    fn stem(kind: StemKind, notes: Vec<TranscribedNote>) -> StemTranscription {
        let role = InstrumentRole::classify(kind, &StemProfile::default());
        StemTranscription {
            kind,
            name: kind.track_name().to_owned(),
            role,
            gm_program: role.gm_program(),
            is_drum: role.is_drum(),
            profile: StemProfile::default(),
            notes,
            control_events: Vec::new(),
            audio_stem_path: None,
            extracted_drum_kit: None,
        }
    }

    #[test]
    fn bleed_filter_preserves_unisons_and_distinct_attacks() {
        let line = vec![note(60, 90, 0., 0.5)];
        let mut tracks = vec![
            stem(StemKind::Piano, line.clone()),
            stem(StemKind::Guitar, line.clone()),
            stem(StemKind::Vocals, line),
        ];
        tracks[2].profile.rms_db -= 12.;
        tracks[2].notes.push(note(60, 50, 0.1, 0.5));
        assert_eq!(remove_stem_bleed(&mut tracks), 1);
        assert!(tracks.iter().all(|s| s.notes.len() == 1));
        assert_eq!(tracks[2].notes[0].start_secs, 0.1);
    }

    #[test]
    fn detect_key_finds_c_major_from_a_triad() {
        let stems = vec![stem(
            StemKind::Piano,
            vec![
                note(60, 100, 0.0, 1.0),
                note(64, 100, 0.0, 1.0),
                note(67, 100, 0.0, 1.0),
                note(72, 100, 1.0, 2.0),
                note(76, 100, 1.0, 2.0),
            ],
        )];
        let key = detect_key(&stems).expect("key detected");
        assert!(!key.minor, "major triad should not read as minor");
        assert_eq!(key.root, 0, "C major root, got {}", key.label());
        assert!(key.confidence > 0.3);
    }

    #[test]
    fn cleanup_prunes_quiet_out_of_key_semitone_clash_only() {
        let key = KeyEstimate {
            root: 0,
            minor: false,
            confidence: 0.9,
            correlation: 0.9,
            margin: 0.3,
        };
        let mut notes = vec![
            note(60, 110, 0.0, 0.5),
            // Onset-coincident bleed ghost: starts with C, overlaps it.
            note(61, 30, 0.01, 0.09),
            note(62, 30, 0.2, 0.28), // short and quiet but a whole tone away (D is in-key)
        ];
        cleanup_melodic_notes(StemKind::Piano, &mut notes, Some(key), true);
        assert!(
            notes.iter().all(|n| n.pitch != 61),
            "bleed glitch pruned: {notes:?}"
        );
        assert!(
            notes.iter().any(|n| n.pitch == 62),
            "in-key note kept: {notes:?}"
        );
    }

    #[test]
    fn cleanup_caps_guitar_at_six_voices() {
        let mut notes: Vec<TranscribedNote> = (60..=75)
            .map(|pitch| note(pitch, 100 - (pitch - 60), 0.0, 0.5))
            .collect();
        cleanup_melodic_notes(StemKind::Guitar, &mut notes, None, false);
        assert_eq!(notes.len(), 6, "six strings max: {notes:?}");
        assert!(notes.iter().all(|n| n.velocity >= 95));
    }

    #[test]
    fn tempo_points_land_on_their_bars_with_a_phase_offset() {
        // Audit #14: detection windows drifted from the emitted tempo map and
        // the phase was subtracted twice downstream.
        let sr = 44_100_u32;
        let secs = 70.0_f64;
        let mut mono = vec![0.0_f32; (sr as f64 * secs) as usize];
        let phase = 0.35_f64;
        let mut t = phase;
        let mut beat = 0_u64;
        let mut bpm = 120.0_f64;
        let mut clicks = 0_usize;
        while t < secs {
            let idx = (t * f64::from(sr)) as usize;
            for (off, amp) in [(0_usize, 0.9_f32), (10, 0.5), (20, 0.25)] {
                if idx + off < mono.len() {
                    mono[idx + off] += amp * if off == 0 { 1.0 } else { -0.5 };
                }
            }
            clicks += 1;
            beat += 1;
            t += 60.0 / bpm;
            if beat.is_multiple_of(4) {
                let bar = beat / 4;
                bpm = match bar {
                    4..=11 => 105.0,
                    12.. => 118.0,
                    _ => 120.0,
                };
            }
        }
        assert!(clicks > 16, "need several bars of clicks");
        let audio = AudioBuffer::new(sr, vec![mono]);
        let points = extract_tempo_points(&audio, 120.0, phase, 4);
        assert!(!points.is_empty(), "no drift detected");
        let bar_ticks = 3_840_u64;
        assert!(
            points
                .iter()
                .any(|p| p.tick == 4 * bar_ticks && (p.bpm - 105.0).abs() < 4.0),
            "105 BPM point missing or off-bar: {points:?}"
        );
        assert!(
            points
                .iter()
                .any(|p| p.tick == 12 * bar_ticks && (p.bpm - 118.0).abs() < 4.0),
            "118 BPM point missing or off-bar: {points:?}"
        );
    }

    #[test]
    fn tempo_points_need_twelve_seconds_of_audio() {
        let audio = AudioBuffer::new(100, vec![vec![0.5; 100 * 5]]);
        assert!(extract_tempo_points(&audio, 120.0, 0.0, 4).is_empty());
    }
}
