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

use std::io::{Read, Seek, SeekFrom, Write};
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

/// Appends that may wait for the writer at once. The queue is bounded so a
/// stalled disk cannot grow memory without limit; when it is full the UI
/// simply sends the backlog with the next drain (nothing is dropped, see
/// [`TakeJournal::sync`]).
const QUEUE_DEPTH: usize = 32;

/// One take's journal. Dropping it deletes the file, except while
/// unwinding from a panic (a crash keeps the journal for recovery).
pub(crate) struct TakeJournal {
    tx: mpsc::SyncSender<Message>,
    err_rx: mpsc::Receiver<String>,
    writer: Option<std::thread::JoinHandle<()>>,
    path: PathBuf,
    /// Held OS lock on the `<name>.lock` sidecar proving this journal is
    /// live; recovery treats snapshot-locked files as in use. Released
    /// when the journal drops (or the process dies).
    _lock: std::fs::File,
    /// Interleaved samples already handed to the writer (only advanced
    /// by a successful send, so a full queue never skips audio).
    sent: usize,
    /// The writer thread is gone (I/O failure or panic): stop sending.
    dead: bool,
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
        // Take the liveness lock *before* the WAV exists: recovery in
        // another OverDAW treats a journal without a held lock as crash
        // debris, so the file must never be visible unlocked.
        let lock = journal_lock(&path).ok_or_else(|| {
            std::io::Error::other(format!(
                "recording journal {} is locked by another session",
                path.display()
            ))
        })?;
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: sample_rate.max(1),
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let created = hound::WavWriter::create(&path, spec)
            .map_err(std::io::Error::other)
            .and_then(|mut wav| wav.flush().map_err(std::io::Error::other).map(|()| wav));
        let wav = match created {
            Ok(wav) => wav,
            Err(err) => {
                let _ = std::fs::remove_file(&path);
                drop(lock);
                let _ = std::fs::remove_file(path.with_extension("lock"));
                return Err(err);
            }
        };
        let (tx, rx) = mpsc::sync_channel::<Message>(QUEUE_DEPTH);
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
            dead: false,
        })
    }

    /// Mirrors `samples[already sent..]` (the take only ever grows).
    /// Never blocks the caller: when the writer's queue is full the
    /// unsent tail stays pending and goes out with the next call. Returns
    /// an error once if the writer thread has gone away, so the caller can
    /// stop claiming the take is protected.
    pub(crate) fn sync(&mut self, samples: &[f32]) -> Option<String> {
        if self.dead || samples.len() <= self.sent {
            return None;
        }
        match self
            .tx
            .try_send(Message::Append(samples[self.sent..].to_vec()))
        {
            Ok(()) => {
                self.sent = samples.len();
                None
            }
            Err(mpsc::TrySendError::Full(_)) => None,
            Err(mpsc::TrySendError::Disconnected(_)) => {
                self.dead = true;
                Some("recording journal stopped: the journal writer exited".to_owned())
            }
        }
    }

    /// Interleaved samples the writer has accepted so far.
    #[cfg(test)]
    pub(crate) fn sent(&self) -> usize {
        self.sent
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

/// Repairs a journal WAV left by a crash and returns how many whole
/// frames it holds afterwards.
///
/// The writer patches sizes on every append, but a crash can still land
/// between a sample write and the header patch (or before the first patch,
/// when the header says 0 frames although sample bytes are on disk). The
/// RIFF chunks are walked rather than assuming a 44-byte header: `fmt `
/// gives the frame size (`block_align`, so the journal's layout is read,
/// not assumed), optional chunks such as `fact` are skipped, and the
/// `data` size is recomputed from the file length. A trailing partial
/// frame (torn last write) is cut off, both sizes are rewritten and the
/// file is synced. Only the chunk headers are read, never the audio, so
/// hour-long journals repair instantly.
///
/// `Ok(0)` means the file genuinely holds no audio. Any I/O or format
/// problem is an `Err`: the caller must then leave the file alone rather
/// than treat "could not read" as "empty" and delete a recording.
fn repair_wav_header_from_file_len(path: &Path) -> std::io::Result<u64> {
    let invalid =
        |what: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, what.to_owned());
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)?;
    let file_len = file.metadata()?.len();
    let mut riff = [0_u8; 12];
    file.read_exact(&mut riff)?;
    if &riff[..4] != b"RIFF" || &riff[8..12] != b"WAVE" {
        return Err(invalid("not a RIFF/WAVE file"));
    }
    let mut block_align: Option<u64> = None;
    let mut pos = 12_u64;
    while pos + 8 <= file_len {
        let mut header = [0_u8; 8];
        file.seek(SeekFrom::Start(pos))?;
        file.read_exact(&mut header)?;
        let id = &header[..4];
        let size = u64::from(u32::from_le_bytes(
            header[4..8].try_into().expect("4 bytes"),
        ));
        let body = pos + 8;
        if id == b"fmt " {
            if size < 16 || body + 16 > file_len {
                return Err(invalid("truncated fmt chunk"));
            }
            let mut fmt = [0_u8; 16];
            file.read_exact(&mut fmt)?;
            let align = u64::from(u16::from_le_bytes([fmt[12], fmt[13]]));
            if align == 0 {
                return Err(invalid("fmt chunk has zero block_align"));
            }
            block_align = Some(align);
        } else if id == b"data" {
            let align = block_align.ok_or_else(|| invalid("data chunk before fmt chunk"))?;
            // The data chunk is always last in a journal: everything up to
            // the end of the file is audio, whatever the header claims.
            let available = file_len - body;
            let max_bytes = u64::from(u32::MAX) - (body - 8);
            let frames = available.min(max_bytes) / align;
            let data_bytes = frames * align;
            if data_bytes < available && available <= max_bytes {
                // Drop a torn trailing partial frame.
                file.set_len(body + data_bytes)?;
            }
            let riff_size = (body + data_bytes - 8) as u32;
            if size != data_bytes
                || u64::from(u32::from_le_bytes(riff[4..8].try_into().expect("4 bytes")))
                    != u64::from(riff_size)
            {
                file.seek(SeekFrom::Start(pos + 4))?;
                file.write_all(&(data_bytes as u32).to_le_bytes())?;
                file.seek(SeekFrom::Start(4))?;
                file.write_all(&riff_size.to_le_bytes())?;
            }
            file.sync_all()?;
            return Ok(frames);
        }
        pos = body + size + (size % 2);
    }
    // Header written but no data chunk yet: nothing was recorded.
    if block_align.is_some() {
        Ok(0)
    } else {
        Err(invalid("no fmt chunk"))
    }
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
        let frames = match repair_wav_header_from_file_len(&path) {
            Ok(frames) => frames,
            // Unreadable or damaged beyond repair: never delete what might
            // be someone's take; leave it for a manual look.
            Err(_) => continue,
        };
        if frames == 0 {
            let _ = std::fs::remove_file(&path);
            let _ = std::fs::remove_file(&lock_path);
            continue;
        }
        if std::fs::create_dir_all(recovered).is_err() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        // Never replace an earlier recovered take (rename overwrites on
        // POSIX): pick a free numbered name instead.
        let target = daw_core::file_io::unique_destination(recovered, name);
        if std::fs::rename(&path, &target).is_ok() {
            daw_core::file_io::sync_parent_dir(&target);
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
        assert_eq!(repair_wav_header_from_file_len(&path).unwrap(), 2400);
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

    /// Writes what a killed process leaves behind: a journal header whose
    /// sizes were never patched (crash before the first header update),
    /// `frames` stereo float frames, then `torn` bytes of a partial frame.
    fn crashed_journal(path: &Path, frames: usize, torn: usize) -> Vec<f32> {
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 8_000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let samples: Vec<f32> = (0..frames * 2).map(|i| i as f32 * 0.001).collect();
        let mut writer = hound::WavWriter::create(path, spec).unwrap();
        for sample in &samples {
            writer.write_sample(*sample).unwrap();
        }
        writer.finalize().unwrap();
        let mut bytes = std::fs::read(path).unwrap();
        let data_at = bytes
            .windows(4)
            .position(|window| window == b"data")
            .unwrap();
        bytes[data_at + 4..data_at + 8].copy_from_slice(&0_u32.to_le_bytes());
        bytes[4..8].copy_from_slice(&((data_at + 8 - 8) as u32).to_le_bytes());
        bytes.extend(std::iter::repeat_n(0xAB_u8, torn));
        std::fs::write(path, &bytes).unwrap();
        samples
    }

    #[test]
    fn crash_right_after_recording_starts_is_recovered_not_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let journal_dir = dir.path().join("journal");
        let recovered = dir.path().join("recovered");
        std::fs::create_dir_all(&journal_dir).unwrap();
        // A few frames, header still at 0, and a torn last write.
        let path = journal_dir.join("Vox 1-999.wav");
        let samples = crashed_journal(&path, 37, 5);
        let torn_len = std::fs::metadata(&path).unwrap().len();
        // The dead process's unlocked sidecar is left behind too.
        std::fs::write(path.with_extension("lock"), b"").unwrap();
        let moved = recover_orphans(&journal_dir, &recovered);
        assert_eq!(moved.len(), 1, "a 0-frame header with audio is kept");
        assert_eq!(read(&moved[0]), samples, "every whole frame survives");
        assert!(!path.with_extension("lock").exists());
        assert_eq!(
            std::fs::metadata(&moved[0]).unwrap().len(),
            torn_len - 5,
            "the torn partial frame is cut off"
        );
        // Re-repairing a repaired file changes nothing.
        assert_eq!(repair_wav_header_from_file_len(&moved[0]).unwrap(), 37);
    }

    #[test]
    fn repair_handles_extra_chunks_and_partial_frames() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fact.wav");
        // Hand-built: RIFF, 16-byte PCM fmt (stereo i16, block_align 4),
        // a `fact` chunk, then data with 3 frames + 2 torn bytes and a
        // stale declared size of 4.
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&0_u32.to_le_bytes());
        bytes.extend_from_slice(b"WAVE");
        bytes.extend_from_slice(b"fmt ");
        bytes.extend_from_slice(&16_u32.to_le_bytes());
        bytes.extend_from_slice(&1_u16.to_le_bytes()); // PCM
        bytes.extend_from_slice(&2_u16.to_le_bytes()); // channels
        bytes.extend_from_slice(&8_000_u32.to_le_bytes());
        bytes.extend_from_slice(&32_000_u32.to_le_bytes());
        bytes.extend_from_slice(&4_u16.to_le_bytes()); // block_align
        bytes.extend_from_slice(&16_u16.to_le_bytes());
        bytes.extend_from_slice(b"fact");
        bytes.extend_from_slice(&4_u32.to_le_bytes());
        bytes.extend_from_slice(&3_u32.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&4_u32.to_le_bytes());
        for v in [1_i16, -1, 2, -2, 3, -3] {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        bytes.extend_from_slice(&[9, 9]);
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(repair_wav_header_from_file_len(&path).unwrap(), 3);
        let reader = hound::WavReader::open(&path).unwrap();
        assert_eq!(reader.duration(), 3);
        let decoded: Vec<i16> = reader.into_samples().map(Result::unwrap).collect();
        assert_eq!(decoded, vec![1, -1, 2, -2, 3, -3]);
        assert_eq!(
            std::fs::metadata(&path).unwrap().len(),
            bytes.len() as u64 - 2
        );
    }

    #[test]
    fn unreadable_journals_are_left_alone_and_empty_ones_removed() {
        let dir = tempfile::tempdir().unwrap();
        let journal_dir = dir.path().join("journal");
        let recovered = dir.path().join("recovered");
        std::fs::create_dir_all(&journal_dir).unwrap();
        // Not a WAV we understand: must never be deleted as "empty".
        let garbage = journal_dir.join("Odd 1-1.wav");
        std::fs::write(&garbage, b"RIFX....not a wave file at all").unwrap();
        // Header only, no audio ever written: safe to drop.
        let empty = journal_dir.join("Empty 1-1.wav");
        crashed_journal(&empty, 0, 0);
        assert!(recover_orphans(&journal_dir, &recovered).is_empty());
        assert!(garbage.exists(), "unknown content kept for a manual look");
        assert!(!empty.exists());
    }

    #[test]
    fn recovered_takes_never_overwrite_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let journal_dir = dir.path().join("journal");
        let recovered = dir.path().join("recovered");
        std::fs::create_dir_all(&journal_dir).unwrap();
        std::fs::create_dir_all(&recovered).unwrap();
        let name = "Gtr 1-7.wav";
        std::fs::write(recovered.join(name), b"earlier recovery").unwrap();
        let samples = crashed_journal(&journal_dir.join(name), 10, 0);
        let moved = recover_orphans(&journal_dir, &recovered);
        assert_eq!(moved, vec![recovered.join("Gtr 1-7 (2).wav")]);
        assert_eq!(read(&moved[0]), samples);
        assert_eq!(
            std::fs::read(recovered.join(name)).unwrap(),
            b"earlier recovery"
        );
    }

    #[test]
    fn full_writer_queue_defers_audio_instead_of_dropping_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("q.wav");
        let (tx, rx) = mpsc::sync_channel::<Message>(1);
        let (_err_tx, err_rx) = mpsc::channel::<String>();
        let mut journal = TakeJournal {
            tx,
            err_rx,
            writer: None,
            path: path.clone(),
            _lock: journal_lock(&path).unwrap(),
            sent: 0,
            dead: false,
        };
        let mut take = vec![0.1_f32, 0.1];
        assert!(journal.sync(&take).is_none());
        assert_eq!(journal.sent(), 2);
        take.extend_from_slice(&[0.2, 0.2]);
        assert!(journal.sync(&take).is_none(), "full queue is not an error");
        assert_eq!(journal.sent(), 2, "unsent tail stays pending");
        // The writer catches up; the backlog goes out in one append.
        let Message::Append(first) = rx.recv().unwrap() else {
            panic!("append expected")
        };
        assert_eq!(first, vec![0.1, 0.1]);
        take.extend_from_slice(&[0.3, 0.3]);
        assert!(journal.sync(&take).is_none());
        let Message::Append(rest) = rx.recv().unwrap() else {
            panic!("append expected")
        };
        assert_eq!(rest, vec![0.2, 0.2, 0.3, 0.3]);
        // Writer gone: reported once, and nothing claims to be sent.
        drop(rx);
        take.push(0.4);
        assert!(journal.sync(&take).is_some());
        assert_eq!(journal.sent(), 6);
        assert!(journal.sync(&take).is_none(), "reported once");
        std::mem::forget(journal);
    }

    #[test]
    fn writer_failure_is_reported_through_the_take() {
        let dir = tempfile::tempdir().unwrap();
        let mut journal = TakeJournal::start(dir.path(), "Take", 8_000).unwrap();
        // Make the writer exit as if the disk failed.
        journal.tx.send(Message::Close { delete: false }).unwrap();
        journal.writer.take().unwrap().join().unwrap();
        let error = journal.sync(&[0.5, 0.5]);
        assert!(
            error.as_deref().is_some_and(|e| e.contains("journal")),
            "{error:?}"
        );
    }
}
