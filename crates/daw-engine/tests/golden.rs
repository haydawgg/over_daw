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

#![allow(clippy::unwrap_used)]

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
    // The corpus was recorded when songs started at 0.8. Rendering at that level still
    // has to match it, which is what keeps a saved song sounding as it did.
    project.master_volume = 0.8;
    for track in &mut project.tracks {
        if !track.is_group() && !track.is_return() {
            track.volume = 0.8;
        }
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
    let scratch = tempfile::tempdir().unwrap();
    let dir = scratch.path();
    let bless = std::env::var("OVERDAW_BLESS_GOLDEN").as_deref() == Ok("1");
    let mut failures = Vec::new();
    for name in FIXTURES {
        let project = fixture(name, dir);
        let samples = render(&project, &dir.join(format!("{name}.wav")));
        assert!(samples.iter().all(|s| s.is_finite()), "{name}: non-finite");
        let fp = fingerprint(&samples);
        assert!(
            fp.iter().any(|(l, r)| *l > 1e-4 || *r > 1e-4),
            "{name}: fixture rendered silence"
        );
        let path = golden_path(name);
        if bless {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, encode(&fp)).unwrap();
            continue;
        }
        let expected = match std::fs::read_to_string(&path) {
            Ok(text) => decode(&text),
            Err(err) => {
                failures.push(format!("{}: {err}", path.display()));
                continue;
            }
        };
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
    let scratch = tempfile::tempdir().unwrap();
    let dir = scratch.path();
    let project = fixture("fx_chain", dir);
    let a = render(&project, &dir.join("a.wav"));
    let b = render(&project, &dir.join("b.wav"));
    assert!(null_diff_dbfs(&a, &b) < -140.0);
}

#[test]
fn neutral_cross_pass_detector_nulls_against_the_dry_mix() {
    let scratch = tempfile::tempdir().unwrap();
    let dir = scratch.path();
    let mut project = fixture("sidechain_from_group", dir);
    let mut compressor = project.tracks[0].clap_effects.pop().unwrap();
    compressor.state_blob =
        daw_plugins::preset_state("org.overdaw.compressor", &[(1, 1.), (5, 0.), (6, 1.)])
            .unwrap()
            .into();
    for bpm in [120., 112.] {
        project.transport.bpm = bpm;
        let dry = render(&project, &dir.join(format!("dry-{bpm}.wav")));
        project.tracks[0].clap_effects.push(compressor);
        let detector = render(&project, &dir.join(format!("detector-{bpm}.wav")));
        compressor = project.tracks[0].clap_effects.pop().unwrap();
        assert_eq!(dry.len(), detector.len());
        let error = null_diff_dbfs(&dry, &detector);
        assert!(
            error < -140.,
            "neutral detector at {bpm} BPM, peak error {error} dBFS"
        );
    }
}
