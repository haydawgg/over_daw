//! Model Context Protocol (MCP) server, live DAW bridge, and musical helpers
//! for OverDAW.
//!
//! `daw-mcp` provides:
//! - Musical coordinate, pitch, step-grid, and chord parsing (`music`)
//! - Built-in & discovered CLAP/VST3/LV2/AU plug-in parameter/preset helpers (`plugins`)
//! - A backend-agnostic DAW tool & resource engine (`tools`)
//! - JSON-RPC 2.0 MCP schema and dispatch (`protocol`)
//! - Loopback Streamable HTTP server + `--mcp-stdio` bridge (`transport`)

pub mod analysis;
pub mod journal;
pub mod music;
pub mod plugins;
pub mod protocol;
pub mod tools;
pub mod transport;
pub mod validate;

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// MCP server name advertised during `initialize`.
pub const SERVER_NAME: &str = "overdaw-live-coproducer";
/// MCP server version advertised during `initialize`.
pub const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Protocol versions accepted during MCP negotiation (newest preferred).
pub const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];
/// File name inside OverDAW's user data directory describing a live GUI endpoint.
pub const LIVE_DISCOVERY_FILENAME: &str = "live-mcp.json";

/// Connection details published by a running OverDAW window when Live Co-Producer is enabled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveryInfo {
    pub pid: u32,
    pub port: u16,
    pub token: String,
    pub started_epoch_secs: u64,
}

/// Per-user OverDAW data directory (`%LOCALAPPDATA%\OverDAW` on Windows).
#[must_use]
pub fn overd_data_dir() -> Option<PathBuf> {
    daw_save::data_dir()
}

/// Default path to the live co-producer discovery file.
#[must_use]
pub fn default_discovery_path() -> Option<PathBuf> {
    Some(overd_data_dir()?.join(LIVE_DISCOVERY_FILENAME))
}

/// Generates a 128-bit bearer token or fails if OS randomness is unavailable.
pub fn generate_session_token() -> std::io::Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(std::io::Error::other)?;
    Ok(format!("{:032x}", u128::from_be_bytes(bytes)))
}

const MAX_DISCOVERY_BYTES: u64 = 64 * 1024;

/// All discovery mutations (start, heal, and stop) use the same OS lock across
/// windows/processes. Lock a stable sibling, not the JSON file: publication
/// replaces that inode. Leave the empty lock file in place; the OS releases the
/// lock when the handle closes, including when a window crashes.
fn with_discovery_write_lock<T>(
    path: &Path,
    action: impl FnOnce(&Path) -> std::io::Result<T>,
) -> std::io::Result<T> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
    }
    #[cfg(not(unix))]
    std::fs::create_dir_all(parent)?;
    let mut lock_path = path.as_os_str().to_owned();
    lock_path.push(".lock");
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let lock = options.open(lock_path)?;
    lock.lock()?;
    action(parent)
}

/// Publishes the live server's port and bearer token atomically with
/// owner-only permissions on Unix.
pub fn write_discovery_file(path: &Path, info: &DiscoveryInfo) -> std::io::Result<()> {
    with_discovery_write_lock(path, |parent| publish_locked(path, parent, info))
}

fn publish_locked(path: &Path, parent: &Path, info: &DiscoveryInfo) -> std::io::Result<()> {
    use std::io::Write;
    let json = serde_json::to_string_pretty(info)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    temp.as_file_mut().write_all(json.as_bytes())?;
    temp.as_file().sync_all()?;
    // A Windows reader can briefly block atomic replacement of the
    // previous publication. Keep the writer lock and the same staged file.
    #[cfg(windows)]
    for delay_ms in [5, 15, 30, 50] {
        match temp.persist(path) {
            Ok(_) => return Ok(()),
            Err(err) if matches!(err.error.raw_os_error(), Some(5 | 32)) => {
                temp = err.file;
                std::thread::sleep(std::time::Duration::from_millis(delay_ms));
            }
            Err(err) => return Err(err.error),
        }
    }
    temp.persist(path).map_err(|err| err.error)?;
    daw_core::file_io::sync_parent_dir(path);
    Ok(())
}

/// Reads a published live server discovery file, if present and valid.
pub fn read_discovery_file(path: &Path) -> std::io::Result<DiscoveryInfo> {
    let bytes = daw_core::file_io::read_limited(path, MAX_DISCOVERY_BYTES, "discovery")?;
    serde_json::from_slice(&bytes)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

// A missing or malformed publication can be healed; a transient I/O error
// is not evidence that another running window gave up its publication.
fn discovery_snapshot(path: &Path) -> std::io::Result<Option<DiscoveryInfo>> {
    match read_discovery_file(path) {
        Ok(info) => Ok(Some(info)),
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidData
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

// A potentially slow liveness probe runs outside the lock. Only replace the
// exact publication it inspected (or a still-missing/invalid publication).
fn heal_discovery_if_unchanged(
    path: &Path,
    observed: Option<&DiscoveryInfo>,
    own: &DiscoveryInfo,
) -> std::io::Result<()> {
    with_discovery_write_lock(path, |parent| {
        if discovery_snapshot(path)?.as_ref() == observed {
            publish_locked(path, parent, own)?;
        }
        Ok(())
    })
}

/// Removes the discovery file only if it still belongs to `expected_pid` and `expected_token`.
pub fn remove_discovery_file_if_matches(
    path: &Path,
    expected_pid: u32,
    expected_token: &str,
) -> std::io::Result<()> {
    with_discovery_write_lock(path, |_| {
        if let Some(existing) = discovery_snapshot(path)?
            && existing.pid == expected_pid
            && existing.token == expected_token
        {
            std::fs::remove_file(path)?;
        }
        Ok(())
    })
}

#[cfg(test)]
mod discovery_tests {
    use super::*;

    #[test]
    fn discovery_replaces_token_and_restricts_unix_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("session");
        let path = state.join("live.json");
        let mut info = DiscoveryInfo {
            pid: 1,
            port: 9876,
            token: "first-token".to_owned(),
            started_epoch_secs: 123,
        };
        write_discovery_file(&path, &info).unwrap();
        assert_eq!(read_discovery_file(&path).unwrap(), info);
        info.token = "second-token".to_owned();
        write_discovery_file(&path, &info).unwrap();
        assert_eq!(read_discovery_file(&path).unwrap(), info);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode();
            assert_eq!(mode(&state) & 0o077, 0);
            assert_eq!(mode(&path) & 0o777, 0o600);
        }
    }
}

#[cfg(test)]
mod test_support;
