# OverDAW AI Studio context - Tests: golden renders and transcription accuracy

Generated: 2026-12-11 21:56
Repository: https://github.com/haydawgg/over_daw.git
Commit: 1fd465d (main)
Working tree: modified tracked files (packs contain the working tree)

Contents (11 files):
- `crates/daw-engine/tests/golden.rs` (346 lines, 12.2 KB)
- `crates/daw-engine/tests/transcription_accuracy.rs` (345 lines, 11.3 KB)
- `crates/daw-engine/tests/golden/fx_chain.txt` (106 lines, 1.9 KB)
- `crates/daw-engine/tests/golden/group_and_return.txt` (106 lines, 1.9 KB)
- `crates/daw-engine/tests/golden/hires_resample_pitch.txt` (106 lines, 1.9 KB)
- `crates/daw-engine/tests/golden/lfo_and_automation.txt` (106 lines, 1.9 KB)
- `crates/daw-engine/tests/golden/looped_audio.txt` (106 lines, 1.9 KB)
- `crates/daw-engine/tests/golden/note_fx_chord_arp.txt` (106 lines, 1.9 KB)
- `crates/daw-engine/tests/golden/sampler.txt` (106 lines, 1.9 KB)
- `crates/daw-engine/tests/golden/sidechain_from_group.txt` (106 lines, 1.9 KB)
- `crates/daw-engine/tests/golden/synth_dry.txt` (106 lines, 1.9 KB)

Every file is verbatim. It starts after a `### FILE` heading and a four-backtick fence, and ends at the matching fence.

---

### FILE `crates/daw-engine/tests/golden.rs` (346 lines, 12.2 KB)

````rust
//! Golden render corpus (Architecture plan, Phase 0.1).
//!
//! Each fixture project is rendered offline through the public export path
//! and reduced to a compact fingerprint (per-window RMS per channel). The
//! fingerprints are checked in under `tests/golden/*.txt`, so refactors of
//! the mixer, sequencer, resampler or plug-in hosting prove "no unintended
//! change" without storing WAVs.
//!
//! Intentional audio changes re-bless the corpus:
//! `OVERDAW_BLESS_GOLDEN=1 cargo test -p daw-engine --test golden`
//! and the commit body must say why the fingerprints moved.

use std::path::{Path, PathBuf};

use daw_core::{
    AutomationLane, ClapPluginConfig, LfoShape, ModSource, ModTarget, NoteFxConfig, Project,
    TrackModulator,
};
use daw_engine::clap_host::BUILTIN_BUNDLE_PATH;
use daw_engine::{
    ExportConfig, ExportOptions, ExportRange, WavFormat, export_project_to_wav_with_options,
};

const SAMPLE_RATE: u32 = 48_000;
/// Fingerprint window in frames (~43 ms at 48 kHz).
const WINDOW: usize = 2_048;
/// Absolute RMS tolerance per window; renders are deterministic, this only
/// absorbs cross-platform libm differences.
const TOLERANCE: f64 = 2e-4;

fn builtin(plugin_id: &str) -> ClapPluginConfig {
    ClapPluginConfig {
        bundle_path: BUILTIN_BUNDLE_PATH.to_owned(),
        plugin_id: plugin_id.to_owned(),
        ..Default::default()
    }
}

fn scratch_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("overdaw_golden_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn tone(frames: usize, rate: u32, hz: f32, amp: f32) -> Vec<f32> {
    (0..frames)
        .map(|i| (std::f32::consts::TAU * hz * i as f32 / rate as f32).sin() * amp)
        .collect()
}

fn write_tone_wav(path: &Path, rate: u32, secs: f32, hz: f32) {
    let frames = (rate as f32 * secs) as usize;
    let mono = tone(frames, rate, hz, 0.4);
    let mut interleaved = Vec::with_capacity(frames * 2);
    for s in mono {
        interleaved.push(s);
        interleaved.push(s * 0.5);
    }
    daw_engine::audio_input::write_recording_wav(path, rate, &interleaved).unwrap();
}

/// A demo project trimmed to two bars so the corpus stays fast.
fn base() -> Project {
    let mut project = Project::demo_4bar();
    let two_bars = 2 * project.transport.time_signature.ticks_per_bar();
    for track in &mut project.tracks {
        for clip in &mut track.clips {
            clip.length_ticks = clip.length_ticks.min(two_bars);
            clip.notes.retain(|n| n.start_tick < two_bars);
        }
    }
    project
}

fn fixture(name: &str, dir: &Path) -> Project {
    let mut project = base();
    let track = project.tracks[0].id;
    let bar = project.transport.time_signature.ticks_per_bar();
    match name {
        "synth_dry" => {}
        "fx_chain" => {
            let t = project.track_mut(track).unwrap();
            t.clap_effects.push(builtin("org.overdaw.eq"));
            t.clap_effects.push(builtin("org.overdaw.compressor"));
            t.clap_effects.push(builtin("org.overdaw.chorus"));
            t.clap_effects.push(builtin("org.overdaw.limiter"));
        }
        "group_and_return" => {
            let group = project.add_group_track("Group").unwrap();
            assert!(project.set_output_bus(track, Some(group)));
            let ret = project.add_return_track("Verb").unwrap();
            project
                .track_mut(ret)
                .unwrap()
                .clap_effects
                .push(daw_engine::clap_host::builtin_return_effect(false));
            assert!(project.set_send_level(track, ret, 0.6));
            project.track_mut(group).unwrap().volume = 0.7;
        }
        "sidechain_from_group" => {
            let kick = project.add_track("Kick").unwrap();
            let pulse = dir.join("pulse.wav");
            write_tone_wav(&pulse, SAMPLE_RATE, 0.1, 60.0);
            for beat in 0..8 {
                project
                    .add_audio_clip(
                        kick,
                        "Kick",
                        pulse.to_string_lossy(),
                        beat * bar / 4,
                        bar / 8,
                    )
                    .unwrap();
            }
            let group = project.add_group_track("Kick bus").unwrap();
            assert!(project.set_output_bus(kick, Some(group)));
            let mut comp = builtin("org.overdaw.compressor");
            comp.sidechain_track_id = Some(group);
            project.track_mut(track).unwrap().clap_effects.push(comp);
        }
        "hires_resample_pitch" => {
            let audio = project.add_track("Audio").unwrap();
            let wav = dir.join("hires.wav");
            write_tone_wav(&wav, 96_000, 2.0, 330.0);
            let clip_id = project
                .add_audio_clip(audio, "Hi-res", wav.to_string_lossy(), 0, bar)
                .unwrap();
            let t = project.track_mut(audio).unwrap();
            let clip = t.audio_clips.iter_mut().find(|c| c.id == clip_id).unwrap();
            clip.detune_cents = 7.0;
            project.track_mut(track).unwrap().muted = true;
        }
        "looped_audio" => {
            let audio = project.add_track("Loop").unwrap();
            let wav = dir.join("loop.wav");
            write_tone_wav(&wav, 44_100, 0.5, 220.0);
            let clip_id = project
                .add_audio_clip(audio, "Loop", wav.to_string_lossy(), 0, bar / 2)
                .unwrap();
            let t = project.track_mut(audio).unwrap();
            let clip = t.audio_clips.iter_mut().find(|c| c.id == clip_id).unwrap();
            clip.looped = true;
            clip.loop_length_ticks = Some(bar / 2);
            clip.length_ticks = 2 * bar;
            project.track_mut(track).unwrap().muted = true;
        }
        "lfo_and_automation" => {
            let other = project.add_track("Automated").unwrap();
            // Copy the demo clip so the automated track sounds too.
            let clip = project.tracks[0].clips[0].clone();
            let o = project.track_mut(other).unwrap();
            o.clips.push(clip);
            o.volume_automation = AutomationLane::default();
            o.volume_automation.enabled = true;
            o.volume_automation.insert_point(0, 0.1);
            o.volume_automation.insert_point(2 * bar, 0.9);
            let t = project.track_mut(track).unwrap();
            t.clap_effects.push(builtin("org.overdaw.eq"));
            t.modulators.push(TrackModulator {
                source: ModSource::Lfo {
                    shape: LfoShape::Sine,
                    rate_hz: 3.0,
                    sync_beats: None,
                    phase: 0.0,
                },
                targets: vec![ModTarget {
                    plugin_uid: 0,
                    slot: 1,
                    param_id: 0,
                    depth: 0.5,
                }],
            });
        }
        "note_fx_chord_arp" => {
            let t = project.track_mut(track).unwrap();
            t.note_fx.push(NoteFxConfig::Chord {
                enabled: true,
                intervals: [0, 7, 12, 0],
            });
            t.note_fx.push(NoteFxConfig::Arpeggiator {
                enabled: true,
                rate: daw_core::GridDivision::default(),
                mode: daw_core::ArpMode::default(),
                octaves: 1,
                gate: 0.5,
            });
        }
        "sampler" => {
            let left = tone(24_000, SAMPLE_RATE, 261.63, 0.5);
            let right = left.clone();
            let mut cfg = builtin("org.overdaw.sampler");
            cfg.state_blob =
                daw_engine::clap_host::pack_full_state(&[], SAMPLE_RATE, &left, &right).into();
            project.track_mut(track).unwrap().clap_instrument = Some(cfg);
        }
        other => panic!("unknown fixture {other}"),
    }
    project
}

const FIXTURES: &[&str] = &[
    "synth_dry",
    "fx_chain",
    "group_and_return",
    "sidechain_from_group",
    "hires_resample_pitch",
    "looped_audio",
    "lfo_and_automation",
    "note_fx_chord_arp",
    "sampler",
];

/// Renders a project offline and returns interleaved stereo f32.
pub fn render(project: &Project, out: &Path) -> Vec<f32> {
    let config = ExportConfig {
        sample_rate: SAMPLE_RATE,
        format: WavFormat::Float32,
        range: ExportRange::FullSong,
        tail_secs: 0.5,
        dither: false,
        normalize_target_lufs: None,
        normalize_peak_ceiling_db: None,
        container: None,
        auto_plugin_tail: false,
    };
    export_project_to_wav_with_options(project, out, config, ExportOptions::default())
        .unwrap_or_else(|e| panic!("render {}: {e}", out.display()));
    let mut reader = hound::WavReader::open(out).unwrap();
    reader.samples::<f32>().map(Result::unwrap).collect()
}

fn fingerprint(samples: &[f32]) -> Vec<(f64, f64)> {
    samples
        .chunks(WINDOW * 2)
        .map(|chunk| {
            let frames = (chunk.len() / 2).max(1) as f64;
            let (mut l, mut r) = (0.0_f64, 0.0_f64);
            for pair in chunk.as_chunks::<2>().0 {
                l += f64::from(pair[0]).powi(2);
                r += f64::from(pair[1]).powi(2);
            }
            ((l / frames).sqrt(), (r / frames).sqrt())
        })
        .collect()
}

fn golden_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("golden")
        .join(format!("{name}.txt"))
}

fn encode(fp: &[(f64, f64)]) -> String {
    let mut s = String::new();
    for (l, r) in fp {
        s.push_str(&format!("{l:.6} {r:.6}\n"));
    }
    s
}

fn decode(text: &str) -> Vec<(f64, f64)> {
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let mut it = l.split_whitespace().map(|v| v.parse::<f64>().unwrap());
            (it.next().unwrap(), it.next().unwrap())
        })
        .collect()
}

#[test]
fn golden_renders_match_the_corpus() {
    let dir = scratch_dir();
    let bless = std::env::var_os("OVERDAW_BLESS_GOLDEN").is_some();
    let mut failures = Vec::new();
    for name in FIXTURES {
        let project = fixture(name, &dir);
        let samples = render(&project, &dir.join(format!("{name}.wav")));
        assert!(samples.iter().all(|s| s.is_finite()), "{name}: non-finite");
        let fp = fingerprint(&samples);
        assert!(
            fp.iter().any(|(l, r)| *l > 1e-4 || *r > 1e-4),
            "{name}: fixture rendered silence"
        );
        let path = golden_path(name);
        if bless || !path.exists() {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, encode(&fp)).unwrap();
            continue;
        }
        let expected = decode(&std::fs::read_to_string(&path).unwrap());
        if expected.len() != fp.len() {
            failures.push(format!(
                "{name}: {} windows, expected {}",
                fp.len(),
                expected.len()
            ));
            continue;
        }
        let worst = fp
            .iter()
            .zip(&expected)
            .enumerate()
            .map(|(i, ((l, r), (el, er)))| (i, (l - el).abs().max((r - er).abs())))
            .fold((0, 0.0_f64), |a, b| if b.1 > a.1 { b } else { a });
        if worst.1 > TOLERANCE {
            failures.push(format!(
                "{name}: window {} differs by {:.6} (tolerance {TOLERANCE})",
                worst.0, worst.1
            ));
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        failures.is_empty(),
        "golden mismatches:\n{}",
        failures.join("\n")
    );
}

/// Null-test helper for parity checks (e.g. Phase 5 old vs new mixer):
/// returns the peak difference in dBFS (`-inf` for bit-identical buffers).
#[must_use]
pub fn null_diff_dbfs(a: &[f32], b: &[f32]) -> f64 {
    let peak = a
        .iter()
        .zip(b)
        .map(|(x, y)| f64::from((x - y).abs()))
        .fold(0.0_f64, f64::max);
    if a.len() != b.len() {
        return 0.0;
    }
    20.0 * peak.log10()
}

#[test]
fn renders_are_deterministic() {
    let dir = scratch_dir().join("det");
    std::fs::create_dir_all(&dir).unwrap();
    let project = fixture("fx_chain", &dir);
    let a = render(&project, &dir.join("a.wav"));
    let b = render(&project, &dir.join("b.wav"));
    let _ = std::fs::remove_dir_all(&dir);
    assert!(null_diff_dbfs(&a, &b) < -140.0);
}
````

### FILE `crates/daw-engine/tests/transcription_accuracy.rs` (345 lines, 11.3 KB)

````rust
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
````

### FILE `crates/daw-engine/tests/golden/fx_chain.txt` (106 lines, 1.9 KB)

````text
0.066707 0.071514
0.067145 0.080266
0.057875 0.075640
0.049389 0.070785
0.045193 0.067496
0.044629 0.062669
0.056036 0.059063
0.052677 0.047758
0.049458 0.039804
0.043903 0.032837
0.042520 0.031726
0.046052 0.033658
0.055416 0.043166
0.054519 0.037298
0.050257 0.033223
0.046184 0.030910
0.046650 0.030985
0.044535 0.037041
0.047025 0.039250
0.036828 0.035781
0.032586 0.038151
0.031882 0.041430
0.034222 0.044197
0.057557 0.056986
0.086862 0.068022
0.074420 0.058755
0.065155 0.050382
0.058324 0.044069
0.055828 0.043698
0.054514 0.046777
0.048910 0.053501
0.040614 0.047127
0.033241 0.043460
0.028360 0.042357
0.028790 0.041086
0.036010 0.057880
0.037742 0.064910
0.039887 0.053791
0.038318 0.041785
0.038759 0.036485
0.039370 0.033223
0.053476 0.039444
0.055711 0.042077
0.045033 0.043292
0.038828 0.042574
0.035846 0.040403
0.035129 0.036277
0.077655 0.079613
0.075273 0.076491
0.064385 0.064791
0.056641 0.062332
0.052316 0.053122
0.049077 0.052474
0.047579 0.067218
0.042025 0.060679
0.040076 0.054356
0.036357 0.046711
0.040105 0.046041
0.043779 0.043881
0.056095 0.059641
0.050369 0.059374
0.044594 0.058012
0.042191 0.051503
0.040977 0.047335
0.046603 0.050043
0.056565 0.062696
0.055080 0.060613
0.050115 0.048948
0.046335 0.039790
0.044711 0.037257
0.067758 0.058750
0.083829 0.073209
0.067163 0.060924
0.057139 0.051357
0.044721 0.045111
0.044376 0.043196
0.050723 0.044926
0.051651 0.049517
0.045070 0.047036
0.035648 0.043482
0.034817 0.046829
0.032630 0.046866
0.051602 0.050625
0.055088 0.045172
0.050151 0.042171
0.044095 0.041088
0.041848 0.040233
0.041103 0.041171
0.053520 0.049304
0.059666 0.052379
0.054405 0.049285
0.042366 0.045825
0.035297 0.043727
0.031557 0.041741
0.025118 0.032356
0.016976 0.020793
0.008821 0.010271
0.002393 0.002427
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
````

### FILE `crates/daw-engine/tests/golden/group_and_return.txt` (106 lines, 1.9 KB)

````text
0.056204 0.056243
0.058457 0.062550
0.071111 0.069348
0.073665 0.081877
0.075885 0.093863
0.114637 0.114971
0.117281 0.096594
0.117675 0.083595
0.095832 0.111879
0.107367 0.110793
0.109123 0.105098
0.105119 0.102184
0.110769 0.102100
0.106985 0.099402
0.094600 0.096052
0.079687 0.087653
0.074809 0.087485
0.064301 0.086052
0.062669 0.091121
0.064898 0.083637
0.073899 0.089965
0.086563 0.098954
0.083750 0.097640
0.087743 0.103352
0.095776 0.106181
0.096961 0.094758
0.090363 0.103943
0.085361 0.101767
0.087397 0.109195
0.107346 0.109914
0.105124 0.081533
0.091393 0.091235
0.095811 0.112174
0.099768 0.103559
0.101460 0.105517
0.106243 0.107278
0.103387 0.095683
0.096438 0.099499
0.086051 0.086888
0.071389 0.079801
0.067519 0.084035
0.060273 0.083459
0.055806 0.085312
0.067947 0.082510
0.083150 0.090779
0.084389 0.096736
0.083825 0.090771
0.117629 0.105120
0.103609 0.093912
0.085193 0.091250
0.100587 0.124924
0.118311 0.117089
0.122684 0.098034
0.152650 0.106822
0.154513 0.077881
0.143128 0.074536
0.138999 0.077849
0.144303 0.090009
0.134843 0.078880
0.139550 0.079033
0.128887 0.068000
0.118175 0.081925
0.119141 0.090264
0.128157 0.086624
0.127380 0.085221
0.138937 0.079210
0.139669 0.086313
0.147512 0.077854
0.142406 0.074584
0.132606 0.070722
0.123815 0.075245
0.103937 0.083967
0.089209 0.089625
0.091972 0.096207
0.105091 0.118796
0.109684 0.105960
0.126168 0.101652
0.133235 0.086178
0.122323 0.063408
0.125836 0.066653
0.122721 0.075944
0.120107 0.077253
0.131075 0.075371
0.119166 0.065858
0.109401 0.076029
0.113203 0.092310
0.114837 0.086543
0.116314 0.084498
0.127672 0.079375
0.129296 0.080759
0.144330 0.079425
0.136126 0.073759
0.128071 0.067768
0.124881 0.063066
0.099611 0.062044
0.086540 0.050790
0.076064 0.043758
0.063491 0.040743
0.057448 0.042861
0.050703 0.037894
0.042182 0.031505
0.036022 0.020552
0.031129 0.020732
0.028552 0.021097
0.025857 0.017289
0.022095 0.013258
````

### FILE `crates/daw-engine/tests/golden/hires_resample_pitch.txt` (106 lines, 1.9 KB)

````text
0.125142 0.062571
0.127936 0.063968
0.127152 0.063576
0.126178 0.063089
0.126498 0.063249
0.127169 0.063584
0.126761 0.063380
0.126150 0.063075
0.126683 0.063341
0.127218 0.063609
0.126511 0.063255
0.126197 0.063098
0.126914 0.063457
0.127108 0.063554
0.126341 0.063170
0.126285 0.063142
0.127117 0.063559
0.126928 0.063464
0.126201 0.063100
0.126503 0.063252
0.127182 0.063591
0.126748 0.063374
0.126117 0.063059
0.126751 0.063375
0.127177 0.063588
0.126508 0.063254
0.126195 0.063097
0.126933 0.063467
0.127116 0.063558
0.126282 0.063141
0.126345 0.063173
0.127106 0.063553
0.126920 0.063460
0.126187 0.063094
0.126515 0.063257
0.127219 0.063610
0.126676 0.063338
0.126152 0.063076
0.126761 0.063380
0.127175 0.063588
0.126489 0.063245
0.126184 0.063092
0.126996 0.063498
0.127056 0.063528
0.126269 0.063134
0.127293 0.063646
0.113691 0.056845
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
````

### FILE `crates/daw-engine/tests/golden/lfo_and_automation.txt` (106 lines, 1.9 KB)

````text
0.090605 0.090605
0.090512 0.090512
0.076773 0.076773
0.073115 0.073115
0.065470 0.065470
0.067041 0.067041
0.075769 0.075769
0.064996 0.064996
0.061577 0.061577
0.054054 0.054054
0.053849 0.053849
0.056908 0.056908
0.072885 0.072885
0.068566 0.068566
0.061912 0.061912
0.060013 0.060013
0.057050 0.057050
0.063046 0.063046
0.068423 0.068423
0.063814 0.063814
0.063040 0.063040
0.057615 0.057615
0.060115 0.060115
0.092449 0.092449
0.106734 0.106734
0.099878 0.099878
0.082863 0.082863
0.078912 0.078912
0.076918 0.076918
0.081838 0.081838
0.081884 0.081884
0.069785 0.069785
0.063217 0.063217
0.059544 0.059544
0.059686 0.059686
0.079647 0.079647
0.079807 0.079807
0.075261 0.075261
0.066693 0.066693
0.065503 0.065503
0.063013 0.063013
0.077901 0.077901
0.077016 0.077016
0.067946 0.067946
0.067089 0.067089
0.064591 0.064591
0.062074 0.062074
0.144302 0.144302
0.129670 0.129670
0.108645 0.108645
0.104730 0.104730
0.092674 0.092674
0.094111 0.094111
0.103106 0.103106
0.092077 0.092077
0.082254 0.082254
0.075396 0.075396
0.082979 0.082979
0.083024 0.083024
0.101277 0.101277
0.093010 0.093010
0.090038 0.090038
0.085839 0.085839
0.083969 0.083969
0.093355 0.093355
0.098696 0.098696
0.099786 0.099786
0.084263 0.084263
0.079069 0.079069
0.077347 0.077347
0.137357 0.137357
0.149877 0.149877
0.129567 0.129567
0.118249 0.118249
0.100447 0.100447
0.107208 0.107208
0.105380 0.105380
0.107036 0.107036
0.090493 0.090493
0.082893 0.082893
0.087293 0.087293
0.078754 0.078754
0.108419 0.108419
0.105900 0.105900
0.100657 0.100657
0.091724 0.091724
0.091686 0.091686
0.090985 0.090985
0.106783 0.106783
0.110133 0.110133
0.094595 0.094595
0.086487 0.086487
0.081203 0.081203
0.075453 0.075453
0.060982 0.060982
0.040859 0.040859
0.020428 0.020428
0.002734 0.002734
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
````

### FILE `crates/daw-engine/tests/golden/looped_audio.txt` (106 lines, 1.9 KB)

````text
0.126345 0.063173
0.127602 0.063801
0.127359 0.063680
0.128210 0.064105
0.128699 0.064349
0.127994 0.063997
0.127296 0.063648
0.127800 0.063900
0.128642 0.064321
0.128387 0.064194
0.127468 0.063734
0.108527 0.054264
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.093298 0.046649
0.127336 0.063668
0.128153 0.064076
0.128705 0.064353
0.128054 0.064027
0.127306 0.063653
0.127744 0.063872
0.128615 0.064308
0.128435 0.064218
0.127510 0.063755
0.127420 0.063710
0.128320 0.064160
0.051155 0.025577
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.037052 0.018526
0.128094 0.064047
0.128707 0.064354
0.128113 0.064056
0.127322 0.063661
0.127689 0.063845
0.128584 0.064292
0.128480 0.064240
0.127554 0.063777
0.127387 0.063694
0.128266 0.064133
0.128687 0.064344
0.098076 0.049038
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.103852 0.051926
0.128171 0.064085
0.127342 0.063671
0.127637 0.063818
0.128549 0.064274
0.128522 0.064261
0.127602 0.063801
0.127359 0.063680
0.128210 0.064105
0.128699 0.064349
0.127994 0.063997
0.127296 0.063648
0.024318 0.012159
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
````

### FILE `crates/daw-engine/tests/golden/note_fx_chord_arp.txt` (106 lines, 1.9 KB)

````text
0.049914 0.049914
0.048603 0.048603
0.037127 0.037127
0.058856 0.058856
0.047258 0.047258
0.040656 0.040656
0.057138 0.057138
0.048196 0.048196
0.035697 0.035697
0.044021 0.044021
0.034827 0.034827
0.033223 0.033223
0.054285 0.054285
0.046231 0.046231
0.042020 0.042020
0.054644 0.054644
0.044647 0.044647
0.044844 0.044844
0.055441 0.055441
0.044352 0.044352
0.048579 0.048579
0.053297 0.053297
0.044404 0.044404
0.049036 0.049036
0.047699 0.047699
0.040589 0.040589
0.042957 0.042957
0.049267 0.049267
0.037029 0.037029
0.046388 0.046388
0.046914 0.046914
0.035606 0.035606
0.039193 0.039193
0.038685 0.038685
0.028056 0.028056
0.045895 0.045895
0.043625 0.043625
0.034950 0.034950
0.047836 0.047836
0.043639 0.043639
0.033391 0.033391
0.049616 0.049616
0.045401 0.045401
0.032255 0.032255
0.051172 0.051172
0.045089 0.045089
0.032074 0.032074
0.056569 0.056569
0.049706 0.049706
0.036678 0.036678
0.060608 0.060608
0.045686 0.045686
0.045053 0.045053
0.057434 0.057434
0.046741 0.046741
0.037275 0.037275
0.044263 0.044263
0.031786 0.031786
0.036669 0.036669
0.054217 0.054217
0.044524 0.044524
0.048492 0.048492
0.059143 0.059143
0.045703 0.045703
0.050027 0.050027
0.056041 0.056041
0.045453 0.045453
0.050660 0.050660
0.053645 0.053645
0.044159 0.044159
0.052138 0.052138
0.050546 0.050546
0.036248 0.036248
0.048824 0.048824
0.045629 0.045629
0.034223 0.034223
0.050485 0.050485
0.046275 0.046275
0.035394 0.035394
0.042016 0.042016
0.035508 0.035508
0.026760 0.026760
0.047581 0.047581
0.044102 0.044102
0.032524 0.032524
0.055487 0.055487
0.046056 0.046056
0.033028 0.033028
0.054691 0.054691
0.045228 0.045228
0.033984 0.033984
0.051859 0.051859
0.044559 0.044559
0.032247 0.032247
0.020364 0.020364
0.011279 0.011279
0.002199 0.002199
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
````

### FILE `crates/daw-engine/tests/golden/sampler.txt` (106 lines, 1.9 KB)

````text
0.166976 0.166976
0.172307 0.172307
0.159965 0.159965
0.165800 0.165800
0.154826 0.154826
0.153918 0.153918
0.166751 0.166751
0.155216 0.155216
0.150843 0.150843
0.142401 0.142401
0.137289 0.137289
0.144265 0.144265
0.166029 0.166029
0.161520 0.161520
0.156951 0.156951
0.151971 0.151971
0.148206 0.148206
0.150447 0.150447
0.158027 0.158027
0.146925 0.146925
0.139858 0.139858
0.138901 0.138901
0.125603 0.125603
0.134332 0.134332
0.157720 0.157720
0.161576 0.161576
0.148989 0.148989
0.149242 0.149242
0.143618 0.143618
0.155539 0.155539
0.155703 0.155703
0.139018 0.139018
0.132034 0.132034
0.131373 0.131373
0.127779 0.127779
0.153428 0.153428
0.156598 0.156598
0.151031 0.151031
0.142664 0.142664
0.140409 0.140409
0.136310 0.136310
0.152087 0.152087
0.146179 0.146179
0.131556 0.131556
0.129921 0.129921
0.127108 0.127108
0.090313 0.090313
0.176504 0.176504
0.170198 0.170198
0.160641 0.160641
0.165236 0.165236
0.149427 0.149427
0.149156 0.149156
0.168291 0.168291
0.158038 0.158038
0.145225 0.145225
0.139425 0.139425
0.141001 0.141001
0.152411 0.152411
0.165427 0.165427
0.160507 0.160507
0.155497 0.155497
0.152341 0.152341
0.147747 0.147747
0.151838 0.151838
0.157589 0.157589
0.149010 0.149010
0.142142 0.142142
0.138906 0.138906
0.136789 0.136789
0.144418 0.144418
0.161849 0.161849
0.155343 0.155343
0.153830 0.153830
0.141876 0.141876
0.149274 0.149274
0.146400 0.146400
0.154612 0.154612
0.137249 0.137249
0.133378 0.133378
0.131018 0.131018
0.129059 0.129059
0.157298 0.157298
0.156117 0.156117
0.151021 0.151021
0.144062 0.144062
0.141950 0.141950
0.136955 0.136955
0.152124 0.152124
0.143266 0.143266
0.135651 0.135651
0.130576 0.130576
0.128800 0.128800
0.114193 0.114193
0.071466 0.071466
0.050584 0.050584
0.030399 0.030399
0.011291 0.011291
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
````

### FILE `crates/daw-engine/tests/golden/sidechain_from_group.txt` (106 lines, 1.9 KB)

````text
0.144791 0.093828
0.138922 0.085012
0.091522 0.061574
0.049171 0.049171
0.047065 0.047065
0.050247 0.050247
0.058405 0.058405
0.050936 0.050936
0.048695 0.048695
0.042908 0.042908
0.042746 0.042746
0.076868 0.053530
0.137475 0.079332
0.135110 0.075552
0.045755 0.039083
0.037277 0.037277
0.037587 0.037587
0.043250 0.043250
0.048012 0.048012
0.045443 0.045443
0.045269 0.045269
0.041517 0.041517
0.043320 0.043320
0.116664 0.079387
0.138362 0.084940
0.122806 0.075010
0.044136 0.044136
0.045476 0.045476
0.046821 0.046821
0.051642 0.051642
0.052774 0.052774
0.045592 0.045592
0.041591 0.041591
0.039293 0.039293
0.039387 0.039387
0.125421 0.074903
0.133991 0.074519
0.097515 0.057213
0.033514 0.033514
0.035338 0.035338
0.035650 0.035650
0.045510 0.045510
0.045884 0.045884
0.040984 0.040984
0.040732 0.040732
0.039319 0.039319
0.056463 0.041547
0.147578 0.097105
0.142702 0.087952
0.073873 0.055098
0.049708 0.049708
0.047005 0.047005
0.049764 0.049764
0.056116 0.056116
0.051045 0.051045
0.046100 0.046100
0.042500 0.042500
0.046882 0.046882
0.091147 0.060052
0.133819 0.076723
0.129840 0.071852
0.037297 0.037297
0.038765 0.038765
0.040157 0.040157
0.046490 0.046490
0.050355 0.050355
0.051734 0.051734
0.044114 0.044114
0.041606 0.041606
0.040776 0.040776
0.118201 0.078792
0.145763 0.090370
0.112868 0.070280
0.046956 0.046956
0.043170 0.043170
0.048550 0.048550
0.049522 0.049522
0.051376 0.051376
0.044074 0.044074
0.040710 0.040710
0.043069 0.043069
0.038915 0.038915
0.134255 0.078070
0.131373 0.073148
0.085369 0.051724
0.035139 0.035139
0.037653 0.037653
0.039167 0.039167
0.047427 0.047427
0.049926 0.049926
0.043434 0.043434
0.040013 0.040013
0.037716 0.037716
0.035086 0.035086
0.028405 0.028405
0.019088 0.019088
0.009562 0.009562
0.001282 0.001282
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
````

### FILE `crates/daw-engine/tests/golden/synth_dry.txt` (106 lines, 1.9 KB)

````text
0.080296 0.080296
0.079525 0.079525
0.066836 0.066836
0.063074 0.063074
0.055950 0.055950
0.056788 0.056788
0.063593 0.063593
0.054069 0.054069
0.050773 0.050773
0.044168 0.044168
0.043625 0.043625
0.045690 0.045690
0.058064 0.058064
0.054160 0.054160
0.048495 0.048495
0.046614 0.046614
0.043946 0.043946
0.048143 0.048143
0.051858 0.051858
0.047985 0.047985
0.047019 0.047019
0.042631 0.042631
0.044136 0.044136
0.067243 0.067243
0.077157 0.077157
0.071654 0.071654
0.058995 0.058995
0.055760 0.055760
0.053931 0.053931
0.056937 0.056937
0.056565 0.056565
0.047848 0.047848
0.043040 0.043040
0.040247 0.040247
0.040059 0.040059
0.053048 0.053048
0.052811 0.052811
0.049450 0.049450
0.043511 0.043511
0.042440 0.042440
0.040548 0.040548
0.049781 0.049781
0.048891 0.048891
0.042839 0.042839
0.042016 0.042016
0.040179 0.040179
0.038367 0.038367
0.088613 0.088613
0.079100 0.079100
0.065849 0.065849
0.063069 0.063069
0.055443 0.055443
0.055958 0.055958
0.060918 0.060918
0.054057 0.054057
0.047989 0.047989
0.043722 0.043722
0.047818 0.047818
0.047519 0.047519
0.057650 0.057650
0.052627 0.052627
0.050640 0.050640
0.047986 0.047986
0.046666 0.046666
0.051561 0.051561
0.054205 0.054205
0.054488 0.054488
0.045744 0.045744
0.042677 0.042677
0.041507 0.041507
0.073218 0.073218
0.079520 0.079520
0.068371 0.068371
0.062046 0.062046
0.052406 0.052406
0.055623 0.055623
0.054355 0.054355
0.054926 0.054926
0.046183 0.046183
0.042083 0.042083
0.044071 0.044071
0.039544 0.039544
0.054146 0.054146
0.052621 0.052621
0.049746 0.049746
0.045092 0.045092
0.044837 0.044837
0.044263 0.044263
0.051682 0.051682
0.053030 0.053030
0.045319 0.045319
0.041225 0.041225
0.038506 0.038506
0.035607 0.035607
0.028701 0.028701
0.019228 0.019228
0.009613 0.009613
0.001287 0.001287
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
0.000000 0.000000
````

