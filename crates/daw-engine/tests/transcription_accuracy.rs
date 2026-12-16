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
//! and full-mix accuracy needs licensed material.
//! Run the neural file-import check with `--features onnx --test transcription_accuracy
//! -- --ignored --skip paired_recording --nocapture`. This may download models.
//! For a real performance, set OVERDAW_AUDIO and OVERDAW_MIDI and select
//! `paired_recording -- --ignored --nocapture` with or without ONNX.

#![allow(clippy::unwrap_used)]

use std::sync::atomic::AtomicBool;
use std::time::Instant;

use daw_engine::audio_to_midi::transcribe::{
    SpectralMelodicTranscriber, TranscriptionConfig, estimate_tempo_and_phase,
    local_melodic_transcriber_box, transcribe_drums, transcribe_stem_detailed,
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
fn noise(seed: &mut u64, centered: bool) -> f64 {
    *seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
    ((*seed >> 33) as f64 * if centered { 2.0 } else { 1.0 } / f64::from(u32::MAX >> 1)) - 1.0
}

/// Kick (36), snare (38), closed hat (42) at the given times.
fn render_drums(hits: &[(u8, f64)], seconds: f64) -> AudioBuffer {
    drum_audio(hits, seconds, true)
}
fn drum_audio(hits: &[(u8, f64)], seconds: f64, centered: bool) -> AudioBuffer {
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
                    (noise(&mut seed, centered) * 0.6
                        + (2.0 * std::f64::consts::PI * 190.0 * t).sin() * 0.4)
                        * (-t * 25.0).exp()
                        * 0.6
                }
                _ => {
                    // First-difference high-pass of noise: bright, short.
                    let x = noise(&mut seed, centered);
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
    matches: usize,
    precision: f64,
    recall: f64,
    f1: f64,
    onset_err_ms: f64,
    duration_err: f64,
    /// Share of matched notes whose offset is within max(50 ms, 20% of the
    /// reference duration), the `mir_eval` offset criterion.
    offset_ok: f64,
    /// Median estimated/reference duration ratio: below 1 means notes end early.
    duration_ratio: f64,
    velocity_corr: f64,
}

fn score(reference: &[RefNote], estimated: &[TranscribedNote], drums: bool) -> Score {
    let class = |pitch: u8| drum_class(pitch).unwrap_or(pitch);
    let mut used = vec![false; estimated.len()];
    let mut onset_errors = Vec::new();
    let mut duration_errors = Vec::new();
    let mut offsets_ok = 0usize;
    let mut ratios = Vec::new();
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
            ratios.push((e.end_secs - e.start_secs) / ref_dur);
            if (e.end_secs - r.end).abs() <= (0.2 * ref_dur).max(0.05) {
                offsets_ok += 1;
            }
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
    // Median: a mean of ratios is dominated by a few very short references.
    duration_errors.sort_by(f64::total_cmp);
    let median_duration_err = duration_errors
        .get(duration_errors.len() / 2)
        .copied()
        .unwrap_or(0.0);
    ratios.sort_by(f64::total_cmp);
    let duration_ratio = ratios.get(ratios.len() / 2).copied().unwrap_or(1.0);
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
        matches: onset_errors.len(),
        precision,
        recall,
        f1,
        onset_err_ms: mean(&onset_errors) * 1000.0,
        duration_err: median_duration_err,
        offset_ok: offsets_ok as f64 / matched.max(1.0),
        duration_ratio,
        velocity_corr: corr,
    }
}

fn report(name: &str, s: &Score, secs: f64, audio_secs: f64) {
    println!(
        "{name:<22} P {:.2}  R {:.2}  F1 {:.2}  onset {:5.1} ms  median dur err {:4.0}%  offset ok {:3.0}%  len x{:.2}  vel r {:+.2}  {:.2}x realtime",
        s.precision,
        s.recall,
        s.f1,
        s.onset_err_ms,
        s.duration_err * 100.0,
        s.offset_ok * 100.0,
        s.duration_ratio,
        s.velocity_corr,
        secs / audio_secs
    );
}

fn melodic(kind: StemKind, notes: &[RefNote], seconds: f64, harmonics: usize) -> (Score, f64) {
    let audio = render_tonal(notes, seconds, harmonics);
    let audio = daw_engine::audio_to_midi::ingest::prepare_for_transcription(&audio).unwrap();
    let started = Instant::now();
    let output = transcribe_stem_detailed(
        kind,
        &audio,
        &SpectralMelodicTranscriber,
        &TranscriptionConfig::default(),
        &AtomicBool::new(false),
        &|_| {},
    )
    .unwrap();
    assert!(output.warning.is_none());
    let estimated = output.notes;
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
            velocity: 60 + ((i % 60) * 9 % 60) as u8,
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
fn register_strum_and_close_intervals() {
    for shift in [-12i16, 0, 12] {
        let mut notes = piano_chords();
        for note in &mut notes {
            note.pitch = (note.pitch as i16 + shift) as u8;
        }
        let (s, t) = melodic(StemKind::Piano, &notes, 6.5, 5);
        report(&format!("triads {shift}"), &s, t, 6.5);
        assert_eq!(s.matches, 18);
        assert!(s.precision >= 0.8);
    }
    for (name, kind, chords, delay) in [
        (
            "strum",
            StemKind::Guitar,
            vec![
                vec![40, 47, 52, 56, 59, 64],
                vec![45, 52, 57, 61, 64],
                vec![50, 57, 62, 66],
                vec![43, 47, 50, 55, 59, 67],
            ],
            0.015,
        ),
        (
            "seconds",
            StemKind::Piano,
            vec![vec![60, 61], vec![63, 64], vec![66, 67]],
            0.0,
        ),
        (
            "vocal repeats",
            StemKind::Vocals,
            vec![vec![60], vec![60], vec![62], vec![64]],
            0.0,
        ),
    ] {
        let mut notes = vec![];
        for (i, chord) in chords.iter().enumerate() {
            for (j, &pitch) in chord.iter().enumerate() {
                let start = 0.25 + i as f64 + j as f64 * delay;
                notes.push(RefNote {
                    pitch,
                    start,
                    end: start + 0.8,
                    velocity: 90,
                });
            }
        }
        let (s, t) = melodic(kind, &notes, 4.5, 5);
        report(name, &s, t, 4.5);
        assert!(s.recall >= 0.9 && s.precision >= 0.8, "{name} {s:?}");
    }
}

#[test]
#[cfg(not(feature = "onnx"))]
fn mixed_song_import_preserves_isolated_review_sources() {
    use daw_engine::{AudioSource, TranscriptionMode};
    let dir = tempfile::tempdir().unwrap();
    let notes = melody(64, 8);
    let mut song = render_tonal(&notes, 4.5, 4);
    let hits: Vec<_> = (0..8)
        .map(|i| (if i % 2 == 0 { 36 } else { 38 }, 0.25 + i as f64 * 0.5))
        .collect();
    let drums = render_drums(&hits, 4.5);
    for (s, d) in song.channels[0].iter_mut().zip(&drums.channels[0]) {
        *s += 0.5 * d;
    }
    let path = dir.path().join("mix.wav");
    write_wav(&path, &song);
    let result = import_file(AudioSource::File(path), TranscriptionMode::SixStemHybrid);
    let mix = result.source_audio.unwrap();
    let drum_source = &mix.stems[&StemKind::Drums];
    assert_eq!(mix.samples.len(), drum_source.samples.len());
    assert_ne!(&mix.samples[..], &drum_source.samples[..]);
    let pitched: Vec<_> = result
        .stems
        .iter()
        .filter(|s| !s.is_drum)
        .flat_map(|s| s.notes.iter().copied())
        .collect();
    let scored = score(&notes, &pitched, false);
    println!(
        "mixed lead {} matched, {} extras",
        scored.matches,
        pitched.len() - scored.matches
    );
    assert_eq!(scored.matches, notes.len());
    assert!(pitched.len() - scored.matches <= 12);
}

#[test]
fn drum_isolation_and_simultaneous_hits() {
    for pitches in [&[36u8][..], &[38], &[42], &[36, 42], &[38, 42]] {
        let hits: Vec<_> = (0..8)
            .flat_map(|i| pitches.iter().map(move |&p| (p, 0.25 + i as f64 * 0.5)))
            .collect();
        let refs: Vec<_> = hits
            .iter()
            .map(|&(pitch, start)| RefNote {
                pitch,
                start,
                end: start + 0.1,
                velocity: 90,
            })
            .collect();
        let input = render_drums(&hits, 4.5);
        let mix = daw_engine::audio_to_midi::ingest::prepare_for_separation(&input).unwrap();
        for audio in [&input, &mix] {
            let notes =
                transcribe_drums(audio, &Default::default(), &AtomicBool::new(false), &|_| {})
                    .unwrap();
            let s = score(&refs, &notes, true);
            println!(
                "{pitches:?} {} Hz {} hits, {} matched, {} extra",
                audio.sample_rate,
                hits.len(),
                s.matches,
                notes.len() - s.matches
            );
            assert!(s.recall >= 0.93 && s.precision >= if pitches == [38] { 0.66 } else { 0.875 });
        }
    }
}

fn piano_chords() -> Vec<RefNote> {
    // Root-position triads, one per second.
    let roots = [60_u8, 65, 67, 60, 57, 62];
    roots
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
        .collect()
}

#[test]
fn polyphonic_piano_chords() {
    let (s, secs) = melodic(StemKind::Piano, &piano_chords(), 6.5, 5);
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
    let audio = drum_audio(&hits, 9.0, false);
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
    assert!(s.recall >= 0.98 && s.f1 >= 0.97, "{s:?}");
    if let Some((bpm, _)) = tempo {
        let err = (bpm - 120.0)
            .abs()
            .min((bpm - 60.0).abs())
            .min((bpm - 240.0).abs());
        assert!(err < 3.0, "tempo {bpm}");
    }
}

/// Set OVERDAW_AUDIO and OVERDAW_MIDI to an aligned solo piano recording and SMF.
/// A shorter audio excerpt must start at time zero of the MIDI performance.
#[test]
#[ignore = "requires a local paired recording"]
fn paired_recording() {
    use daw_engine::audio_to_midi::{AudioSource, TranscriptionMode, ingest};
    let cancel = AtomicBool::new(false);
    let source = AudioSource::File(std::env::var_os("OVERDAW_AUDIO").unwrap().into());
    let audio = ingest::load_audio(&source, &cancel, &|_| {}).unwrap();
    let mono = ingest::prepare_for_transcription(&audio).unwrap();
    let midi = daw_core::import_midi_file(std::path::Path::new(
        &std::env::var_os("OVERDAW_MIDI").unwrap(),
    ))
    .unwrap();
    let tempo = daw_core::TempoMap::new(midi.bpm.unwrap_or(120.), &midi.tempo_points);
    let mut refs: Vec<_> = midi
        .tracks
        .iter()
        .flat_map(|t| &t.notes)
        .map(|n| RefNote {
            pitch: n.pitch,
            velocity: n.velocity,
            start: tempo.tick_to_seconds(n.start_tick),
            end: tempo
                .tick_to_seconds(n.end_tick())
                .min(audio.duration_secs()),
        })
        .filter(|n| n.start < audio.duration_secs())
        .collect();
    refs.sort_by(|a, b| a.start.total_cmp(&b.start));
    assert!(!refs.is_empty());
    let pedal: Vec<(f64, bool)> = midi
        .tracks
        .iter()
        .flat_map(|t| &t.control_events)
        .filter(|c| c.kind == daw_core::MidiControlKind::ControlChange(64))
        .map(|c| (tempo.tick_to_seconds(c.tick), c.value >= 64))
        .collect();
    let keys = refs.clone();
    sustain_extend(&mut refs, pedal, audio.duration_secs());
    let started = Instant::now();
    let result = import_file(
        source.clone(),
        TranscriptionMode::SingleInstrument(StemKind::Piano),
    );
    report(
        "import vs keys",
        &score(&keys, &result.stems[0].notes, false),
        started.elapsed().as_secs_f64(),
        audio.duration_secs(),
    );
    report(
        "file import",
        &score(&refs, &result.stems[0].notes, false),
        started.elapsed().as_secs_f64(),
        audio.duration_secs(),
    );
    use daw_engine::audio_to_midi::{
        PipelineConfig, SeparatorBackend,
        worker::{PipelineProgress, Quality, spawn_pipeline_with_quality},
    };
    let started = Instant::now();
    let (rx, _cancel) = spawn_pipeline_with_quality(
        PipelineConfig {
            source: source.clone(),
            mode: TranscriptionMode::SingleInstrument(StemKind::Piano),
            enabled_stems: vec![StemKind::Piano],
            backend: SeparatorBackend::LocalOnnx,
            transcription: TranscriptionConfig::import_defaults(StemKind::Piano),
            audio_staging_dir: None,
            prune_out_of_key_bleed: false,
        },
        Quality::CrossCheck,
    )
    .unwrap();
    let verified = loop {
        match rx.recv().unwrap() {
            PipelineProgress::Ready(result) => break result,
            PipelineProgress::Error(error) => panic!("{error}"),
            PipelineProgress::Cancelled => panic!("unexpected cancellation"),
            _ => {}
        }
    };
    let notes = &verified.stems[0].notes;
    assert_eq!(notes.len(), result.stems[0].notes.len());
    report(
        "cross-check result",
        &score(&refs, notes, false),
        started.elapsed().as_secs_f64(),
        audio.duration_secs(),
    );
    let (confirmed, flagged): (Vec<_>, Vec<_>) = notes
        .iter()
        .copied()
        .partition(|n| n.confidence.unwrap_or(0.) >= 0.5);
    println!(
        "Cross-check {} supported (precision {:.2}), {} flagged (precision {:.2}), velocity r {:.2}",
        confirmed.len(),
        score(&refs, &confirmed, false).precision,
        flagged.len(),
        score(&refs, &flagged, false).precision,
        score(&refs, notes, false).velocity_corr
    );
    let model = local_melodic_transcriber_box();
    for (onset_threshold, frame_threshold) in [(0.38, 0.25), (0.6, 0.25), (0.6, 0.5)] {
        let start = Instant::now();
        let output = transcribe_stem_detailed(
            StemKind::Piano,
            &mono,
            model.as_ref(),
            &TranscriptionConfig {
                onset_threshold,
                frame_threshold,
                ..Default::default()
            },
            &cancel,
            &|_| {},
        )
        .unwrap();
        assert!(output.warning.is_none(), "{:?}", output.warning);
        println!(
            "{} {} reference, {} detected",
            model.effective_label(),
            refs.len(),
            output.notes.len()
        );
        report(
            &format!("piano {onset_threshold}/{frame_threshold}"),
            &score(&refs, &output.notes, false),
            start.elapsed().as_secs_f64(),
            audio.duration_secs(),
        );
    }
}

/// MAESTRO-style sounding durations: a key released while the sustain pedal
/// is down rings until the pedal lifts or the same key is struck again.
fn sustain_extend(notes: &mut [RefNote], mut pedal: Vec<(f64, bool)>, limit: f64) {
    pedal.sort_by(|a, b| a.0.total_cmp(&b.0));
    let down_at = |t: f64| {
        pedal
            .iter()
            .take_while(|(at, _)| *at <= t)
            .last()
            .is_some_and(|(_, down)| *down)
    };
    let next_up = |t: f64| {
        pedal
            .iter()
            .find(|(at, down)| *at > t && !*down)
            .map_or(limit, |(at, _)| *at)
    };
    for i in 0..notes.len() {
        let release = notes[i].end;
        if !down_at(release) {
            continue;
        }
        let restrike = notes[i + 1..]
            .iter()
            .find(|n| n.pitch == notes[i].pitch && n.start >= release)
            .map_or(limit, |n| n.start);
        notes[i].end = next_up(release).min(restrike).min(limit).max(release);
    }
}

fn import_file(
    source: daw_engine::AudioSource,
    mode: daw_engine::TranscriptionMode,
) -> daw_engine::ImportResult {
    use daw_engine::audio_to_midi::{
        PipelineConfig, SeparatorBackend, stems::LocalOnnxSeparator, worker::run_pipeline,
    };
    let config = PipelineConfig {
        source,
        mode,
        enabled_stems: StemKind::ALL.to_vec(),
        backend: SeparatorBackend::LocalOnnx,
        transcription: TranscriptionConfig::import_defaults(
            mode.direct_kind().unwrap_or(StemKind::Other),
        ),
        audio_staging_dir: None,
        prune_out_of_key_bleed: false,
    };
    let model = local_melodic_transcriber_box();
    let result = run_pipeline(
        &config,
        &LocalOnnxSeparator::new(),
        model.as_ref(),
        &AtomicBool::new(false),
        &std::sync::mpsc::channel().0,
    )
    .unwrap();
    println!(
        "{} / {} {:?}",
        result.separator_label, result.transcriber_label, result.warnings
    );
    if cfg!(feature = "onnx") {
        assert!(
            !result.transcriber_label.contains("fallback")
                && !result.transcriber_label.contains("DSP")
        );
        assert!(!result.warnings.iter().any(|s| s.contains("unavailable")));
        if mode.direct_kind() != Some(StemKind::Drums) {
            assert!(result.transcriber_label.contains("Basic Pitch"));
        }
        if mode.direct_kind().is_none() {
            assert!(result.separator_label.starts_with("HTDemucs"));
        }
    } else if mode.direct_kind() == Some(StemKind::Drums) {
        assert!(result.transcriber_label.contains("DSP drums"));
    } else {
        assert!(result.transcriber_label.contains("spectral"));
    }
    result
}

fn write_wav(path: &std::path::Path, audio: &AudioBuffer) {
    let mut wav = hound::WavWriter::create(
        path,
        hound::WavSpec {
            channels: 1,
            sample_rate: SR,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        },
    )
    .unwrap();
    for &x in &audio.channels[0] {
        wav.write_sample(x).unwrap();
    }
    wav.finalize().unwrap();
}

#[test]
#[cfg_attr(feature = "onnx", ignore = "requires Basic Pitch weights")]
fn isolated_file_import() {
    use daw_engine::{AudioSource, TranscriptionMode};
    let dir = tempfile::tempdir().unwrap();
    for (kind, refs, seconds, harmonics) in [
        (StemKind::Other, melody(64, 14), 7.5, 4),
        (StemKind::Bass, melody(36, 14), 7.5, 6),
        (StemKind::Piano, piano_chords(), 6.5, 5),
    ] {
        let path = dir.path().join(format!("{kind:?}.wav"));
        write_wav(&path, &render_tonal(&refs, seconds, harmonics));
        let start = Instant::now();
        let result = import_file(
            AudioSource::File(path),
            TranscriptionMode::SingleInstrument(kind),
        );
        assert_eq!(result.stems.len(), 1);
        assert_eq!(result.stems[0].kind, kind);
        let notes = &result.stems[0].notes;
        let s = score(&refs, notes, false);
        println!(
            "{kind:?} {} reference, {} detected",
            refs.len(),
            notes.len()
        );
        report(kind.label(), &s, start.elapsed().as_secs_f64(), seconds);
        assert!(
            s.recall >= 0.9 && s.f1 >= 0.8 && s.onset_err_ms < 20.,
            "{s:?}"
        );
    }
}

#[cfg(feature = "onnx")]
#[test]
#[ignore = "requires HTDemucs, Basic Pitch and OaF weights"]
fn neural_import() {
    use daw_engine::{AudioSource, TranscriptionMode};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lead.wav");
    let refs = melody(64, 14);
    write_wav(&path, &render_tonal(&refs, 7.5, 4));
    let start = Instant::now();
    let result = import_file(AudioSource::File(path), TranscriptionMode::SixStemHybrid);
    assert!(result.transcriber_label.contains("OaF"));
    assert!(result.stems.iter().any(|s| s.is_drum && s.notes.is_empty()));
    let all: Vec<_> = result
        .stems
        .iter()
        .flat_map(|s| &s.notes)
        .copied()
        .collect();
    let s = score(&refs, &all, false);
    report("full song", &s, start.elapsed().as_secs_f64(), 7.5);
    assert!(s.recall >= 0.9 && s.precision >= 0.4, "{s:?}");
}

/// Kick, snare, hi-hat, tom and cymbal, the classes drum benchmarks label.
fn drum_class(pitch: u8) -> Option<u8> {
    Some(match pitch {
        35 | 36 => 36,
        37..=40 => 38,
        42 | 44 | 46 => 42,
        41 | 43 | 45 | 47 | 48 | 50 => 45,
        49 | 51..=53 | 55 | 57 | 59 => 49,
        _ => return None,
    })
}

fn read_reference_midi(path: &std::path::Path, limit: f64) -> Vec<RefNote> {
    let midi = daw_core::import_midi_file(path).unwrap();
    let tempo = daw_core::TempoMap::new(midi.bpm.unwrap_or(120.), &midi.tempo_points);
    midi.tracks
        .iter()
        .flat_map(|t| &t.notes)
        .map(|n| RefNote {
            pitch: n.pitch,
            velocity: n.velocity,
            start: tempo.tick_to_seconds(n.start_tick),
            end: tempo.tick_to_seconds(n.end_tick()).min(limit),
        })
        .filter(|n| n.start < limit)
        .collect()
}

#[derive(Default)]
struct Reference {
    melodic: Vec<RefNote>,
    drums: Vec<RefNote>,
    guitar: Vec<RefNote>,
}

fn deduplicate_reference(notes: &mut Vec<RefNote>, drums: bool) {
    notes.sort_by(|a, b| a.start.total_cmp(&b.start));
    let class = |p| if drums { drum_class(p).unwrap_or(p) } else { p };
    let mut kept: Vec<RefNote> = Vec::new();
    for n in notes.drain(..) {
        if !kept
            .iter()
            .rev()
            .take_while(|k| n.start - k.start <= ONSET_TOL)
            .any(|k| class(k.pitch) == class(n.pitch))
        {
            kept.push(n);
        }
    }
    *notes = kept;
}

#[test]
fn pitched_reference_chords_do_not_collapse_into_drum_classes() {
    // F2 and G2 both map to toms for drums, but form two distinct pitches.
    let mut notes = [41, 43, 41]
        .map(|pitch| RefNote {
            pitch,
            velocity: 90,
            start: 0.,
            end: 0.5,
        })
        .to_vec();
    deduplicate_reference(&mut notes, false);
    assert_eq!(notes.len(), 2);
    deduplicate_reference(&mut notes, true);
    assert_eq!(notes.len(), 1);
}

/// Reference notes and drum hits for one labelled recording:
/// - `.csv` with `start,end,pitch` columns (Children's Song Dataset);
/// - `.txt` lines of `seconds CLASS` with KD/SD/HH/TT/CY (MDB Drums);
/// - `.mid`, all notes melodic;
/// - a Slakh track folder, split into drums and pitched stems by `metadata.yaml`.
fn read_reference(path: &std::path::Path, limit: f64) -> Reference {
    let text = || std::fs::read_to_string(path).unwrap();
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let mut guitar = Vec::new();
    let (mut melodic, mut drums) = (Vec::new(), Vec::new());
    if path.is_dir() {
        let meta = std::fs::read_to_string(path.join("metadata.yaml")).unwrap();
        let mut stem = None;
        let mut instrument = "";
        for line in meta.lines() {
            let t = line.trim();
            if line.starts_with("  S") && t.ends_with(':') {
                stem = Some(t.trim_end_matches(':').to_owned());
                instrument = "";
            } else if let Some(class) = t.strip_prefix("inst_class:") {
                instrument = class.trim();
            } else if let (Some(s), Some(v)) = (&stem, t.strip_prefix("is_drum:")) {
                let midi = path.join("MIDI").join(format!("{s}.mid"));
                if midi.exists() {
                    let mut notes = read_reference_midi(&midi, limit);
                    if v.trim() == "true" {
                        drums.extend(notes);
                    } else {
                        // Slakh's bass renders sound an octave below their
                        // MIDI (checked against the stem audio's fundamental).
                        if instrument == "Bass" {
                            for n in &mut notes {
                                n.pitch = n.pitch.saturating_sub(12);
                            }
                        }
                        if instrument == "Guitar" {
                            guitar.extend_from_slice(&notes);
                        }
                        melodic.extend(notes);
                    }
                }
            }
        }
    } else if ext == "csv" {
        for line in text().lines().skip(1) {
            let f: Vec<&str> = line.split(',').collect();
            let (start, end) = (f[0].parse().unwrap(), f[1].parse().unwrap());
            if start < limit {
                melodic.push(RefNote {
                    pitch: f[2].trim().parse().unwrap(),
                    velocity: 100,
                    start,
                    end,
                });
            }
        }
    } else if ext == "txt" {
        for line in text().lines() {
            let mut f = line.split_whitespace();
            let (Some(t), Some(c)) = (f.next(), f.next()) else {
                continue;
            };
            let pitch = match c {
                "KD" => 36,
                "SD" => 38,
                "HH" => 42,
                "TT" => 45,
                "CY" => 49,
                _ => continue,
            };
            let start: f64 = t.parse().unwrap();
            if start < limit {
                drums.push(RefNote {
                    pitch,
                    velocity: 100,
                    start,
                    end: start + 0.05,
                });
            }
        }
    } else {
        melodic = read_reference_midi(path, limit);
    }
    deduplicate_reference(&mut melodic, false);
    deduplicate_reference(&mut guitar, false);
    deduplicate_reference(&mut drums, true);
    Reference {
        melodic,
        drums,
        guitar,
    }
}

/// Score a labelled recording through the real file import.
/// OVERDAW_AUDIO: the recording. OVERDAW_REF: see `read_reference`.
/// OVERDAW_MODE: piano, bass, guitar, other, vocals (single instrument),
/// melody, drums or song (6-stem separation). Prints one table row.
#[test]
#[ignore = "requires a local labelled recording"]
fn labelled_recording() {
    use daw_engine::audio_to_midi::{AudioSource, TranscriptionMode, ingest};
    let audio_path: std::path::PathBuf = std::env::var_os("OVERDAW_AUDIO").unwrap().into();
    let source = AudioSource::File(audio_path.clone());
    let audio = ingest::load_audio(&source, &AtomicBool::new(false), &|_| {}).unwrap();
    let secs = audio.duration_secs();
    let reference: std::path::PathBuf = std::env::var_os("OVERDAW_REF").unwrap().into();
    let Reference {
        mut melodic,
        drums,
        guitar,
    } = read_reference(&reference, secs);
    // OVERDAW_REF2: a second part mixed into the same recording (for
    // example a sung line over an instrumental). Its pitched notes are added.
    let vocal_reference = std::env::var_os("OVERDAW_REF2")
        .map(|second| read_reference(std::path::Path::new(&second), secs).melodic)
        .unwrap_or_default();
    if !vocal_reference.is_empty() {
        melodic.extend_from_slice(&vocal_reference);
        melodic.sort_by(|a, b| a.start.total_cmp(&b.start));
    }
    let mode = match std::env::var("OVERDAW_MODE").unwrap().as_str() {
        "piano" => TranscriptionMode::SingleInstrument(StemKind::Piano),
        "bass" => TranscriptionMode::SingleInstrument(StemKind::Bass),
        "guitar" => TranscriptionMode::SingleInstrument(StemKind::Guitar),
        "other" => TranscriptionMode::SingleInstrument(StemKind::Other),
        "vocals" => TranscriptionMode::SingleInstrument(StemKind::Vocals),
        "melody" => TranscriptionMode::Melody,
        "drums" => TranscriptionMode::Drums,
        "song" => TranscriptionMode::SixStemHybrid,
        other => panic!("unknown OVERDAW_MODE {other}"),
    };
    let started = Instant::now();
    let result = import_file(source.clone(), mode);
    if std::env::var_os("OVERDAW_COMPARE").is_some() {
        use daw_engine::audio_to_midi::{
            PipelineConfig, SeparatorBackend,
            worker::{PipelineProgress, Quality, spawn_pipeline_with_quality},
        };
        let base: Vec<_> = result
            .stems
            .iter()
            .filter(|s| !s.is_drum)
            .flat_map(|s| s.notes.iter().copied())
            .collect();
        report(
            "standard",
            &score(&melodic, &base, false),
            started.elapsed().as_secs_f64(),
            secs,
        );
        let now = Instant::now();
        let (rx, _cancel) = spawn_pipeline_with_quality(
            PipelineConfig {
                source,
                mode,
                enabled_stems: StemKind::ALL.to_vec(),
                backend: SeparatorBackend::LocalOnnx,
                transcription: TranscriptionConfig::import_defaults(
                    mode.direct_kind().unwrap_or(StemKind::Other),
                ),
                audio_staging_dir: None,
                prune_out_of_key_bleed: false,
            },
            Quality::CrossCheck,
        )
        .unwrap();
        loop {
            match rx.recv().unwrap() {
                PipelineProgress::Ready(v) => {
                    let notes: Vec<_> = v
                        .stems
                        .iter()
                        .filter(|s| !s.is_drum)
                        .flat_map(|s| s.notes.iter().copied())
                        .collect();
                    println!(
                        "{} controls {} {:?}",
                        audio_path.display(),
                        v.stems
                            .iter()
                            .map(|s| s.control_events.len())
                            .sum::<usize>(),
                        v.warnings
                    );
                    report(
                        "cross-check",
                        &score(&melodic, &notes, false),
                        now.elapsed().as_secs_f64(),
                        secs,
                    );
                    assert!(!v.warnings.iter().any(|s| s.contains("CREPE unavailable")));
                    return;
                }
                PipelineProgress::Error(e) => panic!("{e}"),
                PipelineProgress::Cancelled => panic!("cancelled"),
                _ => {}
            }
        }
    }
    let elapsed = started.elapsed().as_secs_f64();
    let name = audio_path
        .file_stem()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let estimated_melodic: Vec<TranscribedNote> = result
        .stems
        .iter()
        .filter(|s| !s.is_drum)
        .flat_map(|s| &s.notes)
        .copied()
        .collect();
    let estimated_drums: Vec<TranscribedNote> = result
        .stems
        .iter()
        .filter(|s| s.is_drum)
        .flat_map(|s| &s.notes)
        .filter(|n| drum_class(n.pitch).is_some())
        .copied()
        .collect();
    if let Some(dump) = std::env::var_os("OVERDAW_DUMP") {
        let mut csv = String::from("stem,pitch,start,end,velocity\n");
        for s in &result.stems {
            for n in &s.notes {
                csv += &format!(
                    "{:?},{},{:.4},{:.4},{}\n",
                    s.kind, n.pitch, n.start_secs, n.end_secs, n.velocity
                );
            }
        }
        std::fs::write(dump, csv).unwrap();
    }
    for s in &result.stems {
        let mut pitches = std::collections::BTreeMap::new();
        if s.is_drum {
            for n in &s.notes {
                *pitches.entry(n.pitch).or_insert(0) += 1;
            }
        }
        let own = if s.is_drum {
            String::new()
        } else {
            // Precision of this stem alone against the pooled pitched reference.
            let mut text = format!(" own P {:.2}", score(&melodic, &s.notes, false).precision);
            if std::env::var_os("OVERDAW_OCTAVES").is_some() {
                for shift in [-12_i16, 12] {
                    let moved: Vec<TranscribedNote> = s
                        .notes
                        .iter()
                        .map(|n| TranscribedNote {
                            pitch: (i16::from(n.pitch) + shift).clamp(0, 127) as u8,
                            ..*n
                        })
                        .collect();
                    text += &format!(
                        " P@{shift:+} {:.2}",
                        score(&melodic, &moved, false).precision
                    );
                }
            }
            if s.kind == StemKind::Guitar && reference.is_dir() {
                let g = score(&guitar, &s.notes, false);
                text += &format!(
                    " guitar-only {}/{} matched, {} false positives, F1 {:.2}",
                    g.matches,
                    guitar.len(),
                    s.notes.len() - g.matches,
                    g.f1
                );
            }
            if s.kind == StemKind::Vocals && !vocal_reference.is_empty() {
                let v = score(&vocal_reference, &s.notes, false);
                text += &format!(
                    " sung line P {:.2} R {:.2} F1 {:.2}",
                    v.precision, v.recall, v.f1
                );
            }
            text
        };
        println!(
            "  stem {:?}: {} notes {pitches:?} rms {:.1} dB{own}",
            s.kind,
            s.notes.len(),
            s.profile.rms_db
        );
    }
    if !melodic.is_empty() {
        let pitched = score(&melodic, &estimated_melodic, false);
        println!("{name}: {} reference notes", melodic.len());
        // Keep exact counts so pooled scores don't inherit rounding error
        // from per-recording precision and recall.
        println!(
            "{name}: {} matched, {} false positives, {} missed",
            pitched.matches,
            estimated_melodic.len() - pitched.matches,
            melodic.len() - pitched.matches,
        );
        report(&format!("{name} notes"), &pitched, elapsed, secs);
    } else if !estimated_melodic.is_empty() {
        println!(
            "{name}: {} pitched notes with no pitched reference",
            estimated_melodic.len()
        );
    }
    if !drums.is_empty() {
        println!("{name}: {} reference hits", drums.len());
        let class_of = |n: &RefNote| drum_class(n.pitch);
        report(
            &format!("{name} drums"),
            &score(&drums, &estimated_drums, true),
            elapsed,
            secs,
        );
        for (label, class) in [("kick", 36), ("snare", 38), ("hi-hat", 42)] {
            let r: Vec<RefNote> = drums
                .iter()
                .filter(|n| class_of(n) == Some(class))
                .copied()
                .collect();
            let e: Vec<TranscribedNote> = estimated_drums
                .iter()
                .filter(|n| drum_class(n.pitch) == Some(class))
                .copied()
                .collect();
            if !r.is_empty() {
                let s = score(&r, &e, true);
                println!(
                    "  {label:<7} ref {:4}  est {:4}  P {:.2}  R {:.2}  F1 {:.2}",
                    r.len(),
                    e.len(),
                    s.precision,
                    s.recall,
                    s.f1
                );
            }
        }
    } else if !estimated_drums.is_empty() {
        println!(
            "{name}: {} drum hits with no drum reference",
            estimated_drums.len()
        );
    }
}

#[test]
#[ignore = "Long-running file pipeline stress test"]
fn long_performance() {
    use daw_engine::{
        AudioSource, TranscriptionMode,
        audio_to_midi::{
            PipelineConfig, SeparatorBackend,
            review::Samples,
            worker::{PipelineProgress, Quality, spawn_pipeline_with_quality},
        },
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("long.wav");
    let mut notes = melody(60, 600);
    for n in &mut notes {
        n.start -= 0.25;
        n.end -= 0.25;
    }
    write_wav(&path, &render_tonal(&notes, 300., 4));
    let start = Instant::now();
    let (rx, _cancel) = spawn_pipeline_with_quality(
        PipelineConfig {
            source: AudioSource::File(path),
            mode: TranscriptionMode::SingleInstrument(StemKind::Other),
            enabled_stems: vec![StemKind::Other],
            backend: SeparatorBackend::LocalOnnx,
            transcription: TranscriptionConfig::import_defaults(StemKind::Other),
            audio_staging_dir: None,
            prune_out_of_key_bleed: false,
        },
        Quality::CrossCheck,
    )
    .unwrap();
    loop {
        match rx.recv().unwrap() {
            PipelineProgress::Ready(result) => {
                assert!(matches!(
                    result.source_audio.as_ref().unwrap().samples,
                    Samples::File(_)
                ));
                let estimated = &result.stems[0].notes;
                let metrics = score(&notes, estimated, false);
                report(
                    "five minutes",
                    &metrics,
                    start.elapsed().as_secs_f64(),
                    300.,
                );
                assert!(metrics.f1 > 0.95);
                for boundary in (30..300).step_by(30) {
                    let hits: Vec<_> = estimated
                        .iter()
                        .filter(|n| (n.start_secs - boundary as f64).abs() <= ONSET_TOL)
                        .collect();
                    assert_eq!(hits.len(), 1, "at {boundary}");
                    assert_eq!(hits[0].pitch, notes[boundary * 2].pitch);
                    assert!(hits[0].confidence.unwrap() >= 0.5);
                }
                break;
            }
            PipelineProgress::Error(e) => panic!("{e}"),
            PipelineProgress::Cancelled => panic!("cancelled"),
            _ => {}
        }
    }
}
