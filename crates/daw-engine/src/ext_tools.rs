//! Helpers for invoking optional external command-line tools.

use std::path::PathBuf;
use std::process::Command;

/// Whether `path` is a regular file that can be executed directly.
fn is_executable_file(path: &std::path::Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.is_file()
            && path
                .metadata()
                .is_ok_and(|metadata| metadata.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

/// Candidate file names for `name` in one directory, honoring `PATHEXT` on
/// Windows so `.cmd` / `.bat` shims resolve as well as `.exe`.
fn candidate_names(name: &str) -> Vec<String> {
    #[cfg(windows)]
    {
        let lower = name.to_ascii_lowercase();
        let already_suffixed = [".exe", ".cmd", ".bat", ".com"]
            .iter()
            .any(|ext| lower.ends_with(ext));
        if already_suffixed {
            return vec![name.to_owned()];
        }
        let pathext = std::env::var("PATHEXT").unwrap_or_else(|_| ".EXE;.CMD;.BAT;.COM".into());
        let mut extensions: Vec<String> = Vec::new();
        for ext in pathext.split(';').filter(|ext| !ext.is_empty()) {
            if !extensions.iter().any(|seen| seen.eq_ignore_ascii_case(ext)) {
                extensions.push(ext.to_owned());
            }
        }
        if !extensions
            .iter()
            .any(|ext| ext.eq_ignore_ascii_case(".exe"))
        {
            extensions.insert(0, ".EXE".to_owned());
        }
        extensions
            .into_iter()
            .map(|ext| format!("{name}{ext}"))
            .collect()
    }
    #[cfg(not(windows))]
    {
        vec![name.to_owned()]
    }
}

/// Finds `name` on `PATH`; on Unix the match must carry an execute bit, and
/// on Windows the extensions from `PATHEXT` (always including `.EXE`) are tried.
#[must_use]
pub fn find_executable(name: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    let names = candidate_names(name);
    std::env::split_paths(&paths)
        .flat_map(|dir| names.iter().map(move |file_name| dir.join(file_name)))
        .find(|candidate| is_executable_file(candidate))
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
