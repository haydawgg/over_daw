//! Crash-safe recording journal (Plan 7.1, first step).
//!
//! While an audio take records, its samples are mirrored to a WAV file in
//! `<data dir>/Recording Journal` by a writer thread that patches the WAV
//! header on every append, so a crash or power loss leaves a playable
//! file with everything written so far. The journal holds an OS file lock
//! on a `<name>.lock` sidecar (the same pattern as project recovery
//! snapshots in `project_files.rs`): a locked journal belongs to a live
//! OverDAW, an unlocked one is crash debris. A take that is committed or
//! cancelled deletes its journal; after a crash the next launch repairs
//! any torn header and moves leftover journals to `Recovered Takes` (see
//! [`recover_orphans`]). The in-memory take and its commit path are
//! unchanged.

use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::SystemTime;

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
    err_rx: mpsc::Receiver<String>,
    writer: Option<std::thread::JoinHandle<()>>,
    path: PathBuf,
    /// Held OS lock on the `<name>.lock` sidecar proving this journal is
    /// live; recovery treats snapshot-locked files as in use. Released
    /// when the journal drops (or the process dies).
    _lock: std::fs::File,
    /// Interleaved samples already sent to the writer.
    sent: usize,
}

/// Takes the OS lock on `path`'s `.lock` sidecar, mirroring
/// `recovery_lock` in `project_files.rs`. `None` when another live
/// process (or this process) already holds it.
fn journal_lock(path: &Path) -> Option<std::fs::File> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .read(true)
        .open(path.with_extension("lock"))
        .ok()?;
    file.try_lock().ok()?;
    Some(file)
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
        // Hold the liveness lock for the journal's whole life; a crash
        // releases it with the process, which is how recovery tells a
        // live journal from crash debris.
        let lock = journal_lock(&path).ok_or_else(|| {
            std::io::Error::other(format!(
                "recording journal {} is locked by another session",
                path.display()
            ))
        })?;
        let (tx, rx) = mpsc::channel::<Message>();
        let (err_tx, err_rx) = mpsc::channel::<String>();
        let writer_path = path.clone();
        let writer = std::thread::Builder::new()
            .name("take-journal".to_owned())
            .spawn(move || {
                let mut wav = Some(wav);
                while let Ok(message) = rx.recv() {
                    match message {
                        Message::Append(samples) => {
                            if let Some(writer) = &mut wav {
                                let mut failure: Option<String> = None;
                                for sample in &samples {
                                    if let Err(err) = writer.write_sample(*sample) {
                                        failure = Some(err.to_string());
                                        break;
                                    }
                                }
                                // Patch the header on every append: the
                                // drain cadence is already the flush
                                // cadence, and it bounds crash loss to
                                // the append in flight.
                                if failure.is_none()
                                    && let Err(err) = writer.flush()
                                {
                                    failure = Some(err.to_string());
                                }
                                if let Some(message) = failure {
                                    // Disk full / I/O error: stop
                                    // journaling but keep what was
                                    // written (the take itself is
                                    // unaffected; it is still in memory).
                                    // Surface it instead of failing silent.
                                    let _ = err_tx
                                        .send(format!("recording journal stopped: {message}"));
                                    wav = None;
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
            err_rx,
            writer: Some(writer),
            path,
            _lock: lock,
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

    /// Drains one writer failure report, if any. Reported once so the
    /// caller can surface it in the status line instead of losing the
    /// journal silently.
    pub(crate) fn poll_error(&mut self) -> Option<String> {
        self.err_rx.try_recv().ok()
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
        let _ = std::fs::remove_file(self.path.with_extension("lock"));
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
        if delete {
            let _ = std::fs::remove_file(self.path.with_extension("lock"));
        }
    }
}

/// Repairs a journal WAV whose header still says 0 frames (crash before
/// the first `flush()` rewrote the sizes) when sample bytes are already
/// on disk: the data chunk's byte count is recomputed from the file
/// length (stereo float32, 8 bytes per frame) and both sizes patched in
/// place. Returns the frame count the file holds after repair (0 when
/// no audio bytes exist past the header).
fn repair_wav_header(path: &Path) -> u64 {
    const FRAME_BYTES: u64 = 8;
    let Ok(bytes) = std::fs::read(path) else {
        return 0;
    };
    if bytes.len() <= 44 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return hound::WavReader::open(path)
            .map(|reader| u64::from(reader.duration()))
            .unwrap_or(0);
    }
    // Walk chunks to the `data` header (the float `fmt ` chunk is 40
    // bytes in hound's extensible layout, so never assume a fixed 44).
    let mut pos = 12_usize;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
        if id == b"data" {
            let available = (bytes.len() - (pos + 8)) as u64;
            let frames = available / FRAME_BYTES;
            if frames == 0 {
                return 0;
            }
            let patched = frames * FRAME_BYTES;
            let declared = size as u64;
            if declared == patched {
                return frames;
            }
            if let Ok(mut file) = std::fs::OpenOptions::new().write(true).open(path) {
                let _ = file.seek(SeekFrom::Start((pos + 4) as u64));
                let _ = file.write_all(&(patched as u32).to_le_bytes());
                let _ = file.seek(SeekFrom::Start(4));
                let _ = file.write_all(&((bytes.len() - 8) as u32).to_le_bytes());
            }
            return frames;
        }
        pos += 8 + size + (size % 2);
    }
    hound::WavReader::open(path)
        .map(|reader| u64::from(reader.duration()))
        .unwrap_or(0)
}

/// Moves journals left by a crashed session from `journal` to `recovered`
/// and returns the recovered files. A journal whose `.lock` sidecar is
/// held by a live process is left alone; an unlocked journal is repaired
/// (torn headers included) and moved, or deleted when it holds no audio.
pub(crate) fn recover_orphans(journal: &Path, recovered: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(journal) else {
        return Vec::new();
    };
    let mut moved = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "wav") {
            continue;
        }
        let lock_path = path.with_extension("lock");
        // Liveness by OS lock (see `journal_lock`): a sidecar we cannot
        // lock belongs to a running OverDAW. The handle drops at the end
        // of this iteration, releasing our probe lock again.
        let _probe_lock = if lock_path.exists() {
            match journal_lock(&path) {
                Some(handle) => Some(handle),
                None => continue,
            }
        } else {
            None
        };
        let frames = repair_wav_header(&path);
        if frames == 0 {
            let _ = std::fs::remove_file(&path);
            let _ = std::fs::remove_file(&lock_path);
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
            let _ = std::fs::remove_file(&lock_path);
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
        // The header is patched on every append, so even a crash inside
        // the first append window leaves a playable file.
        let first: Vec<f32> = (0..1_000).map(|i| (i as f32 / 1_000.0) - 0.5).collect();
        journal.sync(&first);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let frames = hound::WavReader::open(&path)
                .map(|reader| u64::from(reader.duration()))
                .unwrap_or(0);
            if frames as usize * 2 >= first.len() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "header never became valid"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        std::mem::forget(journal);
    }

    #[test]
    fn repair_restores_zeroed_data_size_from_file_length() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("torn.wav");
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 8_000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut writer = hound::WavWriter::create(&path, spec).unwrap();
        for i in 0..4800 {
            writer.write_sample(i as f32 * 0.001).unwrap();
        }
        writer.finalize().unwrap();
        // Simulate a crash before the first flush rewrote the sizes.
        let mut bytes = std::fs::read(&path).unwrap();
        assert!(bytes.len() > 44);
        let data_at = bytes
            .windows(8)
            .position(|window| &window[..4] == b"data")
            .expect("data chunk");
        bytes[data_at + 4..data_at + 8].copy_from_slice(&0_u32.to_le_bytes());
        bytes[4..8].copy_from_slice(&36_u32.to_le_bytes());
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(
            hound::WavReader::open(&path).unwrap().duration(),
            0,
            "torn header reads as empty before repair"
        );
        assert_eq!(repair_wav_header(&path), 2400);
        assert_eq!(hound::WavReader::open(&path).unwrap().duration(), 2400);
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
        // A journal still held by a live session (OS lock) is skipped
        // even though it is brand new.
        let mut live = TakeJournal::start(&journal_dir, "Live", 8_000).unwrap();
        live.sync(&[0.75, 0.75]);
        let live_path = live.path().to_path_buf();

        let moved = recover_orphans(&journal_dir, &recovered);
        assert_eq!(moved.len(), 1);
        assert_eq!(moved[0].file_name(), crashed.file_name());
        assert_eq!(read(&moved[0]), vec![0.5, 0.5, 0.25, 0.25]);
        assert!(
            !crashed.exists() && !empty.exists(),
            "empty journal deleted"
        );
        assert!(live_path.exists(), "live (locked) journal left alone");
        assert!(journal_dir.join("notes.txt").exists());
        drop(live);
    }
}
