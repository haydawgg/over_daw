//! Pre-mount safety checks for third-party plug-ins (Plan 7.4 phase A).
//!
//! The first time a plug-in version is about to be mounted live, it is
//! loaded, activated, run and state-round-tripped in a worker process
//! (`plugin_worker::probe`). Results are cached per bundle version in the
//! data folder; a plug-in that crashed, hung or failed is not mounted until
//! the user chooses "Mount anyway". Built-in plug-ins are never probed.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use serde::{Deserialize, Serialize};

use crate::plugin_worker::{ProbeJob, ProbeOutcome};

/// Stable fingerprint of a bundle file or directory tree: recursively hashes
/// relative names, sizes and file contents, so in-place bundle updates that
/// preserve directory metadata still invalidate probe/blacklist caches.
pub(crate) fn bundle_fingerprint(path: &Path) -> Option<String> {
    use sha2::{Digest, Sha256};
    fn hash_path(root: &Path, path: &Path, hasher: &mut Sha256) -> std::io::Result<()> {
        let metadata = std::fs::symlink_metadata(path)?;
        let relative = path.strip_prefix(root).unwrap_or(path);
        hasher.update(relative.to_string_lossy().as_bytes());
        if metadata.is_dir() {
            hasher.update(b"dir\0");
            let mut children: Vec<_> = std::fs::read_dir(path)?
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .collect();
            children.sort();
            for child in children {
                hash_path(root, &child, hasher)?;
            }
        } else if metadata.is_file() {
            hasher.update(b"file\0");
            hasher.update(metadata.len().to_le_bytes());
            let mut file = std::fs::File::open(path)?;
            let mut buffer = [0_u8; 16 * 1024];
            loop {
                use std::io::Read;
                let read = file.read(&mut buffer)?;
                if read == 0 {
                    break;
                }
                hasher.update(&buffer[..read]);
            }
        } else {
            hasher.update(b"other\0");
        }
        Ok(())
    }
    let mut hasher = Sha256::new();
    hash_path(path, path, &mut hasher).ok()?;
    Some(format!("{:x}", hasher.finalize()))
}

/// Cache key: plug-in id, bundle path and the bundle's recursive content
/// fingerprint, so updating a plug-in re-checks it. `None` when the bundle
/// cannot be inspected (the mount then reports its own error).
pub(crate) fn probe_key(bundle_path: &str, plugin_id: &str) -> Option<String> {
    let fingerprint = bundle_fingerprint(Path::new(bundle_path))?;
    Some(format!("{plugin_id}|{bundle_path}|{fingerprint}"))
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct ProbeRecord {
    outcome: ProbeOutcome,
    /// The user chose "Mount anyway" for a failed check.
    #[serde(default)]
    allowed: bool,
}

/// What the mount path should do with a slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Gate {
    Mount,
    /// A check is running (or must start); mount when it passes.
    Checking,
    /// The check failed; the message says how.
    Blocked(String),
}

/// Probe results (persisted) and the checks currently running.
#[derive(Default)]
pub(crate) struct PluginProbes {
    path: Option<PathBuf>,
    records: BTreeMap<String, ProbeRecord>,
    running: HashMap<String, mpsc::Receiver<ProbeOutcome>>,
}

impl PluginProbes {
    /// Loads cached results from `path` (missing or corrupt = empty).
    pub(crate) fn load(path: Option<PathBuf>) -> Self {
        let records = path
            .as_deref()
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self {
            path,
            records,
            running: HashMap::new(),
        }
    }

    /// `<data dir>/plugin-probes.json`.
    pub(crate) fn default_path() -> Option<PathBuf> {
        Some(crate::app_settings::data_dir()?.join("plugin-probes.json"))
    }

    fn save(&self) {
        let Some(path) = &self.path else {
            return;
        };
        if let Some(dir) = path.parent()
            && std::fs::create_dir_all(dir).is_ok()
            && let Ok(bytes) = serde_json::to_vec_pretty(&self.records)
        {
            let _ = daw_core::file_io::write_atomically(path, &bytes, true);
        }
    }

    /// Whether `key` may mount now.
    pub(crate) fn gate(&self, key: &str) -> Gate {
        match self.records.get(key) {
            Some(record) if record.allowed => Gate::Mount,
            Some(ProbeRecord {
                outcome: ProbeOutcome::Ok,
                ..
            }) => Gate::Mount,
            Some(ProbeRecord { outcome, .. }) => Gate::Blocked(describe(outcome)),
            None => Gate::Checking,
        }
    }

    /// Starts a background check for `key` unless one is already running.
    pub(crate) fn start(&mut self, key: &str, job: ProbeJob) {
        self.start_with(key, move || crate::plugin_worker::probe(&job));
    }

    #[cfg(test)]
    pub(crate) fn begin_test_probe(&mut self, key: String) -> mpsc::Sender<ProbeOutcome> {
        let (tx, rx) = mpsc::channel();
        assert!(self.running.insert(key, rx).is_none());
        tx
    }

    fn start_with(&mut self, key: &str, run: impl FnOnce() -> ProbeOutcome + Send + 'static) {
        if self.running.contains_key(key) || self.records.contains_key(key) {
            return;
        }
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(run());
        });
        self.running.insert(key.to_owned(), rx);
    }

    /// Collects finished checks. Returns `(newly finished, failures as
    /// messages)`; the caller re-syncs plug-ins when anything finished.
    pub(crate) fn poll(&mut self) -> (usize, Vec<String>) {
        let mut finished = Vec::new();
        self.running.retain(|key, rx| match rx.try_recv() {
            Ok(outcome) => {
                finished.push((key.clone(), outcome));
                false
            }
            Err(mpsc::TryRecvError::Empty) => true,
            Err(mpsc::TryRecvError::Disconnected) => {
                finished.push((
                    key.clone(),
                    ProbeOutcome::Crashed("the check stopped unexpectedly".to_owned()),
                ));
                false
            }
        });
        let count = finished.len();
        let mut failures = Vec::new();
        for (key, outcome) in finished {
            if outcome != ProbeOutcome::Ok {
                let name = key.split('|').next().unwrap_or_default();
                failures.push(format!("{name}: {}", describe(&outcome)));
            }
            self.records.insert(
                key,
                ProbeRecord {
                    outcome,
                    allowed: false,
                },
            );
        }
        if count > 0 {
            self.save();
        }
        (count, failures)
    }

    /// "Mount anyway" for a failed check.
    pub(crate) fn allow(&mut self, key: &str) {
        if let Some(record) = self.records.get_mut(key) {
            record.allowed = true;
            self.save();
        }
    }

    /// Forgets a result so the next mount checks again ("Retry check").
    pub(crate) fn forget(&mut self, key: &str) {
        if self.records.remove(key).is_some() {
            self.save();
        }
    }

    pub(crate) fn any_running(&self) -> bool {
        !self.running.is_empty()
    }
}

fn describe(outcome: &ProbeOutcome) -> String {
    match outcome {
        ProbeOutcome::Ok => "passed its safety check".to_owned(),
        ProbeOutcome::Crashed(detail) => {
            format!("crashed during its safety check ({detail}), so it wasn't loaded")
        }
        ProbeOutcome::Hung => {
            "stopped responding during its safety check, so it wasn't loaded".to_owned()
        }
        ProbeOutcome::Failed(error) => format!("failed its safety check: {error}"),
    }
}

/// Whether `bundle_path` is one of OverDAW's own plug-ins (never probed).
pub(crate) fn needs_probe(bundle_path: &str) -> bool {
    !daw_engine::clap_host::is_builtin_bundle(Path::new(bundle_path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait(probes: &mut PluginProbes) -> (usize, Vec<String>) {
        for _ in 0..200 {
            let polled = probes.poll();
            if polled.0 > 0 {
                return polled;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("probe never finished");
    }

    #[test]
    fn checks_run_once_persist_and_gate_mounting() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plugin-probes.json");
        let mut probes = PluginProbes::load(Some(path.clone()));
        assert_eq!(probes.gate("good"), Gate::Checking);
        probes.start_with("good", || ProbeOutcome::Ok);
        probes.start_with("good", || panic!("never started twice"));
        probes.start_with("bad", || ProbeOutcome::Hung);
        let mut finished = 0;
        let mut failures = Vec::new();
        while finished < 2 {
            let (count, mut more) = wait(&mut probes);
            finished += count;
            failures.append(&mut more);
        }
        assert_eq!(probes.gate("good"), Gate::Mount);
        assert!(
            matches!(probes.gate("bad"), Gate::Blocked(message) if message.contains("stopped responding"))
        );
        assert_eq!(failures.len(), 1);
        assert!(!probes.any_running());

        // Persisted, and "Mount anyway" sticks across a reload.
        let mut reloaded = PluginProbes::load(Some(path.clone()));
        assert_eq!(reloaded.gate("good"), Gate::Mount);
        reloaded.allow("bad");
        assert_eq!(
            PluginProbes::load(Some(path.clone())).gate("bad"),
            Gate::Mount
        );
        // Retry: forgetting returns it to Checking.
        reloaded.forget("bad");
        assert_eq!(PluginProbes::load(Some(path)).gate("bad"), Gate::Checking);
    }

    #[test]
    fn a_check_that_dies_counts_as_a_crash() {
        let mut probes = PluginProbes::load(None);
        probes.start_with("dies", || panic!("worker thread died"));
        let (_, failures) = wait(&mut probes);
        assert!(failures[0].contains("crashed"), "{failures:?}");
    }

    #[test]
    fn keys_change_when_the_bundle_changes() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("Plug.clap");
        std::fs::write(&bundle, b"v1").unwrap();
        let path = bundle.to_string_lossy();
        let first = probe_key(&path, "com.example.plug").unwrap();
        std::fs::write(&bundle, b"version 2").unwrap();
        assert_ne!(probe_key(&path, "com.example.plug").unwrap(), first);
        assert!(probe_key("C:/missing/Plug.clap", "x").is_none());
        assert!(!needs_probe(daw_engine::clap_host::BUILTIN_BUNDLE_PATH));
        assert!(needs_probe(&path));
    }
}
