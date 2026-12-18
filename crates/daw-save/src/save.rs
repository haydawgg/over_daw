//! Writing a project file without blocking the caller.

use std::path::{Path, PathBuf};
use std::thread::JoinHandle;

use daw_core::Project;

use crate::paths::{check_destination, prepare_for_save};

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
}

enum Writer {
    Thread(JoinHandle<std::io::Result<()>>),
    /// Written in the foreground (or the thread could not be started).
    Done(std::io::Result<()>),
}

impl SaveJob {
    /// Saves `project` to `path`. With `overwrite` false an existing file
    /// is an error. With `background` the write runs on its own thread;
    /// otherwise it finishes before this returns. A destination the
    /// project itself reads (see [`check_destination`]) is refused.
    #[must_use]
    pub fn start(project: Project, path: PathBuf, overwrite: bool, background: bool) -> Self {
        let saved = prepare_for_save(&project, &path);
        let checked = project.clone();
        let destination = path.clone();
        let write = move || {
            check_destination(&checked, &destination, None)
                .and_then(|()| saved.save_to_file_with_overwrite(&destination, overwrite))
        };
        let writer = if background {
            match std::thread::Builder::new()
                .name("overdaw-save".into())
                .spawn(write)
            {
                Ok(handle) => Writer::Thread(handle),
                Err(err) => Writer::Done(Err(err)),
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
                .unwrap_or_else(|_| Err(std::io::Error::other("save writer panicked"))),
            Writer::Done(result) => result,
        };
        SaveOutcome {
            path: self.path,
            snapshot: self.snapshot,
            result,
        }
    }
}

#[cfg(test)]
mod tests;
