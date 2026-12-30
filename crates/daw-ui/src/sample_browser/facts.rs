//! Tempo and key of the listed samples, and fitting them to the song.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};

use daw_core::{AudioClip, DecodedAudio, PPQ, StretchMode, TempoMap};
use daw_transcribe::AudioBuffer;
use daw_transcribe::sample_facts::{self, SampleFacts, SampleKey};

/// Longer files are songs and takes, not samples to list a key for.
const MAX_BYTES: u64 = 25_000_000;

/// Listens to the visible files one at a time, in the background.
#[derive(Default)]
pub(super) struct FactReader {
    known: HashMap<PathBuf, SampleFacts>,
    reading: Option<(PathBuf, mpsc::Receiver<SampleFacts>)>,
}

impl FactReader {
    /// Forgets everything: the files may have changed.
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    pub(super) fn get(&self, path: &Path) -> Option<&SampleFacts> {
        self.known.get(path)
    }

    /// Collects a finished file and starts on the first unknown one in
    /// `visible`. Returns whether a file is being read.
    pub(super) fn poll(&mut self, visible: &[PathBuf]) -> bool {
        if let Some((path, reply)) = &self.reading {
            match reply.try_recv() {
                Err(mpsc::TryRecvError::Empty) => return true,
                // A decoder that gave up leaves nothing to show.
                reply => {
                    self.known.insert(path.clone(), reply.unwrap_or_default());
                    self.reading = None;
                }
            }
        }
        let Some(path) = visible.iter().find(|path| !self.known.contains_key(*path)) else {
            return false;
        };
        let (send, reply) = mpsc::channel();
        let file = path.clone();
        std::thread::spawn(move || {
            let _ = send.send(read(&file));
        });
        self.reading = Some((path.clone(), reply));
        true
    }
}

fn read(path: &Path) -> SampleFacts {
    let decoded = is_local_and_short(path)
        .then(|| daw_engine::decode_audio_file(path).ok())
        .flatten();
    match decoded {
        Some(audio) => listen(path, &audio),
        None => {
            let (bpm, key) = sample_facts::from_name(path);
            SampleFacts {
                bpm,
                key,
                ..Default::default()
            }
        }
    }
}

/// Merely listing a folder must not download files that live in the cloud.
fn is_local_and_short(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const OFFLINE: u32 = 0x1000;
        const RECALL_ON_OPEN: u32 = 0x4_0000;
        const RECALL_ON_READ: u32 = 0x40_0000;
        if meta.file_attributes() & (OFFLINE | RECALL_ON_OPEN | RECALL_ON_READ) != 0 {
            return false;
        }
    }
    meta.len() <= MAX_BYTES
}

fn listen(path: &Path, audio: &DecodedAudio) -> SampleFacts {
    sample_facts::analyze(
        path,
        &AudioBuffer::new(
            audio.sample_rate,
            vec![audio.left_slice().to_vec(), audio.right_slice().to_vec()],
        ),
    )
}

/// `124 · Am`.
pub(super) fn label(bpm: Option<f64>, key: Option<SampleKey>) -> String {
    let bpm = bpm.map(|bpm| format!("{bpm:.0}"));
    let key = key.map(SampleKey::short);
    [bpm, key]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ")
}

/// Makes `clip` keep its length in beats, so the sample plays at the song's
/// tempo. Leaves one-shots and samples of unknown tempo alone.
pub(crate) fn fit_clip(clip: &mut AudioClip, facts: &SampleFacts, tempo: &TempoMap) -> bool {
    let Some(beats) = facts.beats_at(tempo.bpm_at_tick(clip.start_tick)) else {
        return false;
    };
    // Bars cut by hand or by an MP3 encoder are a hair off.
    let whole = beats.round();
    let beats = if (beats - whole).abs() < 0.06 {
        whole
    } else {
        beats
    };
    clip.set_follow_tempo(true, tempo);
    clip.source_window_secs = Some(facts.seconds);
    clip.length_ticks = (beats * f64::from(PPQ)).round().max(1.0) as u64;
    clip.stretch_mode = if facts.tonal {
        StretchMode::Spectral
    } else {
        StretchMode::Beats
    };
    true
}

/// `audio` as it would sound dropped into a song at `bpm`, and whether it is
/// a loop that belongs on a bar.
pub(crate) fn fit_audio(
    path: &Path,
    audio: Arc<DecodedAudio>,
    facts: Option<SampleFacts>,
    bpm: f64,
) -> (Arc<DecodedAudio>, bool) {
    let facts = facts.unwrap_or_else(|| listen(path, &audio));
    let mut project = daw_core::Project::default();
    project.transport.bpm = bpm;
    let tempo = project.tempo_map();
    let clip = project.add_track("Preview").and_then(|track| {
        let length = tempo.seconds_to_tick(audio.duration_secs()).max(1);
        let id = project.add_audio_clip(track, "Preview", "", 0, length)?;
        project.audio_clip(track, id).cloned()
    });
    let Some(mut clip) = clip else {
        return (audio, false);
    };
    if !fit_clip(&mut clip, &facts, &tempo) {
        return (audio, false);
    }
    let fitted =
        daw_engine::TempoClipRender::for_cycle(&clip, &tempo, &audio, 0, clip.length_ticks)
            .and_then(|render| render.render().ok());
    (fitted.unwrap_or(audio), true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(seconds: f64) -> Arc<DecodedAudio> {
        let samples: Vec<f32> = (0..(seconds * 48_000.0) as usize)
            .map(|i| (i as f32 * 0.03).sin() * 0.4)
            .collect();
        Arc::new(DecodedAudio::from_channels(
            48_000,
            samples.clone(),
            samples,
            Vec::new(),
        ))
    }

    #[test]
    fn a_loop_is_fitted_to_the_song_and_a_one_shot_is_not() {
        // Two bars at 100 BPM become two bars at 125.
        let source = tone(4.8);
        let (fitted, on_bar) = fit_audio(Path::new("Keys 100bpm.wav"), source, None, 125.0);
        assert!(on_bar);
        assert!((fitted.duration_secs() - 3.84).abs() < 0.01);

        let hit = tone(0.4);
        let (same, on_bar) = fit_audio(Path::new("Hit 100bpm.wav"), hit.clone(), None, 125.0);
        assert!(!on_bar && Arc::ptr_eq(&hit, &same));
    }

    #[test]
    fn visible_files_are_read_and_broken_ones_are_not_retried() {
        let dir = tempfile::tempdir().unwrap();
        let broken = dir.path().join("Broken 90bpm Am.wav");
        std::fs::write(&broken, b"nope").unwrap();
        let files = [broken.clone(), dir.path().join("gone.wav")];
        let mut reader = FactReader::default();
        for _ in 0..400 {
            if !reader.poll(&files) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let facts = reader.get(&broken).expect("read");
        assert_eq!(label(facts.bpm, facts.key), "90 · Am");
        assert!(reader.get(&files[1]).is_some());
        assert!(!reader.poll(&files));
    }
}
