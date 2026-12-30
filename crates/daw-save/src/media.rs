//! Collect All: copy a project's media into its own folder.

use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;

/// Bytes copied between two looks at the cancel flag.
const COPY_CHUNK: usize = 128 << 10;

/// How far a collection has come, shared with whoever is watching it.
#[derive(Default)]
struct CollectProgress {
    copied: AtomicU64,
    total: AtomicU64,
    cancelled: AtomicBool,
}

/// What a collection did.
#[derive(Debug, Default)]
pub struct Collected {
    /// Every source on disk with its place in `Media/`, in input order.
    pub mapping: Vec<(PathBuf, PathBuf)>,
    /// Sources that do not exist.
    pub missing: Vec<PathBuf>,
    /// The files this collection added to `Media/`.
    added: Vec<PublishedCopy>,
}

#[derive(Debug)]
struct PublishedCopy {
    path: PathBuf,
    staged: std::fs::Metadata,
    digest: [u8; 32],
}

impl PublishedCopy {
    // Names alone are not evidence of ownership. A different editor can
    // replace a published copy or edit it before the job is accepted.
    fn still_ours(&self, path: &Path) -> bool {
        let Ok(now) = std::fs::symlink_metadata(path) else {
            return false;
        };
        if !now.is_file() || now.len() != self.staged.len() {
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            (now.dev(), now.ino()) == (self.staged.dev(), self.staged.ino())
        }
        #[cfg(not(unix))]
        {
            matches!((now.created(), self.staged.created()), (Ok(a), Ok(b)) if a == b)
        }
    }
}

impl Collected {
    /// Takes the added files away again, for a project that will not use
    /// them. Best effort: a file somebody holds open stays.
    pub fn discard(self) {
        for copy in self.added {
            let path = &copy.path;
            // Leave edited files in place even on volumes without hard links.
            if !copy.still_ours(path) || !crate::FileStamp::matches_digest(path, copy.digest) {
                continue;
            }
            // Never unlink a public path after checking it. Move it aside
            // first, then verify the exact file we captured. Preserve an
            // intervening replacement even if another writer took its name.
            let Some(parent) = path.parent() else {
                continue;
            };
            let Ok(private) = tempfile::Builder::new()
                .prefix(".overdaw-rollback-")
                .tempdir_in(parent)
            else {
                continue;
            };
            let held = private.path().join("copy");
            if std::fs::rename(path, &held).is_err() {
                continue;
            }
            if copy.still_ours(&held) && crate::FileStamp::matches_digest(&held, copy.digest) {
                continue; // The private directory owns only our unchanged copy.
            }
            // Restore without clobbering a new file. A failed restore must
            // leave the captured file intact for manual recovery.
            if !std::fs::symlink_metadata(&held).is_ok_and(|m| m.is_file())
                || std::fs::hard_link(&held, path).is_err()
            {
                let _ = private.keep();
            }
        }
    }
}

enum Copier {
    Thread(JoinHandle<std::io::Result<Collected>>),
    /// Copied in the foreground (or the thread could not be started).
    Done(std::io::Result<Collected>),
}

/// A Collect All whose copying may still be running, so a large song never
/// freezes the window.
pub struct CollectJob {
    copier: Option<Copier>,
    progress: Arc<CollectProgress>,
    sources: Vec<PathBuf>,
}

impl CollectJob {
    /// Copies `sources` as [`collect_media_files`] does. With `background`
    /// the copying runs on its own thread; otherwise it finishes before
    /// this returns.
    #[must_use]
    pub fn start(project_dir: PathBuf, sources: Vec<PathBuf>, background: bool) -> Self {
        let progress = Arc::new(CollectProgress::default());
        let copy = {
            let (sources, progress) = (sources.clone(), Arc::clone(&progress));
            move || collect(&project_dir, &sources, &progress)
        };
        let copier = if background {
            match std::thread::Builder::new()
                .name("overdaw-collect".into())
                .spawn(copy)
            {
                Ok(handle) => Copier::Thread(handle),
                Err(err) => Copier::Done(Err(err)),
            }
        } else {
            Copier::Done(copy())
        };
        Self {
            copier: Some(copier),
            progress,
            sources,
        }
    }

    /// The files this job was asked to collect.
    #[must_use]
    pub fn sources(&self) -> &[PathBuf] {
        &self.sources
    }

    /// Share of the bytes copied so far, `0.0..=1.0`.
    #[must_use]
    pub fn progress(&self) -> f32 {
        let total = self.progress.total.load(Ordering::Relaxed);
        if total == 0 {
            return 0.0;
        }
        (self.progress.copied.load(Ordering::Relaxed) as f64 / total as f64).min(1.0) as f32
    }

    /// Asks the copying to stop. It takes back the files it added and
    /// [`Self::finish`] reports [`std::io::ErrorKind::Interrupted`].
    pub fn cancel(&self) {
        self.progress.cancelled.store(true, Ordering::Relaxed);
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.progress.cancelled.load(Ordering::Relaxed)
    }

    /// Whether the copying has ended, so [`Self::finish`] will not block.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        match &self.copier {
            Some(Copier::Thread(handle)) => handle.is_finished(),
            _ => true,
        }
    }

    /// Waits for the copying to end.
    pub fn finish(mut self) -> std::io::Result<Collected> {
        let collected = match self.copier.take() {
            Some(Copier::Thread(handle)) => handle
                .join()
                .unwrap_or_else(|_| Err(std::io::Error::other("the copy worker stopped"))),
            Some(Copier::Done(result)) => result,
            None => Ok(Collected::default()),
        };
        // Cancelled after the last file: the answer is still no.
        if self.is_cancelled()
            && let Ok(collected) = collected
        {
            collected.discard();
            return Err(cancelled());
        }
        collected
    }
}

impl Drop for CollectJob {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn cancelled() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::Interrupted, "cancelled")
}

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
    collect(project_dir, sources, &CollectProgress::default())
        .map(|collected| (collected.mapping, collected.missing))
}

fn collect(
    project_dir: &Path,
    sources: &[PathBuf],
    progress: &CollectProgress,
) -> std::io::Result<Collected> {
    let mut collected = Collected::default();
    match copy_all(project_dir, sources, progress, &mut collected) {
        Ok(()) => Ok(collected),
        Err(err) => {
            // Half a collection helps nobody, and the next try would number
            // its copies around these.
            collected.discard();
            Err(err)
        }
    }
}

fn copy_all(
    project_dir: &Path,
    sources: &[PathBuf],
    progress: &CollectProgress,
    collected: &mut Collected,
) -> std::io::Result<()> {
    let Collected {
        mapping,
        missing,
        added,
    } = collected;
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
    let mut used_names: std::collections::HashSet<String> = std::collections::HashSet::new();
    // Reserve local references before publishing *any* copy. Otherwise an
    // external kick.wav can silently "repair" a missing Media/kick.wav
    // with unrelated audio, even before the missing source is inspected.
    for source in sources {
        if let Some(name) = source.file_name()
            && is_local(source)?
        {
            used_names.insert(name.to_string_lossy().to_lowercase());
        } else if let Ok(metadata) = std::fs::metadata(source) {
            progress.total.fetch_add(metadata.len(), Ordering::Relaxed);
        }
    }
    let mut buffer = vec![0; COPY_CHUNK];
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
            let mut hash = Sha256::new();
            loop {
                if progress.cancelled.load(Ordering::Relaxed) {
                    return Err(cancelled());
                }
                let copied = input.read(&mut buffer)?;
                if copied == 0 {
                    break;
                }
                staged.file_mut().write_all(&buffer[..copied])?;
                hash.update(&buffer[..copied]);
                progress.copied.fetch_add(copied as u64, Ordering::Relaxed);
            }
            staged.file_mut().flush()?;
            let metadata = staged.file_mut().metadata()?;
            staged.commit(false)?;
            added.push(PublishedCopy {
                path: destination.clone(),
                staged: metadata,
                digest: hash.finalize().into(),
            });
        }
        mapping.push((source.clone(), destination));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
