//! Crash-safe recording journal (Plan 7.1, first step).
//!
//! While an audio take records, its samples are mirrored to a WAV file in
//! `<data dir>/Recording Journal` by a writer thread that rewrites the WAV
//! header every [`HEADER_INTERVAL`], so a crash or power loss leaves a
//! playable file with everything up to the last header update. A take that
//! is committed or cancelled deletes its journal; after a crash the next
//! launch moves leftover journals to `Recovered Takes` (see
//! [`recover_orphans`]). The in-memory take and its commit path are
//! unchanged.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};

/// How often the writer rewrites the WAV header (at most this much audio
/// is lost to a crash).
const HEADER_INTERVAL: Duration = Duration::from_secs(2);
/// Journals touched more recently than this may belong to another running
/// OverDAW, so recovery leaves them alone.
const ACTIVE_GRACE: Duration = Duration::from_secs(30);

/// `<data dir>/Recording Journal`.
pub(crate) fn journal_dir() -> Option<PathBuf> {
    Some(crate::app_settings::data_dir()?.join("Recording Journal"))
}

/// `<data dir>/Recovered Takes`.
pub(crate) fn recovered_dir() -> Option<PathBuf> {
    Some(crate::app_settings::data_dir()?.join("Recovered Takes"))
}

enum Message {
    Append(Vec<f32>),
    Close { delete: bool },
}

/// One take's journal. Dropping it deletes the file, except while
/// unwinding from a panic (a crash keeps the journal for recovery).
pub(crate) struct TakeJournal {
    tx: mpsc::Sender<Message>,
    writer: Option<std::thread::JoinHandle<()>>,
    path: PathBuf,
    /// Interleaved samples already sent to the writer.
    sent: usize,
}

impl std::fmt::Debug for TakeJournal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TakeJournal")
            .field("path", &self.path)
            .field("sent", &self.sent)
            .finish_non_exhaustive()
    }
}

impl TakeJournal {
    /// Starts a stereo float journal in `dir` named after the track.
    pub(crate) fn start(dir: &Path, track_name: &str, sample_rate: u32) -> std::io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let stamp = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let safe: String = track_name
            .chars()
            .take(40)
            .map(|c| {
                if c.is_alphanumeric() || c == ' ' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let path = dir.join(format!(
            "{} {stamp}-{}.wav",
            safe.trim(),
            std::process::id()
        ));
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: sample_rate.max(1),
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut wav = hound::WavWriter::create(&path, spec).map_err(std::io::Error::other)?;
        wav.flush().map_err(std::io::Error::other)?;
        let (tx, rx) = mpsc::channel::<Message>();
        let writer_path = path.clone();
        let writer = std::thread::Builder::new()
            .name("take-journal".to_owned())
            .spawn(move || {
                let mut wav = Some(wav);
                let mut last_header = Instant::now();
                while let Ok(message) = rx.recv() {
                    match message {
                        Message::Append(samples) => {
                            if let Some(writer) = &mut wav {
                                let ok = samples.iter().all(|s| writer.write_sample(*s).is_ok());
                                if !ok {
                                    // Disk full / I/O error: stop journaling but
                                    // keep what was written (the take itself is
                                    // unaffected; it is still in memory).
                                    let _ = writer.flush();
                                    wav = None;
                                } else if last_header.elapsed() >= HEADER_INTERVAL {
                                    let _ = writer.flush();
                                    last_header = Instant::now();
                                }
                            }
                        }
                        Message::Close { delete } => {
                            if let Some(writer) = wav.take() {
                                let _ = writer.finalize();
                            }
                            if delete {
                                let _ = std::fs::remove_file(&writer_path);
                            }
                            return;
                        }
                    }
                }
                // Sender dropped without Close: keep a valid file.
                if let Some(writer) = wav.take() {
                    let _ = writer.finalize();
                }
            })?;
        Ok(Self {
            tx,
            writer: Some(writer),
            path,
            sent: 0,
        })
    }

    /// Mirrors `samples[already sent..]` (the take only ever grows).
    pub(crate) fn sync(&mut self, samples: &[f32]) {
        if samples.len() > self.sent {
            let _ = self.tx.send(Message::Append(samples[self.sent..].to_vec()));
            self.sent = samples.len();
        }
    }

    #[cfg(test)]
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Finishes the journal, keeping the file (tests and recovery checks).
    #[cfg(test)]
    fn close_keep(mut self) -> PathBuf {
        let _ = self.tx.send(Message::Close { delete: false });
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
        self.path.clone()
    }
}

impl Drop for TakeJournal {
    fn drop(&mut self) {
        // A panic is a crash: keep the journal for the next launch.
        let delete = !std::thread::panicking();
        let _ = self.tx.send(Message::Close { delete });
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
    }
}

/// Moves journals left by a crashed session from `journal` to `recovered`
/// and returns the recovered files. Journals modified within
/// [`ACTIVE_GRACE`] are skipped (another OverDAW may be recording); files
/// holding no audio are deleted.
pub(crate) fn recover_orphans(journal: &Path, recovered: &Path, now: SystemTime) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(journal) else {
        return Vec::new();
    };
    let mut moved = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "wav") {
            continue;
        }
        let recent = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_none_or(|age| age < ACTIVE_GRACE);
        if recent {
            continue;
        }
        let frames = hound::WavReader::open(&path)
            .map(|reader| reader.duration())
            .unwrap_or(0);
        if frames == 0 {
            let _ = std::fs::remove_file(&path);
            continue;
        }
        if std::fs::create_dir_all(recovered).is_err() {
            continue;
        }
        let Some(name) = path.file_name() else {
            continue;
        };
        let target = recovered.join(name);
        if std::fs::rename(&path, &target).is_ok() {
            moved.push(target);
        }
    }
    moved.sort();
    moved
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(path: &Path) -> Vec<f32> {
        hound::WavReader::open(path)
            .unwrap()
            .into_samples::<f32>()
            .map(Result::unwrap)
            .collect()
    }

    #[test]
    fn journal_mirrors_the_growing_take_and_deletes_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let mut journal = TakeJournal::start(dir.path(), "Vox: lead", 48_000).unwrap();
        let path = journal.path().to_path_buf();
        assert!(
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("Vox_ lead ")
        );
        let mut take = vec![0.1_f32, -0.1];
        journal.sync(&take);
        take.extend_from_slice(&[0.2, -0.2, 0.3, -0.3]);
        journal.sync(&take);
        journal.sync(&take); // nothing new
        let kept = journal.close_keep();
        assert_eq!(read(&kept), take);

        let journal = TakeJournal::start(dir.path(), "Gtr", 48_000).unwrap();
        let path = journal.path().to_path_buf();
        assert!(path.exists());
        drop(journal);
        assert!(!path.exists(), "a finished take's journal is deleted");
    }

    #[test]
    fn header_is_valid_mid_recording_so_a_crash_keeps_audio() {
        let dir = tempfile::tempdir().unwrap();
        let mut journal = TakeJournal::start(dir.path(), "Take", 8_000).unwrap();
        let path = journal.path().to_path_buf();
        // Simulate a crash: the header is only rewritten on the interval,
        // so force one by waiting past it, then "crash" by leaking the
        // journal (no Drop, no finalize).
        let first: Vec<f32> = (0..1_000).map(|i| (i as f32 / 1_000.0) - 0.5).collect();
        journal.sync(&first);
        std::thread::sleep(HEADER_INTERVAL + Duration::from_millis(100));
        let mut more = first.clone();
        more.extend_from_slice(&[0.25; 20]);
        journal.sync(&more);
        // Give the writer a moment to process the append (header rewrite).
        std::thread::sleep(Duration::from_millis(200));
        let reader = hound::WavReader::open(&path).expect("valid WAV while still recording");
        assert!(reader.duration() as usize * 2 >= first.len());
        std::mem::forget(journal);
    }

    #[test]
    fn recovery_moves_old_journals_and_skips_live_or_empty_ones() {
        let dir = tempfile::tempdir().unwrap();
        let journal_dir = dir.path().join("journal");
        let recovered = dir.path().join("recovered");
        let mut crashed = TakeJournal::start(&journal_dir, "Crashed", 8_000).unwrap();
        crashed.sync(&[0.5, 0.5, 0.25, 0.25]);
        let crashed = crashed.close_keep();
        let empty = TakeJournal::start(&journal_dir, "Empty", 8_000)
            .unwrap()
            .close_keep();
        std::fs::write(journal_dir.join("notes.txt"), b"x").unwrap();

        // Right now everything is "recent": nothing moves.
        assert!(recover_orphans(&journal_dir, &recovered, SystemTime::now()).is_empty());
        let later = SystemTime::now() + ACTIVE_GRACE + Duration::from_secs(1);
        let moved = recover_orphans(&journal_dir, &recovered, later);
        assert_eq!(moved.len(), 1);
        assert_eq!(moved[0].file_name(), crashed.file_name());
        assert_eq!(read(&moved[0]), vec![0.5, 0.5, 0.25, 0.25]);
        assert!(
            !crashed.exists() && !empty.exists(),
            "empty journal deleted"
        );
        assert!(journal_dir.join("notes.txt").exists());
    }
}
