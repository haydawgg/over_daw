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
    })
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

    // 3. Soft out-of-key bleed pruning (only when key confidence is solid).
    if prune_out_of_key_bleed && let Some(key) = key.filter(|k| k.confidence >= 0.45) {
        let snapshot = notes.clone();
        let mut keep = vec![true; notes.len()];
        for (i, n) in snapshot.iter().enumerate() {
            if key.contains_pitch(n.pitch) {
                continue;
            }
            // Only prune short/quiet notes that clash by a semitone with a louder active in-key note.
            let short_and_quiet = n.duration_secs() < 0.085 && n.velocity < 56;
            let clashes = snapshot.iter().enumerate().any(|(j, other)| {
                i != j
                    && other.start_secs <= n.end_secs
                    && other.end_secs >= n.start_secs
                    && key.contains_pitch(other.pitch)
                    && other.pitch.abs_diff(n.pitch) == 1
                    && other.velocity > n.velocity.saturating_add(12)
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
        let mut active: Vec<(usize, u8)> = Vec::new();
        for (j, n) in notes.iter().enumerate() {
            if keep[j] && n.start_secs <= t && n.end_secs > t {
                active.push((j, n.velocity));
            }
        }
        if active.len() > max_voices {
            active.sort_by_key(|&(_, vel)| vel);
            for &(drop_idx, _) in active.iter().take(active.len() - max_voices) {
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
    let base_lag = 60.0 * ENV_HZ as f64 / base_bpm;
    let min_lag = ((base_lag * 0.85).floor() as usize).max(20);
    let max_lag = ((base_lag * 1.15).ceil() as usize).min(150);
    let window_secs = 4.0 * bpb * 60.0 / base_bpm;
    let win_frames = (window_secs * ENV_HZ as f64).round() as usize;
    if win_frames < max_lag * 2 || n_frames < win_frames * 2 {
        return Vec::new();
    }

    let mut points: Vec<TempoPoint> = Vec::new();
    let mut active_bpm = base_bpm;
    let mut cursor_secs = beat_phase_secs.max(0.0) + window_secs;
    let mut bar_index = 4_u64;

    while ((cursor_secs + window_secs) * ENV_HZ as f64) as usize <= n_frames {
        let start = (cursor_secs * ENV_HZ as f64) as usize;
        let end = (start + win_frames).min(n_frames);
        let seg = &flux[start..end];
        let seg_energy: f64 = seg.iter().sum();
        if seg_energy > 1.0 {
            let mut best_lag = base_lag.round() as usize;
            let mut best_score = 0.0_f64;
            for lag in min_lag..=max_lag {
                if lag >= seg.len() {
                    break;
                }
                let score: f64 = (lag..seg.len()).map(|i| seg[i] * seg[i - lag]).sum();
                if score > best_score {
                    best_score = score;
                    best_lag = lag;
                }
            }
            if best_score > 0.0 {
                let local_bpm =
                    clamp_bpm(((60.0 * ENV_HZ as f64 / best_lag as f64) * 2.0).round() * 0.5);
                if (local_bpm - active_bpm).abs() >= 1.5 {
                    points.push(TempoPoint {
                        tick: bar_index.saturating_mul(bar_ticks),
                        bpm: local_bpm,
                    });
                    active_bpm = local_bpm;
                }
            }
        }
        cursor_secs += 4.0 * bpb * 60.0 / active_bpm;
        bar_index = bar_index.saturating_add(4);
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
        };
        let mut notes = vec![
            note(60, 110, 0.0, 0.5),
            note(61, 30, 0.1, 0.18), // short, quiet, semitone clash with C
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
    fn tempo_points_need_twelve_seconds_of_audio() {
        let audio = AudioBuffer::new(100, vec![vec![0.5; 100 * 5]]);
        assert!(extract_tempo_points(&audio, 120.0, 0.0, 4).is_empty());
    }
}
