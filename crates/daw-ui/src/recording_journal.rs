//! Crash-safe recording journal (Plan 7.1, first step).
//!
//! While an audio take records, its samples are mirrored to a WAV file in
//! `<data dir>/Recording Journal` by a writer thread that patches the WAV
//! header on every append and synchronizes it periodically on the writer.
//! The journal holds an OS file lock
//! on a `<name>.lock` sidecar (the same pattern as project recovery
//! snapshots in `project_files.rs`): a locked journal belongs to a live
//! OverDAW, an unlocked one is crash debris. A take that is committed or
//! cancelled deletes its journal; after a crash the next launch repairs
//! any torn header and moves leftover journals to `Recovered Takes` (see
//! [`recover_orphans`]). The in-memory take and its commit path are
//! unchanged.

use std::borrow::Cow;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant, SystemTime};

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
}

/// Interleaved samples per append message (128 KiB of f32). Together with
/// [`QUEUE_DEPTH`] this bounds the bytes waiting for the writer to 4 MiB
/// per take, however slow the disk is: a backlog beyond that stays in the
/// take's own buffer and is sent (one chunk at a time) as the writer
/// catches up — never copied wholesale, never dropped.
const CHUNK_SAMPLES: usize = 32 * 1024;

/// Append messages that may wait for the writer at once.
const QUEUE_DEPTH: usize = 32;
const SYNC_INTERVAL: Duration = Duration::from_secs(1);
static JOURNAL_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// How the journal should end (set by the owner, read by the writer;
/// 0 = still open).
const CLOSE_KEEP: u8 = 1;
const CLOSE_DELETE: u8 = 2;

fn sync_journal_file(file: &std::fs::File, path: &Path, shared: &Shared) -> std::io::Result<()> {
    let patched = shared.patched.load(Ordering::Relaxed);
    let durable = shared.durable.load(Ordering::Relaxed);
    if patched != durable {
        file.sync_all()?;
        if durable == 0 {
            daw_core::file_io::sync_parent_dir(path);
        }
        shared.durable.store(patched, Ordering::Release);
    }
    Ok(())
}

/// Per-part frame cap before the writer rolls to a new WAV part
/// (500M stereo float frames ≈ 4.0 GB, safely under the RIFF limit).
pub(crate) const JOURNAL_PART_MAX_FRAMES: u64 = 500_000_000;

/// `first` for part 1, `<stem>.part<N>.wav` afterwards.
pub(crate) fn journal_part_path(first: &Path, index: usize) -> PathBuf {
    if index <= 1 {
        return first.to_path_buf();
    }
    let stem = first
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("take");
    match first.parent() {
        Some(dir) => dir.join(format!("{stem}.part{index}.wav")),
        None => PathBuf::from(format!("{stem}.part{index}.wav")),
    }
}

/// All parts of a journal starting at `first`, in order (discovered by
/// scanning for `<stem>.part<N>.wav` siblings).
pub(crate) fn journal_parts_for(first: &Path) -> Vec<PathBuf> {
    let mut parts = vec![first.to_path_buf()];
    let stem = first
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or_default()
        .to_owned();
    if let Some(dir) = first.parent()
        && let Ok(entries) = std::fs::read_dir(dir)
    {
        let mut numbered: Vec<(usize, PathBuf)> = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Some(rest) = name
                .strip_prefix(&stem)
                .and_then(|rest| rest.strip_prefix(".part"))
            else {
                continue;
            };
            let Some(num) = rest.strip_suffix(".wav") else {
                continue;
            };
            if let Ok(index) = num.parse::<usize>()
                && index >= 2
                && journal_part_path(first, index) == path
            {
                numbered.push((index, path));
            }
        }
        numbered.sort_by_key(|(index, _)| *index);
        parts.extend(numbered.into_iter().map(|(_, path)| path));
    }
    parts
}

/// Marks the writer failed: it writes nothing more and salvages instead.
fn fail(shared: &Shared) {
    shared
        .failed
        .store(true, std::sync::atomic::Ordering::Release);
}

/// Keeps samples the writer could not put in the file, for the owner.
fn salvage(shared: &Shared, samples: &[f32]) {
    shared
        .salvage
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .extend_from_slice(samples);
}

/// State shared between a journal and its writer thread.
#[derive(Default)]
struct Shared {
    /// Append messages queued but not yet written.
    in_flight: std::sync::atomic::AtomicUsize,
    /// Interleaved samples written to the file.
    written: std::sync::atomic::AtomicU64,
    /// Interleaved samples covered by a flushed (patched) WAV header.
    patched: AtomicU64,
    /// Interleaved samples covered by a successful file sync.
    durable: AtomicU64,
    /// 0 (open), `CLOSE_KEEP` or `CLOSE_DELETE`.
    close: std::sync::atomic::AtomicU8,
    /// Journal WAV parts in order (part 1 first), as rolled by the writer.
    parts: std::sync::Mutex<Vec<PathBuf>>,
    /// Liveness lease of every part, including rolled parts. Shared with
    /// the finished journal so a part rolled after a timeout detach stays
    /// locked against another session's recovery until the owner lets go.
    leases: Arc<std::sync::Mutex<Vec<Arc<JournalLease>>>>,
    /// The writer hit an I/O failure and stopped writing. From then on the
    /// file holds exactly `patched` samples and every later sample is kept
    /// in `salvage`, so the owner can take the take back into memory.
    failed: std::sync::atomic::AtomicBool,
    /// Samples the writer received but could not make part of the file
    /// (the failed append and every append after it), in order.
    salvage: std::sync::Mutex<Vec<f32>>,
    /// Test fault injection: when non-zero, a write fails once `written`
    /// reaches this value minus one.
    #[cfg(test)]
    fail_at: AtomicU64,
}

/// The on-disk WAV left by [`TakeJournal::finish_keep`]. `error` is set when
/// the writer stopped before every queued sample was written; the file then
/// holds whatever was made durable and is still the caller's to keep.
pub(crate) struct FinishedJournal {
    pub(crate) path: PathBuf,
    /// Every part of the journal in order (`path` is part 1).
    pub(crate) parts: Vec<PathBuf>,
    /// Interleaved samples covered by a successful file sync.
    #[allow(dead_code)] // consumed by streamed playback (later phase)
    pub(crate) durable_samples: u64,
    /// Every captured sample is covered by a flushed header and file sync.
    pub(crate) complete: bool,
    /// After a writer I/O failure: the journal file holds exactly this many
    /// leading samples and the caller's tail holds every sample after them,
    /// so the whole take can still be rebuilt. `None` otherwise.
    pub(crate) file_prefix_samples: Option<u64>,
    pub(crate) error: Option<String>,
    /// Leases for every part (shared with the writer): dropping this
    /// finished journal is what unlocks the parts for recovery.
    _leases: Arc<std::sync::Mutex<Vec<Arc<JournalLease>>>>,
    // A timeout or unavailable finalizer must not join on the UI thread.
    // Keep the writer's final part list and any I/O salvage until retry.
    deferred: Option<(Arc<Shared>, Option<std::thread::JoinHandle<()>>)>,
}

impl FinishedJournal {
    /// Before checking destination collisions, learn about parts rolled
    /// after parking. Never read an unsealed part or wait for a stalled disk.
    pub(crate) fn poll_sealed(&mut self) -> bool {
        let Some((shared, writer)) = &self.deferred else {
            return true;
        };
        if writer.as_ref().is_some_and(|writer| !writer.is_finished()) {
            return false;
        }
        self.parts = shared
            .parts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        true
    }

    /// The three regions are disjoint: patched WAV, failed writer queue,
    /// then UI backlog. Borrow them so a failed retry consumes nothing.
    pub(crate) fn restore_parked(&mut self, tail: &[f32], expected: usize) -> Option<Vec<f32>> {
        if !self.poll_sealed() {
            return None;
        }
        let (prefix, salvage) = match &self.deferred {
            Some((shared, _)) => (
                usize::try_from(shared.patched.load(Ordering::Acquire)).ok()?,
                Some(
                    shared
                        .salvage
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner),
                ),
            ),
            None => (usize::try_from(self.file_prefix_samples?).ok()?, None),
        };
        let salvage = salvage.as_deref().map_or(&[][..], Vec::as_slice);
        if prefix.checked_add(salvage.len())?.checked_add(tail.len())? != expected {
            return None;
        }
        let mut samples = read_journal_prefix(&self.parts, prefix).ok()?;
        samples.extend_from_slice(salvage);
        samples.extend_from_slice(tail);
        Some(samples)
    }

    /// Only after permanent publication or explicit discard. If removal
    /// fails, the journal stays available to recovery.
    pub(crate) fn remove(mut self) {
        if let Some((shared, _)) = &self.deferred {
            shared.close.store(CLOSE_DELETE, Ordering::Release);
            self.parts = shared
                .parts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
        }
        for part in &self.parts {
            let _ = std::fs::remove_file(part);
        }
        if !self.parts.contains(&self.path) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Durable transaction record for one finalized take, written next to its
/// journal *before* the completion reaches the UI and deleted only after
/// the project (or a recovery snapshot) referencing the published WAV is
/// persisted. A crash in between leaves the manifest behind so startup
/// recovery can copy the published file — with its placement metadata —
/// to Recovered Takes instead of stranding it unreferenced.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct RecordingManifest {
    /// The completed WAV: the sealed journal during single-part publication,
    /// then the published file in the project Recordings folder.
    pub published_path: PathBuf,
    pub track_id: u64,
    pub start_tick: u64,
    pub sample_rate: u32,
    pub loop_span: Option<(u64, u64)>,
    pub take_offsets: Vec<f64>,
    /// Project file the take was recorded into, when it has one.
    pub project_path: Option<PathBuf>,
    /// Journal parts the published file came from, in order.
    #[serde(default)]
    pub parts: Vec<PathBuf>,
}

/// `<journal>.manifest.json` next to the journal it belongs to.
pub(crate) fn manifest_path_for(journal_path: &Path) -> PathBuf {
    journal_path.with_extension("manifest.json")
}

/// The journal WAV a manifest path belongs to (`*.manifest.json` → `*.wav`).
///
/// `with_extension("wav")` would only replace the final `.json`, yielding
/// `take.manifest.wav`; strip the whole `.manifest.json` suffix instead.
fn journal_path_for_manifest(manifest_path: &Path) -> PathBuf {
    let Some(name) = manifest_path.file_name().and_then(|name| name.to_str()) else {
        return manifest_path.with_extension("wav");
    };
    let Some(stem) = name.strip_suffix(".manifest.json") else {
        return manifest_path.with_extension("wav");
    };
    let wav_name = format!("{stem}.wav");
    match manifest_path.parent() {
        Some(dir) => dir.join(wav_name),
        None => PathBuf::from(wav_name),
    }
}

/// Whether `path` is named like a manifest written by [`write_manifest`].
fn is_manifest_path(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with(".manifest.json"))
}

/// Atomically writes `manifest` beside `journal_path`.
pub(crate) fn write_manifest(
    journal_path: &Path,
    manifest: &RecordingManifest,
) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(manifest).map_err(std::io::Error::other)?;
    daw_core::file_io::write_atomically(&manifest_path_for(journal_path), &bytes, true)
}

/// Reads a manifest file written by [`write_manifest`].
pub(crate) fn read_manifest(manifest_path: &Path) -> Option<RecordingManifest> {
    let bytes = std::fs::read(manifest_path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// One take's journal. Dropping it deletes the file, except while
/// unwinding from a panic (a crash keeps the journal for recovery).
/// Dropping never blocks: the writer thread finishes (and deletes) on its
/// own, so a stalled disk cannot freeze finalization or shutdown.
pub(crate) struct TakeJournal {
    /// `None` once closed (the writer drains what was queued, then ends).
    tx: Option<mpsc::SyncSender<Message>>,
    err_rx: mpsc::Receiver<String>,
    writer: Option<std::thread::JoinHandle<()>>,
    shared: std::sync::Arc<Shared>,
    path: PathBuf,
    /// Interleaved samples accepted by the queue (only advanced by a
    /// successful send, so backpressure never skips audio).
    sent: usize,
    captured: usize,
    /// The writer thread is gone (I/O failure or panic): stop sending.
    dead: bool,
    /// The writer's salvage was taken back into the owner's tail: the file
    /// holds the first `sent` samples and the tail holds the rest.
    reclaimed: bool,
    /// Test-shim state for the whole-take `sync` API (see its docs).
    #[cfg(test)]
    test_pending: Vec<f32>,
    #[cfg(test)]
    test_cursor: usize,
}

struct JournalLease {
    file: Option<std::fs::File>,
    path: PathBuf,
}

impl Drop for JournalLease {
    fn drop(&mut self) {
        // The same pathname is never reused for another recording. A
        // sidecar protecting existing audio must stay linked: removing a
        // locked inode would let another Unix process lock a new inode.
        let removed = matches!(self.path.try_exists(), Ok(false));
        drop(self.file.take());
        if removed {
            let _ = std::fs::remove_file(self.path.with_extension("lock"));
        }
    }
}

/// Takes the OS lock on `path`'s `.lock` sidecar, mirroring
/// `recovery_lock` in `project_files.rs`. `None` when another live
/// process (or this process) already holds it.
fn journal_lock(path: &Path) -> Option<JournalLease> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .read(true)
        .open(path.with_extension("lock"))
        .ok()?;
    file.try_lock().ok()?;
    Some(JournalLease {
        file: Some(file),
        path: path.to_owned(),
    })
}

/// Liveness lease for a rolled journal part, taken *before* the part file
/// is created (part 1 is locked the same way in [`TakeJournal::start`]).
/// Without it, a rolled part would look like crash debris to another
/// session's recovery while this take is still capturing.
fn acquire_part_lease(path: &Path) -> Option<Arc<JournalLease>> {
    journal_lock(path).map(Arc::new)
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
            "{} {stamp}-{}-{}.wav",
            safe.trim(),
            std::process::id(),
            JOURNAL_SEQUENCE.fetch_add(1, Ordering::Relaxed),
        ));
        // Take the liveness lock *before* the WAV exists: recovery in
        // another OverDAW treats a journal without a held lock as crash
        // debris, so the file must never be visible unlocked.
        let lease = Arc::new(journal_lock(&path).ok_or_else(|| {
            std::io::Error::other(format!(
                "recording journal {} is locked by another session",
                path.display()
            ))
        })?);
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: sample_rate.max(1),
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        let roll_spec = spec;
        let created = file.try_clone().and_then(|output| {
            let mut wav = hound::WavWriter::new(std::io::BufWriter::new(output), spec)
                .map_err(std::io::Error::other)?;
            wav.flush().map_err(std::io::Error::other)?;
            Ok(wav)
        });
        let wav = match created {
            Ok(wav) => wav,
            Err(err) => {
                let _ = std::fs::remove_file(&path);
                return Err(err);
            }
        };
        let (tx, rx) = mpsc::sync_channel::<Message>(QUEUE_DEPTH);
        let (err_tx, err_rx) = mpsc::channel::<String>();
        let shared = std::sync::Arc::new(Shared::default());
        shared
            .parts
            .lock()
            .expect("journal parts lock")
            .push(path.clone());
        shared
            .leases
            .lock()
            .expect("journal leases lock")
            .push(Arc::clone(&lease));
        let writer_shared = std::sync::Arc::clone(&shared);
        let writer_path = path.clone();
        let writer = std::thread::Builder::new()
            .name("take-journal".to_owned())
            .spawn(move || {
                let shared = writer_shared;
                let mut file = file;
                let initial_path = writer_path.clone();
                let mut writer_path = writer_path;
                let mut part_index = 1_usize;
                let mut part_samples = 0_u64;
                let mut wav = Some(wav);
                let mut next_sync = Instant::now() + SYNC_INTERVAL;
                // Ends when the owner drops the sender (close) after every
                // queued append has been delivered.
                loop {
                    let wait = if wav.is_some()
                        && shared.patched.load(Ordering::Relaxed)
                            != shared.durable.load(Ordering::Relaxed)
                    {
                        next_sync.saturating_duration_since(Instant::now())
                    } else {
                        SYNC_INTERVAL
                    };
                    let samples = match rx.recv_timeout(wait) {
                        Ok(Message::Append(samples)) => samples,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            if wav.is_some()
                                && let Err(err) = sync_journal_file(&file, &writer_path, &shared)
                            {
                                fail(&shared);
                                let _ =
                                    err_tx.send(format!("recording journal sync failed: {err}"));
                                wav = None;
                            }
                            next_sync = Instant::now() + SYNC_INTERVAL;
                            continue;
                        }
                    };
                    if shared.close.load(Ordering::Acquire) == CLOSE_DELETE {
                        // Being thrown away: skip the disk work.
                        shared.in_flight.fetch_sub(1, Ordering::AcqRel);
                        continue;
                    }
                    if let Some(writer) = &mut wav {
                        let mut failure: Option<String> = None;
                        // Until this append's header patch succeeds, none of
                        // it is part of the readable file.
                        let mut flushed = false;
                        let mut written = 0;
                        for sample in &samples {
                            #[cfg(test)]
                            {
                                let at = shared.fail_at.load(Ordering::Relaxed);
                                if at != 0
                                    && shared.written.load(Ordering::Relaxed) + written + 1 >= at
                                {
                                    failure = Some("injected write failure".to_owned());
                                    break;
                                }
                            }
                            if let Err(err) = writer.write_sample(*sample) {
                                failure = Some(err.to_string());
                                break;
                            }
                            written += 1;
                        }
                        shared.written.fetch_add(written, Ordering::Release);
                        part_samples += written;
                        if failure.is_none() {
                            // Patch the header on every append: it bounds
                            // crash loss to the append in flight.
                            match writer.flush() {
                                Ok(()) => {
                                    shared.patched.store(
                                        shared.written.load(Ordering::Acquire),
                                        Ordering::Release,
                                    );
                                    flushed = true;
                                }
                                Err(err) => failure = Some(err.to_string()),
                            }
                        }
                        if failure.is_none() && Instant::now() >= next_sync {
                            if let Err(err) = sync_journal_file(&file, &writer_path, &shared) {
                                failure = Some(err.to_string());
                            }
                            next_sync = Instant::now() + SYNC_INTERVAL;
                        }
                        if let Some(message) = failure {
                            // Disk full / I/O error: stop journaling. The
                            // file keeps its patched prefix; this append
                            // (unless its patch landed) and every later one
                            // go to `salvage` so the owner keeps them.
                            if !flushed {
                                salvage(&shared, &samples);
                            }
                            fail(&shared);
                            let _ = err_tx.send(format!("recording journal stopped: {message}"));
                            wav = None;
                        }
                    } else if shared.failed.load(Ordering::Acquire) {
                        salvage(&shared, &samples);
                    }
                    // Roll to a new part before this one approaches the
                    // RIFF size limit; the take continues seamlessly.
                    if wav.is_some() && part_samples / 2 >= JOURNAL_PART_MAX_FRAMES {
                        if let Err(err) = sync_journal_file(&file, &writer_path, &shared) {
                            fail(&shared);
                            let _ = err_tx.send(format!("recording journal sync failed: {err}"));
                            wav = None;
                        } else if let Some(finished) = wav.take() {
                            if let Err(err) = finished.finalize() {
                                let _ = err_tx
                                    .send(format!("recording journal finalize failed: {err}"));
                            }
                            part_index += 1;
                            let next_path = journal_part_path(&initial_path, part_index);
                            // Lock the rolled part before creating it, so it
                            // never appears unlocked while this take is live.
                            let part_lease = acquire_part_lease(&next_path);
                            let opened = match &part_lease {
                                Some(_) => std::fs::OpenOptions::new()
                                    .write(true)
                                    .create_new(true)
                                    .open(&next_path)
                                    .and_then(|new_file| {
                                        let sync_file = new_file.try_clone()?;
                                        let mut new_wav = hound::WavWriter::new(
                                            std::io::BufWriter::new(new_file),
                                            roll_spec,
                                        )
                                        .map_err(std::io::Error::other)?;
                                        new_wav.flush().map_err(std::io::Error::other)?;
                                        Ok((new_wav, sync_file))
                                    }),
                                None => Err(std::io::Error::other(format!(
                                    "{} is locked by another session",
                                    next_path.display()
                                ))),
                            };
                            match opened {
                                Ok((new_wav, new_file)) => {
                                    wav = Some(new_wav);
                                    file = new_file;
                                    part_samples = 0;
                                    if let Some(lease) = part_lease {
                                        shared
                                            .leases
                                            .lock()
                                            .expect("journal leases lock")
                                            .push(lease);
                                    }
                                    shared
                                        .parts
                                        .lock()
                                        .expect("journal parts lock")
                                        .push(next_path.clone());
                                    writer_path = next_path;
                                }
                                Err(err) => {
                                    fail(&shared);
                                    let _ =
                                        err_tx.send(format!("recording journal stopped: {err}"));
                                    wav = None;
                                }
                            }
                        }
                    }
                    shared.in_flight.fetch_sub(1, Ordering::AcqRel);
                }
                if let Some(writer) = wav.take() {
                    match writer.finalize() {
                        Ok(()) => {
                            shared
                                .patched
                                .store(shared.written.load(Ordering::Relaxed), Ordering::Release);
                            if shared.close.load(Ordering::Acquire) != CLOSE_DELETE
                                && let Err(err) = sync_journal_file(&file, &writer_path, &shared)
                            {
                                let _ =
                                    err_tx.send(format!("recording journal sync failed: {err}"));
                            }
                        }
                        Err(err) => {
                            let _ =
                                err_tx.send(format!("recording journal finalize failed: {err}"));
                        }
                    }
                }
                drop(file);
                // A panic-unwinding owner leaves `CLOSE_KEEP`: keep
                // the file (and its unlocked sidecar) for recovery.
                if shared.close.load(Ordering::Acquire) == CLOSE_DELETE {
                    let parts = shared
                        .parts
                        .lock()
                        .map(|parts| parts.clone())
                        .unwrap_or_default();
                    for part in parts {
                        let _ = std::fs::remove_file(part);
                    }
                    let _ = std::fs::remove_file(&writer_path);
                }
            })?;
        Ok(Self {
            tx: Some(tx),
            err_rx,
            writer: Some(writer),
            shared,
            path,
            sent: 0,
            captured: 0,
            dead: false,
            reclaimed: false,
            #[cfg(test)]
            test_pending: Vec::new(),
            #[cfg(test)]
            test_cursor: 0,
        })
    }

    /// Hands the caller's not-yet-journaled tail (`pending`, drained in
    /// place) to the writer in [`CHUNK_SAMPLES`] pieces, while fewer than
    /// [`QUEUE_DEPTH`] are waiting. Never blocks and never copies more
    /// than it can hand over: under backpressure the unsent tail stays in
    /// `pending`. Returns an error once if the writer thread has gone
    /// away, so the caller can stop claiming the take is protected.
    pub(crate) fn append_pending(&mut self, pending: &mut Vec<f32>) -> Option<String> {
        use std::sync::atomic::Ordering;
        if self.shared.failed.load(Ordering::Acquire) {
            // The writer stopped on an I/O error: send nothing more, and
            // take its salvage back once every queued append reached it.
            self.dead = true;
            self.reclaim(pending);
        }
        if self.dead {
            self.captured = self.sent + pending.len();
            return None;
        }
        let tx = self.tx.as_ref()?;
        while !pending.is_empty() && self.shared.in_flight.load(Ordering::Acquire) < QUEUE_DEPTH {
            let n = CHUNK_SAMPLES.min(pending.len());
            let chunk: Vec<f32> = pending.drain(..n).collect();
            self.shared.in_flight.fetch_add(1, Ordering::AcqRel);
            match tx.try_send(Message::Append(chunk)) {
                Ok(()) => self.sent += n,
                Err(mpsc::TrySendError::Full(Message::Append(chunk))) => {
                    self.shared.in_flight.fetch_sub(1, Ordering::AcqRel);
                    pending.splice(0..0, chunk);
                    break;
                }
                Err(mpsc::TrySendError::Disconnected(Message::Append(chunk))) => {
                    self.shared.in_flight.fetch_sub(1, Ordering::AcqRel);
                    pending.splice(0..0, chunk);
                    self.dead = true;
                    self.captured = self.sent + pending.len();
                    return Some("recording journal stopped: the journal writer exited".to_owned());
                }
            }
        }
        self.captured = self.sent + pending.len();
        None
    }

    /// After a writer I/O failure, moves the samples it could not write back
    /// in front of the owner's tail, once nothing is still queued (so the
    /// salvage is complete and precedes `pending`). Afterwards the file
    /// holds exactly the first `sent` samples and `pending` the rest.
    fn reclaim(&mut self, pending: &mut Vec<f32>) {
        if self.reclaimed
            || !self.shared.failed.load(Ordering::Acquire)
            || self.shared.in_flight.load(Ordering::Acquire) != 0
        {
            return;
        }
        let salvage = std::mem::take(
            &mut *self
                .shared
                .salvage
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        pending.splice(0..0, salvage);
        self.sent = self.shared.patched.load(Ordering::Acquire) as usize;
        self.reclaimed = true;
        self.captured = self.sent + pending.len();
    }

    /// Test shim keeping the old whole-take `sync(&samples)` semantics:
    /// feeds the not-yet-seen tail of `samples` through
    /// [`Self::append_pending`], retaining any backpressured remainder.
    #[cfg(test)]
    pub(crate) fn sync(&mut self, samples: &[f32]) -> Option<String> {
        let from = self.test_cursor.min(samples.len());
        self.test_pending.extend_from_slice(&samples[from..]);
        self.test_cursor = samples.len();
        let mut pending = std::mem::take(&mut self.test_pending);
        let result = self.append_pending(&mut pending);
        self.test_pending = pending;
        result
    }

    /// Test fault injection: the writer fails once `samples` interleaved
    /// samples would have been written.
    #[cfg(test)]
    pub(crate) fn fail_writes_at(&self, samples: u64) {
        self.shared.fail_at.store(samples + 1, Ordering::Relaxed);
    }

    /// Interleaved samples the queue has accepted so far.
    #[cfg(test)]
    pub(crate) fn sent(&self) -> usize {
        self.sent
    }

    /// Interleaved samples the queue has accepted so far.
    pub(crate) fn accepted_samples(&self) -> usize {
        self.sent
    }

    /// `(captured, sent, written, patched, durable)` sample counters.
    #[cfg(test)]
    pub(crate) fn progress(&self) -> (usize, usize, u64, u64, u64) {
        (
            self.captured,
            self.sent,
            self.shared.written.load(Ordering::Acquire),
            self.shared.patched.load(Ordering::Acquire),
            self.shared.durable.load(Ordering::Acquire),
        )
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

    /// Hands every sample the writer has not accepted yet to it (blocking on
    /// a full queue), then closes the journal and waits for the writer to
    /// finalize the header. The returned handle retains the liveness lock
    /// throughout adoption, re-encoding, or in-session parking.
    ///
    /// Blocks, so only call it where a take stops or is parked — never from
    /// the audio callback. If the writer already failed (disk full, thread
    /// gone) the path is still returned with the error: the file may hold a
    /// partial take and must not be deleted by the caller.
    #[cfg(test)]
    pub(crate) fn finish_keep(mut self, samples: &[f32]) -> FinishedJournal {
        let from = self.test_cursor.min(samples.len());
        let mut pending = std::mem::take(&mut self.test_pending);
        pending.extend_from_slice(&samples[from..]);
        self.finish_keep_inner(&mut pending, None)
    }

    /// Like [`Self::finish_keep`], but gives up after `timeout`: the
    /// writer is detached (it still owns the journal file and finishes
    /// the header in the background under `CLOSE_KEEP`), the take is
    /// reported incomplete with an explanatory error, and the caller
    /// keeps its in-memory samples / parks the take. A stalled storage
    /// device therefore cannot wedge finalization forever.
    pub(crate) fn finish_keep_timeout(
        self,
        pending: &mut Vec<f32>,
        timeout: Duration,
    ) -> FinishedJournal {
        self.finish_keep_inner(pending, Some(Instant::now() + timeout))
    }

    fn parts_snapshot(&self) -> Vec<PathBuf> {
        self.shared
            .parts
            .lock()
            .map(|parts| parts.clone())
            .unwrap_or_default()
    }

    fn finish_keep_inner(
        mut self,
        pending: &mut Vec<f32>,
        deadline: Option<Instant>,
    ) -> FinishedJournal {
        use std::sync::atomic::Ordering;
        self.captured = self.captured.max(self.sent + pending.len());
        if self.shared.failed.load(Ordering::Acquire) {
            // Nothing more goes to a writer that stopped on an I/O error;
            // its salvage is taken back once it has drained (below).
            self.dead = true;
        }
        let mut error = self.err_rx.try_recv().ok();
        if self.dead {
            error.get_or_insert_with(|| {
                "recording journal stopped: the journal writer exited".to_owned()
            });
        }
        let mut timed_out = false;
        while !pending.is_empty() && !self.dead {
            let Some(tx) = self.tx.as_ref() else {
                break;
            };
            if let Some(deadline) = deadline
                && self.shared.in_flight.load(Ordering::Acquire) >= QUEUE_DEPTH
            {
                // Queue full and a deadline applies: poll instead of the
                // (unstable) send_timeout, mirroring `append_pending`.
                if Instant::now() >= deadline {
                    timed_out = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(1));
                continue;
            }
            let n = CHUNK_SAMPLES.min(pending.len());
            let chunk: Vec<f32> = pending.drain(..n).collect();
            self.shared.in_flight.fetch_add(1, Ordering::AcqRel);
            match tx.try_send(Message::Append(chunk)) {
                Ok(()) => self.sent += n,
                Err(mpsc::TrySendError::Full(Message::Append(chunk))) => {
                    self.shared.in_flight.fetch_sub(1, Ordering::AcqRel);
                    match deadline {
                        Some(deadline) => {
                            pending.splice(0..0, chunk);
                            if Instant::now() >= deadline {
                                timed_out = true;
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(1));
                        }
                        None => {
                            // Unbounded finish: block on the queue.
                            match tx.send(Message::Append(chunk)) {
                                Ok(()) => {
                                    self.shared.in_flight.fetch_add(1, Ordering::AcqRel);
                                    self.sent += n;
                                }
                                Err(_) => {
                                    self.dead = true;
                                    error.get_or_insert_with(|| {
                                        "recording journal stopped: the journal writer exited"
                                            .to_owned()
                                    });
                                    break;
                                }
                            }
                        }
                    }
                }
                Err(mpsc::TrySendError::Disconnected(Message::Append(chunk))) => {
                    self.shared.in_flight.fetch_sub(1, Ordering::AcqRel);
                    pending.splice(0..0, chunk);
                    self.dead = true;
                    error.get_or_insert_with(|| {
                        "recording journal stopped: the journal writer exited".to_owned()
                    });
                }
            }
        }
        self.shared.close.store(CLOSE_KEEP, Ordering::Release);
        self.tx = None;
        if timed_out {
            error.get_or_insert_with(|| {
                "recording journal writer stalled: finalization timed out; \
                 the take was parked and the writer was detached"
                    .to_owned()
            });
            // The writer finishes in the background; retry checks the handle
            // without joining, so a stalled writer never blocks the UI.
            return FinishedJournal {
                deferred: Some((Arc::clone(&self.shared), self.writer.take())),
                path: self.path.clone(),
                parts: self.parts_snapshot(),
                durable_samples: self.shared.durable.load(Ordering::Acquire),
                complete: false,
                file_prefix_samples: None,
                error,
                _leases: Arc::clone(&self.shared.leases),
            };
        }
        if let Some(writer) = self.writer.take() {
            let stalled = match deadline {
                Some(deadline) => {
                    while !writer.is_finished() && Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    !writer.is_finished()
                }
                None => false,
            };
            if stalled {
                error.get_or_insert_with(|| {
                    "recording journal writer stalled: finalization timed out; \
                     the take was parked and the writer was detached"
                        .to_owned()
                });
                return FinishedJournal {
                    deferred: Some((Arc::clone(&self.shared), Some(writer))),
                    path: self.path.clone(),
                    parts: self.parts_snapshot(),
                    durable_samples: self.shared.durable.load(Ordering::Acquire),
                    complete: false,
                    file_prefix_samples: None,
                    error,
                    _leases: Arc::clone(&self.shared.leases),
                };
            }
            if writer.join().is_err() {
                error.get_or_insert_with(|| "recording journal writer panicked".to_owned());
            }
        }
        // The writer has finished, so nothing is queued: a failed writer's
        // salvage is complete and goes back in front of the tail.
        self.reclaim(pending);
        // The writer reports the first I/O failure it hit (if any).
        if let Ok(message) = self.err_rx.try_recv() {
            error.get_or_insert(message);
        }
        let complete = self.shared.durable.load(Ordering::Acquire) == self.captured as u64
            && self.sent == self.captured
            && !self.dead
            && error.is_none();
        FinishedJournal {
            path: self.path.clone(),
            parts: self.parts_snapshot(),
            durable_samples: self.shared.durable.load(Ordering::Acquire),
            complete,
            file_prefix_samples: (!complete).then(|| self.shared.patched.load(Ordering::Acquire)),
            deferred: None,
            error,
            _leases: Arc::clone(&self.shared.leases),
        }
    }

    /// Keeps the queue's recoverable prefix without waiting on the writer.
    /// The caller retains the unsent tail; a later retry combines both.
    pub(crate) fn keep_queued(mut self) -> FinishedJournal {
        self.shared.close.store(CLOSE_KEEP, Ordering::Release);
        self.tx = None;
        FinishedJournal {
            deferred: Some((Arc::clone(&self.shared), self.writer.take())),
            path: self.path.clone(),
            parts: self.parts_snapshot(),
            durable_samples: self.shared.durable.load(Ordering::Acquire),
            complete: false,
            file_prefix_samples: None,
            error: self.err_rx.try_recv().ok(),
            _leases: Arc::clone(&self.shared.leases),
        }
    }

    /// Finishes the journal, keeping the file (tests and recovery checks).
    #[cfg(test)]
    fn close_keep(mut self) -> PathBuf {
        let mut pending = std::mem::take(&mut self.test_pending);
        self.finish_keep_inner(&mut pending, None).path
    }
}

impl Drop for TakeJournal {
    fn drop(&mut self) {
        // A panic is a crash: keep the journal for the next launch.
        let mode = if self.tx.is_none() {
            return;
        } else if std::thread::panicking() {
            CLOSE_KEEP
        } else {
            CLOSE_DELETE
        };
        self.shared
            .close
            .store(mode, std::sync::atomic::Ordering::Release);
        // Closing the channel ends the writer once it has drained; it then
        // finalizes and (for a delete) removes the file and sidecar itself.
        // Not joined: a stalled disk must not block the UI or shutdown.
        self.tx = None;
        drop(self.writer.take());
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
/// Reads the first `samples` interleaved f32 samples of a journal spread
/// over `parts`, trusting only each part's chunk layout, never its data
/// length: after a writer I/O failure the last part's header can claim a
/// length that ends mid-frame, while the prefix the writer patched is
/// known exactly.
pub(crate) fn read_journal_prefix(parts: &[PathBuf], samples: usize) -> std::io::Result<Vec<f32>> {
    let invalid =
        |what: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, what.to_owned());
    let mut out = Vec::with_capacity(samples);
    for part in parts {
        if out.len() >= samples {
            break;
        }
        let mut file = std::fs::File::open(part)?;
        let file_len = file.metadata()?.len();
        let mut riff = [0_u8; 12];
        file.read_exact(&mut riff)?;
        if &riff[..4] != b"RIFF" || &riff[8..12] != b"WAVE" {
            return Err(invalid("not a RIFF/WAVE file"));
        }
        let mut pos = 12_u64;
        let data = loop {
            if pos + 8 > file_len {
                return Err(invalid("no data chunk"));
            }
            let mut header = [0_u8; 8];
            file.seek(SeekFrom::Start(pos))?;
            file.read_exact(&mut header)?;
            if &header[..4] == b"data" {
                break pos + 8;
            }
            let size = u64::from(u32::from_le_bytes(
                header[4..8].try_into().expect("4 bytes"),
            ));
            pos += 8 + size + (size & 1);
        };
        let available = ((file_len - data) / 4) as usize;
        let take = available.min(samples - out.len());
        let mut bytes = vec![0_u8; take * 4];
        file.seek(SeekFrom::Start(data))?;
        file.read_exact(&mut bytes)?;
        out.extend(
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|b| f32::from_le_bytes(*b)),
        );
    }
    if out.len() < samples {
        return Err(invalid("journal is shorter than its patched prefix"));
    }
    Ok(out)
}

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
/// Production startup uses [`recover_orphans_with_persisted`]; this plain
/// form remains for tests.
#[cfg(test)]
pub(crate) fn recover_orphans(journal: &Path, recovered: &Path) -> Vec<PathBuf> {
    recover_orphans_with_persisted(journal, recovered, &[])
}

/// Like [`recover_orphans`], but a manifest whose published WAV is already
/// referenced by a persisted project (the latest recovery snapshot) is
/// *not* moved into Recovered Takes: the file is exactly where the
/// recovered project points, so instead the now-redundant manifest and
/// journal parts are cleaned up (the same release a landed take performs
/// after its snapshot persists). Moving it would strand the clip the
/// snapshot restores.
pub(crate) fn recover_orphans_with_persisted(
    journal: &Path,
    recovered: &Path,
    persisted: &[PathBuf],
) -> Vec<PathBuf> {
    recover_orphans_inner(journal, recovered, persisted, stage_recovered_manifest)
}

fn stage_recovered_manifest(
    path: &Path,
    bytes: &[u8],
) -> io::Result<daw_core::file_io::AtomicFile> {
    let mut file = daw_core::file_io::AtomicFile::create(path)?;
    file.file_mut().write_all(bytes)?;
    Ok(file)
}

/// Publish the audio and its placement together from the journal's point of
/// view. Stage the small manifest before copying any audio. Publish the WAV
/// first so a crash cannot leave a sidecar that a different WAV later inherits.
/// A failed sidecar commit rolls back the new WAV; the caller keeps the source
/// files and original placement unless both commits succeeded.
fn recover_manifested_take(
    journal_path: &Path,
    manifest: &RecordingManifest,
    manifest_bytes: &[u8],
    recovered: &Path,
    stage_manifest: &impl Fn(&Path, &[u8]) -> io::Result<daw_core::file_io::AtomicFile>,
) -> io::Result<PathBuf> {
    let source = &manifest.published_path;
    let name = source
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "take has no file name"))?;
    std::fs::create_dir_all(recovered)?;
    let numbered = (2_u32..).map(|index| {
        let mut stem = source.file_stem().unwrap_or(name).to_os_string();
        stem.push(format!(" ({index})"));
        if let Some(extension) = source.extension() {
            stem.push(".");
            stem.push(extension);
        }
        recovered.join(stem)
    });
    let mut races = 0;
    for target in std::iter::once(recovered.join(name)).chain(numbered) {
        let sidecar = manifest_path_for(&target);
        if target.try_exists()? || sidecar.try_exists()? {
            continue;
        }
        let bytes = if source == journal_path {
            // A prepared take's journal name will be retired. Its sidecar
            // must point to the recovered WAV rather than the old journal.
            let mut placement = manifest.clone();
            placement.published_path = target.clone();
            Cow::Owned(serde_json::to_vec(&placement).map_err(io::Error::other)?)
        } else {
            Cow::Borrowed(manifest_bytes)
        };
        let placement = stage_manifest(&sidecar, &bytes)?;
        let mut audio = daw_core::file_io::AtomicFile::create(&target)?;
        io::copy(&mut std::fs::File::open(source)?, audio.file_mut())?;
        let error = match audio.commit(false) {
            Ok(()) => match placement.commit(false) {
                Ok(()) => return Ok(target),
                Err(err) => {
                    // Only remove the WAV that this attempt published; a
                    // pre-existing sidecar, including one that won a race,
                    // never belongs to us.
                    match std::fs::remove_file(&target) {
                        Ok(()) => daw_core::file_io::sync_parent_dir(&target),
                        Err(cleanup) if cleanup.kind() == io::ErrorKind::NotFound => {}
                        Err(cleanup) => return Err(cleanup),
                    }
                    err
                }
            },
            Err(err) => err,
        };
        races += 1;
        if error.kind() != io::ErrorKind::AlreadyExists || races >= 16 {
            return Err(error);
        }
    }
    unreachable!("numbered recovery names cannot be exhausted")
}

fn has_recovery_manifest(path: &Path) -> bool {
    // A directory can block initial publication without ever containing
    // placement. A file with unreadable metadata must be retried instead.
    let may_have_placement = |sidecar: &Path| match std::fs::metadata(sidecar) {
        Ok(meta) => !meta.is_dir(),
        Err(err) => err.kind() != io::ErrorKind::NotFound,
    };
    if may_have_placement(&manifest_path_for(path)) {
        return true;
    }
    // For a rolled WAV, placement belongs to the first part. If recovery
    // deferred that manifest, don't pull a later part out as unplaced audio.
    let Some((stem, part)) = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .and_then(|stem| stem.rsplit_once(".part"))
    else {
        return false;
    };
    if !part.parse::<usize>().is_ok_and(|index| index >= 2) {
        return false;
    }
    let first = path.with_file_name(format!("{stem}.wav"));
    let sidecar = manifest_path_for(&first);
    read_manifest(&sidecar).map_or_else(
        || may_have_placement(&sidecar),
        |manifest| manifest.parts.iter().any(|part| part == path),
    )
}

fn recover_orphans_inner(
    journal: &Path,
    recovered: &Path,
    persisted: &[PathBuf],
    stage_manifest: impl Fn(&Path, &[u8]) -> io::Result<daw_core::file_io::AtomicFile>,
) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(journal) else {
        return Vec::new();
    };
    let entries: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    let mut moved = Vec::new();
    // A stale manifest is not proof the WAV is unreferenced. Save As may
    // have succeeded just before a crash, with no snapshot left. Recover a
    // copy and never move an already published WAV out of a song.
    for manifest_path in entries.iter().filter(|path| is_manifest_path(path)) {
        // A live finalizer can retarget the same manifest from its sealed
        // journal to the project WAV. Read or retire it only under its
        // primary lease, including when the old target appears absent.
        let journal_path = journal_path_for_manifest(manifest_path);
        let Some(primary_lease) = journal_lock(&journal_path) else {
            continue;
        };
        let Ok(manifest_bytes) = std::fs::read(manifest_path) else {
            continue;
        };
        let Ok(manifest) = serde_json::from_slice::<RecordingManifest>(&manifest_bytes) else {
            continue;
        };
        match manifest.published_path.try_exists() {
            Ok(true) => {}
            Ok(false) => {
                // Nothing left to recover; the journal (if any) is handled
                // by the loop below.
                let _ = std::fs::remove_file(manifest_path);
                continue;
            }
            // An inaccessible path isn't evidence that the WAV is gone.
            Err(_) => continue,
        }
        // Every journal part (rolled parts included, and part 1's lock
        // sidecar even after the WAV itself moved to its published name)
        // must be unlocked before touching the published file: a held
        // lease means a live session still owns this take. The probe
        // leases are held until this manifest is fully handled.
        let mut check_parts = manifest.parts.clone();
        if !check_parts.contains(&journal_path) {
            check_parts.push(journal_path.clone());
        }
        let mut probe_leases = vec![primary_lease];
        let mut live_owned = false;
        for part in check_parts.iter().filter(|part| *part != &journal_path) {
            match journal_lock(part) {
                Some(lease) => probe_leases.push(lease),
                None => {
                    live_owned = true;
                    break;
                }
            }
        }
        if live_owned {
            continue; // a live session owns this take
        }
        // Already referenced by a persisted project/snapshot: leave the
        // published file where the restored project expects it and just
        // release the transaction record and journal copies.
        let already_persisted = persisted.iter().any(|path| {
            daw_core::file_io::paths_refer_to_same_file(&manifest.published_path, path)
                .unwrap_or(false)
        });
        if already_persisted {
            for part in &check_parts {
                let _ = std::fs::remove_file(part);
            }
            let _ = std::fs::remove_file(manifest_path);
            continue;
        }
        if let Ok(target) = recover_manifested_take(
            &journal_path,
            &manifest,
            &manifest_bytes,
            recovered,
            &stage_manifest,
        ) {
            // Like finalization, retire the old placement last. If part
            // cleanup fails, keep the manifest (and the primary journal)
            // rather than leaving an unplaced fragment for the raw scan.
            let remove_part = |path: &Path| {
                !std::fs::remove_file(path).is_err_and(|e| e.kind() != io::ErrorKind::NotFound)
            };
            let mut retired = true;
            for part in check_parts.iter().filter(|part| *part != &journal_path) {
                retired &= remove_part(part);
            }
            if retired && remove_part(&journal_path) {
                let _ = std::fs::remove_file(manifest_path);
            }
            // JournalLease removes the locks of retired WAVs on drop.
            moved.push(target);
        }
    }
    for path in &entries {
        if path.extension().is_none_or(|ext| ext != "wav") {
            continue;
        }
        let path = path.as_path();
        // Liveness by OS lock (see `journal_lock`): a sidecar we cannot
        // lock belongs to a running OverDAW — or to another OverDAW that is
        // recovering this very journal right now. The lock is always taken
        // (created if a crash left none), so two recovering instances can
        // never both publish the same take. It is held until this journal
        // is fully handled.
        let Some(_probe_lock) = journal_lock(path) else {
            continue;
        };
        if !path.exists() {
            // Another instance finished it while we waited for the lock.
            continue;
        }
        // The directory snapshot may have missed a manifest created while
        // scanning. Never move its source as a second, unplaced raw take.
        if has_recovery_manifest(path) {
            continue;
        }
        let frames = match repair_wav_header_from_file_len(path) {
            Ok(frames) => frames,
            // Unreadable or damaged beyond repair: never delete what might
            // be someone's take; leave it for a manual look.
            Err(_) => continue,
        };
        if frames == 0 {
            let _ = std::fs::remove_file(path);
            continue;
        }
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        // Atomic no-clobber publication (never replaces an earlier
        // recovered take, even against a concurrent writer); the journal
        // is removed only once the recovered copy is in place.
        if let Ok(target) = daw_core::file_io::move_file_unique(path, recovered, name) {
            moved.push(target.path);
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
    fn finished_journal_excludes_recovery_until_its_owner_releases_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut journal = TakeJournal::start(dir.path(), "Parked", 8_000).unwrap();
        let path = journal.path().to_path_buf();
        let take: Vec<f32> = (0..3 * CHUNK_SAMPLES + 18)
            .map(|i| i as f32 * 0.001)
            .collect();
        // Only part of the take is queued; finish_keep must hand over the
        // rest and wait for the final header before handing back ownership.
        assert!(journal.sync(&take[..CHUNK_SAMPLES]).is_none());
        let finished = journal.finish_keep(&take);
        assert!(finished.error.is_none(), "{:?}", finished.error);
        assert!(finished.complete, "every sample reached the file");
        assert_eq!(read(&finished.path), take);
        let recovered = dir.path().join("recovered");
        std::thread::scope(|scope| {
            assert!(
                scope
                    .spawn(|| recover_orphans(dir.path(), &recovered))
                    .join()
                    .unwrap()
                    .is_empty()
            );
        });
        assert!(path.exists());
        drop(finished);
        let files = recover_orphans(dir.path(), &recovered);
        assert_eq!(files.len(), 1);
        assert_eq!(read(&files[0]), take);
        assert!(!path.with_extension("lock").exists());
    }

    /// A mid-take write failure (disk full) must not lose anything: the file
    /// keeps its readable prefix and every later sample, including those
    /// handed to the writer after the failure, comes back to the owner.
    #[test]
    fn write_failure_mid_take_keeps_every_captured_sample() {
        use std::sync::atomic::Ordering;
        let dir = tempfile::tempdir().unwrap();
        let mut journal = TakeJournal::start(dir.path(), "Full disk", 8_000).unwrap();
        // Fail partway through the third chunk.
        journal
            .shared
            .fail_at
            .store((2 * CHUNK_SAMPLES + 100) as u64, Ordering::Relaxed);
        let take: Vec<f32> = (0..9 * CHUNK_SAMPLES + 6)
            .map(|i| (i % 1000) as f32 * 0.001)
            .collect();
        let mut pending = Vec::new();
        // Feed it live, a chunk at a time, polling like the UI does.
        for chunk in take.chunks(CHUNK_SAMPLES / 2) {
            pending.extend_from_slice(chunk);
            journal.append_pending(&mut pending);
            std::thread::sleep(Duration::from_millis(1));
        }
        let finished = journal.finish_keep_timeout(&mut pending, Duration::from_secs(10));
        assert!(!finished.complete);
        assert!(finished.error.is_some());
        let prefix = finished
            .file_prefix_samples
            .expect("a failed writer hands its tail back") as usize;
        assert_eq!(
            prefix,
            2 * CHUNK_SAMPLES,
            "only whole patched appends count"
        );
        let mut rebuilt = read_journal_prefix(&finished.parts, prefix).unwrap();
        rebuilt.extend_from_slice(&pending);
        assert_eq!(rebuilt, take, "prefix + reclaimed tail is the whole take");
    }

    #[test]
    fn finish_keep_keeps_a_partial_journal_when_the_writer_died() {
        let dir = tempfile::tempdir().unwrap();
        let (journal, rx) = stalled_journal(dir.path());
        drop(rx);
        let finished = journal.finish_keep(&[0.5; 64]);
        assert!(!finished.complete);
        assert!(
            finished
                .error
                .as_deref()
                .is_some_and(|e| e.contains("journal")),
            "{:?}",
            finished.error
        );
    }

    #[test]
    fn finish_keep_timeout_detaches_instead_of_blocking_on_a_stalled_writer() {
        let dir = tempfile::tempdir().unwrap();
        let (mut journal, _rx) = stalled_journal(dir.path());
        // Fill the queue so the next send blocks, then finish with a
        // short deadline: must give up, detach, and report incomplete.
        let take: Vec<f32> = (0..(QUEUE_DEPTH + 2) * CHUNK_SAMPLES)
            .map(|i| i as f32)
            .collect();
        assert!(journal.sync(&take).is_none());
        let mut pending = std::mem::take(&mut journal.test_pending);
        let mut finished = journal.finish_keep_timeout(&mut pending, Duration::from_millis(50));
        // Neither a missing prefix nor backlog alone can be offered as complete.
        assert!(finished.restore_parked(&pending, take.len()).is_none());
        assert!(!finished.complete);
        assert!(
            finished
                .error
                .as_deref()
                .is_some_and(|e| e.contains("timed out")),
            "{:?}",
            finished.error
        );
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
        // Deletion happens on the writer thread (drop never blocks).
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while path.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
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
    fn manifest_reconciles_a_published_take_into_recovered_takes() {
        // Crash window: the WAV was published into the project Recordings
        // folder but placement never reached a persisted project. The
        // manifest (still in the journal dir) must rescue the published
        // file, with its placement metadata, into Recovered Takes.
        let dir = tempfile::tempdir().unwrap();
        let journal_dir = dir.path().join("journal");
        let recovered = dir.path().join("recovered");
        let recordings = dir.path().join("Recordings");
        std::fs::create_dir_all(&journal_dir).unwrap();
        std::fs::create_dir_all(&recordings).unwrap();
        let published = recordings.join("Vox 123.wav");
        {
            let spec = hound::WavSpec {
                channels: 2,
                sample_rate: 8_000,
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            };
            let mut writer = hound::WavWriter::create(&published, spec).unwrap();
            for sample in [0.5_f32, 0.5, 0.25, 0.25] {
                writer.write_sample(sample).unwrap();
            }
            writer.finalize().unwrap();
        }
        let journal_path = journal_dir.join("Vox 999-1-0.wav");
        let manifest = RecordingManifest {
            published_path: published.clone(),
            track_id: 42,
            start_tick: 1920,
            sample_rate: 8_000,
            loop_span: Some((0, 3840)),
            take_offsets: vec![0.0],
            project_path: None,
            parts: Vec::new(),
        };
        write_manifest(&journal_path, &manifest).unwrap();

        let moved = recover_orphans(&journal_dir, &recovered);
        assert_eq!(moved.len(), 1);
        assert_eq!(read(&moved[0]), vec![0.5, 0.5, 0.25, 0.25]);
        assert_eq!(
            read(&published),
            read(&moved[0]),
            "a saved project may reference the original"
        );
        assert!(
            recover_orphans(&journal_dir, &recovered).is_empty(),
            "recover only once"
        );
        assert!(
            !manifest_path_for(&journal_path).exists(),
            "consumed manifest removed from the journal dir"
        );
        let sidecar = moved[0].with_extension("manifest.json");
        let recovered_manifest = read_manifest(&sidecar).expect("placement sidecar survives");
        assert_eq!(recovered_manifest.track_id, 42);
        assert_eq!(recovered_manifest.start_tick, 1920);
    }

    const PLACED_TAKE_SAMPLES: [f32; 4] = [0.25, -0.25, 0.5, -0.5];

    fn prepared_take_fixture(dir: &Path) -> (PathBuf, RecordingManifest) {
        let journal_dir = dir.join("journal");
        let mut journal = TakeJournal::start(&journal_dir, "Vox", 8_000).unwrap();
        journal.sync(&PLACED_TAKE_SAMPLES);
        let source = journal.close_keep();
        let record = RecordingManifest {
            published_path: source.clone(),
            track_id: 42,
            start_tick: 1_920,
            sample_rate: 8_000,
            loop_span: Some((1_920, 9_600)),
            take_offsets: vec![0.0],
            project_path: Some(dir.join("Song.overdaw.json")),
            parts: vec![source.clone()],
        };
        write_manifest(&source, &record).unwrap();
        (source, record)
    }

    #[test]
    fn inaccessible_placement_defers_raw_recovery_including_rolled_parts() {
        let dir = tempfile::tempdir().unwrap();
        let journal = dir.path().join("journal");
        let recovered = dir.path().join("recovered");
        let (source, mut record) = prepared_take_fixture(dir.path());
        let second = journal_part_path(&source, 2);
        std::fs::copy(&source, &second).unwrap();
        record.parts.push(second.clone());
        // Simulate a temporarily undecodable sidecar without relying on OS permissions.
        let sidecar = manifest_path_for(&source);
        std::fs::write(&sidecar, b"{").unwrap();
        assert!(recover_orphans(&journal, &recovered).is_empty());
        assert!(source.exists() && second.exists());

        write_manifest(&source, &record).unwrap();
        let found = recover_orphans(&journal, &recovered);
        assert_eq!(found.len(), 1);
        let placement = read_manifest(&manifest_path_for(&found[0])).unwrap();
        assert_eq!(placement.start_tick, record.start_tick);
        assert_eq!(placement.track_id, record.track_id);
    }

    #[test]
    fn prepared_recovery_does_not_use_a_name_with_an_existing_sidecar() {
        let dir = tempfile::tempdir().unwrap();
        let journal_dir = dir.path().join("journal");
        let recovered = dir.path().join("recovered");
        let (source, record) = prepared_take_fixture(dir.path());

        // Occupy only the sidecar, not the WAV. This is a deterministic
        // manifest publication error for an implementation that chooses the
        // output name by inspecting the audio file alone.
        std::fs::create_dir_all(&recovered).unwrap();
        let collision = recovered.join(source.file_name().unwrap());
        let occupied = manifest_path_for(&collision);
        std::fs::create_dir(&occupied).unwrap();
        std::fs::write(occupied.join("keep"), b"unrelated").unwrap();

        let found = recover_orphans_with_persisted(&journal_dir, &recovered, &[]);
        let [take] = found.as_slice() else {
            panic!("expected one recovered recording, got {found:?}");
        };
        let placement = read_manifest(&manifest_path_for(take)).expect("metadata must survive");
        assert_ne!(take, &collision);
        assert!(
            !collision.exists(),
            "do not leave a WAV without its metadata"
        );
        assert_eq!(std::fs::read(occupied.join("keep")).unwrap(), b"unrelated");
        assert_eq!(placement.published_path, *take);
        assert_eq!(placement.project_path, record.project_path);
        assert_eq!(placement.loop_span, record.loop_span);
        assert_eq!(placement.take_offsets, record.take_offsets);
        assert_eq!(placement.track_id, 42);
        assert_eq!(placement.start_tick, 1_920);
        assert_eq!(read(take), PLACED_TAKE_SAMPLES);
        assert!(!source.exists());
        assert!(!manifest_path_for(&source).exists());
        assert!(
            recover_orphans_with_persisted(&journal_dir, &recovered, &[]).is_empty(),
            "restart must not duplicate the take"
        );
    }

    #[test]
    fn failed_placement_stage_keeps_the_take_and_all_parts_for_retry() {
        for prepared in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let journal_dir = dir.path().join("journal");
            let recovered = dir.path().join("recovered");
            let (source, mut record) = prepared_take_fixture(dir.path());
            if !prepared {
                // Model the other publication path: the finalized WAV is
                // outside the journal, with more than one valid WAV part.
                record.published_path = dir.path().join("Published.wav");
                std::fs::copy(&source, &record.published_path).unwrap();
                let part2 = journal_part_path(&source, 2);
                std::fs::copy(&source, &part2).unwrap();
                record.parts.push(part2);
                write_manifest(&source, &record).unwrap();
            }
            let original_bytes = std::fs::read(manifest_path_for(&source)).unwrap();
            let output_name = record.published_path.file_name().unwrap();
            let stage_calls = std::cell::Cell::new(0);
            let found = recover_orphans_inner(&journal_dir, &recovered, &[], |path, _| {
                stage_calls.set(stage_calls.get() + 1);
                assert_eq!(path, manifest_path_for(&recovered.join(output_name)));
                assert!(!recovered.join(output_name).exists());
                Err(io::Error::other("injected placement write failure"))
            });
            assert_eq!(stage_calls.get(), 1);
            assert!(found.is_empty(), "don't return an unplaced WAV");
            assert!(std::fs::read_dir(&recovered).unwrap().next().is_none());
            assert_eq!(
                std::fs::read(manifest_path_for(&source)).unwrap(),
                original_bytes,
                "original placement stays byte-for-byte intact"
            );
            for part in &record.parts {
                assert_eq!(read(part), PLACED_TAKE_SAMPLES);
            }
            assert_eq!(read(&record.published_path), PLACED_TAKE_SAMPLES);

            let retried = recover_orphans_with_persisted(&journal_dir, &recovered, &[]);
            assert_eq!(retried, [recovered.join(output_name)]);
            let take = &retried[0];
            let placement = read_manifest(&manifest_path_for(take)).unwrap();
            assert_eq!(placement.track_id, record.track_id);
            assert_eq!(placement.start_tick, record.start_tick);
            assert_eq!(placement.sample_rate, record.sample_rate);
            assert_eq!(placement.project_path, record.project_path);
            assert_eq!(placement.loop_span, record.loop_span);
            assert_eq!(placement.take_offsets, record.take_offsets);
            if prepared {
                assert_eq!(placement.published_path, *take);
            } else {
                assert_eq!(
                    std::fs::read(manifest_path_for(take)).unwrap(),
                    original_bytes
                );
                assert_eq!(read(&record.published_path), PLACED_TAKE_SAMPLES);
            }
            assert_eq!(read(take), PLACED_TAKE_SAMPLES);
            assert!(!manifest_path_for(&source).exists());
            assert!(record.parts.iter().all(|part| !part.exists()));
            assert!(recover_orphans_with_persisted(&journal_dir, &recovered, &[]).is_empty());
        }
    }

    #[test]
    fn recovery_does_not_overwrite_a_wav_or_sidecar_that_wins_the_publication_race() {
        for wave_collision in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let journal_dir = dir.path().join("journal");
            let recovered = dir.path().join("recovered");
            let (source, _) = prepared_take_fixture(dir.path());
            let original_name = recovered.join(source.file_name().unwrap());
            let sidecar = manifest_path_for(&original_name);
            let collided_with = if wave_collision {
                &original_name
            } else {
                &sidecar
            };
            let moved = recover_orphans_inner(&journal_dir, &recovered, &[], |path, bytes| {
                let staged = stage_recovered_manifest(path, bytes)?;
                if path == sidecar {
                    // The basename was free when we picked it, but another
                    // writer claims one of the final names before commit.
                    std::fs::write(collided_with, b"earlier file")?;
                }
                Ok(staged)
            });
            assert_eq!(std::fs::read(collided_with).unwrap(), b"earlier file");
            assert_eq!(moved.len(), 1);
            let target = &moved[0];
            assert_ne!(target, &original_name);
            if wave_collision {
                assert!(!sidecar.exists(), "no unmatched placement file");
            } else {
                assert!(!original_name.exists(), "the unmatched WAV was rolled back");
            }
            let record = read_manifest(&manifest_path_for(target)).unwrap();
            assert_eq!(record.published_path, *target);
            assert_eq!(record.track_id, 42);
            assert_eq!(record.start_tick, 1_920);
            assert_eq!(read(target), PLACED_TAKE_SAMPLES);
            assert!(!source.exists());
            assert!(!manifest_path_for(&source).exists());
            assert!(recover_orphans_with_persisted(&journal_dir, &recovered, &[]).is_empty());
        }
    }

    #[test]
    fn manifest_path_derivation_round_trips() {
        // `take.manifest.json` must map back to `take.wav`, not
        // `take.manifest.wav` (what a plain `with_extension("wav")` yields).
        assert_eq!(
            journal_path_for_manifest(Path::new("take.manifest.json")),
            PathBuf::from("take.wav")
        );
        assert_eq!(
            journal_path_for_manifest(Path::new("/tmp/journal/take.manifest.json")),
            PathBuf::from("/tmp/journal/take.wav")
        );
        let journal = Path::new("Vox 1-2-3.part2.wav");
        let manifest = manifest_path_for(journal);
        assert_eq!(manifest, PathBuf::from("Vox 1-2-3.part2.manifest.json"));
        assert_eq!(journal_path_for_manifest(&manifest), journal);
    }

    #[test]
    fn rolled_part_lease_excludes_other_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("take.part2.wav");
        let lease = acquire_part_lease(&part).expect("first lease is taken");
        assert!(
            acquire_part_lease(&part).is_none(),
            "a held rolled-part lease blocks a second session"
        );
        std::fs::write(&part, b"audio").unwrap();
        drop(lease);
        assert!(
            acquire_part_lease(&part).is_some(),
            "dropping the lease frees the part (the file exists, so its lock sidecar stays)"
        );
    }

    /// A published take plus journal parts and a manifest, ready for
    /// `recover_orphans` variants. Returns the paths that matter.
    fn published_take_fixture(dir: &Path) -> (PathBuf, PathBuf, Vec<PathBuf>) {
        let journal_dir = dir.join("journal");
        let recordings = dir.join("Recordings");
        std::fs::create_dir_all(&journal_dir).unwrap();
        std::fs::create_dir_all(&recordings).unwrap();
        let published = recordings.join("Vox 123.wav");
        std::fs::write(&published, b"published").unwrap();
        let part1 = journal_dir.join("Vox 999-1-0.wav");
        let part2 = journal_dir.join("Vox 999-1-0.part2.wav");
        std::fs::write(&part1, b"part one").unwrap();
        std::fs::write(&part2, b"part two").unwrap();
        let manifest = RecordingManifest {
            published_path: published.clone(),
            track_id: 42,
            start_tick: 1920,
            sample_rate: 8_000,
            loop_span: None,
            take_offsets: vec![0.0],
            project_path: None,
            parts: vec![part1.clone(), part2.clone()],
        };
        write_manifest(&part1, &manifest).unwrap();
        (journal_dir, published, vec![part1, part2])
    }

    #[test]
    fn recovery_leaves_a_published_take_already_in_the_snapshot() {
        // The latest recovery snapshot already references the published
        // WAV: startup recovery must not move it to Recovered Takes from
        // underneath the project that snapshot is about to restore. The
        // redundant manifest/journal copies are released instead.
        let dir = tempfile::tempdir().unwrap();
        let (journal_dir, published, parts) = published_take_fixture(dir.path());
        let recovered = dir.path().join("recovered");

        let moved = recover_orphans_with_persisted(
            &journal_dir,
            &recovered,
            std::slice::from_ref(&published),
        );
        assert!(moved.is_empty(), "nothing is recovered: {moved:?}");
        assert!(published.exists(), "published file stays in place");
        assert!(
            !manifest_path_for(&parts[0]).exists(),
            "consumed manifest removed"
        );
        for part in &parts {
            assert!(!part.exists(), "journal copy {} released", part.display());
        }
    }

    #[test]
    fn recovery_skips_a_manifest_whose_rolled_part_is_live() {
        // While any journal part's lease is held by a live session, the
        // published take must not be moved out from under it.
        let dir = tempfile::tempdir().unwrap();
        let (journal_dir, published, parts) = published_take_fixture(dir.path());
        let recovered = dir.path().join("recovered");
        let lease = acquire_part_lease(&parts[1]).expect("rolled part lease");

        let moved = recover_orphans(&journal_dir, &recovered);
        assert!(
            moved.is_empty(),
            "live-owned take is not recovered: {moved:?}"
        );
        assert!(published.exists(), "published file left alone");
        assert!(manifest_path_for(&parts[0]).exists(), "manifest kept");

        drop(lease);
        let moved = recover_orphans(&journal_dir, &recovered);
        assert_eq!(moved.len(), 1, "once released, the take is recovered");
        assert!(published.exists(), "published original is never moved");
        for part in &parts {
            assert!(!part.exists(), "journal part {} consumed", part.display());
        }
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

    /// A journal whose "writer" is the test: nothing drains the queue
    /// until the test receives from `rx`.
    fn stalled_journal(dir: &Path) -> (TakeJournal, mpsc::Receiver<Message>) {
        let (tx, rx) = mpsc::sync_channel::<Message>(QUEUE_DEPTH);
        let (_err_tx, err_rx) = mpsc::channel::<String>();
        let journal = TakeJournal {
            tx: Some(tx),
            err_rx,
            writer: None,
            shared: std::sync::Arc::new(Shared::default()),
            path: dir.join("q.wav"),
            sent: 0,
            captured: 0,
            dead: false,
            reclaimed: false,
            test_pending: Vec::new(),
            test_cursor: 0,
        };
        (journal, rx)
    }

    #[test]
    fn slow_disk_backpressure_is_byte_bounded_and_loses_nothing() {
        use std::sync::atomic::Ordering;
        let dir = tempfile::tempdir().unwrap();
        let (mut journal, rx) = stalled_journal(dir.path());
        // An hour-long backlog worth 40 chunks arrives at once: only
        // QUEUE_DEPTH chunks are copied and queued (≤ 4 MiB), the rest
        // stays pending in the take.
        let take: Vec<f32> = (0..40 * CHUNK_SAMPLES).map(|i| i as f32).collect();
        assert!(journal.sync(&take).is_none());
        assert_eq!(journal.sent(), QUEUE_DEPTH * CHUNK_SAMPLES);
        assert_eq!(
            journal.shared.in_flight.load(Ordering::Acquire),
            QUEUE_DEPTH
        );
        // A full queue is not an error and copies nothing new.
        assert!(journal.sync(&take).is_none());
        assert_eq!(journal.sent(), QUEUE_DEPTH * CHUNK_SAMPLES);
        // The writer catches up by 3 chunks: exactly 3 more go out.
        for _ in 0..3 {
            let Ok(Message::Append(chunk)) = rx.recv() else {
                panic!("append expected")
            };
            assert_eq!(chunk.len(), CHUNK_SAMPLES);
            journal.shared.in_flight.fetch_sub(1, Ordering::AcqRel);
        }
        assert!(journal.sync(&take).is_none());
        assert_eq!(journal.sent(), (QUEUE_DEPTH + 3) * CHUNK_SAMPLES);
        // Everything eventually arrives, in order.
        let mut received = 3 * CHUNK_SAMPLES;
        while received < take.len() {
            while let Ok(Message::Append(chunk)) = rx.try_recv() {
                assert_eq!(chunk[0], received as f32, "in order, no gap");
                received += chunk.len();
                journal.shared.in_flight.fetch_sub(1, Ordering::AcqRel);
            }
            assert!(journal.sync(&take).is_none());
        }
        assert_eq!(journal.sent(), take.len());
        // Writer gone: reported once, nothing claims to be sent.
        drop(rx);
        let mut more = take.clone();
        more.push(1.0);
        assert!(journal.sync(&more).is_some());
        assert!(journal.sync(&more).is_none(), "reported once");
    }

    #[test]
    fn written_and_durable_counters_track_the_writer() {
        let dir = tempfile::tempdir().unwrap();
        let mut journal = TakeJournal::start(dir.path(), "Take", 8_000).unwrap();
        let take = vec![0.25_f32; 3 * CHUNK_SAMPLES + 10];
        assert!(journal.sync(&take).is_none());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while journal.progress().4 < take.len() as u64 {
            assert!(
                std::time::Instant::now() < deadline,
                "writer never caught up"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let (captured, queued, written, patched, durable) = journal.progress();
        assert_eq!(captured, take.len());
        assert_eq!(queued, captured);
        assert_eq!(written, take.len() as u64);
        assert_eq!(patched, written, "every written sample is header-covered");
        assert_eq!(durable, patched, "the idle writer synchronized the take");
        let path = journal.close_keep();
        assert_eq!(read(&path).len(), take.len());
    }

    #[test]
    fn dropping_a_journal_never_waits_for_a_stalled_writer() {
        let dir = tempfile::tempdir().unwrap();
        let (journal, rx) = stalled_journal(dir.path());
        // The test holds the receiver (a writer stuck on a dead disk);
        // dropping the journal must still return at once.
        let started = std::time::Instant::now();
        drop(journal);
        assert!(started.elapsed() < std::time::Duration::from_millis(100));
        drop(rx);
        // A real journal dropped mid-take removes its file on its own.
        let mut journal = TakeJournal::start(dir.path(), "Gone", 8_000).unwrap();
        journal.sync(&vec![0.5; 4 * CHUNK_SAMPLES]);
        let path = journal.path().to_path_buf();
        drop(journal);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while path.exists() || path.with_extension("lock").exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "journal not cleaned up"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn writer_failure_is_reported_through_the_take() {
        let dir = tempfile::tempdir().unwrap();
        let (mut journal, rx) = stalled_journal(dir.path());
        // The writer thread dies (disk failure / panic): its receiver goes.
        drop(rx);
        let error = journal.sync(&[0.5, 0.5]);
        assert!(
            error.as_deref().is_some_and(|e| e.contains("journal")),
            "{error:?}"
        );
    }

    #[test]
    fn concurrent_recovery_publishes_every_take_exactly_once() {
        let dir = tempfile::tempdir().unwrap();
        let journal_dir = dir.path().join("journal");
        let recovered = dir.path().join("recovered");
        std::fs::create_dir_all(&journal_dir).unwrap();
        let mut expected = Vec::new();
        for i in 0..12 {
            // Four recoverers race over the same journals.
            let path = journal_dir.join(format!("Vox {i}-1.wav"));
            expected.push(crashed_journal(&path, 3 + i, 0));
        }
        let workers: Vec<_> = (0..4)
            .map(|_| {
                let (j, r) = (journal_dir.clone(), recovered.clone());
                std::thread::spawn(move || recover_orphans(&j, &r))
            })
            .collect();
        let mut moved: Vec<PathBuf> = workers
            .into_iter()
            .flat_map(|w| w.join().unwrap())
            .collect();
        moved.sort();
        assert_eq!(moved.len(), 12, "each journal recovered once: {moved:?}");
        let mut lengths: Vec<usize> = moved.iter().map(|p| read(p).len()).collect();
        lengths.sort_unstable();
        let mut want: Vec<usize> = expected.iter().map(Vec::len).collect();
        want.sort_unstable();
        assert_eq!(lengths, want, "no take lost or duplicated");
        let leftovers: Vec<_> = std::fs::read_dir(&journal_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert!(
            leftovers.is_empty(),
            "journals and locks cleaned: {leftovers:?}"
        );
    }
}
