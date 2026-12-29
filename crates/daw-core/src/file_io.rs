//! File operations shared by project saves and offline renders.

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

/// Whether `reference` is an absolute path written on another operating
/// system: rooted (`/Users/…`, `\\server\share`) or with a drive letter
/// (`C:\…`, `C:/…`). `Path::is_relative` calls these relative on the
/// other OS, and joining them onto the project folder would corrupt them.
#[must_use]
pub fn is_foreign_absolute(reference: &str) -> bool {
    let bytes = reference.as_bytes();
    let drive = bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && bytes.get(2).is_none_or(|&b| b == b'/' || b == b'\\');
    drive || reference.starts_with('/') || reference.starts_with('\\')
}

/// Resolve a stored media reference relative to its project folder. On Unix,
/// an old Windows relative path may use backslashes. Prefer the exact native
/// spelling (a backslash is a valid filename character), then the translated
/// spelling only when it stays inside `folder` (no `..` traversal) and
/// identifies an existing file. Do not reinterpret drive-qualified, rooted
/// or absolute names as legacy relative paths.
#[must_use]
pub fn project_media_path(folder: &Path, reference: &str) -> PathBuf {
    let literal = folder.join(reference);
    #[cfg(not(windows))]
    if Path::new(reference).is_relative()
        && reference.contains('\\')
        && !is_foreign_absolute(reference)
        && !literal.exists()
    {
        let normalized = reference.replace('\\', "/");
        let rel = Path::new(&normalized);
        if rel.is_relative()
            && !rel
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            let translated = folder.join(rel);
            if translated.is_file() {
                return translated;
            }
        }
    }
    literal
}

/// Bound the actual read as well as checking the size of the open file:
/// a file can grow while we read it. Never parse a truncated prefix.
pub fn read_limited(path: &Path, limit: u64, kind: &str) -> io::Result<Vec<u8>> {
    let file = File::open(path)?;
    let too_large = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{kind} file exceeds the {limit}-byte size limit"),
        )
    };
    if file.metadata()?.len() > limit {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(too_large());
    }
    Ok(bytes)
}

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
            // Opened before the destination's permissions apply: replacing a
            // read-only file would otherwise lock us out of our own staging.
            let staged = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&temp_path)?;
            publish_permissions(&temp_path, destination);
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
        sync_parent_dir(destination);
        Ok(())
    }

    pub fn commit(self, overwrite: bool) -> io::Result<()> {
        publish_permissions(self.staging.path(), &self.destination);
        self.staging.as_file().sync_all()?;
        let destination = self.destination;
        if overwrite {
            self.staging.persist(&destination)?;
        } else {
            self.staging.persist_noclobber(&destination)?;
        }
        sync_parent_dir(&destination);
        Ok(())
    }
}

/// Gives a staging file the permissions the published file should have.
/// Temporary files are created owner-only (0600); without this every save
/// would make a shared project, export or copy unreadable to the group.
/// Replacing a file keeps its mode; a new file gets 0666 minus the umask,
/// like any file the user creates. Best effort.
fn publish_permissions(staging: &Path, destination: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(destination)
            .map(|meta| meta.permissions().mode() & 0o7777)
            .unwrap_or_else(|_| 0o666 & !process_umask());
        let _ = std::fs::set_permissions(staging, std::fs::Permissions::from_mode(mode));
    }
    #[cfg(not(unix))]
    let _ = (staging, destination);
}

/// The process umask, read without changing it (Linux exposes it in
/// `/proc/self/status`); the usual 022 elsewhere.
#[cfg(unix)]
fn process_umask() -> u32 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find_map(|line| line.strip_prefix("Umask:"))
                .and_then(|value| u32::from_str_radix(value.trim(), 8).ok())
        })
        .unwrap_or(0o022)
}

/// Makes a just-renamed directory entry durable: on POSIX filesystems a
/// rename is only crash-safe once the parent directory itself is synced
/// (otherwise a power loss right after "Saved" can lose the new entry).
/// Best effort — some filesystems refuse directory fsync, and Windows
/// (NTFS journals metadata; directories cannot be opened for sync with
/// std) needs nothing here.
pub fn sync_parent_dir(path: &Path) {
    #[cfg(unix)]
    {
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        if let Ok(dir) = File::open(parent) {
            let _ = dir.sync_all();
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// First path in `dir` named `file_name`, or `stem (2).ext`, `stem (3).ext`
/// … that does not exist yet. Callers publish with no-clobber semantics
/// (see [`copy_file_unique`]) so a racing writer still cannot be
/// overwritten.
#[must_use]
pub fn unique_destination(dir: &Path, file_name: &str) -> PathBuf {
    let candidate = dir.join(file_name);
    if !candidate.exists() {
        return candidate;
    }
    let path = Path::new(file_name);
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("file");
    let ext = path.extension().and_then(|e| e.to_str());
    (2_u32..)
        .map(|n| match ext {
            Some(ext) => dir.join(format!("{stem} ({n}).{ext}")),
            None => dir.join(format!("{stem} ({n})")),
        })
        .find(|candidate| !candidate.exists())
        .expect("an unused numbered name exists")
}

/// A successful publication, including the outcome of removing the source.
#[derive(Debug)]
pub struct PublishedMove {
    pub path: PathBuf,
    /// If present, the destination was published and the original might
    /// still exist. The caller can retry cleanup without republishing.
    pub source_cleanup_error: Option<io::Error>,
}

/// Moves `source` into `dir` under `file_name` (numbered on collision)
/// without ever replacing an existing file, even against a concurrent
/// writer: the new name is created with a hard link, which fails atomically
/// with `AlreadyExists` when the name is taken (unlike `rename`, which
/// silently replaces on POSIX). On filesystems without hard links it falls
/// back to [`copy_file_unique`]. `source` is removed only after the
/// destination is published and its directory sync attempted. A cleanup
/// failure is returned with the published path so callers use that copy.
pub fn move_file_unique(source: &Path, dir: &Path, file_name: &str) -> io::Result<PublishedMove> {
    move_file_unique_with(
        source,
        dir,
        file_name,
        |from, to| std::fs::hard_link(from, to),
        |path| std::fs::remove_file(path),
    )
}

fn move_file_unique_with(
    source: &Path,
    dir: &Path,
    file_name: &str,
    link: impl Fn(&Path, &Path) -> io::Result<()>,
    remove: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<PublishedMove> {
    let path = link_or_copy_file_unique_with(source, dir, file_name, link)?;
    let source_cleanup_error = remove(source)
        .err()
        .filter(|err| err.kind() != io::ErrorKind::NotFound);
    if source_cleanup_error.is_none() {
        sync_parent_dir(source);
    }
    Ok(PublishedMove {
        path,
        source_cleanup_error,
    })
}

/// Publishes an immutable file without replacing another file or removing
/// its original name. Uses a hard link when possible and a staged, synced
/// copy across devices or on filesystems without hard links.
pub fn link_or_copy_file_unique(source: &Path, dir: &Path, file_name: &str) -> io::Result<PathBuf> {
    link_or_copy_file_unique_with(source, dir, file_name, |from, to| {
        std::fs::hard_link(from, to)
    })
}

fn link_or_copy_file_unique_with(
    source: &Path,
    dir: &Path,
    file_name: &str,
    link: impl Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    for _ in 0..64 {
        let destination = unique_destination(dir, file_name);
        match link(source, &destination) {
            Ok(()) => {
                sync_parent_dir(&destination);
                return Ok(destination);
            }
            // Someone took the name between the check and the link.
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Err(err),
            Err(_) => return copy_file_unique(source, dir, file_name),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("no free file name for {file_name} in {}", dir.display()),
    ))
}

/// Copies `source` into `dir` under `file_name` (numbered on collision),
/// staged and synced beside the destination and published without ever
/// replacing an existing file. Returns the published path. A failure
/// leaves no partial file behind.
pub fn copy_file_unique(source: &Path, dir: &Path, file_name: &str) -> io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    for _ in 0..16 {
        let destination = unique_destination(dir, file_name);
        let mut staged = AtomicFile::create(&destination)?;
        let mut input = File::open(source)?;
        io::copy(&mut input, staged.file_mut())?;
        match staged.commit(false) {
            Ok(()) => return Ok(destination),
            // Lost a race for that name: pick the next one.
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("no free file name for {file_name} in {}", dir.display()),
    ))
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

    #[cfg(unix)]
    #[test]
    fn saving_keeps_the_file_mode_and_new_files_follow_the_umask() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("song.overdaw.json");
        std::fs::write(&path, b"{}").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        write_atomically(&path, b"{ }", true).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o640, "a replaced file keeps its mode");
        let fresh = dir.path().join("export.wav");
        write_atomically(&fresh, b"RIFF", false).unwrap();
        assert_eq!(mode(&fresh), 0o666 & !process_umask(), "not owner-only");
        let external = dir.path().join("export.mp3");
        AtomicFile::commit_external(&external, false, |staging| std::fs::write(staging, b"ID3"))
            .unwrap();
        assert_eq!(mode(&external), 0o666 & !process_umask());
    }

    /// Root may write to read-only files, so this only bites as a normal
    /// user, which is how CI runs it.
    #[cfg(unix)]
    #[test]
    fn external_output_replaces_a_read_only_file_and_keeps_its_mode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        for (name, mode) in [("song.mp3", 0o444), ("song.ogg", 0o400)] {
            let path = dir.path().join(name);
            std::fs::write(&path, b"old").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            AtomicFile::commit_external(&path, true, |staging| std::fs::write(staging, b"new"))
                .unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), b"new");
            let kept = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(kept, mode);
        }
    }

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

    #[test]
    fn move_file_unique_never_overwrites_and_removes_the_source_last() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("out");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Take.wav"), b"earlier").unwrap();
        let source = temp.path().join("Take.wav");
        std::fs::write(&source, b"new").unwrap();
        let moved = move_file_unique(&source, &dir, "Take.wav").unwrap();
        assert!(moved.source_cleanup_error.is_none());
        let moved = moved.path;
        assert_eq!(moved, dir.join("Take (2).wav"));
        assert_eq!(std::fs::read(&moved).unwrap(), b"new");
        assert_eq!(std::fs::read(dir.join("Take.wav")).unwrap(), b"earlier");
        assert!(!source.exists());
        // A vanished source is an error, never an empty publication.
        assert!(move_file_unique(&source, &dir, "Take.wav").is_err());
        // Many movers racing for one name: every file lands, none lost.
        let sources: Vec<PathBuf> = (0..16)
            .map(|i| {
                let path = temp.path().join(format!("src{i}.wav"));
                std::fs::write(&path, format!("{i}")).unwrap();
                path
            })
            .collect();
        let handles: Vec<_> = sources
            .into_iter()
            .map(|src| {
                let dir = dir.clone();
                std::thread::spawn(move || move_file_unique(&src, &dir, "Race.wav").unwrap())
            })
            .collect();
        let mut contents: Vec<String> = handles
            .into_iter()
            .map(|h| std::fs::read_to_string(h.join().unwrap().path).unwrap())
            .collect();
        contents.sort_by_key(|c| c.parse::<u32>().unwrap());
        assert_eq!(contents, (0..16).map(|i| i.to_string()).collect::<Vec<_>>());
    }

    #[test]
    fn move_reports_publication_even_when_source_removal_fails() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source.wav");
        std::fs::write(&source, b"recording").unwrap();
        let result = move_file_unique_with(
            &source,
            &temp.path().join("other"),
            "Take.wav",
            |_, _| Err(io::ErrorKind::CrossesDevices.into()),
            |_| Err(io::ErrorKind::PermissionDenied.into()),
        )
        .unwrap();
        assert_eq!(
            result.source_cleanup_error.unwrap().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(std::fs::read(&result.path).unwrap(), b"recording");
        assert_eq!(std::fs::read(&source).unwrap(), b"recording");
    }

    #[test]
    fn cross_device_publication_retains_the_source_and_never_clobbers() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source.wav");
        std::fs::write(&source, b"original audio").unwrap();
        let dir = root.path().join("media");
        std::fs::create_dir(&dir).unwrap();
        let existing = dir.join("Take.wav");
        std::fs::write(&existing, b"unrelated").unwrap();
        let path = link_or_copy_file_unique_with(&source, &dir, "Take.wav", |_, _| {
            Err(io::ErrorKind::CrossesDevices.into())
        })
        .unwrap();
        assert_ne!(existing, path);
        assert_eq!(std::fs::read(&existing).unwrap(), b"unrelated");
        assert_eq!(
            std::fs::read(&source).unwrap(),
            std::fs::read(&path).unwrap()
        );
        assert!(!paths_refer_to_same_file(&source, &path).unwrap());
    }

    #[test]
    fn copy_file_unique_numbers_collisions_and_never_overwrites() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("src.wav");
        std::fs::write(&source, b"new").unwrap();
        let dir = temp.path().join("Media");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Drums.wav"), b"old").unwrap();
        let first = copy_file_unique(&source, &dir, "Drums.wav").unwrap();
        assert_eq!(first, dir.join("Drums (2).wav"));
        let second = copy_file_unique(&source, &dir, "Drums.wav").unwrap();
        assert_eq!(second, dir.join("Drums (3).wav"));
        assert_eq!(std::fs::read(dir.join("Drums.wav")).unwrap(), b"old");
        assert_eq!(std::fs::read(&first).unwrap(), b"new");
        // Missing source: error, and nothing staged is left behind.
        assert!(copy_file_unique(&temp.path().join("gone.wav"), &dir, "x.wav").is_err());
        let names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names.len(), 3, "{names:?}");
    }
    #[test]
    fn bounded_files_accept_the_limit_but_never_return_an_oversized_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("fixture");
        std::fs::write(&p, b"01234567").unwrap();
        assert_eq!(read_limited(&p, 8, "project").unwrap(), b"01234567");
        for kind in ["project", "MIDI"] {
            let err = read_limited(&p, 7, kind).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidData);
            assert!(err.to_string().contains(kind));
        }
    }
}
