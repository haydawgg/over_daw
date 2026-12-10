//! Helpers for invoking optional external command-line tools.

use std::path::PathBuf;
use std::process::Command;

/// Finds `name` (with `.exe` on Windows) on `PATH`.
#[must_use]
pub fn find_executable(name: &str) -> Option<PathBuf> {
    let file_name = if cfg!(windows) && !name.to_ascii_lowercase().ends_with(".exe") {
        format!("{name}.exe")
    } else {
        name.to_owned()
    };
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths)
        .map(|dir| dir.join(&file_name))
        .find(|candidate| candidate.is_file())
}

/// Whether `ffmpeg` is available for MP3 / OGG export.
#[must_use]
pub fn ffmpeg_available() -> bool {
    find_executable("ffmpeg").is_some()
}

/// Applies platform child-process settings (no console window on Windows).
pub fn configure_child(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = command;
    }
}
