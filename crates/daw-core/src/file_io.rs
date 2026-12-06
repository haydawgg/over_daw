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
pub fn paths_refer_to_same_file(a: &Path, b: &Path) -> io::Result<bool> {
    if std::path::absolute(a)? == std::path::absolute(b)? {
        return Ok(true);
    }
    match same_file::is_same_file(a, b) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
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
}
