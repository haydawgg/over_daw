//! Model Context Protocol (MCP) server, live DAW bridge, and musical helpers
//! for OverDAW.
//!
//! `daw-mcp` provides:
//! - Musical coordinate, pitch, step-grid, and chord parsing (`music`)
//! - Built-in & discovered CLAP/VST3/AU plug-in parameter/preset helpers (`plugins`)
//! - A backend-agnostic DAW tool & resource engine (`tools`)
//! - JSON-RPC 2.0 MCP schema and dispatch (`protocol`)
//! - Loopback Streamable HTTP server + `--mcp-stdio` bridge (`transport`)

pub mod analysis;
pub mod music;
pub mod plugins;
pub mod protocol;
pub mod tools;
pub mod transport;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// MCP server name advertised during `initialize`.
pub const SERVER_NAME: &str = "overdaw-live-coproducer";
/// MCP server version advertised during `initialize`.
pub const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Protocol versions accepted during MCP negotiation (newest preferred).
pub const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];
/// File name inside OverDAW's user data directory describing a live GUI endpoint.
pub const LIVE_DISCOVERY_FILENAME: &str = "live-mcp.json";

static TOKEN_COUNTER: AtomicU64 = AtomicU64::new(1);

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
    #[cfg(target_os = "windows")]
    let root = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    #[cfg(target_os = "macos")]
    let root = std::env::var_os("HOME")
        .map(|home| PathBuf::from(home).join("Library/Application Support"));
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let root = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")));
    Some(root?.join("OverDAW"))
}

/// Default path to the live co-producer discovery file.
#[must_use]
pub fn default_discovery_path() -> Option<PathBuf> {
    Some(overd_data_dir()?.join(LIVE_DISCOVERY_FILENAME))
}

/// Generates a random-looking per-session hex bearer token using clock entropy, pid, and a counter.
#[must_use]
pub fn generate_session_token() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0_u128, |d| d.as_nanos());
    let seq = TOKEN_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = u64::from(std::process::id());
    let a = splitmix64((nanos as u64) ^ pid.rotate_left(19) ^ seq);
    let b = splitmix64(((nanos >> 64) as u64) ^ a.rotate_left(31) ^ 0x9E37_79B9_7F4A_7C15);
    format!("{a:016x}{b:016x}")
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// Publishes the live server's port and bearer token atomically.
pub fn write_discovery_file(path: &Path, info: &DiscoveryInfo) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(info)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    daw_core::file_io::write_atomically(path, json.as_bytes(), true)
}

/// Reads a published live server discovery file, if present and valid.
pub fn read_discovery_file(path: &Path) -> std::io::Result<DiscoveryInfo> {
    let text = std::fs::read_to_string(path)?;
    serde_json::from_str(&text).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

/// Removes the discovery file only if it still belongs to `expected_pid` and `expected_token`.
pub fn remove_discovery_file_if_matches(
    path: &Path,
    expected_pid: u32,
    expected_token: &str,
) -> std::io::Result<()> {
    let Ok(existing) = read_discovery_file(path) else {
        return Ok(());
    };
    if existing.pid == expected_pid && existing.token == expected_token {
        match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err),
        }
    } else {
        Ok(())
    }
}
