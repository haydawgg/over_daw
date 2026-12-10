//! File operations shared by project saves and offline renders.

use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// A file staged in the same directory as its destination. Dropping it cancels the write.
pub struct AtomicFile {
    staging: tempfile::NamedTempFile,
    destination: PathBuf,
}

impl AtomicFile {
    pub fn create(destination: &Path) -> io::Result<Self> {
        let parent = destination
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        Ok(Self {
            staging: tempfile::NamedTempFile::new_in(parent)?,
            destination: destination.to_path_buf(),
        })
    }

    pub fn file_mut(&mut self) -> &mut File {
        self.staging.as_file_mut()
    }

    /// Stages a file for an external tool (e.g. `ffmpeg`) that writes to a
    /// path itself, syncs the result, and publishes it atomically.
    ///
    /// The `NamedTempFile` handle is closed before `write` runs, so the
    /// external tool never races a live handle on the staging path (which
    /// matters on Windows file sharing). RAII still removes the staging
    /// file if `write` fails.
    pub fn commit_external<E>(
        destination: &Path,
        overwrite: bool,
        write: impl FnOnce(&Path) -> Result<(), E>,
    ) -> Result<(), E>
    where
        E: From<io::Error>,
    {
        let parent = destination
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let temp_path = tempfile::NamedTempFile::new_in(parent)?.into_temp_path();
        write(&temp_path)?;
        {
            // Read+write: sync_all on a read-only handle is denied on Windows.
            let staged = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&temp_path)?;
            staged.sync_all()?;
        }
        if overwrite {
            temp_path
                .persist(destination)
                .map_err(|err| E::from(err.error))?;
        } else {
            temp_path
                .persist_noclobber(destination)
                .map_err(|err| E::from(err.error))?;
        }
        Ok(())
    }

    pub fn commit(self, overwrite: bool) -> io::Result<()> {
        self.staging.as_file().sync_all()?;
        if overwrite {
            self.staging.persist(self.destination)?;
        } else {
            self.staging.persist_noclobber(self.destination)?;
        }
        Ok(())
    }
}

pub fn write_atomically(path: &Path, bytes: &[u8], overwrite: bool) -> io::Result<()> {
    let mut output = AtomicFile::create(path)?;
    output.file_mut().write_all(bytes)?;
    output.commit(overwrite)
}

/// Compares existing paths by file identity, including hard links and symlinks.
/// Unrelated files that cannot be stat'ed (missing destination, offline or
/// unreadable referenced media) report "not the same file" instead of
/// failing the caller's save/export.
pub fn paths_refer_to_same_file(a: &Path, b: &Path) -> io::Result<bool> {
    if std::path::absolute(a)? == std::path::absolute(b)? {
        return Ok(true);
    }
    if !a.exists() {
        return Ok(false);
    }
    match same_file::is_same_file(a, b) {
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::NotFound
                    | io::ErrorKind::PermissionDenied
                    | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(false)
        }
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn staged_write_preserves_destination_until_commit_and_respects_no_clobber() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("project.json");
        std::fs::write(&path, b"existing").unwrap();
        let mut cancelled = AtomicFile::create(&path).unwrap();
        cancelled.file_mut().write_all(b"incomplete").unwrap();
        drop(cancelled);

        let err = write_atomically(&path, b"replacement", false).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&path).unwrap(), b"existing");
        write_atomically(&path, b"replacement", true).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"replacement");
    }
    #[test]
    fn commit_external_publishes_tool_output_and_respects_no_clobber() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("song.mp3");
        AtomicFile::commit_external(&path, false, |staging| -> io::Result<()> {
            std::fs::write(staging, b"encoded")
        })
        .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"encoded");

        let err = AtomicFile::commit_external(&path, false, |staging| -> io::Result<()> {
            std::fs::write(staging, b"replacement")
        })
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&path).unwrap(), b"encoded");

        // A failing external write leaves no staging litter behind.
        let err = AtomicFile::commit_external(&path, true, |_staging| -> io::Result<()> {
            Err(io::Error::other("tool failed"))
        })
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Other);
        let leftovers: Vec<_> = std::fs::read_dir(temp.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.path() != path)
            .collect();
        assert!(leftovers.is_empty(), "staging files leaked: {leftovers:?}");
    }
    #[test]
    fn same_file_check_tolerates_missing_other_path() {
        let temp = tempfile::tempdir().unwrap();
        let existing = temp.path().join("song.json");
        std::fs::write(&existing, b"{}").unwrap();
        let missing = temp.path().join("no-such-dir").join("media.wav");
        assert!(
            !paths_refer_to_same_file(&existing, &missing).unwrap(),
            "unrelated missing path must not fail the save/export check"
        );
        assert!(
            !paths_refer_to_same_file(&missing, &existing).unwrap(),
            "not-yet-existing destination is not the same file"
        );
        assert!(paths_refer_to_same_file(&existing, &existing).unwrap());
    }
}
