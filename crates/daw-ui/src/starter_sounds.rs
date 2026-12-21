//! Starter Sounds: drum one-shots rendered from OverDAW's own drum synth, so
//! the sample browser has something to play before any folder is added.
//! Nothing is bundled or downloaded; the files belong to the user.

use std::io;
use std::path::{Path, PathBuf};

use daw_plugins::{Drums, Kernel};

const RATE: u32 = 48_000;
const BLOCK: usize = 256;

/// Name and General MIDI drum key.
type Sound = (&'static str, u8);

/// `(factory preset, suffix in the file name, sounds)`.
const KITS: &[(&str, &str, &[Sound])] = &[
    (
        "Studio Kit",
        "Studio",
        &[
            ("Kick", 36),
            ("Snare", 38),
            ("Clap", 39),
            ("Rim", 37),
            ("Hat Closed", 42),
            ("Hat Open", 46),
            ("Tom Low", 41),
            ("Tom Mid", 45),
            ("Tom High", 48),
            ("Crash", 49),
            ("Ride", 51),
            ("Cowbell", 56),
        ],
    ),
    (
        "Punchy 808",
        "808",
        &[("Kick", 36), ("Snare", 38), ("Tom Low", 41)],
    ),
    (
        "Crisp House",
        "House",
        &[("Kick", 36), ("Snare", 38), ("Hat Open", 46)],
    ),
    (
        "Lo-Fi Crunchy",
        "Lo-Fi",
        &[("Kick", 36), ("Snare", 38), ("Hat Open", 46)],
    ),
];

/// Where the sounds live. Tests never write to the user's data folder.
pub(crate) fn folder() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    Some(crate::app_settings::data_dir()?.join("Starter Sounds"))
}

/// Writes whichever sounds are missing from `folder`. Existing files are left
/// as they are, and each new one appears only when complete.
pub(crate) fn write_missing(folder: &Path) -> io::Result<()> {
    std::fs::create_dir_all(folder)?;
    for (preset, suffix, sounds) in KITS {
        for (sound, key) in *sounds {
            let path = folder.join(format!("{sound} {suffix}.wav"));
            if path.exists() {
                continue;
            }
            let mut file = tempfile::Builder::new()
                .prefix(".starter-")
                .tempfile_in(folder)?;
            write_wav(file.as_file_mut(), &render(preset, *key)).map_err(io::Error::other)?;
            match file.persist_noclobber(&path) {
                Err(e) if e.error.kind() != io::ErrorKind::AlreadyExists => return Err(e.error),
                _ => {}
            }
        }
    }
    Ok(())
}

/// One hit in mono, trimmed where it has died away, peaking just below full
/// scale.
fn render(preset: &str, key: u8) -> Vec<f32> {
    let overrides = daw_plugins::presets::FACTORY_PRESETS
        .iter()
        .find(|p| p.name == preset && p.plugin_id == Drums::INFO.id)
        .map_or(&[][..], |p| p.params);
    let params: Vec<f32> = Drums::INFO
        .params
        .iter()
        .map(|p| {
            overrides
                .iter()
                .find(|(id, _)| *id == p.id)
                .map_or(p.default, |(_, value)| *value) as f32
        })
        .collect();
    let mut drums = Drums::new(RATE as f32, BLOCK);
    drums.sync_params(&params);
    drums.note_on(key, 1.0);
    let mut hit = Vec::with_capacity(4 * RATE as usize);
    let (mut left, mut right) = ([0.0_f32; BLOCK], [0.0_f32; BLOCK]);
    while hit.len() < 4 * RATE as usize {
        left.fill(0.0);
        right.fill(0.0);
        drums.render(&params, &mut left, &mut right);
        hit.extend(left.iter().zip(&right).map(|(l, r)| 0.5 * (l + r)));
    }
    let peak = hit.iter().fold(0.0_f32, |peak, s| peak.max(s.abs()));
    let gain = 0.89 / peak.max(1.0e-6);
    let end = hit
        .iter()
        .rposition(|s| s.abs() > peak * 0.001)
        .map_or(0, |at| at + 1);
    hit.truncate(end);
    // A 5 ms fade, so the trimmed end can't click.
    let fade = (RATE as usize / 200).min(hit.len());
    let start = hit.len() - fade;
    for (i, sample) in hit.iter_mut().enumerate() {
        let tail = if i < start {
            1.0
        } else {
            (end - 1 - i) as f32 / fade as f32
        };
        *sample *= gain * tail;
    }
    hit
}

fn write_wav(file: &mut std::fs::File, samples: &[f32]) -> Result<(), hound::Error> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: RATE,
        bits_per_sample: 24,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::new(io::BufWriter::new(file), spec)?;
    for sample in samples {
        writer.write_sample((sample * 8_388_607.0) as i32)?;
    }
    writer.finalize()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starter_sounds_are_audible_unclipped_and_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let kept = dir.path().join("Kick Studio.wav");
        std::fs::write(&kept, b"mine").unwrap();
        write_missing(dir.path()).unwrap();
        assert_eq!(std::fs::read(&kept).unwrap(), b"mine");
        let files: Vec<PathBuf> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| *path != kept)
            .collect();
        let expected: usize = KITS.iter().map(|kit| kit.2.len()).sum();
        assert_eq!(files.len(), expected - 1, "no temporary files left");
        for path in files {
            let audio = daw_engine::decode_audio_file(&path).unwrap();
            let samples = audio.left_slice();
            let peak = samples.iter().fold(0.0_f32, |p, s| p.max(s.abs()));
            assert!((0.85..0.9).contains(&peak), "{path:?} peaks at {peak}");
            assert!(samples.last().unwrap().abs() < 1.0e-4, "{path:?} clicks");
            assert!(samples.len() > 1_000, "{path:?} is too short");
        }
    }
}
