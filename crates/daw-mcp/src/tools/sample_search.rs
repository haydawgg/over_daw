use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

struct Walk<'a> {
    visited: usize,
    truncated: bool,
    unreadable: usize,
    budget: usize,
    deadline: Instant,
    cancelled: &'a dyn Fn() -> bool,
}
impl Walk<'_> {
    fn stopped(&mut self) -> Result<bool, String> {
        if (self.cancelled)() {
            return Err("Sample search cancelled".into());
        }
        if self.visited >= self.budget || Instant::now() >= self.deadline {
            self.truncated = true;
            return Ok(true);
        }
        Ok(false)
    }
    fn visit(&mut self, dir: &Path, depth: usize, out: &mut Vec<PathBuf>) -> Result<(), String> {
        if self.stopped()? {
            return Ok(());
        }
        if depth > 6 {
            self.truncated = true;
            return Ok(());
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            self.unreadable += 1;
            return Ok(());
        };
        for entry in entries {
            if self.stopped()? {
                break;
            }
            self.visited += 1;
            let Ok(entry) = entry else {
                self.unreadable += 1;
                continue;
            };
            let Ok(ty) = entry.file_type() else {
                self.unreadable += 1;
                continue;
            };
            if ty.is_dir() {
                self.visit(&entry.path(), depth + 1, out)?;
            } else if ty.is_file()
                && entry
                    .path()
                    .extension()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| {
                        ["wav", "flac", "ogg", "mp3"]
                            .iter()
                            .any(|ext| s.eq_ignore_ascii_case(ext))
                    })
            {
                out.push(entry.path());
            }
        }
        Ok(())
    }
}
/// Searches `cached_files` or configured sample folders for matching audio files.
pub fn search_sample_library(
    configured_folders: &[PathBuf],
    cached_files: &[PathBuf],
    favorites: &[PathBuf],
    args: &Map<String, Value>,
) -> Result<Value, String> {
    search_sample_library_cancellable(configured_folders, cached_files, favorites, args, || false)
}

/// Scans at most 10,000 directory entries (including non-audio), at depth <=6.
/// A time cap limits slow local disks; the UI never waits for a filesystem call.
pub fn search_sample_library_cancellable(
    configured_folders: &[PathBuf],
    cached_files: &[PathBuf],
    favorites: &[PathBuf],
    args: &Map<String, Value>,
    cancelled: impl Fn() -> bool,
) -> Result<Value, String> {
    search(
        configured_folders,
        cached_files,
        favorites,
        args,
        &cancelled,
        10_000,
    )
}

fn search(
    configured_folders: &[PathBuf],
    cached_files: &[PathBuf],
    favorites: &[PathBuf],
    args: &Map<String, Value>,
    cancelled: &dyn Fn() -> bool,
    max: usize,
) -> Result<Value, String> {
    let mut walk = Walk {
        visited: 0,
        truncated: false,
        unreadable: 0,
        budget: max,
        deadline: Instant::now() + Duration::from_secs(2),
        cancelled,
    };
    let custom_folder = args
        .get("folder")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    if let Some(ref dir) = custom_folder
        && !dir.is_dir()
    {
        return Err(format!("sample folder {:?} does not exist", dir.display()));
    }

    let favorites_only = args
        .get("favorites_only")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let source = if custom_folder.is_some() {
        "folder"
    } else if favorites_only {
        "favorites"
    } else if !cached_files.is_empty() {
        "cached_index"
    } else {
        "configured_folders"
    };
    let mut pool: Vec<PathBuf> = if let Some(ref dir) = custom_folder {
        let mut walked = Vec::new();
        walk.visit(dir, 0, &mut walked)?;
        walked
    } else if favorites_only {
        favorites.to_vec()
    } else if !cached_files.is_empty() {
        cached_files.to_vec()
    } else {
        let mut walked = Vec::new();
        for dir in configured_folders {
            if walk.stopped()? {
                break;
            }
            walk.visit(dir, 0, &mut walked)?;
        }
        walked
    };
    if cancelled() {
        return Err("Sample search cancelled".into());
    }
    pool.sort();
    pool.dedup();

    let tokens: Vec<String> = args
        .get("query")
        .and_then(Value::as_str)
        .unwrap_or("")
        .split_whitespace()
        .map(|s| s.to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(40)
        .clamp(1, 200) as usize;

    let mut matched: Vec<(bool, String, PathBuf)> = pool
        .into_iter()
        .filter(|p| !favorites_only || favorites.contains(p))
        .filter(|p| {
            if tokens.is_empty() {
                return true;
            }
            let hay = p.to_string_lossy().to_ascii_lowercase();
            tokens.iter().all(|t| hay.contains(t))
        })
        .map(|p| {
            let fav = favorites.contains(&p);
            let name = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            (fav, name, p)
        })
        .collect();
    matched.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
    });

    let total_matched = matched.len();
    let mut samples: Vec<Value> = matched
        .into_iter()
        .take(limit)
        .map(|(fav, _, p)| {
            // A path selected from a relative folder must still identify the
            // same file after a project is reopened. Preserve display of
            // legacy non-UTF-8 names, but don't use that lossy string to
            // authorize a different file with the same display name.
            let p = std::path::absolute(&p).unwrap_or(p);
            json!({
                "timeline_eligible": p.is_absolute() && p.to_str().is_some(),
                "path": p.display().to_string(),
                "name": p.file_name().and_then(|n| n.to_str()).unwrap_or(""),
                "folder": p.parent().map(|d| d.display().to_string()).unwrap_or_default(),
                "favorite": fav,
            })
        })
        .collect();

    let describe_limit = match (args.get("describe"), args.get("describe_limit")) {
        (Some(Value::Bool(false)), _) => 0,
        (_, Some(v)) => v
            .as_u64()
            .filter(|&n| n <= super::sample_describe::MAX_DESCRIBE as u64)
            .ok_or("describe_limit must be 0..24")? as usize,
        _ => super::sample_describe::DEFAULT_DESCRIBE,
    };
    let described =
        super::sample_describe::describe_samples(&mut samples, describe_limit, cancelled);
    if cancelled() {
        return Err("Sample search cancelled".into());
    }
    Ok(json!({
        "described": described,
        "source":source,"count": samples.len(), "visited_entries":walk.visited,"truncated":walk.truncated,"unreadable":walk.unreadable,
        "complete":!walk.truncated && walk.unreadable==0,
        "total_matched": total_matched,
        "configured_folders": configured_folders.iter().map(|d| d.display().to_string()).collect::<Vec<_>>(),
        "samples": samples,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn non_audio_entries_count_and_cancel_without_visiting_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        for n in 0..128 {
            std::fs::write(dir.path().join(format!("readme-{n}.txt")), b"").unwrap();
        }
        let args = serde_json::from_value(json!({"folder":dir.path()})).unwrap();
        let short = search(&[], &[], &[], &args, &|| false, 16).unwrap();
        assert_eq!(short["visited_entries"], 16);
        assert_eq!(short["count"], 0);
        assert_eq!(short["complete"], false);
        assert_eq!(short["truncated"], true);
        assert!(search(&[], &[], &[], &args, &|| true, 128).is_err());
        let all = search(&[], &[], &[], &args, &|| false, 129).unwrap();
        assert_eq!(all["visited_entries"], 128);
        assert_eq!(all["complete"], true);
    }
}
