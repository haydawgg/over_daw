//! Project-relative media and plug-in paths.
//!
//! A saved project stores every file under its own folder (audio clips,
//! takes, frozen renders, plug-in bundles, sampler and drum-rack samples)
//! as a slash-separated relative path, so the whole folder can move to
//! another disk or machine. Opening resolves them against the project
//! file's folder again. Paths outside the folder stay absolute.

use std::path::Path;

use daw_core::Project;
use daw_core::file_io::paths_refer_to_same_file;
use daw_engine::clap_host::is_builtin_bundle;
use daw_engine::sample_refs::{project_sample_paths, remap_project_sample_paths};

/// Whether `reference` is an absolute path written on another operating
/// system: rooted (`/Users/…`, `\\server\share`) or with a drive letter
/// (`C:\…`, `C:/…`). `Path::is_relative` calls these relative on the
/// other OS, and joining them onto the project folder would corrupt them.
/// They stay as written, for Missing Media to relink.
#[must_use]
pub fn is_foreign_absolute(reference: &str) -> bool {
    let bytes = reference.as_bytes();
    let drive = bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && bytes.get(2).is_none_or(|&b| b == b'/' || b == b'\\');
    drive || reference.starts_with('/') || reference.starts_with('\\')
}

/// The copy of `project` written to `destination`: every path under the
/// destination's folder made relative. Tracks without such a path stay
/// shared with `project` (no copy-on-write clone).
#[must_use]
pub fn prepare_for_save(project: &Project, destination: &Path) -> Project {
    let mut saved = project.clone();
    if let Some(folder) = destination
        .parent()
        .and_then(|dir| std::path::absolute(dir).ok())
    {
        relativize_paths(&mut saved, &folder);
    }
    saved
}

/// Rewrites every track, master-effect and sample path in `project` that
/// points under `folder` to a folder-relative one, skipping the
/// `Shared<Track>` copy-on-write clone for tracks with nothing to rewrite
/// (the common case once paths are already relative).
pub fn relativize_paths(project: &mut Project, folder: &Path) {
    for track in &mut project.tracks {
        if track_needs_path_rewrite(track, folder) {
            let track = &mut **track;
            relativize_track_paths(track, folder);
        }
    }
    for plugin in &mut project.master_effects {
        relativize(&mut plugin.bundle_path, folder);
    }
    // Sampler / drum rack sample references live inside plug-in state blobs.
    remap_project_sample_paths(project, |reference| {
        Path::new(reference)
            .strip_prefix(folder)
            .ok()
            .map(portable_relative)
    });
}

/// Resolves the relative paths of a project loaded from `project_file`
/// against that file's folder. Built-in plug-in bundles keep their names.
pub fn resolve_paths(project: &mut Project, project_file: &Path) {
    let folder = project_file.parent().unwrap_or_else(|| Path::new("."));
    let resolved = |reference: &str| -> Option<String> {
        let relative = Path::new(reference);
        if !relative.is_relative() || is_foreign_absolute(reference) || is_builtin_bundle(relative)
        {
            return None;
        }
        // Never adopt an unrelated same-name file from the launch folder.
        let mut source = folder.join(relative);
        if !cfg!(windows)
            && reference.contains('\\')
            && !reference.starts_with('\\')
            && reference.as_bytes().get(1) != Some(&b':')
            && !source.exists()
        {
            let legacy = folder.join(reference.replace('\\', "/"));
            if legacy.is_file() {
                source = legacy;
            }
        }
        std::path::absolute(source)
            .ok()
            .map(|absolute| absolute.to_string_lossy().into_owned())
    };
    let resolve = |reference: &mut String| {
        if let Some(absolute) = resolved(reference) {
            *reference = absolute;
        }
    };
    for track in &mut project.tracks {
        let track = &mut **track;
        for clip in track.audio_clips.iter_mut().chain(&mut track.frozen) {
            resolve(&mut clip.file_path);
            for take in &mut clip.takes {
                resolve(&mut take.file_path);
            }
        }
        for plugin in track
            .clap_instrument
            .iter_mut()
            .chain(track.clap_effects.iter_mut())
        {
            resolve(&mut plugin.bundle_path);
        }
    }
    for plugin in &mut project.master_effects {
        resolve(&mut plugin.bundle_path);
    }
    // Sampler / drum rack sample references are saved relative to the
    // project folder; resolve them just like audio clips.
    remap_project_sample_paths(project, resolved);
}

/// Refuses `destination` when it is a file `project` reads: the project
/// file itself (`project_path`), media, plug-in bundles or instrument
/// samples. Writing there would destroy something the project needs.
pub fn check_destination(
    project: &Project,
    destination: &Path,
    project_path: Option<&Path>,
) -> std::io::Result<()> {
    // Sampler / drum rack (and GM soundfont) sample files are project
    // media too: overwriting one would corrupt the instrument that
    // references it, exactly like overwriting a clip.
    let sample_paths = project_sample_paths(project);
    let inputs = project_path
        .into_iter()
        .chain(sample_paths.iter().map(|path| Path::new(path.as_str())))
        .chain(project.tracks.iter().flat_map(|track| {
            track.all_media_paths().map(Path::new).chain(
                track
                    .clap_instrument
                    .iter()
                    .chain(track.clap_effects.iter())
                    .map(|plugin| Path::new(&plugin.bundle_path))
                    .filter(|path| !is_builtin_bundle(path)),
            )
        }))
        .chain(
            project
                .master_effects
                .iter()
                .map(|plugin| Path::new(&plugin.bundle_path))
                .filter(|path| !is_builtin_bundle(path)),
        );
    for input in inputs {
        if paths_refer_to_same_file(destination, input)? {
            return Err(std::io::Error::other(
                "the chosen file is used by the current project",
            ));
        }
    }
    Ok(())
}

/// Whether any path on `track` would actually be rewritten by
/// relativizing against `folder` (read-only check, so untouched
/// `Shared<Track>`s are never COW-cloned on save).
fn track_needs_path_rewrite(track: &daw_core::Track, folder: &Path) -> bool {
    let under_folder = |path: &str| Path::new(path).strip_prefix(folder).is_ok();
    track
        .audio_clips
        .iter()
        .chain(track.frozen.iter())
        .any(|clip| {
            under_folder(&clip.file_path)
                || clip.takes.iter().any(|take| under_folder(&take.file_path))
        })
        || track
            .clap_instrument
            .iter()
            .chain(&track.clap_effects)
            .any(|plugin| under_folder(&plugin.bundle_path))
}

/// Rewrites absolute-under-`folder` paths on `track` to folder-relative
/// ones. Caller must have confirmed a rewrite is needed (see
/// [`track_needs_path_rewrite`]) so `Shared<Track>` COW clones stay rare.
fn relativize_track_paths(track: &mut daw_core::Track, folder: &Path) {
    for clip in track.audio_clips.iter_mut().chain(&mut track.frozen) {
        relativize(&mut clip.file_path, folder);
        for take in &mut clip.takes {
            relativize(&mut take.file_path, folder);
        }
    }
    for plugin in track
        .clap_instrument
        .iter_mut()
        .chain(&mut track.clap_effects)
    {
        relativize(&mut plugin.bundle_path, folder);
    }
}

fn relativize(reference: &mut String, folder: &Path) {
    if let Ok(relative) = Path::new(&*reference).strip_prefix(folder) {
        *reference = portable_relative(relative);
    }
}

// Use slash-separated components on Windows. On Unix a backslash may
// actually be part of a filename and must not be rewritten on save.
fn portable_relative(relative: &Path) -> String {
    let text = relative.to_string_lossy();
    if cfg!(windows) {
        text.replace('\\', "/")
    } else {
        text.into_owned()
    }
}

#[cfg(test)]
mod tests;
