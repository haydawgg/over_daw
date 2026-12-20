//! Collect All: copy a project's media into its own folder.

use std::path::{Path, PathBuf};

/// Copies each existing source into `<project_dir>/Media/`, de-duplicating
/// by file name (`kick.wav`, then `kick (2).wav`, …). Sources already inside
/// Media are mapped through the project folder used for this save. Returns the `(source, destination)` pairs in
/// input order plus every source that does not exist on disk, so the
/// caller can warn instead of reporting a clean collection while
/// references still point at missing files. Copies are staged beside the
/// destination and published by rename ([`daw_core::file_io::AtomicFile`]),
/// never written directly to the destination path.
#[allow(clippy::type_complexity)]
pub fn collect_media_files(
    project_dir: &Path,
    sources: &[PathBuf],
) -> std::io::Result<(Vec<(PathBuf, PathBuf)>, Vec<PathBuf>)> {
    let media_dir = project_dir.join("Media");
    std::fs::create_dir_all(&media_dir)?;
    // A linked project folder is fine, but a linked Media directory cannot
    // promise a self-contained archive. Don't write through it and report success.
    if std::fs::symlink_metadata(&media_dir)?
        .file_type()
        .is_symlink()
    {
        return Err(std::io::Error::other(
            "Media is a symbolic link; use a real Media folder to collect a portable project",
        ));
    }
    // Compare directory identities, not the leaf: a missing Media/kick.wav
    // still reserves its name under symlinked, mounted or case-folded aliases.
    let media_absolute = std::path::absolute(&media_dir)?;
    let is_local = |source: &Path| -> std::io::Result<bool> {
        let absolute = std::path::absolute(source)?;
        let Some(parent) = absolute.parent() else {
            return Ok(false);
        };
        daw_core::file_io::paths_refer_to_same_file(&media_absolute, parent)
    };
    let mut mapping: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut missing: Vec<PathBuf> = Vec::new();
    let mut used_names: std::collections::HashSet<String> = std::collections::HashSet::new();
    // Reserve local references before publishing *any* copy. Otherwise an
    // external kick.wav can silently "repair" a missing Media/kick.wav
    // with unrelated audio, even before the missing source is inspected.
    for source in sources {
        if let Some(name) = source.file_name()
            && is_local(source)?
        {
            used_names.insert(name.to_string_lossy().to_lowercase());
        }
    }
    for source in sources {
        if mapping.iter().any(|(existing, _)| existing == source) {
            continue;
        }
        if !source.is_file() {
            if !missing.contains(source) {
                missing.push(source.clone());
            }
            continue;
        }
        let Some(leaf) = source.file_name() else {
            continue;
        };
        // Name regular local files through *this* project folder, even if
        // it was opened via an alias. Save can then store Media/name.wav.
        // A symlink is not collected bytes: if its target is moved/unplugged,
        // copying the link in the archive would lose the sound.
        if is_local(source)? && !std::fs::symlink_metadata(source)?.file_type().is_symlink() {
            mapping.push((source.clone(), media_dir.join(leaf)));
            continue;
        }
        let file_name = leaf.to_string_lossy().into_owned();
        let (stem, ext) = match file_name.rfind('.') {
            Some(dot) if dot > 0 => (&file_name[..dot], &file_name[dot..]),
            _ => (file_name.as_str(), ""),
        };
        let mut candidate = file_name.clone();
        let mut suffix = 2_u32;
        let (destination, same_file) = loop {
            let destination = media_dir.join(&candidate);
            // Even a dangling symlink occupies its name. Never trust a
            // link that currently resolves to the right bytes or replace it.
            if !used_names.contains(&candidate.to_lowercase()) {
                match std::fs::symlink_metadata(&destination) {
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                        break (destination, false);
                    }
                    Ok(entry)
                        if entry.is_file()
                            && daw_core::file_io::paths_refer_to_same_file(
                                &destination,
                                source,
                            )? =>
                    {
                        break (destination, true);
                    }
                    Ok(_) => {}
                    Err(err) => return Err(err),
                }
            }
            candidate = format!("{stem} ({suffix}){ext}");
            suffix += 1;
        };
        used_names.insert(candidate.to_lowercase());
        if !same_file {
            // Stage beside the destination and publish by rename, so an
            // interrupted copy never leaves a truncated media file that
            // looks collected (and a racing destination is never clobbered).
            let mut staged = daw_core::file_io::AtomicFile::create(&destination)?;
            let mut input = std::fs::File::open(source)?;
            std::io::copy(&mut input, staged.file_mut())?;
            staged.commit(false)?;
        }
        mapping.push((source.clone(), destination));
    }
    Ok((mapping, missing))
}

#[cfg(test)]
mod tests;
