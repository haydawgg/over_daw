//! Reproducible audio-to-MIDI accuracy harness on synthetic ground truth.
//!
//! Each case renders known notes with a deterministic synthesizer, runs
//! the same transcribers the import pipeline uses (in a default build: the
//! pure-DSP spectral melodic transcriber and the band-split drum detector;
//! ONNX models are not downloaded here), and scores the result like
//! `mir_eval` note transcription: a reference note matches an estimated
//! note of the same pitch whose onset lies within 50 ms (one-to-one,
//! greedy by onset distance). Drums match by GM class within 50 ms.
//!
//! Run `cargo test -p daw-engine --test transcription_accuracy -- --nocapture`
//! to print the table. The floors asserted below are set just under the
//! measured values so regressions fail; they are not quality claims.
//! Synthetic tones are far easier than real recordings: real-instrument
//! and full-mix accuracy needs licensed material (see the remediation doc).

use std::sync::atomic::AtomicBool;
use std::time::Instant;

use daw_engine::audio_to_midi::transcribe::{
    TranscriptionConfig, estimate_tempo_and_phase, local_melodic_transcriber_box, transcribe_drums,
    transcribe_stem,
};
use daw_engine::audio_to_midi::{AudioBuffer, StemKind, TranscribedNote};

const SR: u32 = 22_050;
const ONSET_TOL: f64 = 0.05;

#[derive(Clone, Copy, Debug)]
struct RefNote {
    pitch: u8,
    start: f64,
    end: f64,
    velocity: u8,
}

fn freq(pitch: u8) -> f64 {
    440.0 * 2f64.powf((f64::from(pitch) - 69.0) / 12.0)
}

/// Harmonic tone with a short attack and exponential decay (plucked/keys).
fn render_tonal(notes: &[RefNote], seconds: f64, harmonics: usize) -> AudioBuffer {
    let len = (seconds * f64::from(SR)) as usize;
    let mut out = vec![0.0_f32; len];
    for note in notes {
        let start = (note.start * f64::from(SR)) as usize;
        let end = ((note.end * f64::from(SR)) as usize).min(len);
        let amp = f64::from(note.velocity) / 127.0 * 0.25;
        for (i, sample) in out[start..end].iter_mut().enumerate() {
            let t = i as f64 / f64::from(SR);
            let env = (t / 0.005).min(1.0) * (-t * 2.5).exp();
            let release = ((end - start - i) as f64 / (0.01 * f64::from(SR))).min(1.0);
            let mut v = 0.0;
            for h in 1..=harmonics {
                v +=
                    (2.0 * std::f64::consts::PI * freq(note.pitch) * h as f64 * t).sin() / h as f64;
            }
            *sample += (v * amp * env * release) as f32;
        }
    }
    AudioBuffer::new(SR, vec![out.clone(), out])
}

/// Deterministic white noise (LCG).
fn noise(seed: &mut u64) -> f64 {
    *seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
    ((*seed >> 33) as f64 / f64::from(u32::MAX >> 1)) - 1.0
}

/// Kick (36), snare (38), closed hat (42) at the given times.
fn render_drums(hits: &[(u8, f64)], seconds: f64) -> AudioBuffer {
    let len = (seconds * f64::from(SR)) as usize;
    let mut out = vec![0.0_f32; len];
    let mut seed = 7_u64;
    let mut hp_prev = (0.0, 0.0);
    for &(pitch, at) in hits {
        let start = (at * f64::from(SR)) as usize;
        let dur = match pitch {
            36 => 0.25,
            38 => 0.18,
            _ => 0.05,
        };
        let n = ((dur * f64::from(SR)) as usize).min(len - start);
        let mut phase = 0.0;
        for i in 0..n {
            let t = i as f64 / f64::from(SR);
            let v = match pitch {
                36 => {
                    let f = 40.0 + 80.0 * (-t * 30.0).exp();
                    phase += 2.0 * std::f64::consts::PI * f / f64::from(SR);
                    phase.sin() * (-t * 12.0).exp() * 0.9
                }
                38 => {
                    (noise(&mut seed) * 0.6 + (2.0 * std::f64::consts::PI * 190.0 * t).sin() * 0.4)
                        * (-t * 25.0).exp()
                        * 0.6
                }
                _ => {
                    // First-difference high-pass of noise: bright, short.
                    let x = noise(&mut seed);
                    let y = x - hp_prev.0 + 0.5 * hp_prev.1;
                    hp_prev = (x, y);
                    y * (-t * 80.0).exp() * 0.25
                }
            };
            out[start + i] += v as f32;
        }
    }
    AudioBuffer::new(SR, vec![out.clone(), out])
}

#[derive(Debug, Default)]
struct Score {
    precision: f64,
    recall: f64,
    f1: f64,
    onset_err_ms: f64,
    duration_err: f64,
    velocity_corr: f64,
}

fn score(reference: &[RefNote], estimated: &[TranscribedNote], drums: bool) -> Score {
    let class = |pitch: u8| match pitch {
        35 | 36 => 36,
        37..=40 => 38,
        42 | 44 | 46 => 42,
        other => other,
    };
    let mut used = vec![false; estimated.len()];
    let mut onset_errors = Vec::new();
    let mut duration_errors = Vec::new();
    let mut velocity_pairs = Vec::new();
    for r in reference {
        let best = estimated
            .iter()
            .enumerate()
            .filter(|(i, e)| {
                !used[*i]
                    && if drums {
                        class(e.pitch) == class(r.pitch)
                    } else {
                        e.pitch == r.pitch
                    }
                    && (e.start_secs - r.start).abs() <= ONSET_TOL
            })
            .min_by(|a, b| {
                (a.1.start_secs - r.start)
                    .abs()
                    .total_cmp(&(b.1.start_secs - r.start).abs())
            });
        if let Some((i, e)) = best {
            used[i] = true;
            onset_errors.push((e.start_secs - r.start).abs());
            let ref_dur = r.end - r.start;
            duration_errors.push(((e.end_secs - e.start_secs) - ref_dur).abs() / ref_dur);
            velocity_pairs.push((f64::from(r.velocity), f64::from(e.velocity)));
        }
    }
    let matched = onset_errors.len() as f64;
    let precision = if estimated.is_empty() {
        0.0
    } else {
        matched / estimated.len() as f64
    };
    let recall = matched / reference.len().max(1) as f64;
    let f1 = if precision + recall > 0.0 {
        2.0 * precision * recall / (precision + recall)
    } else {
        0.0
    };
    let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len().max(1) as f64;
    let corr = {
        let (xs, ys): (Vec<f64>, Vec<f64>) = velocity_pairs.iter().copied().unzip();
        let (mx, my) = (mean(&xs), mean(&ys));
        let cov: f64 = xs.iter().zip(&ys).map(|(x, y)| (x - mx) * (y - my)).sum();
        let vx: f64 = xs.iter().map(|x| (x - mx).powi(2)).sum();
        let vy: f64 = ys.iter().map(|y| (y - my).powi(2)).sum();
        if vx > 0.0 && vy > 0.0 {
            cov / (vx * vy).sqrt()
        } else {
            0.0
        }
    };
    Score {
        precision,
        recall,
        f1,
        onset_err_ms: mean(&onset_errors) * 1000.0,
        duration_err: mean(&duration_errors),
        velocity_corr: corr,
    }
}

fn report(name: &str, s: &Score, secs: f64, audio_secs: f64) {
    println!(
        "{name:<22} P {:.2}  R {:.2}  F1 {:.2}  onset {:5.1} ms  dur err {:4.0}%  vel r {:+.2}  {:.2}x realtime",
        s.precision,
        s.recall,
        s.f1,
        s.onset_err_ms,
        s.duration_err * 100.0,
        s.velocity_corr,
        secs / audio_secs
    );
}

fn melodic(kind: StemKind, notes: &[RefNote], seconds: f64, harmonics: usize) -> (Score, f64) {
    let audio = render_tonal(notes, seconds, harmonics);
    let transcriber = local_melodic_transcriber_box();
    let started = Instant::now();
    let estimated = transcribe_stem(
        kind,
        &audio,
        transcriber.as_ref(),
        &TranscriptionConfig::default(),
        &AtomicBool::new(false),
        &|_| {},
    )
    .unwrap();
    if std::env::var_os("OVERDAW_DUMP_NOTES").is_some() {
        for e in &estimated {
            println!(
                "  est {:>3} {:.3}-{:.3} v{}",
                e.pitch, e.start_secs, e.end_secs, e.velocity
            );
        }
    }
    (
        score(notes, &estimated, false),
        started.elapsed().as_secs_f64(),
    )
}

/// One note every half second, a C-major walk with varying velocity.
fn melody(base: u8, count: usize) -> Vec<RefNote> {
    let steps = [0_u8, 2, 4, 5, 7, 9, 11, 12];
    (0..count)
        .map(|i| RefNote {
            pitch: base + steps[i % steps.len()],
            start: 0.25 + i as f64 * 0.5,
            end: 0.25 + i as f64 * 0.5 + 0.4,
            velocity: 60 + (i as u8 * 9) % 60,
        })
        .collect()
}

#[test]
fn monophonic_bass_line() {
    let notes = melody(36, 14);
    let (s, secs) = melodic(StemKind::Bass, &notes, 7.5, 6);
    report("bass (synthetic)", &s, secs, 7.5);
    assert!(s.f1 >= 0.9 && s.onset_err_ms < 20.0, "{s:?}");
}

#[test]
fn monophonic_lead_line() {
    let notes = melody(64, 14);
    let (s, secs) = melodic(StemKind::Other, &notes, 7.5, 4);
    report("lead (synthetic)", &s, secs, 7.5);
    assert!(s.f1 >= 0.9 && s.onset_err_ms < 20.0, "{s:?}");
}

#[test]
fn polyphonic_piano_chords() {
    // Root-position triads, one per second.
    let roots = [60_u8, 65, 67, 60, 57, 62];
    let notes: Vec<RefNote> = roots
        .iter()
        .enumerate()
        .flat_map(|(i, &root)| {
            [0_u8, 4, 7].map(move |interval| RefNote {
                pitch: root + interval,
                start: 0.25 + i as f64,
                end: 0.25 + i as f64 + 0.8,
                velocity: 90,
            })
        })
        .collect();
    let (s, secs) = melodic(StemKind::Piano, &notes, 6.5, 5);
    report("piano chords (synth)", &s, secs, 6.5);
    assert!(s.f1 >= 0.75 && s.recall >= 0.9, "{s:?}");
}

#[test]
fn drum_pattern_and_tempo() {
    // Two bars of a 120 BPM backbeat with eighth-note hats.
    let mut hits = Vec::new();
    for bar in 0..4 {
        let t0 = 0.5 + f64::from(bar) * 2.0;
        for eighth in 0..8 {
            hits.push((42_u8, t0 + f64::from(eighth) * 0.25));
        }
        for beat in [0.0, 1.0] {
            hits.push((36, t0 + beat));
        }
        for beat in [0.5, 1.5] {
            hits.push((38, t0 + beat));
        }
    }
    let audio = render_drums(&hits, 9.0);
    let reference: Vec<RefNote> = hits
        .iter()
        .map(|&(pitch, at)| RefNote {
            pitch,
            start: at,
            end: at + 0.1,
            velocity: 100,
        })
        .collect();
    let started = Instant::now();
    let estimated = transcribe_drums(
        &audio,
        &TranscriptionConfig::default(),
        &AtomicBool::new(false),
        &|_| {},
    )
    .unwrap();
    let secs = started.elapsed().as_secs_f64();
    let s = score(&reference, &estimated, true);
    report("drums (synthetic)", &s, secs, 9.0);
    let per_class = |pitch: u8| {
        let r: Vec<RefNote> = reference
            .iter()
            .copied()
            .filter(|n| n.pitch == pitch)
            .collect();
        score(&r, &estimated, true).recall
    };
    println!(
        "  drum recall: kick {:.2} snare {:.2} hat {:.2}",
        per_class(36),
        per_class(38),
        per_class(42)
    );
    let tempo = estimate_tempo_and_phase(&audio);
    println!("  tempo estimate: {tempo:?} (truth 120 BPM, phase 0.5 s)");
    assert!(s.recall >= 0.9 && s.f1 >= 0.75, "{s:?}");
    if let Some((bpm, _)) = tempo {
        let err = (bpm - 120.0)
            .abs()
            .min((bpm - 60.0).abs())
            .min((bpm - 240.0).abs());
        assert!(err < 3.0, "tempo {bpm}");
    }
}
