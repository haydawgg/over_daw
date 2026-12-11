use std::collections::HashMap;
use std::path::{Path, PathBuf};

use daw_core::ClapPluginConfig;
use daw_plugins::{DrumPadMeta, RACK_BASE_KEY};

use crate::audio_input::write_recording_wav;
use crate::clap_host::BUILTIN_BUNDLE_PATH;
use crate::sample_refs::{SampleRef, set_pad_sample_ref};

use super::{AudioBuffer, TranscribedNote};

#[derive(Debug, Clone)]
pub struct ExtractedDrumKit {
    pub plugin_config: ClapPluginConfig,
    pub remapped_notes: Vec<TranscribedNote>,
    pub pad_count: usize,
}

struct PadSpec {
    pad_index: usize,
    name: &'static str,
    gm_pitches: &'static [u8],
    slice_secs: f64,
    choke_group: u8,
}

const PAD_SPECS: &[PadSpec] = &[
    PadSpec {
        pad_index: 0,
        name: "Kick",
        gm_pitches: &[35, 36],
        slice_secs: 0.32,
        choke_group: 0,
    },
    PadSpec {
        pad_index: 1,
        name: "Rim",
        gm_pitches: &[37],
        slice_secs: 0.16,
        choke_group: 0,
    },
    PadSpec {
        pad_index: 2,
        name: "Snare",
        gm_pitches: &[38, 40],
        slice_secs: 0.34,
        choke_group: 0,
    },
    PadSpec {
        pad_index: 3,
        name: "Clap",
        gm_pitches: &[39],
        slice_secs: 0.28,
        choke_group: 0,
    },
    PadSpec {
        pad_index: 4,
        name: "Low Tom",
        gm_pitches: &[41, 43],
        slice_secs: 0.45,
        choke_group: 0,
    },
    PadSpec {
        pad_index: 5,
        name: "Mid Tom",
        gm_pitches: &[45, 47],
        slice_secs: 0.40,
        choke_group: 0,
    },
    PadSpec {
        pad_index: 6,
        name: "Closed Hat",
        gm_pitches: &[42, 44],
        slice_secs: 0.14,
        choke_group: 1,
    },
    PadSpec {
        pad_index: 7,
        name: "High Tom",
        gm_pitches: &[48, 50],
        slice_secs: 0.36,
        choke_group: 0,
    },
    PadSpec {
        pad_index: 8,
        name: "Ride",
        gm_pitches: &[51, 59],
        slice_secs: 0.70,
        choke_group: 0,
    },
    PadSpec {
        pad_index: 9,
        name: "Bell",
        gm_pitches: &[53, 56],
        slice_secs: 0.45,
        choke_group: 0,
    },
    PadSpec {
        pad_index: 10,
        name: "Open Hat",
        gm_pitches: &[46],
        slice_secs: 0.55,
        choke_group: 1,
    },
    PadSpec {
        pad_index: 11,
        name: "Crash",
        gm_pitches: &[49, 52, 55, 57],
        slice_secs: 0.90,
        choke_group: 0,
    },
    PadSpec {
        pad_index: 12,
        name: "Clave",
        gm_pitches: &[75],
        slice_secs: 0.18,
        choke_group: 0,
    },
];

/// Samples the cleanest isolated hits from `drum_audio` into WAV one-shots
/// (in a new folder under `kit_root`, normally import staging space) and
/// builds an `OverDAW Drum Rack` configuration + pad-remapped MIDI notes.
#[must_use]
pub fn extract_song_drum_kit(
    kit_root: &Path,
    title: &str,
    drum_audio: &AudioBuffer,
    drum_notes: &[TranscribedNote],
) -> Option<ExtractedDrumKit> {
    let frames = drum_audio.frames();
    let sr = drum_audio.sample_rate;
    if frames < 2048 || sr == 0 || drum_notes.is_empty() {
        return None;
    }

    let safe: String = title
        .chars()
        .take(28)
        .map(|c| {
            if c.is_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let kit_dir: PathBuf = kit_root.join(format!("{}-{stamp}", safe.trim_matches('_')));
    std::fs::create_dir_all(&kit_dir).ok()?;

    let left = &drum_audio.channels[0];
    let right = drum_audio.channels.get(1).unwrap_or(left);

    let mut state_blob = daw_plugins::preset_state(daw_plugins::DRUM_RACK_ID, &[])?;
    let mut pitch_to_pad: HashMap<u8, u8> = HashMap::new();
    let mut pad_count = 0_usize;

    for spec in PAD_SPECS {
        let candidates: Vec<(usize, &TranscribedNote)> = drum_notes
            .iter()
            .enumerate()
            .filter(|(_, n)| spec.gm_pitches.contains(&n.pitch))
            .collect();
        if candidates.is_empty() {
            continue;
        }

        // Score hits by (isolation from other pieces) * (velocity) so we sample the cleanest hit.
        let best = candidates.iter().copied().max_by(|(_, a), (_, b)| {
            let score = |note: &TranscribedNote| -> f64 {
                let nearest_other = drum_notes
                    .iter()
                    .filter(|other| !spec.gm_pitches.contains(&other.pitch))
                    .map(|other| (other.start_secs - note.start_secs).abs())
                    .fold(1.0_f64, f64::min);
                let next_same = drum_notes
                    .iter()
                    .filter(|other| {
                        spec.gm_pitches.contains(&other.pitch)
                            && other.start_secs > note.start_secs + 0.02
                    })
                    .map(|other| other.start_secs - note.start_secs)
                    .fold(spec.slice_secs, f64::min);
                let isolation = nearest_other.min(0.25) * 4.0;
                let headroom = (next_same / spec.slice_secs).min(1.0);
                f64::from(note.velocity) * (0.4 + 0.6 * isolation) * (0.5 + 0.5 * headroom)
            };
            score(a)
                .partial_cmp(&score(b))
                .unwrap_or(std::cmp::Ordering::Equal)
        })?;

        let hit = best.1;
        let pre_frames = (0.004 * f64::from(sr)).round() as usize;
        let center = (hit.start_secs * f64::from(sr)).round() as usize;
        let start = center.saturating_sub(pre_frames).min(frames - 1);

        // Trim slice before the next onset on any piece so bleed stays minimal.
        let next_any = drum_notes
            .iter()
            .filter(|n| n.start_secs > hit.start_secs + 0.045)
            .map(|n| n.start_secs - hit.start_secs)
            .fold(spec.slice_secs, f64::min)
            .min(spec.slice_secs);
        let slice_len = ((next_any * f64::from(sr)).round() as usize)
            .clamp((0.06 * f64::from(sr)) as usize, daw_plugins::MAX_PAD_FRAMES)
            .min(frames - start);
        if slice_len < 64 {
            continue;
        }

        let peak = left[start..start + slice_len]
            .iter()
            .chain(&right[start..start + slice_len])
            .fold(0.0_f32, |acc, &s| acc.max(s.abs()));
        if peak < 1e-4 {
            continue;
        }
        let norm = (0.89 / peak).min(6.0);
        let fade_in = (0.002 * f64::from(sr)).round().max(1.0) as usize;
        let fade_out = (slice_len / 5)
            .max((0.015 * f64::from(sr)) as usize)
            .min(slice_len);

        let mut interleaved = Vec::with_capacity(slice_len * 2);
        for i in 0..slice_len {
            let env_in = if i < fade_in {
                i as f32 / fade_in as f32
            } else {
                1.0
            };
            let env_out = if slice_len - i <= fade_out {
                (slice_len - i) as f32 / fade_out as f32
            } else {
                1.0
            };
            let g = norm * env_in * env_out;
            interleaved.push((left[start + i] * g).clamp(-1.0, 1.0));
            interleaved.push((right[start + i] * g).clamp(-1.0, 1.0));
        }

        let wav_path = kit_dir.join(format!(
            "{:02}-{}.wav",
            spec.pad_index + 1,
            spec.name.replace(' ', "_")
        ));
        if write_recording_wav(&wav_path, sr, &interleaved).is_err() {
            continue;
        }

        let meta = DrumPadMeta {
            name: spec.name.to_owned(),
            one_shot: true,
            choke_group: spec.choke_group,
            sample_rate: sr,
            frame_count: slice_len as u32,
            ..Default::default()
        };
        let sample_ref = SampleRef {
            path: wav_path.to_string_lossy().into_owned(),
            start_frame: 0,
            frames: slice_len as u32,
        };
        state_blob = set_pad_sample_ref(&state_blob, spec.pad_index, &meta, sample_ref);
        for &p in spec.gm_pitches {
            pitch_to_pad.insert(p, RACK_BASE_KEY + spec.pad_index as u8);
        }
        pad_count += 1;
    }

    if pad_count == 0 {
        return None;
    }

    let remapped_notes: Vec<TranscribedNote> = drum_notes
        .iter()
        .filter_map(|note| {
            let key = pitch_to_pad.get(&note.pitch).copied()?;
            Some(TranscribedNote {
                pitch: key,
                ..*note
            })
        })
        .collect();

    Some(ExtractedDrumKit {
        plugin_config: ClapPluginConfig {
            bundle_path: BUILTIN_BUNDLE_PATH.to_owned(),
            plugin_id: daw_plugins::DRUM_RACK_ID.to_owned(),
            plugin_name: format!("Sampled Kit ({pad_count} pads)"),
            state_blob: state_blob.into(),
            ..Default::default()
        },
        remapped_notes,
        pad_count,
    })
}
