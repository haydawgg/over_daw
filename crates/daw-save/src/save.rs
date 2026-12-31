//! Writing a project file without blocking the caller.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::thread::JoinHandle;

use daw_core::Project;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::paths::{check_destination, prepare_for_save};
use crate::recovery::file_modified_nanos;

/// What a song file held when this session last read or wrote it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileStamp {
    modified: Option<u64>,
    len: u64,
    // Persisted in recovery snapshots, so this fingerprint must stay stable across builds.
    sha256: [u8; 32],
}

impl FileStamp {
    /// Content check for recovery and rollback. Unlike a save conflict
    /// check, a missing or unreadable file can never be a match.
    pub(crate) fn matches_digest(path: &Path, digest: [u8; 32]) -> bool {
        Self::read(path).is_some_and(|current| current.sha256 == digest)
    }

    /// Reads the state of the file at `path`, or `None` when it cannot be
    /// read. Take it before loading the file: a change made in between then
    /// counts as somebody else's.
    #[must_use]
    pub fn read(path: &Path) -> Option<Self> {
        let modified = file_modified_nanos(path);
        let mut file = std::fs::File::open(path).ok()?;
        let mut hasher = Sha256::new();
        let mut buffer = vec![0_u8; 1 << 16];
        let mut len = 0;
        loop {
            let read = file.read(&mut buffer).ok()?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
            len += read as u64;
        }
        Some(Self {
            modified,
            len,
            sha256: hasher.finalize().into(),
        })
    }

    /// The file's modification time in nanoseconds since the Unix epoch.
    #[must_use]
    pub fn modified(&self) -> Option<u64> {
        self.modified
    }

    /// Whether the file at `path` still holds what this stamp describes. A
    /// new modification time alone (a sync client touching the file) does
    /// not count as a change, and neither does a file that is gone.
    #[must_use]
    pub fn still_matches(&self, path: &Path) -> bool {
        // Equal size and timestamp are not proof of equal contents: a
        // sync client can preserve both and coarse filesystems can give
        // two successive saves the same timestamp. Compare the bytes'
        // stamp while the cooperating writer lock is held.
        if std::fs::metadata(path).is_err() {
            // Only a file known to be gone. One that cannot be looked up
            // (no permission, a drive that dropped out) may still be there.
            return matches!(path.try_exists(), Ok(false));
        }
        Self::read(path).is_some_and(|now| (now.len, now.sha256) == (self.len, self.sha256))
    }
}

/// A scoped cooperating write transaction. Explicitly unlock even on early
/// return or unwind: merely closing one Unix descriptor can leave its flock
/// held by a retained duplicate (for example a concurrent fork before exec).
#[derive(Debug)]
pub struct ProjectWriteGuard(std::fs::File);

impl Drop for ProjectWriteGuard {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// Lock all cooperating OverDAW writers for this destination through the
/// conflict check, companion preparation, atomic publication and new stamp.
/// Lock a stable sidecar, not the song inode that atomic replacement changes.
/// Its empty file is intentionally retained; unlinking it could let two
/// processes lock different inodes. The OS releases the lock on close/crash.
/// External applications that do not take this lock are not serialized.
pub fn lock_project_write(path: &Path) -> std::io::Result<ProjectWriteGuard> {
    let file = project_write_lock_file(path)?;
    file.lock()?;
    Ok(ProjectWriteGuard(file))
}

/// Same cooperating write lock, without waiting on an in-flight save. Use
/// for UI/MCP journal editing: the musician can retry after Save As finishes.
pub fn try_lock_project_write(path: &Path) -> std::io::Result<ProjectWriteGuard> {
    let file = project_write_lock_file(path)?;
    match file.try_lock() {
        Ok(()) => Ok(ProjectWriteGuard(file)),
        Err(std::fs::TryLockError::WouldBlock) => Err(std::io::Error::new(
            std::io::ErrorKind::WouldBlock,
            "project write lock is held by another transaction",
        )),
        Err(std::fs::TryLockError::Error(err)) => Err(err),
    }
}

/// Resolve symlinks on an existing project file (or its parent directory for
/// a new file) so cooperating lock sidecars identify the same target song.
#[must_use]
pub fn canonical_project_path(path: &Path) -> PathBuf {
    if let Ok(real) = std::fs::canonicalize(path) {
        return real;
    }
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
        let dir = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        if let Ok(real_dir) = std::fs::canonicalize(dir) {
            return real_dir.join(name);
        }
    }
    path.to_path_buf()
}

fn project_write_lock_file(path: &Path) -> std::io::Result<std::fs::File> {
    let canonical = canonical_project_path(path);
    let mut lock_name = canonical.as_os_str().to_owned();
    lock_name.push(".write.lock");
    let lock_path = PathBuf::from(lock_name);
    if std::fs::symlink_metadata(&lock_path).is_ok_and(|meta| !meta.is_file()) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "project write lock path is not a regular file",
        ));
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    opts.open(&lock_path)
}

/// What a save does with a file that is already at the destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Existing {
    /// Fail.
    Refuse,
    /// Write over it.
    Replace,
    /// Write over it only if it is still the version this session knows.
    /// Otherwise nothing is written and [`SaveOutcome::changed_on_disk`] is set.
    ReplaceKnown(FileStamp),
    /// Copy it to a new name in the same folder first, then write over it.
    KeepCopy,
}

/// A project save whose file write may still be running.
///
/// [`SaveJob::start`] makes the project's paths relative on the calling
/// thread (cheap: tracks are shared copy-on-write), then checks the
/// destination and serializes, writes and fsyncs either on an
/// `overdaw-save` thread or right away. The project as it was when the
/// save started is kept as [`SaveOutcome::snapshot`], which the caller
/// makes its saved baseline once the write succeeds, so edits made while
/// the file was being written stay unsaved.
pub struct SaveJob {
    writer: Writer,
    path: PathBuf,
    snapshot: Project,
}

/// How a [`SaveJob`] ended.
pub struct SaveOutcome {
    /// Where the project was written.
    pub path: PathBuf,
    /// The project exactly as written, with its paths still absolute.
    pub snapshot: Project,
    /// Whether the file was written.
    pub result: std::io::Result<()>,
    /// The file as written, for the next save's [`Existing::ReplaceKnown`].
    pub stamp: Option<FileStamp>,
    /// The save was refused because somebody else changed the file.
    pub changed_on_disk: bool,
    /// Where [`Existing::KeepCopy`] put the version that was replaced.
    pub kept_copy: Option<PathBuf>,
}

#[derive(Default)]
struct Written {
    stamp: Option<FileStamp>,
    kept_copy: Option<PathBuf>,
}

/// A failed write, and whether it failed because the file was changed by
/// somebody else.
struct WriteError {
    error: std::io::Error,
    changed_on_disk: bool,
}

impl From<std::io::Error> for WriteError {
    fn from(error: std::io::Error) -> Self {
        Self {
            error,
            changed_on_disk: false,
        }
    }
}

type WriteResult = Result<Written, WriteError>;

enum Writer {
    Thread(JoinHandle<WriteResult>),
    /// Written in the foreground (or the thread could not be started).
    Done(WriteResult),
}

fn write_project(project: &Project, path: &Path, existing: Existing) -> WriteResult {
    let mut kept_copy = None;
    match existing {
        Existing::ReplaceKnown(known) if !known.still_matches(path) => {
            return Err(WriteError {
                error: std::io::Error::other("the song file changed since it was opened"),
                changed_on_disk: true,
            });
        }
        Existing::KeepCopy if path.exists() => kept_copy = Some(copy_beside(path)?),
        _ => {}
    }
    project.save_to_file_with_overwrite(path, existing != Existing::Refuse)?;
    Ok(Written {
        stamp: FileStamp::read(path),
        kept_copy,
    })
}

/// Copies `path` to the first free "name (other version).ext" beside it.
fn copy_beside(path: &Path) -> std::io::Result<PathBuf> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let (stem, extension) = match name.find(".overdaw") {
        Some(at) if at > 0 => name.split_at(at),
        _ => match name.rfind('.') {
            Some(at) if at > 0 => name.split_at(at),
            _ => (name.as_ref(), ""),
        },
    };
    for number in 1..1000 {
        let suffix = if number == 1 {
            " (other version)".to_owned()
        } else {
            format!(" (other version {number})")
        };
        let copy = path.with_file_name(format!("{stem}{suffix}{extension}"));
        match std::fs::File::create_new(&copy) {
            Ok(mut file) => {
                let copied = std::fs::File::open(path)
                    .and_then(|mut source| std::io::copy(&mut source, &mut file))
                    .and_then(|_| file.sync_all());
                if let Err(err) = copied {
                    let _ = std::fs::remove_file(&copy);
                    return Err(err);
                }
                return Ok(copy);
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err),
        }
    }
    Err(std::io::Error::other(
        "too many other versions of this song in its folder",
    ))
}

impl SaveJob {
    /// Saves `project` to `path`. With `overwrite` false an existing file
    /// is an error. With `background` the write runs on its own thread;
    /// otherwise it finishes before this returns. A destination the
    /// project itself reads (see [`check_destination`]) is refused.
    #[must_use]
    pub fn start(project: Project, path: PathBuf, overwrite: bool, background: bool) -> Self {
        let existing = if overwrite {
            Existing::Replace
        } else {
            Existing::Refuse
        };
        Self::start_with(project, path, existing, background)
    }

    /// Like [`Self::start`], choosing what happens to a file already at `path`.
    #[must_use]
    pub fn start_with(
        project: Project,
        path: PathBuf,
        existing: Existing,
        background: bool,
    ) -> Self {
        Self::start_with_preparation(project, path, existing, background, || Ok(|| {}))
    }

    /// Like `start_with`, with an optional companion-file transaction.
    /// After validating the destination, the writer prepares companions.
    /// The returned callback commits the preparation only after the song
    /// is published; dropping it without calling it rolls back the preparation.
    #[must_use]
    pub fn start_with_preparation<F, C>(
        project: Project,
        path: PathBuf,
        existing: Existing,
        background: bool,
        prepare: F,
    ) -> Self
    where
        F: FnOnce() -> std::io::Result<C> + Send + 'static,
        C: FnOnce(),
    {
        let saved = prepare_for_save(&project, &path);
        let checked = project.clone();
        let destination = path.clone();
        let write = move || {
            check_destination(&checked, &destination, None)?;
            let _write_guard = lock_project_write(&destination)?;
            // A cooperating writer may have changed the destination while
            // we waited. Validate again before any companion or song write.
            check_destination(&checked, &destination, None)?;
            let commit_companions = prepare()?;
            let written = write_project(&saved, &destination, existing)?;
            commit_companions();
            Ok(written)
        };
        let writer = if background {
            match std::thread::Builder::new()
                .name("overdaw-save".into())
                .spawn(write)
            {
                Ok(handle) => Writer::Thread(handle),
                Err(err) => Writer::Done(Err(err.into())),
            }
        } else {
            Writer::Done(write())
        };
        Self {
            writer,
            path,
            snapshot: project,
        }
    }

    /// The destination file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The project being written.
    #[must_use]
    pub fn snapshot(&self) -> &Project {
        &self.snapshot
    }

    /// Whether the write has ended, so [`Self::finish`] will not block.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        match &self.writer {
            Writer::Thread(handle) => handle.is_finished(),
            Writer::Done(_) => true,
        }
    }

    /// Waits for the write to end. A panicked writer is reported as an
    /// error, never as a successful save.
    #[must_use]
    pub fn finish(self) -> SaveOutcome {
        let result = match self.writer {
            Writer::Thread(handle) => handle
                .join()
                .unwrap_or_else(|_| Err(std::io::Error::other("save writer panicked").into())),
            Writer::Done(result) => result,
        };
        let (result, written, changed_on_disk) = match result {
            Ok(written) => (Ok(()), written, false),
            Err(err) => (Err(err.error), Written::default(), err.changed_on_disk),
        };
        SaveOutcome {
            path: self.path,
            snapshot: self.snapshot,
            result,
            stamp: written.stamp,
            changed_on_disk,
            kept_copy: written.kept_copy,
        }
    }
}

#[cfg(test)]
mod tests;
