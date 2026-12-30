//! Crash-recovery snapshots of unsaved edits.
//!
//! Each running session owns one `session-<pid>-<nonce>.json` file in the
//! recovery folder and holds an OS lock on its `.lock` sidecar. A
//! snapshot whose lock nobody holds belongs to a session that crashed (or
//! was killed): the next launch offers it for restore. A clean exit or a
//! save that leaves nothing unsaved deletes the session's snapshot.
//!
//! Snapshots are serialized and written on a worker thread, at most one
//! at a time, so a large project never stalls the caller.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::thread::JoinHandle;
use std::time::SystemTime;

use crate::FileStamp;
use daw_core::Project;
use daw_core::file_io::write_atomically;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Seconds between periodic snapshots while the project has unsaved edits.
pub const SNAPSHOT_INTERVAL_SECS: f64 = 10.0;

/// What a recovery file holds: the unsaved project and the file it was
/// opened from or last saved to, if any.
#[derive(Serialize, Deserialize)]
pub struct RecoverySnapshot {
    pub origin: Option<PathBuf>,
    /// The origin file's modification time (nanoseconds since the Unix
    /// epoch) when this session last opened or saved it. Kept as a fallback
    /// for snapshots written by older versions that have no content stamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_modified: Option<u64>,
    /// Content identity from opening or saving, never from the later autosave tick.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_stamp: Option<FileStamp>,
    pub project: Project,
}

impl RecoverySnapshot {
    /// Whether somebody else changed the origin file since the session that
    /// wrote this snapshot last read or saved it, so restoring over it and
    /// saving would replace newer work.
    #[must_use]
    pub fn origin_changed_on_disk(&self) -> bool {
        if let (Some(origin), Some(stamp)) = (&self.origin, self.origin_stamp) {
            return !stamp.still_matches(origin);
        }
        match (&self.origin, self.origin_modified) {
            (Some(origin), Some(recorded)) => {
                file_modified_nanos(origin).is_some_and(|now| now != recorded)
            }
            _ => false,
        }
    }
}

/// A file's modification time in nanoseconds since the Unix epoch.
#[must_use]
pub fn file_modified_nanos(path: &Path) -> Option<u64> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let since = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
    u64::try_from(since.as_nanos()).ok()
}

/// Whether this build can open the snapshot at `path`. Snapshots written
/// by a newer OverDAW are left alone for that version to offer.
fn snapshot_version_supported(path: &Path) -> bool {
    #[derive(Deserialize)]
    struct Probe {
        project: ProbeProject,
    }
    #[derive(Deserialize)]
    struct ProbeProject {
        #[serde(default)]
        format_version: u32,
    }
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Probe>(&bytes).ok())
        .is_none_or(|probe| probe.project.format_version <= daw_core::CURRENT_FORMAT_VERSION)
}

/// Why a recovery snapshot could not be restored.
#[derive(Debug)]
pub enum ReadSnapshotError {
    /// The file could not be read or parsed.
    Unreadable(std::io::Error),
    /// The snapshot was written by a newer OverDAW.
    TooNew { found: u32, current: u32 },
}

impl std::fmt::Display for ReadSnapshotError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreadable(err) => write!(f, "Could not read recovery snapshot: {err}"),
            Self::TooNew { found, current } => write!(
                f,
                "Recovery snapshot requires a newer version of OverDAW \
                 (format_version {found}, current {current})"
            ),
        }
    }
}

impl std::error::Error for ReadSnapshotError {}

/// Reads the snapshot at `path` for restore. The project still needs the
/// usual repairs (`Project::sanitized_with_report`) before use.
pub fn read_snapshot(path: &Path) -> Result<RecoverySnapshot, ReadSnapshotError> {
    let snapshot = std::fs::read(path)
        .and_then(|data| {
            serde_json::from_slice::<RecoverySnapshot>(&data).map_err(std::io::Error::other)
        })
        .map_err(ReadSnapshotError::Unreadable)?;
    if snapshot.project.format_version > daw_core::CURRENT_FORMAT_VERSION {
        return Err(ReadSnapshotError::TooNew {
            found: snapshot.project.format_version,
            current: daw_core::CURRENT_FORMAT_VERSION,
        });
    }
    Ok(snapshot)
}

/// This session's recovery file, and the crashed session's snapshot
/// waiting for the user's decision, if there is one.
pub struct RecoveryStore {
    path: PathBuf,
    previous: Option<PathBuf>,
    /// Project name and save time of the previous session's snapshot, read
    /// once at discovery so a dialog never re-parses JSON per frame.
    previous_name: Option<String>,
    previous_saved_at: Option<SystemTime>,
    _session_lock: Option<File>,
    previous_lock: Option<File>,
    /// When the next periodic snapshot is due, on the caller's clock.
    next_save: f64,
    /// Background serialize-and-write of the latest snapshot. At most one
    /// runs at a time.
    writer: Option<JoinHandle<std::io::Result<[u8; 32]>>>,
    digest: Option<[u8; 32]>,
    /// The project as last written, so an unchanged (but still unsaved)
    /// project is not re-serialized on every tick. Cheap: tracks are
    /// shared copy-on-write with the live project.
    last_written: Option<Project>,
}

impl RecoveryStore {
    /// Opens the recovery folder in the OverDAW data directory (see
    /// [`crate::data_dir`]). `None` when it cannot be created or locked.
    #[must_use]
    pub fn discover() -> Option<Self> {
        Self::discover_in(&crate::data_dir()?.join("Recovery"))
    }

    /// Opens `dir` as the recovery folder: removes lock files left by
    /// sessions whose snapshot is gone, picks the newest snapshot no live
    /// session holds as the previous one (and locks it, so a second window
    /// cannot offer it too), and creates and locks this session's file name.
    #[must_use]
    pub fn discover_in(dir: &Path) -> Option<Self> {
        std::fs::create_dir_all(dir).ok()?;
        remove_orphaned_locks(dir);
        let previous = std::fs::read_dir(dir)
            .ok()
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter(|entry| {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                name.starts_with("session-") && name.ends_with(".json")
            })
            .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
            .filter(|(_, path)| snapshot_version_supported(path))
            .filter_map(|(modified, path)| {
                let lock = recovery_lock(&path)?;
                Some((modified, (path, lock)))
            })
            .max_by_key(|(modified, _)| *modified)
            .map(|(modified, (path, lock))| (modified, path, lock));
        let (previous, previous_lock, previous_saved_at) = match previous {
            Some((modified, path, lock)) => (Some(path), Some(lock), Some(modified)),
            None => (None, None, None),
        };
        // Read the snapshot once, here at discovery, to learn which project it
        // belongs to; the dialog only shows the cached name and timestamp.
        let previous_name = previous.as_deref().and_then(|path| {
            let bytes = std::fs::read(path).ok()?;
            serde_json::from_slice::<RecoverySnapshot>(&bytes)
                .ok()
                .map(|snapshot| snapshot.project.name)
        });
        let nonce = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_nanos();
        let path = dir.join(format!("session-{}-{nonce}.json", std::process::id()));
        let session_lock = recovery_lock(&path)?;
        Some(Self {
            _session_lock: Some(session_lock),
            previous_lock,
            path,
            previous,
            previous_name,
            previous_saved_at,
            next_save: 0.0,
            writer: None,
            digest: None,
            last_written: None,
        })
    }

    /// A store writing to `path`, with `previous` pending restore, that
    /// takes no file locks. For tests and tools that manage their own files.
    #[must_use]
    pub fn unlocked(path: PathBuf, previous: Option<PathBuf>) -> Self {
        Self {
            path,
            previous,
            previous_name: None,
            previous_saved_at: None,
            _session_lock: None,
            previous_lock: None,
            next_save: 0.0,
            writer: None,
            digest: None,
            last_written: None,
        }
    }

    /// This session's snapshot file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The crashed session's snapshot, while the user has not chosen to
    /// restore or discard it.
    #[must_use]
    pub fn previous(&self) -> Option<&Path> {
        self.previous.as_deref()
    }

    /// The project name stored in the previous snapshot.
    #[must_use]
    pub fn previous_name(&self) -> Option<&str> {
        self.previous_name.as_deref()
    }

    /// When the previous snapshot was written.
    #[must_use]
    pub fn previous_saved_at(&self) -> Option<SystemTime> {
        self.previous_saved_at
    }

    /// Stops offering the previous snapshot. Its file and lock stay until
    /// [`Self::release_previous_lock`], so a restore can keep the old file
    /// until the restored state is safely written again.
    pub fn forget_previous(&mut self) {
        self.previous = None;
    }

    /// Discards the previous snapshot: stops offering it and deletes it.
    pub fn discard_previous(&mut self) {
        if let Some(path) = self.previous.take() {
            let _ = std::fs::remove_file(path);
        }
    }

    /// Releases the lock on the previous snapshot's file.
    pub fn release_previous_lock(&mut self) {
        self.previous_lock.take();
    }

    /// Whether this session still holds the previous snapshot's lock.
    #[must_use]
    pub fn holds_previous_lock(&self) -> bool {
        self.previous_lock.is_some()
    }

    /// Media files the previous session's snapshot already references
    /// (clip/take paths and sampler/drum-rack samples, relative ones
    /// resolved against the snapshot's origin project folder). Startup
    /// recording recovery uses this to avoid moving a published take out
    /// from underneath the snapshot it is about to offer for restore.
    #[must_use]
    pub fn previous_media_paths(&self) -> Vec<PathBuf> {
        let Some(previous) = self.previous.as_deref() else {
            return Vec::new();
        };
        let Ok(bytes) = std::fs::read(previous) else {
            return Vec::new();
        };
        let Ok(snapshot) = serde_json::from_slice::<RecoverySnapshot>(&bytes) else {
            return Vec::new();
        };
        let folder = snapshot
            .origin
            .as_deref()
            .and_then(|origin| origin.parent())
            .map(Path::to_path_buf);
        let mut paths: Vec<PathBuf> = Vec::new();
        let mut push = |reference: &str| {
            let path = Path::new(reference);
            let resolved = if path.is_relative() && !crate::paths::is_foreign_absolute(reference) {
                folder
                    .as_ref()
                    .map_or_else(|| path.to_path_buf(), |folder| folder.join(path))
            } else {
                path.to_path_buf()
            };
            if !paths.contains(&resolved) {
                paths.push(resolved);
            }
        };
        for track in &snapshot.project.tracks {
            for clip in track.media_clips() {
                push(&clip.file_path);
                for take in &clip.takes {
                    push(&take.file_path);
                }
            }
        }
        for sample in daw_engine::sample_refs::project_sample_paths(&snapshot.project) {
            push(&sample);
        }
        paths
    }

    /// Whether a snapshot write is still running.
    #[must_use]
    pub fn is_writing(&self) -> bool {
        self.writer.is_some()
    }

    /// Whether a snapshot of some state was started and has not failed
    /// or been cleared since.
    #[must_use]
    pub fn has_written(&self) -> bool {
        self.last_written.is_some()
    }

    /// Whether the periodic snapshot is due at `now`.
    #[must_use]
    pub fn is_due(&self, now: f64) -> bool {
        now >= self.next_save
    }

    /// Schedules the next periodic snapshot [`SNAPSHOT_INTERVAL_SECS`] after `now`.
    pub fn schedule_next(&mut self, now: f64) {
        self.next_save = now + SNAPSHOT_INTERVAL_SECS;
    }

    /// Makes the next snapshot due at `now`, and forgets what was last
    /// written so it is written again even if the project did not change
    /// (for example after Save As changed the snapshot's origin).
    pub fn rewrite_at(&mut self, now: f64) {
        self.last_written = None;
        self.next_save = now;
    }

    /// Makes a snapshot due immediately.
    pub fn make_due(&mut self) {
        self.next_save = 0.0;
    }

    /// Whether the snapshot file on disk holds exactly `project`: the
    /// last written state matches and the file still holds the bytes we wrote.
    #[must_use]
    pub fn matches(&self, project: &Project) -> bool {
        self.writer.is_none()
            && self
                .last_written
                .as_ref()
                .is_some_and(|last| !daw_core::unsaved_change(last, project))
            && self.path.is_file()
            && self
                .digest
                .is_some_and(|hash| FileStamp::matches_digest(&self.path, hash))
    }

    /// Starts writing `project` (opened from or saved to `origin`, whose
    /// contents were then `origin_stamp`) as this session's
    /// snapshot on a worker thread. Returns [`std::io::ErrorKind::WouldBlock`]
    /// until the previous write is collected by [`Self::reap`]. If the
    /// thread cannot start, nothing is remembered as written, so the next
    /// attempt retries the same state.
    pub fn start_write(
        &mut self,
        origin: Option<PathBuf>,
        origin_stamp: Option<FileStamp>,
        project: &Project,
    ) -> std::io::Result<()> {
        if self.writer.is_some() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "collect the outstanding recovery write first",
            ));
        }
        self.last_written = Some(project.clone());
        let mut backup_project = project.clone();
        backup_project.sanitize_floats_for_save();
        let backup = RecoverySnapshot {
            origin,
            origin_modified: origin_stamp.and_then(|stamp| stamp.modified()),
            origin_stamp,
            project: backup_project,
        };
        let path = self.path.clone();
        let spawned = std::thread::Builder::new()
            .name("overdaw-recovery".into())
            .spawn(move || {
                if let Some(dir) = path.parent() {
                    std::fs::create_dir_all(dir)?;
                }
                let bytes = serde_json::to_vec(&backup)?;
                write_atomically(&path, &bytes, true)?;
                Ok(Sha256::digest(&bytes).into())
            });
        match spawned {
            Ok(handle) => {
                self.writer = Some(handle);
                Ok(())
            }
            Err(err) => {
                self.last_written = None;
                Err(err)
            }
        }
    }

    /// Collects a finished snapshot write, or waits for it with `block`.
    /// `None` when no write was collected. A failed or panicked write
    /// returns its error and is forgotten, so the next tick retries the
    /// state instead of assuming it landed.
    pub fn reap(&mut self, block: bool) -> Option<std::io::Result<()>> {
        let handle = self.writer.take_if(|h| block || h.is_finished())?;
        let result = handle
            .join()
            .unwrap_or_else(|_| Err(std::io::Error::other("recovery writer panicked")));
        if result.is_err() {
            self.last_written = None;
        }
        Some(result.map(|hash| self.digest = Some(hash)))
    }

    /// Deletes this session's snapshot, after letting an in-flight write
    /// land (it would re-create the file otherwise).
    pub fn clear(&mut self) {
        if let Some(handle) = self.writer.take() {
            let _ = handle.join();
        }
        let _ = std::fs::remove_file(&self.path);
        self.last_written = None;
    }
}

/// Deletes lock files left by sessions whose snapshot is gone (clean exits, discarded or
/// restored snapshots). A lock another running session still holds is left alone.
fn remove_orphaned_locks(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for path in entries.filter_map(Result::ok).map(|entry| entry.path()) {
        let is_lock = path.extension().is_some_and(|ext| ext == "lock")
            && path
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("session-"));
        if is_lock && !path.with_extension("json").exists() && recovery_lock(&path).is_some() {
            // The handle above was dropped, releasing the lock, before the delete.
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Takes the OS lock on `snapshot`'s `.lock` sidecar. `None` when another
/// live process (or this one) already holds it.
fn recovery_lock(snapshot: &Path) -> Option<File> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .read(true)
        .open(snapshot.with_extension("lock"))
        .ok()?;
    file.try_lock().ok()?;
    Some(file)
}

/// Formats a snapshot time as `YYYY-MM-DD HH:MM` (UTC) without a date library.
#[must_use]
pub fn format_snapshot_time(at: SystemTime) -> String {
    let secs = at
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs()) as i64;
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    // Civil-from-days conversion (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!(
        "{year:04}-{m:02}-{d:02} {:02}:{:02}",
        tod / 3_600,
        (tod % 3_600) / 60
    )
}

#[cfg(test)]
mod tests;
