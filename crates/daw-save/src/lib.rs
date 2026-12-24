//! Saving and crash recovery for OverDAW projects, independent of the UI.
//!
//! The desktop app decides *when* to save and what to tell the user; this
//! crate does the file work:
//!
//! - [`save`]: write a project file, on a background thread when asked, so
//!   serializing and fsyncing a large project never freezes the UI.
//! - [`paths`]: store media and plug-in paths relative to the project
//!   folder on save, resolve them again on open, and refuse a destination
//!   that would overwrite a file the project uses.
//! - [`recovery`]: crash-recovery snapshots of unsaved edits, one locked
//!   file per running session, and discovery of a crashed session's
//!   snapshot at the next launch.
//! - [`media`]: Collect All copies referenced audio into the project's
//!   `Media` folder, on a background thread when asked.
//!
//! The file format itself (versions, migrations, repairs) lives with the
//! model in `daw_core`. See `docs/saving-and-recovery.md` for the overview.

use std::path::PathBuf;

pub mod media;
pub mod paths;
pub mod recovery;
pub mod save;

pub use media::{CollectJob, Collected, collect_media_files};
pub use paths::{check_destination, relativize_paths, resolve_paths};
pub use recovery::{
    ReadSnapshotError, RecoverySnapshot, RecoveryStore, file_modified_nanos, read_snapshot,
};
pub use save::{Existing, FileStamp, SaveJob, SaveOutcome};

/// The per-user OverDAW data directory (`%LOCALAPPDATA%\OverDAW` on
/// Windows, `~/Library/Application Support/OverDAW` on macOS,
/// `$XDG_DATA_HOME/OverDAW` or `~/.local/share/OverDAW` elsewhere).
/// Recovery snapshots live in its `Recovery` folder.
#[must_use]
pub fn data_dir() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    let root = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    #[cfg(target_os = "macos")]
    let root = std::env::var_os("HOME")
        .map(|home| PathBuf::from(home).join("Library/Application Support"));
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    // The XDG spec says to ignore an empty or relative value; using it would
    // put recovery files under whatever folder OverDAW was started from.
    let root = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")));
    Some(root?.join("OverDAW"))
}
