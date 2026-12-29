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
#[cfg(feature = "neural")]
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
#[cfg(feature = "neural")]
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
