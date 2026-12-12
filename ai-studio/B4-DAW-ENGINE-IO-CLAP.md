# OverDAW AI Studio context - daw-engine: CLAP hosting, audio I/O, sequencer and note FX

Generated: 2026-12-11 21:56
Repository: https://github.com/haydawgg/over_daw.git
Commit: 1fd465d (main)
Working tree: modified tracked files (packs contain the working tree)

Contents (13 files):
- `crates/daw-engine/src/clap_host.rs` (5557 lines, 198.0 KB)
- `crates/daw-engine/src/plugin_isolation.rs` (922 lines, 29.2 KB)
- `crates/daw-engine/src/child_host.rs` (714 lines, 26.3 KB)
- `crates/daw-engine/src/bin/overdaw-plugin-host.rs` (9 lines, 0.4 KB)
- `crates/daw-engine/src/audio_file.rs` (2019 lines, 79.3 KB)
- `crates/daw-engine/src/audio_input.rs` (880 lines, 32.9 KB)
- `crates/daw-engine/src/audio_edit.rs` (937 lines, 33.3 KB)
- `crates/daw-engine/src/sample_refs.rs` (1099 lines, 40.0 KB)
- `crates/daw-engine/src/sequencer.rs` (1809 lines, 64.1 KB)
- `crates/daw-engine/src/note_fx.rs` (1252 lines, 44.9 KB)
- `crates/daw-engine/src/midi_in.rs` (455 lines, 15.7 KB)
- `crates/daw-engine/src/midi_out.rs` (291 lines, 9.8 KB)
- `crates/daw-engine/src/ext_tools.rs` (87 lines, 2.7 KB)

Every file is verbatim. It starts after a `### FILE` heading and a four-backtick fence, and ends at the matching fence.

---

### FILE `crates/daw-engine/src/clap_host.rs` (5557 lines, 198.0 KB)

````rust
//! Real-time safe CLAP plugin discovery, lifecycle management, and DSP hosting
//! via `clack-host` and `clack-extensions`.

use core::fmt;
use std::collections::HashSet;
use std::ffi::CString;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use clack_extensions::audio_ports::{
    AudioPortFlags, AudioPortInfoBuffer, AudioPortRescanFlags, HostAudioPorts, HostAudioPortsImpl,
    PluginAudioPorts,
};
use clack_extensions::gui::{
    GuiApiType, GuiConfiguration, GuiSize, HostGui, HostGuiImpl, PluginGui,
};
use clack_extensions::latency::{HostLatency, HostLatencyImpl, PluginLatency};
use clack_extensions::log::{HostLog, HostLogImpl, LogSeverity};
use clack_extensions::note_ports::{
    HostNotePorts, HostNotePortsImpl, NoteDialect, NoteDialects, NotePortInfoBuffer,
    NotePortRescanFlags, PluginNotePorts,
};
use clack_extensions::params::{
    HostParams, HostParamsImplMainThread, HostParamsImplShared, ParamClearFlags, ParamInfoBuffer,
    ParamInfoFlags, ParamRescanFlags, PluginParams,
};
use clack_extensions::state::{HostState, HostStateImpl, PluginState};
use clack_extensions::tail::{HostTail, HostTailImpl, PluginTail, TailLength};
use clack_host::events::event_types::{
    MidiEvent, NoteChokeEvent, NoteOffEvent, NoteOnEvent, ParamModEvent, ParamValueEvent,
    TransportEvent, TransportFlags,
};
use clack_host::events::io::{OutputEventBuffer, TryPushError};
use clack_host::events::spaces::CoreEventSpace;
use clack_host::events::{EventFlags, EventHeader, Match, Pckn, UnknownEvent};
use clack_host::prelude::*;
use clack_host::utils::{BeatTime, ClapId, SecondsTime};
use daw_core::{MAX_TRACKS, PPQ, TimeSignature};

use crate::sequencer::AudioRenderContext;

/// Input events per plug-in per block (preallocated; never grows on the RT thread).
const CLAP_EVENT_CAPACITY: usize = 1024;
/// Slots only note-offs, pedal releases and chokes may use, so a block
/// saturated by automation, modulation or chords can still release voices.
const RELEASE_RESERVE: usize = 128;
/// Slots parameter values and modulation may not use, so automation and
/// modulators can never starve notes (lowest-priority events drop first).
const PARAM_RESERVE: usize = 384;
const MAX_PLUGIN_CHANNELS: usize = 8;
const MAX_SCAN_DEPTH: usize = 8;
pub(crate) const MAX_PLUGIN_LATENCY: usize = 32_768;

static NEXT_CLAP_INSTANCE_ID: AtomicU64 = AtomicU64::new(1);

/// Role of a CLAP plugin mounted on a track.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClapPluginRole {
    /// Instrument plugin generating track audio from MIDI / CLAP note events.
    Instrument,
    /// Stereo audio effect in slot `n` of the track's insert chain (processed in slot order).
    Effect(u8),
}

/// Insert-effect slots per track.
pub const MAX_TRACK_EFFECTS: usize = daw_core::MAX_TRACK_EFFECTS;

impl ClapPluginRole {
    #[must_use]
    pub const fn is_effect(self) -> bool {
        matches!(self, Self::Effect(_))
    }
}

/// Errors raised during CLAP plugin scanning, instantiation, activation, or state I/O.
#[derive(Debug)]
pub enum ClapHostError {
    InvalidInput(String),
    EntryLoad(String),
    NoPluginFactory,
    PluginNotFound { path: PathBuf, plugin_id: String },
    Instance(String),
    ActivationFailed(String),
    StartProcessingFailed(String),
    LatencyTooHigh(u32),
    State(String),
    TrackCapacityReached,
    Editor(String),
}

impl fmt::Display for ClapHostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(msg) => write!(f, "invalid CLAP plugin input: {msg}"),
            Self::EntryLoad(msg) => write!(f, "failed to load CLAP bundle: {msg}"),
            Self::NoPluginFactory => write!(f, "CLAP bundle does not expose a plugin factory"),
            Self::PluginNotFound { path, plugin_id } => write!(
                f,
                "CLAP plugin '{plugin_id}' not found in {}",
                path.display()
            ),
            Self::Instance(msg) => write!(f, "CLAP plugin instantiation failed: {msg}"),
            Self::ActivationFailed(msg) => write!(f, "CLAP plugin activation failed: {msg}"),
            Self::StartProcessingFailed(msg) => {
                write!(f, "CLAP plugin failed to start processing: {msg}")
            }
            Self::LatencyTooHigh(samples) => write!(
                f,
                "plug-in latency of {samples} samples exceeds the supported {MAX_PLUGIN_LATENCY}"
            ),
            Self::State(msg) => write!(f, "CLAP state error: {msg}"),
            Self::TrackCapacityReached => write!(f, "CLAP plugin rack track capacity reached"),
            Self::Editor(msg) => write!(f, "CLAP plug-in editor: {msg}"),
        }
    }
}

impl std::error::Error for ClapHostError {}

/// Metadata and current value for a single CLAP plugin parameter.
#[derive(Debug, Clone, PartialEq)]
pub struct ClapParamInfo {
    pub id: u32,
    pub name: String,
    pub module: String,
    pub min_value: f64,
    pub max_value: f64,
    pub default_value: f64,
    pub value: f64,
    pub display: String,
    pub is_stepped: bool,
    pub is_readonly: bool,
}

/// Metadata discovered for a single CLAP plugin entry on disk.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredClapPlugin {
    pub path: PathBuf,
    pub id: String,
    pub name: String,
    pub vendor: Option<String>,
    pub version: Option<String>,
    pub description: Option<String>,
    pub features: Vec<String>,
    pub is_instrument: bool,
    pub is_effect: bool,
    /// Declares a second (sidechain) input port.
    #[serde(default)]
    pub has_sidechain: bool,
}

/// Returns standard OS-specific CLAP search directories (plus `CLAP_PATH` overrides).
#[must_use]
pub fn default_clap_search_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let mut seen = HashSet::new();

    let mut push_unique = |p: PathBuf| {
        if !p.as_os_str().is_empty() && seen.insert(p.clone()) {
            paths.push(p);
        }
    };

    if let Some(clap_path_env) = std::env::var_os("CLAP_PATH") {
        for p in std::env::split_paths(&clap_path_env) {
            push_unique(p);
        }
    }

    #[cfg(target_os = "windows")]
    {
        if let Some(common) = std::env::var_os("COMMONPROGRAMFILES") {
            push_unique(PathBuf::from(common).join("CLAP"));
        } else {
            push_unique(PathBuf::from(r"C:\Program Files\Common Files\CLAP"));
        }
        if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
            push_unique(
                PathBuf::from(local_app_data)
                    .join("Programs")
                    .join("Common")
                    .join("CLAP"),
            );
        }
    }

    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            push_unique(PathBuf::from(home).join("Library/Audio/Plug-Ins/CLAP"));
        }
        push_unique(PathBuf::from("/Library/Audio/Plug-Ins/CLAP"));
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(home) = std::env::var_os("HOME") {
            let home_dir = PathBuf::from(home);
            push_unique(home_dir.join(".clap"));
            push_unique(home_dir.join(".local/lib/clap"));
        }
        push_unique(PathBuf::from("/usr/lib/clap"));
        push_unique(PathBuf::from("/usr/local/lib/clap"));
    }

    paths
}

/// Scans [`default_clap_search_paths()`] for `.clap` bundles and returns discovered descriptors.
#[must_use]
pub fn scan_clap_plugins() -> Vec<DiscoveredClapPlugin> {
    let paths = default_clap_search_paths();
    scan_clap_plugins_in(&paths)
}

/// Scans the provided `search_paths` directories for `.clap` bundles.
#[must_use]
pub fn scan_clap_plugins_in(search_paths: &[PathBuf]) -> Vec<DiscoveredClapPlugin> {
    let bundle_paths = clap_bundle_paths(search_paths);
    scan_bundles(bundle_paths)
}

pub fn clap_bundle_paths(search_paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut bundle_paths = Vec::new();
    let mut visited_files = HashSet::new();

    for root in search_paths {
        collect_clap_bundles(root, 0, &mut visited_files, &mut bundle_paths);
    }

    let mut bundles: Vec<_> = bundle_paths
        .into_iter()
        .filter_map(|p| lexically_normalized(&p))
        .filter(|p| is_inside_search_paths(p, search_paths))
        .collect();
    bundles.sort();
    // Two links to one bundle are one plug-in.
    let mut seen = HashSet::new();
    bundles.retain(|p| seen.insert(p.canonicalize().unwrap_or_else(|_| p.clone())));
    bundles
}

/// Absolute form of `path` with `.` and `..` resolved by name, keeping symlinks as they are.
fn lexically_normalized(path: &Path) -> Option<PathBuf> {
    let absolute = std::path::absolute(path).ok()?;
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if !normalized.pop() {
                    return None;
                }
            }
            other => normalized.push(other),
        }
    }
    Some(normalized)
}

/// Whether `path` (already normalized) sits in one of `roots`. A bundle placed in a CLAP
/// folder as a symlink (Nix, Stow, Homebrew) counts by where the link is, and a bundle
/// reached through a symlinked folder counts by where it really is.
fn is_inside_search_paths(path: &Path, roots: &[PathBuf]) -> bool {
    let canonical = path.canonicalize().ok();
    roots.iter().any(|root| {
        lexically_normalized(root).is_some_and(|root| path.starts_with(root))
            || canonical.as_ref().is_some_and(|canonical| {
                root.canonicalize()
                    .is_ok_and(|root| canonical.starts_with(root))
            })
    })
}

/// Pseudo bundle path under which OverDAW's built-in plugins are saved in projects.
pub const BUILTIN_BUNDLE_PATH: &str = daw_core::BUILTIN_CLAP_BUNDLE;

/// Whether `path` names OverDAW's in-process built-in plugin bundle rather than a file.
#[must_use]
pub fn is_builtin_bundle(path: &Path) -> bool {
    path.as_os_str() == BUILTIN_BUNDLE_PATH
}

fn builtin_entry() -> Result<PluginEntry, ClapHostError> {
    PluginEntry::load_from_clack::<daw_plugins::OverDawEntry>(c"builtin:overdaw")
        .map_err(|err| ClapHostError::EntryLoad(err.to_string()))
}

/// Whether a saved `bundle_path` can load on this machine as-is: an
/// existing `.clap` inside a configured CLAP directory (or a built-in).
#[must_use]
pub fn bundle_path_loads_here(bundle_path: &str) -> bool {
    let path = Path::new(bundle_path);
    if is_builtin_bundle(path) {
        return true;
    }
    lexically_normalized(path).is_some_and(|path| {
        path.exists()
            && path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("clap"))
            && is_inside_search_paths(&path, &default_clap_search_paths())
    })
}

/// Re-points third-party plug-ins whose saved `bundle_path` cannot load on
/// this machine (a project from another OS, user account or install
/// location) at a locally scanned bundle exposing the same CLAP
/// `plugin_id`. State, parameters and automation are untouched. Plug-ins
/// with no local match keep their saved path (and state) so saving never
/// destroys them. Returns how many plug-ins were relinked.
pub fn relink_missing_plugins(
    project: &mut daw_core::Project,
    discovered: &[DiscoveredClapPlugin],
) -> usize {
    let local = |cfg: &daw_core::ClapPluginConfig| -> Option<String> {
        if bundle_path_loads_here(&cfg.bundle_path) {
            return None;
        }
        discovered
            .iter()
            .find(|plugin| plugin.id == cfg.plugin_id)
            .map(|plugin| plugin.path.display().to_string())
    };
    let mut relinked = 0;
    for shared in &mut project.tracks {
        let needs = shared
            .clap_instrument
            .iter()
            .chain(&shared.clap_effects)
            .chain(&shared.legacy_clap_effect)
            .any(|cfg| local(cfg).is_some());
        if !needs {
            continue;
        }
        let track = &mut **shared;
        for cfg in track
            .clap_instrument
            .iter_mut()
            .chain(track.clap_effects.iter_mut())
            .chain(track.legacy_clap_effect.iter_mut())
        {
            if let Some(path) = local(cfg) {
                cfg.bundle_path = path;
                relinked += 1;
            }
        }
    }
    for cfg in &mut project.master_effects {
        if let Some(path) = local(cfg) {
            cfg.bundle_path = path;
            relinked += 1;
        }
    }
    relinked
}

/// A 100 %-wet built-in reverb (or delay) for a new return track.
#[must_use]
pub fn builtin_return_effect(delay: bool) -> daw_core::ClapPluginConfig {
    let (id, name) = if delay {
        (daw_plugins::DELAY_ID, "OverDAW Delay")
    } else {
        (daw_plugins::REVERB_ID, "OverDAW Reverb")
    };
    daw_core::ClapPluginConfig {
        uid: 0,
        bundle_path: BUILTIN_BUNDLE_PATH.to_owned(),
        plugin_id: id.to_owned(),
        plugin_name: name.to_owned(),
        bypassed: false,
        isolated: false,
        state_blob: daw_plugins::fully_wet_state(id).unwrap_or_default().into(),
        sidechain_track_id: None,
    }
}

/// Packs decoded stereo PCM into the sampler's extra-state payload (see
/// `daw_plugins::sampler::pack_sample_state`).
#[must_use]
pub fn pack_sampler_state(sample_rate: u32, left: &[f32], right: &[f32]) -> Vec<u8> {
    daw_plugins::sampler::pack_sample_state(sample_rate, left, right)
}

/// Packs a sample into a full sampler state blob (params preserved from
/// `existing_state`, sample in the extra section) ready to store as a
/// plug-in's `state_blob`.
#[must_use]
pub fn pack_full_state(
    existing_state: &[u8],
    sample_rate: u32,
    left: &[f32],
    right: &[f32],
) -> Vec<u8> {
    daw_plugins::sampler::pack_full_state(existing_state, sample_rate, left, right)
}

/// Like [`pack_full_state`], plus an `ODSL` slice table: key `base_key + i`
/// plays slice `i` at unity pitch.
#[must_use]
pub fn pack_sliced_sampler_state(
    existing_state: &[u8],
    sample_rate: u32,
    left: &[f32],
    right: &[f32],
    base_key: u8,
    slices: &[(u32, u32)],
) -> Vec<u8> {
    daw_plugins::sampler::pack_sliced_sampler_state(
        existing_state,
        sample_rate,
        left,
        right,
        base_key,
        slices,
    )
}

pub use daw_plugins::{
    DrumPadMeta, clear_pad_in_state, decode_pad_peaks, parse_pad_metas, update_pad_in_state,
};

/// One factory preset ready to apply: display name plus a full state blob.
pub struct FactoryPresetInfo {
    pub name: String,
    pub state_blob: Vec<u8>,
}

/// Factory presets for a built-in plug-in (empty for third-party plug-ins).
#[must_use]
pub fn factory_presets(plugin_id: &str) -> Vec<FactoryPresetInfo> {
    daw_plugins::presets::factory_presets_for(plugin_id)
        .iter()
        .map(|preset| FactoryPresetInfo {
            name: preset.name.to_owned(),
            state_blob: daw_plugins::preset_state(preset.plugin_id, preset.params)
                .unwrap_or_default(),
        })
        .collect()
}

/// Descriptors for OverDAW's built-in instruments and effects (always available, no scan needed).
#[must_use]
pub fn builtin_clap_plugins() -> Vec<DiscoveredClapPlugin> {
    let mut discovered = Vec::new();
    if let Ok(entry) = builtin_entry() {
        describe_entry(
            &entry,
            Path::new(BUILTIN_BUNDLE_PATH),
            &mut HashSet::new(),
            &mut discovered,
        );
    }
    discovered
}

fn scan_bundles(bundle_paths: Vec<PathBuf>) -> Vec<DiscoveredClapPlugin> {
    let mut discovered = Vec::new();
    let mut seen_plugins = HashSet::new();

    for bundle_path in bundle_paths {
        // SAFETY: `PluginEntry::load` invokes external dynamic library entrypoints per CLAP spec.
        let Ok(entry) = (unsafe { PluginEntry::load(&bundle_path) }) else {
            continue;
        };
        describe_entry(&entry, &bundle_path, &mut seen_plugins, &mut discovered);
    }

    discovered.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
    discovered
}

fn describe_entry(
    entry: &PluginEntry,
    bundle_path: &Path,
    seen_plugins: &mut HashSet<(PathBuf, String)>,
    discovered: &mut Vec<DiscoveredClapPlugin>,
) {
    {
        let Some(factory) = entry.get_plugin_factory() else {
            return;
        };

        for descriptor in factory.plugin_descriptors() {
            let Some(id_cstr) = descriptor.id() else {
                continue;
            };
            let id = id_cstr.to_string_lossy().into_owned();
            if id.trim().is_empty() {
                continue;
            }
            if !seen_plugins.insert((bundle_path.to_path_buf(), id.clone())) {
                continue;
            }

            let name = descriptor
                .name()
                .map(|s| s.to_string_lossy().into_owned())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| id.clone());
            let vendor = descriptor
                .vendor()
                .map(|s| s.to_string_lossy().into_owned())
                .filter(|s| !s.trim().is_empty());
            let version = descriptor
                .version()
                .map(|s| s.to_string_lossy().into_owned())
                .filter(|s| !s.trim().is_empty());
            let description = descriptor
                .description()
                .map(|s| s.to_string_lossy().into_owned())
                .filter(|s| !s.trim().is_empty());

            let features: Vec<String> = descriptor
                .features()
                .map(|f| f.to_string_lossy().into_owned())
                .collect();

            let is_instrument = features.iter().any(|feat| {
                matches!(
                    feat.to_ascii_lowercase().as_str(),
                    "instrument" | "synthesizer" | "sampler" | "drum" | "drum-machine"
                )
            });
            let is_effect = features
                .iter()
                .any(|feat| feat.eq_ignore_ascii_case("audio-effect"))
                || !is_instrument;

            let has_sidechain = id == "org.overdaw.compressor";
            discovered.push(DiscoveredClapPlugin {
                path: bundle_path.to_path_buf(),
                id,
                name,
                vendor,
                version,
                description,
                features,
                is_instrument,
                is_effect,
                has_sidechain,
            });
        }
    }
}

/// A `.clap` file, or on macOS a `.clap` bundle directory. Elsewhere a directory named
/// `*.clap` is just a folder (Cardinal ships `Cardinal.clap\` holding several plug-ins).
fn is_clap_bundle(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("clap"))
        && (cfg!(target_os = "macos") || !path.is_dir())
}

fn collect_clap_bundles(
    dir: &Path,
    depth: usize,
    visited: &mut HashSet<PathBuf>,
    out: &mut Vec<PathBuf>,
) {
    if depth > MAX_SCAN_DEPTH || !dir.exists() {
        return;
    }
    if is_clap_bundle(dir) {
        if visited.insert(dir.to_path_buf()) {
            out.push(dir.to_path_buf());
        }
        return;
    }

    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if is_clap_bundle(&path) {
            if visited.insert(path.clone()) {
                out.push(path);
            }
        } else if path.is_dir() {
            collect_clap_bundles(&path, depth + 1, visited, out);
        }
    }
}

/// Thread-safe CLAP host handler storing atomic plugin notifications and queried extensions.
#[derive(Default)]
pub struct OverDawSharedHandler {
    restart_requested: AtomicBool,
    process_requested: AtomicBool,
    callback_requested: AtomicBool,
    flush_requested: AtomicBool,
    params_applied: AtomicBool,
    log_warning_or_error_count: AtomicU64,
    audio_ports: OnceLock<Option<PluginAudioPorts>>,
    note_ports: OnceLock<Option<PluginNotePorts>>,
    params: OnceLock<Option<PluginParams>>,
    state: OnceLock<Option<PluginState>>,
    latency: OnceLock<Option<PluginLatency>>,
    tail: OnceLock<Option<PluginTail>>,
    gui: OnceLock<Option<PluginGui>>,
    /// The plug-in reported its floating editor window was closed (by the user or itself).
    gui_closed: AtomicBool,
    gui_show_requested: AtomicBool,
    gui_hide_requested: AtomicBool,
}

impl OverDawSharedHandler {
    /// Forgets editor show/hide/close requests left over from a previous editor window.
    fn clear_gui_requests(&self) {
        self.gui_closed.store(false, Ordering::Release);
        self.gui_show_requested.store(false, Ordering::Release);
        self.gui_hide_requested.store(false, Ordering::Release);
    }

    /// Atomically reads and clears the plugin's `request_callback` flag.
    #[must_use]
    pub fn take_callback_requested(&self) -> bool {
        self.callback_requested.swap(false, Ordering::AcqRel)
    }

    /// Atomically reads and clears the plugin's `request_restart` flag.
    #[must_use]
    pub fn take_restart_requested(&self) -> bool {
        self.restart_requested.swap(false, Ordering::AcqRel)
    }

    /// Returns true if the plugin requested parameter flush.
    #[must_use]
    pub fn take_flush_requested(&self) -> bool {
        self.flush_requested.swap(false, Ordering::AcqRel)
    }

    /// Total warning/error/fatal logs emitted by the plugin.
    #[must_use]
    pub fn log_issue_count(&self) -> u64 {
        self.log_warning_or_error_count.load(Ordering::Relaxed)
    }
}

impl<'a> SharedHandler<'a> for OverDawSharedHandler {
    fn initializing(&self, instance: InitializingPluginHandle<'a>) {
        let _ = self.audio_ports.set(instance.get_extension());
        let _ = self.note_ports.set(instance.get_extension());
        let _ = self.params.set(instance.get_extension());
        let _ = self.state.set(instance.get_extension());
        let _ = self.latency.set(instance.get_extension());
        let _ = self.tail.set(instance.get_extension());
        let _ = self.gui.set(instance.get_extension());
    }

    fn request_restart(&self) {
        self.restart_requested.store(true, Ordering::Release);
    }

    fn request_process(&self) {
        self.process_requested.store(true, Ordering::Release);
    }

    fn request_callback(&self) {
        self.callback_requested.store(true, Ordering::Release);
    }
}

impl HostLogImpl for OverDawSharedHandler {
    fn log(&self, severity: LogSeverity, _message: &str) {
        // Real-time safe: never allocate, lock, or print on the audio thread.
        if severity >= LogSeverity::Warning {
            self.log_warning_or_error_count
                .fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl HostGuiImpl for OverDawSharedHandler {
    fn resize_hints_changed(&self) {}

    fn request_resize(&self, _new_size: GuiSize) -> Result<(), HostError> {
        // Floating editors own their window and resize it themselves.
        Ok(())
    }

    fn request_show(&self) -> Result<(), HostError> {
        self.gui_show_requested.store(true, Ordering::Release);
        Ok(())
    }

    fn request_hide(&self) -> Result<(), HostError> {
        self.gui_hide_requested.store(true, Ordering::Release);
        Ok(())
    }

    fn closed(&self, _was_destroyed: bool) {
        self.gui_closed.store(true, Ordering::Release);
    }
}

impl HostParamsImplShared for OverDawSharedHandler {
    fn request_flush(&self) {
        self.flush_requested.store(true, Ordering::Release);
    }
}

/// Allocation-free output-event sink that only records whether the plug-in
/// reported a parameter change (value or gesture end). Plug-in-generated
/// events are not routed anywhere; the flag lets the host know the plug-in's
/// saved state is stale without polling `save_state` every frame.
#[derive(Default)]
struct ParamOutputDetector {
    changed: bool,
}

impl OutputEventBuffer for ParamOutputDetector {
    fn try_push(&mut self, event: &UnknownEvent) -> Result<(), TryPushError> {
        if matches!(
            event.as_core_event(),
            Some(CoreEventSpace::ParamValue(_) | CoreEventSpace::ParamGestureEnd(_))
        ) {
            self.changed = true;
        }
        Ok(())
    }
}

/// Main-thread CLAP host handler receiving non-RT extension notifications.
pub struct OverDawMainThreadHandler<'a> {
    shared: &'a OverDawSharedHandler,
    state_dirty: AtomicBool,
    params_rescan_flags: AtomicU32,
    latency_changed: AtomicBool,
    ports_rescan_requested: AtomicBool,
}

impl<'a> OverDawMainThreadHandler<'a> {
    fn new(shared: &'a OverDawSharedHandler) -> Self {
        Self {
            shared,
            state_dirty: AtomicBool::new(false),
            params_rescan_flags: AtomicU32::new(0),
            latency_changed: AtomicBool::new(false),
            ports_rescan_requested: AtomicBool::new(false),
        }
    }

    #[must_use]
    pub fn take_state_dirty(&self) -> bool {
        self.state_dirty.swap(false, Ordering::AcqRel)
    }

    #[must_use]
    pub fn shared(&self) -> &OverDawSharedHandler {
        self.shared
    }
}

impl<'a> MainThreadHandler<'a> for OverDawMainThreadHandler<'a> {}

impl HostStateImpl for OverDawMainThreadHandler<'_> {
    fn mark_dirty(&self) {
        self.state_dirty.store(true, Ordering::Release);
    }
}

impl HostLatencyImpl for OverDawMainThreadHandler<'_> {
    fn changed(&self) {
        self.latency_changed.store(true, Ordering::Release);
    }
}

impl HostAudioPortsImpl for OverDawMainThreadHandler<'_> {
    fn is_rescan_flag_supported(&self, _flag: AudioPortRescanFlags) -> bool {
        true
    }

    fn rescan(&self, _flags: AudioPortRescanFlags) {
        self.ports_rescan_requested.store(true, Ordering::Release);
    }
}

impl HostNotePortsImpl for OverDawMainThreadHandler<'_> {
    fn supported_dialects(&self) -> NoteDialects {
        NoteDialects::CLAP | NoteDialects::MIDI
    }

    fn rescan(&self, _flags: NotePortRescanFlags) {
        self.ports_rescan_requested.store(true, Ordering::Release);
    }
}

impl HostParamsImplMainThread for OverDawMainThreadHandler<'_> {
    fn rescan(&self, flags: ParamRescanFlags) {
        self.params_rescan_flags
            .fetch_or(flags.bits(), Ordering::AcqRel);
    }

    fn clear(&self, _param_id: ClapId, _flags: ParamClearFlags) {}
}

/// Audio-thread CLAP handler tracking tail updates without allocations or locks.
#[derive(Default)]
pub struct OverDawAudioProcessorHandler {
    tail_changed: bool,
}

impl AudioProcessorHandler<'_> for OverDawAudioProcessorHandler {}

impl HostTailImpl for OverDawAudioProcessorHandler {
    fn changed(&mut self) {
        self.tail_changed = true;
    }
}

/// OverDAW `clack-host` host specification implementing the CLAP thread model and standard extensions.
pub struct OverDawClapHost;

impl OverDawClapHost {
    /// Returns OverDAW's standard CLAP [`HostInfo`] metadata descriptor.
    pub fn host_info() -> Result<HostInfo, ClapHostError> {
        HostInfo::new(
            "OverDAW",
            "OverDAW",
            "https://overdaw.local",
            env!("CARGO_PKG_VERSION"),
        )
        .map_err(|err| ClapHostError::InvalidInput(err.to_string()))
    }
}

impl HostHandlers for OverDawClapHost {
    type Shared<'a> = OverDawSharedHandler;
    type MainThread<'a> = OverDawMainThreadHandler<'a>;
    type AudioProcessor<'a> = OverDawAudioProcessorHandler;

    fn declare_extensions(builder: &mut HostExtensions<Self>, _: &Self::Shared<'_>) {
        builder
            .register::<HostLog>()
            .register::<HostAudioPorts>()
            .register::<HostNotePorts>()
            .register::<HostParams>()
            .register::<HostState>()
            .register::<HostLatency>()
            .register::<HostTail>()
            .register::<HostGui>();
    }
}

/// CLAP's infinite-tail sentinel (`clap/ext/tail.h`): any reported tail
/// `>= i32::MAX` means the plug-in rings forever. Tail queries in this module
/// are normalized so they never exceed this value; callers must cap it to a
/// finite render length instead of rendering that many frames.
pub const CLAP_INFINITE_TAIL: u32 = i32::MAX as u32;

/// Main-thread owner of an instantiated CLAP plugin and its metadata/state handles.
pub struct LoadedClapPlugin {
    instance_id: u64,
    pub bundle_path: String,
    pub plugin_id: String,
    pub plugin_name: String,
    pub role: ClapPluginRole,
    pub instance: PluginInstance<OverDawClapHost>,
    /// Whether the plug-in declared a second (sidechain) input port.
    has_sidechain: bool,
    /// Whether the plug-in's own floating editor window currently exists.
    gui_open: bool,
    /// Sticky "saved state is stale" flag, accumulated from `mark_dirty`,
    /// applied host parameter changes and plug-in parameter output until the
    /// host snapshots the state (see [`Self::save_state_if_dirty`]).
    dirty: bool,
    /// CLAP `tail` reported at the last activation (see [`Self::tail_frames`]).
    tail_frames: u32,
}

impl Drop for LoadedClapPlugin {
    fn drop(&mut self) {
        // The GUI must be destroyed before the plug-in instance goes away.
        self.close_editor();
    }
}

impl fmt::Debug for LoadedClapPlugin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoadedClapPlugin")
            .field("instance_id", &self.instance_id)
            .field("bundle_path", &self.bundle_path)
            .field("plugin_id", &self.plugin_id)
            .field("plugin_name", &self.plugin_name)
            .field("role", &self.role)
            .finish_non_exhaustive()
    }
}

impl LoadedClapPlugin {
    /// Loads a `.clap` bundle from disk, restores optional state bytes, activates audio
    /// processing at `sample_rate`, and returns `(LoadedClapPlugin, Box<ClapAudioNode>)`.
    pub fn load_from_path(
        path: &Path,
        plugin_id: &str,
        plugin_name: &str,
        role: ClapPluginRole,
        sample_rate: u32,
        max_frames: usize,
        initial_state: Option<&[u8]>,
    ) -> Result<(Self, Box<ClapAudioNode>), ClapHostError> {
        if is_builtin_bundle(path) {
            return Self::load_from_entry(
                &builtin_entry()?,
                BUILTIN_BUNDLE_PATH,
                plugin_id,
                plugin_name,
                role,
                sample_rate,
                max_frames,
                initial_state,
            );
        }
        // SAFETY: Loading external `.clap` bundles invokes OS dynamic library entrypoints per CLAP spec.
        let path = lexically_normalized(path)
            .filter(|path| path.exists())
            .ok_or_else(|| ClapHostError::EntryLoad(format!("{} not found", path.display())))?;
        let trusted = path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("clap"))
            && is_inside_search_paths(&path, &default_clap_search_paths());
        if !trusted {
            return Err(ClapHostError::InvalidInput(
                "Install the plugin in a configured CLAP directory before loading this project"
                    .into(),
            ));
        }
        let entry = unsafe { PluginEntry::load(&path) }
            .map_err(|err| ClapHostError::EntryLoad(err.to_string()))?;

        Self::load_from_entry(
            &entry,
            &path.display().to_string(),
            plugin_id,
            plugin_name,
            role,
            sample_rate,
            max_frames,
            initial_state,
        )
    }

    /// Instantiates a CLAP plugin from an already-loaded [`PluginEntry`], activates it, and
    /// prepares an RT-safe [`ClapAudioNode`].
    #[allow(clippy::too_many_arguments)]
    pub fn load_from_entry(
        entry: &PluginEntry,
        bundle_path: &str,
        plugin_id: &str,
        plugin_name: &str,
        role: ClapPluginRole,
        sample_rate: u32,
        max_frames: usize,
        initial_state: Option<&[u8]>,
    ) -> Result<(Self, Box<ClapAudioNode>), ClapHostError> {
        let trimmed_id = plugin_id.trim();
        if trimmed_id.is_empty() {
            return Err(ClapHostError::InvalidInput(
                "plugin_id must not be empty".to_owned(),
            ));
        }
        let id_cstr = CString::new(trimmed_id)
            .map_err(|err| ClapHostError::InvalidInput(format!("invalid plugin_id: {err}")))?;
        let host_info = OverDawClapHost::host_info()?;

        let factory = entry
            .get_plugin_factory()
            .ok_or(ClapHostError::NoPluginFactory)?;
        let resolved_name = factory
            .plugin_descriptors()
            .find(|d| d.id() == Some(id_cstr.as_c_str()))
            .and_then(|d| d.name())
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| {
                if plugin_name.trim().is_empty() {
                    trimmed_id.to_owned()
                } else {
                    plugin_name.to_owned()
                }
            });

        let mut instance = PluginInstance::<OverDawClapHost>::new(
            |_| OverDawSharedHandler::default(),
            |shared| OverDawMainThreadHandler::new(shared),
            entry,
            id_cstr.as_c_str(),
            &host_info,
        )
        .map_err(|err| ClapHostError::Instance(err.to_string()))?;

        if let Some(blob) = initial_state
            && !blob.is_empty()
        {
            try_load_instance_state(&mut instance, blob)?;
        }

        let node = ClapAudioNode::activate_from_instance(
            &mut instance,
            role,
            trimmed_id.to_owned(),
            resolved_name.clone(),
            sample_rate,
            max_frames,
        )?;

        let loaded = Self {
            instance_id: node.instance_id(),
            bundle_path: bundle_path.to_owned(),
            plugin_id: trimmed_id.to_owned(),
            plugin_name: resolved_name,
            role,
            instance,
            has_sidechain: node.has_sidechain(),
            gui_open: false,
            dirty: false,
            tail_frames: node.tail_frames(),
        };
        Ok((loaded, Box::new(node)))
    }

    /// Unique instance ID linking this main-thread handle with its [`ClapAudioNode`].
    #[must_use]
    pub const fn instance_id(&self) -> u64 {
        self.instance_id
    }

    /// Whether the plug-in declared a second (sidechain) input port.
    #[must_use]
    pub const fn has_sidechain(&self) -> bool {
        self.has_sidechain
    }

    /// Tail length in frames reported through the plug-in's CLAP `tail`
    /// extension, `0` when the plug-in does not implement it.
    ///
    /// `clack-host` only exposes `tail.get` through the audio-processor
    /// handle, so the value is queried on this (main/export) thread right
    /// after activation, before the node ever reaches the audio thread, and
    /// reflects the state loaded at that point. Infinite tails are normalized
    /// to [`CLAP_INFINITE_TAIL`]; finite values are always below it.
    #[must_use]
    pub fn tail_frames(&mut self) -> u32 {
        self.tail_frames
    }

    /// Saves the plugin's opaque state via the CLAP `state` extension if supported;
    /// otherwise a snapshot of its parameter values (see [`PARAM_SNAPSHOT_MAGIC`]), empty
    /// when it has neither extension.
    pub fn save_state(&mut self) -> Result<Vec<u8>, ClapHostError> {
        let Some(state_ext) = self
            .instance
            .access_shared_handler(|h| h.state.get().copied().flatten())
        else {
            return Ok(snapshot_param_values(&mut self.instance));
        };
        let mut buf = Vec::new();
        let handle = self.instance.plugin_handle();
        state_ext
            .save(&handle, &mut buf)
            .map_err(|err| ClapHostError::State(err.to_string()))?;
        Ok(buf)
    }

    /// Restores the plugin's opaque state via the CLAP `state` extension if supported.
    ///
    /// A parameter snapshot from a plug-in without `state` can only be replayed while the
    /// instance is inactive; on an active instance this fails, so the caller reloads the
    /// plug-in with the blob as its initial state.
    pub fn load_state(&mut self, blob: &[u8]) -> Result<(), ClapHostError> {
        try_load_instance_state(&mut self.instance, blob)
    }

    /// Dispatches any pending main-thread callbacks requested by the plugin.
    pub fn poll_main_thread(&mut self) {
        let needs_callback = self
            .instance
            .access_shared_handler(OverDawSharedHandler::take_callback_requested);
        if needs_callback {
            self.instance.call_on_main_thread_callback();
        }
    }

    pub fn take_params_rescan(&self) -> bool {
        self.instance
            .access_handler(|h| h.params_rescan_flags.swap(0, Ordering::AcqRel) != 0)
    }

    pub fn take_restart_requested(&self) -> bool {
        self.instance
            .access_shared_handler(OverDawSharedHandler::take_restart_requested)
            | self.instance.access_handler(|handler| {
                // A new latency only takes effect on re-activation, which a restart does.
                handler.ports_rescan_requested.swap(false, Ordering::AcqRel)
                    | handler.latency_changed.swap(false, Ordering::AcqRel)
            })
    }

    fn take_state_dirty(&self) -> bool {
        self.instance
            .access_handler(|handler| handler.take_state_dirty())
            | self
                .instance
                .access_shared_handler(|h| h.params_applied.swap(false, Ordering::AcqRel))
    }

    /// Folds pending dirty notifications into the sticky flag and returns it.
    /// Does not clear it: only a snapshot ([`Self::save_state_if_dirty`]) does.
    pub fn poll_dirty(&mut self) -> bool {
        self.dirty |= self.take_state_dirty();
        self.dirty
    }

    /// Marks the saved state stale (e.g. after the host changed it out of band).
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Saves state only when it may have changed since the last snapshot:
    /// the plug-in marked itself dirty, applied or emitted a parameter change,
    /// or its own editor is open (editors may change state without telling
    /// the host). Returns `None` when the last snapshot is still current.
    pub fn save_state_if_dirty(&mut self) -> Option<Result<Vec<u8>, ClapHostError>> {
        if !(self.poll_dirty() || self.gui_open) {
            return None;
        }
        let result = self.save_state();
        if result.is_ok() {
            self.dirty = false;
        }
        Some(result)
    }

    /// Unconditionally saves state and clears the dirty flag (forced snapshots).
    pub fn save_state_clearing_dirty(&mut self) -> Result<Vec<u8>, ClapHostError> {
        self.poll_dirty();
        let result = self.save_state();
        if result.is_ok() {
            self.dirty = false;
        }
        result
    }

    /// Activates the same plug-in instance after its previous node has been returned and deactivated.
    pub fn reactivate(
        &mut self,
        sample_rate: u32,
        max_frames: usize,
    ) -> Result<Box<ClapAudioNode>, ClapHostError> {
        let node = ClapAudioNode::activate_from_instance(
            &mut self.instance,
            self.role,
            self.plugin_id.clone(),
            self.plugin_name.clone(),
            sample_rate,
            max_frames,
        )?;
        self.instance_id = node.instance_id();
        self.tail_frames = node.tail_frames();
        Ok(Box::new(node))
    }

    fn floating_gui(&mut self) -> Option<(PluginGui, GuiConfiguration<'static>)> {
        let gui = self
            .instance
            .access_shared_handler(|h| h.gui.get().copied().flatten())?;
        let handle = self.instance.plugin_handle();
        floating_api_candidates()
            .into_iter()
            .flatten()
            .map(|api_type| GuiConfiguration {
                api_type,
                is_floating: true,
            })
            .find(|&configuration| gui.is_api_supported(&handle, configuration))
            .map(|configuration| (gui, configuration))
    }

    /// Whether the plug-in can open its own floating editor window.
    #[must_use]
    pub fn has_editor(&mut self) -> bool {
        self.floating_gui().is_some()
    }

    /// Whether the plug-in's own editor window is open.
    #[must_use]
    pub const fn editor_open(&self) -> bool {
        self.gui_open
    }

    /// Opens (or re-shows) the plug-in's own floating editor window titled `title`.
    pub fn open_editor(&mut self, title: &str) -> Result<(), ClapHostError> {
        let unsupported =
            || ClapHostError::Editor("this plug-in has no floating editor window".to_owned());
        let (gui, configuration) = self.floating_gui().ok_or_else(unsupported)?;
        if !self.gui_open {
            self.instance
                .access_shared_handler(|h| h.clear_gui_requests());
        }
        let handle = self.instance.plugin_handle();
        if !self.gui_open {
            gui.create(&handle, configuration)
                .map_err(|err| ClapHostError::Editor(format!("could not create it: {err}")))?;
            self.gui_open = true;
            if let Ok(title) = std::ffi::CString::new(title.replace('\0', "")) {
                gui.suggest_title(&handle, &title);
            }
        }
        gui.show(&handle)
            .map_err(|err| ClapHostError::Editor(format!("could not show it: {err}")))
    }

    /// Hides and destroys the plug-in's editor window if it is open.
    pub fn close_editor(&mut self) {
        if !self.gui_open {
            return;
        }
        self.gui_open = false;
        // Editors may change opaque state without `mark_dirty`; closing the
        // window is the last chance to snapshot it. Keep the sticky dirty
        // flag set so `save_state_if_dirty` reads the plug-in again.
        self.dirty = true;
        self.instance
            .access_shared_handler(|h| h.clear_gui_requests());
        if let Some(gui) = self
            .instance
            .access_shared_handler(|h| h.gui.get().copied().flatten())
        {
            let handle = self.instance.plugin_handle();
            let _ = gui.hide(&handle);
            gui.destroy(&handle);
        }
    }

    /// Handles show/hide/close requests from the plug-in's editor. Call on the main thread.
    pub fn poll_editor(&mut self) {
        if !self.gui_open {
            return;
        }
        let (closed, show, hide) = self.instance.access_shared_handler(|h| {
            (
                h.gui_closed.swap(false, Ordering::AcqRel),
                h.gui_show_requested.swap(false, Ordering::AcqRel),
                h.gui_hide_requested.swap(false, Ordering::AcqRel),
            )
        });
        let Some(gui) = self
            .instance
            .access_shared_handler(|h| h.gui.get().copied().flatten())
        else {
            return;
        };
        let handle = self.instance.plugin_handle();
        if closed {
            // The user closed the floating window: release the editor's
            // resources, but keep a dirty flag so silent GUI state edits are
            // captured before recovery/save loses them.
            gui.destroy(&handle);
            self.gui_open = false;
            self.dirty = true;
        } else if hide {
            let _ = gui.hide(&handle);
        } else if show {
            let _ = gui.show(&handle);
        }
    }

    /// Returns the number of exposed CLAP parameters if the `params` extension is implemented.
    #[must_use]
    pub fn param_count(&mut self) -> u32 {
        let Some(params_ext) = self
            .instance
            .access_shared_handler(|h| h.params.get().copied().flatten())
        else {
            return 0;
        };
        let handle = self.instance.plugin_handle();
        params_ext.count(&handle)
    }

    /// Reads the hidden read-only meter parameter of a built-in plug-in
    /// (`METER_PARAM_ID`): gain-reduction dB for dynamics, voice bitmask
    /// for drums (returned as an exact f32). `None` for plug-ins without it.
    pub fn read_builtin_meter(&mut self) -> Option<f32> {
        let params_ext = self
            .instance
            .access_shared_handler(|h| h.params.get().copied().flatten())?;
        let handle = self.instance.plugin_handle();
        params_ext
            .get_value(&handle, ClapId::new(daw_plugins::METER_PARAM_ID))
            .map(|value| value as f32)
    }

    /// Lists all exposed CLAP parameters and their current values/formatted labels.
    #[must_use]
    pub fn list_params(&mut self) -> Vec<ClapParamInfo> {
        let Some(params_ext) = self
            .instance
            .access_shared_handler(|h| h.params.get().copied().flatten())
        else {
            return Vec::new();
        };
        let handle = self.instance.plugin_handle();
        // A buggy/malformed plug-in can report an absurd count: clamp it
        // before allocating (the unclamped capacity overflow panicked).
        let count = params_ext.count(&handle).min(MAX_PARAM_COUNT);
        let mut out = Vec::with_capacity(count as usize);
        let mut info_buf = ParamInfoBuffer::new();
        let mut text_buf = [0_u8; 128];
        for idx in 0..count {
            let Some(info) = params_ext.get_info(&handle, idx, &mut info_buf) else {
                continue;
            };
            if info.flags.contains(ParamInfoFlags::IS_HIDDEN) {
                continue;
            }
            // Validate the descriptor range before it reaches UI sliders.
            if !info.min_value.is_finite()
                || !info.max_value.is_finite()
                || info.min_value > info.max_value
            {
                continue;
            }
            let default_value = if info.default_value.is_finite() {
                info.default_value.clamp(info.min_value, info.max_value)
            } else {
                info.min_value
            };
            let raw_value = params_ext
                .get_value(&handle, info.id)
                .unwrap_or(default_value);
            let value = if raw_value.is_finite() {
                raw_value.clamp(info.min_value, info.max_value)
            } else {
                default_value
            };
            let display = params_ext
                .value_to_text(&handle, info.id, value, &mut text_buf)
                .ok()
                .map(|text| String::from_utf8_lossy(text).into_owned())
                .unwrap_or_else(|| format!("{value:.3}"));
            out.push(ClapParamInfo {
                id: info.id.get(),
                name: String::from_utf8_lossy(info.name).into_owned(),
                module: String::from_utf8_lossy(info.module).into_owned(),
                min_value: info.min_value,
                max_value: info.max_value,
                default_value,
                value,
                display,
                is_stepped: info.flags.contains(ParamInfoFlags::IS_STEPPED),
                is_readonly: info.flags.contains(ParamInfoFlags::IS_READONLY),
            });
        }
        out
    }

    /// Formats a parameter value using the plugin's `params.value_to_text` if available.
    #[must_use]
    pub fn format_param_value(&mut self, param_id: u32, value: f64) -> Option<String> {
        let params_ext = self
            .instance
            .access_shared_handler(|h| h.params.get().copied().flatten())?;
        let clap_id = ClapId::new(param_id);
        let handle = self.instance.plugin_handle();
        let mut text_buf = [0_u8; 128];
        params_ext
            .value_to_text(&handle, clap_id, value, &mut text_buf)
            .ok()
            .map(|text| String::from_utf8_lossy(text).into_owned())
    }

    /// Safely stops and deactivates a returned [`ClapAudioNode`] associated with this instance.
    pub fn deactivate_node(&mut self, node: Box<ClapAudioNode>) {
        let stopped = node.into_stopped();
        self.instance.deactivate(stopped);
    }
}

/// Queries the optional CLAP `tail` extension of a freshly activated (not yet
/// started) plug-in. Runs on the thread that owns `instance`, never on the
/// audio thread. Returns `0` without the extension and [`CLAP_INFINITE_TAIL`]
/// for infinite tails.
fn query_tail_frames(
    instance: &mut PluginInstance<OverDawClapHost>,
    stopped: &mut StoppedPluginAudioProcessor<OverDawClapHost>,
) -> u32 {
    let Some(tail_ext) = instance.access_shared_handler(|h| h.tail.get().copied().flatten()) else {
        return 0;
    };
    let tail = tail_ext.get(&stopped.plugin_handle());
    // `to_raw` maps `Infinite` to `i32::MAX`; finite values are already below it.
    TailLength::to_raw(&tail).min(CLAP_INFINITE_TAIL)
}

fn try_load_instance_state(
    instance: &mut PluginInstance<OverDawClapHost>,
    blob: &[u8],
) -> Result<(), ClapHostError> {
    let Some(state_ext) = instance.access_shared_handler(|h| h.state.get().copied().flatten())
    else {
        return replay_param_values(instance, blob);
    };
    let mut reader = Cursor::new(blob);
    let handle = instance.plugin_handle();
    state_ext
        .load(&handle, &mut reader)
        .map_err(|err| ClapHostError::State(err.to_string()))
}

/// Header of the parameter-value snapshot saved for plug-ins without the CLAP `state`
/// extension: `ODPV`, then a little-endian `u32` count and `count` pairs of `u32` id and
/// `f64` value.
pub const PARAM_SNAPSHOT_MAGIC: &[u8; 4] = b"ODPV";

/// Captures every writable parameter so a plug-in without `state` still keeps its
/// settings across save, undo and reload. Empty without the `params` extension.
fn snapshot_param_values(instance: &mut PluginInstance<OverDawClapHost>) -> Vec<u8> {
    let Some(params_ext) = instance.access_shared_handler(|h| h.params.get().copied().flatten())
    else {
        return Vec::new();
    };
    let handle = instance.plugin_handle();
    let count = params_ext.count(&handle).min(MAX_PARAM_COUNT);
    let mut info_buf = ParamInfoBuffer::new();
    let mut values = Vec::new();
    for idx in 0..count {
        let Some(info) = params_ext.get_info(&handle, idx, &mut info_buf) else {
            continue;
        };
        if info.flags.contains(ParamInfoFlags::IS_READONLY) {
            continue;
        }
        if let Some(value) = params_ext.get_value(&handle, info.id)
            && value.is_finite()
        {
            values.push((info.id.get(), value));
        }
    }
    if values.is_empty() {
        return Vec::new();
    }
    let mut blob = Vec::with_capacity(8 + values.len() * 12);
    blob.extend_from_slice(PARAM_SNAPSHOT_MAGIC);
    blob.extend_from_slice(&(values.len() as u32).to_le_bytes());
    for (id, value) in values {
        blob.extend_from_slice(&id.to_le_bytes());
        blob.extend_from_slice(&value.to_le_bytes());
    }
    blob
}

/// Parses a [`PARAM_SNAPSHOT_MAGIC`] blob; `None` when it is not one or is truncated.
fn parse_param_snapshot(blob: &[u8]) -> Option<Vec<(u32, f64)>> {
    let rest = blob.strip_prefix(PARAM_SNAPSHOT_MAGIC.as_slice())?;
    let (count, mut rest) = rest.split_first_chunk::<4>()?;
    let count = u32::from_le_bytes(*count);
    if count > MAX_PARAM_COUNT || rest.len() != count as usize * 12 {
        return None;
    }
    let mut values = Vec::with_capacity(count as usize);
    while let Some((id, tail)) = rest.split_first_chunk::<4>() {
        let (value, tail) = tail.split_first_chunk::<8>()?;
        values.push((u32::from_le_bytes(*id), f64::from_le_bytes(*value)));
        rest = tail;
    }
    Some(values)
}

/// Replays a parameter snapshot on a plug-in without the `state` extension. Blobs that
/// are not snapshots are ignored, as before, for plug-ins that have no way to load them.
fn replay_param_values(
    instance: &mut PluginInstance<OverDawClapHost>,
    blob: &[u8],
) -> Result<(), ClapHostError> {
    let Some(values) = parse_param_snapshot(blob) else {
        return Ok(());
    };
    let Some(params_ext) = instance.access_shared_handler(|h| h.params.get().copied().flatten())
    else {
        return Ok(());
    };
    let mut events = EventBuffer::with_capacity(values.len());
    for (id, value) in values {
        if value.is_finite() {
            events.push(&ParamValueEvent::new(
                0,
                ClapId::new(id),
                Pckn::match_all(),
                value,
            ));
        }
    }
    let Some(mut handle) = instance.inactive_plugin_handle() else {
        return Err(ClapHostError::State(
            "parameter snapshot needs an inactive plug-in".into(),
        ));
    };
    params_ext.flush(&mut handle, &events.as_input(), &mut OutputEvents::void());
    Ok(())
}

/// Upper bound on parameters collected from a plug-in descriptor: a buggy
/// plug-in reporting a huge count must not panic the host by allocation.
const MAX_PARAM_COUNT: u32 = 4096;

/// Captures (id, min, max, default, stepped) at activation for RT clamping.
/// Descriptors with non-finite or inverted ranges are skipped; the result
/// is sorted by id for binary search.
fn collect_param_specs(
    instance: &mut PluginInstance<OverDawClapHost>,
) -> Vec<(u32, f64, f64, f64, bool)> {
    let Some(params_ext) = instance.access_shared_handler(|h| h.params.get().copied().flatten())
    else {
        return Vec::new();
    };
    let handle = instance.plugin_handle();
    let count = params_ext.count(&handle).min(MAX_PARAM_COUNT);
    let mut info_buf = ParamInfoBuffer::new();
    let mut specs = Vec::new();
    for idx in 0..count {
        let Some(info) = params_ext.get_info(&handle, idx, &mut info_buf) else {
            continue;
        };
        if !info.min_value.is_finite()
            || !info.max_value.is_finite()
            || info.min_value > info.max_value
        {
            continue;
        }
        let default = if info.default_value.is_finite() {
            info.default_value.clamp(info.min_value, info.max_value)
        } else {
            info.min_value
        };
        specs.push((
            info.id.get(),
            info.min_value,
            info.max_value,
            default,
            info.flags.contains(ParamInfoFlags::IS_STEPPED),
        ));
    }
    specs.sort_by_key(|(id, ..)| *id);
    specs.dedup_by_key(|(id, ..)| *id);
    specs
}

/// Real-time audio-thread DSP node wrapping a started CLAP audio processor and pre-allocated
/// audio/event buffers (`assert_no_alloc`-clean during processing).
pub struct ClapAudioNode {
    instance_id: u64,
    plugin_id: String,
    plugin_name: String,
    role: ClapPluginRole,
    bypassed: bool,
    latency_samples: usize,
    /// CLAP `tail` queried right after activation (normalized, see
    /// [`CLAP_INFINITE_TAIL`]).
    tail_frames: u32,
    /// Parameter ranges (id, min, max, default, stepped) captured at
    /// activation, sorted by id for binary-search clamping on the audio
    /// thread. Plugins that rescan parameters dynamically can make this
    /// stale; unknown ids are then dropped rather than sent unclamped.
    param_specs: Vec<(u32, f64, f64, f64, bool)>,
    params: Option<PluginParams>,
    param_pending: bool,
    /// The plug-in emitted parameter output (e.g. its own editor moved a
    /// knob) since the last acknowledgement; its saved state is stale.
    plugin_param_output: bool,
    supports_clap_notes: bool,
    supports_midi_notes: bool,
    max_frames: usize,
    /// Started lazily on the audio thread (CLAP's `start_processing` is an audio-thread call)
    /// and stopped there again before the node is handed back for deactivation.
    processor: PluginAudioProcessor<OverDawClapHost>,
    /// `start_processing` failed; the node outputs silence (or passes audio through).
    start_failed: bool,
    input_ports: AudioPorts,
    output_ports: AudioPorts,
    in_bufs: Vec<Vec<Vec<f32>>>,
    out_bufs: Vec<Vec<Vec<f32>>>,
    in_map: PortMap,
    out_map: PortMap,
    input_events: EventBuffer,
    steady_time: u64,
    /// Sequenced notes currently sounding, with the CLAP note ID allocated
    /// for each. Sequencer/Note-FX note IDs are 64-bit; CLAP note IDs are
    /// 31-bit, so the node allocates its own per-voice IDs instead of
    /// truncating (which made loop repeats and chord voices collide).
    held_seq_notes: [Option<HeldNote>; MAX_HELD_SEQ_NOTES],
    next_clap_note_id: u32,
    /// MIDI channel (0..=15) the node's notes, controllers and bends are
    /// sent on: the track's MIDI channel setting, so multi-timbral
    /// instruments can be addressed per channel. Built-ins are omni.
    midi_channel: u8,
    /// Out-of-process backend when this node is isolated (see
    /// `child_host`); audio processing delegates to the child then.
    isolated: Option<crate::child_host::IsolatedBackend>,
    /// Mirror of queued events for the isolated child (fixed-capacity,
    /// allocation-free like `input_events`).
    iso_events: crate::plugin_isolation::Events,
    /// Scratch the isolation client writes into before the result is
    /// copied into the output ports (sized `max_frames` at activation).
    iso_scratch_l: Vec<f32>,
    iso_scratch_r: Vec<f32>,
}

/// Notes a CLAP-dialect instrument can hold with a stable note id. Sustain
/// pedals plus dense chords can exceed the old 64-slot ceiling; at 128 the
/// host refuses a note-on it could not match with a later note-off.
const MAX_HELD_SEQ_NOTES: usize = 128;

/// One sequenced voice held by a [`ClapAudioNode`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HeldNote {
    note_id: u64,
    pitch: u8,
    clap_id: u32,
    /// Channel the note-on was sent on; note-off must use the same one.
    channel: u8,
}

/// Highest CLAP note ID the node allocates; `0x4000_0000 + pitch` is
/// reserved for ID-less (live keyboard) notes.
const CLAP_NOTE_ID_MASK: u32 = 0x3FFF_FFFF;

impl fmt::Debug for ClapAudioNode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClapAudioNode")
            .field("instance_id", &self.instance_id)
            .field("plugin_id", &self.plugin_id)
            .field("plugin_name", &self.plugin_name)
            .field("role", &self.role)
            .field("bypassed", &self.bypassed)
            .finish_non_exhaustive()
    }
}

impl ClapAudioNode {
    /// Activates `instance`, starts its audio processor, and pre-allocates all RT buffers.
    pub fn activate_from_instance(
        instance: &mut PluginInstance<OverDawClapHost>,
        role: ClapPluginRole,
        plugin_id: String,
        plugin_name: String,
        sample_rate: u32,
        max_frames: usize,
    ) -> Result<Self, ClapHostError> {
        let max_frames = max_frames.max(1);
        let (input_layout, output_layout, clap_notes, midi_notes) =
            inspect_plugin_capabilities(instance, role)?;
        let in_map = PortMap::of(&input_layout, true);
        let out_map = PortMap::of(&output_layout, false);
        let inputs: Vec<usize> = input_layout.iter().map(|&(channels, _)| channels).collect();
        let outputs: Vec<usize> = output_layout
            .iter()
            .map(|&(channels, _)| channels)
            .collect();

        let config = PluginAudioConfiguration {
            sample_rate: f64::from(sample_rate.max(1)),
            min_frames_count: 1,
            max_frames_count: max_frames as u32,
        };

        let mut stopped = instance
            .activate(|_, _| OverDawAudioProcessorHandler::default(), config)
            .map_err(|err| ClapHostError::ActivationFailed(err.to_string()))?;
        let latency_ext =
            instance.access_shared_handler(|handler| handler.latency.get().copied().flatten());
        let latency_samples =
            latency_ext.map_or(0, |latency| latency.get(&instance.plugin_handle()));
        if latency_samples as usize > MAX_PLUGIN_LATENCY {
            instance.deactivate(stopped);
            return Err(ClapHostError::LatencyTooHigh(latency_samples));
        }
        instance.access_handler(|handler| {
            handler.latency_changed.store(false, Ordering::Release);
            handler
                .ports_rescan_requested
                .store(false, Ordering::Release);
        });
        let param_specs = collect_param_specs(instance);
        let tail_frames = query_tail_frames(instance, &mut stopped);

        let processor = PluginAudioProcessor::Stopped(stopped);

        let allocate = |ports: &[usize]| {
            ports
                .iter()
                .map(|&count| vec![vec![0.0; max_frames]; count])
                .collect()
        };
        let in_bufs = allocate(&inputs);
        let out_bufs = allocate(&outputs);
        let input_ports = AudioPorts::with_capacity(inputs.iter().sum::<usize>() + 1, inputs.len());
        let output_ports =
            AudioPorts::with_capacity(outputs.iter().sum::<usize>() + 1, outputs.len());
        let params = instance.access_shared_handler(|h| h.params.get().copied().flatten());

        let instance_id = NEXT_CLAP_INSTANCE_ID.fetch_add(1, Ordering::Relaxed);

        Ok(Self {
            instance_id,
            plugin_id,
            plugin_name,
            role,
            bypassed: false,
            latency_samples: latency_samples as usize,
            tail_frames,
            param_specs,
            params,
            param_pending: false,
            plugin_param_output: false,
            supports_clap_notes: clap_notes,
            supports_midi_notes: midi_notes,
            max_frames,
            processor,
            start_failed: false,
            input_ports,
            output_ports,
            in_bufs,
            out_bufs,
            in_map,
            out_map,
            input_events: EventBuffer::with_capacity(CLAP_EVENT_CAPACITY),
            steady_time: 0,
            held_seq_notes: [None; MAX_HELD_SEQ_NOTES],
            next_clap_note_id: 0,
            midi_channel: 0,
            isolated: None,
            iso_events: crate::plugin_isolation::Events::new(),
            iso_scratch_l: vec![0.0; max_frames],
            iso_scratch_r: vec![0.0; max_frames],
        })
    }

    #[must_use]
    pub const fn instance_id(&self) -> u64 {
        self.instance_id
    }

    #[must_use]
    pub fn plugin_id(&self) -> &str {
        &self.plugin_id
    }

    #[must_use]
    pub fn plugin_name(&self) -> &str {
        &self.plugin_name
    }

    #[must_use]
    pub const fn role(&self) -> ClapPluginRole {
        self.role
    }

    #[must_use]
    pub const fn is_bypassed(&self) -> bool {
        self.bypassed
    }

    /// Tail length reported by the plug-in's CLAP `tail` extension at
    /// activation, normalized to at most [`CLAP_INFINITE_TAIL`].
    #[must_use]
    pub const fn tail_frames(&self) -> u32 {
        self.tail_frames
    }

    /// Latency the mixer must compensate for. A bypassed node and a node
    /// whose `start_processing` failed pass audio through undelayed, so
    /// they report none — otherwise every other track would keep being
    /// delayed for a plug-in that no longer processes.
    pub(crate) fn latency(&self) -> usize {
        if self.bypassed || self.start_failed {
            0
        } else if let Some(backend) = &self.isolated {
            backend.total_latency() as usize
        } else {
            self.latency_samples
        }
    }

    /// Whether this node delegates audio to an out-of-process host.
    #[must_use]
    pub fn is_isolated(&self) -> bool {
        self.isolated.is_some()
    }

    /// Moves audio processing into a child `overdaw-plugin-host` process
    /// for this instance. The in-process instance stays loaded (shadow)
    /// for parameter enumeration/GUI; its audio processor never runs.
    /// Blocking (bounded handshake); call at mount time only.
    pub fn isolate(
        &mut self,
        bundle_path: &Path,
        sample_rate: u32,
        initial_state: Option<Vec<u8>>,
    ) -> Result<(), String> {
        if self.isolated.is_some() {
            return Ok(());
        }
        let init = crate::child_host::ChildInit {
            bundle_path: bundle_path.to_string_lossy().into_owned(),
            plugin_id: self.plugin_id.clone(),
            plugin_name: self.plugin_name.clone(),
            role: self.role,
            sample_rate,
            max_frames: self.max_frames as u32,
            midi_channel: self.midi_channel,
            state: initial_state,
        };
        let backend = crate::child_host::spawn_isolated_node(&init, 256)?;
        self.isolated = Some(backend);
        Ok(())
    }

    /// Reads (and clears) the plug-in-emitted-parameter-output flag.
    /// Used by the child host after each processed block.
    pub(crate) fn take_plugin_param_output(&mut self) -> bool {
        std::mem::take(&mut self.plugin_param_output)
    }

    /// Mirrors one queued event into the isolated child's event stream
    /// (no-op unless isolated; fixed-capacity, allocation-free).
    fn mirror_isolation_event(
        &mut self,
        kind: u32,
        sample_offset: u32,
        a: i32,
        b: i32,
        value: f32,
    ) {
        if self.isolated.is_some() {
            self.iso_events
                .push(crate::plugin_isolation::IsolationEvent {
                    sample_offset,
                    kind,
                    a,
                    b,
                    value,
                });
        }
    }

    /// The plug-in refused `start_processing` and is passing audio through
    /// (effects) or silent (instruments) instead of processing.
    #[must_use]
    pub const fn processing_failed(&self) -> bool {
        self.start_failed
    }

    /// Room for an ordinary event (note-on, parameter, modulation, CC),
    /// keeping [`RELEASE_RESERVE`] slots free for releases.
    fn has_room(&self) -> bool {
        (self.input_events.len() as usize) + RELEASE_RESERVE < CLAP_EVENT_CAPACITY
    }

    /// Room for a parameter value or modulation event (lowest priority).
    fn has_param_room(&self) -> bool {
        (self.input_events.len() as usize) + PARAM_RESERVE < CLAP_EVENT_CAPACITY
    }

    /// Room for a release event, keeping two slots for a choke + pedal up.
    fn has_release_room(&self) -> bool {
        (self.input_events.len() as usize) + 2 < CLAP_EVENT_CAPACITY
    }

    /// Sets the MIDI channel (clamped to 0..=15) for subsequent events. Any
    /// notes or pedals still sounding on the previous channel are released
    /// before the switch, so changing it mid-playback cannot stick them.
    pub fn set_midi_channel(&mut self, channel: u8) {
        let channel = channel.min(15);
        if channel != self.midi_channel {
            // `queue_all_notes_off` uses the current (old) channel for the
            // MIDI-dialect CCs and clears `held_seq_notes`.
            self.queue_all_notes_off();
            self.midi_channel = channel;
        }
    }

    pub const fn set_bypassed(&mut self, bypassed: bool) {
        self.bypassed = bypassed;
    }

    /// Queues a real-time allocation-free parameter value change for the next `process_block`.
    pub fn queue_param_value(&mut self, param_id: u32, value: f64) {
        if self.push_param_event(param_id, value) {
            // A user edit: the UI re-saves the plug-in's state into the project.
            self.param_pending = true;
        }
    }

    /// Like [`Self::queue_param_value`], for automation playback: the project's saved
    /// state is left alone, so playing automation doesn't mark the project edited.
    /// Returns whether the event was queued (callers must not treat a
    /// dropped value as sent).
    pub fn queue_automation_value(&mut self, param_id: u32, value: f64) -> bool {
        self.push_param_event(param_id, value)
    }

    fn push_param_event(&mut self, param_id: u32, value: f64) -> bool {
        if !self.has_param_room() {
            return false;
        }
        if !value.is_finite() {
            return false;
        }
        // Clamp to the activation-time spec range (sorted for binary
        // search); unknown ids are dropped instead of reaching native
        // plug-in code with unvalidated values.
        let value = match self
            .param_specs
            .binary_search_by_key(&param_id, |(id, ..)| *id)
        {
            Ok(index) => {
                let (_, min, max, _, stepped) = self.param_specs[index];
                let clamped = value.clamp(min, max);
                if stepped {
                    clamped.round().clamp(min, max)
                } else {
                    clamped
                }
            }
            Err(_) => return false,
        };
        let ev = ParamValueEvent::new(0, ClapId::new(param_id), Pckn::match_all(), value);
        self.input_events.push(&ev);
        self.mirror_isolation_event(
            crate::plugin_isolation::EVENT_PARAM,
            0,
            param_id.min(i32::MAX as u32) as i32,
            0,
            value as f32,
        );
        true
    }

    /// Queues a non-destructive parameter modulation delta (PARAM_MOD) for
    /// the next `process_block` call. `amount` is in parameter-value units.
    pub fn queue_param_mod(&mut self, param_id: u32, amount: f64) -> bool {
        if !self.has_param_room() || !amount.is_finite() {
            return false;
        }
        // Unknown parameters are dropped (same validation as values).
        if self
            .param_specs
            .binary_search_by_key(&param_id, |(id, ..)| *id)
            .is_err()
        {
            return false;
        }
        let ev = ParamModEvent::new(0, ClapId::new(param_id), Pckn::match_all(), amount);
        self.input_events.push(&ev);
        self.mirror_isolation_event(
            crate::plugin_isolation::EVENT_PARAM_MOD,
            0,
            param_id.min(i32::MAX as u32) as i32,
            0,
            amount as f32,
        );
        true
    }

    /// `(min, max)` range of a parameter on this node, if known.
    #[must_use]
    pub fn param_range(&self, param_id: u32) -> Option<(f64, f64)> {
        match self
            .param_specs
            .binary_search_by_key(&param_id, |(id, ..)| *id)
        {
            Ok(index) => Some((self.param_specs[index].1, self.param_specs[index].2)),
            Err(_) => None,
        }
    }

    /// Queues a real-time allocation-free note-on event for the next `process_block` call.
    pub fn queue_note_on(
        &mut self,
        sample_offset: u32,
        pitch: u8,
        velocity: u8,
        note_id: Option<u64>,
    ) {
        if !self.has_room() {
            return;
        }
        if note_id.is_some() && self.held_seq_notes.iter().all(Option::is_some) {
            return;
        }
        if self.bypassed {
            return;
        }
        let pitch = pitch.min(127);
        let vel_byte = velocity.min(127);
        let clap_id = match note_id {
            Some(nid) => {
                let clap_id = self.next_clap_note_id;
                self.next_clap_note_id = (clap_id + 1) & CLAP_NOTE_ID_MASK;
                let channel = self.midi_channel;
                if let Some(slot) = self.held_seq_notes.iter_mut().find(|s| s.is_none()) {
                    *slot = Some(HeldNote {
                        note_id: nid,
                        pitch,
                        clap_id,
                        channel,
                    });
                }
                clap_id
            }
            None => 0x4000_0000 + u32::from(pitch),
        };
        if self.supports_clap_notes {
            let ev = NoteOnEvent::new(
                sample_offset,
                Pckn::new(
                    0_u16,
                    u16::from(self.midi_channel),
                    u16::from(pitch),
                    Match::Specific(clap_id),
                ),
                f64::from(vel_byte) / 127.0,
            );
            self.input_events.push(&ev);
        } else if self.supports_midi_notes {
            let ev = MidiEvent::new(
                sample_offset,
                0,
                [0x90 | self.midi_channel, pitch, vel_byte],
            );
            self.input_events.push(&ev);
        }
        self.mirror_isolation_event(
            crate::plugin_isolation::EVENT_NOTE_ON,
            sample_offset,
            i32::from(pitch),
            i32::from(vel_byte),
            0.0,
        );
    }

    /// Queues a real-time allocation-free note-off event for the next `process_block` call.
    pub fn queue_note_off(&mut self, sample_offset: u32, pitch: u8, note_id: Option<u64>) {
        if self.bypassed {
            return;
        }
        if !self.has_release_room() {
            // Even the release reserve is exhausted: a choke is the only
            // way left to guarantee nothing sticks.
            self.queue_all_notes_off();
            return;
        }
        let pitch = pitch.min(127);
        let (clap_match, channel) = match note_id {
            Some(nid) => {
                let held = self
                    .held_seq_notes
                    .iter_mut()
                    .find(|slot| slot.is_some_and(|h| h.note_id == nid && h.pitch == pitch));
                match held.and_then(Option::take) {
                    Some(held) => (Some(held.clap_id), held.channel),
                    // A note that never started (dropped at note-on) yields
                    // `None`: nothing to stop on a CLAP-dialect plug-in, and
                    // stopping the whole key would cut other same-pitch voices.
                    None => (None, self.midi_channel),
                }
            }
            None => (Some(0x4000_0000 + u32::from(pitch)), self.midi_channel),
        };
        self.push_note_off(sample_offset, pitch, clap_match, channel);
    }

    /// Pushes a note-off in the plug-in's dialect. `clap_id` is the CLAP
    /// note ID to stop; `None` means the sequenced note-on was refused
    /// (held-note table full) and never started, so nothing is pushed in
    /// either dialect — a MIDI note-off would cut an earlier held voice on
    /// the same pitch. `channel` is the channel the matching note-on used.
    fn push_note_off(&mut self, sample_offset: u32, pitch: u8, clap_id: Option<u32>, channel: u8) {
        if !self.has_release_room() {
            self.queue_all_notes_off();
            return;
        }
        let mut pushed = false;
        if self.supports_clap_notes {
            if let Some(id) = clap_id {
                let ev = NoteOffEvent::new(
                    sample_offset,
                    Pckn::new(
                        0_u16,
                        u16::from(channel),
                        u16::from(pitch),
                        Match::Specific(id),
                    ),
                    0.0,
                );
                self.input_events.push(&ev);
                pushed = true;
            }
        } else if self.supports_midi_notes && clap_id.is_some() {
            let ev = MidiEvent::new(sample_offset, 0, [0x80 | channel, pitch, 0]);
            self.input_events.push(&ev);
            pushed = true;
        }
        if pushed {
            self.mirror_isolation_event(
                crate::plugin_isolation::EVENT_NOTE_OFF,
                sample_offset,
                i32::from(pitch),
                0,
                0.0,
            );
        }
    }

    /// Queues a sequenced/live CC event (allocation-free). No-op without MIDI support.
    pub fn queue_control_change(&mut self, sample_offset: u32, cc: u8, value: u8) {
        if self.bypassed || !self.supports_midi_notes {
            return;
        }
        // Pedal-up / all-notes-off are releases and may use the reserve.
        let release = value == 0 && matches!(cc, 64 | 123);
        if !(self.has_room() || release && self.has_release_room()) {
            return;
        }
        let ev = MidiEvent::new(
            sample_offset,
            0,
            [0xB0 | self.midi_channel, cc.min(127), value.min(127)],
        );
        self.input_events.push(&ev);
        self.mirror_isolation_event(
            crate::plugin_isolation::EVENT_CC,
            sample_offset,
            i32::from(cc.min(127)),
            i32::from(value.min(127)),
            0.0,
        );
    }

    /// Queues a sequenced/live pitch-bend event (allocation-free, `-8192..=8191`).
    pub fn queue_pitch_bend(&mut self, sample_offset: u32, bend: i16) {
        if self.bypassed || !self.supports_midi_notes {
            return;
        }
        if !self.has_room() {
            return;
        }
        let raw = (i32::from(bend.clamp(-8192, 8191)) + 8192) as u16;
        let ev = MidiEvent::new(
            sample_offset,
            0,
            [
                0xE0 | self.midi_channel,
                (raw & 127) as u8,
                ((raw >> 7) & 127) as u8,
            ],
        );
        self.input_events.push(&ev);
        self.mirror_isolation_event(
            crate::plugin_isolation::EVENT_PITCH_BEND,
            sample_offset,
            i32::from(bend.clamp(-8192, 8191)),
            0,
            0.0,
        );
    }

    /// Releases all currently held sequencer notes without disturbing live keyboard notes.
    pub fn release_sequencer_notes(&mut self) {
        for i in 0..self.held_seq_notes.len() {
            if let Some(held) = self.held_seq_notes[i].take() {
                self.push_note_off(0, held.pitch, Some(held.clap_id), held.channel);
            }
        }
        // Never leave a sequencer pedal or bend latched across a stop/wrap.
        self.queue_control_change(0, 64, 0);
        self.queue_pitch_bend(0, 0);
    }

    /// Releases held sequencer notes that fail `keep(track_id, note_id, pitch)`.
    pub fn release_sequencer_notes_except(
        &mut self,
        track_id: u64,
        keep: &mut impl FnMut(u64, u64, u8) -> bool,
    ) {
        for i in 0..self.held_seq_notes.len() {
            if let Some(held) = self.held_seq_notes[i]
                && !keep(track_id, held.note_id, held.pitch)
            {
                self.held_seq_notes[i] = None;
                self.push_note_off(0, held.pitch, Some(held.clap_id), held.channel);
            }
        }
    }

    /// Queues an all-notes choke / MIDI all-notes-off event (allocation-free).
    pub fn queue_all_notes_off(&mut self) {
        if self.supports_clap_notes || self.supports_midi_notes {
            self.mirror_isolation_event(crate::plugin_isolation::EVENT_CHOKE, 0, 0, 0, 0.0);
        }
        self.held_seq_notes.fill(None);
        // Keep queued parameter changes; only make room when the buffer is saturated, since a
        // choke must always get through to avoid stuck notes.
        // Room for the choke plus a sustain-pedal release.
        if (self.input_events.len() as usize) + 2 > CLAP_EVENT_CAPACITY {
            self.input_events.clear();
        }
        if self.supports_clap_notes {
            let choke = NoteChokeEvent::new(0, Pckn::match_all());
            self.input_events.push(&choke);
        } else if self.supports_midi_notes {
            let cc = MidiEvent::new(0, 0, [0xB0 | self.midi_channel, 123, 0]);
            self.input_events.push(&cc);
        }
        if self.supports_midi_notes {
            // A held sustain pedal would keep the released notes ringing.
            let damper_up = MidiEvent::new(0, 0, [0xB0 | self.midi_channel, 64, 0]);
            self.input_events.push(&damper_up);
        }
    }

    fn acknowledge_params(&mut self) {
        let host_sent = std::mem::take(&mut self.param_pending);
        let plugin_sent = std::mem::take(&mut self.plugin_param_output);
        if host_sent || plugin_sent {
            self.processor
                .access_shared_handler(|h| h.params_applied.store(true, Ordering::Release));
        }
    }

    /// Isolated processing: forwards this block (already port-fed into
    /// `in_bufs`) through the child host and writes the result into
    /// `out_bufs`. Mirrored events ride along; the in-process processor
    /// never runs. Returns true when a backend exists (the client fills
    /// silence on a missed quantum, like a dead plug-in).
    fn process_isolated(&mut self, frames: usize, sidechain_connected: bool) -> bool {
        let (Some(in_main), Some(out_main)) = (self.in_map.main, self.out_map.main) else {
            self.iso_events.clear();
            return false;
        };
        let in_right = self.in_map.right;
        let out_right = self.out_map.right;
        let sc_port = self.in_map.sidechain;
        let events = self.iso_events.as_slice();
        let param_output = {
            let (in_l, in_r): (&[f32], &[f32]) = {
                let left = &self.in_bufs[in_main][0][..frames];
                let right = match in_right {
                    Some(port) => &self.in_bufs[port][0][..frames],
                    None => left,
                };
                (left, right)
            };
            let sidechain = if sidechain_connected {
                sc_port.map(|port| {
                    let chans = &self.in_bufs[port];
                    let left: &[f32] = &chans[0][..frames];
                    let right: &[f32] = if chans.len() > 1 {
                        &chans[1][..frames]
                    } else {
                        left
                    };
                    (left, right)
                })
            } else {
                None
            };
            let backend = self.isolated.as_mut().expect("isolated backend");
            if backend.crashed() {
                self.out_bufs[out_main][0][..frames].fill(0.0);
                if let Some(port) = out_right.filter(|&port| port != out_main) {
                    self.out_bufs[port][0][..frames].fill(0.0);
                }
                self.iso_events.clear();
                return true;
            }
            backend.process_sc(
                in_l,
                in_r,
                sidechain,
                &mut self.iso_scratch_l[..frames],
                &mut self.iso_scratch_r[..frames],
                events,
            );
            let param_output = backend.take_param_output();
            self.out_bufs[out_main][0][..frames].copy_from_slice(&self.iso_scratch_l[..frames]);
            match out_right.filter(|&port| port != out_main) {
                Some(port) => {
                    self.out_bufs[port][0][..frames].copy_from_slice(&self.iso_scratch_r[..frames]);
                }
                None => {
                    self.out_bufs[out_main][0][..frames]
                        .copy_from_slice(&self.iso_scratch_r[..frames]);
                }
            }
            param_output
        };
        self.plugin_param_output |= param_output;
        self.iso_events.clear();
        true
    }

    fn flush_bypassed(&mut self) {
        let requested = self
            .processor
            .access_shared_handler(OverDawSharedHandler::take_flush_requested);
        if let Some(params) = self.params
            && (requested || !self.input_events.is_empty())
        {
            let mut detector = ParamOutputDetector::default();
            params.flush_active(
                &mut self.processor.plugin_handle(),
                &self.input_events.as_input(),
                &mut OutputEvents::from_buffer(&mut detector),
            );
            self.plugin_param_output |= detector.changed;
        }
        self.acknowledge_params();
        self.input_events.clear();
    }

    /// Resets the underlying CLAP audio processor state and clears pending events.
    pub fn reset(&mut self) {
        self.input_events.clear();
        self.held_seq_notes.fill(None);
        self.processor.reset();
    }

    /// Processes `frames` stereo samples through the CLAP plugin without allocating.
    ///
    /// For instruments, `in_l`/`in_r` may be empty slices. For effects, when bypassed,
    /// `in_l`/`in_r` are copied cleanly to `out_l`/`out_r`.
    pub fn process_block(
        &mut self,
        in_l: &[f32],
        in_r: &[f32],
        out_l: &mut [f32],
        out_r: &mut [f32],
        frames: usize,
        transport: Option<&TransportEvent>,
    ) {
        self.process_block_sc(in_l, in_r, None, out_l, out_r, frames, transport);
    }

    /// Whether the plugin declared a second (sidechain) input port.
    #[must_use]
    pub fn has_sidechain(&self) -> bool {
        self.in_map.sidechain.is_some()
    }

    /// Like [`Self::process_block`], additionally feeding `sidechain` into
    /// the plugin's second input port when it has one (silence otherwise).
    #[allow(clippy::too_many_arguments)]
    pub fn process_block_sc(
        &mut self,
        in_l: &[f32],
        in_r: &[f32],
        sidechain: Option<(&[f32], &[f32])>,
        out_l: &mut [f32],
        out_r: &mut [f32],
        frames: usize,
        transport: Option<&TransportEvent>,
    ) {
        let frames = frames
            .min(out_l.len())
            .min(out_r.len())
            .min(self.max_frames);
        if frames == 0 {
            self.input_events.clear();
            return;
        }

        if self.bypassed {
            self.flush_bypassed();
            if self.role.is_effect() {
                let copy_n = frames.min(in_l.len()).min(in_r.len());
                out_l[..copy_n].copy_from_slice(&in_l[..copy_n]);
                out_r[..copy_n].copy_from_slice(&in_r[..copy_n]);
                out_l[copy_n..frames].fill(0.0);
                out_r[copy_n..frames].fill(0.0);
            } else {
                out_l[..frames].fill(0.0);
                out_r[..frames].fill(0.0);
            }
            self.steady_time = self.steady_time.saturating_add(frames as u64);
            return;
        }

        // Ports outside the map (aux inputs) hear silence, never stale audio.
        for channel in self.in_bufs.iter_mut().flatten() {
            channel[..frames].fill(0.0);
        }
        let in_map = self.in_map;
        if let Some(main) = in_map.main {
            if let Some(right) = in_map.right {
                // Stereo split across two mono ports.
                feed_port(&mut self.in_bufs[main], in_l, in_l, frames);
                feed_port(&mut self.in_bufs[right], in_r, in_r, frames);
            } else {
                feed_port(&mut self.in_bufs[main], in_l, in_r, frames);
            }
        }
        if let Some(port) = in_map.sidechain
            && let Some((sc_l, sc_r)) = sidechain
        {
            feed_port(&mut self.in_bufs[port], sc_l, sc_r, frames);
        }
        for channel in self.out_bufs.iter_mut().flatten() {
            channel[..frames].fill(0.0);
        }
        self.input_events.sort();

        let mut param_output = ParamOutputDetector::default();
        let status_ok = if self.isolated.is_some() {
            self.process_isolated(frames, sidechain.is_some())
        } else {
            let input_events = self.input_events.as_input();
            // Neither instrument nor insert slots route plugin-generated events downstream;
            // parameter output only marks the plug-in's state dirty for the host.
            let mut output_events = OutputEvents::from_buffer(&mut param_output);

            // Port 1 (sidechain): mark constant silence when no source is
            // routed, variable when one is — plug-ins detect connection from
            // the constant mask, not from signal level.
            let sidechain_connected = sidechain.is_some();
            let sidechain_port = in_map.sidechain;
            let input_audio =
                self.input_ports
                    .with_input_buffers(self.in_bufs.iter_mut().enumerate().map(
                        |(port_index, port)| {
                            let constant_port =
                                Some(port_index) == sidechain_port && !sidechain_connected;
                            AudioPortBuffer {
                                latency: 0,
                                channels: AudioPortBufferType::f32_input_only(port.iter_mut().map(
                                    move |b| {
                                        if constant_port {
                                            InputChannel::constant(&mut b[..frames])
                                        } else {
                                            InputChannel::variable(&mut b[..frames])
                                        }
                                    },
                                )),
                            }
                        },
                    ));
            let mut output_audio =
                self.output_ports
                    .with_output_buffers(self.out_bufs.iter_mut().map(|port| AudioPortBuffer {
                        latency: 0,
                        channels: AudioPortBufferType::f32_output_only(
                            port.iter_mut().map(|b| &mut b[..frames]),
                        ),
                    }));
            !self.start_failed
                && match self.processor.ensure_processing_started() {
                    Ok(processor) => Some(processor),
                    Err(_) => {
                        self.start_failed = true;
                        None
                    }
                }
                .and_then(|processor| {
                    processor
                        .process(
                            &input_audio,
                            &mut output_audio,
                            &input_events,
                            &mut output_events,
                            Some(self.steady_time),
                            transport,
                        )
                        .ok()
                })
                .is_some()
        };

        self.plugin_param_output |= param_output.changed;
        self.acknowledge_params();
        self.input_events.clear();
        self.steady_time = self.steady_time.saturating_add(frames as u64);

        if status_ok && let Some(main_port) = self.out_map.main {
            let main = &self.out_bufs[main_port];
            if let Some(right_port) = self.out_map.right {
                let right = &self.out_bufs[right_port];
                for i in 0..frames {
                    out_l[i] = sanitize_sample(main[0][i]);
                    out_r[i] = sanitize_sample(right[0][i]);
                }
            } else if main.len() == 1 {
                for i in 0..frames {
                    let s = sanitize_sample(main[0][i]);
                    out_l[i] = s;
                    out_r[i] = s;
                }
            } else {
                for i in 0..frames {
                    out_l[i] = sanitize_sample(main[0][i]);
                    out_r[i] = sanitize_sample(main[1][i]);
                }
            }
        } else if self.role.is_effect() {
            let copy_n = frames.min(in_l.len()).min(in_r.len());
            out_l[..copy_n].copy_from_slice(&in_l[..copy_n]);
            out_r[..copy_n].copy_from_slice(&in_r[..copy_n]);
            out_l[copy_n..frames].fill(0.0);
            out_r[copy_n..frames].fill(0.0);
        } else {
            out_l[..frames].fill(0.0);
            out_r[..frames].fill(0.0);
        }
    }

    /// Stops audio processing. Call on the audio thread before retiring the node.
    pub fn stop_processing(&mut self) {
        let _ = self.processor.stop_processing();
    }

    /// Converts back to a [`StoppedPluginAudioProcessor`] so the main thread can pass it to
    /// [`PluginInstance::deactivate`]. The audio thread normally stopped it already; a node
    /// that never reached it (engine torn down first) is stopped here as a fallback.
    #[must_use]
    pub fn into_stopped(self) -> StoppedPluginAudioProcessor<OverDawClapHost> {
        match self.processor {
            PluginAudioProcessor::Started(started) => started.stop_processing(),
            PluginAudioProcessor::Stopped(stopped) => stopped,
        }
    }
}

#[allow(clippy::type_complexity)]
/// `(channel_count, is_main)` per audio port, in the plug-in's port order.
type PortLayout = Vec<(usize, bool)>;

/// Which of a plug-in's audio ports carry the track's stereo signal, decided once at
/// activation from the port flags.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PortMap {
    /// Port carrying the main signal (left only when `right` is set).
    main: Option<usize>,
    /// Mono port carrying the right channel when stereo is split across two ports.
    right: Option<usize>,
    /// Input only: the port fed from the routed sidechain source.
    sidechain: Option<usize>,
}

impl PortMap {
    /// The port flagged `IS_MAIN` is the main one (port 0 when none is). Two leading mono
    /// ports with no main flag are read as a stereo pair split across ports; with a flag,
    /// the first other input port is the sidechain.
    fn of(layout: &[(usize, bool)], input: bool) -> Self {
        if layout.is_empty() {
            return Self::default();
        }
        let flagged = layout.iter().position(|&(_, is_main)| is_main);
        let split = flagged.is_none() && matches!(layout, [(1, _), (1, _), ..]);
        let main = flagged.unwrap_or(0);
        let right = split.then_some(1);
        let sidechain = input
            .then(|| (0..layout.len()).find(|&port| port != main && Some(port) != right))
            .flatten();
        Self {
            main: Some(main),
            right,
            sidechain,
        }
    }
}

/// Copies a stereo source into `port`; a mono port hears both sides (an L-only feed
/// would drop everything panned right). Missing input reads as silence.
#[inline]
fn feed_port(port: &mut [Vec<f32>], left: &[f32], right: &[f32], frames: usize) {
    if let [mono] = port {
        let n = frames.min(left.len()).min(right.len());
        for ((out, l), r) in mono[..n].iter_mut().zip(&left[..n]).zip(&right[..n]) {
            *out = 0.5 * (l + r);
        }
        mono[n..frames].fill(0.0);
    } else {
        for (buffer, input) in port.iter_mut().zip([left, right]) {
            let n = frames.min(input.len());
            buffer[..n].copy_from_slice(&input[..n]);
            buffer[n..frames].fill(0.0);
        }
    }
}

fn inspect_plugin_capabilities(
    instance: &mut PluginInstance<OverDawClapHost>,
    role: ClapPluginRole,
) -> Result<(PortLayout, PortLayout, bool, bool), ClapHostError> {
    let (audio_ports_ext, note_ports_ext) = instance.access_shared_handler(|h| {
        (
            *h.audio_ports.get().unwrap_or(&None),
            *h.note_ports.get().unwrap_or(&None),
        )
    });

    let handle = instance.plugin_handle();

    let layout = |input| -> Result<PortLayout, ClapHostError> {
        let Some(ext) = audio_ports_ext else {
            return Ok(if input && role == ClapPluginRole::Instrument {
                Vec::new()
            } else {
                vec![(2, true)]
            });
        };
        let count = ext.count(&handle, input);
        if count > 64 {
            return Err(ClapHostError::InvalidInput(
                "Too many CLAP audio ports".into(),
            ));
        }
        let mut buf = AudioPortInfoBuffer::new();
        (0..count)
            .map(|i| {
                let port = ext.get(&handle, i, input, &mut buf).map(|info| {
                    (
                        info.channel_count as usize,
                        info.flags.contains(AudioPortFlags::IS_MAIN),
                    )
                });
                port.filter(|(n, _)| (1..=MAX_PLUGIN_CHANNELS).contains(n))
                    .ok_or_else(|| {
                        ClapHostError::InvalidInput("Unsupported CLAP channel layout".into())
                    })
            })
            .collect()
    };
    let inputs = layout(true)?;
    let outputs = layout(false)?;

    let mut supports_clap_notes = role == ClapPluginRole::Instrument;
    let mut supports_midi_notes = false;

    if let Some(ext) = note_ports_ext {
        let note_in_count = ext.count(&handle, true);
        if note_in_count > 0 {
            let mut buf = NotePortInfoBuffer::new();
            if let Some(info) = ext.get(&handle, 0, true, &mut buf) {
                supports_clap_notes = info.supported_dialects.supports(NoteDialect::Clap);
                supports_midi_notes = info.supported_dialects.supports(NoteDialect::Midi);
                if !supports_clap_notes && !supports_midi_notes {
                    supports_clap_notes = info
                        .preferred_dialect
                        .is_none_or(|d| d == NoteDialect::Clap);
                }
            }
        } else if role.is_effect() {
            supports_clap_notes = false;
            supports_midi_notes = false;
        }
    }

    Ok((inputs, outputs, supports_clap_notes, supports_midi_notes))
}

/// Ceiling for plug-in output (+24 dBFS, matching decoded media): a huge
/// finite sample from one plug-in must not overflow the feedback state of
/// effects downstream (e.g. a reverb's comb sum reaching `Inf`).
const MAX_PLUGIN_SAMPLE: f32 = 16.0;

#[inline]
fn sanitize_sample(s: f32) -> f32 {
    if s.is_finite() {
        s.clamp(-MAX_PLUGIN_SAMPLE, MAX_PLUGIN_SAMPLE)
    } else {
        0.0
    }
}

pub(crate) fn transport_event(
    ctx: AudioRenderContext<'_>,
    signature: TimeSignature,
) -> TransportEvent {
    let numerator = signature.numerator.max(1);
    let denominator = signature.denominator.max(1);
    let sample_rate = f64::from(ctx.sample_rate.max(1));
    let time_at = |samples: u64| samples as f64 / sample_rate;
    let ppq = f64::from(PPQ);
    let beat = ctx
        .tempo_map
        .sample_to_tick_f64(ctx.start_sample, ctx.sample_rate)
        / ppq;
    let beats_per_bar = signature.ticks_per_bar().max(1) as f64 / ppq;
    let bar_number = (beat / beats_per_bar).floor();
    let loop_samples = ctx.loop_samples();
    let (loop_start, loop_end) = loop_samples.unwrap_or_default();
    let loop_beat = |tick: u64| loop_samples.map_or(0.0, |_| tick as f64 / ppq);
    let mut flags = TransportFlags::HAS_TEMPO
        | TransportFlags::HAS_BEATS_TIMELINE
        | TransportFlags::HAS_SECONDS_TIMELINE
        | TransportFlags::HAS_TIME_SIGNATURE;
    flags.set(TransportFlags::IS_PLAYING, ctx.playing);
    flags.set(TransportFlags::IS_LOOP_ACTIVE, loop_samples.is_some());
    TransportEvent {
        header: EventHeader::new_core(0, EventFlags::empty()),
        flags,
        song_pos_beats: BeatTime::from_float(beat),
        song_pos_seconds: SecondsTime::from_float(time_at(ctx.start_sample)),
        tempo: ctx
            .tempo_map
            .bpm_at_sample(ctx.start_sample, ctx.sample_rate),
        tempo_inc: 0.0,
        loop_start_beats: BeatTime::from_float(loop_beat(ctx.loop_region.start_tick)),
        loop_end_beats: BeatTime::from_float(loop_beat(ctx.loop_region.end_tick)),
        loop_start_seconds: SecondsTime::from_float(time_at(loop_start)),
        loop_end_seconds: SecondsTime::from_float(time_at(loop_end)),
        bar_start: BeatTime::from_float(bar_number * beats_per_bar),
        bar_number: bar_number as i32,
        time_signature_numerator: u16::from(numerator),
        time_signature_denominator: u16::from(denominator),
    }
}

/// Commands sent over the lock-free `rtrb` ring to attach, detach, or bypass CLAP nodes.
pub enum ClapTrackCommand {
    /// Mount or replace a track's instrument/effect [`ClapAudioNode`]; `None` detaches and returns
    /// the old node via [`ClapPluginGarbage`].
    SetNode {
        track_id: u64,
        role: ClapPluginRole,
        node: Option<Box<ClapAudioNode>>,
    },
    /// Toggle bypass state of a mounted track CLAP plugin.
    SetBypassed {
        track_id: u64,
        role: ClapPluginRole,
        bypassed: bool,
    },
    /// Queue a real-time parameter value edit on a mounted track CLAP plugin.
    SetParam {
        track_id: u64,
        role: ClapPluginRole,
        param_id: u32,
        value: f64,
    },
    /// Route (or clear, with `None`) a sidechain source track into an effect.
    SetSidechain {
        track_id: u64,
        role: ClapPluginRole,
        source_track_id: Option<u64>,
    },
    /// Install (or with `None`, remove) the live audio input monitor feed. The previous
    /// feed comes back through `EngineChannels::monitor_garbage_rx`.
    SetMonitor {
        feed: Option<Box<crate::audio_input::MonitorFeed>>,
    },
    /// Which track hears the monitor feed (`0` = none; the input is discarded).
    SetMonitorTrack { track_id: u64 },
}

impl fmt::Debug for ClapTrackCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SetNode {
                track_id,
                role,
                node,
            } => f
                .debug_struct("SetNode")
                .field("track_id", track_id)
                .field("role", role)
                .field("has_node", &node.is_some())
                .finish(),
            Self::SetBypassed {
                track_id,
                role,
                bypassed,
            } => f
                .debug_struct("SetBypassed")
                .field("track_id", track_id)
                .field("role", role)
                .field("bypassed", bypassed)
                .finish(),
            Self::SetParam {
                track_id,
                role,
                param_id,
                value,
            } => f
                .debug_struct("SetParam")
                .field("track_id", track_id)
                .field("role", role)
                .field("param_id", param_id)
                .field("value", value)
                .finish(),
            Self::SetSidechain {
                track_id,
                role,
                source_track_id,
            } => f
                .debug_struct("SetSidechain")
                .field("track_id", track_id)
                .field("role", role)
                .field("source_track_id", source_track_id)
                .finish(),
            Self::SetMonitor { feed } => f
                .debug_struct("SetMonitor")
                .field("has_feed", &feed.is_some())
                .finish(),
            Self::SetMonitorTrack { track_id } => f
                .debug_struct("SetMonitorTrack")
                .field("track_id", track_id)
                .finish(),
        }
    }
}

/// Retired CLAP audio nodes pushed off the audio thread for main-thread deactivation and drop.
#[derive(Debug)]
pub enum ClapPluginGarbage {
    Node(Box<ClapAudioNode>),
}

/// Per-track instrument + insert effect CLAP plugin slot inside [`ClapPluginRack`].
#[derive(Debug, Default)]
pub struct ClapTrackSlot {
    pub track_id: u64,
    pub instrument: Option<Box<ClapAudioNode>>,
    pub effects: [Option<Box<ClapAudioNode>>; MAX_TRACK_EFFECTS],
    /// Sidechain source track per effect index (0 = none).
    pub sidechain_sources: [u64; MAX_TRACK_EFFECTS],
}

impl ClapTrackSlot {
    fn node(&self, role: ClapPluginRole) -> Option<&Option<Box<ClapAudioNode>>> {
        match role {
            ClapPluginRole::Instrument => Some(&self.instrument),
            ClapPluginRole::Effect(index) => self.effects.get(usize::from(index)),
        }
    }

    fn node_mut(&mut self, role: ClapPluginRole) -> Option<&mut Option<Box<ClapAudioNode>>> {
        match role {
            ClapPluginRole::Instrument => Some(&mut self.instrument),
            ClapPluginRole::Effect(index) => self.effects.get_mut(usize::from(index)),
        }
    }

    fn is_empty(&self) -> bool {
        self.instrument.is_none() && self.effects.iter().all(Option::is_none)
    }

    /// Bitmask of nodes whose `start_processing` failed (bit 0 =
    /// instrument, bit n = insert n-1).
    fn failed_mask(&self) -> u32 {
        let mut mask = u32::from(
            self.instrument
                .as_ref()
                .is_some_and(|node| node.processing_failed()),
        );
        for (index, node) in self.effects.iter().enumerate() {
            if node.as_ref().is_some_and(|node| node.processing_failed()) {
                mask |= 1 << (index + 1);
            }
        }
        mask
    }

    fn effect_latency(&self) -> usize {
        self.effects
            .iter()
            .flatten()
            .map(|node| node.latency())
            .sum()
    }
}

/// Pre-allocated, RT-safe rack of per-track CLAP instrument and insert effect nodes.
#[derive(Debug)]
pub struct ClapPluginRack {
    slots: Vec<ClapTrackSlot>,
    /// Dedicated master-bus slot, so master inserts never consume a track slot.
    master_slot: ClapTrackSlot,
    scratch_l: Vec<f32>,
    scratch_r: Vec<f32>,
}

impl ClapPluginRack {
    /// Pre-allocates `MAX_TRACKS` empty CLAP slots and scratch buffers on non-RT setup.
    #[must_use]
    pub fn new(max_frames: usize) -> Self {
        let frames = max_frames.max(1);
        let slots = (0..MAX_TRACKS).map(|_| ClapTrackSlot::default()).collect();
        Self {
            slots,
            master_slot: ClapTrackSlot {
                track_id: daw_core::MASTER_BUS_ID,
                instrument: None,
                effects: Default::default(),
                sidechain_sources: [0; MAX_TRACK_EFFECTS],
            },
            scratch_l: vec![0.0_f32; frames],
            scratch_r: vec![0.0_f32; frames],
        }
    }

    fn find_slot_mut(&mut self, track_id: u64) -> Option<&mut ClapTrackSlot> {
        if track_id == daw_core::MASTER_BUS_ID {
            return Some(&mut self.master_slot);
        }
        if track_id == 0 {
            return None;
        }
        self.slots.iter_mut().find(|s| s.track_id == track_id)
    }

    fn find_slot(&self, track_id: u64) -> Option<&ClapTrackSlot> {
        if track_id == daw_core::MASTER_BUS_ID {
            return Some(&self.master_slot);
        }
        if track_id == 0 {
            return None;
        }
        self.slots.iter().find(|s| s.track_id == track_id)
    }

    /// Latency in front of insert effect `index` on `track_id`: the instrument plus every
    /// earlier insert.
    pub(crate) fn effect_input_latency(&self, track_id: u64, index: usize) -> usize {
        self.find_slot(track_id).map_or(0, |slot| {
            slot.instrument.as_ref().map_or(0, |node| node.latency())
                + slot
                    .effects
                    .iter()
                    .take(index)
                    .flatten()
                    .map(|node| node.latency())
                    .sum::<usize>()
        })
    }

    pub(crate) fn track_latencies(&self, track_id: u64) -> (usize, usize) {
        self.find_slot(track_id).map_or((0, 0), |slot| {
            (
                slot.instrument.as_ref().map_or(0, |node| node.latency()),
                slot.effect_latency(),
            )
        })
    }

    /// Failed-start bitmask for `track_id` (see `ClapTrackSlot::failed_mask`).
    pub(crate) fn failed_mask(&self, track_id: u64) -> u32 {
        self.find_slot(track_id)
            .map_or(0, ClapTrackSlot::failed_mask)
    }

    /// Failed-start bitmask of the master inserts (bit n = insert n).
    pub(crate) fn master_failed_mask(&self) -> u32 {
        self.master_slot.failed_mask() >> 1
    }

    /// Total latency of the master-bus insert chain, in samples.
    #[must_use]
    pub fn master_latency(&self) -> usize {
        self.master_slot.effect_latency()
    }

    fn ensure_slot_mut(&mut self, track_id: u64) -> Option<&mut ClapTrackSlot> {
        if track_id == daw_core::MASTER_BUS_ID {
            return Some(&mut self.master_slot);
        }
        if track_id == 0 {
            return None;
        }
        if let Some(pos) = self.slots.iter().position(|s| s.track_id == track_id) {
            return Some(&mut self.slots[pos]);
        }
        if let Some(empty) = self.slots.iter_mut().find(|s| s.track_id == 0) {
            empty.track_id = track_id;
            return Some(empty);
        }
        None
    }

    /// Mounts `new_node` into `(track_id, role)` and returns any displaced node so the caller
    /// can push it onto a non-RT garbage queue instead of dropping it on the audio thread.
    pub fn swap_node(
        &mut self,
        track_id: u64,
        role: ClapPluginRole,
        new_node: Option<Box<ClapAudioNode>>,
    ) -> Result<Option<Box<ClapAudioNode>>, Box<ClapAudioNode>> {
        if new_node.is_none() {
            let Some(slot) = self.find_slot_mut(track_id) else {
                return Ok(None);
            };
            let prev = slot.node_mut(role).and_then(Option::take);
            // A detached effect must not keep its sidechain routing.
            if let ClapPluginRole::Effect(index) = role
                && let Some(source) = slot.sidechain_sources.get_mut(usize::from(index))
            {
                *source = 0;
            }
            if slot.is_empty() {
                slot.sidechain_sources = [0; MAX_TRACK_EFFECTS];
            }
            if slot.is_empty() && track_id != daw_core::MASTER_BUS_ID {
                slot.track_id = 0;
            }
            return Ok(prev);
        }

        let Some(slot) = self.ensure_slot_mut(track_id) else {
            return Err(new_node.expect("checked Some above"));
        };
        // A newly mounted effect starts with no sidechain source; the host
        // re-sends routing explicitly after mount.
        if let ClapPluginRole::Effect(index) = role
            && let Some(source) = slot.sidechain_sources.get_mut(usize::from(index))
        {
            *source = 0;
        }
        let Some(target) = slot.node_mut(role) else {
            return Err(new_node.expect("checked Some above"));
        };
        Ok(std::mem::replace(target, new_node))
    }

    /// Detaches and returns `(instrument, effects)` for `track_id` without dropping them.
    pub fn take_track(
        &mut self,
        track_id: u64,
    ) -> (
        Option<Box<ClapAudioNode>>,
        [Option<Box<ClapAudioNode>>; MAX_TRACK_EFFECTS],
    ) {
        let Some(slot) = self.find_slot_mut(track_id) else {
            return (None, Default::default());
        };
        let inst = slot.instrument.take();
        let fx = std::mem::take(&mut slot.effects);
        slot.sidechain_sources = [0; MAX_TRACK_EFFECTS];
        slot.track_id = 0;
        (inst, fx)
    }

    /// Updates bypass state on `(track_id, role)` in place (zero allocation).
    pub fn set_bypassed(&mut self, track_id: u64, role: ClapPluginRole, bypassed: bool) {
        if let Some(slot) = self.find_slot_mut(track_id)
            && let Some(Some(node)) = slot.node_mut(role)
        {
            if bypassed && !node.is_bypassed() {
                node.reset();
            }
            node.set_bypassed(bypassed);
        }
    }

    /// Queues a real-time parameter value change on `(track_id, role)` (zero allocation).
    pub fn queue_param_value(
        &mut self,
        track_id: u64,
        role: ClapPluginRole,
        param_id: u32,
        value: f64,
    ) {
        if let Some(slot) = self.find_slot_mut(track_id)
            && let Some(Some(node)) = slot.node_mut(role)
        {
            node.queue_param_value(param_id, value);
        }
    }

    /// Queues a non-destructive PARAM_MOD delta on `(track_id, role)`.
    pub fn queue_param_mod(
        &mut self,
        track_id: u64,
        role: ClapPluginRole,
        param_id: u32,
        amount: f64,
    ) -> bool {
        if let Some(slot) = self.find_slot_mut(track_id)
            && let Some(Some(node)) = slot.node_mut(role)
        {
            node.queue_param_mod(param_id, amount)
        } else {
            false
        }
    }

    /// `(min, max)` range of a parameter on `(track_id, role)`, if mounted.
    #[must_use]
    pub fn param_range(
        &self,
        track_id: u64,
        role: ClapPluginRole,
        param_id: u32,
    ) -> Option<(f64, f64)> {
        self.find_slot(track_id)
            .and_then(|slot| slot.node(role))
            .and_then(|node| node.as_ref())
            .and_then(|node| node.param_range(param_id))
    }

    /// Queues an automation value on `(track_id, role)` (zero allocation; see
    /// [`ClapAudioNode::queue_automation_value`]).
    pub fn queue_automation_value(
        &mut self,
        track_id: u64,
        role: ClapPluginRole,
        param_id: u32,
        value: f64,
    ) -> bool {
        if let Some(slot) = self.find_slot_mut(track_id)
            && let Some(Some(node)) = slot.node_mut(role)
        {
            node.queue_automation_value(param_id, value)
        } else {
            false
        }
    }

    /// Returns `true` when `track_id` currently has an active (non-bypassed) CLAP instrument.
    #[must_use]
    pub fn has_active_instrument(&self, track_id: u64) -> bool {
        self.find_slot(track_id)
            .and_then(|s| s.instrument.as_ref())
            .is_some_and(|n| !n.is_bypassed())
    }

    /// Returns `true` when `track_id` currently has a mounted (non-bypassed) CLAP effect.
    #[must_use]
    pub fn has_active_effect(&self, track_id: u64) -> bool {
        self.find_slot(track_id)
            .is_some_and(|s| s.effects.iter().flatten().any(|n| !n.is_bypassed()))
    }

    /// Returns `true` when `track_id` has either a CLAP instrument or effect mounted.
    #[must_use]
    pub fn has_any_plugin(&self, track_id: u64) -> bool {
        self.find_slot(track_id).is_some_and(|s| !s.is_empty())
    }

    /// Releases all held sequencer notes across mounted CLAP instruments.
    pub fn release_sequencer_notes(&mut self) {
        for slot in &mut self.slots {
            if slot.track_id != 0
                && let Some(inst) = &mut slot.instrument
            {
                inst.release_sequencer_notes();
            }
        }
    }

    /// Releases sequencer notes on mounted CLAP instruments that fail `keep(track_id, note_id, pitch)`.
    pub fn release_sequencer_notes_except(&mut self, keep: &mut impl FnMut(u64, u64, u8) -> bool) {
        for slot in &mut self.slots {
            let tid = slot.track_id;
            if tid != 0
                && let Some(inst) = &mut slot.instrument
            {
                inst.release_sequencer_notes_except(tid, keep);
            }
        }
    }

    /// Queues a live or sequenced NoteOn on `track_id`'s CLAP instrument (and effect if present).
    pub fn queue_note_on(
        &mut self,
        track_id: u64,
        sample_offset: u32,
        pitch: u8,
        velocity: u8,
        note_id: Option<u64>,
    ) {
        if let Some(slot) = self.find_slot_mut(track_id)
            && let Some(inst) = &mut slot.instrument
        {
            inst.queue_note_on(sample_offset, pitch, velocity, note_id);
        }
    }

    /// Queues a live or sequenced NoteOff on `track_id`'s CLAP instrument.
    pub fn queue_note_off(
        &mut self,
        track_id: u64,
        sample_offset: u32,
        pitch: u8,
        note_id: Option<u64>,
    ) {
        if let Some(slot) = self.find_slot_mut(track_id)
            && let Some(inst) = &mut slot.instrument
        {
            inst.queue_note_off(sample_offset, pitch, note_id);
        }
    }

    /// Queues a sequenced/live CC on `track_id`'s CLAP instrument.
    pub fn queue_control_change(&mut self, track_id: u64, cc: u8, value: u8) {
        if let Some(slot) = self.find_slot_mut(track_id)
            && let Some(inst) = &mut slot.instrument
        {
            inst.queue_control_change(0, cc, value);
        }
    }

    /// Queues a sequenced/live pitch bend on `track_id`'s CLAP instrument.
    pub fn queue_pitch_bend(&mut self, track_id: u64, bend: i16) {
        if let Some(slot) = self.find_slot_mut(track_id)
            && let Some(inst) = &mut slot.instrument
        {
            inst.queue_pitch_bend(0, bend);
        }
    }

    pub fn queue_live_midi(&mut self, track_id: u64, bytes: [u8; 3]) {
        if let Some(inst) = self
            .find_slot_mut(track_id)
            .and_then(|s| s.instrument.as_mut())
            && inst.supports_midi_notes
            && !inst.is_bypassed()
            && (inst.has_room() || Self::is_release_message(bytes) && inst.has_release_room())
        {
            inst.input_events.push(&MidiEvent::new(0, 0, bytes));
            // Mirror for an isolated child (raw live MIDI, offset 0):
            // note on/off, CC and pitch bend are representable.
            match bytes[0] & 0xF0 {
                0x90 if bytes[2] > 0 => inst.mirror_isolation_event(
                    crate::plugin_isolation::EVENT_NOTE_ON,
                    0,
                    i32::from(bytes[1]),
                    i32::from(bytes[2]),
                    0.0,
                ),
                0x80 | 0x90 => inst.mirror_isolation_event(
                    crate::plugin_isolation::EVENT_NOTE_OFF,
                    0,
                    i32::from(bytes[1]),
                    0,
                    0.0,
                ),
                0xB0 => inst.mirror_isolation_event(
                    crate::plugin_isolation::EVENT_CC,
                    0,
                    i32::from(bytes[1]),
                    i32::from(bytes[2]),
                    0.0,
                ),
                0xE0 => inst.mirror_isolation_event(
                    crate::plugin_isolation::EVENT_PITCH_BEND,
                    0,
                    ((i32::from(bytes[2]) << 7) | i32::from(bytes[1])) - 8192,
                    0,
                    0.0,
                ),
                _ => {}
            }
        }
    }

    /// Note-off, note-on velocity 0, sustain-up and all-notes-off may use the
    /// event buffer's release reserve.
    fn is_release_message(bytes: [u8; 3]) -> bool {
        match bytes[0] & 0xF0 {
            0x80 => true,
            0x90 => bytes[2] == 0,
            0xB0 => bytes[2] == 0 && matches!(bytes[1], 64 | 123),
            _ => false,
        }
    }

    /// Sets the MIDI channel `track_id`'s instrument receives events on.
    pub fn set_instrument_midi_channel(&mut self, track_id: u64, channel: u8) {
        if let Some(slot) = self.find_slot_mut(track_id)
            && let Some(inst) = &mut slot.instrument
        {
            inst.set_midi_channel(channel);
        }
    }

    /// Queues all-notes-off on every mounted CLAP instrument across all tracks.
    pub fn queue_all_notes_off(&mut self) {
        for slot in &mut self.slots {
            if slot.track_id != 0
                && let Some(inst) = &mut slot.instrument
            {
                inst.queue_all_notes_off();
            }
        }
    }

    /// Renders `track_id`'s CLAP instrument additively into `(out_l, out_r)` when active.
    /// Returns `true` if a non-bypassed CLAP instrument processed the block.
    pub fn process_instrument_add(
        &mut self,
        track_id: u64,
        out_l: &mut [f32],
        out_r: &mut [f32],
        frames: usize,
        transport: Option<&TransportEvent>,
    ) -> bool {
        let frames = frames
            .min(out_l.len())
            .min(out_r.len())
            .min(self.scratch_l.len())
            .min(self.scratch_r.len());
        if frames == 0 {
            return false;
        }
        let Some(idx) = self.slots.iter().position(|s| s.track_id == track_id) else {
            return false;
        };
        let Some(inst) = &mut self.slots[idx].instrument else {
            return false;
        };
        if inst.is_bypassed() {
            inst.flush_bypassed();
            return false;
        }

        self.scratch_l[..frames].fill(0.0);
        self.scratch_r[..frames].fill(0.0);
        inst.process_block(
            &[],
            &[],
            &mut self.scratch_l[..frames],
            &mut self.scratch_r[..frames],
            frames,
            transport,
        );
        for i in 0..frames {
            out_l[i] += self.scratch_l[i];
            out_r[i] += self.scratch_r[i];
        }
        true
    }

    /// Processes `(io_l, io_r)` in-place through `track_id`'s mounted CLAP insert effect.
    pub fn process_effect_in_place(
        &mut self,
        track_id: u64,
        io_l: &mut [f32],
        io_r: &mut [f32],
        frames: usize,
        transport: Option<&TransportEvent>,
    ) {
        for index in 0..MAX_TRACK_EFFECTS {
            self.process_effect_at(track_id, index, io_l, io_r, frames, transport, None);
        }
    }

    /// Processes one insert effect in place, optionally feeding a sidechain
    /// signal into its second input port.
    #[allow(clippy::too_many_arguments)]
    pub fn process_effect_at(
        &mut self,
        track_id: u64,
        effect_index: usize,
        io_l: &mut [f32],
        io_r: &mut [f32],
        frames: usize,
        transport: Option<&TransportEvent>,
        sidechain: Option<(&[f32], &[f32])>,
    ) {
        let frames = frames
            .min(io_l.len())
            .min(io_r.len())
            .min(self.scratch_l.len())
            .min(self.scratch_r.len());
        if frames == 0 {
            return;
        }
        let slot = if track_id == daw_core::MASTER_BUS_ID {
            &mut self.master_slot
        } else {
            let Some(idx) = self.slots.iter().position(|s| s.track_id == track_id) else {
                return;
            };
            &mut self.slots[idx]
        };
        let Some(Some(fx)) = slot.effects.get_mut(effect_index) else {
            return;
        };
        if fx.is_bypassed() {
            fx.flush_bypassed();
            return;
        }
        let frames = frames.min(fx.max_frames);
        fx.process_block_sc(
            &io_l[..frames],
            &io_r[..frames],
            sidechain,
            &mut self.scratch_l[..frames],
            &mut self.scratch_r[..frames],
            frames,
            transport,
        );
        io_l[..frames].copy_from_slice(&self.scratch_l[..frames]);
        io_r[..frames].copy_from_slice(&self.scratch_r[..frames]);
    }

    /// Sets the sidechain source track for one effect slot (0 clears).
    pub fn set_sidechain_source(&mut self, track_id: u64, effect_index: usize, source: u64) {
        if let Some(slot) = self.find_slot_mut(track_id)
            && let Some(slot_source) = slot.sidechain_sources.get_mut(effect_index)
        {
            *slot_source = source;
        }
    }

    /// Whether any mounted effect uses `track_id` as its sidechain source.
    #[must_use]
    pub fn is_sidechain_source(&self, track_id: u64) -> bool {
        track_id != 0
            && (self.is_master_sidechain_source(track_id)
                || self
                    .slots
                    .iter()
                    .any(|slot| slot.track_id != 0 && slot.sidechain_sources.contains(&track_id)))
    }

    /// Whether a master-bus effect uses `track_id` as its sidechain source.
    /// Master inserts run after the whole chunk, so their taps accumulate
    /// across the chunk's sub-slices (see `TrackMixer::render_chunk`).
    #[must_use]
    pub fn is_master_sidechain_source(&self, track_id: u64) -> bool {
        track_id != 0 && self.master_slot.sidechain_sources.contains(&track_id)
    }

    /// Sidechain source track configured for one effect slot (0 = none).
    #[must_use]
    pub fn sidechain_source(&self, track_id: u64, effect_index: usize) -> u64 {
        self.find_slot(track_id)
            .and_then(|slot| {
                slot.sidechain_sources
                    .get(effect_index)
                    .copied()
                    .filter(|source| *source != 0)
            })
            .unwrap_or(0)
    }
}

/// Window APIs to try for a floating editor, best first. Under a Wayland session a
/// plug-in that speaks Wayland natively gets a real Wayland window; every other
/// plug-in falls back to the platform default (X11 through XWayland on Linux).
fn floating_api_candidates() -> [Option<GuiApiType<'static>>; 2] {
    let wayland = cfg!(all(unix, not(target_os = "macos")))
        && std::env::var_os("WAYLAND_DISPLAY").is_some_and(|display| !display.is_empty());
    [
        wayland.then_some(GuiApiType::WAYLAND),
        GuiApiType::default_for_current_platform(),
    ]
}

#[cfg(test)]
pub(crate) mod tests {
    use clack_extensions::audio_ports::AudioPortFlags;
    use std::cell::Cell;

    use assert_no_alloc::assert_no_alloc;
    use clack_extensions::audio_ports::{
        AudioPortInfo, AudioPortInfoWriter, AudioPortType, PluginAudioPorts, PluginAudioPortsImpl,
    };
    use clack_extensions::note_ports::{
        NoteDialects, NotePortInfo, NotePortInfoWriter, PluginNotePorts, PluginNotePortsImpl,
    };
    use clack_extensions::state::{PluginState, PluginStateImpl};
    use clack_host::events::Match;
    use clack_host::events::spaces::CoreEventSpace;
    use clack_plugin::clack_entry;
    use clack_plugin::plugin::PluginAudioProcessor as ClapPluginAudioProcessor;
    use clack_plugin::prelude::*;
    use clack_plugin::stream::{InputStream, OutputStream};

    use super::*;

    struct TestSynthPlugin;
    struct TestSynthMainThread {
        gain: Cell<f32>,
    }
    struct TestSynthProcessor {
        active_notes: [bool; 128],
        phase: f32,
        sample_rate: f32,
        gain: f32,
    }

    impl Plugin for TestSynthPlugin {
        type AudioProcessor<'a> = TestSynthProcessor;
        type Shared<'a> = ();
        type MainThread<'a> = TestSynthMainThread;

        fn declare_extensions(
            builder: &mut PluginExtensions<Self>,
            _shared: Option<&Self::Shared<'_>>,
        ) {
            builder
                .register::<PluginAudioPorts>()
                .register::<PluginNotePorts>()
                .register::<PluginState>()
                .register::<PluginGui>();
        }
    }

    impl PluginMainThread<'_, ()> for TestSynthMainThread {}

    impl PluginAudioPortsImpl for TestSynthMainThread {
        fn count(&self, is_input: bool) -> u32 {
            if is_input { 0 } else { 1 }
        }

        fn get(&self, index: u32, is_input: bool, writer: &mut AudioPortInfoWriter) {
            if !is_input && index == 0 {
                writer.set(&AudioPortInfo {
                    id: ClapId::new(1),
                    name: b"Main Out",
                    channel_count: 2,
                    flags: AudioPortFlags::IS_MAIN,
                    port_type: Some(AudioPortType::STEREO),
                    in_place_pair: None,
                });
            }
        }
    }

    impl PluginNotePortsImpl for TestSynthMainThread {
        fn count(&self, is_input: bool) -> u32 {
            if is_input { 1 } else { 0 }
        }

        fn get(&self, index: u32, is_input: bool, writer: &mut NotePortInfoWriter) {
            if is_input && index == 0 {
                writer.set(&NotePortInfo {
                    id: ClapId::new(1),
                    name: b"Notes In",
                    supported_dialects: NoteDialects::CLAP,
                    preferred_dialect: Some(NoteDialect::Clap),
                });
            }
        }
    }

    impl PluginStateImpl for TestSynthMainThread {
        fn save(&self, output: &mut OutputStream) -> Result<(), PluginError> {
            use std::io::Write;
            output.write_all(&self.gain.get().to_le_bytes())?;
            Ok(())
        }

        fn load(&self, input: &mut InputStream) -> Result<(), PluginError> {
            use std::io::Read;
            let mut buf = [0_u8; 4];
            input.read_exact(&mut buf)?;
            self.gain.set(f32::from_le_bytes(buf));
            Ok(())
        }
    }

    thread_local! {
        /// Editor calls the test synth received, in order (per test thread).
        static GUI_LOG: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    fn gui_log(entry: impl Into<String>) {
        GUI_LOG.with(|log| log.borrow_mut().push(entry.into()));
    }

    impl clack_extensions::gui::PluginGuiImpl for TestSynthMainThread {
        fn is_api_supported(&self, configuration: GuiConfiguration) -> bool {
            configuration.is_floating
        }
        fn get_preferred_api(&self) -> Option<GuiConfiguration<'_>> {
            None
        }
        fn create(&self, configuration: GuiConfiguration) -> Result<(), PluginError> {
            gui_log(format!("create floating={}", configuration.is_floating));
            Ok(())
        }
        fn destroy(&self) {
            gui_log("destroy");
        }
        fn set_scale(&self, _scale: f64) -> Result<(), PluginError> {
            Ok(())
        }
        fn get_size(&self) -> Option<GuiSize> {
            Some(GuiSize {
                width: 320,
                height: 200,
            })
        }
        fn set_size(&self, _size: GuiSize) -> Result<(), PluginError> {
            Ok(())
        }
        fn set_parent(&self, _window: clack_extensions::gui::Window) -> Result<(), PluginError> {
            Err(PluginError::Message("the test editor only floats"))
        }
        fn set_transient(&self, _window: clack_extensions::gui::Window) -> Result<(), PluginError> {
            Ok(())
        }
        fn suggest_title(&self, title: &str) {
            gui_log(format!("title {title}"));
        }
        fn show(&self) -> Result<(), PluginError> {
            gui_log("show");
            Ok(())
        }
        fn hide(&self) -> Result<(), PluginError> {
            gui_log("hide");
            Ok(())
        }
    }

    impl DefaultPluginFactory for TestSynthPlugin {
        fn get_descriptor() -> PluginDescriptor {
            use clack_plugin::plugin::features::*;
            PluginDescriptor::new("org.overdaw.test.synth", "Test CLAP Synth").with_features([
                INSTRUMENT,
                SYNTHESIZER,
                STEREO,
            ])
        }

        fn new_shared(_host: HostSharedHandle<'_>) -> Result<Self::Shared<'_>, PluginError> {
            Ok(())
        }

        fn new_main_thread<'a>(
            _host: HostMainThreadHandle<'a>,
            _shared: &'a Self::Shared<'a>,
        ) -> Result<Self::MainThread<'a>, PluginError> {
            Ok(TestSynthMainThread {
                gain: Cell::new(0.5),
            })
        }
    }

    impl<'a> ClapPluginAudioProcessor<'a, (), TestSynthMainThread> for TestSynthProcessor {
        fn activate(
            _host: HostAudioProcessorHandle<'a>,
            main_thread: &TestSynthMainThread,
            _shared: &'a (),
            audio_config: PluginAudioConfiguration,
        ) -> Result<Self, PluginError> {
            Ok(Self {
                active_notes: [false; 128],
                phase: 0.0,
                sample_rate: audio_config.sample_rate as f32,
                gain: main_thread.gain.get(),
            })
        }

        fn process(
            &mut self,
            _process: Process,
            mut audio: Audio,
            events: Events,
        ) -> Result<ProcessStatus, PluginError> {
            for event in events.input {
                if let Some(CoreEventSpace::NoteOn(note)) = event.as_core_event() {
                    if let Match::Specific(k) = note.key()
                        && let Some(active) = self.active_notes.get_mut(k as usize)
                    {
                        *active = true;
                    }
                } else if let Some(CoreEventSpace::NoteOff(note)) = event.as_core_event() {
                    if let Match::Specific(k) = note.key()
                        && let Some(active) = self.active_notes.get_mut(k as usize)
                    {
                        *active = false;
                    }
                } else if let Some(CoreEventSpace::NoteChoke(_)) = event.as_core_event() {
                    self.active_notes.fill(false);
                }
            }

            let any_active = self.active_notes.iter().any(|&a| a);
            if let Some(mut out) = audio.output_port(0)
                && let Some(mut chs) = out.channels()?.into_f32()
            {
                let frames = chs.frames_count() as usize;
                let left = chs.channel_mut(0).unwrap();
                for sample in &mut left[..frames] {
                    *sample = if any_active {
                        self.phase = (self.phase + 440.0 / self.sample_rate).fract();
                        if self.phase < 0.5 {
                            self.gain
                        } else {
                            -self.gain
                        }
                    } else {
                        0.0
                    };
                }
                if chs.channel_count() > 1 {
                    let (mut c0, mut c1) = chs.split_at_mut(1);
                    let src = c0.channel_mut(0).unwrap();
                    let dst = c1.channel_mut(0).unwrap();
                    dst[..frames].copy_from_slice(&src[..frames]);
                }
            }
            Ok(ProcessStatus::Continue)
        }

        fn reset(&mut self) {
            self.active_notes.fill(false);
            self.phase = 0.0;
        }
    }

    struct TestGainEffectPlugin<const DELAY: usize = 0>;
    struct TestGainEffectMainThread<const DELAY: usize>;
    struct TestGainEffectProcessor<const DELAY: usize> {
        left: Box<[f32]>,
        right: Box<[f32]>,
        cursor: usize,
    }

    impl<const DELAY: usize> Plugin for TestGainEffectPlugin<DELAY> {
        type AudioProcessor<'a> = TestGainEffectProcessor<DELAY>;
        type Shared<'a> = ();
        type MainThread<'a> = TestGainEffectMainThread<DELAY>;

        fn declare_extensions(
            builder: &mut PluginExtensions<Self>,
            _shared: Option<&Self::Shared<'_>>,
        ) {
            builder
                .register::<PluginAudioPorts>()
                .register::<PluginLatency>();
        }
    }

    impl<const DELAY: usize> PluginMainThread<'_, ()> for TestGainEffectMainThread<DELAY> {}

    impl<const DELAY: usize> clack_extensions::latency::PluginLatencyImpl
        for TestGainEffectMainThread<DELAY>
    {
        fn get(&self) -> u32 {
            DELAY as u32
        }
    }

    impl<const DELAY: usize> PluginAudioPortsImpl for TestGainEffectMainThread<DELAY> {
        fn count(&self, _is_input: bool) -> u32 {
            2
        }

        fn get(&self, index: u32, _is_input: bool, writer: &mut AudioPortInfoWriter) {
            if index < 2 {
                writer.set(&AudioPortInfo {
                    id: ClapId::new(index + 1),
                    name: b"Stereo",
                    channel_count: 2,
                    flags: if index == 0 {
                        AudioPortFlags::IS_MAIN
                    } else {
                        AudioPortFlags::empty()
                    },
                    port_type: Some(AudioPortType::STEREO),
                    in_place_pair: Some(ClapId::new(1)),
                });
            }
        }
    }

    impl<const DELAY: usize> DefaultPluginFactory for TestGainEffectPlugin<DELAY> {
        fn get_descriptor() -> PluginDescriptor {
            use clack_plugin::plugin::features::{AUDIO_EFFECT, STEREO};
            let id = if DELAY == 0 {
                "org.overdaw.test.halfgain"
            } else {
                "org.overdaw.test.latency"
            };
            PluginDescriptor::new(id, "Test Half Gain FX").with_features([AUDIO_EFFECT, STEREO])
        }

        fn new_shared(_host: HostSharedHandle<'_>) -> Result<Self::Shared<'_>, PluginError> {
            Ok(())
        }

        fn new_main_thread<'a>(
            _host: HostMainThreadHandle<'a>,
            _shared: &'a Self::Shared<'a>,
        ) -> Result<Self::MainThread<'a>, PluginError> {
            Ok(TestGainEffectMainThread)
        }
    }

    impl<'a, const DELAY: usize> ClapPluginAudioProcessor<'a, (), TestGainEffectMainThread<DELAY>>
        for TestGainEffectProcessor<DELAY>
    {
        fn activate(
            _host: HostAudioProcessorHandle<'a>,
            _main_thread: &TestGainEffectMainThread<DELAY>,
            _shared: &'a (),
            _audio_config: PluginAudioConfiguration,
        ) -> Result<Self, PluginError> {
            Ok(Self {
                left: vec![0.0; DELAY].into_boxed_slice(),
                right: vec![0.0; DELAY].into_boxed_slice(),
                cursor: 0,
            })
        }

        fn process(
            &mut self,
            _process: Process,
            mut audio: Audio,
            _events: Events,
        ) -> Result<ProcessStatus, PluginError> {
            assert!(audio.input_port(1).is_some());
            assert!(audio.output_port(1).is_some());
            let mut input_buf = [0.0_f32; 256];
            let mut input_buf_r = [0.0_f32; 256];
            let frames = {
                let in_port = audio.input_port(0).unwrap();
                let in_chs = in_port.channels().unwrap().into_f32().unwrap();
                let n = (in_chs.frames_count() as usize).min(256);
                input_buf[..n].copy_from_slice(&in_chs.channel(0).unwrap()[..n]);
                input_buf_r[..n].copy_from_slice(&in_chs.channel(1).unwrap()[..n]);
                n
            };
            let mut out_port = audio.output_port(0).unwrap();
            let mut out_chs = out_port.channels().unwrap().into_f32().unwrap();
            for (i, sample) in out_chs.channel_mut(0).unwrap()[..frames]
                .iter_mut()
                .enumerate()
            {
                let input = input_buf[i] * 0.5;
                *sample = if DELAY == 0 {
                    input
                } else {
                    std::mem::replace(&mut self.left[(self.cursor + i) % DELAY], input)
                };
            }
            for (i, sample) in out_chs.channel_mut(1).unwrap()[..frames]
                .iter_mut()
                .enumerate()
            {
                let input = input_buf_r[i] * 0.5;
                *sample = if DELAY == 0 {
                    input
                } else {
                    std::mem::replace(&mut self.right[(self.cursor + i) % DELAY], input)
                };
            }
            if DELAY != 0 {
                self.cursor = (self.cursor + frames) % DELAY;
            }
            Ok(ProcessStatus::Continue)
        }
    }

    /// Pass-through effect with one `CHANNELS`-channel main port whose CLAP
    /// `tail` extension reports a raw `u32::MAX` (CLAP's "infinite tail").
    struct TestPassThroughPlugin<const CHANNELS: u32>;
    struct TestPassThroughMainThread<const CHANNELS: u32>;
    struct TestPassThroughProcessor<const CHANNELS: u32>;

    impl<const CHANNELS: u32> Plugin for TestPassThroughPlugin<CHANNELS> {
        type AudioProcessor<'a> = TestPassThroughProcessor<CHANNELS>;
        type Shared<'a> = ();
        type MainThread<'a> = TestPassThroughMainThread<CHANNELS>;

        fn declare_extensions(
            builder: &mut PluginExtensions<Self>,
            _shared: Option<&Self::Shared<'_>>,
        ) {
            builder
                .register::<PluginAudioPorts>()
                .register::<PluginTail>();
        }
    }

    impl<const CHANNELS: u32> PluginMainThread<'_, ()> for TestPassThroughMainThread<CHANNELS> {}

    impl<const CHANNELS: u32> PluginAudioPortsImpl for TestPassThroughMainThread<CHANNELS> {
        fn count(&self, _is_input: bool) -> u32 {
            1
        }

        fn get(&self, index: u32, _is_input: bool, writer: &mut AudioPortInfoWriter) {
            if index == 0 {
                writer.set(&AudioPortInfo {
                    id: ClapId::new(1),
                    name: b"Main",
                    channel_count: CHANNELS,
                    flags: AudioPortFlags::IS_MAIN,
                    port_type: Some(if CHANNELS == 1 {
                        AudioPortType::MONO
                    } else {
                        AudioPortType::STEREO
                    }),
                    in_place_pair: None,
                });
            }
        }
    }

    impl<const CHANNELS: u32> clack_extensions::tail::PluginTailImpl
        for TestPassThroughProcessor<CHANNELS>
    {
        fn get(&self) -> TailLength {
            TailLength::from_raw(u32::MAX)
        }
    }

    impl<const CHANNELS: u32> DefaultPluginFactory for TestPassThroughPlugin<CHANNELS> {
        fn get_descriptor() -> PluginDescriptor {
            use clack_plugin::plugin::features::{AUDIO_EFFECT, STEREO};
            PluginDescriptor::new("org.overdaw.test.pass-through", "Test Pass-Through")
                .with_features([AUDIO_EFFECT, STEREO])
        }

        fn new_shared(_host: HostSharedHandle<'_>) -> Result<Self::Shared<'_>, PluginError> {
            Ok(())
        }

        fn new_main_thread<'a>(
            _host: HostMainThreadHandle<'a>,
            _shared: &'a Self::Shared<'a>,
        ) -> Result<Self::MainThread<'a>, PluginError> {
            Ok(TestPassThroughMainThread)
        }
    }

    impl<'a, const CHANNELS: u32>
        ClapPluginAudioProcessor<'a, (), TestPassThroughMainThread<CHANNELS>>
        for TestPassThroughProcessor<CHANNELS>
    {
        fn activate(
            _host: HostAudioProcessorHandle<'a>,
            _main_thread: &TestPassThroughMainThread<CHANNELS>,
            _shared: &'a (),
            _audio_config: PluginAudioConfiguration,
        ) -> Result<Self, PluginError> {
            Ok(Self)
        }

        fn process(
            &mut self,
            _process: Process,
            mut audio: Audio,
            _events: Events,
        ) -> Result<ProcessStatus, PluginError> {
            let mut input = [[0.0_f32; 256]; 2];
            let frames = {
                let port = audio.input_port(0).unwrap();
                let channels = port.channels().unwrap().into_f32().unwrap();
                let n = (channels.frames_count() as usize).min(256);
                for (index, buffer) in input.iter_mut().enumerate().take(CHANNELS as usize) {
                    buffer[..n].copy_from_slice(&channels.channel(index as u32).unwrap()[..n]);
                }
                n
            };
            let mut port = audio.output_port(0).unwrap();
            let mut channels = port.channels().unwrap().into_f32().unwrap();
            for (index, buffer) in input.iter().enumerate().take(CHANNELS as usize) {
                channels.channel_mut(index as u32).unwrap()[..frames]
                    .copy_from_slice(&buffer[..frames]);
            }
            Ok(ProcessStatus::Continue)
        }
    }

    static INFINITE_TAIL_ENTRY: EntryDescriptor =
        clack_entry!(SinglePluginEntry<TestPassThroughPlugin<2>>);
    static MONO_ENTRY: EntryDescriptor = clack_entry!(SinglePluginEntry<TestPassThroughPlugin<1>>);

    pub(crate) fn load_infinite_tail_entry() -> PluginEntry {
        unsafe { PluginEntry::load_from_raw(&INFINITE_TAIL_ENTRY, c"/virtual/infinite-tail.clap") }
            .unwrap()
    }

    #[test]
    fn mono_main_input_hears_both_channels() {
        let entry =
            unsafe { PluginEntry::load_from_raw(&MONO_ENTRY, c"/virtual/mono.clap") }.unwrap();
        let (mut loaded, mut node) = LoadedClapPlugin::load_from_entry(
            &entry,
            "/virtual/mono.clap",
            "org.overdaw.test.pass-through",
            "Test Pass-Through",
            ClapPluginRole::Effect(0),
            48_000,
            256,
            None,
        )
        .unwrap();
        // Hard-right input must still reach a mono plug-in.
        let (in_l, in_r) = (vec![0.0_f32; 64], vec![0.8_f32; 64]);
        let (mut out_l, mut out_r) = (vec![0.0; 64], vec![0.0; 64]);
        node.process_block(&in_l, &in_r, &mut out_l, &mut out_r, 64, None);
        assert!(
            out_l.iter().chain(&out_r).all(|s| (*s - 0.4).abs() < 1e-6),
            "{out_l:?}"
        );
        loaded.deactivate_node(node);
    }

    /// Effect whose stereo signal is split across two unflagged mono ports in each
    /// direction; it swaps left and right so a wrong port map is audible.
    struct TestSplitStereoPlugin;
    struct TestSplitStereoMainThread;
    struct TestSplitStereoProcessor;

    impl Plugin for TestSplitStereoPlugin {
        type AudioProcessor<'a> = TestSplitStereoProcessor;
        type Shared<'a> = ();
        type MainThread<'a> = TestSplitStereoMainThread;

        fn declare_extensions(
            builder: &mut PluginExtensions<Self>,
            _shared: Option<&Self::Shared<'_>>,
        ) {
            builder.register::<PluginAudioPorts>();
        }
    }

    impl PluginMainThread<'_, ()> for TestSplitStereoMainThread {}

    impl PluginAudioPortsImpl for TestSplitStereoMainThread {
        fn count(&self, _is_input: bool) -> u32 {
            2
        }

        fn get(&self, index: u32, _is_input: bool, writer: &mut AudioPortInfoWriter) {
            if index < 2 {
                writer.set(&AudioPortInfo {
                    id: ClapId::new(index + 1),
                    name: if index == 0 { b"Left" } else { b"Right" },
                    channel_count: 1,
                    flags: AudioPortFlags::empty(),
                    port_type: Some(AudioPortType::MONO),
                    in_place_pair: None,
                });
            }
        }
    }

    impl DefaultPluginFactory for TestSplitStereoPlugin {
        fn get_descriptor() -> PluginDescriptor {
            use clack_plugin::plugin::features::{AUDIO_EFFECT, STEREO};
            PluginDescriptor::new("org.overdaw.test.split-stereo", "Test Split Stereo")
                .with_features([AUDIO_EFFECT, STEREO])
        }

        fn new_shared(_host: HostSharedHandle<'_>) -> Result<Self::Shared<'_>, PluginError> {
            Ok(())
        }

        fn new_main_thread<'a>(
            _host: HostMainThreadHandle<'a>,
            _shared: &'a Self::Shared<'a>,
        ) -> Result<Self::MainThread<'a>, PluginError> {
            Ok(TestSplitStereoMainThread)
        }
    }

    impl<'a> ClapPluginAudioProcessor<'a, (), TestSplitStereoMainThread> for TestSplitStereoProcessor {
        fn activate(
            _host: HostAudioProcessorHandle<'a>,
            _main_thread: &TestSplitStereoMainThread,
            _shared: &'a (),
            _audio_config: PluginAudioConfiguration,
        ) -> Result<Self, PluginError> {
            Ok(Self)
        }

        fn process(
            &mut self,
            _process: Process,
            mut audio: Audio,
            _events: Events,
        ) -> Result<ProcessStatus, PluginError> {
            let mut input = [[0.0_f32; 256]; 2];
            let mut frames = 0;
            for (port, buffer) in input.iter_mut().enumerate() {
                let port = audio.input_port(port).unwrap();
                let channels = port.channels().unwrap().into_f32().unwrap();
                frames = (channels.frames_count() as usize).min(256);
                buffer[..frames].copy_from_slice(&channels.channel(0).unwrap()[..frames]);
            }
            for (port, buffer) in input.iter().rev().enumerate() {
                let mut port = audio.output_port(port).unwrap();
                let mut channels = port.channels().unwrap().into_f32().unwrap();
                channels.channel_mut(0).unwrap()[..frames].copy_from_slice(&buffer[..frames]);
            }
            Ok(ProcessStatus::Continue)
        }
    }

    static SPLIT_STEREO_ENTRY: EntryDescriptor =
        clack_entry!(SinglePluginEntry<TestSplitStereoPlugin>);

    #[test]
    fn stereo_split_across_two_mono_ports_keeps_both_channels() {
        let entry =
            unsafe { PluginEntry::load_from_raw(&SPLIT_STEREO_ENTRY, c"/virtual/split.clap") }
                .unwrap();
        let (mut loaded, mut node) = LoadedClapPlugin::load_from_entry(
            &entry,
            "/virtual/split.clap",
            "org.overdaw.test.split-stereo",
            "Test Split Stereo",
            ClapPluginRole::Effect(0),
            48_000,
            256,
            None,
        )
        .unwrap();
        // The second port is the right channel, not a sidechain.
        assert!(!node.has_sidechain());
        let (in_l, in_r) = (vec![0.25_f32; 64], vec![-0.5_f32; 64]);
        let (mut out_l, mut out_r) = (vec![0.0; 64], vec![0.0; 64]);
        node.process_block(&in_l, &in_r, &mut out_l, &mut out_r, 64, None);
        // The plug-in swaps its ports, so a correct map hears the swap.
        assert!(out_l.iter().all(|s| *s == -0.5), "{out_l:?}");
        assert!(out_r.iter().all(|s| *s == 0.25), "{out_r:?}");
        loaded.deactivate_node(node);
    }

    #[test]
    fn port_map_honours_the_main_flag() {
        // Flagged mono main plus a mono aux: aux is the sidechain, not the right channel.
        let flagged = PortMap::of(&[(1, true), (1, false)], true);
        assert_eq!(
            flagged,
            PortMap {
                main: Some(0),
                right: None,
                sidechain: Some(1)
            }
        );
        // A main port that is not first is still the main port.
        let late_main = PortMap::of(&[(2, false), (2, true)], true);
        assert_eq!(late_main.main, Some(1));
        assert_eq!(late_main.sidechain, Some(0));
        // Outputs never get a sidechain; instruments have no main input.
        assert_eq!(PortMap::of(&[(2, true), (2, false)], false).sidechain, None);
        assert_eq!(PortMap::of(&[], true), PortMap::default());
    }

    /// Effect with one writable parameter (id 7, 0..=10, default 1), one read-only
    /// parameter (id 8) and no CLAP `state` extension.
    struct TestStatelessPlugin;
    struct TestStatelessMainThread {
        value: Cell<f64>,
    }
    struct TestStatelessProcessor;

    impl Plugin for TestStatelessPlugin {
        type AudioProcessor<'a> = TestStatelessProcessor;
        type Shared<'a> = ();
        type MainThread<'a> = TestStatelessMainThread;

        fn declare_extensions(
            builder: &mut PluginExtensions<Self>,
            _shared: Option<&Self::Shared<'_>>,
        ) {
            builder
                .register::<PluginAudioPorts>()
                .register::<clack_extensions::params::PluginParams>();
        }
    }

    impl PluginMainThread<'_, ()> for TestStatelessMainThread {}

    impl PluginAudioPortsImpl for TestStatelessMainThread {
        fn count(&self, _is_input: bool) -> u32 {
            1
        }

        fn get(&self, index: u32, _is_input: bool, writer: &mut AudioPortInfoWriter) {
            if index == 0 {
                writer.set(&AudioPortInfo {
                    id: ClapId::new(1),
                    name: b"Main",
                    channel_count: 2,
                    flags: AudioPortFlags::IS_MAIN,
                    port_type: Some(AudioPortType::STEREO),
                    in_place_pair: None,
                });
            }
        }
    }

    impl clack_extensions::params::PluginMainThreadParams for TestStatelessMainThread {
        fn count(&self) -> u32 {
            2
        }

        fn get_info(&self, param_index: u32, info: &mut clack_extensions::params::ParamInfoWriter) {
            let (id, flags, name) = match param_index {
                0 => (7, ParamInfoFlags::IS_AUTOMATABLE, b"Amount".as_slice()),
                1 => (8, ParamInfoFlags::IS_READONLY, b"Meter".as_slice()),
                _ => return,
            };
            info.set(&clack_extensions::params::ParamInfo {
                id: ClapId::new(id),
                flags,
                cookie: Default::default(),
                name,
                module: b"",
                min_value: 0.0,
                max_value: 10.0,
                default_value: 1.0,
            });
        }

        fn get_value(&self, param_id: ClapId) -> Option<f64> {
            match param_id.get() {
                7 => Some(self.value.get()),
                8 => Some(3.0),
                _ => None,
            }
        }

        fn value_to_text(
            &self,
            _param_id: ClapId,
            value: f64,
            writer: &mut clack_extensions::params::ParamDisplayWriter,
        ) -> core::fmt::Result {
            use core::fmt::Write as _;
            write!(writer, "{value}")
        }

        fn text_to_value(&self, _param_id: ClapId, text: &std::ffi::CStr) -> Option<f64> {
            text.to_str().ok()?.parse().ok()
        }

        fn flush(&self, input: &InputEvents, _output: &mut OutputEvents) {
            for event in input {
                if let Some(CoreEventSpace::ParamValue(change)) = event.as_core_event()
                    && change.param_id().map(ClapId::get) == Some(7)
                {
                    self.value.set(change.value().clamp(0.0, 10.0));
                }
            }
        }
    }

    impl clack_extensions::params::PluginAudioProcessorParams for TestStatelessProcessor {
        fn flush(&mut self, _input: &InputEvents, _output: &mut OutputEvents) {}
    }

    impl DefaultPluginFactory for TestStatelessPlugin {
        fn get_descriptor() -> PluginDescriptor {
            use clack_plugin::plugin::features::{AUDIO_EFFECT, STEREO};
            PluginDescriptor::new("org.overdaw.test.stateless", "Test Stateless")
                .with_features([AUDIO_EFFECT, STEREO])
        }

        fn new_shared(_host: HostSharedHandle<'_>) -> Result<Self::Shared<'_>, PluginError> {
            Ok(())
        }

        fn new_main_thread<'a>(
            _host: HostMainThreadHandle<'a>,
            _shared: &'a Self::Shared<'a>,
        ) -> Result<Self::MainThread<'a>, PluginError> {
            Ok(TestStatelessMainThread {
                value: Cell::new(1.0),
            })
        }
    }

    impl<'a> ClapPluginAudioProcessor<'a, (), TestStatelessMainThread> for TestStatelessProcessor {
        fn activate(
            _host: HostAudioProcessorHandle<'a>,
            _main_thread: &TestStatelessMainThread,
            _shared: &'a (),
            _audio_config: PluginAudioConfiguration,
        ) -> Result<Self, PluginError> {
            Ok(Self)
        }

        fn process(
            &mut self,
            _process: Process,
            _audio: Audio,
            _events: Events,
        ) -> Result<ProcessStatus, PluginError> {
            Ok(ProcessStatus::Continue)
        }
    }

    static STATELESS_ENTRY: EntryDescriptor = clack_entry!(SinglePluginEntry<TestStatelessPlugin>);

    #[test]
    fn stateless_plugins_keep_parameter_values_through_a_snapshot() {
        let entry =
            unsafe { PluginEntry::load_from_raw(&STATELESS_ENTRY, c"/virtual/stateless.clap") }
                .unwrap();
        let load = |state: Option<&[u8]>| {
            LoadedClapPlugin::load_from_entry(
                &entry,
                "/virtual/stateless.clap",
                "org.overdaw.test.stateless",
                "Test Stateless",
                ClapPluginRole::Effect(0),
                48_000,
                256,
                state,
            )
            .unwrap()
        };
        let value_of = |loaded: &mut LoadedClapPlugin| {
            loaded
                .list_params()
                .into_iter()
                .find(|param| param.id == 7)
                .unwrap()
                .value
        };

        let (mut fresh, node) = load(None);
        let defaults = fresh.save_state().unwrap();
        assert!(defaults.starts_with(PARAM_SNAPSHOT_MAGIC), "{defaults:?}");
        // Only the writable parameter is captured.
        assert_eq!(parse_param_snapshot(&defaults), Some(vec![(7, 1.0)]));
        // An active instance cannot take the snapshot; the caller reloads instead.
        let edited = [
            PARAM_SNAPSHOT_MAGIC.as_slice(),
            &1_u32.to_le_bytes(),
            &7_u32.to_le_bytes(),
            &4.5_f64.to_le_bytes(),
        ]
        .concat();
        assert!(fresh.load_state(&edited).is_err());
        fresh.deactivate_node(node);

        let (mut reloaded, node) = load(Some(&edited));
        assert_eq!(value_of(&mut reloaded), 4.5);
        assert_eq!(reloaded.save_state().unwrap(), edited);
        reloaded.deactivate_node(node);

        // Truncated or foreign blobs are ignored, not misread.
        assert_eq!(parse_param_snapshot(&edited[..edited.len() - 1]), None);
        let (mut ignored, node) = load(Some(b"not a snapshot"));
        assert_eq!(value_of(&mut ignored), 1.0);
        ignored.deactivate_node(node);
    }

    #[test]
    fn builtin_delay_and_reverb_report_tails_through_clap() {
        for (id, name) in [
            ("org.overdaw.delay", "OverDAW Delay"),
            ("org.overdaw.reverb", "OverDAW Reverb"),
        ] {
            let (mut loaded, node) = LoadedClapPlugin::load_from_path(
                Path::new(BUILTIN_BUNDLE_PATH),
                id,
                name,
                ClapPluginRole::Effect(0),
                48_000,
                256,
                None,
            )
            .unwrap();
            let tail = loaded.tail_frames();
            assert!(tail > 0, "{id} reports a tail through CLAP");
            assert!(tail < CLAP_INFINITE_TAIL, "{id} tail is finite");
            assert_eq!(node.tail_frames(), tail);
            loaded.deactivate_node(node);
        }
        let (mut loaded, node) = LoadedClapPlugin::load_from_path(
            Path::new(BUILTIN_BUNDLE_PATH),
            "org.overdaw.eq",
            "OverDAW EQ",
            ClapPluginRole::Effect(0),
            48_000,
            256,
            None,
        )
        .unwrap();
        assert_eq!(loaded.tail_frames(), 0, "EQ has no tail");
        loaded.deactivate_node(node);
    }

    #[test]
    fn huge_or_non_finite_input_cannot_poison_builtin_effects() {
        for (id, name) in [
            ("org.overdaw.reverb", "OverDAW Reverb"),
            ("org.overdaw.chorus", "OverDAW Chorus"),
            ("org.overdaw.compressor", "OverDAW Compressor"),
            ("org.overdaw.delay", "OverDAW Delay"),
        ] {
            let (mut loaded, mut node) = LoadedClapPlugin::load_from_path(
                Path::new(BUILTIN_BUNDLE_PATH),
                id,
                name,
                ClapPluginRole::Effect(0),
                48_000,
                256,
                None,
            )
            .unwrap();
            // A sustained burst of huge finite samples (as a misbehaving
            // upstream plug-in might emit), plus Inf/NaN.
            let mut burst = vec![3e38_f32; 256];
            burst[4] = f32::INFINITY;
            burst[5] = f32::NAN;
            let (mut out_l, mut out_r) = (vec![0.0; 256], vec![0.0; 256]);
            for _ in 0..40 {
                node.process_block(&burst, &burst, &mut out_l, &mut out_r, 256, None);
            }
            // Then ordinary audio: every output stays finite and bounded.
            let steady = vec![0.25_f32; 256];
            for _ in 0..190 {
                node.process_block(&steady, &steady, &mut out_l, &mut out_r, 256, None);
                assert!(
                    out_l
                        .iter()
                        .chain(&out_r)
                        .all(|s| s.is_finite() && s.abs() <= 16.0),
                    "{id} output poisoned"
                );
            }
            assert!(
                out_l.iter().any(|s| s.abs() > 1e-4),
                "{id} recovers to audible output"
            );
            loaded.deactivate_node(node);
        }
    }

    #[test]
    fn failed_start_processing_drops_the_nodes_latency() {
        let entry = load_latency_entry();
        let (mut loaded, mut node) = LoadedClapPlugin::load_from_entry(
            &entry,
            "/virtual/latency.clap",
            "org.overdaw.test.latency",
            "Test Delay",
            ClapPluginRole::Effect(0),
            48_000,
            256,
            None,
        )
        .unwrap();
        assert_eq!(node.latency(), 37);
        assert!(!node.processing_failed());
        // What `process_block` latches when the plug-in refuses to start.
        node.start_failed = true;
        assert!(node.processing_failed());
        assert_eq!(node.latency(), 0, "no compensation for a dead plug-in");
        // The rack reports it per slot for the device card (bit n+1 =
        // insert n), and only while it is failing.
        node.start_failed = true;
        let mut slot = ClapTrackSlot {
            track_id: 7,
            instrument: None,
            effects: Default::default(),
            sidechain_sources: [0; MAX_TRACK_EFFECTS],
        };
        slot.effects[1] = Some(node);
        assert_eq!(slot.failed_mask(), 1 << 2);
        let mut node = slot.effects[1].take().unwrap();
        node.start_failed = false;
        slot.effects[1] = Some(node);
        assert_eq!(slot.failed_mask(), 0);
        let node = slot.effects[1].take().unwrap();
        loaded.deactivate_node(node);
    }

    #[test]
    fn isolated_node_matches_direct_and_survives_child_kill() {
        use crate::MAX_BLOCK_FRAMES;
        use std::path::Path;

        let load = || {
            LoadedClapPlugin::load_from_path(
                Path::new(BUILTIN_BUNDLE_PATH),
                "org.overdaw.chorus",
                "OverDAW Chorus",
                ClapPluginRole::Effect(0),
                48_000,
                MAX_BLOCK_FRAMES,
                None,
            )
            .unwrap()
        };
        let (loaded_direct, mut direct) = load();
        let (loaded_iso, mut iso) = load();
        if let Err(err) = iso.isolate(Path::new(BUILTIN_BUNDLE_PATH), 48_000, None) {
            // Host binary not built in this invocation (e.g. lib-only
            // test run): the transport-level tests still cover the
            // protocol machinery.
            eprintln!("skipping isolation e2e: {err}");
            return;
        }
        assert!(iso.is_isolated());
        assert_eq!(
            iso.latency(),
            direct.latency() + 512,
            "isolated latency = plug-in latency + 2 quanta of 256"
        );

        // Deterministic stereo noise through identical 64-frame blocks.
        let mut state = 0x1234_5678_u32;
        let mut next = move || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            ((state >> 8) as f32 / (1 << 24) as f32) * 0.5 - 0.25
        };
        let blocks = 200_usize;
        let mut direct_out = Vec::new();
        let mut iso_out = Vec::new();
        for _ in 0..blocks {
            let mut in_l = [0.0_f32; 64];
            let mut in_r = [0.0_f32; 64];
            for i in 0..64 {
                let sample = next();
                in_l[i] = sample;
                in_r[i] = -sample;
            }
            let (mut dl, mut dr) = (in_l, in_r);
            direct.process_block(&in_l, &in_r, &mut dl, &mut dr, 64, None);
            direct_out.extend_from_slice(&dl);
            direct_out.extend_from_slice(&dr);
            let (mut il, mut ir) = (in_l, in_r);
            iso.process_block(&in_l, &in_r, &mut il, &mut ir, 64, None);
            iso_out.extend_from_slice(&il);
            iso_out.extend_from_slice(&ir);
        }
        // Interleaved streams: isolated output equals direct output
        // delayed by the 512-frame transport latency.
        let delayed = 512 * 2;
        let mut max_diff = 0.0_f32;
        for i in delayed..direct_out.len().min(iso_out.len()) {
            max_diff = max_diff.max((iso_out[i] - direct_out[i - delayed]).abs());
        }
        assert!(
            max_diff < 1e-4,
            "isolated render diverges from direct by {max_diff}"
        );

        // Killing the child: the DAW-side node keeps answering (silence),
        // never a crash or hang.
        iso.isolated.as_ref().expect("backend").kill_child();
        let mut out_l = [0.5_f32; 64];
        let mut out_r = [0.5_f32; 64];
        for _ in 0..40 {
            iso.process_block(&[0.25; 64], &[0.25; 64], &mut out_l, &mut out_r, 64, None);
        }
        assert!(
            out_l.iter().chain(&out_r).all(|s| s.abs() < 1e-6),
            "dead child yields silence, not stale audio"
        );
        drop(iso);
        drop(direct);
        drop(loaded_iso);
        drop(loaded_direct);
    }

    #[test]
    fn infinite_plugin_tail_is_normalized_to_the_clap_sentinel() {
        let entry = load_infinite_tail_entry();
        let (mut loaded, node) = LoadedClapPlugin::load_from_entry(
            &entry,
            "/virtual/infinite-tail.clap",
            "org.overdaw.test.pass-through",
            "Test Pass-Through",
            ClapPluginRole::Effect(0),
            48_000,
            256,
            None,
        )
        .unwrap();
        assert_eq!(loaded.tail_frames(), CLAP_INFINITE_TAIL);
        loaded.deactivate_node(node);
    }

    static SYNTH_ENTRY: EntryDescriptor = clack_entry!(SinglePluginEntry<TestSynthPlugin>);
    static EFFECT_ENTRY: EntryDescriptor = clack_entry!(SinglePluginEntry<TestGainEffectPlugin>);
    static LATENCY_ENTRY: EntryDescriptor =
        clack_entry!(SinglePluginEntry<TestGainEffectPlugin<37>>);

    // 10_000 frames per plug-in: under the per-plug-in cap (32_768) but a
    // full chain of them exceeds MAX_CHAIN_LATENCY and must clamp.
    static LONG_LATENCY_ENTRY: EntryDescriptor =
        clack_entry!(SinglePluginEntry<TestGainEffectPlugin<10_000>>);

    pub(crate) fn load_long_latency_entry() -> PluginEntry {
        unsafe { PluginEntry::load_from_raw(&LONG_LATENCY_ENTRY, c"/virtual/long-latency.clap") }
            .unwrap()
    }

    pub(crate) fn load_latency_entry() -> PluginEntry {
        unsafe { PluginEntry::load_from_raw(&LATENCY_ENTRY, c"/virtual/latency.clap") }.unwrap()
    }

    pub(crate) fn load_test_entries() -> (PluginEntry, PluginEntry) {
        let synth_entry =
            unsafe { PluginEntry::load_from_raw(&SYNTH_ENTRY, c"/virtual/synth.clap") }.unwrap();
        let fx_entry =
            unsafe { PluginEntry::load_from_raw(&EFFECT_ENTRY, c"/virtual/fx.clap") }.unwrap();
        (synth_entry, fx_entry)
    }

    #[test]
    fn default_search_paths_are_non_empty_and_missing_dirs_scan_cleanly() {
        let paths = default_clap_search_paths();
        assert!(!paths.is_empty());

        let missing = [PathBuf::from("nonexistent_clap_folder_xyz_12345")];
        assert!(scan_clap_plugins_in(&missing).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn scanner_accepts_bundles_symlinked_into_a_search_folder() {
        let base = std::env::temp_dir().join(format!("overdaw_symlink_{}", std::process::id()));
        let root = base.join("clap");
        let store = base.join("store");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&store).unwrap();
        fs::write(store.join("Real.clap"), b"not a real library").unwrap();
        std::os::unix::fs::symlink(store.join("Real.clap"), root.join("Linked.clap")).unwrap();
        // A `..` path out of the root is still outside it.
        let escaping = root.join("..").join("store").join("Real.clap");

        let found = clap_bundle_paths(std::slice::from_ref(&root));
        let inside = is_inside_search_paths(
            &lexically_normalized(&escaping).unwrap(),
            std::slice::from_ref(&root),
        );
        fs::remove_dir_all(&base).unwrap();
        assert_eq!(found.len(), 1);
        assert!(found[0].ends_with("Linked.clap"), "{found:?}");
        assert!(!inside);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn scanner_looks_inside_folders_named_like_bundles() {
        let root = std::env::temp_dir().join(format!("overdaw_scan_{}", std::process::id()));
        let folder = root.join("Cardinal.clap");
        fs::create_dir_all(folder.join("resources")).unwrap();
        for name in ["CardinalSynth.clap", "CardinalFX.clap"] {
            fs::write(folder.join(name), b"not a real library").unwrap();
        }
        let found: Vec<_> = clap_bundle_paths(std::slice::from_ref(&root))
            .into_iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(found, ["CardinalFX.clap", "CardinalSynth.clap"]);
    }

    #[test]
    fn transport_carries_quarter_note_tempo_loop_and_meter_while_paused() {
        use daw_core::{LoopRegion, TempoMap, TempoPoint};

        let map = TempoMap::new(
            120.0,
            &[TempoPoint {
                tick: 1_920,
                bpm: 60.0,
            }],
        );
        let ctx = AudioRenderContext {
            start_sample: 144_000,
            playing: false,
            loop_region: LoopRegion {
                enabled: true,
                start_tick: 960,
                end_tick: 5_760,
            },
            tempo_map: &map,
            sample_rate: 48_000,
        };
        let event = transport_event(
            ctx,
            TimeSignature {
                numerator: 3,
                denominator: 4,
            },
        );
        assert!(event.flags.contains(
            TransportFlags::IS_LOOP_ACTIVE
                | TransportFlags::HAS_TEMPO
                | TransportFlags::HAS_TIME_SIGNATURE
        ));
        assert!(!event.flags.contains(TransportFlags::IS_PLAYING));
        assert_eq!(event.tempo, 60.0);
        assert_eq!(event.song_pos_beats, BeatTime::from_float(4.0));
        assert_eq!(event.song_pos_seconds, SecondsTime::from_float(3.0));
        assert_eq!(event.loop_start_beats, BeatTime::from_float(1.0));
        assert_eq!(event.loop_start_seconds, SecondsTime::from_float(0.5));
        assert_eq!(event.loop_end_beats, BeatTime::from_float(6.0));
        assert_eq!(event.loop_end_seconds, SecondsTime::from_float(5.0));
        assert_eq!(event.bar_start, BeatTime::from_float(3.0));
        assert_eq!(event.bar_number, 1);
    }

    #[test]
    fn closing_a_plugin_editor_forces_a_state_snapshot() {
        let (synth_entry, _) = load_test_entries();
        let (mut synth, _node) = LoadedClapPlugin::load_from_entry(
            &synth_entry,
            "/virtual/synth.clap",
            "org.overdaw.test.synth",
            "",
            ClapPluginRole::Instrument,
            48_000,
            256,
            None,
        )
        .unwrap();
        synth.open_editor("Snapshot Me").unwrap();
        synth.close_editor();
        assert!(
            synth
                .save_state_if_dirty()
                .is_some_and(|saved| saved.is_ok()),
            "closing the native editor must snapshot silently edited state"
        );
    }

    #[test]
    fn plugin_editor_window_opens_closes_and_is_destroyed_with_the_plugin() {
        GUI_LOG.with(|log| log.borrow_mut().clear());
        let take_log = || GUI_LOG.with(|log| std::mem::take(&mut *log.borrow_mut()));
        let (synth_entry, fx_entry) = load_test_entries();
        let load = |entry: &PluginEntry, path: &str, id: &str| {
            LoadedClapPlugin::load_from_entry(
                entry,
                path,
                id,
                "",
                ClapPluginRole::Instrument,
                48_000,
                256,
                None,
            )
            .unwrap()
        };

        // A plug-in without the GUI extension reports no editor.
        let (mut fx, _fx_node) = load(&fx_entry, "/virtual/fx.clap", "org.overdaw.test.halfgain");
        assert!(!fx.has_editor());
        assert!(matches!(
            fx.open_editor("FX"),
            Err(ClapHostError::Editor(_))
        ));

        let (mut synth, _node) = load(
            &synth_entry,
            "/virtual/synth.clap",
            "org.overdaw.test.synth",
        );
        assert!(synth.has_editor());
        synth.open_editor("Test Synth — Lead (Instrument)").unwrap();
        assert!(synth.editor_open());
        assert_eq!(
            take_log(),
            [
                "create floating=true",
                "title Test Synth — Lead (Instrument)",
                "show"
            ]
        );
        // Opening again just re-shows it.
        synth.open_editor("ignored").unwrap();
        assert_eq!(take_log(), ["show"]);

        // The user closes the floating window: the host destroys the editor.
        synth.instance.access_shared_handler(|h| h.closed(false));
        synth.poll_editor();
        assert!(!synth.editor_open());
        assert_eq!(take_log(), ["destroy"]);

        // Closing from OverDAW hides then destroys; dropping the plug-in cleans up too.
        synth.open_editor("again").unwrap();
        take_log();
        synth.close_editor();
        assert_eq!(take_log(), ["hide", "destroy"]);
        synth.open_editor("again").unwrap();
        take_log();
        drop(synth);
        assert_eq!(take_log(), ["hide", "destroy"]);
    }

    #[test]
    fn clap_synth_and_effect_rack_render_and_state_roundtrip_allocation_free() {
        let synth_entry =
            unsafe { PluginEntry::load_from_raw(&SYNTH_ENTRY, c"/virtual/synth.clap") }.unwrap();
        let fx_entry =
            unsafe { PluginEntry::load_from_raw(&EFFECT_ENTRY, c"/virtual/fx.clap") }.unwrap();

        let invalid_state = LoadedClapPlugin::load_from_entry(
            &synth_entry,
            "/virtual/synth.clap",
            "org.overdaw.test.synth",
            "",
            ClapPluginRole::Instrument,
            48_000,
            256,
            Some(&[0]),
        );
        assert!(matches!(invalid_state, Err(ClapHostError::State(_))));

        let state_bytes = 0.25_f32.to_le_bytes();
        let (mut loaded_synth, synth_node) = LoadedClapPlugin::load_from_entry(
            &synth_entry,
            "/virtual/synth.clap",
            "org.overdaw.test.synth",
            "",
            ClapPluginRole::Instrument,
            48_000,
            256,
            Some(&state_bytes),
        )
        .unwrap();

        assert_eq!(loaded_synth.save_state().unwrap(), state_bytes.to_vec());

        let (mut loaded_fx, fx_node) = LoadedClapPlugin::load_from_entry(
            &fx_entry,
            "/virtual/fx.clap",
            "org.overdaw.test.halfgain",
            "",
            ClapPluginRole::Effect(0),
            48_000,
            256,
            None,
        )
        .unwrap();

        let mut rack = ClapPluginRack::new(256);
        assert!(
            rack.swap_node(1, ClapPluginRole::Instrument, Some(synth_node))
                .unwrap()
                .is_none()
        );
        assert!(
            rack.swap_node(1, ClapPluginRole::Effect(0), Some(fx_node))
                .unwrap()
                .is_none()
        );

        let mut out_l = [0.0_f32; 128];
        let mut out_r = [0.0_f32; 128];

        assert_no_alloc(|| {
            rack.queue_note_on(1, 0, 69, 127, Some(7));
            assert!(rack.process_instrument_add(1, &mut out_l, &mut out_r, 128, None));
            rack.process_effect_in_place(1, &mut out_l, &mut out_r, 128, None);
        });

        let peak = out_l
            .iter()
            .chain(out_r.iter())
            .fold(0.0_f32, |m, &s| m.max(s.abs()));
        // Saved synth gain 0.25 * HalfGain effect 0.5 = 0.125
        assert!((peak - 0.125).abs() < 1e-4, "unexpected CLAP peak {peak}");

        out_l.fill(0.0);
        out_r.fill(0.0);
        assert_no_alloc(|| {
            rack.set_bypassed(1, ClapPluginRole::Instrument, true);
            assert!(!rack.process_instrument_add(1, &mut out_l, &mut out_r, 128, None));
            rack.set_bypassed(1, ClapPluginRole::Instrument, false);
            assert!(rack.process_instrument_add(1, &mut out_l, &mut out_r, 128, None));
        });
        assert!(out_l.iter().chain(&out_r).all(|&sample| sample == 0.0));

        let (old_inst, old_fx) = rack.take_track(1);
        loaded_synth.deactivate_node(old_inst.unwrap());
        loaded_fx.deactivate_node(old_fx.into_iter().flatten().next().unwrap());
        let old_id = loaded_synth.instance_id();
        let restarted = loaded_synth.reactivate(48_000, 128).unwrap();
        assert_ne!(loaded_synth.instance_id(), old_id);
        assert_eq!(loaded_synth.save_state().unwrap(), state_bytes);
        loaded_synth.deactivate_node(restarted);
    }

    #[test]
    fn effect_chain_processes_every_slot_in_order_and_skips_bypassed_ones() {
        let synth_entry =
            unsafe { PluginEntry::load_from_raw(&SYNTH_ENTRY, c"/virtual/synth.clap") }.unwrap();
        let fx_entry =
            unsafe { PluginEntry::load_from_raw(&EFFECT_ENTRY, c"/virtual/fx.clap") }.unwrap();
        let state = 0.5_f32.to_le_bytes();
        let (mut synth, synth_node) = LoadedClapPlugin::load_from_entry(
            &synth_entry,
            "/virtual/synth.clap",
            "org.overdaw.test.synth",
            "",
            ClapPluginRole::Instrument,
            48_000,
            256,
            Some(&state),
        )
        .unwrap();
        let mut rack = ClapPluginRack::new(256);
        rack.swap_node(1, ClapPluginRole::Instrument, Some(synth_node))
            .unwrap();
        let mut effects = Vec::new();
        for slot in [0_u8, 2] {
            let (loaded, node) = LoadedClapPlugin::load_from_entry(
                &fx_entry,
                "/virtual/fx.clap",
                "org.overdaw.test.halfgain",
                "",
                ClapPluginRole::Effect(slot),
                48_000,
                256,
                None,
            )
            .unwrap();
            rack.swap_node(1, ClapPluginRole::Effect(slot), Some(node))
                .unwrap();
            effects.push(loaded);
        }
        assert!(
            rack.swap_node(1, ClapPluginRole::Effect(MAX_TRACK_EFFECTS as u8), None)
                .unwrap()
                .is_none()
        );

        let peak = |rack: &mut ClapPluginRack| {
            let (mut l, mut r) = ([0.0_f32; 128], [0.0_f32; 128]);
            assert_no_alloc(|| {
                rack.queue_note_on(1, 0, 69, 127, Some(1));
                rack.process_instrument_add(1, &mut l, &mut r, 128, None);
                rack.process_effect_in_place(1, &mut l, &mut r, 128, None);
            });
            l.iter().fold(0.0_f32, |m, s| m.max(s.abs()))
        };
        assert!(
            (peak(&mut rack) - 0.125).abs() < 1e-4,
            "two half-gain inserts in series"
        );
        rack.set_bypassed(1, ClapPluginRole::Effect(2), true);
        assert!(
            (peak(&mut rack) - 0.25).abs() < 1e-4,
            "a bypassed slot passes audio through"
        );

        let (inst, fx) = rack.take_track(1);
        synth.deactivate_node(inst.unwrap());
        for (loaded, node) in effects.iter_mut().zip(fx.into_iter().flatten()) {
            loaded.deactivate_node(node);
        }
    }

    #[test]
    fn builtin_plugins_are_listed_and_render_through_the_host() {
        let builtins = builtin_clap_plugins();
        let find = |id: &str| {
            builtins
                .iter()
                .find(|p| p.id == id)
                .unwrap_or_else(|| panic!("{id} missing"))
        };
        for id in ["org.overdaw.drums", "org.overdaw.fm-keys"] {
            assert!(
                find(id).is_instrument && !find(id).is_effect,
                "{id} should be an instrument"
            );
        }
        for id in [
            "org.overdaw.chorus",
            "org.overdaw.compressor",
            "org.overdaw.eq",
            "org.overdaw.limiter",
        ] {
            assert!(
                find(id).is_effect && !find(id).is_instrument,
                "{id} should be an effect"
            );
        }
        assert!(builtins.iter().all(|p| is_builtin_bundle(&p.path)));

        let load = |id: &str, role, state: Option<&[u8]>| {
            LoadedClapPlugin::load_from_path(
                Path::new(BUILTIN_BUNDLE_PATH),
                id,
                "",
                role,
                48_000,
                256,
                state,
            )
            .unwrap()
        };
        let (mut drums, drums_node) = load("org.overdaw.drums", ClapPluginRole::Instrument, None);
        let (mut comp, comp_node) = load("org.overdaw.compressor", ClapPluginRole::Effect(0), None);
        let (_limiter, limiter_node) = load("org.overdaw.limiter", ClapPluginRole::Effect(0), None);
        assert_eq!(
            limiter_node.latency(),
            240,
            "the limiter reports its 5 ms lookahead at 48 kHz through PluginLatency"
        );

        let params = drums.list_params();
        let level = params
            .iter()
            .find(|p| p.name == "Level")
            .expect("drum level param");
        assert_eq!(level.display, "+0.0 dB");
        assert_eq!(
            drums.format_param_value(level.id, -6.0).as_deref(),
            Some("-6.0 dB")
        );

        let mut rack = ClapPluginRack::new(256);
        rack.swap_node(1, ClapPluginRole::Instrument, Some(drums_node))
            .unwrap();
        rack.swap_node(1, ClapPluginRole::Effect(0), Some(comp_node))
            .unwrap();
        let mut out_l = [0.0_f32; 256];
        let mut out_r = [0.0_f32; 256];
        let mut peak = 0.0_f32;
        assert_no_alloc(|| {
            rack.queue_note_on(1, 10, 36, 127, Some(1));
            for _ in 0..8 {
                out_l.fill(0.0);
                out_r.fill(0.0);
                rack.process_instrument_add(1, &mut out_l, &mut out_r, 256, None);
                rack.process_effect_in_place(1, &mut out_l, &mut out_r, 256, None);
                peak = out_l.iter().chain(&out_r).fold(peak, |m, s| m.max(s.abs()));
            }
        });
        assert!(
            peak > 0.05 && peak <= 1.0,
            "kick through compressor peaked at {peak}"
        );

        // Saved state survives a reload with the same values.
        let (inst, fx) = rack.take_track(1);
        let state = drums.save_state().unwrap();
        drums.deactivate_node(inst.unwrap());
        comp.deactivate_node(fx.into_iter().flatten().next().unwrap());
        let (mut reloaded, node) = load(
            "org.overdaw.drums",
            ClapPluginRole::Instrument,
            Some(&state),
        );
        assert_eq!(reloaded.save_state().unwrap(), state);
        reloaded.deactivate_node(node);

        let missing = LoadedClapPlugin::load_from_path(
            Path::new(BUILTIN_BUNDLE_PATH),
            "org.overdaw.nope",
            "",
            ClapPluginRole::Effect(0),
            48_000,
            256,
            None,
        );
        assert!(missing.is_err());
    }

    #[test]
    fn sampler_full_state_loads_sample_and_honours_start() {
        // Regression test (audit P0-1 / test #1): a full ODP1+ODX1 blob
        // live-loaded into an already-mounted sampler must request a
        // restart, and after reactivation the loaded PCM must sound from
        // the Start parameter (0.5), not from frame 0.
        let frames = 48_000usize;
        let left: Vec<f32> = (0..frames)
            .map(|i| if i < frames / 2 { 0.0 } else { 0.8 })
            .collect();
        let right = left.clone();
        let existing = daw_plugins::preset_state("org.overdaw.sampler", &[(2, 0.5), (3, 1.0)])
            .expect("sampler preset state");
        let blob = pack_full_state(&existing, 48_000, &left, &right);

        let (mut loaded, node) = LoadedClapPlugin::load_from_path(
            Path::new(BUILTIN_BUNDLE_PATH),
            "org.overdaw.sampler",
            "",
            ClapPluginRole::Instrument,
            48_000,
            512,
            None,
        )
        .unwrap();
        let mut rack = ClapPluginRack::new(512);
        rack.swap_node(1, ClapPluginRole::Instrument, Some(node))
            .unwrap();

        loaded.load_state(&blob).unwrap();
        loaded.poll_main_thread();
        assert!(
            loaded.take_restart_requested(),
            "an extra-state change must request reactivation"
        );
        let (retired, _) = rack.take_track(1);
        loaded.deactivate_node(retired.expect("mounted sampler node"));
        let node = loaded.reactivate(48_000, 512).unwrap();
        rack.swap_node(1, ClapPluginRole::Instrument, Some(node))
            .unwrap();

        rack.queue_note_on(1, 0, 60, 127, Some(1));
        let mut out_l = [0.0_f32; 512];
        let mut out_r = [0.0_f32; 512];
        rack.process_instrument_add(1, &mut out_l, &mut out_r, 512, None);
        // Start=0.5 lands in the loud half immediately: after the 5 ms
        // attack the settled constant PCM sits near +0.8 (the fallback
        // bass would oscillate through zero instead).
        assert!(
            out_l[256..].iter().all(|s| *s > 0.2),
            "loaded sample should sound from Start=0.5 in the first block"
        );
        assert!(out_r[256..].iter().all(|s| *s > 0.2));

        let (retired, _) = rack.take_track(1);
        if let Some(node) = retired {
            loaded.deactivate_node(node);
        }
    }

    #[test]
    fn state_snapshots_only_happen_after_a_change() {
        let (mut comp, node) = LoadedClapPlugin::load_from_path(
            Path::new(BUILTIN_BUNDLE_PATH),
            "org.overdaw.compressor",
            "",
            ClapPluginRole::Effect(0),
            48_000,
            256,
            None,
        )
        .unwrap();
        let mut rack = ClapPluginRack::new(256);
        rack.swap_node(1, ClapPluginRole::Effect(0), Some(node))
            .unwrap();
        let mut l = [0.0_f32; 256];
        let mut r = [0.0_f32; 256];
        rack.process_effect_in_place(1, &mut l, &mut r, 256, None);
        // Idle: nothing to snapshot, repeatedly.
        assert!(comp.save_state_if_dirty().is_none());
        assert!(comp.save_state_if_dirty().is_none());

        // A host parameter change applied by the audio thread dirties the state once.
        let before = comp.save_state().unwrap();
        let param = comp.list_params()[0].clone();
        rack.queue_param_value(1, ClapPluginRole::Effect(0), param.id, param.min_value);
        rack.process_effect_in_place(1, &mut l, &mut r, 256, None);
        let after = comp
            .save_state_if_dirty()
            .expect("applied param change marks the state dirty")
            .unwrap();
        assert_ne!(before, after);
        assert!(
            comp.save_state_if_dirty().is_none(),
            "flag clears on snapshot"
        );

        // The flag is sticky across polls until a snapshot consumes it.
        rack.queue_param_value(1, ClapPluginRole::Effect(0), param.id, param.max_value);
        rack.process_effect_in_place(1, &mut l, &mut r, 256, None);
        assert!(comp.poll_dirty());
        assert!(comp.poll_dirty());
        assert!(comp.save_state_if_dirty().is_some());

        let (_, fx) = rack.take_track(1);
        comp.deactivate_node(fx.into_iter().flatten().next().unwrap());
    }

    #[test]
    fn drum_pad_mix_edits_apply_live_without_restart() {
        let rate = 48_000;
        let pcm: Vec<f32> = (0..24_000)
            .map(|i| ((i as f32) * 0.05).sin() * 0.5)
            .collect();
        let meta = DrumPadMeta {
            one_shot: true,
            ..Default::default()
        };
        let state = update_pad_in_state(&[], 0, &meta, Some((rate, &pcm, &pcm)));
        let (mut rack_plugin, node) = LoadedClapPlugin::load_from_path(
            Path::new(BUILTIN_BUNDLE_PATH),
            daw_plugins::DRUM_RACK_ID,
            "",
            ClapPluginRole::Instrument,
            rate,
            256,
            Some(&state),
        )
        .unwrap();
        let mut rack = ClapPluginRack::new(256);
        rack.swap_node(1, ClapPluginRole::Instrument, Some(node))
            .unwrap();
        let mut l = [0.0_f32; 256];
        let mut r = [0.0_f32; 256];
        let mut block_peak = |rack: &mut ClapPluginRack| {
            l.fill(0.0);
            r.fill(0.0);
            rack.process_instrument_add(1, &mut l, &mut r, 256, None);
            l.iter().fold(0.0_f32, |m, s| m.max(s.abs()))
        };
        rack.queue_note_on(1, 0, daw_plugins::RACK_BASE_KEY, 127, Some(1));
        let loud = block_peak(&mut rack);
        assert!(loud > 0.05, "pad sounds ({loud})");

        // A gain-only edit reloads state without restarting the plug-in.
        let quieter = DrumPadMeta {
            gain_db: -12.0,
            ..parse_pad_metas(&state)[0].clone()
        };
        let edited = update_pad_in_state(&state, 0, &quieter, None);
        assert!(
            !rack_plugin.take_restart_requested(),
            "no restart pending after load"
        );
        rack_plugin.load_state(&edited).unwrap();
        assert!(
            !rack_plugin.take_restart_requested(),
            "no restart for a mix edit"
        );
        let after = block_peak(&mut rack);
        assert!(after > 0.0, "the sounding voice survives the edit");
        assert!(
            after < loud * 0.5,
            "new gain applies live ({after} vs {loud})"
        );

        // Replacing PCM still needs re-activation.
        let other: Vec<f32> = pcm.iter().map(|s| -s).collect();
        let replaced = update_pad_in_state(&edited, 0, &quieter, Some((rate, &other, &other)));
        rack_plugin.load_state(&replaced).unwrap();
        assert!(rack_plugin.take_restart_requested());

        let (inst, _) = rack.take_track(1);
        rack_plugin.deactivate_node(inst.unwrap());
    }

    #[test]
    fn loop_repeats_and_chord_voices_get_distinct_clap_note_ids() {
        let (mut drums, mut node) = LoadedClapPlugin::load_from_path(
            Path::new(BUILTIN_BUNDLE_PATH),
            "org.overdaw.drums",
            "",
            ClapPluginRole::Instrument,
            48_000,
            256,
            None,
        )
        .unwrap();
        assert!(node.supports_clap_notes);
        let base = 7_u64;
        // IDs that the old `id & 0x3FFF_FFFF` truncation collapsed onto `base`.
        let ids = [
            base,
            base | (1 << 44) | (1 << 63),
            base ^ (1 << 60),
            daw_core::derive_note_id(base, daw_core::NoteSalt::LoopIteration(1)),
            daw_core::derive_note_id(base, daw_core::NoteSalt::ChordInterval(1)),
        ];
        for id in ids {
            node.queue_note_on(0, 36, 100, Some(id));
        }
        let clap_ids = |node: &ClapAudioNode, want_on: bool| -> Vec<i32> {
            node.input_events
                .iter()
                .filter_map(|e| {
                    if want_on {
                        e.as_event::<NoteOnEvent>().map(|n| n.as_raw().note_id)
                    } else {
                        e.as_event::<NoteOffEvent>().map(|n| n.as_raw().note_id)
                    }
                })
                .collect()
        };
        let on = clap_ids(&node, true);
        assert_eq!(on.len(), ids.len());
        let unique: HashSet<i32> = on.iter().copied().collect();
        assert_eq!(
            unique.len(),
            ids.len(),
            "every voice has its own CLAP ID: {on:?}"
        );
        assert!(on.iter().all(|&id| id >= 0));

        node.input_events.clear();
        // Release in reverse: each off targets exactly its own on.
        for id in ids.iter().rev() {
            node.queue_note_off(0, 36, Some(*id));
        }
        let mut off = clap_ids(&node, false);
        off.reverse();
        assert_eq!(off, on);
        // An off for a note that never started sends nothing.
        node.input_events.clear();
        node.queue_note_off(0, 36, Some(999));
        assert!(clap_ids(&node, false).is_empty());
        drums.deactivate_node(node);
    }

    #[test]
    fn saturated_event_buffer_keeps_notes_and_reports_dropped_params() {
        let (mut drums, mut node) = LoadedClapPlugin::load_from_path(
            Path::new(BUILTIN_BUNDLE_PATH),
            "org.overdaw.drums",
            "",
            ClapPluginRole::Instrument,
            48_000,
            256,
            None,
        )
        .unwrap();
        let param = drums.list_params()[0].id;
        let mut queued = 0;
        let mut dropped = 0;
        for i in 0..2_000 {
            if node.queue_automation_value(param, f64::from(i % 7) * 0.1) {
                queued += 1;
            } else {
                dropped += 1;
            }
        }
        assert!(queued > 0 && dropped > 0, "params saturate their share");
        let count = |node: &ClapAudioNode, on: bool| {
            node.input_events
                .iter()
                .filter(|e| {
                    if on {
                        e.as_event::<NoteOnEvent>().is_some()
                    } else {
                        e.as_event::<NoteOffEvent>().is_some()
                    }
                })
                .count()
        };
        // A chord still gets through a block saturated by automation...
        for (i, pitch) in [36_u8, 40, 43, 47].iter().enumerate() {
            node.queue_note_on(0, *pitch, 100, Some(i as u64 + 1));
        }
        assert_eq!(count(&node, true), 4);
        // ...and so do all of its releases, without wiping queued events.
        for (i, pitch) in [36_u8, 40, 43, 47].iter().enumerate() {
            node.queue_note_off(10, *pitch, Some(i as u64 + 1));
        }
        assert_eq!(count(&node, true), 4, "note-ons survive");
        assert_eq!(count(&node, false), 4);
        assert!(node.input_events.len() as usize > queued, "params kept");
        drums.deactivate_node(node);
    }

    #[test]
    fn plugins_saved_on_another_machine_relink_by_plugin_id() {
        let dir = std::env::temp_dir().join(format!("overdaw_relink_{}", std::process::id()));
        let local_bundle = dir.join("Fancy.clap");
        let mut project = daw_core::Project::demo_4bar();
        let track = project.tracks[0].id;
        let foreign = daw_core::ClapPluginConfig {
            bundle_path: "/Library/Audio/Plug-Ins/CLAP/Fancy.clap".to_owned(),
            plugin_id: "com.example.fancy".to_owned(),
            state_blob: vec![1, 2, 3].into(),
            ..Default::default()
        };
        let unknown = daw_core::ClapPluginConfig {
            bundle_path: "C:/Elsewhere/Gone.clap".to_owned(),
            plugin_id: "com.example.gone".to_owned(),
            ..Default::default()
        };
        let builtin = daw_core::ClapPluginConfig {
            bundle_path: BUILTIN_BUNDLE_PATH.to_owned(),
            plugin_id: "org.overdaw.eq".to_owned(),
            ..Default::default()
        };
        project.track_mut(track).unwrap().clap_effects =
            vec![foreign, unknown.clone(), builtin.clone()];
        project.master_effects = vec![daw_core::ClapPluginConfig {
            bundle_path: "/usr/lib/clap/Fancy.clap".to_owned(),
            plugin_id: "com.example.fancy".to_owned(),
            ..Default::default()
        }];
        let discovered = vec![DiscoveredClapPlugin {
            path: local_bundle.clone(),
            id: "com.example.fancy".to_owned(),
            name: "Fancy".to_owned(),
            vendor: None,
            version: None,
            description: None,
            features: Vec::new(),
            is_instrument: false,
            is_effect: true,
            has_sidechain: false,
        }];
        assert_eq!(relink_missing_plugins(&mut project, &discovered), 2);
        let effects = &project.track(track).unwrap().clap_effects;
        assert_eq!(effects[0].bundle_path, local_bundle.display().to_string());
        assert_eq!(&*effects[0].state_blob, &[1, 2, 3], "state untouched");
        assert_eq!(effects[1], unknown, "no local match keeps the saved path");
        assert_eq!(effects[2], builtin);
        assert_eq!(
            project.master_effects[0].bundle_path,
            local_bundle.display().to_string()
        );
        assert_eq!(relink_missing_plugins(&mut project, &[]), 0);
    }

    #[test]
    fn instrument_events_use_the_track_midi_channel() {
        let (mut drums, mut node) = LoadedClapPlugin::load_from_path(
            Path::new(BUILTIN_BUNDLE_PATH),
            "org.overdaw.drums",
            "",
            ClapPluginRole::Instrument,
            48_000,
            256,
            None,
        )
        .unwrap();
        node.set_midi_channel(5);
        node.queue_note_on(0, 36, 100, Some(1));
        node.queue_note_off(10, 36, Some(1));
        let channels: Vec<i16> = node
            .input_events
            .iter()
            .filter_map(|e| {
                e.as_event::<NoteOnEvent>()
                    .map(|n| n.as_raw().channel)
                    .or_else(|| e.as_event::<NoteOffEvent>().map(|n| n.as_raw().channel))
            })
            .collect();
        assert_eq!(channels, vec![5, 5]);
        node.set_midi_channel(200);
        node.input_events.clear();
        node.queue_note_on(0, 36, 100, None);
        let channel = node
            .input_events
            .iter()
            .find_map(|e| e.as_event::<NoteOnEvent>().map(|n| n.as_raw().channel));
        assert_eq!(channel, Some(15), "clamped to 0..=15");
        drums.deactivate_node(node);
    }

    #[test]
    fn changing_the_midi_channel_releases_held_notes() {
        let (mut drums, mut node) = LoadedClapPlugin::load_from_path(
            Path::new(BUILTIN_BUNDLE_PATH),
            "org.overdaw.drums",
            "",
            ClapPluginRole::Instrument,
            48_000,
            256,
            None,
        )
        .unwrap();
        node.set_midi_channel(5);
        node.queue_note_on(0, 36, 100, Some(1));
        assert!(node.held_seq_notes.iter().any(Option::is_some));
        node.input_events.clear();
        node.set_midi_channel(6);
        assert!(
            node.held_seq_notes.iter().all(Option::is_none),
            "held voices are released when the channel changes"
        );
        assert!(
            !node.input_events.is_empty(),
            "a choke / all-notes-off is queued on the old channel"
        );
        drums.deactivate_node(node);
    }

    #[test]
    fn master_effect_sidechain_marks_its_source_as_tapped() {
        let mut rack = ClapPluginRack::new(256);
        rack.set_sidechain_source(daw_core::MASTER_BUS_ID, 0, 42);
        assert!(
            rack.is_sidechain_source(42),
            "the dedicated master slot must participate in sidechain source detection"
        );
        assert!(!rack.is_sidechain_source(41));
        assert!(rack.is_master_sidechain_source(42));
        assert!(!rack.is_master_sidechain_source(41));
    }

    #[test]
    fn refused_note_off_is_not_emitted_on_midi_dialect_plugins() {
        // Regression test: when the 129th sequenced note-on is refused
        // (held-note table full), its note-off must not emit a MIDI
        // note-off either — that would cut an earlier held voice on the
        // same pitch. The CLAP branch already skipped it via `clap_id`.
        let (synth_entry, _) = load_test_entries();
        let (_loaded, mut node) = LoadedClapPlugin::load_from_entry(
            &synth_entry,
            "/virtual/synth.clap",
            "org.overdaw.test.synth",
            "Synth",
            ClapPluginRole::Instrument,
            48_000,
            256,
            None,
        )
        .unwrap();
        node.supports_clap_notes = false;
        node.supports_midi_notes = true;
        for id in 0..MAX_HELD_SEQ_NOTES as u64 {
            node.queue_note_on(0, 60, 100, Some(id));
        }
        assert!(node.held_seq_notes.iter().all(Option::is_some));
        node.input_events.clear();
        let refused = MAX_HELD_SEQ_NOTES as u64;
        node.queue_note_on(0, 60, 100, Some(refused));
        assert!(
            node.input_events.is_empty(),
            "refused note-on emits nothing"
        );
        node.queue_note_off(0, 60, Some(refused));
        assert!(
            node.input_events.is_empty(),
            "refused note-off must not cut a held voice on a MIDI-dialect plug-in"
        );
        // A matched note-off still emits its MIDI note-off.
        node.queue_note_off(0, 60, Some(0));
        assert_eq!(node.input_events.len(), 1, "matched note-off is emitted");
    }

    #[test]
    fn held_note_table_overflow_refuses_the_note_on_instead_of_leaking() {
        let (synth_entry, _) = load_test_entries();
        let (_loaded, mut node) = LoadedClapPlugin::load_from_entry(
            &synth_entry,
            "/virtual/synth.clap",
            "org.overdaw.test.synth",
            "",
            ClapPluginRole::Instrument,
            48_000,
            256,
            None,
        )
        .unwrap();
        node.input_events.clear();
        for id in 0..MAX_HELD_SEQ_NOTES as u64 {
            node.queue_note_on(0, 60, 100, Some(id));
        }
        assert!(node.held_seq_notes.iter().all(Option::is_some));
        let queued = node.input_events.len();
        node.queue_note_on(0, 60, 100, Some(MAX_HELD_SEQ_NOTES as u64));
        assert_eq!(
            node.input_events.len(),
            queued,
            "an unmatched note-on must not be emitted when the table is full"
        );
        node.queue_note_off(0, 60, Some(MAX_HELD_SEQ_NOTES as u64));
        assert!(
            node.held_seq_notes.iter().all(Option::is_some),
            "the refused note-off must not steal a held voice"
        );
    }
}
````

### FILE `crates/daw-engine/src/plugin_isolation.rs` (922 lines, 29.2 KB)

````rust
//! In-process test transport for plug-in isolation. Each fixed-size quantum
//! is captured, processed asynchronously, then played at a fixed sample
//! deadline. The audio client never waits for the host.
//!
//! The two SPSC rings transfer ownership of preallocated blocks: client
//! capture -> request ring -> host -> result ring -> client. The rings
//! publish their cursors with Release and observe the peer with Acquire.
//! Only the current owner can borrow a block's payload. Late results follow
//! the same ownership path and are recycled without being played. A panic
//! drops the host-owned block on the host thread, and the client never
//! claims a block that hasn't been returned. No shared payload references
//! or custom unsafe code are needed for this in-process implementation.

use rtrb::{Consumer, Producer, RingBuffer};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub const MAX_EVENTS: usize = 64;
const RELEASE_RESERVE: usize = 16;
const BLOCKS: usize = 3;
const DELAY_QUANTA: u64 = 2;
pub const STALL_AFTER_MISSES: u32 = 3;

/// An event relative to the start of the supplied audio slice.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct IsolationEvent {
    pub sample_offset: u32,
    pub kind: u32,
    pub a: i32,
    pub b: i32,
    pub value: f32,
}

pub const EVENT_NOTE_ON: u32 = 1;
pub const EVENT_NOTE_OFF: u32 = 2;
pub const EVENT_PARAM: u32 = 3;
pub const EVENT_PITCH_BEND: u32 = 4;
pub const EVENT_CHOKE: u32 = 5;
/// Release all voices across every supported note port and channel.
pub const EVENT_RESET: u32 = 6;
/// MIDI control change (`a` = CC number, `b` = value).
pub const EVENT_CC: u32 = 7;
/// Non-destructive parameter modulation (`a` = param id, `value` = amount).
pub const EVENT_PARAM_MOD: u32 = 8;

pub(crate) struct Events {
    items: [IsolationEvent; MAX_EVENTS],
    len: usize,
    ordinary: usize,
    reset_only: bool,
    synthetic_reset: bool,
}

impl Events {
    pub(crate) fn new() -> Self {
        Self {
            items: [IsolationEvent::default(); MAX_EVENTS],
            len: 0,
            ordinary: 0,
            reset_only: false,
            synthetic_reset: false,
        }
    }

    /// Return the number of input events discarded by this insertion.
    pub(crate) fn push(&mut self, event: IsolationEvent) -> u64 {
        let release = Self::is_release(event.kind);
        if self.reset_only || (!release && self.ordinary == MAX_EVENTS - RELEASE_RESERVE) {
            return 1;
        }
        let mut discarded = 0;
        if self.len == MAX_EVENTS {
            if !release {
                return 1;
            }
            if let Some(index) = self
                .items
                .iter()
                .rposition(|event| !Self::is_release(event.kind))
            {
                self.items.copy_within(index + 1..self.len, index);
                self.len -= 1;
                self.ordinary -= 1;
                discarded = 1;
            } else {
                // Replace an unrepresentable release burst with a global reset.
                let discarded = self.user_count() + 1;
                self.set_reset();
                self.reset_only = true;
                return discarded;
            }
        }
        let mut index = self.len;
        while index > 0 && self.items[index - 1].sample_offset > event.sample_offset {
            self.items[index] = self.items[index - 1];
            index -= 1;
        }
        self.items[index] = event;
        self.len += 1;
        self.ordinary += usize::from(!release);
        discarded
    }

    fn is_release(kind: u32) -> bool {
        matches!(kind, EVENT_NOTE_OFF | EVENT_CHOKE | EVENT_RESET)
    }

    fn user_count(&self) -> u64 {
        (self.len - usize::from(self.synthetic_reset)) as u64
    }

    fn set_reset(&mut self) {
        self.clear();
        self.items[0] = IsolationEvent {
            kind: EVENT_RESET,
            ..IsolationEvent::default()
        };
        self.len = 1;
        self.synthetic_reset = true;
    }

    pub(crate) fn as_slice(&self) -> &[IsolationEvent] {
        &self.items[..self.len]
    }

    pub(crate) fn clear(&mut self) {
        self.len = 0;
        self.ordinary = 0;
        self.reset_only = false;
        self.synthetic_reset = false;
    }
}

type Stereo = [Box<[f32]>; 2];

fn stereo(frames: usize) -> Stereo {
    std::array::from_fn(|_| vec![0.0; frames].into_boxed_slice())
}

struct Block {
    sequence: u64,
    input: Stereo,
    sidechain: Stereo,
    output: Stereo,
    events: Events,
}

impl Block {
    fn new(quantum: usize) -> Self {
        Self {
            sequence: 0,
            input: stereo(quantum),
            sidechain: stereo(quantum),
            output: stereo(quantum),
            events: Events::new(),
        }
    }
}

struct Shared {
    stop: AtomicBool,
    alive: AtomicBool,
    host_blocks: AtomicU64,
}

struct HostExit<'a> {
    alive: &'a AtomicBool,
    // Disconnects after publishing 'alive = false', including on unwind.
    _finished: mpsc::Sender<()>,
}

impl Drop for HostExit<'_> {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
    }
}

/// The processing side of a prototype node. Runs on the host thread.
pub trait HostProcessor: Send + 'static {
    fn process(
        &mut self,
        input_l: &[f32],
        input_r: &[f32],
        output_l: &mut [f32],
        output_r: &mut [f32],
        events: &[IsolationEvent],
    );

    /// Sidechain-aware variant; the default ignores the sidechain input
    /// (silence-filled when the client supplied none).
    #[allow(clippy::too_many_arguments)]
    fn process_sc(
        &mut self,
        input_l: &[f32],
        input_r: &[f32],
        _sidechain_l: &[f32],
        _sidechain_r: &[f32],
        output_l: &mut [f32],
        output_r: &mut [f32],
        events: &[IsolationEvent],
    ) {
        self.process(input_l, input_r, output_l, output_r, events);
    }
}

pub struct IsolatedClient {
    shared: Arc<Shared>,
    host: JoinHandle<()>,
    finished: mpsc::Receiver<()>,
    requests: Producer<Block>,
    results: Consumer<Block>,
    available: Vec<Block>,
    capture: Block,
    playback: Option<Block>,
    position: usize,
    sequence: u64,
    quantum: usize,
    primed: bool,
    reset_pending: bool,
    consecutive_misses: u32,
    missed_outputs: u64,
    rejected_inputs: u64,
    dropped_events: u64,
    #[cfg(test)]
    progress: mpsc::Receiver<()>,
}

pub fn spawn_in_process_host<P: HostProcessor>(
    processor: P,
    _sample_rate: u32,
    quantum: usize,
) -> std::io::Result<IsolatedClient> {
    let quantum = quantum.clamp(1, crate::MAX_BLOCK_FRAMES);
    let (requests, incoming) = RingBuffer::new(BLOCKS);
    let (outgoing, results) = RingBuffer::new(BLOCKS);
    let (finished_tx, finished) = mpsc::channel();
    #[cfg(test)]
    let (progress_tx, progress) = mpsc::sync_channel(1);
    let shared = Arc::new(Shared {
        stop: AtomicBool::new(false),
        alive: AtomicBool::new(true),
        host_blocks: AtomicU64::new(0),
    });
    let host_shared = Arc::clone(&shared);
    let host = thread::Builder::new()
        .name("plugin-isolation-host".to_owned())
        .spawn(move || {
            let _exit = HostExit {
                alive: &host_shared.alive,
                _finished: finished_tx,
            };
            run_host(
                &host_shared,
                processor,
                incoming,
                outgoing,
                #[cfg(test)]
                progress_tx,
            );
        })?;
    let mut available = Vec::with_capacity(BLOCKS);
    available.extend((1..BLOCKS).map(|_| Block::new(quantum)));
    Ok(IsolatedClient {
        shared,
        host,
        finished,
        requests,
        results,
        available,
        capture: Block::new(quantum),
        playback: None,
        position: 0,
        sequence: 0,
        quantum,
        primed: false,
        reset_pending: false,
        consecutive_misses: 0,
        missed_outputs: 0,
        rejected_inputs: 0,
        dropped_events: 0,
        #[cfg(test)]
        progress,
    })
}

impl IsolatedClient {
    /// Feeds contiguous audio samples, regardless of how the caller divides
    /// them into blocks. Returns true when every frame came from the host.
    /// A result must be ready at the first sample of its playback quantum.
    /// A missed quantum stays silent for its entire duration.
    ///
    /// Supply events in nondecreasing offset order (including ties), all
    /// within the audio slice. The queue keeps equal-offset events in order.
    pub fn process(
        &mut self,
        input_l: &[f32],
        input_r: &[f32],
        output_l: &mut [f32],
        output_r: &mut [f32],
        events: &[IsolationEvent],
    ) -> bool {
        self.process_sc(input_l, input_r, None, output_l, output_r, events)
    }

    /// Like [`Self::process`], additionally carrying a stereo sidechain
    /// input (silence when `None`).
    pub fn process_sc(
        &mut self,
        input_l: &[f32],
        input_r: &[f32],
        sidechain: Option<(&[f32], &[f32])>,
        output_l: &mut [f32],
        output_r: &mut [f32],
        events: &[IsolationEvent],
    ) -> bool {
        let frames = input_l.len();
        assert_eq!(input_r.len(), frames);
        assert_eq!(output_l.len(), frames);
        assert_eq!(output_r.len(), frames);
        if let Some((sc_l, sc_r)) = sidechain {
            assert_eq!(sc_l.len(), frames);
            assert_eq!(sc_r.len(), frames);
        }

        let mut start = 0;
        let mut next_event = 0;
        let mut ready = true;
        while start < frames {
            if self.position == 0 {
                self.begin_quantum();
            }
            let count = (frames - start).min(self.quantum - self.position);
            let end = start + count;
            let plane = self.position..self.position + count;
            self.capture.input[0][plane.clone()].copy_from_slice(&input_l[start..end]);
            self.capture.input[1][plane.clone()].copy_from_slice(&input_r[start..end]);
            match sidechain {
                Some((sc_l, sc_r)) => {
                    self.capture.sidechain[0][plane.clone()].copy_from_slice(&sc_l[start..end]);
                    self.capture.sidechain[1][plane.clone()].copy_from_slice(&sc_r[start..end]);
                }
                None => {
                    self.capture.sidechain[0][plane.clone()].fill(0.0);
                    self.capture.sidechain[1][plane.clone()].fill(0.0);
                }
            }
            while let Some(event) = events.get(next_event).copied() {
                let offset = event.sample_offset as usize;
                if offset >= end {
                    break;
                }
                next_event += 1;
                if offset < start {
                    self.dropped_events += 1;
                    self.reset_pending = true;
                    continue;
                }
                self.dropped_events += self.capture.events.push(IsolationEvent {
                    sample_offset: (self.position + offset - start) as u32,
                    ..event
                });
            }
            if let Some(block) = &self.playback {
                output_l[start..end].copy_from_slice(&block.output[0][plane.clone()]);
                output_r[start..end].copy_from_slice(&block.output[1][plane]);
            } else {
                output_l[start..end].fill(0.0);
                output_r[start..end].fill(0.0);
                ready = false;
            }

            start = end;
            self.position += count;
            if self.position == self.quantum {
                self.submit_quantum();
            }
        }
        if next_event < events.len() {
            self.dropped_events += (events.len() - next_event) as u64;
            self.reset_pending = true;
        }
        ready
    }

    fn begin_quantum(&mut self) {
        if self.reset_pending {
            self.capture.events.set_reset();
            self.reset_pending = false;
        }
        if !self.primed {
            return;
        }
        let expected = self.sequence.wrapping_sub(DELAY_QUANTA);
        // FIFO preserves processing order. A result newer than the deadline
        // stays in the ring for its own playback quantum.
        while let Ok(block) = self.results.peek() {
            let distance = block.sequence.wrapping_sub(expected) as i64;
            if distance > 0 {
                break;
            }
            let block = self.results.pop().expect("peeked result");
            if distance == 0 {
                self.playback = Some(block);
                break;
            }
            self.available.push(block);
        }
        if self.playback.is_some() {
            self.consecutive_misses = 0;
        } else {
            self.missed_outputs += 1;
            self.consecutive_misses = self.consecutive_misses.saturating_add(1);
        }
    }

    fn submit_quantum(&mut self) {
        self.capture.sequence = self.sequence;
        self.sequence = self.sequence.wrapping_add(1);
        self.primed |= self.sequence >= DELAY_QUANTA;
        self.position = 0;
        if let Some(block) = self.playback.take() {
            self.available.push(block);
        }
        if self.host_alive()
            && let Some(replacement) = self.available.pop()
        {
            let block = std::mem::replace(&mut self.capture, replacement);
            // There are only BLOCKS blocks in circulation, and capture
            // still owns one, so this ring cannot be full.
            self.requests.push(block).expect("request capacity");
            // The single park token survives a wake before the host parks.
            // The host drains all available requests before parking again.
            self.host.thread().unpark();
        } else {
            self.rejected_inputs += 1;
            self.dropped_events += self.capture.events.user_count();
            self.reset_pending = true;
        }
        self.capture.events.clear();
    }

    /// Additional latency for PDC in samples. Two quanta leave one full
    /// quantum of host scheduling time after capture, including when
    /// variable callback slices span quantum boundaries.
    #[must_use]
    pub fn latency_frames(&self) -> u32 {
        self.quantum as u32 * DELAY_QUANTA as u32
    }

    /// Actual output deadlines missed, excluding the initial priming.
    #[must_use]
    pub fn overruns(&self) -> u64 {
        self.missed_outputs
    }

    /// Input quanta that couldn't be submitted. Their output misses are
    /// counted separately, when they reach the playback deadline.
    #[must_use]
    pub fn rejected_inputs(&self) -> u64 {
        self.rejected_inputs
    }

    #[must_use]
    pub fn dropped_events(&self) -> u64 {
        self.dropped_events
    }

    #[must_use]
    pub fn stalled(&self) -> bool {
        self.consecutive_misses >= STALL_AFTER_MISSES
    }

    #[must_use]
    pub fn host_alive(&self) -> bool {
        self.shared.alive.load(Ordering::Acquire)
    }

    #[must_use]
    pub fn host_blocks(&self) -> u64 {
        self.shared.host_blocks.load(Ordering::Acquire)
    }

    fn request_stop(&self) {
        self.shared.stop.store(true, Ordering::Release);
        self.host.thread().unpark();
    }

    /// Off the audio thread, request shutdown and wait up to the deadline.
    /// A stuck Rust thread cannot be killed safely and remains detached.
    #[must_use]
    pub fn stop_and_wait(self, timeout: Duration) -> bool {
        self.request_stop();
        self.wait_for_host_exit(timeout)
    }

    fn wait_for_host_exit(&self, timeout: Duration) -> bool {
        matches!(
            self.finished.recv_timeout(timeout),
            Err(mpsc::RecvTimeoutError::Disconnected)
        )
    }
}

impl Drop for IsolatedClient {
    fn drop(&mut self) {
        self.request_stop();
    }
}

fn run_host<P: HostProcessor>(
    shared: &Shared,
    mut processor: P,
    mut requests: Consumer<Block>,
    mut results: Producer<Block>,
    #[cfg(test)] progress: mpsc::SyncSender<()>,
) {
    while !shared.stop.load(Ordering::Acquire) {
        let Ok(mut block) = requests.pop() else {
            thread::park();
            continue;
        };
        let [left, right] = &mut block.output;
        left.fill(0.0);
        right.fill(0.0);
        processor.process_sc(
            &block.input[0],
            &block.input[1],
            &block.sidechain[0],
            &block.sidechain[1],
            left,
            right,
            &block.events.items[..block.events.len],
        );
        results.push(block).expect("result capacity");
        shared.host_blocks.fetch_add(1, Ordering::Release);
        #[cfg(test)]
        let _ = progress.try_send(());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daw_plugins::{Chorus, Kernel};
    use std::time::Instant;

    const RATE: u32 = 48_000;
    const QUANTUM: usize = 256;
    const DEADLINE: Duration = Duration::from_secs(10);

    struct PassThrough;

    impl HostProcessor for PassThrough {
        fn process(
            &mut self,
            input_l: &[f32],
            input_r: &[f32],
            output_l: &mut [f32],
            output_r: &mut [f32],
            _: &[IsolationEvent],
        ) {
            output_l.copy_from_slice(input_l);
            output_r.copy_from_slice(input_r);
        }
    }

    struct ChorusHost {
        kernel: Chorus,
        params: Vec<f32>,
    }

    impl ChorusHost {
        fn new() -> Self {
            Self {
                kernel: Chorus::new(RATE as f32, QUANTUM),
                params: Chorus::INFO
                    .params
                    .iter()
                    .map(|param| param.default as f32)
                    .collect(),
            }
        }
    }

    impl HostProcessor for ChorusHost {
        fn process(
            &mut self,
            input_l: &[f32],
            input_r: &[f32],
            output_l: &mut [f32],
            output_r: &mut [f32],
            events: &[IsolationEvent],
        ) {
            PassThrough.process(input_l, input_r, output_l, output_r, events);
            self.kernel.render(&self.params, output_l, output_r);
        }
    }

    fn wait_for_host(client: &IsolatedClient, blocks: u64) {
        let end = Instant::now() + DEADLINE;
        while client.host_blocks() < blocks {
            client
                .progress
                .recv_timeout(end.saturating_duration_since(Instant::now()))
                .expect("host did not publish the expected output");
        }
    }

    fn process_quantum(client: &mut IsolatedClient, events: &[IsolationEvent]) -> [f32; QUANTUM] {
        let mut left = [1.0; QUANTUM];
        let mut right = [1.0; QUANTUM];
        assert_no_alloc::assert_no_alloc(|| {
            client.process(
                &[0.25; QUANTUM],
                &[0.5; QUANTUM],
                &mut left,
                &mut right,
                events,
            )
        });
        left
    }

    #[test]
    fn pipelined_transport_is_bit_identical_at_fixed_latency_with_variable_blocks() {
        let mut client = spawn_in_process_host(ChorusHost::new(), RATE, QUANTUM).unwrap();
        let latency = client.latency_frames() as usize;
        assert_eq!(latency, 2 * QUANTUM);
        let mut seed = 0x1234_5678_u32;
        let input: Vec<f32> = (0..QUANTUM * 32)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 8) as f32 / (1 << 24) as f32 * 0.5 - 0.25
            })
            .collect();
        let right_input: Vec<_> = input.iter().map(|s| -*s).collect();
        let mut direct = ChorusHost::new();
        let mut expected_l = vec![0.0; latency + input.len()];
        let mut expected_r = expected_l.clone();
        for start in (0..input.len()).step_by(QUANTUM) {
            let end = start + QUANTUM;
            direct.process(
                &input[start..end],
                &right_input[start..end],
                &mut expected_l[latency + start..latency + end],
                &mut expected_r[latency + start..latency + end],
                &[],
            );
        }

        let mut left = [0.0; QUANTUM];
        let mut right = [0.0; QUANTUM];
        let mut start = 0;
        for size in [32, 64, 128, 256, 19, 117, 3, 201].into_iter().cycle() {
            let end = (start + size).min(input.len());
            let frames = end - start;
            assert_no_alloc::assert_no_alloc(|| {
                client.process(
                    &input[start..end],
                    &right_input[start..end],
                    &mut left[..frames],
                    &mut right[..frames],
                    &[],
                );
            });
            assert_eq!(left[..frames], expected_l[start..end]);
            assert_eq!(right[..frames], expected_r[start..end]);
            wait_for_host(&client, (end / QUANTUM) as u64);
            assert_eq!(client.overruns(), 0);
            assert_eq!(client.rejected_inputs(), 0);
            assert!(!client.stalled());
            start = end;
            if end == input.len() {
                break;
            }
        }
        assert!(client.stop_and_wait(DEADLINE));
    }

    struct EventRecorder(mpsc::Sender<Vec<IsolationEvent>>);

    impl HostProcessor for EventRecorder {
        fn process(
            &mut self,
            _: &[f32],
            _: &[f32],
            _: &mut [f32],
            _: &mut [f32],
            events: &[IsolationEvent],
        ) {
            self.0.send(events.to_vec()).unwrap();
        }
    }

    fn event(sample_offset: u32, kind: u32) -> IsolationEvent {
        IsolationEvent {
            sample_offset,
            kind,
            ..IsolationEvent::default()
        }
    }

    #[test]
    fn events_keep_order_and_sample_offsets_across_subdivisions() {
        let (tx, rx) = mpsc::channel();
        let mut client = spawn_in_process_host(EventRecorder(tx), RATE, QUANTUM).unwrap();
        client.process(
            &[0.0; 224],
            &[0.0; 224],
            &mut [0.0; 224],
            &mut [0.0; 224],
            &[event(223, EVENT_NOTE_ON)],
        );
        client.process(
            &[0.0; 64],
            &[0.0; 64],
            &mut [0.0; 64],
            &mut [0.0; 64],
            &[
                event(31, EVENT_PARAM),
                event(31, EVENT_NOTE_OFF),
                event(32, EVENT_NOTE_ON),
                event(63, EVENT_CHOKE),
            ],
        );
        client.process(
            &[0.0; 224],
            &[0.0; 224],
            &mut [0.0; 224],
            &mut [0.0; 224],
            &[],
        );
        assert_eq!(
            rx.recv_timeout(DEADLINE).unwrap(),
            [
                event(223, EVENT_NOTE_ON),
                event(255, EVENT_PARAM),
                event(255, EVENT_NOTE_OFF),
            ]
        );
        assert_eq!(
            rx.recv_timeout(DEADLINE).unwrap(),
            [event(0, EVENT_NOTE_ON), event(31, EVENT_CHOKE)]
        );
        assert_eq!(client.dropped_events(), 0);
        assert!(client.stop_and_wait(DEADLINE));
    }

    #[test]
    fn event_overload_reserves_releases_then_evicts_ordinary_events() {
        let (tx, rx) = mpsc::channel();
        let mut client = spawn_in_process_host(EventRecorder(tx), RATE, QUANTUM).unwrap();
        let mut events = vec![event(0, EVENT_PARAM); MAX_EVENTS + 8];
        events.extend([event(9, EVENT_NOTE_OFF); RELEASE_RESERVE]);
        events.push(event(10, EVENT_CHOKE));
        events.push(event(11, EVENT_RESET));
        process_quantum(&mut client, &events);
        let delivered = rx.recv_timeout(DEADLINE).unwrap();
        assert_eq!(delivered.len(), MAX_EVENTS);
        assert_eq!(
            &delivered[MAX_EVENTS - RELEASE_RESERVE - 2..],
            &events[72..]
        );
        assert_eq!(client.dropped_events(), (8 + RELEASE_RESERVE + 2) as u64);

        let mut critical = vec![event(3, EVENT_NOTE_OFF); MAX_EVENTS + 1];
        critical.push(event(4, EVENT_NOTE_ON));
        process_quantum(&mut client, &critical);
        assert_eq!(rx.recv_timeout(DEADLINE).unwrap(), [event(0, EVENT_RESET)]);
        assert_eq!(
            client.dropped_events(),
            (events.len() - MAX_EVENTS + critical.len()) as u64
        );
        assert!(client.stop_and_wait(DEADLINE));
    }

    // Gates the first request until the test releases it. Unlike a sleep,
    // this proves both the missed-deadline and bounded-shutdown cases.
    struct StalledHost {
        entered: mpsc::Sender<()>,
        release: mpsc::Receiver<()>,
        resumed_events: mpsc::Sender<Vec<IsolationEvent>>,
        first: bool,
    }

    impl HostProcessor for StalledHost {
        fn process(
            &mut self,
            input_l: &[f32],
            input_r: &[f32],
            output_l: &mut [f32],
            output_r: &mut [f32],
            events: &[IsolationEvent],
        ) {
            if std::mem::take(&mut self.first) {
                self.entered.send(()).unwrap();
                let _ = self.release.recv_timeout(DEADLINE);
            } else {
                let _ = self.resumed_events.send(events.to_vec());
            }
            PassThrough.process(input_l, input_r, output_l, output_r, events);
        }
    }

    #[test]
    fn a_slow_host_never_blocks_and_stalls_after_three_actual_misses() {
        let (entered, entered_rx) = mpsc::channel();
        let (release_tx, release) = mpsc::channel();
        let (resumed_events, resumed_rx) = mpsc::channel();
        let mut client = spawn_in_process_host(
            StalledHost {
                entered,
                release,
                resumed_events,
                first: true,
            },
            RATE,
            QUANTUM,
        )
        .unwrap();

        assert_eq!(process_quantum(&mut client, &[]), [0.0; QUANTUM]);
        entered_rx.recv_timeout(DEADLINE).unwrap();
        assert_eq!(process_quantum(&mut client, &[]), [0.0; QUANTUM]);
        assert_eq!(client.overruns(), 0, "priming is not a missed deadline");

        for missed in 1..=STALL_AFTER_MISSES {
            assert_eq!(
                process_quantum(&mut client, &[event(4, EVENT_NOTE_OFF)]),
                [0.0; QUANTUM]
            );
            assert_eq!(client.overruns(), u64::from(missed));
            assert_eq!(client.stalled(), missed == STALL_AFTER_MISSES);
        }
        assert_eq!(client.rejected_inputs(), 3);
        assert_eq!(client.dropped_events(), 3);
        release_tx.send(()).unwrap();
        wait_for_host(&client, 2);
        assert!(resumed_rx.recv_timeout(DEADLINE).unwrap().is_empty());
        assert_eq!(process_quantum(&mut client, &[]), [0.0; QUANTUM]);
        assert_eq!(
            resumed_rx.recv_timeout(DEADLINE).unwrap(),
            [event(0, EVENT_RESET)]
        );
        wait_for_host(&client, 3);
        assert_eq!(process_quantum(&mut client, &[]), [0.0; QUANTUM]);
        assert_eq!(process_quantum(&mut client, &[]), [0.25; QUANTUM]);
        assert!(!client.stalled());
        assert!(client.stop_and_wait(DEADLINE));
    }

    #[test]
    fn shutdown_returns_at_deadline_while_the_host_is_still_blocked() {
        let (entered, entered_rx) = mpsc::channel();
        let (release_tx, release) = mpsc::channel();
        let (resumed_events, _) = mpsc::channel();
        let mut client = spawn_in_process_host(
            StalledHost {
                entered,
                release,
                resumed_events,
                first: true,
            },
            RATE,
            QUANTUM,
        )
        .unwrap();
        process_quantum(&mut client, &[]);
        entered_rx.recv_timeout(DEADLINE).unwrap();
        assert!(!client.stop_and_wait(Duration::ZERO));
        release_tx.send(()).unwrap();
    }

    struct CrashingHost;

    impl HostProcessor for CrashingHost {
        fn process(
            &mut self,
            _: &[f32],
            _: &[f32],
            _: &mut [f32],
            _: &mut [f32],
            _: &[IsolationEvent],
        ) {
            panic!("simulated plug-in crash");
        }
    }

    #[test]
    fn a_crashed_host_turns_into_silence_without_taking_the_caller_down() {
        let mut client = spawn_in_process_host(CrashingHost, RATE, QUANTUM).unwrap();
        assert_eq!(process_quantum(&mut client, &[]), [0.0; QUANTUM]);
        // No stop was requested. This notification can only come from the
        // host unwinding after it got the submitted request.
        assert!(client.wait_for_host_exit(DEADLINE), "host did not exit");
        assert!(!client.host_alive(), "the crash is detected");
        assert_eq!(
            client.host_blocks(),
            0,
            "the crashing request did not complete"
        );

        for _ in 0..=STALL_AFTER_MISSES {
            assert_eq!(process_quantum(&mut client, &[]), [0.0; QUANTUM]);
        }
        assert_eq!(client.overruns(), u64::from(STALL_AFTER_MISSES));
        assert!(client.stalled());
    }

    #[test]
    fn repeated_start_stop_does_not_lose_work_or_shutdown_wakes() {
        for _ in 0..32 {
            let mut client = spawn_in_process_host(PassThrough, RATE, QUANTUM).unwrap();
            assert_eq!(process_quantum(&mut client, &[]), [0.0; QUANTUM]);
            wait_for_host(&client, 1);
            assert!(client.stop_and_wait(DEADLINE));
        }
    }
}
````

### FILE `crates/daw-engine/src/child_host.rs` (714 lines, 26.3 KB)

````rust
//! Out-of-process CLAP hosting (Plan 7.4 Phase B, milestone 3).
//!
//! A thin `overdaw-plugin-host` binary (see `src/bin/`) loads one plug-in
//! instance and processes fixed-quantum audio blocks forwarded from the
//! DAW over stdin/stdout. The DAW side is the landed ring transport
//! (`plugin_isolation`): the audio thread talks only to the in-process
//! rings, a bridge thread (the transport's host processor) forwards
//! blocks to the child, and the child can crash or hang without taking
//! the DAW down — its node just hears silence (missed quanta) and is
//! marked crashed, ready to be reloaded.
//!
//! Protocol (little-endian, length-prefixed strings/blobs):
//! parent → child: `1` INIT, `2` BLOCK, `3` SAVE_STATE, `4` LOAD_STATE,
//! `5` SHUTDOWN. Child → parent: `101` INIT_OK, `102` BLOCK_OUT,
//! `103` STATE (u32::MAX length = error), `255` ERROR.
//!
//! Known v1 limits (experimental, opt-in): transport/tempo position is
//! not forwarded (child processes with `transport: None`), plug-in GUIs
//! stay on the shadow in-process instance, and project state snapshots
//! read the shadow instance (audio-internal state of the child can
//! therefore diverge from what a save captures).

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use crate::clap_host::{ClapAudioNode, ClapPluginRole, LoadedClapPlugin};
use crate::plugin_isolation::{HostProcessor, IsolatedClient, IsolationEvent};

const MSG_INIT: u8 = 1;
const MSG_BLOCK: u8 = 2;
const MSG_SAVE_STATE: u8 = 3;
const MSG_LOAD_STATE: u8 = 4;
const MSG_SHUTDOWN: u8 = 5;
const MSG_INIT_OK: u8 = 101;
const MSG_BLOCK_OUT: u8 = 102;
const MSG_STATE: u8 = 103;
const MSG_ERROR: u8 = 255;
const MAX_STRING_BYTES: usize = 1 << 20;
const MAX_STATE_BYTES: usize = 1 << 26;

fn write_u32(out: &mut impl Write, value: u32) -> std::io::Result<()> {
    out.write_all(&value.to_le_bytes())
}

fn write_u64(out: &mut impl Write, value: u64) -> std::io::Result<()> {
    out.write_all(&value.to_le_bytes())
}

fn write_len_prefixed(out: &mut impl Write, bytes: &[u8]) -> std::io::Result<()> {
    write_u32(out, bytes.len() as u32)?;
    out.write_all(bytes)
}

fn read_exact_vec(input: &mut impl Read, len: usize) -> std::io::Result<Vec<u8>> {
    let mut buf = vec![0_u8; len];
    input.read_exact(&mut buf)?;
    Ok(buf)
}

fn read_u32(input: &mut impl Read) -> std::io::Result<u32> {
    let mut buf = [0_u8; 4];
    input.read_exact(&mut buf)?;
    Ok(u32::from_le_bytes(buf))
}

fn read_u64(input: &mut impl Read) -> std::io::Result<u64> {
    let mut buf = [0_u8; 8];
    input.read_exact(&mut buf)?;
    Ok(u64::from_le_bytes(buf))
}

fn read_len_prefixed(input: &mut impl Read, max: usize) -> std::io::Result<Vec<u8>> {
    let len = read_u32(input)? as usize;
    if len > max {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "child-host message too large",
        ));
    }
    read_exact_vec(input, len)
}

fn f32s_to_bytes(samples: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(samples.len() * 4);
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    bytes
}

fn read_f32s(input: &mut impl Read, frames: usize) -> std::io::Result<Vec<f32>> {
    read_exact_vec(input, frames * 4).map(|bytes| bytes_to_f32s(&bytes))
}

fn bytes_to_f32s(bytes: &[u8]) -> Vec<f32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|chunk| f32::from_le_bytes(*chunk))
        .collect()
}

/// Everything the child needs to load and activate one instance.
pub struct ChildInit {
    pub bundle_path: String,
    pub plugin_id: String,
    pub plugin_name: String,
    pub role: ClapPluginRole,
    pub sample_rate: u32,
    pub max_frames: u32,
    pub midi_channel: u8,
    pub state: Option<Vec<u8>>,
}

fn role_to_u8(role: ClapPluginRole) -> u8 {
    match role {
        ClapPluginRole::Instrument => 0,
        ClapPluginRole::Effect(index) => 1 + index.min(126),
    }
}

fn role_from_u8(value: u8) -> Option<ClapPluginRole> {
    match value {
        0 => Some(ClapPluginRole::Instrument),
        1..=127 => Some(ClapPluginRole::Effect(value - 1)),
        _ => None,
    }
}

enum ControlRequest {
    SaveState(mpsc::Sender<Option<Vec<u8>>>),
    LoadState(Vec<u8>, mpsc::Sender<bool>),
}

/// Parent-side handle to an isolated node's child process.
pub struct IsolatedBackend {
    client: IsolatedClient,
    control_tx: mpsc::Sender<ControlRequest>,
    child: Arc<Mutex<Option<std::process::Child>>>,
    crashed: Arc<AtomicBool>,
    param_output: Arc<AtomicBool>,
    total_latency: u32,
}

impl IsolatedBackend {
    /// Total PDC latency: plug-in latency plus two transport quanta.
    #[must_use]
    pub fn total_latency(&self) -> u32 {
        self.total_latency
    }

    #[must_use]
    pub fn crashed(&self) -> bool {
        self.crashed.load(Ordering::Acquire)
    }

    pub(crate) fn take_param_output(&self) -> bool {
        self.param_output.swap(false, Ordering::AcqRel)
    }

    /// Delegates one block to the isolation client (audio thread).
    pub(crate) fn process_sc(
        &mut self,
        input_l: &[f32],
        input_r: &[f32],
        sidechain: Option<(&[f32], &[f32])>,
        output_l: &mut [f32],
        output_r: &mut [f32],
        events: &[IsolationEvent],
    ) -> bool {
        self.client
            .process_sc(input_l, input_r, sidechain, output_l, output_r, events)
    }

    /// Asks the child for its current state blob (bounded wait).
    pub fn save_state(&self, timeout: Duration) -> Option<Vec<u8>> {
        let (tx, rx) = mpsc::channel();
        self.control_tx.send(ControlRequest::SaveState(tx)).ok()?;
        rx.recv_timeout(timeout).ok().flatten()
    }

    /// Loads a state blob into the child (bounded wait).
    pub fn load_state(&self, blob: &[u8], timeout: Duration) -> bool {
        let (tx, rx) = mpsc::channel();
        if self
            .control_tx
            .send(ControlRequest::LoadState(blob.to_vec(), tx))
            .is_err()
        {
            return false;
        }
        rx.recv_timeout(timeout).is_ok_and(|ok| ok)
    }

    /// Kills the child process (hang recovery / teardown).
    pub fn kill_child(&self) {
        self.crashed.store(true, Ordering::Release);
        if let Ok(mut slot) = self.child.lock()
            && let Some(mut child) = slot.take()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for IsolatedBackend {
    fn drop(&mut self) {
        self.kill_child();
    }
}

/// Bridge between the ring transport's host thread and the child pipe.
/// Runs on the host thread; between block request/response pairs it
/// services queued control requests (state save/load).
struct PipeHostProcessor {
    writer: std::io::BufWriter<std::process::ChildStdin>,
    reader: std::io::BufReader<std::process::ChildStdout>,
    control_rx: mpsc::Receiver<ControlRequest>,
    crashed: Arc<AtomicBool>,
    param_output: Arc<AtomicBool>,
}

impl PipeHostProcessor {
    fn service_control(&mut self) {
        while let Ok(request) = self.control_rx.try_recv() {
            match request {
                ControlRequest::SaveState(reply) => {
                    let _ = self.writer.write_all(&[MSG_SAVE_STATE]);
                    let _ = self.writer.flush();
                    let blob = match self.read_state_reply() {
                        Ok(Some(blob)) => Some(blob),
                        _ => None,
                    };
                    let _ = reply.send(blob);
                }
                ControlRequest::LoadState(blob, reply) => {
                    let ok = self
                        .writer
                        .write_all(&[MSG_LOAD_STATE])
                        .and_then(|()| write_len_prefixed(&mut self.writer, &blob))
                        .and_then(|()| self.writer.flush())
                        .is_ok()
                        && matches!(self.read_state_reply(), Ok(Some(_)));
                    let _ = reply.send(ok);
                }
            }
        }
    }

    fn read_state_reply(&mut self) -> std::io::Result<Option<Vec<u8>>> {
        let mut tag = [0_u8; 1];
        self.reader.read_exact(&mut tag)?;
        if tag[0] != MSG_STATE {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "unexpected child reply",
            ));
        }
        let len = read_u32(&mut self.reader)?;
        if len == u32::MAX {
            return Ok(None);
        }
        if len as usize > MAX_STATE_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "state blob too large",
            ));
        }
        Ok(Some(read_exact_vec(&mut self.reader, len as usize)?))
    }
}

impl HostProcessor for PipeHostProcessor {
    fn process(
        &mut self,
        input_l: &[f32],
        input_r: &[f32],
        output_l: &mut [f32],
        output_r: &mut [f32],
        events: &[IsolationEvent],
    ) {
        let silence = vec![0.0_f32; input_l.len()];
        self.process_sc(
            input_l, input_r, &silence, &silence, output_l, output_r, events,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn process_sc(
        &mut self,
        input_l: &[f32],
        input_r: &[f32],
        sidechain_l: &[f32],
        sidechain_r: &[f32],
        output_l: &mut [f32],
        output_r: &mut [f32],
        events: &[IsolationEvent],
    ) {
        output_l.fill(0.0);
        output_r.fill(0.0);
        if self.crashed.load(Ordering::Acquire) {
            return;
        }
        self.service_control();
        let frames = input_l.len() as u32;
        let send = (|| -> std::io::Result<()> {
            self.writer.write_all(&[MSG_BLOCK])?;
            write_u64(&mut self.writer, 0)?; // sequence (informational)
            write_u32(&mut self.writer, frames)?;
            self.writer.write_all(&f32s_to_bytes(input_l))?;
            self.writer.write_all(&f32s_to_bytes(input_r))?;
            self.writer.write_all(&f32s_to_bytes(sidechain_l))?;
            self.writer.write_all(&f32s_to_bytes(sidechain_r))?;
            write_u32(&mut self.writer, events.len() as u32)?;
            for event in events {
                write_u32(&mut self.writer, event.sample_offset)?;
                write_u32(&mut self.writer, event.kind)?;
                self.writer.write_all(&event.a.to_le_bytes())?;
                self.writer.write_all(&event.b.to_le_bytes())?;
                self.writer.write_all(&event.value.to_le_bytes())?;
            }
            self.writer.flush()
        })();
        if send.is_err() {
            self.crashed.store(true, Ordering::Release);
            return;
        }
        // Read BLOCK_OUT: tag, seq, out_l, out_r, param_output byte.
        let read_back = (|| -> std::io::Result<(Vec<f32>, Vec<f32>, bool)> {
            let mut tag = [0_u8; 1];
            self.reader.read_exact(&mut tag)?;
            if tag[0] != MSG_BLOCK_OUT {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "unexpected child reply",
                ));
            }
            let _seq = read_u64(&mut self.reader)?;
            let bytes = frames as usize * 4;
            let out_l = bytes_to_f32s(&read_exact_vec(&mut self.reader, bytes)?);
            let out_r = bytes_to_f32s(&read_exact_vec(&mut self.reader, bytes)?);
            let mut flag = [0_u8; 1];
            self.reader.read_exact(&mut flag)?;
            Ok((out_l, out_r, flag[0] != 0))
        })();
        match read_back {
            Ok((child_l, child_r, param_output)) => {
                output_l.copy_from_slice(&child_l);
                output_r.copy_from_slice(&child_r);
                if param_output {
                    self.param_output.store(true, Ordering::Release);
                }
            }
            Err(_) => {
                self.crashed.store(true, Ordering::Release);
            }
        }
    }
}

/// Locates the `overdaw-plugin-host` executable: `OVERDAW_PLUGIN_HOST_PATH`
/// override, else next to the current executable (or its parent, for
/// test binaries under `target/<profile>/deps/`).
fn resolve_host_executable() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("OVERDAW_PLUGIN_HOST_PATH")
        && !path.is_empty()
    {
        return Some(PathBuf::from(path));
    }
    let exe = std::env::current_exe().ok()?;
    let name = if cfg!(windows) {
        "overdaw-plugin-host.exe"
    } else {
        "overdaw-plugin-host"
    };
    let dir = exe.parent()?;
    [dir.join(name), dir.parent()?.join(name)]
        .into_iter()
        .find(|candidate| candidate.exists())
}

/// Spawns the child host for one instance, performs the INIT handshake,
/// and returns the parent-side backend. Blocking (load+activate);
/// call from mount/setup code, never audio.
pub fn spawn_isolated_node(init: &ChildInit, quantum: usize) -> Result<IsolatedBackend, String> {
    let exe = resolve_host_executable()
        .ok_or_else(|| "overdaw-plugin-host executable not found".to_owned())?;
    let mut child = std::process::Command::new(&exe)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .map_err(|err| format!("could not spawn plug-in host {}: {err}", exe.display()))?;
    let mut writer = std::io::BufWriter::new(
        child
            .stdin
            .take()
            .ok_or_else(|| "plug-in host stdin unavailable".to_owned())?,
    );
    let mut reader = std::io::BufReader::new(
        child
            .stdout
            .take()
            .ok_or_else(|| "plug-in host stdout unavailable".to_owned())?,
    );
    let child_slot = Arc::new(Mutex::new(Some(child)));
    let kill_on_error = Arc::clone(&child_slot);
    let handshake = (|| -> Result<(u32, u32), String> {
        writer.write_all(&[MSG_INIT]).map_err(|e| e.to_string())?;
        write_len_prefixed(&mut writer, init.bundle_path.as_bytes()).map_err(|e| e.to_string())?;
        write_len_prefixed(&mut writer, init.plugin_id.as_bytes()).map_err(|e| e.to_string())?;
        write_len_prefixed(&mut writer, init.plugin_name.as_bytes()).map_err(|e| e.to_string())?;
        writer
            .write_all(&[role_to_u8(init.role)])
            .map_err(|e| e.to_string())?;
        write_u32(&mut writer, init.sample_rate).map_err(|e| e.to_string())?;
        write_u32(&mut writer, init.max_frames).map_err(|e| e.to_string())?;
        writer
            .write_all(&[init.midi_channel])
            .map_err(|e| e.to_string())?;
        match &init.state {
            Some(blob) => write_len_prefixed(&mut writer, blob).map_err(|e| e.to_string())?,
            None => write_u32(&mut writer, u32::MAX).map_err(|e| e.to_string())?,
        }
        writer.flush().map_err(|e| e.to_string())?;
        let (latency, tail) = {
            let mut tag = [0_u8; 1];
            reader.read_exact(&mut tag).map_err(|e| e.to_string())?;
            if tag[0] == MSG_ERROR {
                let msg = read_len_prefixed(&mut reader, MAX_STRING_BYTES).unwrap_or_default();
                return Err(format!(
                    "plug-in host rejected {}: {}",
                    init.plugin_id,
                    String::from_utf8_lossy(&msg)
                ));
            }
            if tag[0] != MSG_INIT_OK {
                return Err("unexpected plug-in host handshake reply".into());
            }
            (
                read_u32(&mut reader).map_err(|e| e.to_string())?,
                read_u32(&mut reader).map_err(|e| e.to_string())?,
            )
        };
        Ok((latency, tail))
    })();
    // NOTE: the handshake read is blocking; a child that hangs during
    // INIT hangs the caller. Mount already gates on the pre-mount
    // probe, and INIT is a load+activate (no audio), matching the
    // probe's own risk profile. Accepted for v1.
    let (plugin_latency, _tail) = match handshake {
        Ok(values) => values,
        Err(err) => {
            if let Ok(mut slot) = kill_on_error.lock()
                && let Some(mut child) = slot.take()
            {
                let _ = child.kill();
                let _ = child.wait();
            }
            return Err(err);
        }
    };
    let (control_tx, control_rx) = mpsc::channel();
    let crashed = Arc::new(AtomicBool::new(false));
    let param_output = Arc::new(AtomicBool::new(false));
    let processor = PipeHostProcessor {
        writer,
        reader,
        control_rx,
        crashed: Arc::clone(&crashed),
        param_output: Arc::clone(&param_output),
    };
    let client =
        crate::plugin_isolation::spawn_in_process_host(processor, init.sample_rate, quantum)
            .map_err(|err| format!("could not start isolation transport: {err}"))?;
    let total_latency = plugin_latency.saturating_add(client.latency_frames());
    Ok(IsolatedBackend {
        client,
        control_tx,
        child: child_slot,
        crashed,
        param_output,
        total_latency,
    })
}

/// Applies one transported event to a child-side node.
fn apply_event(node: &mut ClapAudioNode, event: &IsolationEvent) {
    use crate::plugin_isolation::{
        EVENT_CC, EVENT_CHOKE, EVENT_NOTE_OFF, EVENT_NOTE_ON, EVENT_PARAM, EVENT_PARAM_MOD,
        EVENT_PITCH_BEND, EVENT_RESET,
    };
    match event.kind {
        EVENT_NOTE_ON => node.queue_note_on(
            event.sample_offset,
            event.a.clamp(0, 127) as u8,
            event.b.clamp(0, 127) as u8,
            None,
        ),
        EVENT_NOTE_OFF => {
            node.queue_note_off(event.sample_offset, event.a.clamp(0, 127) as u8, None)
        }
        EVENT_PARAM => {
            node.queue_automation_value(event.a.max(0) as u32, f64::from(event.value));
        }
        EVENT_PARAM_MOD => {
            node.queue_param_mod(event.a.max(0) as u32, f64::from(event.value));
        }
        EVENT_CC => node.queue_control_change(
            event.sample_offset,
            event.a.clamp(0, 127) as u8,
            event.b.clamp(0, 127) as u8,
        ),
        EVENT_PITCH_BEND => {
            node.queue_pitch_bend(event.sample_offset, event.a.clamp(-8192, 8191) as i16)
        }
        EVENT_CHOKE | EVENT_RESET => node.queue_all_notes_off(),
        _ => {}
    }
}

/// Child-process main loop (the `overdaw-plugin-host` binary). Returns
/// the process exit code.
pub fn run_child_host() -> i32 {
    let stdin = std::io::stdin();
    let mut input = std::io::BufReader::new(stdin.lock());
    let stdout = std::io::stdout();
    let mut output = std::io::BufWriter::new(stdout.lock());
    let mut loaded: Option<LoadedClapPlugin> = None;
    let mut node: Option<Box<ClapAudioNode>> = None;
    loop {
        let mut tag = [0_u8; 1];
        match input.read_exact(&mut tag) {
            Ok(()) => {}
            Err(_) => return 0, // parent went away
        }
        match tag[0] {
            MSG_INIT => {
                let bundle = read_len_prefixed(&mut input, MAX_STRING_BYTES)
                    .map(|b| String::from_utf8_lossy(&b).into_owned());
                let plugin_id = read_len_prefixed(&mut input, MAX_STRING_BYTES)
                    .map(|b| String::from_utf8_lossy(&b).into_owned());
                let plugin_name = read_len_prefixed(&mut input, MAX_STRING_BYTES)
                    .map(|b| String::from_utf8_lossy(&b).into_owned());
                let (role_raw, sample_rate, max_frames, midi_channel, state_len) = (
                    read_exact_vec(&mut input, 1)
                        .ok()
                        .and_then(|v| v.first().copied()),
                    read_u32(&mut input).ok(),
                    read_u32(&mut input).ok(),
                    read_exact_vec(&mut input, 1)
                        .ok()
                        .and_then(|v| v.first().copied()),
                    read_u32(&mut input).ok(),
                );
                let parsed = (|| -> Result<(), String> {
                    let (bundle, plugin_id, plugin_name) = (
                        bundle.map_err(|e| e.to_string())?,
                        plugin_id.map_err(|e| e.to_string())?,
                        plugin_name.map_err(|e| e.to_string())?,
                    );
                    let role = role_raw
                        .and_then(role_from_u8)
                        .ok_or_else(|| "bad role byte".to_owned())?;
                    let state = match state_len {
                        Some(u32::MAX) | None => None,
                        Some(len) => Some(
                            read_exact_vec(&mut input, len as usize).map_err(|e| e.to_string())?,
                        ),
                    };
                    let (new_loaded, mut new_node) = LoadedClapPlugin::load_from_path(
                        Path::new(&bundle),
                        &plugin_id,
                        &plugin_name,
                        role,
                        sample_rate.unwrap_or(48_000).max(8_000),
                        max_frames.unwrap_or(4096) as usize,
                        state.as_deref(),
                    )
                    .map_err(|err| err.to_string())?;
                    if let Some(channel) = midi_channel.filter(|c| *c != 0) {
                        new_node.set_midi_channel(channel);
                    }
                    let latency = new_node.latency() as u32;
                    let tail = new_node.tail_frames();
                    loaded = Some(new_loaded);
                    node = Some(new_node);
                    output
                        .write_all(&[MSG_INIT_OK])
                        .map_err(|e| e.to_string())?;
                    write_u32(&mut output, latency).map_err(|e| e.to_string())?;
                    write_u32(&mut output, tail).map_err(|e| e.to_string())?;
                    output.flush().map_err(|e| e.to_string())
                })();
                if let Err(message) = parsed {
                    let _ = output.write_all(&[MSG_ERROR]);
                    let _ = write_len_prefixed(&mut output, message.as_bytes());
                    let _ = output.flush();
                    return 1;
                }
            }
            MSG_BLOCK => {
                let Some(node) = node.as_mut() else {
                    return 1;
                };
                let seq = read_u64(&mut input).unwrap_or(0);
                let frames = read_u32(&mut input).unwrap_or(0) as usize;
                if frames > crate::MAX_BLOCK_FRAMES {
                    return 1;
                }
                let in_l = match read_f32s(&mut input, frames) {
                    Ok(v) => v,
                    Err(_) => return 0,
                };
                let in_r = match read_f32s(&mut input, frames) {
                    Ok(v) => v,
                    Err(_) => return 0,
                };
                let sc_l = match read_f32s(&mut input, frames) {
                    Ok(v) => v,
                    Err(_) => return 0,
                };
                let sc_r = match read_f32s(&mut input, frames) {
                    Ok(v) => v,
                    Err(_) => return 0,
                };
                let count = read_u32(&mut input).unwrap_or(0) as usize;
                let mut events = Vec::with_capacity(count.min(1024));
                for _ in 0..count {
                    let offset = read_u32(&mut input).unwrap_or(0);
                    let kind = read_u32(&mut input).unwrap_or(0);
                    let a = read_u32(&mut input).map(|v| v as i32).unwrap_or(0);
                    let b = read_u32(&mut input).map(|v| v as i32).unwrap_or(0);
                    let raw = read_exact_vec(&mut input, 4).unwrap_or_default();
                    let value = raw
                        .first_chunk::<4>()
                        .map(|bytes| f32::from_le_bytes(*bytes))
                        .unwrap_or(0.0);
                    events.push(IsolationEvent {
                        sample_offset: offset,
                        kind,
                        a,
                        b,
                        value,
                    });
                }
                for event in &events {
                    apply_event(node, event);
                }
                let mut out_l = vec![0.0_f32; frames];
                let mut out_r = vec![0.0_f32; frames];
                node.process_block_sc(
                    &in_l,
                    &in_r,
                    Some((&sc_l, &sc_r)),
                    &mut out_l,
                    &mut out_r,
                    frames,
                    None,
                );
                let param_output = node.take_plugin_param_output();
                let send = (|| -> std::io::Result<()> {
                    output.write_all(&[MSG_BLOCK_OUT])?;
                    write_u64(&mut output, seq)?;
                    output.write_all(&f32s_to_bytes(&out_l))?;
                    output.write_all(&f32s_to_bytes(&out_r))?;
                    output.write_all(&[u8::from(param_output)])?;
                    output.flush()
                })();
                if send.is_err() {
                    return 0;
                }
            }
            MSG_SAVE_STATE => {
                let blob = loaded.as_mut().and_then(|loaded| loaded.save_state().ok());
                let failed = output.write_all(&[MSG_STATE]).is_err();
                if failed {
                    return 0;
                }
                match blob {
                    Some(blob) => {
                        let _ = write_len_prefixed(&mut output, &blob);
                    }
                    None => {
                        let _ = write_u32(&mut output, u32::MAX);
                    }
                }
                let _ = output.flush();
            }
            MSG_LOAD_STATE => {
                let blob = match read_len_prefixed(&mut input, MAX_STATE_BYTES) {
                    Ok(blob) => blob,
                    Err(_) => return 0,
                };
                let ok = loaded
                    .as_mut()
                    .is_some_and(|loaded| loaded.load_state(&blob).is_ok());
                let _ = output.write_all(&[MSG_STATE]);
                if ok {
                    let _ = write_u32(&mut output, 0);
                } else {
                    let _ = write_u32(&mut output, u32::MAX);
                }
                let _ = output.flush();
            }
            MSG_SHUTDOWN => return 0,
            _ => return 1,
        }
    }
}
````

### FILE `crates/daw-engine/src/bin/overdaw-plugin-host.rs` (9 lines, 0.4 KB)

````rust
//! `overdaw-plugin-host`: one child process per isolated CLAP instance.
//! Thin binary over `daw_engine::child_host::run_child_host` — see that
//! module for the wire protocol. Spawned by the DAW when a plug-in is
//! marked "run in separate process"; a crash here cannot take the DAW
//! down (the parent node just hears silence and reports crashed).

fn main() {
    std::process::exit(daw_engine::child_host::run_child_host());
}
````

### FILE `crates/daw-engine/src/audio_file.rs` (2019 lines, 79.3 KB)

````rust
//! Pure-Rust audio sample/clip decoding via `symphonia`, waveform peak extraction,
//! and project-level [`AudioBufferCache`] management.

use core::fmt;
use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use daw_core::{
    AudioClipSchedule, DecodedAudio, MAX_TRACKS, MappedChannels, Project, ScheduledAudioClip,
};
use symphonia::core::audio::{Channels, SampleBuffer};
use symphonia::core::codecs::{CODEC_TYPE_NULL, DecoderOptions};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::{MediaSource, MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

const MAX_WAVEFORM_PEAKS: usize = 1024;
const MIN_WAVEFORM_PEAKS: usize = 64;

/// Errors raised while probing or decoding an audio sample file.
#[derive(Debug)]
pub enum AudioDecodeError {
    Io(std::io::Error),
    Probe(String),
    NoAudioTrack,
    UnsupportedSampleRate,
    Decode(String),
    EmptyAudio,
}

impl fmt::Display for AudioDecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "audio file I/O error: {err}"),
            Self::Probe(msg) => write!(f, "unsupported or unrecognized audio format: {msg}"),
            Self::NoAudioTrack => write!(f, "no decodable audio track found in file"),
            Self::UnsupportedSampleRate => write!(f, "audio track reports invalid sample rate"),
            Self::Decode(msg) => write!(f, "audio decode failed: {msg}"),
            Self::EmptyAudio => write!(f, "decoded audio contains zero sample frames"),
        }
    }
}

impl std::error::Error for AudioDecodeError {}

impl From<std::io::Error> for AudioDecodeError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

/// Decodes a WAV, FLAC, MP3, or OGG Vorbis file on disk into an immutable stereo buffer.
pub fn decode_audio_file(path: &Path) -> Result<Arc<DecodedAudio>, AudioDecodeError> {
    let file = std::fs::File::open(path)?;
    let mss = MediaSourceStream::new(Box::new(file), MediaSourceStreamOptions::default());
    let ext = path.extension().and_then(|s| s.to_str());
    decode_media_source(mss, ext, Some(path))
}

/// Decodes raw audio bytes in memory (WAV, FLAC, MP3, OGG Vorbis) into an immutable stereo buffer.
pub fn decode_audio_bytes(
    bytes: Vec<u8>,
    extension_hint: Option<&str>,
) -> Result<Arc<DecodedAudio>, AudioDecodeError> {
    let cursor = Cursor::new(bytes);
    let source: Box<dyn MediaSource> = Box::new(cursor);
    let mss = MediaSourceStream::new(source, MediaSourceStreamOptions::default());
    decode_media_source(mss, extension_hint, None)
}

/// How far short of the container's declared frame count an EOF may fall
/// and still count as a clean end (codec priming/padding tolerance).
const EOF_FRAME_TOLERANCE: u64 = 4096;

/// Whether an `UnexpectedEof` after `decoded_frames` frames means the file
/// was truncated mid-stream: nothing decoded at all, or materially short
/// of the declared `n_frames` (beyond normal priming/padding tolerance).
fn eof_is_truncated(decoded_frames: usize, expected_frames: Option<u64>) -> bool {
    if decoded_frames == 0 {
        return true;
    }
    match expected_frames {
        Some(expected) => (decoded_frames as u64).saturating_add(EOF_FRAME_TOLERANCE) < expected,
        None => false,
    }
}

fn truncation_error(decoded_frames: usize, expected_frames: Option<u64>) -> AudioDecodeError {
    AudioDecodeError::Decode(format!(
        "audio file is truncated: decoded {decoded_frames} of {} frames",
        expected_frames.map_or_else(|| "?".to_owned(), |expected| expected.to_string())
    ))
}

/// Whether a decoded frame's `(sample_rate, channel_count)` no longer
/// matches the stream's first frame (e.g. an incompatible chained stream
/// after `ResetRequired`).
fn stream_spec_changed(first: Option<(u32, usize)>, sample_rate: u32, channels: usize) -> bool {
    first.is_some_and(|(rate, count)| rate != sample_rate || count != channels)
}

/// Frames above which decoded audio is memory-mapped from temp files
/// instead of retained in heap buffers (8M stereo f32 frames = 64 MiB).
const MAPPED_DECODE_THRESHOLD_FRAMES: u64 = 8_000_000;
/// Hard cap for heap-retained decoded audio (64M frames = 512 MiB stereo).
const MEMORY_DECODE_MAX_FRAMES: usize = 64 * 1024 * 1024;

/// Stereo channels memory-mapped from the temp files a mapped decode
/// wrote. Dropping the last handle unmaps and removes the files.
struct MappedFileChannels {
    left_map: memmap2::Mmap,
    right_map: memmap2::Mmap,
    frames: usize,
    left_path: PathBuf,
    right_path: PathBuf,
}

impl MappedFileChannels {
    fn open(
        left_path: PathBuf,
        right_path: PathBuf,
        frames: usize,
    ) -> Result<Self, AudioDecodeError> {
        let expected = frames
            .checked_mul(4)
            .ok_or_else(|| AudioDecodeError::Decode("decoded size overflow".into()))?;
        let open_map = |path: &Path| -> Result<memmap2::Mmap, AudioDecodeError> {
            let file = std::fs::File::open(path)?;
            // SAFETY: the mapping is only read through `&self` channel
            // slices for exactly `frames` f32s; the constructor checked
            // the file length is exactly `frames * 4`, page-aligned
            // pointer, so the f32 slice view is sound. The temp files
            // are owned by this handle and removed only on drop.
            let map = unsafe { memmap2::Mmap::map(&file) }?;
            if map.len() != expected {
                return Err(AudioDecodeError::Decode(format!(
                    "mapped decode temp {} has {} bytes, expected {expected}",
                    path.display(),
                    map.len()
                )));
            }
            Ok(map)
        };
        Ok(Self {
            left_map: open_map(&left_path)?,
            right_map: open_map(&right_path)?,
            frames,
            left_path,
            right_path,
        })
    }
}

impl daw_core::MappedChannels for MappedFileChannels {
    fn left(&self) -> &[f32] {
        // SAFETY: see `open` — length and alignment validated there.
        unsafe { std::slice::from_raw_parts(self.left_map.as_ptr() as *const f32, self.frames) }
    }

    fn right(&self) -> &[f32] {
        // SAFETY: see `open` — length and alignment validated there.
        unsafe { std::slice::from_raw_parts(self.right_map.as_ptr() as *const f32, self.frames) }
    }

    fn frames(&self) -> usize {
        self.frames
    }
}

impl Drop for MappedFileChannels {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.left_path);
        let _ = std::fs::remove_file(&self.right_path);
    }
}

/// Temp paths for a mapped decode, keyed by the source file's identity
/// (so re-decoding an unchanged long file reuses the mapping).
fn mapped_temp_paths(source: Option<&Path>) -> (PathBuf, PathBuf) {
    use std::hash::{Hash, Hasher};
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    match source {
        Some(path) => {
            path.hash(&mut hasher);
            if let Ok(metadata) = std::fs::metadata(path) {
                metadata.len().hash(&mut hasher);
                if let Ok(modified) = metadata.modified() {
                    modified.hash(&mut hasher);
                }
            }
        }
        None => {
            std::process::id().hash(&mut hasher);
            SEQUENCE.fetch_add(1, Ordering::Relaxed).hash(&mut hasher);
        }
    }
    let key = hasher.finish();
    let dir = std::env::temp_dir().join("overdaw-decoded-cache");
    (
        dir.join(format!("{key:016x}.l.raw")),
        dir.join(format!("{key:016x}.r.raw")),
    )
}

/// Destination for decoded frames: heap vectors (bounded by
/// [`MEMORY_DECODE_MAX_FRAMES`]) or temp files later memory-mapped.
enum DecodeSink {
    Memory {
        left: Vec<f32>,
        right: Vec<f32>,
    },
    Mapped {
        left_writer: std::io::BufWriter<std::fs::File>,
        right_writer: std::io::BufWriter<std::fs::File>,
        left_path: PathBuf,
        right_path: PathBuf,
        frames: usize,
    },
}

impl DecodeSink {
    fn frames(&self) -> usize {
        match self {
            Self::Memory { left, .. } => left.len(),
            Self::Mapped { frames, .. } => *frames,
        }
    }

    fn push_batch(&mut self, left: &[f32], right: &[f32]) -> Result<(), AudioDecodeError> {
        match self {
            Self::Memory {
                left: acc_l,
                right: acc_r,
            } => {
                acc_l.extend_from_slice(left);
                acc_r.extend_from_slice(right);
                Ok(())
            }
            Self::Mapped {
                left_writer,
                right_writer,
                frames,
                ..
            } => {
                use std::io::Write as _;
                let mut bytes = Vec::with_capacity(left.len() * 4);
                for sample in left {
                    bytes.extend_from_slice(&sample.to_le_bytes());
                }
                left_writer.write_all(&bytes)?;
                bytes.clear();
                for sample in right {
                    bytes.extend_from_slice(&sample.to_le_bytes());
                }
                right_writer.write_all(&bytes)?;
                *frames += left.len();
                Ok(())
            }
        }
    }
}

fn decode_media_source(
    mss: MediaSourceStream,
    extension_hint: Option<&str>,
    source_path: Option<&Path>,
) -> Result<Arc<DecodedAudio>, AudioDecodeError> {
    let mut hint = Hint::new();
    if let Some(ext) = extension_hint {
        hint.with_extension(ext);
    }

    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|err| AudioDecodeError::Probe(err.to_string()))?;

    let mut format = probed.format;
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        .ok_or(AudioDecodeError::NoAudioTrack)?;

    let track_id = track.id;
    let mut sample_rate = track.codec_params.sample_rate.unwrap_or(0);
    let codec_params = track.codec_params.clone();

    // Long clips decode onto disk and are memory-mapped: no 512 MiB heap
    // cap, and playback pages in only what it touches.
    let expected_frames = codec_params.n_frames.unwrap_or(0);
    let use_mapped = expected_frames > MAPPED_DECODE_THRESHOLD_FRAMES;
    let mapped_paths = use_mapped.then(|| mapped_temp_paths(source_path));
    if let (Some((left_path, right_path)), Some(rate)) =
        (&mapped_paths, (sample_rate != 0).then_some(sample_rate))
    {
        let expected_bytes = (expected_frames * 4) as usize;
        let reusable = [left_path, right_path].iter().all(|path| {
            std::fs::metadata(path).is_ok_and(|meta| meta.len() == expected_bytes as u64)
        });
        if reusable {
            let channels = MappedFileChannels::open(
                left_path.clone(),
                right_path.clone(),
                expected_frames as usize,
            )?;
            let peaks = compute_waveform_peaks(channels.left(), channels.right());
            return Ok(Arc::new(DecodedAudio::from_mapped(
                rate,
                peaks,
                Arc::new(channels),
            )));
        }
    }
    let mut sink = match &mapped_paths {
        Some((left_path, right_path)) => {
            let dir = left_path.parent().expect("temp path has a parent");
            std::fs::create_dir_all(dir)?;
            let make_writer =
                |path: &Path| -> Result<std::io::BufWriter<std::fs::File>, AudioDecodeError> {
                    let file = std::fs::OpenOptions::new()
                        .write(true)
                        .create(true)
                        .truncate(true)
                        .open(path)?;
                    Ok(std::io::BufWriter::new(file))
                };
            DecodeSink::Mapped {
                left_writer: make_writer(left_path)?,
                right_writer: make_writer(right_path)?,
                left_path: left_path.clone(),
                right_path: right_path.clone(),
                frames: 0,
            }
        }
        None => DecodeSink::Memory {
            left: Vec::new(),
            right: Vec::new(),
        },
    };
    let is_mapped = matches!(sink, DecodeSink::Mapped { .. });

    let mut decoder = symphonia::default::get_codecs()
        .make(&codec_params, &DecoderOptions::default())
        .map_err(|err| AudioDecodeError::Decode(err.to_string()))?;

    let mut sample_buf: Option<SampleBuffer<f32>> = None;
    // (sample_rate, channel_count) of the first decoded frame; chained
    // streams (ResetRequired) must keep compatible parameters.
    let mut stream_params: Option<(u32, usize)> = None;
    let mut batch_l: Vec<f32> = Vec::new();
    let mut batch_r: Vec<f32> = Vec::new();

    loop {
        let packet = match format.next_packet() {
            Ok(packet) => packet,
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                if eof_is_truncated(sink.frames(), codec_params.n_frames) {
                    return Err(truncation_error(sink.frames(), codec_params.n_frames));
                }
                break;
            }
            Err(SymphoniaError::IoError(err)) => return Err(AudioDecodeError::Io(err)),
            Err(SymphoniaError::ResetRequired) => {
                decoder.reset();
                continue;
            }
            Err(err) => return Err(AudioDecodeError::Decode(err.to_string())),
        };

        if packet.track_id() != track_id {
            continue;
        }

        let decoded = match decoder.decode(&packet) {
            Ok(decoded) => decoded,
            Err(SymphoniaError::DecodeError(ref err)) => {
                // Preserve the timeline: substitute silence for the lost
                // packet instead of concatenating the survivors (which
                // would shift all later audio earlier). Only possible once
                // the stream parameters are known; before that the file's
                // shape is unknown, so fail loudly.
                let frames = packet.dur() as usize;
                if frames == 0 || stream_params.is_none() {
                    return Err(AudioDecodeError::Decode(err.to_string()));
                }
                if !is_mapped && frames > MEMORY_DECODE_MAX_FRAMES.saturating_sub(sink.frames()) {
                    return Err(AudioDecodeError::Decode(
                        "Clip exceeds the 512 MiB decoded audio limit".into(),
                    ));
                }
                let silence = vec![0.0_f32; frames];
                sink.push_batch(&silence, &silence)?;
                continue;
            }
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                if eof_is_truncated(sink.frames(), codec_params.n_frames) {
                    return Err(truncation_error(sink.frames(), codec_params.n_frames));
                }
                break;
            }
            Err(SymphoniaError::IoError(err)) => return Err(AudioDecodeError::Io(err)),
            Err(SymphoniaError::ResetRequired) => {
                decoder.reset();
                continue;
            }
            Err(err) => return Err(AudioDecodeError::Decode(err.to_string())),
        };

        let spec = *decoded.spec();
        if stream_spec_changed(stream_params, spec.rate, spec.channels.count()) {
            return Err(AudioDecodeError::Decode(
                "audio stream sample rate/channel count changed mid-file".into(),
            ));
        }
        if stream_params.is_none() {
            stream_params = Some((spec.rate, spec.channels.count()));
        }
        if sample_rate == 0 {
            sample_rate = spec.rate;
        }
        let n_channels = spec.channels.count();
        let n_frames = decoded.frames();
        if n_channels == 0 || n_frames == 0 {
            continue;
        }

        if !is_mapped && n_frames > MEMORY_DECODE_MAX_FRAMES.saturating_sub(sink.frames()) {
            return Err(AudioDecodeError::Decode(
                "Clip exceeds the 512 MiB decoded audio limit".into(),
            ));
        }
        let needed_samples = n_frames * n_channels;
        let recreate = sample_buf
            .as_ref()
            .is_none_or(|b| b.capacity() < needed_samples);
        if recreate {
            sample_buf = Some(SampleBuffer::<f32>::new(decoded.capacity() as u64, spec));
        }

        let buf = sample_buf.as_mut().expect("sample buffer initialized");
        buf.copy_interleaved_ref(decoded);
        let interleaved = buf.samples();

        batch_l.clear();
        batch_r.clear();
        match n_channels {
            1 => {
                for &s in interleaved.iter().take(n_frames) {
                    let clean = sanitize_sample(s);
                    batch_l.push(clean);
                    batch_r.push(clean);
                }
            }
            2 => {
                for frame in interleaved.as_chunks::<2>().0.iter().take(n_frames) {
                    batch_l.push(sanitize_sample(frame[0]));
                    batch_r.push(sanitize_sample(frame[1]));
                }
            }
            _ => {
                for frame in interleaved.chunks_exact(n_channels).take(n_frames) {
                    let (mut l, mut r) = (0.0, 0.0);
                    for (channel, &value) in spec.channels.iter().zip(frame) {
                        let s = sanitize_sample(value);
                        match channel {
                            Channels::FRONT_LEFT => l += s,
                            Channels::FRONT_RIGHT => r += s,
                            Channels::REAR_LEFT | Channels::SIDE_LEFT => l += s * 0.707,
                            Channels::REAR_RIGHT | Channels::SIDE_RIGHT => r += s * 0.707,
                            Channels::LFE1 | Channels::LFE2 => {}
                            _ => {
                                l += s * 0.707;
                                r += s * 0.707;
                            }
                        }
                    }
                    batch_l.push(l);
                    batch_r.push(r);
                }
            }
        }
        sink.push_batch(&batch_l, &batch_r)?;
    }

    if sample_rate == 0 {
        return Err(AudioDecodeError::UnsupportedSampleRate);
    }
    if sink.frames() == 0 {
        return Err(AudioDecodeError::EmptyAudio);
    }

    match sink {
        DecodeSink::Memory { left, right } => {
            let peaks = compute_waveform_peaks(&left, &right);
            Ok(Arc::new(DecodedAudio::from_channels(
                sample_rate,
                left,
                right,
                peaks,
            )))
        }
        DecodeSink::Mapped {
            mut left_writer,
            mut right_writer,
            left_path,
            right_path,
            frames,
        } => {
            use std::io::Write as _;
            left_writer.flush()?;
            right_writer.flush()?;
            drop(left_writer);
            drop(right_writer);
            let channels = MappedFileChannels::open(left_path, right_path, frames)?;
            let peaks = compute_waveform_peaks(channels.left(), channels.right());
            Ok(Arc::new(DecodedAudio::from_mapped(
                sample_rate,
                peaks,
                Arc::new(channels),
            )))
        }
    }
}

#[inline]
fn sanitize_sample(sample: f32) -> f32 {
    if sample.is_finite() {
        sample.clamp(-16.0, 16.0)
    } else {
        0.0
    }
}

pub(crate) fn compute_waveform_peaks(left: &[f32], right: &[f32]) -> Vec<(f32, f32)> {
    let total_frames = left.len().min(right.len());
    if total_frames == 0 {
        return Vec::new();
    }

    let target_bins = (total_frames / 128)
        .clamp(MIN_WAVEFORM_PEAKS, MAX_WAVEFORM_PEAKS)
        .min(total_frames);
    let mut peaks = Vec::with_capacity(target_bins);

    for bin in 0..target_bins {
        let start = (bin * total_frames) / target_bins;
        let end = (((bin + 1) * total_frames) / target_bins)
            .max(start + 1)
            .min(total_frames);
        let mut lo = f32::INFINITY;
        let mut hi = f32::NEG_INFINITY;
        for i in start..end {
            let mono = 0.5 * (left[i] + right[i]);
            lo = lo.min(mono);
            hi = hi.max(mono);
        }
        peaks.push((lo, hi));
    }
    peaks
}

#[derive(Debug)]
struct CachedTempoAudio {
    request: crate::TempoClipRender,
    result: Result<Arc<DecodedAudio>, String>,
    /// LRU stamp from [`AudioBufferCache::clock`].
    last_used: AtomicU64,
}

/// A decoded source file plus its LRU stamp.
#[derive(Debug)]
struct CachedAudio {
    buffer: Arc<DecodedAudio>,
    /// LRU stamp from [`AudioBufferCache::clock`].
    last_used: AtomicU64,
}

/// Default global byte budget for [`AudioBufferCache`] (512 MiB).
pub const DEFAULT_CACHE_MAX_BYTES: usize = 512 * 1024 * 1024;

/// One eviction candidate: a decoded source or a tempo render.
#[derive(Clone, Copy)]
enum CacheSlot<'a> {
    Entry(&'a Path),
    Tempo((u64, u64)),
}

fn tempo_bytes(entry: &CachedTempoAudio) -> usize {
    entry
        .result
        .as_ref()
        .map_or(0, |buffer| buffer.approx_bytes())
}

/// Canonical cache iteration for each cycle's stretch: cycles whose
/// `(source_start, spans)` are identical share the first such cycle's
/// `iter_index`. Used identically by `pending_tempo_renders` (which jobs
/// to queue) and `build_schedule_for` (which cache entry to read), so a
/// queued job's cache key always matches the key later cycles look up —
/// even when cycle 0 is unstretched and the first stretch is cycle 1.
fn canonical_tempo_iters(requests: &[Option<crate::TempoClipRender>]) -> Vec<u64> {
    canonical_iters_by_key(requests.iter().map(|request| {
        request.as_ref().map(|request| {
            (
                request.source_start(),
                request.spans.as_slice(),
                request.stretch_mode,
                request.pitch_semitones.to_bits(),
            )
        })
    }))
}

/// For each iteration, the index of the first iteration with an equal key
/// (itself when it is the first, or when it has no key). One hash lookup
/// per iteration: a looped clip under a changing tempo can have thousands
/// of distinct cycles, and the former scan over every earlier cycle made
/// each schedule rebuild quadratic in the loop count.
fn canonical_iters_by_key<K: std::hash::Hash + Eq>(
    keys: impl Iterator<Item = Option<K>>,
) -> Vec<u64> {
    let mut first_seen: HashMap<K, u64> = HashMap::new();
    keys.enumerate()
        .map(|(iter, key)| match key {
            None => iter as u64,
            Some(key) => *first_seen.entry(key).or_insert(iter as u64),
        })
        .collect()
}

/// A clip's source file that could not be loaded.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MissingMedia {
    /// The clip's file path exactly as the project stores it (for relinking).
    pub path: String,
    /// Why it could not be loaded.
    pub reason: String,
}

impl std::fmt::Display for MissingMedia {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.path, self.reason)
    }
}

/// UI/export cache mapping file paths on disk to shared immutable [`DecodedAudio`] buffers,
/// and caching failed paths so `build_schedule` never probes missing files repeatedly at 60 fps.
///
/// Resident PCM (decoded sources plus tempo renders) is kept under a global
/// byte budget by least-recently-used eviction. Eviction never drops a
/// buffer someone else still holds (`Arc::strong_count > 1`, e.g. an active
/// schedule), nor media/tempo renders of the project last passed to
/// [`Self::retain_project_media`]: evicting those would only make the UI
/// decode them again in a loop.
#[derive(Debug)]
pub struct AudioBufferCache {
    entries: HashMap<PathBuf, CachedAudio>,
    failed: HashMap<PathBuf, String>,
    tempo_audio: HashMap<(u64, u64), CachedTempoAudio>,
    max_bytes: usize,
    clock: AtomicU64,
    /// Media paths of the project last passed to `retain_project_media`.
    project_paths: HashSet<PathBuf>,
    /// Tempo-following clip ids of that project.
    project_tempo_clips: HashSet<u64>,
}

impl Default for AudioBufferCache {
    fn default() -> Self {
        Self::with_max_bytes(DEFAULT_CACHE_MAX_BYTES)
    }
}

impl AudioBufferCache {
    /// An empty cache with a resident-byte budget of `max_bytes`.
    #[must_use]
    pub fn with_max_bytes(max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            failed: HashMap::new(),
            tempo_audio: HashMap::new(),
            max_bytes,
            clock: AtomicU64::new(0),
            project_paths: HashSet::new(),
            project_tempo_clips: HashSet::new(),
        }
    }

    /// The resident-byte budget.
    #[must_use]
    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    /// Changes the budget and immediately evicts down to it.
    pub fn set_max_bytes(&mut self, max_bytes: usize) {
        self.max_bytes = max_bytes;
        self.evict_to_budget();
    }

    /// Bytes held by decoded sources plus successful tempo renders.
    #[must_use]
    pub fn resident_bytes(&self) -> usize {
        let entries: usize = self
            .entries
            .values()
            .map(|entry| entry.buffer.approx_bytes())
            .sum();
        let tempo: usize = self.tempo_audio.values().map(tempo_bytes).sum();
        entries + tempo
    }

    /// Marks an item as just used (relaxed atomics keep `&self` readers cheap).
    fn touch(&self, stamp: &AtomicU64) {
        stamp.store(
            self.clock.fetch_add(1, Ordering::Relaxed) + 1,
            Ordering::Relaxed,
        );
    }

    fn stamp(&self) -> AtomicU64 {
        let stamp = AtomicU64::new(0);
        self.touch(&stamp);
        stamp
    }

    /// Evicts least-recently-used, unreferenced buffers until the cache fits
    /// its budget (or nothing evictable remains).
    pub fn evict_to_budget(&mut self) {
        self.evict_inner(None, None);
    }

    /// Like [`Self::evict_to_budget`], but never evicts a path in `keep_paths`.
    pub fn evict_to_budget_preserving(&mut self, keep_paths: &HashSet<PathBuf>) {
        self.evict_inner(Some(keep_paths), None);
    }

    /// LRU eviction loop. `just_added` is the slot whose insertion triggered
    /// it: never evicted here, so a single item larger than the budget stays
    /// usable instead of being dropped (and re-decoded) straight away.
    fn evict_inner(
        &mut self,
        keep_paths: Option<&HashSet<PathBuf>>,
        just_added: Option<CacheSlot<'_>>,
    ) {
        let mut resident = self.resident_bytes();
        while resident > self.max_bytes {
            let entry_candidates = self
                .entries
                .iter()
                .filter(|(path, entry)| {
                    // Memory-mapped entries stay evictable even when the
                    // project pins them: unmapping is cheap and re-mapping
                    // reuses the temp files, unlike a heap re-decode.
                    Arc::strong_count(&entry.buffer) == 1
                        && (!self.project_paths.contains(*path) || entry.buffer.is_mapped())
                        && keep_paths.is_none_or(|keep| !keep.contains(*path))
                        && !matches!(just_added, Some(CacheSlot::Entry(added)) if added == path.as_path())
                })
                .map(|(path, entry)| {
                    (
                        entry.last_used.load(Ordering::Relaxed),
                        CacheSlot::Entry(path.as_path()),
                    )
                });
            // Dropping a tempo render also drops its `request.source` clone,
            // which can make that source evictable on the next pass.
            let tempo_candidates = self
                .tempo_audio
                .iter()
                .filter(|(key, entry)| {
                    let unreferenced = match &entry.result {
                        Ok(buffer) => Arc::strong_count(buffer) == 1,
                        Err(_) => true,
                    };
                    unreferenced
                        && !self.project_tempo_clips.contains(&key.0)
                        && !matches!(just_added, Some(CacheSlot::Tempo(added)) if added == **key)
                })
                .map(|(key, entry)| {
                    (
                        entry.last_used.load(Ordering::Relaxed),
                        CacheSlot::Tempo(*key),
                    )
                });
            let Some((_, victim)) = entry_candidates
                .chain(tempo_candidates)
                .min_by_key(|(stamp, _)| *stamp)
            else {
                // Everything left is pinned or protected.
                break;
            };
            let freed = match victim {
                CacheSlot::Entry(path) => {
                    let path = path.to_path_buf();
                    self.entries
                        .remove(&path)
                        .map_or(0, |entry| entry.buffer.approx_bytes())
                }
                CacheSlot::Tempo(key) => self
                    .tempo_audio
                    .remove(&key)
                    .map_or(0, |entry| tempo_bytes(&entry)),
            };
            resident = resident.saturating_sub(freed);
        }
    }

    /// Returns the current render job if the cache has no matching result.
    pub fn pending_tempo_render(
        &self,
        clip: &daw_core::AudioClip,
        tempo: &daw_core::TempoMap,
    ) -> Option<crate::TempoClipRender> {
        self.pending_tempo_renders(clip, tempo).into_iter().next()
    }

    /// All render jobs (one per distinct loop-cycle stretch) the cache has
    /// no matching result for. Cycles sharing identical spans reuse the
    /// first cycle's render, so constant-tempo loops stay one job.
    pub fn pending_tempo_renders(
        &self,
        clip: &daw_core::AudioClip,
        tempo: &daw_core::TempoMap,
    ) -> Vec<crate::TempoClipRender> {
        let Some(source) = self.entries.get(Path::new(&clip.file_path)) else {
            return Vec::new();
        };
        self.touch(&source.last_used);
        let source = &source.buffer;
        // An unlooped clip may still carry a stale loop cycle from when it
        // was looped; its one scheduled window is the full length.
        let cycle = if clip.looped {
            clip.loop_cycle_ticks().max(1)
        } else {
            clip.length_ticks.max(1)
        };
        let iterations = if clip.looped {
            clip.length_ticks
                .div_ceil(cycle)
                .clamp(1, daw_core::MAX_LOOP_ITERATIONS_PER_CLIP)
        } else {
            1
        };
        let mut requests: Vec<Option<crate::TempoClipRender>> = Vec::new();
        for iter in 0..iterations {
            let iter_start = clip.start_tick.saturating_add(iter.saturating_mul(cycle));
            let iter_end = iter_start.saturating_add(cycle).min(clip.end_tick());
            if iter_end <= iter_start {
                break;
            }
            requests.push(crate::TempoClipRender::for_cycle(
                clip, tempo, source, iter_start, iter_end,
            ));
        }
        let canonical = canonical_tempo_iters(&requests);
        let mut pending = Vec::new();
        for (iter, request) in requests.into_iter().enumerate() {
            let Some(request) = request else { continue };
            // Only the canonical (first) cycle of each distinct stretch
            // needs a render; later identical cycles reuse its cache entry.
            if request.iter_index != canonical[iter] {
                continue;
            }
            if self.cached_tempo_audio(&request).is_none() {
                pending.push(request);
            }
        }
        pending
    }

    fn cached_tempo_audio(
        &self,
        request: &crate::TempoClipRender,
    ) -> Option<&Result<Arc<DecodedAudio>, String>> {
        let entry = self
            .tempo_audio
            .get(&(request.clip_id, request.iter_index))
            .filter(|entry| entry.request.matches(request))?;
        self.touch(&entry.last_used);
        Some(&entry.result)
    }

    /// Any cached result for a clip (the stale-stretch fallback while a
    /// new render is in flight), preferring the requested iteration.
    fn any_cached_tempo_audio(
        &self,
        request: &crate::TempoClipRender,
    ) -> Option<&Result<Arc<DecodedAudio>, String>> {
        self.cached_tempo_audio(request).or_else(|| {
            let entry = self.tempo_audio.get(&(request.clip_id, 0))?;
            self.touch(&entry.last_used);
            Some(&entry.result)
        })
    }

    pub fn cache_tempo_audio(
        &mut self,
        request: crate::TempoClipRender,
        result: Result<Arc<DecodedAudio>, String>,
    ) {
        let key = (request.clip_id, request.iter_index);
        let last_used = self.stamp();
        self.tempo_audio.insert(
            key,
            CachedTempoAudio {
                request,
                result,
                last_used,
            },
        );
        self.evict_inner(None, Some(CacheSlot::Tempo(key)));
    }

    /// Returns a cached buffer if already loaded (never performs disk I/O).
    #[must_use]
    pub fn get_cached(&self, path: &Path) -> Option<&Arc<DecodedAudio>> {
        let entry = self.entries.get(path)?;
        self.touch(&entry.last_used);
        Some(&entry.buffer)
    }

    /// Returns the cached failure reason for `path` if a prior load failed.
    #[must_use]
    pub fn cached_failure(&self, path: &Path) -> Option<&str> {
        self.failed.get(path).map(String::as_str)
    }

    /// Inserts an already-decoded buffer under `path`, clearing any prior cached failure.
    pub fn insert(&mut self, path: impl Into<PathBuf>, buffer: Arc<DecodedAudio>) {
        let path = path.into();
        self.failed.remove(&path);
        let last_used = self.stamp();
        self.entries
            .insert(path.clone(), CachedAudio { buffer, last_used });
        self.evict_inner(None, Some(CacheSlot::Entry(&path)));
    }

    pub fn record_failure(&mut self, path: PathBuf, error: String) {
        self.failed.insert(path, error);
    }

    /// Returns a cached [`DecodedAudio`] handle or decodes the file from `path`.
    ///
    /// Records decode/I/O errors in `failed` and clears `failed` on success.
    pub fn load_or_get(&mut self, path: &Path) -> Result<Arc<DecodedAudio>, AudioDecodeError> {
        if let Some(existing) = self.entries.get(path) {
            self.touch(&existing.last_used);
            return Ok(Arc::clone(&existing.buffer));
        }
        match decode_audio_file(path) {
            Ok(decoded) => {
                self.failed.remove(path);
                let last_used = self.stamp();
                self.entries.insert(
                    path.to_path_buf(),
                    CachedAudio {
                        buffer: Arc::clone(&decoded),
                        last_used,
                    },
                );
                self.evict_inner(None, Some(CacheSlot::Entry(path)));
                Ok(decoded)
            }
            Err(err) => {
                self.failed.insert(path.to_path_buf(), err.to_string());
                Err(err)
            }
        }
    }

    /// Clears any cached failure for `path` and retries loading from disk.
    pub fn retry_path(&mut self, path: &Path) -> Result<Arc<DecodedAudio>, AudioDecodeError> {
        self.entries.remove(path);
        self.failed.remove(path);
        self.load_or_get(path)
    }

    /// Retains only media referenced by the current project.
    pub fn retain_project_media(&mut self, project: &Project) {
        self.retain_project_media_in(project, None);
    }

    /// [`Self::retain_project_media`] with the project directory, so a
    /// project-relative sample reference (`"Media/kick.wav"`) keeps the
    /// absolute cache entry the loader actually decoded.
    pub fn retain_project_media_in(&mut self, project: &Project, base: Option<&Path>) {
        // Sampler/drum rack sample files stay cached too: the mount
        // expands them and the device chain draws their waveforms.
        let sample_paths = crate::sample_refs::project_sample_paths(project);
        let mut paths: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
        for path in project
            .tracks
            .iter()
            .flat_map(|t| t.all_media_paths())
            .chain(sample_paths.iter().map(String::as_str))
        {
            let path = Path::new(path);
            paths.insert(path.to_path_buf());
            if path.is_relative()
                && let Some(base) = base
            {
                paths.insert(base.join(path));
            }
        }
        self.entries
            .retain(|path, _| paths.contains(path.as_path()));
        self.failed.retain(|path, _| paths.contains(path.as_path()));
        let follows = project
            .tracks
            .iter()
            .flat_map(|t| t.media_clips())
            // Warped clips render through the tempo cache too: evicting
            // their entries here loops sync -> re-stretch -> silence.
            .filter(|clip| {
                clip.follow_tempo || !clip.warp_markers.is_empty() || clip.has_pitch_shift()
            })
            .map(|clip| clip.id)
            .collect::<std::collections::HashSet<_>>();
        self.tempo_audio.retain(|(id, _), _| follows.contains(id));
        // Everything this project references is protected from budget
        // eviction: the UI would immediately re-decode/re-render it.
        self.project_paths = paths;
        self.project_tempo_clips = follows;
    }

    /// Clears all cached missing/failed path entries (e.g., when opening a project).
    pub fn clear_failures(&mut self) {
        self.failed.clear();
    }

    /// Resolves every track `AudioClip` in `project` into an [`AudioClipSchedule`] snapshot,
    /// returning `(schedule, warnings)` for any missing or unreadable files.
    ///
    /// Paths that already failed previously are served from `failed` without re-opening disk files.
    pub fn build_schedule(&mut self, project: &Project) -> (AudioClipSchedule, Vec<MissingMedia>) {
        self.build_schedule_for(project, |_, _| true, true)
    }

    pub fn build_export_schedule(
        &mut self,
        project: &Project,
        start_tick: u64,
        end_tick: u64,
    ) -> (AudioClipSchedule, Vec<MissingMedia>) {
        let any_solo = project
            .tracks
            .iter()
            .take(MAX_TRACKS)
            .any(|track| track.solo && !track.is_return());
        self.build_schedule_for(
            project,
            |track, clip| {
                !track.muted
                    && (!any_solo
                        || track.is_return()
                        || daw_core::Track::solo_audible(track, &project.tracks))
                    && clip.gain > 0.0
                    && clip.start_tick < end_tick
                    && clip.start_tick.saturating_add(clip.length_ticks) > start_tick
            },
            true,
        )
    }

    /// Stem renders: resolve only the audible closure's clips, so an
    /// unselected track's missing media cannot fail the range.
    pub(crate) fn build_export_schedule_for_tracks(
        &mut self,
        project: &Project,
        start_tick: u64,
        end_tick: u64,
        tracks: &[u64],
    ) -> (AudioClipSchedule, Vec<MissingMedia>) {
        self.build_schedule_for(
            project,
            |track, clip| {
                tracks.contains(&track.id)
                    && clip.gain > 0.0
                    && clip.start_tick < end_tick
                    && clip.start_tick.saturating_add(clip.length_ticks) > start_tick
            },
            true,
        )
    }

    /// Builds a schedule using only media already resolved by the loader.
    pub fn build_cached_schedule(
        &mut self,
        project: &Project,
    ) -> (AudioClipSchedule, Vec<MissingMedia>) {
        self.build_schedule_for(project, |_, _| true, false)
    }

    fn build_schedule_for(
        &mut self,
        project: &Project,
        include: impl Fn(&daw_core::Track, &daw_core::AudioClip) -> bool,
        decode: bool,
    ) -> (AudioClipSchedule, Vec<MissingMedia>) {
        let mut clips = Vec::new();
        let mut warnings = Vec::new();
        let tempo = project.tempo_map();

        for track in project.tracks.iter().take(MAX_TRACKS) {
            if clips.len() >= daw_core::MAX_SCHEDULED_AUDIO_CLIPS {
                break;
            }
            for clip in track.playback_audio_clips() {
                if clip.muted || !include(track, clip) {
                    continue;
                }
                // Do not build a per-clip request list larger than the
                // remaining global schedule budget: an oversized (recovered)
                // project must fail soft, never allocate an unbounded Vec.
                let remaining = daw_core::MAX_SCHEDULED_AUDIO_CLIPS.saturating_sub(clips.len());
                if remaining == 0 {
                    break;
                }
                let path = Path::new(&clip.file_path);
                let source = if let Some(source) = self.entries.get(path) {
                    self.touch(&source.last_used);
                    Ok(Arc::clone(&source.buffer))
                } else if let Some(error) = self.failed.get(path) {
                    Err(error.clone())
                } else if decode {
                    self.load_or_get(path).map_err(|error| error.to_string())
                } else {
                    continue;
                };
                match source {
                    Ok(source) => {
                        // Looped clips expand into one scheduled entry per
                        // cycle; each cycle renders against its own tempo
                        // window (a tempo point in a later cycle changes
                        // that cycle's length). Cycles whose stretch spans
                        // match the first cycle reuse its cached render.
                        // Edge fades only apply on first/last iteration.
                        // An unlooped clip may still carry a stale loop
                        // cycle from when it was looped; its one scheduled
                        // window is the full length, not that cycle.
                        let cycle = if clip.looped {
                            clip.loop_cycle_ticks().max(1)
                        } else {
                            clip.length_ticks.max(1)
                        };
                        let iterations = if clip.looped {
                            clip.length_ticks
                                .div_ceil(cycle)
                                .clamp(1, daw_core::MAX_LOOP_ITERATIONS_PER_CLIP)
                                .min(remaining as u64)
                        } else {
                            1
                        };
                        let mut requests: Vec<Option<crate::TempoClipRender>> = Vec::new();
                        for iter in 0..iterations {
                            let iter_start =
                                clip.start_tick.saturating_add(iter.saturating_mul(cycle));
                            let iter_end = iter_start.saturating_add(cycle).min(clip.end_tick());
                            if iter_end <= iter_start {
                                break;
                            }
                            requests.push(crate::TempoClipRender::for_cycle(
                                clip, &tempo, &source, iter_start, iter_end,
                            ));
                        }
                        let canonical_iters = canonical_tempo_iters(&requests);
                        let iteration_count = requests.len();
                        let mut added = 0usize;
                        let mut first_error: Option<String> = None;
                        for (iter, request) in requests.into_iter().enumerate() {
                            if clips.len() >= daw_core::MAX_SCHEDULED_AUDIO_CLIPS {
                                break;
                            }
                            let start_tick = clip
                                .start_tick
                                .saturating_add((iter as u64).saturating_mul(cycle));
                            let end_tick = start_tick.saturating_add(cycle).min(clip.end_tick());
                            if end_tick <= start_tick {
                                break;
                            }
                            let (buffer, offset_secs, playback_rate) = match request {
                                None => {
                                    let offset = if clip.looped {
                                        let phase = start_tick - clip.start_tick;
                                        let in_cycle = phase % cycle;
                                        clip.source_secs_at_cycle_offset(in_cycle, &tempo)
                                    } else {
                                        clip.offset_secs
                                    };
                                    // Repitch has no offline render when the
                                    // cycle does not cross a tempo change:
                                    // the schedule carries the rate directly.
                                    let rate = if clip.stretch_mode
                                        == daw_core::StretchMode::Repitch
                                    {
                                        let pitch_ratio = 2.0_f64
                                            .powf(f64::from(clip.total_pitch_semitones()) / 12.0);
                                        let tempo_ratio = if clip.follow_tempo {
                                            let target_secs = (tempo.tick_to_seconds(end_tick)
                                                - tempo.tick_to_seconds(start_tick))
                                            .max(1e-6);
                                            let src_secs = clip.source_duration_secs(&tempo)
                                                * ((end_tick - start_tick) as f64
                                                    / cycle.max(1) as f64);
                                            (src_secs / target_secs).clamp(0.25, 4.0)
                                        } else {
                                            1.0
                                        };
                                        (pitch_ratio * tempo_ratio).clamp(0.125, 8.0)
                                    } else {
                                        1.0
                                    };
                                    (Arc::clone(&source), offset, rate)
                                }
                                Some(request) => {
                                    let effective_iter = canonical_iters[iter];
                                    let mut cache_request = request.clone();
                                    cache_request.iter_index = effective_iter;
                                    let rendered = if let Some(cached) =
                                        self.cached_tempo_audio(&cache_request)
                                    {
                                        cached.clone()
                                    } else if decode {
                                        let result =
                                            request.render().map_err(|error| error.to_string());
                                        self.cache_tempo_audio(cache_request, result.clone());
                                        result
                                    } else if let Some(Ok(stale)) =
                                        self.any_cached_tempo_audio(&cache_request).cloned()
                                    {
                                        // The stretch for the new tempo is still rendering
                                        // (e.g. while the tempo is dragged): keep playing
                                        // the previous stretch rather than dropping the
                                        // clip to silence.
                                        Ok(Arc::clone(&stale))
                                    } else {
                                        continue;
                                    };
                                    match rendered {
                                        Ok(buffer) => (buffer, 0.0, 1.0),
                                        Err(error) => {
                                            first_error.get_or_insert(error);
                                            continue;
                                        }
                                    }
                                }
                            };
                            clips.push(ScheduledAudioClip {
                                track_id: track.id,
                                clip_id: clip.id,
                                start_tick,
                                end_tick,
                                offset_secs,
                                gain: clip.gain,
                                fade_in_ticks: if iter == 0 { clip.fade_in_ticks } else { 0 },
                                fade_out_ticks: if iter + 1 == iteration_count {
                                    clip.fade_out_ticks
                                } else {
                                    0
                                },
                                fade_in_curve: clip.fade_in_curve,
                                fade_out_curve: clip.fade_out_curve,
                                playback_rate,
                                buffer,
                            });
                            added += 1;
                        }
                        if added == 0
                            && let Some(error) = first_error
                            && !warnings
                                .iter()
                                .any(|w: &MissingMedia| w.path == clip.file_path)
                        {
                            warnings.push(MissingMedia {
                                path: clip.file_path.clone(),
                                reason: error,
                            });
                        }
                    }
                    Err(error) => {
                        if !warnings
                            .iter()
                            .any(|w: &MissingMedia| w.path == clip.file_path)
                        {
                            warnings.push(MissingMedia {
                                path: clip.file_path.clone(),
                                reason: error.to_string(),
                            });
                        }
                    }
                }
            }
        }

        // Automatic equal-power crossfades: overlapping neighbors on a track
        // fade across their whole overlap (computed here, off the audio
        // thread, so playback itself does no extra work). A longer explicit
        // fade keeps its own curve; an auto-extended fade uses EqualPower.
        clips.sort_by_key(|clip| (clip.track_id, clip.start_tick, clip.clip_id));
        for index in 0..clips.len().saturating_sub(1) {
            let (a_end, b_start, b_end, same_track) = {
                let a = &clips[index];
                let b = &clips[index + 1];
                (
                    a.end_tick,
                    b.start_tick,
                    b.end_tick,
                    a.track_id == b.track_id,
                )
            };
            if !same_track || a_end <= b_start {
                continue;
            }
            let a_start = clips[index].start_tick;
            if b_start <= a_start || a_end >= b_end {
                continue;
            }
            let overlap = a_end - b_start;
            if overlap > clips[index].fade_out_ticks {
                clips[index].fade_out_ticks = overlap;
                clips[index].fade_out_curve = daw_core::FadeCurve::EqualPower;
            }
            if overlap > clips[index + 1].fade_in_ticks {
                clips[index + 1].fade_in_ticks = overlap;
                clips[index + 1].fade_in_curve = daw_core::FadeCurve::EqualPower;
            }
        }

        (AudioClipSchedule { clips }, warnings)
    }
}

#[cfg(test)]
mod tests {
    use core::f32::consts::TAU;

    use super::*;

    fn make_test_wav_bytes(sr: u32, frames: usize) -> Vec<u8> {
        let mut wav_bytes = Vec::new();
        let cursor = Cursor::new(&mut wav_bytes);
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: sr,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::new(cursor, spec).unwrap();
        for i in 0..frames {
            let phase = (i as f32) * 440.0 / (sr as f32);
            let s = (phase * TAU).sin() * 0.5;
            let sample = (s * f32::from(i16::MAX)).round() as i16;
            writer.write_sample(sample).unwrap();
            writer.write_sample(-sample).unwrap();
        }
        writer.finalize().unwrap();
        wav_bytes
    }

    #[test]
    fn tempo_following_clip_keeps_playing_while_its_new_stretch_renders() {
        let path =
            std::env::temp_dir().join(format!("overdaw_follow_tempo_{}.wav", std::process::id()));
        std::fs::write(&path, make_test_wav_bytes(8_000, 8_000)).unwrap();
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let clip = project
            .add_audio_clip(track, "clip", path.to_string_lossy(), 0, 1_920)
            .unwrap();
        let tempo = project.tempo_map();
        project
            .audio_clip_mut(track, clip)
            .unwrap()
            .set_follow_tempo(true, &tempo);
        project.transport.bpm += 10.0;
        let mut cache = AudioBufferCache::default();
        let (first, _) = cache.build_schedule(&project);
        project.transport.bpm += 20.0;
        let (during_drag, _) = cache.build_cached_schedule(&project);
        let _ = std::fs::remove_file(&path);
        assert_eq!(first.clips.len(), 1);
        assert_eq!(
            during_drag.clips.len(),
            1,
            "not silenced while re-stretching"
        );
    }

    #[test]
    fn warped_clip_without_follow_tempo_keeps_its_tempo_cache_entry() {
        // Regression test (audit #2 / test #2): warped clips render through
        // the tempo cache even with follow_tempo off, so retain must not
        // evict them (that looped re-stretch -> silence on every sync).
        let path = std::env::temp_dir().join(format!("overdaw_warped_{}.wav", std::process::id()));
        std::fs::write(&path, make_test_wav_bytes(8_000, 8_000)).unwrap();
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let clip = project
            .add_audio_clip(track, "clip", path.to_string_lossy(), 0, 1_920)
            .unwrap();
        let ac = project.audio_clip_mut(track, clip).unwrap();
        assert!(!ac.follow_tempo);
        ac.warp_markers = vec![
            daw_core::WarpMarker {
                source_secs: 0.0,
                offset_ticks: 0,
            },
            daw_core::WarpMarker {
                source_secs: 0.5,
                offset_ticks: 960,
            },
        ];
        let mut cache = AudioBufferCache::default();
        let (first, _) = cache.build_schedule(&project);
        assert_eq!(first.clips.len(), 1, "warped clip should render initially");
        cache.retain_project_media(&project);
        let (cached, _) = cache.build_cached_schedule(&project);
        let _ = std::fs::remove_file(&path);
        assert_eq!(
            cached.clips.len(),
            1,
            "warped clip evicted from tempo cache"
        );
    }

    #[test]
    fn overlapping_audio_clips_receive_matching_crossfade_spans() {
        let path =
            std::env::temp_dir().join(format!("overdaw_auto_crossfade_{}.wav", std::process::id()));
        std::fs::write(&path, make_test_wav_bytes(8_000, 8_000)).unwrap();
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let a = project
            .add_audio_clip(track, "A", path.to_string_lossy(), 0, 1_920)
            .unwrap();
        let b = project
            .add_audio_clip(track, "B", path.to_string_lossy(), 1_440, 1_920)
            .unwrap();
        let c = project
            .add_audio_clip(track, "C", path.to_string_lossy(), 3_360, 960)
            .unwrap();
        // B asks for a Linear fade-in of 0: the auto crossfade overrides both.
        project.audio_clip_mut(track, b).unwrap().fade_in_curve = daw_core::FadeCurve::Linear;

        let (schedule, warnings) = AudioBufferCache::default().build_schedule(&project);
        assert!(warnings.is_empty(), "{warnings:?}");
        let by_id = |id: u64| {
            schedule
                .clips
                .iter()
                .find(|clip| clip.clip_id == id)
                .expect("clip scheduled")
        };
        // Overlap is [1440, 1920) = 480 ticks on both sides, equal power.
        assert_eq!(by_id(a).fade_out_ticks, 480);
        assert_eq!(by_id(a).fade_out_curve, daw_core::FadeCurve::EqualPower);
        assert_eq!(by_id(b).fade_in_ticks, 480);
        assert_eq!(by_id(b).fade_in_curve, daw_core::FadeCurve::EqualPower);
        // Contiguous (touching, not overlapping) clips get no auto fade.
        assert_eq!(by_id(c).fade_in_ticks, 0);
        assert_eq!(by_id(b).fade_out_ticks, 0);

        // A longer explicit fade keeps its length and curve.
        let clip_a = project.audio_clip_mut(track, a).unwrap();
        clip_a.fade_out_ticks = 960;
        clip_a.fade_out_curve = daw_core::FadeCurve::SmoothS;
        let (schedule, _) = AudioBufferCache::default().build_schedule(&project);
        let a_sched = schedule
            .clips
            .iter()
            .find(|clip| clip.clip_id == a)
            .unwrap();
        assert_eq!(a_sched.fade_out_ticks, 960);
        assert_eq!(a_sched.fade_out_curve, daw_core::FadeCurve::SmoothS);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn looped_audio_clip_expands_to_one_scheduled_entry_per_cycle() {
        let path = std::env::temp_dir().join(format!("overdaw_looped_{}.wav", std::process::id()));
        std::fs::write(&path, make_test_wav_bytes(8_000, 8_000)).unwrap();
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let clip = project
            .add_audio_clip(track, "Loop", path.to_string_lossy(), 0, 1_920)
            .unwrap();
        let ac = project.audio_clip_mut(track, clip).unwrap();
        ac.fade_in_ticks = 240;
        ac.fade_out_ticks = 240;
        assert!(project.set_audio_clip_looped(track, clip, true));
        project
            .audio_clip_mut(track, clip)
            .unwrap()
            .loop_length_ticks = Some(960);

        let (schedule, warnings) = AudioBufferCache::default().build_schedule(&project);
        let _ = std::fs::remove_file(&path);
        assert!(warnings.is_empty(), "{warnings:?}");
        let entries: Vec<_> = schedule
            .clips
            .iter()
            .filter(|c| c.clip_id == clip)
            .collect();
        assert_eq!(entries.len(), 2);
        assert_eq!((entries[0].start_tick, entries[0].end_tick), (0, 960));
        assert_eq!((entries[1].start_tick, entries[1].end_tick), (960, 1_920));
        // Edge fades only on the outer iterations.
        assert_eq!(
            (entries[0].fade_in_ticks, entries[0].fade_out_ticks),
            (240, 0)
        );
        assert_eq!(
            (entries[1].fade_in_ticks, entries[1].fade_out_ticks),
            (0, 240)
        );
    }

    #[test]
    fn soloing_a_return_track_keeps_audio_clips_in_the_export() {
        let path =
            std::env::temp_dir().join(format!("overdaw_return_solo_{}.wav", std::process::id()));
        std::fs::write(&path, make_test_wav_bytes(8_000, 800)).unwrap();
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project
            .add_audio_clip(track, "clip", path.to_string_lossy(), 0, 480)
            .unwrap();
        let ret = project.add_return_track("Return").unwrap();
        project.track_mut(ret).unwrap().solo = true;
        let (schedule, warnings) =
            AudioBufferCache::default().build_export_schedule(&project, 0, 3_840);
        let _ = std::fs::remove_file(&path);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(
            schedule.clips.len(),
            1,
            "a soloed return does not mute the tracks"
        );
    }

    #[test]
    fn decode_audio_bytes_and_file_extract_stereo_samples_and_peaks() {
        let sr = 44_100_u32;
        let frames = 8_820_usize; // 0.2 seconds
        let wav_bytes = make_test_wav_bytes(sr, frames);

        let decoded = decode_audio_bytes(wav_bytes.clone(), Some("wav")).unwrap();
        assert_eq!(decoded.sample_rate, sr);
        assert_eq!(decoded.frame_count(), frames);
        assert!(decoded.left_slice().iter().all(|s| s.is_finite()));
        assert!(decoded.right_slice().iter().all(|s| s.is_finite()));
        assert!(!decoded.peaks.is_empty());
        assert!((decoded.duration_secs() - 0.2).abs() < 1e-6);

        // Verify disk round-trip + cache reuse as well.
        let tmp_path =
            std::env::temp_dir().join(format!("overdaw_decode_test_{}.wav", std::process::id()));
        std::fs::write(&tmp_path, &wav_bytes).unwrap();
        let file_decoded = decode_audio_file(&tmp_path).unwrap();
        assert_eq!(file_decoded.frame_count(), frames);

        let mut cache = AudioBufferCache::default();
        let cached_1 = cache.load_or_get(&tmp_path).unwrap();
        let cached_2 = cache.load_or_get(&tmp_path).unwrap();
        assert!(Arc::ptr_eq(&cached_1, &cached_2));

        let _ = std::fs::remove_file(&tmp_path);
    }

    #[test]
    fn long_file_decodes_memory_mapped_and_small_file_stays_heap() {
        let sr = 8_000_u32;
        let frames = 9_000_000_usize; // > mapped threshold, ~72 MiB decoded
        let path =
            std::env::temp_dir().join(format!("overdaw_mapped_decode_{}.wav", std::process::id()));
        std::fs::write(&path, make_test_wav_bytes(sr, frames)).unwrap();

        let decoded = decode_audio_file(&path).unwrap();
        assert!(decoded.is_mapped(), "long clip must be memory-mapped");
        assert_eq!(decoded.frame_count(), frames);
        assert_eq!(decoded.sample_rate, sr);
        for &i in &[0_usize, 12_345, frames - 1] {
            let expected = ((i as f32) * 440.0 / (sr as f32) * TAU).sin() * 0.5;
            let got = decoded.left_slice()[i];
            assert!(
                (got - expected).abs() < 0.01,
                "frame {i}: got {got}, expected ~{expected}"
            );
            let right = decoded.right_slice()[i];
            assert!(
                (right + got).abs() < 0.01,
                "frame {i} right is negated left"
            );
        }
        assert!(!decoded.peaks.is_empty());
        drop(decoded);

        // Second decode reuses the mapped temp files under the same key.
        let again = decode_audio_file(&path).unwrap();
        assert!(again.is_mapped());
        assert_eq!(again.frame_count(), frames);
        drop(again);
        let _ = std::fs::remove_file(&path);

        // Small files stay heap-owned.
        let small = decode_audio_bytes(make_test_wav_bytes(sr, 8_000), Some("wav")).unwrap();
        assert!(!small.is_mapped());
        assert_eq!(small.frame_count(), 8_000);
    }

    #[test]
    fn audio_buffer_cache_caches_missing_paths_and_recovers_on_retry_or_clear() {
        let pid = std::process::id();
        let missing_path_1 = std::env::temp_dir().join(format!("overdaw_missing_1_{pid}.wav"));
        let missing_path_2 = std::env::temp_dir().join(format!("overdaw_missing_2_{pid}.wav"));
        let _ = std::fs::remove_file(&missing_path_1);
        let _ = std::fs::remove_file(&missing_path_2);

        let mut project = Project::demo_4bar();
        let t1 = project.tracks[0].id;
        project
            .add_audio_clip(
                t1,
                "Missing 1",
                missing_path_1.to_string_lossy().into_owned(),
                0,
                1_920,
            )
            .unwrap();
        project
            .add_audio_clip(
                t1,
                "Missing 2",
                missing_path_2.to_string_lossy().into_owned(),
                1_920,
                1_920,
            )
            .unwrap();

        let mut cache = AudioBufferCache::default();

        // 1. First build_schedule records both missing files in `failed`.
        let (sched1, warnings1) = cache.build_schedule(&project);
        assert!(sched1.clips.is_empty());
        assert_eq!(warnings1.len(), 2);
        assert!(cache.cached_failure(&missing_path_1).is_some());
        assert!(cache.cached_failure(&missing_path_2).is_some());

        // 2. Write both files onto disk; a subsequent build_schedule must still skip disk I/O
        //    because both paths are cached as failed.
        let wav_bytes = make_test_wav_bytes(44_100, 4_410);
        std::fs::write(&missing_path_1, &wav_bytes).unwrap();
        std::fs::write(&missing_path_2, &wav_bytes).unwrap();

        let (sched2, warnings2) = cache.build_schedule(&project);
        assert!(sched2.clips.is_empty());
        assert_eq!(warnings2.len(), 2);

        // 3. `retry_path` recovers path 1 specifically while path 2 remains cached-failed.
        let recovered_1 = cache.retry_path(&missing_path_1).unwrap();
        assert_eq!(recovered_1.frame_count(), 4_410);
        assert!(cache.cached_failure(&missing_path_1).is_none());
        assert!(cache.cached_failure(&missing_path_2).is_some());

        let (sched3, warnings3) = cache.build_schedule(&project);
        assert_eq!(sched3.clips.len(), 1);
        assert_eq!(warnings3.len(), 1);

        // 4. `clear_failures` allows `build_schedule` to probe and load path 2 cleanly.
        cache.clear_failures();
        assert!(cache.cached_failure(&missing_path_2).is_none());
        let (sched4, warnings4) = cache.build_schedule(&project);
        assert_eq!(sched4.clips.len(), 2);
        assert!(warnings4.is_empty());

        let _ = std::fs::remove_file(&missing_path_1);
        let _ = std::fs::remove_file(&missing_path_2);
    }
    #[test]
    fn pending_tempo_renders_cover_later_identical_cycles() {
        // 3-cycle looped follow clip: cycle 0 at 120 BPM (unstretched),
        // cycles 1+2 at 60 BPM. Rendering ONLY the pending jobs must be
        // enough for build_cached_schedule (decode=false) to schedule all
        // 3 cycles, with cycles 1+2 sharing the 60 BPM stretch.
        let mut project = Project::demo_4bar();
        project.transport.bpm = 120.0;
        project.tempo_points = vec![daw_core::TempoPoint {
            tick: 1_920,
            bpm: 60.0,
        }];
        let track = project.tracks[0].id;
        let clip_id = project
            .add_audio_clip(track, "Loop", "loop.wav", 0, 5_760)
            .unwrap();
        {
            let clip = project.audio_clip_mut(track, clip_id).unwrap();
            clip.looped = true;
            clip.loop_length_ticks = Some(1_920);
            clip.set_follow_tempo(true, &daw_core::TempoMap::constant(120.0));
        }
        assert_eq!(
            project
                .audio_clip(track, clip_id)
                .unwrap()
                .source_window_secs,
            Some(1.0)
        );
        let left: Vec<f32> = (0..1_000).map(|i| (i as f32 * 0.01).sin() * 0.5).collect();
        let source = Arc::new(DecodedAudio::from_channels(
            1_000,
            left.clone(),
            left,
            Vec::new(),
        ));
        let mut cache = AudioBufferCache::default();
        cache.insert("loop.wav", Arc::clone(&source));
        let clip = project.audio_clip(track, clip_id).unwrap().clone();
        let pending = cache.pending_tempo_renders(&clip, &project.tempo_map());
        assert_eq!(
            pending.len(),
            1,
            "one distinct stretch to render: {pending:?}"
        );
        assert_eq!(pending[0].iter_index, 1);
        for job in pending {
            let result = job.render().map_err(|error| error.to_string());
            cache.cache_tempo_audio(job, result);
        }
        let (schedule, warnings) = cache.build_cached_schedule(&project);
        assert!(warnings.is_empty(), "{warnings:?}");
        let entries: Vec<_> = schedule
            .clips
            .iter()
            .filter(|c| c.clip_id == clip_id)
            .collect();
        assert_eq!(entries.len(), 3, "all cycles scheduled from cache");
        assert_eq!(
            entries[0].buffer.left_slice().len(),
            1_000,
            "cycle 0 at 120 BPM"
        );
        assert_eq!(
            entries[1].buffer.left_slice().len(),
            2_000,
            "cycle 1 at 60 BPM"
        );
        assert_eq!(
            entries[2].buffer.left_slice().len(),
            2_000,
            "cycle 2 at 60 BPM"
        );
        assert!(
            Arc::ptr_eq(&entries[1].buffer, &entries[2].buffer),
            "identical cycles share the canonical cached buffer"
        );
    }
    #[test]
    fn unlooped_clip_with_stale_loop_cycle_schedules_full_length() {
        // A clip that was looped (cycle 1,920), extended, then unlooped
        // still carries loop_length_ticks=Some(1_920) with length 3,840.
        // Scheduling must cover the full arranged length, not one cycle.
        let mut project = Project::demo_4bar();
        project.transport.bpm = 120.0;
        let track = project.tracks[0].id;
        let clip_id = project
            .add_audio_clip(track, "Unlooped", "unlooped.wav", 0, 3_840)
            .unwrap();
        {
            let clip = project.audio_clip_mut(track, clip_id).unwrap();
            clip.looped = false;
            clip.loop_length_ticks = Some(1_920);
        }
        let mut cache = AudioBufferCache::default();
        cache.insert("unlooped.wav", stereo_buffer(2_000));
        let (schedule, warnings) = cache.build_cached_schedule(&project);
        assert!(warnings.is_empty(), "{warnings:?}");
        let entries: Vec<_> = schedule
            .clips
            .iter()
            .filter(|c| c.clip_id == clip_id)
            .collect();
        assert_eq!(entries.len(), 1, "unlooped clip schedules once");
        assert_eq!(entries[0].start_tick, 0);
        assert_eq!(
            entries[0].end_tick, 3_840,
            "unlooped clip must schedule to its full length, not the stale cycle"
        );
    }

    #[test]
    fn truncated_wav_is_rejected_and_complete_wav_decodes_exactly() {
        let path = std::env::temp_dir().join(format!("overdaw_trunc_{}.wav", std::process::id()));
        std::fs::write(&path, make_test_wav_bytes(8_000, 16_000)).unwrap();
        let complete = decode_audio_file(&path).expect("complete WAV decodes");
        assert_eq!(complete.frame_count(), 16_000, "exact frame count");

        let bytes = std::fs::read(&path).unwrap();
        std::fs::write(&path, &bytes[..bytes.len() / 2]).unwrap();
        let err = decode_audio_file(&path).unwrap_err();
        assert!(
            err.to_string().contains("truncated") || matches!(err, AudioDecodeError::Io(_)),
            "mid-stream truncation must error, got: {err}"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn eof_and_stream_spec_classification() {
        // EOF short of the declared count (past priming tolerance) is
        // truncation; within tolerance (or unknown length) is clean.
        assert!(eof_is_truncated(0, Some(16_000)));
        assert!(eof_is_truncated(8_000, Some(16_000)));
        assert!(!eof_is_truncated(13_000, Some(16_000)));
        assert!(!eof_is_truncated(16_000, Some(16_000)));
        assert!(!eof_is_truncated(100, None));
        // Chained-stream compatibility: same rate/channels pass, any
        // change after the first frame is flagged.
        assert!(!stream_spec_changed(None, 48_000, 2));
        assert!(!stream_spec_changed(Some((48_000, 2)), 48_000, 2));
        assert!(stream_spec_changed(Some((48_000, 2)), 44_100, 2));
        assert!(stream_spec_changed(Some((48_000, 2)), 48_000, 1));
    }

    #[test]
    fn canonical_iterations_map_each_repeat_to_its_first_occurrence() {
        let keys = [
            Some(1),
            Some(2),
            None,
            Some(1),
            Some(3),
            Some(2),
            None,
            Some(1),
        ];
        assert_eq!(
            canonical_iters_by_key(keys.into_iter()),
            vec![0, 1, 2, 0, 4, 1, 6, 0]
        );
        // Linear even for thousands of distinct cycles (a tempo ramp).
        let many = canonical_iters_by_key((0..100_000_u64).map(Some));
        assert!(many.iter().enumerate().all(|(i, &c)| c == i as u64));
    }

    fn stereo_buffer(frames: usize) -> Arc<DecodedAudio> {
        Arc::new(DecodedAudio::from_channels(
            1_000,
            vec![0.25; frames],
            vec![-0.25; frames],
            Vec::new(),
        ))
    }

    #[test]
    fn lru_budget_evicts_the_least_recently_used_buffer() {
        let unit = stereo_buffer(1_000).approx_bytes();
        let mut cache = AudioBufferCache::with_max_bytes(2 * unit);
        cache.insert("A", stereo_buffer(1_000));
        cache.insert("B", stereo_buffer(1_000));
        assert!(cache.get_cached(Path::new("A")).is_some());
        cache.insert("C", stereo_buffer(1_000));
        assert!(cache.resident_bytes() <= cache.max_bytes());
        assert!(cache.get_cached(Path::new("B")).is_none(), "B was LRU");
        assert!(cache.get_cached(Path::new("A")).is_some());
        assert!(cache.get_cached(Path::new("C")).is_some());
    }

    #[test]
    fn lru_budget_never_evicts_pinned_buffers() {
        let unit = stereo_buffer(1_000).approx_bytes();
        let mut cache = AudioBufferCache::with_max_bytes(unit);
        let pinned = stereo_buffer(1_000);
        cache.insert("A", Arc::clone(&pinned));
        cache.insert("B", stereo_buffer(1_000));
        cache.insert("C", stereo_buffer(1_000));
        assert!(
            cache.get_cached(Path::new("B")).is_none(),
            "B evicted first"
        );
        assert!(cache.get_cached(Path::new("A")).is_some(), "A is pinned");
        assert!(cache.get_cached(Path::new("C")).is_some());
        assert!(
            cache.resident_bytes() > cache.max_bytes(),
            "pinned overshoot"
        );

        drop(pinned);
        // Make C the most recently used so A is the LRU candidate.
        assert!(cache.get_cached(Path::new("C")).is_some());
        cache.evict_to_budget();
        assert!(cache.get_cached(Path::new("A")).is_none(), "A unpinned");
        assert!(cache.get_cached(Path::new("C")).is_some());
        assert!(cache.resident_bytes() <= cache.max_bytes());
    }

    #[test]
    fn evicting_a_tempo_render_releases_its_source() {
        let mut project = Project::demo_4bar();
        project.transport.bpm = 120.0;
        let track = project.tracks[0].id;
        let clip_id = project
            .add_audio_clip(track, "S", "s.wav", 0, 1_920)
            .unwrap();
        project
            .audio_clip_mut(track, clip_id)
            .unwrap()
            .set_follow_tempo(true, &daw_core::TempoMap::constant(120.0));
        project.transport.bpm = 60.0;
        let clip = project.audio_clip(track, clip_id).unwrap().clone();

        let mut cache = AudioBufferCache::default();
        let source_bytes = stereo_buffer(1_000).approx_bytes();
        cache.insert("s.wav", stereo_buffer(1_000));
        let mut pending = cache.pending_tempo_renders(&clip, &project.tempo_map());
        assert_eq!(pending.len(), 1, "a stretch is needed at 60 BPM");
        let job = pending.remove(0);
        let rendered = job.render().unwrap();
        let render_bytes = rendered.approx_bytes();
        cache.cache_tempo_audio(job, Ok(rendered));
        assert_eq!(cache.resident_bytes(), source_bytes + render_bytes);
        // The source is newer than the render, yet pinned by the render's request.
        assert!(cache.get_cached(Path::new("s.wav")).is_some());

        cache.set_max_bytes(source_bytes + render_bytes - 1);
        assert!(cache.tempo_audio.is_empty(), "the render goes first");
        assert!(cache.get_cached(Path::new("s.wav")).is_some());

        cache.set_max_bytes(source_bytes - 1);
        assert!(
            cache.get_cached(Path::new("s.wav")).is_none(),
            "source freed"
        );
        assert_eq!(cache.resident_bytes(), 0);

        // Both in one pass: the render is evicted, then its released source.
        let mut cache = AudioBufferCache::default();
        cache.insert("s.wav", stereo_buffer(1_000));
        let job = cache
            .pending_tempo_renders(&clip, &project.tempo_map())
            .remove(0);
        let rendered = job.render().unwrap();
        cache.cache_tempo_audio(job, Ok(rendered));
        cache.set_max_bytes(source_bytes - 1);
        assert_eq!(cache.resident_bytes(), 0);
    }

    #[test]
    fn over_budget_pinned_cache_stops_evicting() {
        let mut cache = AudioBufferCache::with_max_bytes(1);
        let pinned = stereo_buffer(1_000);
        cache.insert("A", Arc::clone(&pinned));
        cache.evict_to_budget();
        assert!(cache.get_cached(Path::new("A")).is_some());
        assert!(cache.resident_bytes() > cache.max_bytes());
    }

    #[test]
    fn relative_sample_refs_survive_project_media_retention() {
        // Audit #27: the cache holds the resolved absolute path, while the
        // project stores a relative reference; retention dropped it.
        let dir = tempfile::tempdir().unwrap();
        let absolute = dir.path().join("Media").join("kick.wav");
        std::fs::create_dir_all(absolute.parent().unwrap()).unwrap();
        std::fs::write(&absolute, make_test_wav_bytes(8_000, 100)).unwrap();
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let state = crate::sample_refs::pack_sampler_ref_state(
            &[],
            &crate::sample_refs::SampleRef::whole("Media/kick.wav"),
            None,
        );
        project.track_mut(track).unwrap().clap_instrument = Some(daw_core::ClapPluginConfig {
            bundle_path: "builtin.clap".to_owned(),
            plugin_id: daw_plugins::SAMPLER_ID.to_owned(),
            plugin_name: "Sampler".to_owned(),
            state_blob: state.into(),
            ..Default::default()
        });
        let mut cache = AudioBufferCache::default();
        cache.insert(&absolute, stereo_buffer(100));
        cache.retain_project_media_in(&project, Some(dir.path()));
        assert!(
            cache.get_cached(&absolute).is_some(),
            "resolved sampler sample is retained"
        );
    }

    #[test]
    fn project_media_is_never_budget_evicted() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project
            .add_audio_clip(track, "P", "project.wav", 0, 960)
            .unwrap();
        let mut cache = AudioBufferCache::with_max_bytes(1);
        cache.retain_project_media(&project);
        cache.insert("project.wav", stereo_buffer(1_000));
        cache.insert("other.wav", stereo_buffer(1_000));
        cache.insert("third.wav", stereo_buffer(1_000));
        assert!(cache.get_cached(Path::new("project.wav")).is_some());
        assert!(cache.get_cached(Path::new("other.wav")).is_none());
    }
}
````

### FILE `crates/daw-engine/src/audio_input.rs` (880 lines, 32.9 KB)

````rust
//! Audio input capture for recording: a `cpal` input stream feeding a lock-free ring
//! buffer that the UI thread drains into a take, then writes as a WAV file.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, HostId, SampleFormat, SizedSample, StreamConfig};
use daw_core::DecodedAudio;
use rtrb::{Consumer, Producer, RingBuffer};

use crate::host::{AudioHostError, resolve_host};

/// Seconds of audio the ring buffer holds between UI drains.
const BUFFER_SECONDS: usize = 4;
/// Hardware input channels captured raw for multi-track recording.
pub const MAX_CAPTURE_CHANNELS: usize = 16;

/// Which of the input device's channels feed the stereo take.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum InputChannelMap {
    /// A stereo pair starting at the given 0-based channel (duplicating the
    /// left channel when the pair's right side is out of range).
    StereoPair(u16),
    /// One 0-based channel, duplicated equally to L and R.
    Mono(u16),
}

impl Default for InputChannelMap {
    fn default() -> Self {
        Self::StereoPair(0)
    }
}

impl InputChannelMap {
    /// Atomic encoding for live switching from the UI thread: the top bit
    /// marks a stereo pair, the low bits carry the channel index.
    fn encode(self) -> u32 {
        match self {
            Self::Mono(channel) => u32::from(channel),
            Self::StereoPair(channel) => u32::from(channel) | 0x8000_0000,
        }
    }

    fn decode(value: u32) -> Self {
        if value & 0x8000_0000 != 0 {
            Self::StereoPair((value & 0x7fff_ffff) as u16)
        } else {
            Self::Mono(value as u16)
        }
    }

    /// Human label for pickers, e.g. `Input 2 (Mono)` or `Inputs 1–2 (Stereo)`.
    #[must_use]
    pub fn label(self) -> String {
        match self {
            Self::Mono(channel) => format!("Input {} (Mono)", channel + 1),
            Self::StereoPair(channel) => {
                format!("Inputs {}–{} (Stereo)", channel + 1, channel + 2)
            }
        }
    }
}

/// A running input stream. Dropping it stops capture.
pub struct AudioInput {
    _stream: cpal::Stream,
    pub sample_rate: u32,
    pub channels: u16,
    pub device_name: String,
    consumer: Consumer<f32>,
    /// Interleaved hardware channels captured raw.
    capture_channels: usize,
    /// Scratch used to re-frame ring-buffer chunks split at the wrap point.
    raw_scratch: Vec<f32>,
    /// Frames lost because the UI did not drain in time.
    dropped: Arc<AtomicU64>,
    /// Peak level since the last [`AudioInput::take_peak`], as `f32` bits.
    peak: Arc<AtomicU32>,
    /// Peak per hardware input channel, lock-free.
    channel_peaks: Arc<[AtomicU32; MAX_CAPTURE_CHANNELS]>,
    errors: Arc<AtomicU64>,
    /// The low-latency copy of the input for monitoring, until handed to the engine.
    monitor_feed: Option<MonitorFeed>,
    /// Live channel map, shared with the capture callback.
    channel_map: Arc<AtomicU32>,
}

impl AudioInput {
    /// Opens `device_name` (or the default input) on `host_id` (the output's backend).
    pub fn start(
        host_id: Option<HostId>,
        device_name: Option<&str>,
        channel_map: InputChannelMap,
    ) -> Result<Self, AudioHostError> {
        let host = resolve_host(host_id)?;
        let device = match device_name {
            Some(target) => host
                .input_devices()
                .map_err(|e| AudioHostError::DeviceName(e.to_string()))?
                .find(|dev| dev.description().is_ok_and(|d| d.name() == target))
                .ok_or_else(|| AudioHostError::DeviceNotFound(target.to_owned()))?,
            None => host
                .default_input_device()
                .ok_or(AudioHostError::NoInputDevice)?,
        };
        let device_name = device
            .description()
            .map(|d| d.name().to_owned())
            .unwrap_or_else(|_| "Default Input".to_owned());
        let supported = device
            .default_input_config()
            .map_err(|e| AudioHostError::Config(e.to_string()))?;
        let sample_format = supported.sample_format();
        let config: StreamConfig = supported.into();
        let sample_rate = config.sample_rate;
        let channels = config.channels;

        let capture_channels = usize::from(channels.max(1)).min(MAX_CAPTURE_CHANNELS);
        let (producer, consumer) =
            RingBuffer::new(sample_rate as usize * capture_channels * BUFFER_SECONDS);
        let dropped = Arc::new(AtomicU64::new(0));
        let peak = Arc::new(AtomicU32::new(0));
        let channel_peaks: Arc<[AtomicU32; MAX_CAPTURE_CHANNELS]> =
            Arc::new(std::array::from_fn(|_| AtomicU32::new(0)));
        let errors = Arc::new(AtomicU64::new(0));
        let channel_map = Arc::new(AtomicU32::new(channel_map.encode()));
        let (monitor_producer, monitor_consumer) = RingBuffer::new(MONITOR_CAPACITY_FRAMES * 2);
        let shared = Capture {
            producer,
            monitor: monitor_producer,
            channels: usize::from(channels.max(1)),
            capture_channels,
            dropped: Arc::clone(&dropped),
            peak: Arc::clone(&peak),
            channel_peaks: Arc::clone(&channel_peaks),
            channel_map: Arc::clone(&channel_map),
        };
        let stream = match sample_format {
            SampleFormat::F32 => build::<f32>(&device, config, shared, Arc::clone(&errors))?,
            SampleFormat::I16 => build::<i16>(&device, config, shared, Arc::clone(&errors))?,
            SampleFormat::U16 => build::<u16>(&device, config, shared, Arc::clone(&errors))?,
            SampleFormat::I32 => build::<i32>(&device, config, shared, Arc::clone(&errors))?,
            SampleFormat::U32 => build::<u32>(&device, config, shared, Arc::clone(&errors))?,
            SampleFormat::F64 => build::<f64>(&device, config, shared, Arc::clone(&errors))?,
            SampleFormat::I24 => build::<cpal::I24>(&device, config, shared, Arc::clone(&errors))?,
            SampleFormat::U24 => build::<cpal::U24>(&device, config, shared, Arc::clone(&errors))?,
            other => return Err(AudioHostError::UnsupportedSampleFormat(other)),
        };
        stream
            .play()
            .map_err(|e| AudioHostError::PlayStream(e.to_string()))?;
        Ok(Self {
            _stream: stream,
            sample_rate,
            channels,
            device_name,
            consumer,
            capture_channels,
            raw_scratch: Vec::new(),
            dropped,
            peak,
            channel_peaks,
            errors,
            monitor_feed: Some(MonitorFeed::new(monitor_consumer, sample_rate)),
            channel_map,
        })
    }

    /// Switches which device channels feed the stereo take, live and without
    /// reopening the stream.
    pub fn set_channel_map(&self, map: InputChannelMap) {
        self.channel_map.store(map.encode(), Ordering::Relaxed);
    }

    /// The channel map currently feeding the take.
    #[must_use]
    pub fn channel_map(&self) -> InputChannelMap {
        InputChannelMap::decode(self.channel_map.load(Ordering::Relaxed))
    }

    /// The input's monitoring feed, for [`crate::clap_host::ClapTrackCommand::SetMonitor`]
    /// (available once per stream).
    pub fn take_monitor_feed(&mut self) -> Option<MonitorFeed> {
        self.monitor_feed.take()
    }

    /// Appends every captured frame folded through `channel_map` to stereo.
    pub fn drain_into(&mut self, out: &mut Vec<f32>) {
        let map = self.channel_map();
        let mut raw = std::mem::take(&mut self.raw_scratch);
        raw.clear();
        self.drain_raw_into(&mut raw);
        demux_interleaved(&raw, self.capture_channels, map, out);
        self.raw_scratch = raw;
    }

    /// Appends every captured hardware sample, interleaved across
    /// [`Self::capture_channels`], and returns that channel count.
    pub fn drain_raw_into(&mut self, out: &mut Vec<f32>) -> usize {
        let channels = self.capture_channels.max(1);
        let available = self.consumer.slots();
        let aligned = available - available % channels;
        if aligned > 0
            && let Ok(chunk) = self.consumer.read_chunk(aligned)
        {
            let (a, b) = chunk.as_slices();
            let start = out.len();
            out.reserve(a.len() + b.len());
            out.extend_from_slice(a);
            out.extend_from_slice(b);
            debug_assert_eq!(out.len() - start, aligned);
            chunk.commit_all();
        }
        channels
    }

    /// Throws away everything captured so far (e.g. during a count-in).
    pub fn discard(&mut self) {
        let channels = self.capture_channels.max(1);
        let available = self.consumer.slots();
        let aligned = available - available % channels;
        if aligned > 0
            && let Ok(chunk) = self.consumer.read_chunk(aligned)
        {
            chunk.commit_all();
        }
    }

    /// Per-hardware-channel peaks since the last call.
    #[must_use]
    pub fn take_channel_peaks(&self) -> [f32; MAX_CAPTURE_CHANNELS] {
        std::array::from_fn(|index| {
            f32::from_bits(self.channel_peaks[index].swap(0, Ordering::Relaxed))
        })
    }

    /// Number of hardware channels captured raw.
    #[must_use]
    pub fn capture_channels(&self) -> usize {
        self.capture_channels
    }

    /// Frames lost to a full buffer since the stream started.
    #[must_use]
    pub fn dropped_frames(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Stream errors reported by the backend since the stream started.
    #[must_use]
    pub fn error_count(&self) -> u64 {
        self.errors.load(Ordering::Relaxed)
    }

    /// Peak input level since the last call (for an input meter).
    pub fn take_peak(&self) -> f32 {
        f32::from_bits(self.peak.swap(0, Ordering::Relaxed))
    }
}

struct Capture {
    producer: Producer<f32>,
    /// Monitoring copy; when full (nobody listening) frames are simply not copied.
    monitor: Producer<f32>,
    channels: usize,
    capture_channels: usize,
    dropped: Arc<AtomicU64>,
    peak: Arc<AtomicU32>,
    channel_peaks: Arc<[AtomicU32; MAX_CAPTURE_CHANNELS]>,
    channel_map: Arc<AtomicU32>,
}

impl Capture {
    /// Captures every hardware channel raw; the monitoring copy is folded to
    /// stereo through the live channel map.
    fn push<T>(&mut self, data: &[T])
    where
        T: SizedSample,
        f32: FromSample<T>,
    {
        let map = InputChannelMap::decode(self.channel_map.load(Ordering::Relaxed));
        let sample_at = |frame: &[T], index: usize| {
            sanitize(<f32 as FromSample<T>>::from_sample_(frame[index]))
        };
        let mut peak = 0.0_f32;
        let mut channel_peaks = [0.0_f32; MAX_CAPTURE_CHANNELS];
        for frame in data.chunks_exact(self.channels) {
            let (left, right) = match map {
                InputChannelMap::Mono(channel) => {
                    let sample = sample_at(frame, (channel as usize).min(self.channels - 1));
                    (sample, sample)
                }
                InputChannelMap::StereoPair(channel) => {
                    let left_index = (channel as usize).min(self.channels - 1);
                    let left = sample_at(frame, left_index);
                    let right = frame
                        .get(channel as usize + 1)
                        .map_or(left, |&s| sanitize(<f32 as FromSample<T>>::from_sample_(s)));
                    (left, right)
                }
            };
            peak = peak.max(left.abs()).max(right.abs());
            if self.monitor.slots() >= 2 {
                let _ = self.monitor.push(left);
                let _ = self.monitor.push(right);
            }
            if self.producer.slots() < self.capture_channels {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            for (channel, peak) in channel_peaks
                .iter_mut()
                .enumerate()
                .take(self.capture_channels)
            {
                let sample = sample_at(frame, channel.min(self.channels - 1));
                *peak = peak.max(sample.abs());
                let _ = self.producer.push(sample);
            }
        }
        let previous = f32::from_bits(self.peak.load(Ordering::Relaxed));
        if peak > previous {
            self.peak.store(peak.to_bits(), Ordering::Relaxed);
        }
        for (index, peak) in channel_peaks.iter().enumerate() {
            let previous = f32::from_bits(self.channel_peaks[index].load(Ordering::Relaxed));
            if *peak > previous {
                self.channel_peaks[index].store(peak.to_bits(), Ordering::Relaxed);
            }
        }
    }
}

/// Extracts `Mono(ch)` or `StereoPair(ch)` from an interleaved multi-channel
/// stream into interleaved stereo samples.
pub fn demux_interleaved(
    raw: &[f32],
    raw_channels: usize,
    map: InputChannelMap,
    dst_stereo: &mut Vec<f32>,
) {
    let channels = raw_channels.max(1);
    let frames = raw.len() / channels;
    dst_stereo.reserve(frames * 2);
    for frame in 0..frames {
        let samples = &raw[frame * channels..(frame + 1) * channels];
        let (left, right) = match map {
            InputChannelMap::Mono(channel) => {
                let sample = samples
                    .get(usize::from(channel))
                    .copied()
                    .or_else(|| samples.last().copied())
                    .unwrap_or(0.0);
                (sample, sample)
            }
            InputChannelMap::StereoPair(channel) => {
                let index = usize::from(channel);
                let left = samples
                    .get(index)
                    .copied()
                    .or_else(|| samples.last().copied())
                    .unwrap_or(0.0);
                let right = samples.get(index + 1).copied().unwrap_or(left);
                (left, right)
            }
        };
        dst_stereo.push(left);
        dst_stereo.push(right);
    }
}

#[inline]
fn sanitize(sample: f32) -> f32 {
    if sample.is_finite() {
        sample.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

fn build<T>(
    device: &cpal::Device,
    config: StreamConfig,
    mut capture: Capture,
    errors: Arc<AtomicU64>,
) -> Result<cpal::Stream, AudioHostError>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    device
        .build_input_stream(
            config,
            move |data: &[T], _info: &cpal::InputCallbackInfo| capture.push(data),
            move |_err| {
                errors.fetch_add(1, Ordering::Relaxed);
            },
            None,
        )
        .map_err(|e| AudioHostError::BuildStream(e.to_string()))
}

/// Monitor ring size; the engine keeps far less than this queued.
const MONITOR_CAPACITY_FRAMES: usize = 8192;
/// Frames buffered before monitoring starts (and after an underrun), to ride out jitter
/// between the input and output callbacks.
const MONITOR_PRIME_FRAMES: usize = 256;
/// Backlog beyond which old frames are skipped so monitoring latency can't grow.
const MONITOR_MAX_BACKLOG_FRAMES: usize = 1024;

/// Largest speed-up or slow-down used to keep the monitor backlog at its cushion when the
/// input and output clocks drift apart (0.1 %, under two cents).
const MONITOR_DRIFT_CORRECTION: f64 = 0.001;

/// The audio thread's end of the input monitor: adds live input to a track's signal.
///
/// Input is resampled to the output rate, so monitoring works when the two devices run
/// at different rates, and the read speed is nudged to follow clock drift instead of
/// dropping or repeating frames.
pub struct MonitorFeed {
    consumer: Consumer<f32>,
    primed: bool,
    input_rate: u32,
    /// Input frames per output frame.
    step: f64,
    /// Position between `current` and `next`, `0.0..1.0`.
    phase: f64,
    current: [f32; 2],
    next: [f32; 2],
    /// Cascaded 4th-order Butterworth anti-aliasing biquads (two sections
    /// per channel), active only when downsampling (`step > 1.0`).
    /// Coefficients are precomputed in `set_output_rate`; state is
    /// fixed-size and allocation-free.
    aa_active: bool,
    aa_coeffs: [[f32; 5]; 2],
    /// `[channel][section] = [x1, x2, y1, y2]`.
    aa_state: [[[f32; 4]; 2]; 2],
}

impl MonitorFeed {
    pub(crate) fn new(consumer: Consumer<f32>, input_rate: u32) -> Self {
        Self {
            consumer,
            primed: false,
            input_rate: input_rate.max(1),
            step: 1.0,
            phase: 0.0,
            current: [0.0; 2],
            next: [0.0; 2],
            aa_active: false,
            aa_coeffs: [[1.0, 0.0, 0.0, 0.0, 0.0]; 2],
            aa_state: [[[0.0; 4]; 2]; 2],
        }
    }

    /// Sets the engine's output rate (call before handing the feed to the engine).
    pub fn set_output_rate(&mut self, output_rate: u32) {
        self.step = f64::from(self.input_rate) / f64::from(output_rate.max(1));
        self.aa_state = [[[0.0; 4]; 2]; 2];
        self.aa_active = self.step > 1.0;
        if self.aa_active {
            // 4th-order Butterworth as two biquad sections (Q values for
            // an exact Butterworth response), cutoff at 0.45 x output
            // rate expressed in the input domain.
            let fs_in = f64::from(self.input_rate.max(1));
            let w0 = 2.0 * core::f64::consts::PI * 0.45 * f64::from(output_rate.max(1)) / fs_in;
            let (sin_w0, cos_w0) = w0.sin_cos();
            for (section, q) in [0.541_196_100_146_197, 1.306_562_964_876_376]
                .iter()
                .enumerate()
            {
                let alpha = sin_w0 / (2.0 * q);
                let a0 = 1.0 + alpha;
                self.aa_coeffs[section] = [
                    ((1.0 - cos_w0) / 2.0 / a0) as f32,
                    ((1.0 - cos_w0) / a0) as f32,
                    ((1.0 - cos_w0) / 2.0 / a0) as f32,
                    ((-2.0 * cos_w0) / a0) as f32,
                    ((1.0 - alpha) / a0) as f32,
                ];
            }
        }
    }

    /// Runs one input frame through the anti-aliasing cascade (no-op
    /// unless downsampling). Denormals are flushed to zero.
    fn aa_process(&mut self, frame: [f32; 2]) -> [f32; 2] {
        if !self.aa_active {
            return frame;
        }
        let mut out = [0.0_f32; 2];
        for channel in 0..2 {
            let mut x = frame[channel];
            for section in 0..2 {
                let [b0, b1, b2, a1, a2] = self.aa_coeffs[section];
                let state = &mut self.aa_state[channel][section];
                let mut y = b0 * x + b1 * state[0] + b2 * state[1] - a1 * state[2] - a2 * state[3];
                if y.abs() < 1e-20 {
                    y = 0.0;
                }
                state[1] = state[0];
                state[0] = x;
                state[3] = state[2];
                state[2] = y;
                x = y;
            }
            out[channel] = x;
        }
        out
    }

    /// Cushion and backlog limits in input frames, scaled for faster inputs.
    fn limits(&self) -> (usize, usize) {
        let scale = self.step.max(1.0);
        (
            (MONITOR_PRIME_FRAMES as f64 * scale) as usize,
            (MONITOR_MAX_BACKLOG_FRAMES as f64 * scale) as usize,
        )
    }

    fn pop_frame(&mut self) -> Option<[f32; 2]> {
        if self.consumer.slots() < 2 {
            return None;
        }
        let frame = [self.consumer.pop().ok()?, self.consumer.pop().ok()?];
        Some(self.aa_process(frame))
    }

    /// Adds up to `frames` frames of live input to `left` / `right` (allocation-free).
    pub fn add_into(&mut self, left: &mut [f32], right: &mut [f32], frames: usize) {
        let frames = frames.min(left.len()).min(right.len());
        let (prime, max_backlog) = self.limits();
        let mut available = self.consumer.slots() / 2;
        if available > max_backlog {
            let skip = available - prime;
            if let Ok(chunk) = self.consumer.read_chunk(skip * 2) {
                chunk.commit_all();
            }
            available = prime;
        }
        if !self.primed {
            if available < prime.max(2) {
                return;
            }
            let (Some(current), Some(next)) = (self.pop_frame(), self.pop_frame()) else {
                return;
            };
            (self.current, self.next, self.phase) = (current, next, 0.0);
            self.primed = true;
            available -= 2;
        }
        // Read a little faster when the backlog grows, slower when it shrinks.
        let error = (available as f64 - prime as f64) / prime.max(1) as f64;
        let step = self.step
            * (1.0
                + (error * MONITOR_DRIFT_CORRECTION)
                    .clamp(-MONITOR_DRIFT_CORRECTION, MONITOR_DRIFT_CORRECTION));
        for i in 0..frames {
            let t = self.phase as f32;
            left[i] += self.current[0] + (self.next[0] - self.current[0]) * t;
            right[i] += self.current[1] + (self.next[1] - self.current[1]) * t;
            self.phase += step;
            while self.phase >= 1.0 {
                let Some(frame) = self.pop_frame() else {
                    // Underrun: wait for a fresh cushion rather than crackling every block.
                    self.primed = false;
                    return;
                };
                self.current = self.next;
                self.next = frame;
                self.phase -= 1.0;
            }
        }
    }

    /// Drops queued input (while no track is listening).
    pub fn discard(&mut self) {
        let available = self.consumer.slots() & !1;
        if let Ok(chunk) = self.consumer.read_chunk(available) {
            chunk.commit_all();
        }
        self.primed = false;
    }

    #[cfg(test)]
    pub(crate) fn for_test(frames: usize, value: f32) -> (Self, Producer<f32>) {
        let (mut producer, consumer) = RingBuffer::new(MONITOR_CAPACITY_FRAMES * 2);
        for _ in 0..frames * 2 {
            let _ = producer.push(value);
        }
        (Self::new(consumer, 48_000), producer)
    }
}

/// A recorded take (interleaved stereo) as a playable buffer with waveform peaks.
#[must_use]
pub fn recording_to_decoded(sample_rate: u32, interleaved: &[f32]) -> Arc<DecodedAudio> {
    let (left, right): (Vec<f32>, Vec<f32>) = interleaved
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&[l, r]| (l, r))
        .unzip();
    let peaks = crate::audio_file::compute_waveform_peaks(&left, &right);
    Arc::new(DecodedAudio::from_channels(sample_rate, left, right, peaks))
}

/// Writes a take as a 32-bit float stereo WAV, replacing any existing file.
pub fn write_recording_wav(
    path: &Path,
    sample_rate: u32,
    interleaved: &[f32],
) -> Result<(), hound::Error> {
    write_stereo_wav_with_overwrite(path, sample_rate, interleaved.iter().copied(), true)
}

/// Writes a take as a 32-bit float stereo WAV through an atomic staged file:
/// the destination is only replaced (or, with `overwrite == false`, created)
/// once the whole take has been encoded, so a failed write leaves any
/// existing file at `path` intact.
pub fn write_recording_wav_with_overwrite(
    path: &Path,
    sample_rate: u32,
    interleaved: &[f32],
    overwrite: bool,
) -> Result<(), hound::Error> {
    write_stereo_wav_with_overwrite(path, sample_rate, interleaved.iter().copied(), overwrite)
}

/// Writes processed stereo PCM as a floating-point WAV.
pub fn write_audio_buffer_wav(
    path: &Path,
    audio: &daw_core::DecodedAudio,
) -> Result<(), hound::Error> {
    let samples = audio
        .left_slice()
        .iter()
        .zip(audio.right_slice())
        .flat_map(|(&left, &right)| [left, right]);
    write_stereo_wav(path, audio.sample_rate, samples)
}

fn write_stereo_wav(
    path: &Path,
    sample_rate: u32,
    samples: impl Iterator<Item = f32>,
) -> Result<(), hound::Error> {
    write_stereo_wav_with_overwrite(path, sample_rate, samples, true)
}

fn write_stereo_wav_with_overwrite(
    path: &Path,
    sample_rate: u32,
    samples: impl Iterator<Item = f32>,
    overwrite: bool,
) -> Result<(), hound::Error> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut output = daw_core::file_io::AtomicFile::create(path).map_err(hound::Error::IoError)?;
    {
        let mut writer = hound::WavWriter::new(std::io::BufWriter::new(output.file_mut()), spec)?;
        for sample in samples {
            writer.write_sample(sample)?;
        }
        writer.finalize()?;
    }
    output.commit(overwrite).map_err(hound::Error::IoError)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recorded_takes_round_trip_through_wav() {
        let rate = 44_100;
        let take: Vec<f32> = (0..rate as usize)
            .flat_map(|i| {
                let s = (i as f32 * 440.0 * std::f32::consts::TAU / rate as f32).sin() * 0.5;
                [s, -s]
            })
            .collect();
        let dir = std::env::temp_dir().join(format!("overdaw_take_{}", std::process::id()));
        let path = dir.join("take.wav");
        write_recording_wav(&path, rate, &take).unwrap();
        let decoded = crate::decode_audio_file(&path).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(decoded.sample_rate, rate);
        assert_eq!(decoded.frame_count(), rate as usize);
        assert!(
            (decoded.left_slice()[100] + decoded.right_slice()[100]).abs() < 1e-6,
            "channels stay separate"
        );

        let direct = recording_to_decoded(rate, &take);
        assert_eq!(direct.left_slice(), decoded.left_slice());
        assert!(!direct.peaks.is_empty());
    }

    #[test]
    fn no_clobber_take_write_preserves_the_existing_file() {
        let dir = std::env::temp_dir().join(format!("overdaw_atomic_{}", std::process::id()));
        let path = dir.join("nested").join("take.wav");
        write_recording_wav_with_overwrite(&path, 44_100, &[0.25, -0.25], false).unwrap();
        let before = std::fs::read(&path).unwrap();
        // A second take aimed at the same path must fail without touching it,
        // and must not leave the staged replacement behind.
        assert!(write_recording_wav_with_overwrite(&path, 44_100, &[0.9, -0.9], false).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        // With overwrite allowed, the staged write replaces it atomically.
        write_recording_wav_with_overwrite(&path, 44_100, &[0.9, -0.9], true).unwrap();
        let decoded = crate::decode_audio_file(&path).unwrap();
        assert!((decoded.left_slice()[0] - 0.9).abs() < 1e-6);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn capture_folds_selected_channels_to_stereo() {
        fn capture_with(map: InputChannelMap) -> (Capture, Consumer<f32>) {
            let (producer, consumer) = RingBuffer::new(16);
            let (monitor, _sink) = RingBuffer::new(16);
            (
                Capture {
                    producer,
                    monitor,
                    channels: 4,
                    capture_channels: 4,
                    dropped: Arc::new(AtomicU64::new(0)),
                    peak: Arc::new(AtomicU32::new(0)),
                    channel_peaks: Arc::new(std::array::from_fn(|_| AtomicU32::new(0))),
                    channel_map: Arc::new(AtomicU32::new(map.encode())),
                },
                consumer,
            )
        }
        let frame = [0.5_f32, 0.0, -0.25, 0.75];
        let drain = |consumer: &mut Consumer<f32>| {
            let mut out = Vec::new();
            while let Ok(sample) = consumer.pop() {
                out.push(sample);
            }
            out
        };
        for (map, expected) in [
            (InputChannelMap::Mono(0), vec![0.5, 0.5]),
            (InputChannelMap::Mono(2), vec![-0.25, -0.25]),
            (InputChannelMap::StereoPair(0), vec![0.5, 0.0]),
            (InputChannelMap::StereoPair(2), vec![-0.25, 0.75]),
            // Out-of-range indices clamp instead of panicking.
            (InputChannelMap::Mono(9), vec![0.75, 0.75]),
            (InputChannelMap::StereoPair(9), vec![0.75, 0.75]),
        ] {
            let (mut capture, mut consumer) = capture_with(map);
            capture.push::<f32>(&frame);
            let raw = drain(&mut consumer);
            let mut stereo = Vec::new();
            demux_interleaved(&raw, 4, map, &mut stereo);
            assert_eq!(stereo, expected, "{map:?}");
        }
        assert_eq!(InputChannelMap::Mono(1).label(), "Input 2 (Mono)");
        assert_eq!(
            InputChannelMap::StereoPair(2).label(),
            "Inputs 3–4 (Stereo)"
        );
    }

    #[test]
    fn demux_extracts_mono_and_stereo_pairs_without_crosstalk() {
        // Two frames of four channels: ch0, ch1, ch2, ch3.
        let raw = [0.1_f32, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8];
        let mut out = Vec::new();
        demux_interleaved(&raw, 4, InputChannelMap::Mono(0), &mut out);
        assert_eq!(out, vec![0.1, 0.1, 0.5, 0.5]);
        out.clear();
        demux_interleaved(&raw, 4, InputChannelMap::Mono(1), &mut out);
        assert_eq!(out, vec![0.2, 0.2, 0.6, 0.6]);
        out.clear();
        demux_interleaved(&raw, 4, InputChannelMap::StereoPair(0), &mut out);
        assert_eq!(out, vec![0.1, 0.2, 0.5, 0.6]);
        out.clear();
        demux_interleaved(&raw, 4, InputChannelMap::StereoPair(2), &mut out);
        assert_eq!(out, vec![0.3, 0.4, 0.7, 0.8]);
    }

    #[test]
    fn monitor_resamples_a_slower_input_to_the_output_rate() {
        let (mut producer, consumer) = RingBuffer::new(MONITOR_CAPACITY_FRAMES * 2);
        // A 24 kHz ramp heard through a 48 kHz output: every input frame lasts two frames.
        for i in 0..1_000 {
            let v = i as f32 / 1_000.0;
            producer.push(v).unwrap();
            producer.push(-v).unwrap();
        }
        let mut feed = MonitorFeed::new(consumer, 24_000);
        feed.set_output_rate(48_000);
        let (mut left, mut right) = (vec![0.0; 512], vec![0.0; 512]);
        feed.add_into(&mut left, &mut right, 512);
        let used = 1_000 - feed.consumer.slots() / 2;
        assert!(
            (255..=259).contains(&used),
            "about 256 input frames, used {used}"
        );
        // Interpolated halfway between neighbours, channels kept apart.
        assert!((left[1] - 0.0005).abs() < 1e-5, "{}", left[1]);
        assert!((left[100] + right[100]).abs() < 1e-6);
        assert!(left.windows(2).all(|w| w[1] >= w[0]), "smooth ramp");
    }

    /// Needs a real input device: `cargo test -p daw-engine -- --ignored live_input`.
    #[test]
    #[ignore = "opens the default audio input device"]
    fn live_input_captures_frames() {
        let mut input =
            AudioInput::start(None, None, InputChannelMap::default()).expect("an input device");
        std::thread::sleep(std::time::Duration::from_millis(500));
        let mut take = Vec::new();
        input.drain_into(&mut take);
        eprintln!(
            "{}: {} Hz, {} ch, {} frames",
            input.device_name,
            input.sample_rate,
            input.channels,
            take.len() / 2
        );
        assert!(
            take.len() / 2 > input.sample_rate as usize / 4,
            "captured about half a second"
        );
    }
    #[test]
    fn monitor_downsampling_rejects_aliases() {
        // 96 kHz input monitored at 48 kHz: 36 kHz must be filtered out
        // before decimation; 1 kHz passes at ~unity.
        let render_rms = |freq_hz: f32| -> f64 {
            let (mut producer, consumer) = RingBuffer::new(MONITOR_CAPACITY_FRAMES * 2);
            let mut feed = MonitorFeed::new(consumer, 96_000);
            feed.set_output_rate(48_000);
            let mut out: Vec<f32> = Vec::with_capacity(8 * 1_024);
            let mut phase = 0_u64;
            let (mut l, mut r) = (vec![0.0_f32; 512], vec![0.0_f32; 512]);
            assert_no_alloc::assert_no_alloc(|| {
                for _ in 0..8 {
                    for _ in 0..1_024 {
                        let s =
                            (2.0 * core::f32::consts::PI * freq_hz * phase as f32 / 96_000.0).sin();
                        phase += 1;
                        let _ = producer.push(s);
                        let _ = producer.push(s);
                    }
                    l.fill(0.0);
                    r.fill(0.0);
                    feed.add_into(&mut l, &mut r, 512);
                    out.extend_from_slice(&l);
                    out.extend_from_slice(&r);
                }
            });
            drop(producer);
            let region = &out[1_024..];
            (region.iter().map(|s| f64::from(*s * *s)).sum::<f64>() / region.len() as f64).sqrt()
        };
        let aliased = render_rms(36_000.0);
        assert!(
            aliased < 0.06,
            "36 kHz alias must be rejected, rms {aliased}"
        );
        let passband = render_rms(1_000.0);
        assert!(passband > 0.65, "1 kHz passband near unity, rms {passband}");
    }
}
````

### FILE `crates/daw-engine/src/audio_edit.rs` (937 lines, 33.3 KB)

````rust
//! Offline processing for stereo audio clip windows.

use std::fmt;
use std::sync::Arc;

use audio_stretch::{AudioInput, AudioOutput, AudioStretch};
use daw_core::DecodedAudio;

use crate::audio_file::compute_waveform_peaks;
use crate::graph::{hermite_at, sinc_at_stereo};

// Match the decoder's 512 MiB stereo PCM limit.
pub const MAX_CLIP_FRAMES: usize = 64 * 1024 * 1024;
// The waveform helper multiplies frame counts by up to 1024 bins.
const MAX_WAVEFORM_FRAMES: usize = usize::MAX / 1024;
const MIN_ANALYSIS_BLOCK: usize = 16;
const MAX_ANALYSIS_BLOCK: usize = 46_080;

/// Edits applied to a decoded clip window.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AudioEdit {
    pub reverse: bool,
    pub normalize: bool,
    pub pitch_semitones: f32,
}

/// Errors raised while preparing or processing an offline clip edit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioEditError {
    InvalidSampleRate,
    ZeroFrameCount,
    TooManyFrames,
    InvalidPitch,
    AllocationFailed,
    StretchFailed,
}

impl fmt::Display for AudioEditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidSampleRate => "cannot edit audio with a zero sample rate",
            Self::ZeroFrameCount => "audio edits require nonempty input and output windows",
            Self::TooManyFrames => "audio edit exceeds the supported frame range",
            Self::InvalidPitch => "audio edit pitch shift is outside the supported range",
            Self::AllocationFailed => "could not allocate the edited audio buffer",
            Self::StretchFailed => "could not stretch the audio edit window",
        })
    }
}

impl std::error::Error for AudioEditError {}

/// Renders a source window into exactly `target_frames` at the source sample rate.
///
/// Frames beyond the source and non-finite samples are treated as silence. Reversal
/// happens before time stretching and pitch shifting. Peak normalization happens
/// afterwards and applies the same gain to both channels. Call this off the audio thread.
pub fn process_audio_window(
    source: &DecodedAudio,
    source_start_frame: usize,
    source_frames: usize,
    target_frames: usize,
    edit: AudioEdit,
) -> Result<Arc<DecodedAudio>, AudioEditError> {
    if source.sample_rate == 0 {
        return Err(AudioEditError::InvalidSampleRate);
    }
    if source_frames == 0 || target_frames == 0 {
        return Err(AudioEditError::ZeroFrameCount);
    }
    if source_frames.max(target_frames) > MAX_CLIP_FRAMES || target_frames > MAX_WAVEFORM_FRAMES {
        return Err(AudioEditError::TooManyFrames);
    }
    let source_end_frame = source_start_frame
        .checked_add(source_frames)
        .ok_or(AudioEditError::TooManyFrames)?;

    let pitch_factor = (f64::from(edit.pitch_semitones) / 12.0).exp2();
    // The stretcher represents spectral bin indices as i32.
    let max_pitch_factor = f64::from(i32::MAX) / (2 * MAX_ANALYSIS_BLOCK) as f64;
    if !pitch_factor.is_normal() || pitch_factor > max_pitch_factor {
        return Err(AudioEditError::InvalidPitch);
    }

    let available = source.frame_count();
    let range = source_start_frame.min(available)..source_end_frame.min(available);
    let input = StereoWindow {
        channels: [
            &source.left_slice()[range.clone()],
            &source.right_slice()[range],
        ],
        frames: source_frames,
        reverse: edit.reverse,
        leading_padding: 0,
    };

    let output = if input.channels[0].is_empty() {
        StereoOutput::zeroed(target_frames)?
    } else if source_frames == target_frames && edit.pitch_semitones == 0.0 {
        let mut output = StereoOutput::zeroed(target_frames)?;
        for channel in 0..2 {
            for frame in 0..target_frames {
                output.set_sample(channel, frame, input.sample(channel, frame));
            }
        }
        output
    } else {
        stretch_window(input, target_frames, source.sample_rate, pitch_factor)?
    };

    let [mut left, mut right] = output.channels;
    if edit.normalize {
        let peak = left
            .iter()
            .chain(&right)
            .map(|v| v.abs())
            .fold(0.0, f32::max);
        if peak > 0.0 {
            for sample in left.iter_mut().chain(&mut right) {
                *sample /= peak;
            }
        }
    }

    let mut peaks = compute_waveform_peaks(&left, &right);
    // The waveform helper sums stereo samples in f32, which can overflow on hot PCM.
    for (minimum, maximum) in &mut peaks {
        *minimum = minimum.clamp(f32::MIN, f32::MAX);
        *maximum = maximum.clamp(f32::MIN, f32::MAX);
    }
    Ok(Arc::new(DecodedAudio::from_channels(
        source.sample_rate,
        left,
        right,
        peaks,
    )))
}

/// Repitch render: resamples `[source_start, start + frames)` onto
/// `target_frames` with windowed-sinc filtering when speeding up and cubic
/// Hermite interpolation when slowing down. Pitch and duration move
/// together, like varispeed.
pub fn process_audio_window_repitch(
    source: &DecodedAudio,
    source_start_frame: usize,
    source_frames: usize,
    target_frames: usize,
) -> Result<Arc<DecodedAudio>, AudioEditError> {
    if source.sample_rate == 0 {
        return Err(AudioEditError::InvalidSampleRate);
    }
    if source_frames == 0 || target_frames == 0 {
        return Err(AudioEditError::ZeroFrameCount);
    }
    if source_frames.max(target_frames) > MAX_CLIP_FRAMES || target_frames > MAX_WAVEFORM_FRAMES {
        return Err(AudioEditError::TooManyFrames);
    }
    let step = source_frames as f64 / target_frames as f64;
    if !step.is_finite() || step <= 0.0 {
        return Err(AudioEditError::InvalidPitch);
    }
    let mut output = StereoOutput::zeroed(target_frames)?;
    for frame in 0..target_frames {
        let position = source_start_frame as f64 + frame as f64 * step;
        let index = position.floor() as usize;
        let frac = (position - index as f64) as f32;
        let (left, right) = if step > 1.0 {
            sinc_at_stereo(source.left_slice(), source.right_slice(), position, step)
        } else {
            (
                hermite_at(source.left_slice(), index, frac),
                hermite_at(source.right_slice(), index, frac),
            )
        };
        output.set_sample(0, frame, f64::from(left));
        output.set_sample(1, frame, f64::from(right));
    }
    let [left, right] = output.channels;
    let peaks = compute_waveform_peaks(&left, &right);
    Ok(Arc::new(DecodedAudio::from_channels(
        source.sample_rate,
        left,
        right,
        peaks,
    )))
}

/// Transient-sliced stretch: detects onsets in the source window, maps each
/// grain to its proportional output position, and plays it at natural speed
/// (or resampled by the pitch factor) with a 4 ms equal-power crossfade at
/// grain boundaries. Falls back to the spectral path without two transients.
pub fn process_audio_window_beats(
    source: &DecodedAudio,
    source_start_frame: usize,
    source_frames: usize,
    target_frames: usize,
    pitch_semitones: f32,
) -> Result<Arc<DecodedAudio>, AudioEditError> {
    if source.sample_rate == 0 {
        return Err(AudioEditError::InvalidSampleRate);
    }
    if source_frames == 0 || target_frames == 0 {
        return Err(AudioEditError::ZeroFrameCount);
    }
    if source_frames.max(target_frames) > MAX_CLIP_FRAMES || target_frames > MAX_WAVEFORM_FRAMES {
        return Err(AudioEditError::TooManyFrames);
    }
    let available = source.frame_count();
    let start = source_start_frame.min(available);
    let end = source_start_frame
        .checked_add(source_frames)
        .ok_or(AudioEditError::TooManyFrames)?
        .min(available);
    let window = DecodedAudio::from_channels(
        source.sample_rate,
        source.left_slice()[start..end].to_vec(),
        source.right_slice()[start..end].to_vec(),
        Vec::new(),
    );
    let mut onsets = detect_transients(&window, 0.6);
    onsets.retain(|&onset| onset < source_frames);
    onsets.sort_unstable();
    onsets.dedup();
    if onsets.len() < 2 {
        return process_audio_window(
            source,
            source_start_frame,
            source_frames,
            target_frames,
            AudioEdit {
                pitch_semitones,
                ..Default::default()
            },
        );
    }
    if onsets.first().copied() != Some(0) {
        onsets.insert(0, 0);
    }
    if onsets.last().copied() != Some(source_frames) {
        onsets.push(source_frames);
    }

    let pitch = if pitch_semitones.is_finite() {
        pitch_semitones.clamp(-24.0, 24.0)
    } else {
        0.0
    };
    let step = (f64::from(pitch) / 12.0).exp2();
    let crossfade = ((f64::from(source.sample_rate) * 0.004).round() as usize).max(1);
    let mut output = StereoOutput::zeroed(target_frames)?;
    let scale = target_frames as f64 / source_frames as f64;
    for pair in onsets.windows(2) {
        let (grain_start, grain_end) = (pair[0], pair[1]);
        if grain_end <= grain_start {
            continue;
        }
        let out_start = (grain_start as f64 * scale).round() as usize;
        let out_end = ((grain_end as f64 * scale).round() as usize).min(target_frames);
        let dst_len = out_end.saturating_sub(out_start);
        if dst_len == 0 {
            continue;
        }
        let natural_len = ((grain_end - grain_start) as f64 / step).ceil() as usize;
        // A grain may ring only its natural length: reading past the next
        // transient would pre-echo it, and reading less than the destination
        // span leaves the intended silence instead of smearing grains together.
        let copy_len = natural_len
            .min(dst_len.saturating_add(crossfade))
            .min(target_frames - out_start);
        if copy_len == 0 {
            continue;
        }
        let fade = crossfade.min(copy_len / 2).max(1).min(copy_len);
        for offset in 0..copy_len {
            let position = grain_start as f64 + offset as f64 * step;
            // `natural_len` bounds the last read strictly before `grain_end`.
            let index = position.floor() as usize;
            if index >= grain_end {
                break;
            }
            let frac = (position - index as f64) as f32;
            let sample_l = hermite_at(window.left_slice(), index, frac);
            let sample_r = hermite_at(window.right_slice(), index, frac);
            let fade_in = if offset < fade {
                equal_power_fade(offset as f32 / fade as f32)
            } else {
                1.0
            };
            let fade_out = if copy_len - offset <= fade {
                equal_power_fade((copy_len - offset) as f32 / fade as f32)
            } else {
                1.0
            };
            let envelope = fade_in * fade_out;
            output.add_sample(0, out_start + offset, f64::from(sample_l * envelope));
            output.add_sample(1, out_start + offset, f64::from(sample_r * envelope));
        }
    }
    let [left, right] = output.channels;
    let peaks = compute_waveform_peaks(&left, &right);
    Ok(Arc::new(DecodedAudio::from_channels(
        source.sample_rate,
        left,
        right,
        peaks,
    )))
}

/// Equal-power fade weight for a position `0..=1`.
fn equal_power_fade(position: f32) -> f32 {
    (position.clamp(0.0, 1.0) * core::f32::consts::FRAC_PI_2).sin()
}

fn stretch_window(
    mut input: StereoWindow<'_>,
    target_frames: usize,
    sample_rate: u32,
    pitch_factor: f64,
) -> Result<StereoOutput, AudioEditError> {
    let shortest = input.frames.min(target_frames);
    // Signalsmith's default window is 120 ms. Short windows need room for pre-roll.
    let default_block = (f64::from(sample_rate) * 0.12) as usize;
    let block = default_block
        .min(shortest / 2)
        .clamp(MIN_ANALYSIS_BLOCK, MAX_ANALYSIS_BLOCK);

    // Extend both lengths at the same ratio when the minimum analysis block
    // needs more frames. The buffer adapters provide the padding and crop it away.
    let padding_factor = (2 * block).div_ceil(shortest);
    if input.frames.max(target_frames) > MAX_CLIP_FRAMES / padding_factor {
        return Err(AudioEditError::TooManyFrames);
    }
    let input_frames = input.frames * padding_factor;
    let output_frames = target_frames * padding_factor;

    // Center a padded window so the retained audio is away from the pre-roll.
    let leading_padding_factor = padding_factor / 2;
    input.leading_padding = input.frames * leading_padding_factor;
    let mut output = StereoOutput::zeroed(target_frames)?;
    output.leading_padding = target_frames * leading_padding_factor;

    // Use f64 inside the processor so its frame offsets stay precise on long clips.
    let mut stretch = AudioStretch::<f64>::with_seed(1);
    stretch.configure(2, block, block / 4, false);
    stretch.set_transpose_factor(pitch_factor, 0.0);
    if !stretch.exact(&input, input_frames, &mut output, output_frames) {
        return Err(AudioEditError::StretchFailed);
    }
    Ok(output)
}

struct StereoWindow<'a> {
    channels: [&'a [f32]; 2],
    frames: usize,
    reverse: bool,
    leading_padding: usize,
}

impl AudioInput<f64> for StereoWindow<'_> {
    fn channels(&self) -> usize {
        self.channels.len()
    }

    fn sample(&self, channel: usize, index: usize) -> f64 {
        let Some(index) = index.checked_sub(self.leading_padding) else {
            return 0.0;
        };
        if index >= self.frames {
            return 0.0;
        }
        let index = if self.reverse {
            self.frames - 1 - index
        } else {
            index
        };
        let sample = self.channels[channel].get(index).copied().unwrap_or(0.0);
        if sample.is_finite() {
            f64::from(sample)
        } else {
            0.0
        }
    }
}

struct StereoOutput {
    channels: [Vec<f32>; 2],
    leading_padding: usize,
}

impl StereoOutput {
    fn zeroed(frames: usize) -> Result<Self, AudioEditError> {
        let mut channels = [Vec::new(), Vec::new()];
        for samples in &mut channels {
            samples
                .try_reserve_exact(frames)
                .map_err(|_| AudioEditError::AllocationFailed)?;
            samples.resize(frames, 0.0);
        }
        Ok(Self {
            channels,
            leading_padding: 0,
        })
    }
}

impl AudioOutput<f64> for StereoOutput {
    fn channels(&self) -> usize {
        self.channels.len()
    }

    fn sample(&self, channel: usize, index: usize) -> f64 {
        let sample = index
            .checked_sub(self.leading_padding)
            .and_then(|frame| self.channels[channel].get(frame))
            .copied()
            .unwrap_or(0.0);
        f64::from(sample)
    }

    fn set_sample(&mut self, channel: usize, index: usize, value: f64) {
        if let Some(frame) = index.checked_sub(self.leading_padding)
            && let Some(sample) = self.channels[channel].get_mut(frame)
        {
            let limit = f64::from(f32::MAX);
            *sample = if value.is_finite() {
                value.clamp(-limit, limit) as f32
            } else {
                0.0
            };
        }
    }
}

impl StereoOutput {
    /// Adds `value` to an output frame (overlapping crossfades).
    fn add_sample(&mut self, channel: usize, index: usize, value: f64) {
        if let Some(frame) = index.checked_sub(self.leading_padding)
            && let Some(sample) = self.channels[channel].get_mut(frame)
            && value.is_finite()
        {
            let limit = f64::from(f32::MAX);
            *sample = (f64::from(*sample) + value).clamp(-limit, limit) as f32;
        }
    }
}

/// Detects transients by high-frequency energy flux: per-hop block energies
/// are differenced, and local flux peaks above a sensitivity-scaled
/// threshold (with a 100 ms refractory) are returned as frame indices.
///
/// `sensitivity` is `0.0..=1.0` (higher = more sensitive).
#[must_use]
pub fn detect_transients(audio: &DecodedAudio, sensitivity: f32) -> Vec<usize> {
    let frames = audio.left_slice().len().min(audio.right_slice().len());
    let sr = audio.sample_rate.max(1) as usize;
    if frames == 0 || sr == 0 {
        return Vec::new();
    }
    // Silence (or DC at/below the noise floor) has no transients; without
    // this guard the flux threshold collapses to 0 and every block matches.
    let peak_sample = audio.left_slice()[..frames]
        .iter()
        .chain(audio.right_slice()[..frames].iter())
        .fold(0.0_f32, |acc, &s| acc.max(s.abs()));
    if peak_sample <= 1e-6 {
        return Vec::new();
    }
    let hop = 128_usize.min(frames.max(1));
    let n_blocks = frames.div_ceil(hop);
    // Energy flux per block (mono mix, plus a simple first-difference HF emphasis).
    let mut flux: Vec<f32> = Vec::with_capacity(n_blocks);
    let mut prev_energy = 0.0_f32;
    // Seed with the first sample so constant DC reads as zero flux rather
    // than an onset edge at frame 0.
    let mut prev_sample = 0.5 * (audio.left_slice()[0] + audio.right_slice()[0]);
    for block in 0..n_blocks {
        let start = block * hop;
        let end = ((block + 1) * hop).min(frames);
        let mut energy = 0.0_f32;
        for i in start..end {
            let mono = 0.5 * (audio.left_slice()[i] + audio.right_slice()[i]);
            let hf = mono - prev_sample;
            prev_sample = mono;
            energy += hf * hf;
        }
        flux.push((energy - prev_energy).max(0.0));
        prev_energy = energy;
    }
    if flux.is_empty() {
        return Vec::new();
    }
    let mean = flux.iter().sum::<f32>() / flux.len() as f32;
    let peak = flux.iter().copied().fold(0.0_f32, f32::max);
    let sens = if sensitivity.is_finite() {
        sensitivity.clamp(0.0, 1.0)
    } else {
        0.5
    };
    // Threshold blends between a multiple of the mean flux and a fraction
    // of the loudest flux, so very sensitive settings still ignore noise.
    let threshold = (mean * (2.0 + 8.0 * (1.0 - sens))).max(peak * (0.5 - 0.4 * sens));
    let refractory_blocks = (sr / 10 / hop).max(1);
    let mut out: Vec<usize> = Vec::new();
    let mut last_block: Option<usize> = None;
    for (i, &f) in flux.iter().enumerate() {
        if f <= threshold {
            continue;
        }
        let is_local_max =
            (i == 0 || f >= flux[i - 1]) && (i + 1 >= flux.len() || f >= flux[i + 1]);
        if is_local_max && last_block.is_none_or(|l| i - l >= refractory_blocks) {
            out.push((i * hop).min(frames - 1));
            last_block = Some(i);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::f32::consts::TAU;

    fn sine_source(freq: f32, seconds: usize) -> DecodedAudio {
        let rate = 48_000;
        let left: Vec<f32> = (0..rate * seconds)
            .map(|i| (std::f32::consts::TAU * freq * i as f32 / rate as f32).sin() * 0.4)
            .collect();
        DecodedAudio::from_channels(rate as u32, left.clone(), left, Vec::new())
    }

    fn zero_crossings_hz(samples: &[f32], rate: u32) -> f32 {
        let crossings = samples
            .windows(2)
            .filter(|pair| pair[0] <= 0.0 && pair[1] > 0.0)
            .count();
        crossings as f32 * rate as f32 / samples.len() as f32
    }

    #[test]
    fn repitch_doubles_frequency_at_plus_twelve_semitones() {
        let source = sine_source(220.0, 1);
        let output = process_audio_window_repitch(&source, 0, 48_000, 24_000).unwrap();
        assert_eq!(output.left_slice().len(), 24_000);
        let hz = zero_crossings_hz(&output.left_slice()[2_000..22_000], 48_000);
        assert!(
            (hz - 440.0).abs() < 20.0,
            "expected ~440 Hz after +12 st repitch, got {hz}"
        );
    }

    #[test]
    fn spectral_pitch_preserves_duration_and_shifts_the_fundamental() {
        let source = sine_source(220.0, 1);
        let output = process_audio_window(
            &source,
            0,
            48_000,
            48_000,
            AudioEdit {
                pitch_semitones: 12.0,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(output.left_slice().len(), 48_000);
        let hz = zero_crossings_hz(&output.left_slice()[4_000..44_000], 48_000);
        assert!(
            (hz - 440.0).abs() < 40.0,
            "expected ~440 Hz after +12 st spectral shift, got {hz}"
        );
    }

    #[test]
    fn beats_mode_places_transient_grains_at_stretched_positions() {
        let rate = 48_000usize;
        let mut left = vec![0.0_f32; rate];
        let mut right = vec![0.0_f32; rate];
        for start in [12_000usize, 36_000] {
            for offset in 0..2_000 {
                let value = 0.9 * (1.0 - offset as f32 / 2_000.0);
                left[start + offset] = value;
                right[start + offset] = value;
            }
        }
        let source = DecodedAudio::from_channels(rate as u32, left, right, Vec::new());
        let output = process_audio_window_beats(&source, 0, rate, rate * 2, 0.0).unwrap();
        assert_eq!(output.left_slice().len(), rate * 2);
        let peak_near = |center: usize| {
            output.left_slice()
                [center.saturating_sub(1_000)..(center + 1_000).min(output.left_slice().len())]
                .iter()
                .fold(0.0_f32, |a, &v| a.max(v.abs()))
        };
        assert!(peak_near(24_000) > 0.5, "second onset lands at 2x");
        assert!(peak_near(72_000) > 0.5, "third onset lands at 2x");
        assert!(
            peak_near(50_000) < 0.1,
            "the stretched silence between grains stays silent"
        );
    }

    #[test]
    fn beats_speedup_does_not_smear_grain_tails_into_the_next_grain() {
        // Audit #12: `copy_len` kept the full natural grain length on
        // speedup, painting grain 0's tone over grain 1's (silent) span.
        let rate = 48_000usize;
        let mut left = vec![0.0_f32; rate];
        let mut right = vec![0.0_f32; rate];
        for (i, sample) in left.iter_mut().enumerate().skip(12_000).take(24_000) {
            *sample = (TAU * 220.0 * i as f32 / rate as f32).sin() * 0.5;
        }
        // Crisp onsets at 12 000 and 36 000 make the detector pick Beats mode.
        for start in [12_000usize, 36_000] {
            for offset in 0..2_000 {
                left[start + offset] += 0.9 * (1.0 - offset as f32 / 2_000.0);
            }
        }
        right.copy_from_slice(&left);
        let source = DecodedAudio::from_channels(rate as u32, left, right, Vec::new());
        let output = process_audio_window_beats(&source, 0, rate, rate / 2, 0.0).unwrap();
        let smear = output.left_slice()[21_000..23_000]
            .iter()
            .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
        assert!(
            smear < 1e-3,
            "grain 1 smeared past its 12 000-frame span: {smear}"
        );
    }

    #[test]
    fn beats_slowdown_does_not_pre_echo_the_next_transient() {
        // Audit #12: extending every grain by the crossfade read 4 ms of the
        // next (still silent) grain, so the following transient appeared early.
        let rate = 48_000usize;
        let mut left = vec![0.0_f32; rate];
        let mut right = vec![0.0_f32; rate];
        for (i, sample) in left.iter_mut().enumerate().skip(12_000).take(24_000) {
            *sample = (TAU * 440.0 * i as f32 / rate as f32).sin() * 0.5;
        }
        for start in [12_000usize, 36_000] {
            for offset in 0..2_000 {
                left[start + offset] += 0.9 * (1.0 - offset as f32 / 2_000.0);
            }
        }
        right.copy_from_slice(&left);
        let source = DecodedAudio::from_channels(rate as u32, left, right, Vec::new());
        let output = process_audio_window_beats(&source, 0, rate, rate * 2, 0.0).unwrap();
        let pre_echo = output.left_slice()[12_050..23_900]
            .iter()
            .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
        assert!(
            pre_echo < 1e-3,
            "next transient echoed before its stretched position: {pre_echo}"
        );
    }

    #[test]
    fn detect_transients_returns_empty_on_silence_and_dc() {
        let silent =
            DecodedAudio::from_channels(48_000, vec![0.0; 48_000], vec![0.0; 48_000], Vec::new());
        assert!(detect_transients(&silent, 1.0).is_empty());
        let dc =
            DecodedAudio::from_channels(48_000, vec![0.5; 48_000], vec![0.5; 48_000], Vec::new());
        assert!(
            detect_transients(&dc, 1.0).is_empty(),
            "constant DC has no transients"
        );
    }

    #[test]
    fn detect_transients_finds_spaced_impulses() {
        let sr = 48_000usize;
        let mut left = vec![0.0_f32; sr * 3];
        let mut right = vec![0.0_f32; sr * 3];
        for at in [sr / 4, sr / 4 + sr / 2, sr / 4 + sr, sr / 4 + 3 * sr / 2] {
            for i in 0..2000 {
                let env = 0.9 * (1.0 - i as f32 / 2000.0);
                left[at + i] = env * ((i as f32) * 0.7).sin();
                right[at + i] = env * ((i as f32) * 0.7).sin();
            }
        }
        let audio = DecodedAudio::from_channels(sr as u32, left, right, Vec::new());
        let hits = detect_transients(&audio, 0.5);
        assert_eq!(hits.len(), 4, "expected 4 transients, got {hits:?}");
        for (hit, expect) in
            hits.iter()
                .zip([sr / 4, sr / 4 + sr / 2, sr / 4 + sr, sr / 4 + 3 * sr / 2])
        {
            assert!(
                (*hit as i64 - expect as i64).abs() < sr as i64 / 20,
                "hit {hit} far from impulse {expect}"
            );
        }
    }

    use super::*;

    const SAMPLE_RATE: u32 = 48_000;

    fn tone(frames: usize, hz: f32) -> DecodedAudio {
        let left: Vec<_> = (0..frames)
            .map(|i| 0.5 * (TAU * hz * i as f32 / SAMPLE_RATE as f32).sin())
            .collect();
        DecodedAudio::from_channels(
            SAMPLE_RATE,
            left.clone(),
            left.iter().map(|sample| -0.4 * sample).collect(),
            Vec::new(),
        )
    }

    fn frequency(samples: &[f32]) -> f32 {
        let middle = &samples[samples.len() / 4..samples.len() * 3 / 4];
        let crossings = middle.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0);
        crossings.count() as f32 * SAMPLE_RATE as f32 / middle.len() as f32
    }

    #[test]
    fn stretch_and_pitch_are_independent() {
        let source = tone(36_000, 440.0);
        for (target, pitch, expected_hz) in [
            (48_000, 0.0, 440.0),
            (36_000, 12.0, 880.0),
            (24_000, -12.0, 220.0),
        ] {
            let output = process_audio_window(
                &source,
                0,
                source.frame_count(),
                target,
                AudioEdit {
                    pitch_semitones: pitch,
                    ..AudioEdit::default()
                },
            )
            .unwrap();

            assert_eq!(output.sample_rate, SAMPLE_RATE);
            for channel in [output.left_slice(), output.right_slice()] {
                assert_eq!(channel.len(), target);
                assert!(channel.iter().all(|sample| sample.is_finite()));
                let hz = frequency(channel);
                assert!(
                    (hz - expected_hz).abs() < 8.0,
                    "expected {expected_hz} Hz, got {hz} Hz"
                );
            }
            assert!(
                output
                    .left_slice()
                    .iter()
                    .zip(output.right_slice())
                    .all(|(l, r)| (0.4 * l + r).abs() < 0.01)
            );
            assert!(!output.peaks.is_empty());
        }
    }

    #[test]
    fn time_stretch_at_zero_pitch_preserves_pitch_and_silence() {
        // Pitch-preserving time-stretch (the clip editor's Stretch): at zero
        // pitch shift, a different target length must change the duration
        // without changing frequency, and silence must stay silence.
        let source = tone(36_000, 440.0);
        for target in [18_000, 54_000] {
            let output = process_audio_window(
                &source,
                0,
                source.frame_count(),
                target,
                AudioEdit::default(),
            )
            .unwrap();
            assert_eq!(output.sample_rate, SAMPLE_RATE);
            for channel in [output.left_slice(), output.right_slice()] {
                assert_eq!(channel.len(), target, "exact output frame count");
                assert!(channel.iter().all(|sample| sample.is_finite()));
                let hz = frequency(channel);
                assert!(
                    (hz - 440.0).abs() < 8.0,
                    "target {target}: expected 440 Hz, got {hz} Hz"
                );
            }
        }

        let silence = DecodedAudio::from_channels(
            SAMPLE_RATE,
            vec![0.0; 48_000],
            vec![0.0; 48_000],
            Vec::new(),
        );
        for target in [24_000, 72_000] {
            let output =
                process_audio_window(&silence, 0, 48_000, target, AudioEdit::default()).unwrap();
            assert_eq!(output.left_slice().len(), target);
            assert_eq!(output.right_slice().len(), target);
            assert!(
                output
                    .left_slice()
                    .iter()
                    .chain(output.right_slice())
                    .all(|sample| sample.abs() < 1e-6),
                "silence must stay silence at target {target}"
            );
        }
    }

    #[test]
    fn reverses_the_padded_window_and_normalizes_both_channels_together() {
        let source = DecodedAudio::from_channels(
            SAMPLE_RATE,
            vec![0.9, 0.25, -0.5, f32::NAN, 0.99],
            vec![0.7, 0.375, -0.125, f32::INFINITY],
            vec![(-1.0, 1.0)],
        );
        let output = process_audio_window(
            &source,
            1,
            5,
            5,
            AudioEdit {
                reverse: true,
                normalize: true,
                ..AudioEdit::default()
            },
        )
        .unwrap();

        assert_eq!(output.left_slice(), [0.0, 0.0, 0.0, -1.0, 0.5]);
        assert_eq!(output.right_slice(), [0.0, 0.0, 0.0, -0.25, 0.75]);
        assert_eq!(
            output.peaks,
            [
                (0.0, 0.0),
                (0.0, 0.0),
                (0.0, 0.0),
                (-0.625, -0.625),
                (0.625, 0.625)
            ]
        );
    }

    #[test]
    fn stretching_keeps_the_silence_in_the_requested_window() {
        let source = tone(8_192, 440.0);
        let output =
            process_audio_window(&source, 4_096, 16_384, 24_576, AudioEdit::default()).unwrap();

        assert_eq!(output.frame_count(), 24_576);
        assert!(
            output.left_slice()[..4_096]
                .iter()
                .any(|sample| sample.abs() > 0.1)
        );
        for channel in [output.left_slice(), output.right_slice()] {
            assert!(channel[20_000..].iter().all(|sample| sample.abs() < 1e-5));
        }
    }

    #[test]
    fn normalization_preserves_balance_for_hot_samples() {
        let source = DecodedAudio::from_channels(
            SAMPLE_RATE,
            vec![f32::MAX],
            vec![f32::MAX / 2.0],
            Vec::new(),
        );
        let edit = AudioEdit {
            normalize: true,
            ..AudioEdit::default()
        };
        let output = process_audio_window(&source, 0, 1, 1, edit).unwrap();
        assert_eq!(output.left_slice(), [1.0]);
        assert_eq!(output.right_slice(), [0.5]);

        let output = process_audio_window(&source, 0, 1, 1, AudioEdit::default()).unwrap();
        assert_eq!(output.left_slice(), source.left_slice());
        assert_eq!(output.right_slice(), source.right_slice());
        assert_eq!(output.peaks, [(f32::MAX, f32::MAX)]);
    }

    #[test]
    fn short_clips_still_produce_audio() {
        let source = tone(180, 1_000.0);
        for (start, frames, target, pitch) in [
            (1, 1, 1, 7.0),
            (4, 4, 1, 0.0),
            (5, 7, 13, 7.0),
            (20, 128, 96, 7.0),
        ] {
            let output = process_audio_window(
                &source,
                start,
                frames,
                target,
                AudioEdit {
                    pitch_semitones: pitch,
                    ..AudioEdit::default()
                },
            )
            .unwrap();

            for channel in [output.left_slice(), output.right_slice()] {
                assert_eq!(channel.len(), target);
                assert!(channel.iter().all(|sample| sample.is_finite()));
                assert!(channel.iter().any(|sample| sample.abs() > 0.01));
            }
        }
    }

    #[test]
    fn invalid_requests_return_errors() {
        let mut source = tone(2, 440.0);
        for (start, frames, target, expected) in [
            (0, 0, 1, AudioEditError::ZeroFrameCount),
            (0, 1, 0, AudioEditError::ZeroFrameCount),
            (usize::MAX, 1, 1, AudioEditError::TooManyFrames),
            (0, 1, usize::MAX, AudioEditError::TooManyFrames),
        ] {
            let result = process_audio_window(&source, start, frames, target, AudioEdit::default());
            assert_eq!(result.unwrap_err(), expected);
        }
        let edit = AudioEdit {
            pitch_semitones: f32::NAN,
            ..AudioEdit::default()
        };
        assert_eq!(
            process_audio_window(&source, 0, 2, 2, edit).unwrap_err(),
            AudioEditError::InvalidPitch
        );
        source.sample_rate = 0;
        assert_eq!(
            process_audio_window(&source, 0, 2, 2, AudioEdit::default()).unwrap_err(),
            AudioEditError::InvalidSampleRate
        );
    }
}
````

### FILE `crates/daw-engine/src/sample_refs.rs` (1099 lines, 40.0 KB)

````rust
//! Sample references for the built-in Sampler and Drum Rack (Architecture
//! plan, Phase 4).
//!
//! The plug-ins keep receiving inline PCM in their `ODX1` extra section —
//! they are unchanged and still work standalone in other hosts. The
//! *project*, however, stores a compact **reference form**: the file path
//! and frame window of each sample instead of up to 32 MB of PCM, so
//! project JSON, recovery snapshots, render jobs and every undo step stay
//! small. The host converts between the two:
//!
//! - [`expand_sample_refs`] before a state is loaded into a plug-in
//!   (mount, in-place state load, offline render);
//! - [`compact_saved_state`] after a state is read back from a plug-in, by
//!   re-attaching the reference extra the host last loaded. Built-in
//!   samplers never change their extra section on their own (samples are
//!   only ever loaded by the host), so the plug-in's PCM always equals the
//!   expansion of that reference.
//!
//! Inline PCM blobs (older projects, presets) stay valid and load as before.
//!
//! Reference extras:
//! - Sampler: `ODSR` + version (u8) + [`SampleRef`] + optional `ODSL`
//!   slice table (same layout as after an `ODS1` payload).
//! - Drum Rack: the `ODDR` rack with every referenced pad's PCM removed,
//!   followed by `ODPR` + count (u8) + `pad (u8)` + [`SampleRef`] entries.

use std::sync::Arc;

use daw_core::DecodedAudio;

/// Magic of a sampler reference extra.
pub const SAMPLER_REF_MAGIC: &[u8; 4] = b"ODSR";
/// Magic of the drum rack pad-reference table.
pub const PAD_REF_MAGIC: &[u8; 4] = b"ODPR";
const REF_VERSION: u8 = 1;

/// One referenced sample: a frame window of an audio file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SampleRef {
    pub path: String,
    /// First source frame of the window.
    pub start_frame: u32,
    /// Window length in frames; `0` = to the end of the file.
    pub frames: u32,
}

/// Relink map: replacement path plus an optional replacement drum-pad frame
/// count (sampler windows keep their own length).
type RelinkMap<'a> = dyn FnMut(&str) -> Option<(String, Option<u32>)> + 'a;

impl SampleRef {
    /// The whole file.
    #[must_use]
    pub fn whole(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            start_frame: 0,
            frames: 0,
        }
    }

    fn encode(&self, out: &mut Vec<u8>) {
        let path = self.path.as_bytes();
        out.extend_from_slice(&(path.len() as u32).to_le_bytes());
        out.extend_from_slice(path);
        out.extend_from_slice(&self.start_frame.to_le_bytes());
        out.extend_from_slice(&self.frames.to_le_bytes());
    }

    fn decode(data: &[u8], pos: &mut usize) -> Option<Self> {
        let len = read_u32(data, pos)? as usize;
        if len > 64 * 1024 {
            return None;
        }
        let path = std::str::from_utf8(data.get(*pos..pos.checked_add(len)?)?)
            .ok()?
            .to_owned();
        *pos += len;
        let start_frame = read_u32(data, pos)?;
        let frames = read_u32(data, pos)?;
        Some(Self {
            path,
            start_frame,
            frames,
        })
    }

    /// The referenced window of `audio` as `(rate, left, right)`.
    fn window<'a>(&self, audio: &'a DecodedAudio) -> (u32, &'a [f32], &'a [f32]) {
        let total = audio.frame_count();
        let start = (self.start_frame as usize).min(total);
        let end = if self.frames == 0 {
            total
        } else {
            start.saturating_add(self.frames as usize).min(total)
        };
        (
            audio.sample_rate,
            &audio.left_slice()[start..end],
            &audio.right_slice()[start..end],
        )
    }
}

fn read_u32(data: &[u8], pos: &mut usize) -> Option<u32> {
    let bytes = data.get(*pos..pos.checked_add(4)?)?;
    *pos += 4;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

/// Splits a framework state blob into `(params section, extra section)`.
/// `extra` is `None` when the blob carries no `ODX1` section.
fn split_state(blob: &[u8]) -> Option<(&[u8], Option<&[u8]>)> {
    if blob.len() < 8 || &blob[..4] != b"ODP1" {
        return None;
    }
    let count = u32::from_le_bytes(blob[4..8].try_into().ok()?) as usize;
    let params_end = 8usize.checked_add(count.checked_mul(12)?)?;
    let params = blob.get(..params_end)?;
    let Some(rest) = blob.get(params_end..).filter(|rest| rest.len() >= 8) else {
        return Some((params, None));
    };
    if &rest[..4] != b"ODX1" {
        return Some((params, None));
    }
    let len = u32::from_le_bytes(rest[4..8].try_into().ok()?) as usize;
    Some((params, rest.get(8..8usize.checked_add(len)?)))
}

fn join_state(params: &[u8], extra: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(params.len() + 8 + extra.len());
    out.extend_from_slice(params);
    out.extend_from_slice(b"ODX1");
    out.extend_from_slice(&(extra.len() as u32).to_le_bytes());
    out.extend_from_slice(extra);
    out
}

fn is_sampler(plugin_id: &str) -> bool {
    plugin_id == daw_plugins::SAMPLER_ID
}

fn is_drum_rack(plugin_id: &str) -> bool {
    plugin_id == daw_plugins::DRUM_RACK_ID
}

fn is_gm_player(plugin_id: &str) -> bool {
    plugin_id == daw_plugins::GM_PLAYER_ID
}

/// A sampler state referencing `sample` (parameters preserved from
/// `existing_state`, like `pack_full_state`), with an optional slice table
/// `(base_key, slices)`.
#[must_use]
pub fn pack_sampler_ref_state(
    existing_state: &[u8],
    sample: &SampleRef,
    slices: Option<(u8, &[(u32, u32)])>,
) -> Vec<u8> {
    // Reuse the canonical parameter packing (an empty sample keeps the
    // params section only).
    let base = daw_plugins::sampler::pack_full_state(existing_state, 1, &[], &[]);
    let params = split_state(&base).map_or(&base[..], |(params, _)| params);
    let mut extra = Vec::new();
    extra.extend_from_slice(SAMPLER_REF_MAGIC);
    extra.push(REF_VERSION);
    sample.encode(&mut extra);
    if let Some((base_key, slices)) = slices {
        let count = slices.len().min(255);
        extra.extend_from_slice(daw_plugins::sampler::SLICE_MAGIC);
        extra.push(base_key);
        extra.push(count as u8);
        for &(start, end) in &slices[..count] {
            extra.extend_from_slice(&start.to_le_bytes());
            extra.extend_from_slice(&end.to_le_bytes());
        }
    }
    join_state(params, &extra)
}

/// Parses a sampler reference extra into `(sample, trailing slice table)`.
fn parse_sampler_ref(extra: &[u8]) -> Option<(SampleRef, &[u8])> {
    if extra.len() < 5 || &extra[..4] != SAMPLER_REF_MAGIC || extra[4] != REF_VERSION {
        return None;
    }
    let mut pos = 5;
    let sample = SampleRef::decode(extra, &mut pos)?;
    Some((sample, &extra[pos..]))
}

/// `(pad index, reference)` pairs of a drum rack reference extra.
type PadRefs = Vec<(usize, SampleRef)>;

/// Splits a drum rack reference extra into `(rack without referenced PCM,
/// pad references)`.
fn parse_pad_refs(extra: &[u8]) -> Option<(&[u8], PadRefs)> {
    // A sample path may itself contain `ODPR`; the real table header is the
    // last occurrence that parses exactly to the end of the extra.
    let mut search_end = extra.len();
    while let Some(at) = extra[..search_end]
        .windows(4)
        .rposition(|window| window == PAD_REF_MAGIC)
    {
        if let Some(parsed) = parse_pad_refs_at(extra, at) {
            return Some(parsed);
        }
        search_end = at;
    }
    None
}

fn parse_pad_refs_at(extra: &[u8], at: usize) -> Option<(&[u8], PadRefs)> {
    let table = &extra[at + 4..];
    let (&count, mut rest) = table.split_first()?;
    let mut refs = Vec::with_capacity(usize::from(count));
    for _ in 0..count {
        let (&pad, tail) = rest.split_first()?;
        let mut pos = 0;
        let sample = SampleRef::decode(tail, &mut pos)?;
        rest = &tail[pos..];
        if usize::from(pad) < daw_plugins::PAD_COUNT {
            refs.push((usize::from(pad), sample));
        }
    }
    rest.is_empty().then_some((&extra[..at], refs))
}

/// Every sample file a built-in sampler/drum rack state references.
#[must_use]
pub fn sample_ref_paths(plugin_id: &str, blob: &[u8]) -> Vec<String> {
    let Some((_, Some(extra))) = split_state(blob) else {
        return Vec::new();
    };
    if is_sampler(plugin_id) {
        parse_sampler_ref(extra).map_or_else(Vec::new, |(sample, _)| vec![sample.path])
    } else if is_gm_player(plugin_id) {
        // The `.sf2` is referenced by path string only; it is never routed
        // through audio decoding (expansion is a no-op for GM Player).
        daw_plugins::parse_soundfont_path(extra)
            .into_iter()
            .collect()
    } else if is_drum_rack(plugin_id) {
        parse_pad_refs(extra).map_or_else(Vec::new, |(_, refs)| {
            refs.into_iter().map(|(_, sample)| sample.path).collect()
        })
    } else {
        Vec::new()
    }
}

/// Whether `blob` is in reference form (holds sample references).
#[must_use]
pub fn has_sample_refs(plugin_id: &str, blob: &[u8]) -> bool {
    !sample_ref_paths(plugin_id, blob).is_empty()
}

/// Rewrites every referenced sample path through `map` (relink / collect).
/// Returns `None` when nothing changed.
#[must_use]
pub fn remap_sample_ref_paths(
    plugin_id: &str,
    blob: &[u8],
    mut map: impl FnMut(&str) -> Option<String>,
) -> Option<Vec<u8>> {
    remap_sample_ref_paths_with_frames(plugin_id, blob, &mut |path| {
        map(path).map(|path| (path, None))
    })
}

/// Rewrites sample paths and optionally refreshes each drum pad's stored
/// frame count (a relink to a longer/shorter file must not keep the old
/// truncation). Sampler references keep their own window length.
fn remap_sample_ref_paths_with_frames(
    plugin_id: &str,
    blob: &[u8],
    map: &mut RelinkMap<'_>,
) -> Option<Vec<u8>> {
    let (params, Some(extra)) = split_state(blob)? else {
        return None;
    };
    if is_sampler(plugin_id) {
        let (mut sample, tail) = parse_sampler_ref(extra)?;
        let (path, _) = map(&sample.path)?;
        sample.path = path;
        let mut new_extra = Vec::new();
        new_extra.extend_from_slice(SAMPLER_REF_MAGIC);
        new_extra.push(REF_VERSION);
        sample.encode(&mut new_extra);
        new_extra.extend_from_slice(tail);
        return Some(join_state(params, &new_extra));
    }
    if is_drum_rack(plugin_id) {
        let (rack, mut refs) = parse_pad_refs(extra)?;
        let mut changed = false;
        for (_, sample) in &mut refs {
            if let Some((path, frames)) = map(&sample.path) {
                sample.path = path;
                if let Some(frames) = frames {
                    sample.frames = frames;
                }
                changed = true;
            }
        }
        if !changed {
            return None;
        }
        return Some(join_state(params, &pad_ref_extra(rack, &refs)));
    }
    if is_gm_player(plugin_id) {
        let path = daw_plugins::parse_soundfont_path(extra)?;
        let (new_path, _) = map(&path)?;
        let mut new_extra = Vec::new();
        new_extra.extend_from_slice(daw_plugins::gm_player::SOUNDFONT_MAGIC);
        new_extra.extend_from_slice(&(new_path.len() as u32).to_le_bytes());
        new_extra.extend_from_slice(new_path.as_bytes());
        return Some(join_state(params, &new_extra));
    }
    None
}

fn pad_ref_extra(rack: &[u8], refs: &[(usize, SampleRef)]) -> Vec<u8> {
    let mut extra = rack.to_vec();
    extra.extend_from_slice(PAD_REF_MAGIC);
    extra.push(refs.len().min(255) as u8);
    for (pad, sample) in refs.iter().take(255) {
        extra.push(*pad as u8);
        sample.encode(&mut extra);
    }
    extra
}

/// Points drum rack `pad` at `sample` (reference form), keeping every
/// other pad, the pad's metadata (`meta`) and the parameters.
#[must_use]
pub fn set_pad_sample_ref(
    existing_state: &[u8],
    pad: usize,
    meta: &daw_plugins::DrumPadMeta,
    sample: SampleRef,
) -> Vec<u8> {
    if pad >= daw_plugins::PAD_COUNT {
        return existing_state.to_vec();
    }
    let (rack_blob, mut refs) = split_pad_refs(existing_state);
    // The pad's inline PCM (if any) is dropped: the reference replaces it.
    // Keep the pad's existing sample rate instead of stamping the dummy `1`
    // used by the empty PCM tuple.
    let kept_rate = meta.sample_rate.max(1);
    let rack_blob =
        daw_plugins::update_pad_in_state(&rack_blob, pad, meta, Some((kept_rate, &[], &[])));
    refs.retain(|(index, _)| *index != pad);
    refs.push((pad, sample));
    refs.sort_by_key(|(index, _)| *index);
    with_pad_refs(&rack_blob, &refs)
}

/// Updates drum rack pad metadata (reference-aware `update_pad_in_state`).
#[must_use]
pub fn update_pad_meta(
    existing_state: &[u8],
    pad: usize,
    meta: &daw_plugins::DrumPadMeta,
) -> Vec<u8> {
    let (rack_blob, refs) = split_pad_refs(existing_state);
    let updated = daw_plugins::update_pad_in_state(&rack_blob, pad, meta, None);
    with_pad_refs(&updated, &refs)
}

/// Clears drum rack `pad` (reference-aware `clear_pad_in_state`).
#[must_use]
pub fn clear_pad(existing_state: &[u8], pad: usize) -> Vec<u8> {
    let (rack_blob, mut refs) = split_pad_refs(existing_state);
    refs.retain(|(index, _)| *index != pad);
    let cleared = daw_plugins::clear_pad_in_state(&rack_blob, pad);
    with_pad_refs(&cleared, &refs)
}

/// `(state without the pad-ref table, references)`.
fn split_pad_refs(state: &[u8]) -> (Vec<u8>, PadRefs) {
    match split_state(state) {
        Some((params, Some(extra))) => match parse_pad_refs(extra) {
            Some((rack, refs)) => (join_state(params, rack), refs),
            None => (state.to_vec(), Vec::new()),
        },
        _ => (state.to_vec(), Vec::new()),
    }
}

fn with_pad_refs(state: &[u8], refs: &[(usize, SampleRef)]) -> Vec<u8> {
    if refs.is_empty() {
        return state.to_vec();
    }
    match split_state(state) {
        Some((params, Some(extra))) => join_state(params, &pad_ref_extra(extra, refs)),
        _ => state.to_vec(),
    }
}

/// Error from [`expand_sample_refs`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SampleRefError(pub String);

impl std::fmt::Display for SampleRefError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SampleRefError {}

/// Result of [`expand_sample_refs_reporting`]: the expanded state (if the
/// blob held references) plus any pad that had to be skipped because its
/// file could not be loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpandedSampleRefs {
    pub state: Option<Vec<u8>>,
    pub warnings: Vec<String>,
}

/// Expands sample references into inline PCM for the plug-in, skipping (and
/// reporting) drum pads whose files cannot be loaded instead of failing the
/// whole rack. Returns `state: None` when `blob` holds no references.
pub fn expand_sample_refs_reporting(
    plugin_id: &str,
    blob: &[u8],
    mut load: impl FnMut(&str) -> Result<Arc<DecodedAudio>, String>,
) -> Result<ExpandedSampleRefs, SampleRefError> {
    let Some((params, Some(extra))) = split_state(blob) else {
        return Ok(ExpandedSampleRefs {
            state: None,
            warnings: Vec::new(),
        });
    };
    if is_sampler(plugin_id) {
        let Some((sample, slice_table)) = parse_sampler_ref(extra) else {
            return Ok(ExpandedSampleRefs {
                state: None,
                warnings: Vec::new(),
            });
        };
        let audio = load(&sample.path)
            .map_err(|err| SampleRefError(format!("sample {}: {err}", sample.path)))?;
        let (rate, left, right) = sample.window(&audio);
        if left.len() > daw_plugins::sampler::MAX_SAMPLE_FRAMES {
            return Err(SampleRefError(format!(
                "sample {} is longer than the sampler's {}-frame limit",
                sample.path,
                daw_plugins::sampler::MAX_SAMPLE_FRAMES
            )));
        }
        let mut pcm = daw_plugins::sampler::pack_sample_state(rate, left, right);
        pcm.extend_from_slice(slice_table);
        return Ok(ExpandedSampleRefs {
            state: Some(join_state(params, &pcm)),
            warnings: Vec::new(),
        });
    }
    if is_drum_rack(plugin_id) {
        let Some((rack, refs)) = parse_pad_refs(extra) else {
            return Ok(ExpandedSampleRefs {
                state: None,
                warnings: Vec::new(),
            });
        };
        let mut state = join_state(params, rack);
        let metas = daw_plugins::parse_pad_metas(&state);
        let mut warnings = Vec::new();
        // Inline (non-reference) pads already occupy part of the rack budget.
        let mut total_frames: usize = metas
            .iter()
            .map(|meta| meta.frame_count as usize)
            .fold(0usize, usize::saturating_add);
        for (pad, sample) in refs {
            let audio = match load(&sample.path) {
                Ok(audio) => audio,
                Err(err) => {
                    warnings.push(format!("pad {}: {}: {err}", pad + 1, sample.path));
                    continue;
                }
            };
            let (rate, left, right) = sample.window(&audio);
            let frames = left.len().min(daw_plugins::MAX_PAD_FRAMES);
            if total_frames.saturating_add(frames) > daw_plugins::MAX_RACK_TOTAL_FRAMES {
                warnings.push(format!(
                    "pad {}: {} exceeds the drum rack's {}-frame sample budget",
                    pad + 1,
                    sample.path,
                    daw_plugins::MAX_RACK_TOTAL_FRAMES
                ));
                continue;
            }
            total_frames = total_frames.saturating_add(frames);
            let left = &left[..frames];
            let right = &right[..frames];
            state = daw_plugins::update_pad_in_state(
                &state,
                pad,
                &metas[pad],
                Some((rate, left, right)),
            );
        }
        return Ok(ExpandedSampleRefs {
            state: Some(state),
            warnings,
        });
    }
    Ok(ExpandedSampleRefs {
        state: None,
        warnings: Vec::new(),
    })
}

/// Expands sample references into inline PCM for the plug-in. Returns
/// `Ok(None)` when `blob` holds no references (load it as-is). `load`
/// decodes (or fetches from a cache) one audio file.
pub fn expand_sample_refs(
    plugin_id: &str,
    blob: &[u8],
    load: impl FnMut(&str) -> Result<Arc<DecodedAudio>, String>,
) -> Result<Option<Vec<u8>>, SampleRefError> {
    let expanded = expand_sample_refs_reporting(plugin_id, blob, load)?;
    if let Some(warning) = expanded.warnings.into_iter().next() {
        // Strict callers (offline export) must not silently render a rack
        // with a missing pad sample.
        return Err(SampleRefError(warning));
    }
    Ok(expanded.state)
}

/// Re-attaches the reference extra of `reference_blob` (the reference-form
/// state the host last loaded) to `saved` (a state just read back from the
/// plug-in), keeping the plug-in's current parameters. Returns `None` when
/// `reference_blob` holds no references (store `saved` as-is).
#[must_use]
pub fn compact_saved_state(
    plugin_id: &str,
    saved: &[u8],
    reference_blob: &[u8],
) -> Option<Vec<u8>> {
    if !has_sample_refs(plugin_id, reference_blob) {
        return None;
    }
    let (_, Some(reference_extra)) = split_state(reference_blob)? else {
        return None;
    };
    let (saved_params, _) = split_state(saved)?;
    Some(join_state(saved_params, reference_extra))
}

/// [`expand_sample_refs`] decoding through `cache` (files already decoded
/// for the timeline are reused). Returns the bytes to load into the
/// plug-in: the expansion, or `blob` itself when it holds no references.
pub fn expand_for_plugin<'a>(
    plugin_id: &str,
    blob: &'a [u8],
    cache: &mut crate::AudioBufferCache,
) -> Result<std::borrow::Cow<'a, [u8]>, SampleRefError> {
    let (expanded, warnings) = expand_for_plugin_in_reporting(plugin_id, blob, cache, None)?;
    if let Some(warning) = warnings.into_iter().next() {
        return Err(SampleRefError(warning));
    }
    Ok(expanded)
}

/// Like [`expand_for_plugin`], but a drum pad whose file is missing is
/// skipped and reported instead of making the whole rack load silently.
pub fn expand_for_plugin_reporting<'a>(
    plugin_id: &str,
    blob: &'a [u8],
    cache: &mut crate::AudioBufferCache,
) -> Result<(std::borrow::Cow<'a, [u8]>, Vec<String>), SampleRefError> {
    expand_for_plugin_in_reporting(plugin_id, blob, cache, None)
}

/// [`expand_for_plugin`] with relative sample paths resolved against
/// `base` (the project folder).
pub fn expand_for_plugin_in<'a>(
    plugin_id: &str,
    blob: &'a [u8],
    cache: &mut crate::AudioBufferCache,
    base: Option<&std::path::Path>,
) -> Result<std::borrow::Cow<'a, [u8]>, SampleRefError> {
    let (expanded, warnings) = expand_for_plugin_in_reporting(plugin_id, blob, cache, base)?;
    if let Some(warning) = warnings.into_iter().next() {
        return Err(SampleRefError(warning));
    }
    Ok(expanded)
}

/// Reporting form of [`expand_for_plugin_in`].
pub fn expand_for_plugin_in_reporting<'a>(
    plugin_id: &str,
    blob: &'a [u8],
    cache: &mut crate::AudioBufferCache,
    base: Option<&std::path::Path>,
) -> Result<(std::borrow::Cow<'a, [u8]>, Vec<String>), SampleRefError> {
    // The GM Player loads its `.sf2` itself (never decoded here), and a
    // missing file would silently fall back to another SoundFont or to
    // silence. Report it like a missing sample so exports refuse to render
    // it unnoticed and live mounts can warn.
    if is_gm_player(plugin_id) {
        let paths = sample_ref_paths(plugin_id, blob);
        let mut missing = Vec::new();
        for path in &paths {
            let relative = std::path::Path::new(path);
            let resolved = match base.filter(|_| relative.is_relative()) {
                Some(base) => base.join(relative),
                None => relative.to_path_buf(),
            };
            if !resolved.is_file() {
                missing.push(format!("SoundFont {path} is missing"));
            }
        }
        // A relative SoundFont path was validated against the project
        // directory but the plug-in would resolve it against the process CWD.
        // Hand the player the resolved absolute path inside ODSF; compacting
        // restores the project-relative form on save.
        if let Some(base) = base
            && let Some(path) = paths.iter().find(|path| {
                let relative = std::path::Path::new(path);
                relative.is_relative() && base.join(relative).is_file()
            })
        {
            let absolute = base.join(path).to_string_lossy().into_owned();
            if let Some(rewritten) =
                remap_sample_ref_paths(plugin_id, blob, |_| Some(absolute.clone()))
            {
                return Ok((std::borrow::Cow::Owned(rewritten), missing));
            }
        }
        return Ok((std::borrow::Cow::Borrowed(blob), missing));
    }
    let expanded = expand_sample_refs_reporting(plugin_id, blob, |path| {
        let relative = std::path::Path::new(path);
        let joined;
        let resolved = match base.filter(|_| relative.is_relative()) {
            Some(base) => {
                joined = base.join(relative);
                joined.as_path()
            }
            None => relative,
        };
        cache.load_or_get(resolved).map_err(|err| err.to_string())
    })?;
    Ok(match expanded.state {
        Some(state) => (std::borrow::Cow::Owned(state), expanded.warnings),
        None => (std::borrow::Cow::Borrowed(blob), expanded.warnings),
    })
}

/// Every sample file referenced by any built-in sampler/drum rack in the
/// project (instruments and inserts, frozen tracks included).
#[must_use]
pub fn project_sample_paths(project: &daw_core::Project) -> Vec<String> {
    let mut paths: Vec<String> = project
        .tracks
        .iter()
        .flat_map(|track| track.clap_instrument.iter().chain(&track.clap_effects))
        .chain(&project.master_effects)
        .flat_map(|cfg| sample_ref_paths(&cfg.plugin_id, &cfg.state_blob))
        .collect();
    paths.sort();
    paths.dedup();
    paths
}

/// Rewrites every referenced sample path in the project through `map`
/// (relink, Collect All). Returns how many plug-in states changed; only
/// tracks that change are copied.
pub fn remap_project_sample_paths(
    project: &mut daw_core::Project,
    mut map: impl FnMut(&str) -> Option<String>,
) -> usize {
    remap_project_sample_paths_inner(project, &mut |path| map(path).map(|path| (path, None)))
}

/// Like [`remap_project_sample_paths`], but the map also returns the new
/// drum-pad frame count for a relinked file. Sampler references keep their
/// stored window (a whole-file reference remains `frames: 0`).
pub fn remap_project_sample_paths_with_frames(
    project: &mut daw_core::Project,
    mut map: impl FnMut(&str) -> Option<(String, Option<u32>)>,
) -> usize {
    remap_project_sample_paths_inner(project, &mut map)
}

fn remap_project_sample_paths_inner(
    project: &mut daw_core::Project,
    map: &mut RelinkMap<'_>,
) -> usize {
    let mut changed = 0;
    let apply = |cfg: &mut daw_core::ClapPluginConfig, map: &mut RelinkMap<'_>| {
        if let Some(blob) = remap_sample_ref_paths_with_frames(&cfg.plugin_id, &cfg.state_blob, map)
        {
            cfg.state_blob = blob.into();
            true
        } else {
            false
        }
    };
    for shared in &mut project.tracks {
        let needs = shared
            .clap_instrument
            .iter()
            .chain(&shared.clap_effects)
            .any(|cfg| has_sample_refs(&cfg.plugin_id, &cfg.state_blob));
        if !needs {
            continue;
        }
        let track = &mut **shared;
        for cfg in track
            .clap_instrument
            .iter_mut()
            .chain(track.clap_effects.iter_mut())
        {
            changed += usize::from(apply(cfg, map));
        }
    }
    for cfg in &mut project.master_effects {
        changed += usize::from(apply(cfg, map));
    }
    changed
}

/// Frames held by each drum rack pad, whether inline or referenced (a
/// reference stores the window length taken when it was loaded).
#[must_use]
pub fn pad_sample_frames(state: &[u8]) -> [usize; daw_plugins::PAD_COUNT] {
    let (rack, refs) = split_pad_refs(state);
    let metas = daw_plugins::parse_pad_metas(&rack);
    let mut frames: [usize; daw_plugins::PAD_COUNT] =
        std::array::from_fn(|pad| metas[pad].frame_count as usize);
    for (pad, sample) in refs {
        if sample.frames > 0 {
            frames[pad] = sample.frames as usize;
        }
    }
    frames
}

/// The reference of drum rack `pad`, if it holds one.
#[must_use]
pub fn pad_sample_ref(state: &[u8], pad: usize) -> Option<SampleRef> {
    split_pad_refs(state)
        .1
        .into_iter()
        .find_map(|(index, sample)| (index == pad).then_some(sample))
}

/// The sampler's reference, if its state holds one.
#[must_use]
pub fn sampler_sample_ref(state: &[u8]) -> Option<SampleRef> {
    let (_, Some(extra)) = split_state(state)? else {
        return None;
    };
    parse_sampler_ref(extra).map(|(sample, _)| sample)
}

/// Drum rack pad metadata with referenced pads' frame counts filled in
/// (the reference form stores no PCM, so the rack alone reports 0).
#[must_use]
pub fn pad_metas(state: &[u8]) -> [daw_plugins::DrumPadMeta; daw_plugins::PAD_COUNT] {
    let (rack, refs) = split_pad_refs(state);
    let mut metas = daw_plugins::parse_pad_metas(&rack);
    for (pad, sample) in refs {
        // `frames: 0` means "to the end of the file"; the rack metadata is
        // the only available length hint, so do not overwrite it with zero.
        if sample.frames > 0 {
            metas[pad].frame_count = sample.frames;
        }
    }
    metas
}

/// Min/max peaks of a referenced sample window from already-decoded audio.
#[must_use]
pub fn window_peaks(audio: &DecodedAudio, sample: &SampleRef, buckets: usize) -> Vec<(f32, f32)> {
    let (_, left, right) = sample.window(audio);
    let frames = left.len().min(right.len());
    let buckets = buckets.clamp(1, 4096);
    if frames == 0 {
        return Vec::new();
    }
    (0..buckets)
        .map(|bucket| {
            let from = bucket * frames / buckets;
            let to = ((bucket + 1) * frames / buckets).max(from + 1).min(frames);
            left[from..to].iter().zip(&right[from..to]).fold(
                (0.0_f32, 0.0_f32),
                |(lo, hi), (l, r)| {
                    let mono = (l + r) * 0.5;
                    (lo.min(mono), hi.max(mono))
                },
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn audio(frames: usize) -> Arc<DecodedAudio> {
        let left: Vec<f32> = (0..frames).map(|i| i as f32 / frames as f32).collect();
        Arc::new(DecodedAudio::from_channels(
            44_100,
            left.clone(),
            left.iter().map(|s| -s).collect(),
            Vec::new(),
        ))
    }

    #[test]
    fn drum_rack_path_containing_the_pad_magic_still_parses() {
        let meta = daw_plugins::DrumPadMeta::default();
        let mut state = set_pad_sample_ref(&[], 0, &meta, SampleRef::whole("Media/ODPR/kick.wav"));
        state = set_pad_sample_ref(&state, 2, &meta, SampleRef::whole("snare.wav"));
        let mut paths = sample_ref_paths(daw_plugins::DRUM_RACK_ID, &state);
        paths.sort();
        assert_eq!(paths, ["Media/ODPR/kick.wav", "snare.wav"]);
        let kick = pad_sample_ref(&state, 0).unwrap();
        assert_eq!(kick.path, "Media/ODPR/kick.wav");
    }

    #[test]
    fn drum_rack_expansion_reports_the_total_frame_budget() {
        // Audit #22: pads past the rack budget were silently skipped.
        let meta = daw_plugins::DrumPadMeta::default();
        let mut state = Vec::new();
        for pad in 0..10 {
            state = set_pad_sample_ref(
                &state,
                pad,
                &meta,
                SampleRef::whole(format!("pad{pad}.wav")),
            );
        }
        let audio = audio(480_000);
        let expanded = expand_sample_refs_reporting(daw_plugins::DRUM_RACK_ID, &state, |_| {
            Ok(Arc::clone(&audio))
        })
        .unwrap();
        assert_eq!(
            expanded.warnings.len(),
            2,
            "10 x 480k frames exceeds the 4M budget: {:?}",
            expanded.warnings
        );
        assert!(expanded.warnings[0].contains("sample budget"));
        assert!(
            expand_sample_refs(daw_plugins::DRUM_RACK_ID, &state, |_| Ok(Arc::clone(
                &audio
            )))
            .is_err(),
            "strict expansion refuses the overflow"
        );
    }

    #[test]
    fn pad_reference_keeps_its_sample_rate() {
        // Audit #22: clearing PCM used to stamp sample_rate = 1 on the pad.
        let meta = daw_plugins::DrumPadMeta {
            sample_rate: 44_100,
            ..Default::default()
        };
        let state = set_pad_sample_ref(&[], 0, &meta, SampleRef::whole("kick.wav"));
        let metas = daw_plugins::parse_pad_metas(&state);
        assert_eq!(metas[0].sample_rate, 44_100);
    }

    #[test]
    fn relative_gm_soundfont_is_resolved_against_the_project_directory() {
        // Audit #3: the path was validated against the project dir but the
        // player resolved it against its process CWD.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("gm.sf2"), b"not a real font").unwrap();
        let state = daw_plugins::pack_gm_state("gm.sf2", 0, false, 0, 0.0, 0.0, 0.0);
        let mut cache = crate::AudioBufferCache::default();
        let (expanded, warnings) = expand_for_plugin_in_reporting(
            daw_plugins::GM_PLAYER_ID,
            &state,
            &mut cache,
            Some(dir.path()),
        )
        .unwrap();
        assert!(warnings.is_empty());
        let std::borrow::Cow::Owned(bytes) = expanded else {
            panic!("relative SoundFont must be rewritten");
        };
        let path = daw_plugins::gm_soundfont_path(&bytes).unwrap();
        let path = std::path::Path::new(&path);
        assert!(path.is_absolute(), "{path:?}");
        assert_eq!(path, dir.path().join("gm.sf2"));
    }

    #[test]
    fn drum_rack_expansion_skips_missing_pads_but_keeps_the_rest() {
        let meta = daw_plugins::DrumPadMeta::default();
        let mut state = set_pad_sample_ref(&[], 0, &meta, SampleRef::whole("kick.wav"));
        state = set_pad_sample_ref(&state, 1, &meta, SampleRef::whole("missing.wav"));
        let expanded = expand_sample_refs_reporting(daw_plugins::DRUM_RACK_ID, &state, |path| {
            if path == "kick.wav" {
                Ok(audio(1_000))
            } else {
                Err("file not found".to_owned())
            }
        })
        .unwrap();
        assert_eq!(expanded.warnings.len(), 1);
        assert!(expanded.warnings[0].contains("missing.wav"));
        let frames = pad_sample_frames(&expanded.state.unwrap());
        assert_eq!(frames[0], 1_000, "valid pad kept its PCM");
        assert_eq!(frames[1], 0, "missing pad stays silent");
    }

    #[test]
    fn sampler_reference_expands_to_the_same_state_as_inline_pcm() {
        let source = audio(1_000);
        let sample = SampleRef {
            path: "kick.wav".into(),
            start_frame: 100,
            frames: 500,
        };
        let slices = [(0_u32, 250_u32), (250, 500)];
        let reference = pack_sampler_ref_state(&[], &sample, Some((36, &slices)));
        assert!(reference.len() < 400, "reference form is tiny");
        assert_eq!(
            sample_ref_paths(daw_plugins::SAMPLER_ID, &reference),
            ["kick.wav"]
        );
        let expanded = expand_sample_refs(daw_plugins::SAMPLER_ID, &reference, |path| {
            assert_eq!(path, "kick.wav");
            Ok(Arc::clone(&source))
        })
        .unwrap()
        .unwrap();
        let inline = daw_plugins::sampler::pack_sliced_sampler_state(
            &[],
            44_100,
            &source.left_slice()[100..600],
            &source.right_slice()[100..600],
            36,
            &slices,
        );
        assert_eq!(expanded, inline);
        // Saving back from the plug-in compacts to the reference again,
        // keeping the plug-in's (possibly edited) parameters.
        let compact = compact_saved_state(daw_plugins::SAMPLER_ID, &expanded, &reference).unwrap();
        assert_eq!(compact, reference);
        // Inline blobs are left alone.
        assert_eq!(
            expand_sample_refs(daw_plugins::SAMPLER_ID, &inline, |_| unreachable!()).unwrap(),
            None
        );
        assert!(compact_saved_state(daw_plugins::SAMPLER_ID, &inline, &inline).is_none());
    }

    #[test]
    fn drum_rack_pad_references_round_trip_with_meta_edits() {
        let kick = audio(800);
        let snare = audio(300);
        let meta = daw_plugins::DrumPadMeta {
            one_shot: true,
            ..Default::default()
        };
        let mut state = set_pad_sample_ref(&[], 0, &meta, SampleRef::whole("kick.wav"));
        state = set_pad_sample_ref(&state, 2, &meta, SampleRef::whole("snare.wav"));
        assert!(state.len() < 2_000);
        let quieter = daw_plugins::DrumPadMeta {
            gain_db: -6.0,
            ..meta.clone()
        };
        state = update_pad_meta(&state, 0, &quieter);
        let mut paths = sample_ref_paths(daw_plugins::DRUM_RACK_ID, &state);
        paths.sort();
        assert_eq!(paths, ["kick.wav", "snare.wav"]);
        let expanded = expand_sample_refs(daw_plugins::DRUM_RACK_ID, &state, |path| {
            Ok(if path == "kick.wav" {
                Arc::clone(&kick)
            } else {
                Arc::clone(&snare)
            })
        })
        .unwrap()
        .unwrap();
        let metas = daw_plugins::parse_pad_metas(&expanded);
        assert_eq!(metas[0].frame_count, 800);
        assert_eq!(metas[0].gain_db, -6.0, "meta edit survives expansion");
        assert_eq!(metas[2].frame_count, 300);
        assert_eq!(metas[1].frame_count, 0);
        let compact = compact_saved_state(daw_plugins::DRUM_RACK_ID, &expanded, &state).unwrap();
        assert_eq!(compact, state);

        // Clearing a pad removes its reference.
        let cleared = clear_pad(&state, 0);
        assert_eq!(
            sample_ref_paths(daw_plugins::DRUM_RACK_ID, &cleared),
            ["snare.wav"]
        );
        // Relink rewrites paths.
        let relinked = remap_sample_ref_paths(daw_plugins::DRUM_RACK_ID, &cleared, |p| {
            Some(format!("Media/{p}"))
        })
        .unwrap();
        assert_eq!(
            sample_ref_paths(daw_plugins::DRUM_RACK_ID, &relinked),
            ["Media/snare.wav"]
        );
    }

    #[test]
    fn missing_files_fail_with_a_clear_error() {
        let reference = pack_sampler_ref_state(&[], &SampleRef::whole("gone.wav"), None);
        let err = expand_sample_refs(daw_plugins::SAMPLER_ID, &reference, |_| {
            Err("not found".into())
        })
        .unwrap_err();
        assert!(err.0.contains("gone.wav"), "{err}");
    }

    #[test]
    fn a_mounted_sampler_round_trips_its_reference() {
        use crate::clap_host::{BUILTIN_BUNDLE_PATH, ClapPluginRole, LoadedClapPlugin};
        let dir = std::env::temp_dir().join(format!("overdaw_sref_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wav = dir.join("hit.wav");
        let tone: Vec<f32> = (0..9_600)
            .map(|i| ((i as f32) * 0.03).sin() * 0.4)
            .collect();
        let interleaved: Vec<f32> = tone.iter().flat_map(|&s| [s, s]).collect();
        crate::audio_input::write_recording_wav(&wav, 48_000, &interleaved).unwrap();

        let reference = pack_sampler_ref_state(
            &[],
            &SampleRef::whole(wav.to_string_lossy().into_owned()),
            None,
        );
        let mut cache = crate::AudioBufferCache::default();
        let expanded = expand_for_plugin(daw_plugins::SAMPLER_ID, &reference, &mut cache)
            .unwrap()
            .into_owned();
        assert!(expanded.len() > 9_600 * 8, "plug-in receives inline PCM");
        let (mut sampler, node) = LoadedClapPlugin::load_from_path(
            std::path::Path::new(BUILTIN_BUNDLE_PATH),
            daw_plugins::SAMPLER_ID,
            "",
            ClapPluginRole::Instrument,
            48_000,
            256,
            Some(&expanded),
        )
        .unwrap();
        let saved = sampler.save_state().unwrap();
        assert_eq!(saved, expanded, "plug-in holds the expanded sample");
        let compact = compact_saved_state(daw_plugins::SAMPLER_ID, &saved, &reference).unwrap();
        assert_eq!(compact, reference, "the project keeps only the reference");
        sampler.deactivate_node(node);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_gm_soundfont_is_reported_not_silently_rendered() {
        let dir = tempfile::tempdir().unwrap();
        let present = dir.path().join("gm.sf2");
        std::fs::write(&present, b"sf2").unwrap();
        let mut cache = crate::AudioBufferCache::default();
        let blob =
            daw_plugins::pack_gm_state(&present.to_string_lossy(), 0, false, 0, 0.0, 0.0, 0.0);
        let (state, warnings) =
            expand_for_plugin_in_reporting(daw_plugins::GM_PLAYER_ID, &blob, &mut cache, None)
                .unwrap();
        assert!(warnings.is_empty());
        assert_eq!(state.as_ref(), blob.as_slice(), "GM state passes through");
        // Relative paths resolve against the project folder.
        let relative = daw_plugins::pack_gm_state("gm.sf2", 0, false, 0, 0.0, 0.0, 0.0);
        let (_, warnings) = expand_for_plugin_in_reporting(
            daw_plugins::GM_PLAYER_ID,
            &relative,
            &mut cache,
            Some(dir.path()),
        )
        .unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        let gone = daw_plugins::pack_gm_state(
            &dir.path().join("moved.sf2").to_string_lossy(),
            0,
            false,
            0,
            0.0,
            0.0,
            0.0,
        );
        let (_, warnings) =
            expand_for_plugin_in_reporting(daw_plugins::GM_PLAYER_ID, &gone, &mut cache, None)
                .unwrap();
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("SoundFont"), "{warnings:?}");
    }
}
````

### FILE `crates/daw-engine/src/sequencer.rs` (1809 lines, 64.1 KB)

````rust
//! Sample-accurate MIDI event sequencer with drift-free loop wrapping
//! and multi-track [`NoteSink`] dispatch.

use daw_core::{
    ControlChaseIndex, ControlEvent, DEFAULT_BPM, LoopRegion, MidiControlKind, NoteEvent,
    NoteEventKind, PPQ, PreparedSequence, SequenceData, SequenceNoteIndex, TempoMap, clamp_bpm,
    next_loop_segment,
};

use crate::synth::NoteSource;

/// Song-timeline context supplied to [`NoteSink::render_chunk`].
#[derive(Debug, Clone, Copy)]
pub struct AudioRenderContext<'a> {
    pub start_sample: u64,
    pub playing: bool,
    pub loop_region: LoopRegion,
    pub tempo_map: &'a TempoMap,
    pub sample_rate: u32,
}

impl AudioRenderContext<'_> {
    pub(crate) fn tick_to_sample(self, tick: u64) -> u64 {
        self.tempo_map.tick_to_sample(tick, self.sample_rate)
    }

    pub(crate) fn loop_samples(self) -> Option<(u64, u64)> {
        if !self.loop_region.enabled {
            return None;
        }
        let start = self.tick_to_sample(self.loop_region.start_tick);
        let end = self.tick_to_sample(self.loop_region.end_tick);
        (end > start).then_some((start, end))
    }
}

/// Real-time target receiving sample-accurate sequencer note events and rendering chunks.
pub trait NoteSink {
    fn note_on(
        &mut self,
        track_id: u64,
        pitch: u8,
        velocity: u8,
        source: NoteSource,
        note_id: Option<u64>,
    );

    fn note_off(&mut self, track_id: u64, pitch: u8, source: NoteSource, note_id: Option<u64>);

    /// Sequencer/live controller change (sustain, mod wheel, expression, …).
    /// Default: ignored (sinks without controller support stay silent).
    fn control_change(&mut self, _track_id: u64, _cc: u8, _value: u8, _source: NoteSource) {}

    /// Sequencer/live pitch bend (`-8192..=8191`). Default: ignored.
    fn pitch_bend(&mut self, _track_id: u64, _bend: i16, _source: NoteSource) {}

    fn release_source(&mut self, source: NoteSource);

    fn release_sequencer_voices_except(&mut self, keep: impl FnMut(u64, u64, u8) -> bool);

    fn render_chunk(
        &mut self,
        left: &mut [f32],
        right: &mut [f32],
        frames: usize,
        audio_ctx: Option<AudioRenderContext<'_>>,
    );
}

/// Schedules pre-sorted [`SequenceData`] events into a [`NoteSink`] with exact
/// sample offsets inside every rendered audio block.
pub struct Sequencer {
    sequence: Box<SequenceData>,
    notes: SequenceNoteIndex,
    notes_indexed: bool,
    chase_pending: bool,
    playing: bool,
    tempo_map: TempoMap,
    sample_rate: u32,
    loop_region: LoopRegion,
    /// Preallocated latest-per-key control events collected during a chase
    /// (reverse scan), fired in forward order afterwards. Capacity covers
    /// the maximum distinct keys from a sanitized project (`MAX_TRACKS`
    /// (64) tracks × 129 kinds), so chasing never allocates.
    chase_scratch: Vec<ControlEvent>,
    /// Checkpointed controller-chase index of the current prepared sequence
    /// (stale after a legacy unprepared swap; see `ControlChaseIndex::covers`).
    controls: ControlChaseIndex,
    playhead_sample: u64,
    next_event_idx: usize,
    next_control_idx: usize,
    applied_seek_generation: u64,
}

impl Sequencer {
    /// Creates a stopped sequencer loaded with `initial_sequence` and `loop_region`.
    #[must_use]
    pub fn new(sample_rate: u32, initial_sequence: SequenceData, loop_region: LoopRegion) -> Self {
        let loop_end_tick = if loop_region.is_valid() {
            loop_region.end_tick
        } else {
            loop_region.start_tick.saturating_add(u64::from(PPQ))
        };

        let PreparedSequence {
            sequence,
            notes,
            controls,
        } = PreparedSequence::new(initial_sequence);
        Self {
            sequence,
            notes,
            controls,
            notes_indexed: true,
            chase_pending: false,
            playing: false,
            tempo_map: TempoMap::constant(DEFAULT_BPM),
            sample_rate: sample_rate.max(1),
            loop_region: LoopRegion {
                end_tick: loop_end_tick,
                ..loop_region
            },
            chase_scratch: Vec::with_capacity(daw_core::MAX_TRACKS * 129),
            playhead_sample: 0,
            next_event_idx: 0,
            next_control_idx: 0,
            applied_seek_generation: 0,
        }
    }

    /// Smoothly rescales `playhead_sample` for a new sample rate without tick rounding
    /// or rewinding `next_event_idx`.
    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        let new_sr = sample_rate.max(1);
        if new_sr == self.sample_rate {
            return;
        }
        let scaled =
            (self.playhead_sample as f64) * (f64::from(new_sr) / f64::from(self.sample_rate));
        self.sample_rate = new_sr;
        self.playhead_sample = if scaled.is_finite() && scaled >= 0.0 {
            scaled.round() as u64
        } else {
            0
        };
        self.clamp_playhead_below_loop_end();
    }

    /// Changes a constant project's tempo while keeping the playhead's fractional tick.
    pub fn set_bpm(&mut self, bpm: f64) {
        let new_bpm = clamp_bpm(bpm);
        let old_bpm = self.tempo_map.base_bpm();
        if !self.tempo_map.is_constant() || new_bpm == old_bpm {
            return;
        }
        self.playhead_sample = (self.playhead_sample as f64 * (old_bpm / new_bpm)).round() as u64;
        // Constant maps own no segment allocation.
        self.tempo_map = TempoMap::constant(new_bpm);
        self.clamp_playhead_below_loop_end();
    }

    /// Replaces the song tempo map and returns the old map for off-thread disposal.
    #[must_use]
    pub fn swap_tempo_map(&mut self, tempo_map: TempoMap) -> TempoMap {
        let old = std::mem::replace(&mut self.tempo_map, tempo_map);
        let sample = self.playhead_sample;
        let rate = self.sample_rate;
        let within_loop_end = self.loop_region.enabled
            && sample < old.tick_to_sample(self.loop_region.end_tick, rate);

        // Keep the sub-tick offset from the same tick's rounded sample in both maps.
        let tick = old.sample_to_tick(sample, rate);
        let old_anchor = old.tick_to_sample(tick, rate);
        let new_anchor = self.tick_to_sample(tick);
        let before_anchor = sample < old_anchor;
        let tempo_tick = tick.saturating_sub(u64::from(before_anchor));
        let ratio = old.bpm_at_tick(tempo_tick) / self.tempo_map.bpm_at_tick(tempo_tick);
        let offset = (sample.abs_diff(old_anchor) as f64 * ratio).round() as u64;
        self.playhead_sample = if before_anchor {
            new_anchor.saturating_sub(offset)
        } else {
            new_anchor.saturating_add(offset)
        };

        if self.playing && !self.chase_pending {
            // Keep rounding from crossing an event when a sequence refresh follows the map edit.
            if let Some(index) = self.next_event_idx.checked_sub(1) {
                let previous = self.tick_to_sample(self.sequence.events[index].tick);
                self.playhead_sample = self.playhead_sample.max(previous.saturating_add(1));
            }
            if let Some(next) = self.sequence.events.get(self.next_event_idx) {
                self.playhead_sample = self.playhead_sample.min(self.tick_to_sample(next.tick));
            }
            if let Some(next) = self.sequence.control_events.get(self.next_control_idx) {
                self.playhead_sample = self.playhead_sample.min(self.tick_to_sample(next.tick));
            }
        }
        if within_loop_end {
            self.clamp_playhead_below_loop_end();
        }
        // A pending chase follows a seek, start, or wrap where voices have been released.
        // Otherwise the cursor already records which events have sounded across rounding.
        if self.chase_pending {
            self.resync_event_idx(self.playhead_sample);
        }
        old
    }

    /// Returns the active tempo in BPM.
    #[must_use]
    pub fn bpm(&self) -> f64 {
        self.tempo_map
            .bpm_at_sample(self.playhead_sample, self.sample_rate)
    }

    /// Starts or pauses playback at the current playhead.
    pub fn set_playing(&mut self, playing: bool, sink: &mut impl NoteSink) {
        if self.playing == playing {
            return;
        }
        self.playing = playing;
        if playing {
            self.resync_event_idx(self.playhead_sample);
        } else {
            sink.release_source(NoteSource::Sequencer);
        }
        self.chase_pending = playing;
    }

    /// Stops playback, releases sequencer voices, and rewinds to loop start (or tick 0).
    pub fn stop_and_rewind(&mut self, generation: u64, sink: &mut impl NoteSink) {
        self.playing = false;
        self.chase_pending = false;
        sink.release_source(NoteSource::Sequencer);
        let target_tick = if self.loop_region.enabled {
            self.loop_region.start_tick
        } else {
            0
        };
        self.playhead_sample = self.tick_to_sample(target_tick);
        self.resync_event_idx(self.playhead_sample);
        self.applied_seek_generation = self.applied_seek_generation.max(generation);
    }

    /// Seeks the playhead to `tick` and releases any sounding sequencer voices.
    pub fn seek_tick(&mut self, tick: u64, generation: u64, sink: &mut impl NoteSink) {
        sink.release_source(NoteSource::Sequencer);
        self.playhead_sample = self.tick_to_sample(tick);
        self.resync_event_idx(self.playhead_sample);
        self.chase_pending = self.playing;
        self.applied_seek_generation = self.applied_seek_generation.max(generation);
    }

    /// Most recent seek/rewind generation applied by the sequencer.
    #[must_use]
    pub const fn applied_seek_generation(&self) -> u64 {
        self.applied_seek_generation
    }

    pub fn acknowledge_transport(&mut self, generation: u64) {
        self.applied_seek_generation = self.applied_seek_generation.max(generation);
    }

    /// Enables or disables loop wrapping.
    pub fn set_loop_enabled(&mut self, enabled: bool) {
        self.loop_region.enabled = enabled;
    }

    /// Updates loop bounds in PPQ ticks (ignores degenerate zero-length ranges).
    pub fn set_loop_range(&mut self, start_tick: u64, end_tick: u64) {
        if end_tick > start_tick {
            self.loop_region.start_tick = start_tick;
            self.loop_region.end_tick = end_tick;
        }
    }

    /// Replaces the active sequence snapshot and returns the old one for UI-thread dropping.
    ///
    /// Keeps loop bounds unchanged and preserves active sequencer voices whose first
    /// remaining event for `(track_id, note_id)` is `NoteOff` with matching `pitch`.
    #[must_use]
    pub fn swap_sequence(
        &mut self,
        new_sequence: Box<SequenceData>,
        sink: &mut impl NoteSink,
    ) -> Box<SequenceData> {
        let playhead_sample = self.playhead_sample;
        let next_idx = new_sequence
            .events
            .partition_point(|ev| self.tick_to_sample(ev.tick) < playhead_sample);
        let next_control_idx = new_sequence
            .control_events
            .partition_point(|ev| self.tick_to_sample(ev.tick) < playhead_sample);

        sink.release_sequencer_voices_except(|track_id, note_id, pitch| {
            new_sequence.events[next_idx..]
                .iter()
                .find(|ev| ev.track_id == track_id && ev.note_id == note_id)
                .is_some_and(|ev| ev.kind == NoteEventKind::NoteOff && ev.pitch == pitch)
        });

        let old = std::mem::replace(&mut self.sequence, new_sequence);
        self.notes_indexed = false;
        self.next_event_idx = next_idx;
        self.next_control_idx = next_control_idx;
        old
    }

    /// Swaps a sequence whose active notes can be looked up at seek points and during edits.
    /// Exchanges contents with `new_sequence` in place, which then holds the
    /// previous sequence (no allocation or deallocation here).
    pub fn swap_prepared_sequence(
        &mut self,
        new_sequence: &mut PreparedSequence,
        sink: &mut impl NoteSink,
    ) {
        let playhead_sample = self.playhead_sample;
        let position = |tick| self.tick_to_sample(tick);
        let next_idx = new_sequence
            .sequence
            .events
            .partition_point(|ev| position(ev.tick) < playhead_sample);
        let next_control_idx = new_sequence
            .sequence
            .control_events
            .partition_point(|ev| position(ev.tick) < playhead_sample);
        sink.release_sequencer_voices_except(|track_id, note_id, pitch| {
            new_sequence
                .notes
                .note(track_id, note_id)
                .is_some_and(|(event, end)| {
                    event.pitch == pitch
                        && position(event.tick) < playhead_sample
                        && position(end) >= playhead_sample
                })
        });

        self.next_event_idx = next_idx;
        self.next_control_idx = next_control_idx;
        self.notes_indexed = true;
        std::mem::swap(&mut self.sequence, &mut new_sequence.sequence);
        std::mem::swap(&mut self.notes, &mut new_sequence.notes);
        std::mem::swap(&mut self.controls, &mut new_sequence.controls);
    }

    /// Returns whether transport playback is active.
    #[must_use]
    pub const fn is_playing(&self) -> bool {
        self.playing
    }

    /// Returns whether loop mode is active.
    #[must_use]
    pub const fn is_loop_enabled(&self) -> bool {
        self.loop_region.enabled
    }

    /// Returns the current playhead sample index.
    #[must_use]
    pub const fn playhead_sample(&self) -> u64 {
        self.playhead_sample
    }

    /// Returns the current playhead tick floored to avoid premature beat flicker.
    #[must_use]
    pub fn playhead_tick_display(&self) -> u64 {
        self.tempo_map
            .sample_to_tick_floor(self.playhead_sample, self.sample_rate)
    }

    /// Active track automation from the current sequence.
    #[must_use]
    pub fn automation(&self) -> &[daw_core::TrackAutomation] {
        &self.sequence.automation
    }

    /// Master fader automation from the current sequence.
    #[must_use]
    pub fn master_volume_automation(&self) -> &[daw_core::AutomationPoint] {
        &self.sequence.master_volume
    }

    /// Master insert plug-in automation from the current sequence.
    #[must_use]
    pub fn master_param_automation(&self) -> &[daw_core::ParamAutomation] {
        &self.sequence.master_params
    }

    /// Whether any track or master automation is active (so the engine must
    /// step in short chunks even when only the master is automated).
    #[must_use]
    pub fn has_any_automation(&self) -> bool {
        !self.sequence.automation.is_empty()
            || !self.sequence.master_volume.is_empty()
            || !self.sequence.master_params.is_empty()
    }

    /// Tick of the audio that entered the mix `delay` samples before the playhead, i.e.
    /// what a stage behind `delay` samples of plug-in latency is processing now. While
    /// looping it wraps back to the end of the loop instead of stopping at the loop start.
    #[must_use]
    pub fn tick_delayed_by(&self, delay: u64) -> u64 {
        let mut sample = self.playhead_sample.saturating_sub(delay);
        if self.playing
            && self.loop_region.enabled
            && delay > 0
            && let (start, end) = (
                self.tempo_map
                    .tick_to_sample(self.loop_region.start_tick, self.sample_rate),
                self.tempo_map
                    .tick_to_sample(self.loop_region.end_tick, self.sample_rate),
            )
            && end > start
            && (start..end).contains(&self.playhead_sample)
            && self.playhead_sample.saturating_sub(start) < delay
        {
            let behind = (delay - (self.playhead_sample - start)) % (end - start);
            sample = end - behind;
        }
        self.tempo_map.sample_to_tick(sample, self.sample_rate)
    }

    /// Returns the nearest playhead tick.
    #[must_use]
    pub fn playhead_tick(&self) -> u64 {
        self.tempo_map
            .sample_to_tick(self.playhead_sample, self.sample_rate)
    }

    /// Render context at the current playhead (chunk-start transport for
    /// stages that process whole chunks, e.g. master-bus inserts).
    #[must_use]
    pub fn render_context(&self) -> AudioRenderContext<'_> {
        AudioRenderContext {
            start_sample: self.playhead_sample,
            playing: self.playing,
            loop_region: self.loop_region,
            tempo_map: &self.tempo_map,
            sample_rate: self.sample_rate,
        }
    }

    /// Advances sequencer playback by `frames` and renders audio through `sink`.
    ///
    /// Performs zero heap allocations and zero deallocations.
    pub fn process_block(
        &mut self,
        sink: &mut impl NoteSink,
        left: &mut [f32],
        right: &mut [f32],
        frames: usize,
    ) {
        let frames = frames.min(left.len()).min(right.len());
        if frames == 0 {
            return;
        }

        if !self.playing {
            sink.render_chunk(
                left,
                right,
                frames,
                Some(self.audio_context(self.playhead_sample)),
            );
            return;
        }

        let loop_samples = self.audio_context(self.playhead_sample).loop_samples();
        let (loop_start_sample, loop_end_sample) = loop_samples.unwrap_or_default();
        let mut remaining = frames;
        let mut out_offset = 0_usize;

        while remaining > 0 {
            let mut step = next_loop_segment(
                self.playhead_sample,
                remaining as u64,
                loop_start_sample,
                loop_end_sample,
                loop_samples.is_some(),
            );
            if let Some(boundary) = self
                .tempo_map
                .next_change_sample(step.seg_start_sample, self.sample_rate)
                && boundary - step.seg_start_sample < step.frames
            {
                // A tempo change inside the span ends this render without wrapping the loop.
                step.frames = boundary - step.seg_start_sample;
                step.next_cursor_sample = boundary;
                step.hit_loop_end = false;
            }
            let seg_frames = step.frames as usize;
            if seg_frames == 0 {
                break;
            }

            if step.seg_start_sample < self.playhead_sample {
                sink.release_source(NoteSource::Sequencer);
                self.resync_event_idx(step.seg_start_sample);
                self.chase_pending = true;
            }
            if std::mem::take(&mut self.chase_pending) {
                self.chase_at(step.seg_start_sample, None, sink);
            }

            let seg_end_sample = step.seg_start_sample.saturating_add(step.frames);
            let mut cursor = step.seg_start_sample;
            let mut rendered = 0_usize;

            while rendered < seg_frames {
                // Merge-step notes and controller events by sample position.
                // Controller wins a tie so sustain-down / bend lands before the
                // note-on it shapes on the same tick.
                let note_ev = self.sequence.events.get(self.next_event_idx).copied();
                let ctrl_ev = self
                    .sequence
                    .control_events
                    .get(self.next_control_idx)
                    .copied();
                let note_sample = note_ev.map(|ev| self.tick_to_sample(ev.tick));
                let ctrl_sample = ctrl_ev.map(|ev| self.tick_to_sample(ev.tick));
                let (ev_sample, is_control) = match (ctrl_sample, note_sample) {
                    (Some(c), Some(n)) if c <= n => (c, true),
                    (Some(c), None) => (c, true),
                    (None, Some(n)) => (n, false),
                    (Some(_), Some(n)) => (n, false),
                    (None, None) => break,
                };
                if ev_sample >= seg_end_sample {
                    break;
                }

                if ev_sample > cursor {
                    let chunk = (ev_sample - cursor) as usize;
                    let start = out_offset + rendered;
                    sink.render_chunk(
                        &mut left[start..],
                        &mut right[start..],
                        chunk,
                        Some(self.audio_context(cursor)),
                    );
                    rendered += chunk;
                    cursor = ev_sample;
                }

                if is_control {
                    let ctrl = ctrl_ev.expect("control sample implies a control event");
                    fire_control_event(ctrl, sink);
                    self.next_control_idx += 1;
                    continue;
                }
                let ev = note_ev.expect("note sample implies a note event");
                match ev.kind {
                    NoteEventKind::NoteOn => {
                        sink.note_on(
                            ev.track_id,
                            ev.pitch,
                            ev.velocity,
                            NoteSource::Sequencer,
                            Some(ev.note_id),
                        );
                    }
                    NoteEventKind::NoteOff => {
                        sink.note_off(
                            ev.track_id,
                            ev.pitch,
                            NoteSource::Sequencer,
                            Some(ev.note_id),
                        );
                    }
                }
                self.next_event_idx += 1;
            }

            if rendered < seg_frames {
                let tail = seg_frames - rendered;
                let start = out_offset + rendered;
                sink.render_chunk(
                    &mut left[start..],
                    &mut right[start..],
                    tail,
                    Some(self.audio_context(cursor)),
                );
            }

            if step.hit_loop_end {
                while let Some(ctrl) = self
                    .sequence
                    .control_events
                    .get(self.next_control_idx)
                    .copied()
                {
                    let ctrl_sample = self.tick_to_sample(ctrl.tick);
                    if ctrl_sample > loop_end_sample {
                        break;
                    }
                    // Events exactly at the loop end belong to the next pass,
                    // not this one: firing them here applies the next bar's
                    // CC (filter sweeps, program changes) inside the loop.
                    // The one exception is pedal-up, which must release the
                    // notes this pass is about to abandon.
                    if ctrl_sample == loop_end_sample
                        && !matches!(ctrl.kind, MidiControlKind::ControlChange(64))
                    {
                        break;
                    }
                    if ctrl_sample == loop_end_sample && ctrl.value >= 64 {
                        break;
                    }
                    fire_control_event(ctrl, sink);
                    self.next_control_idx += 1;
                }
                while let Some(ev) = self.sequence.events.get(self.next_event_idx).copied() {
                    let ev_sample = self.tick_to_sample(ev.tick);
                    if ev_sample > loop_end_sample {
                        break;
                    }
                    if ev.kind == NoteEventKind::NoteOff {
                        sink.note_off(
                            ev.track_id,
                            ev.pitch,
                            NoteSource::Sequencer,
                            Some(ev.note_id),
                        );
                    }
                    self.next_event_idx += 1;
                }
                sink.release_source(NoteSource::Sequencer);
                self.resync_event_idx(loop_start_sample);
                self.chase_pending = true;
            }

            self.playhead_sample = step.next_cursor_sample;
            out_offset += seg_frames;
            remaining -= seg_frames;
        }
    }

    fn audio_context(&self, start_sample: u64) -> AudioRenderContext<'_> {
        AudioRenderContext {
            start_sample,
            playing: self.playing,
            loop_region: self.loop_region,
            tempo_map: &self.tempo_map,
            sample_rate: self.sample_rate,
        }
    }

    fn tick_to_sample(&self, tick: u64) -> u64 {
        self.tempo_map.tick_to_sample(tick, self.sample_rate)
    }

    fn clamp_playhead_below_loop_end(&mut self) {
        if let Some((_, end)) = self.audio_context(self.playhead_sample).loop_samples() {
            self.playhead_sample = self.playhead_sample.min(end - 1);
        }
    }

    fn resync_event_idx(&mut self, target_sample: u64) {
        self.next_event_idx = self
            .sequence
            .events
            .partition_point(|ev| self.tick_to_sample(ev.tick) < target_sample);
        self.next_control_idx = self
            .sequence
            .control_events
            .partition_point(|ev| self.tick_to_sample(ev.tick) < target_sample);
    }

    pub(crate) fn restore_track_notes(&mut self, track_id: u64, sink: &mut impl NoteSink) {
        if self.playing && !self.chase_pending {
            self.chase_at(self.playhead_sample, Some(track_id), sink);
        }
    }

    fn chase_at(&mut self, target_sample: u64, track: Option<u64>, sink: &mut impl NoteSink) {
        // Chase controllers *before* notes: a note-on chased at a seek must
        // already hear the sustained-pedal / pitch-bend state it starts under,
        // and a recording sink must record the controller first.
        let controls = &self.sequence.control_events;
        let before = controls.partition_point(|ev| self.tick_to_sample(ev.tick) < target_sample);
        if self.notes_indexed && self.controls.covers(controls) {
            // Checkpointed index: at most one checkpoint span is scanned.
            self.controls
                .visit_latest_before(controls, before, track, |ev| {
                    fire_control_event(ev, sink);
                });
        } else {
            // Legacy (unprepared) sequence: reverse scan. The first event met
            // per (track, kind) is the latest. Seen-set is a fixed per-track
            // kind bitset (CC 0..=127 + pitch bend = 129 kinds, <= MAX_TRACKS
            // tracks) on the stack — linear in event count, zero allocation.
            // Latest events are collected (reverse order) into the preallocated
            // scratch, then fired in forward tick order.
            let mut seen: [(u64, [u64; 3]); daw_core::MAX_TRACKS] =
                [(0, [0; 3]); daw_core::MAX_TRACKS];
            let mut seen_count = 0_usize;
            let scratch = &mut self.chase_scratch;
            scratch.clear();
            for ev in controls[..before].iter().rev() {
                if track.is_some_and(|track| ev.track_id != track) {
                    continue;
                }
                let kind_idx = match ev.kind {
                    MidiControlKind::ControlChange(cc) => usize::from(cc),
                    MidiControlKind::PitchBend => 128,
                };
                let mask = match seen[..seen_count]
                    .iter_mut()
                    .find(|(id, _)| *id == ev.track_id)
                {
                    Some((_, mask)) => mask,
                    None => {
                        if seen_count >= seen.len() {
                            continue;
                        }
                        seen[seen_count] = (ev.track_id, [0; 3]);
                        seen_count += 1;
                        &mut seen[seen_count - 1].1
                    }
                };
                let bit = 1_u64 << (kind_idx % 64);
                if mask[kind_idx / 64] & bit != 0 {
                    continue;
                }
                mask[kind_idx / 64] |= bit;
                if scratch.len() < scratch.capacity() {
                    scratch.push(*ev);
                }
            }
            for ev in scratch.iter().rev() {
                fire_control_event(*ev, sink);
            }
        }

        let position = |tick| self.tick_to_sample(tick);
        let mut trigger = |event: NoteEvent, end_tick| {
            if track.is_none_or(|track| event.track_id == track)
                && position(event.tick) < target_sample
                && position(end_tick) > target_sample
            {
                sink.note_on(
                    event.track_id,
                    event.pitch,
                    event.velocity,
                    NoteSource::Sequencer,
                    Some(event.note_id),
                );
            }
        };

        if self.notes_indexed {
            let tick = self
                .tempo_map
                .sample_to_tick_floor(target_sample, self.sample_rate);
            self.notes
                .visit(tick.saturating_sub(1), tick.saturating_add(2), trigger);
        } else {
            let (before, after) = self.sequence.events.split_at(self.next_event_idx);
            for &end in after
                .iter()
                .filter(|event| event.kind == NoteEventKind::NoteOff)
            {
                if let Some(&start) = before
                    .iter()
                    .rev()
                    .find(|event| event.track_id == end.track_id && event.note_id == end.note_id)
                    && start.kind == NoteEventKind::NoteOn
                {
                    trigger(start, end.tick);
                }
            }
        }
    }
}

/// Fires one sequencer controller event into `sink` (allocation-free).
fn fire_control_event(ev: ControlEvent, sink: &mut impl NoteSink) {
    match ev.kind {
        MidiControlKind::ControlChange(cc) => {
            sink.control_change(
                ev.track_id,
                cc,
                ev.value.clamp(0, 127) as u8,
                NoteSource::Sequencer,
            );
        }
        MidiControlKind::PitchBend => {
            sink.pitch_bend(
                ev.track_id,
                ev.value.clamp(-8192, 8191),
                NoteSource::Sequencer,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synth::Synth;
    use daw_core::{AdsrParams, NoteEvent, TempoPoint, TimeSignature};

    struct SingleSynthSink {
        track_id: u64,
        synth: Synth,
    }

    impl SingleSynthSink {
        fn new(track_id: u64, sample_rate: u32) -> Self {
            Self {
                track_id,
                synth: Synth::new(sample_rate),
            }
        }
    }

    impl NoteSink for SingleSynthSink {
        fn note_on(
            &mut self,
            track_id: u64,
            pitch: u8,
            velocity: u8,
            source: NoteSource,
            note_id: Option<u64>,
        ) {
            if track_id == self.track_id {
                self.synth.note_on(pitch, velocity, source, note_id);
            }
        }

        fn note_off(&mut self, track_id: u64, pitch: u8, source: NoteSource, note_id: Option<u64>) {
            if track_id == self.track_id {
                self.synth.note_off(pitch, source, note_id);
            }
        }

        fn control_change(&mut self, track_id: u64, cc: u8, value: u8, source: NoteSource) {
            if track_id == self.track_id {
                self.synth.control_change(cc, value, source);
            }
        }

        fn pitch_bend(&mut self, track_id: u64, bend: i16, source: NoteSource) {
            if track_id == self.track_id {
                self.synth.pitch_bend(bend, source);
            }
        }

        fn release_source(&mut self, source: NoteSource) {
            self.synth.release_source(source);
        }

        fn release_sequencer_voices_except(&mut self, mut keep: impl FnMut(u64, u64, u8) -> bool) {
            let tid = self.track_id;
            self.synth
                .release_sequencer_voices_except(|nid, pitch| keep(tid, nid, pitch));
        }

        fn render_chunk(
            &mut self,
            left: &mut [f32],
            right: &mut [f32],
            frames: usize,
            _audio_ctx: Option<AudioRenderContext<'_>>,
        ) {
            self.synth.render_add(left, right, frames);
        }
    }

    #[derive(Default)]
    struct RecordingSink {
        rendered: usize,
        notes: Vec<(usize, NoteEventKind)>,
        controls: Vec<(usize, MidiControlKind, i16)>,
        chunks: Vec<(u64, usize, f64)>,
        /// Cross-type arrival order: 0 note-on, 1 note-off, 2 control, 3 bend.
        order: Vec<u8>,
    }

    impl NoteSink for RecordingSink {
        fn note_on(&mut self, _: u64, _: u8, _: u8, _: NoteSource, _: Option<u64>) {
            self.order.push(0);
            self.notes.push((self.rendered, NoteEventKind::NoteOn));
        }

        fn note_off(&mut self, _: u64, _: u8, _: NoteSource, _: Option<u64>) {
            self.order.push(1);
            self.notes.push((self.rendered, NoteEventKind::NoteOff));
        }

        fn control_change(&mut self, _: u64, cc: u8, value: u8, _: NoteSource) {
            self.order.push(2);
            self.controls.push((
                self.rendered,
                MidiControlKind::ControlChange(cc),
                i16::from(value),
            ));
        }

        fn pitch_bend(&mut self, _: u64, bend: i16, _: NoteSource) {
            self.order.push(3);
            self.controls
                .push((self.rendered, MidiControlKind::PitchBend, bend));
        }

        fn release_source(&mut self, _: NoteSource) {}

        fn release_sequencer_voices_except(&mut self, _: impl FnMut(u64, u64, u8) -> bool) {}

        fn render_chunk(
            &mut self,
            _: &mut [f32],
            _: &mut [f32],
            frames: usize,
            ctx: Option<AudioRenderContext<'_>>,
        ) {
            let ctx = ctx.unwrap();
            let bpm = ctx
                .tempo_map
                .bpm_at_sample(ctx.start_sample, ctx.sample_rate);
            self.chunks.push((ctx.start_sample, frames, bpm));
            self.rendered += frames;
        }
    }

    fn single_note(start_tick: u64, end_tick: u64) -> SequenceData {
        let on = NoteEvent {
            tick: start_tick,
            kind: NoteEventKind::NoteOn,
            track_id: 1,
            note_id: 1,
            pitch: 60,
            velocity: 100,
        };
        SequenceData {
            events: vec![
                on,
                NoteEvent {
                    tick: end_tick,
                    kind: NoteEventKind::NoteOff,
                    velocity: 0,
                    ..on
                },
            ],
            ..Default::default()
        }
    }

    #[test]
    fn delayed_ticks_wrap_to_the_loop_end_just_after_the_loop_restarts() {
        // 120 BPM at 9 600 Hz with 960 PPQ: one tick is 5 samples. Loop ticks 480..1 440.
        let loop_region = LoopRegion {
            enabled: true,
            start_tick: 480,
            end_tick: 1_440,
        };
        let mut sequencer = Sequencer::new(9_600, single_note(500, 520), loop_region);
        let mut sink = RecordingSink::default();
        sequencer.seek_tick(490, 1, &mut sink);
        sequencer.set_playing(true, &mut sink);
        assert_eq!(sequencer.tick_delayed_by(0), 490);
        // 10 ticks after the loop start; 60 ticks of latency reach 50 back from the end.
        assert_eq!(sequencer.tick_delayed_by(300), 1_390);
        assert_eq!(sequencer.tick_delayed_by(50), 480);
        sequencer.set_playing(false, &mut sink);
        assert_eq!(sequencer.tick_delayed_by(300), 430, "stopped: no wrap");
    }

    #[test]
    fn loop_crossing_a_tempo_change_splits_chunks_and_repeats_midi_on_exact_samples() {
        let loop_region = LoopRegion {
            enabled: true,
            start_tick: 480,
            end_tick: 1_320,
        };
        let mut sequencer = Sequencer::new(8_000, single_note(1_200, 1_320), loop_region);
        let mut sink = RecordingSink::default();
        let map = TempoMap::new(
            120.0,
            &[TempoPoint {
                tick: 960,
                bpm: 60.0,
            }],
        );
        let _ = sequencer.swap_tempo_map(map);
        sequencer.seek_tick(480, 1, &mut sink);
        sequencer.set_playing(true, &mut sink);

        let frames = 9_001;
        let (mut left, mut right) = (vec![0.0; frames], vec![0.0; frames]);
        sequencer.process_block(&mut sink, &mut left, &mut right, frames);

        assert_eq!(sequencer.playhead_sample(), 6_001);
        assert_eq!(
            sink.notes,
            [
                (4_000, NoteEventKind::NoteOn),
                (5_000, NoteEventKind::NoteOff),
                (9_000, NoteEventKind::NoteOn),
            ]
        );
        assert_eq!(
            sink.chunks,
            [
                (2_000, 2_000, 120.0),
                (4_000, 2_000, 60.0),
                (6_000, 1_000, 60.0),
                (2_000, 2_000, 120.0),
                (4_000, 2_000, 60.0),
                (6_000, 1, 60.0),
            ]
        );
    }

    #[test]
    fn tempo_edit_retains_dispatched_notes_and_seek_chases_at_the_new_tempo() {
        let region = LoopRegion::bars(0, 1, TimeSignature::FOUR_FOUR, false);
        let mut sequencer = Sequencer::new(48_000, single_note(960, 1_200), region);
        let mut sink = RecordingSink::default();
        sequencer.set_playing(true, &mut sink);
        let (mut left, mut right) = (vec![0.0; 24_001], vec![0.0; 24_001]);
        sequencer.process_block(&mut sink, &mut left, &mut right, 24_001);

        // The edit would round back onto the note-on, so retain the first sample after it.
        let map = TempoMap::new(
            120.0,
            &[TempoPoint {
                tick: 480,
                bpm: 300.0,
            }],
        );
        let _ = sequencer.swap_tempo_map(map);
        assert_eq!(sequencer.playhead_sample(), 16_801);
        assert_eq!(sequencer.playhead_tick(), 960);
        sequencer.swap_prepared_sequence(
            &mut PreparedSequence::new(single_note(960, 1_200)),
            &mut sink,
        );
        sequencer.process_block(&mut sink, &mut left, &mut right, 2_401);
        assert_eq!(
            sink.notes,
            [
                (24_000, NoteEventKind::NoteOn),
                (26_400, NoteEventKind::NoteOff)
            ]
        );

        sequencer.seek_tick(1_100, 1, &mut sink);
        sequencer.process_block(&mut sink, &mut left, &mut right, 1);
        assert_eq!(sink.notes.last(), Some(&(26_402, NoteEventKind::NoteOn)));
    }

    #[test]
    fn sequencer_triggers_notes_at_exact_sample_offset_and_preserves_live_notes_across_wrap() {
        let seq = SequenceData {
            events: vec![
                NoteEvent {
                    tick: 240,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 1,
                    pitch: 69,
                    velocity: 100,
                },
                NoteEvent {
                    tick: 480,
                    kind: NoteEventKind::NoteOff,
                    track_id: 1,
                    note_id: 1,
                    pitch: 69,
                    velocity: 0,
                },
            ],
            ..Default::default()
        };

        let loop_region = LoopRegion {
            enabled: true,
            start_tick: 0,
            end_tick: 960,
        };
        let mut sink = SingleSynthSink::new(1, 48_000);
        let mut sequencer = Sequencer::new(48_000, seq, loop_region);
        sequencer.set_playing(true, &mut sink);

        let mut left = vec![0.0_f32; 8_000];
        let mut right = vec![0.0_f32; 8_000];
        sequencer.process_block(&mut sink, &mut left, &mut right, 8_000);

        assert!(left[..6_000].iter().all(|&s| s == 0.0));
        assert!(left[6_001..6_100].iter().any(|&s| s.abs() > 0.001));

        sink.synth.note_on(60, 100, NoteSource::Live, None);
        let mut buf_l = vec![0.0_f32; 313];
        let mut buf_r = vec![0.0_f32; 313];
        for _ in 0..80 {
            buf_l.fill(0.0);
            buf_r.fill(0.0);
            sequencer.process_block(&mut sink, &mut buf_l, &mut buf_r, 313);
        }

        assert!(sequencer.playhead_sample() < 24_000);
        assert_eq!(sequencer.playhead_sample(), 33_040 % 24_000);
        assert!(sink.synth.active_voice_count() >= 1);
    }

    #[test]
    fn sequencer_has_zero_drift_across_many_loops_with_prime_buffer_size() {
        let seq = SequenceData {
            events: vec![
                NoteEvent {
                    tick: 0,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 1,
                    pitch: 60,
                    velocity: 120,
                },
                NoteEvent {
                    tick: 240,
                    kind: NoteEventKind::NoteOff,
                    track_id: 1,
                    note_id: 1,
                    pitch: 60,
                    velocity: 0,
                },
            ],
            ..Default::default()
        };

        let loop_region = LoopRegion::bars(0, 1, TimeSignature::FOUR_FOUR, true);
        let mut sink = SingleSynthSink::new(1, 48_000);
        let mut sequencer = Sequencer::new(48_000, seq, loop_region);
        sequencer.set_playing(true, &mut sink);

        let loop_len = 96_000_u64;
        let block_size = 317_usize;
        let mut left = vec![0.0_f32; block_size];
        let mut right = vec![0.0_f32; block_size];

        let total_blocks = (10 * loop_len as usize) / block_size;
        let mut total_samples = 0_u64;
        for _ in 0..total_blocks {
            left.fill(0.0);
            right.fill(0.0);
            sequencer.process_block(&mut sink, &mut left, &mut right, block_size);
            total_samples += block_size as u64;
            assert_eq!(sequencer.playhead_sample(), total_samples % loop_len);
        }
    }

    #[test]
    fn dragging_bpm_during_playback_never_double_triggers_or_drops_note_off() {
        let seq = SequenceData {
            events: vec![
                NoteEvent {
                    tick: 480,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 7,
                    pitch: 64,
                    velocity: 100,
                },
                NoteEvent {
                    tick: 1_440,
                    kind: NoteEventKind::NoteOff,
                    track_id: 1,
                    note_id: 7,
                    pitch: 64,
                    velocity: 0,
                },
            ],
            ..Default::default()
        };

        let loop_region = LoopRegion::bars(0, 1, TimeSignature::FOUR_FOUR, true);
        let mut sink = SingleSynthSink::new(1, 48_000);
        sink.synth.set_adsr(AdsrParams {
            attack_secs: 0.002,
            decay_secs: 0.01,
            sustain_level: 0.8,
            release_secs: 0.005,
        });
        let mut sequencer = Sequencer::new(48_000, seq, loop_region);
        sequencer.set_playing(true, &mut sink);

        let mut left = [0.0_f32; 256];
        let mut right = [0.0_f32; 256];

        let bpm_sweep = [
            120.0, 121.3, 123.7, 127.0, 131.5, 136.2, 140.0, 134.8, 128.4, 118.2, 110.5, 102.0,
        ];
        let mut max_voices_seen = 0_u8;
        let mut saw_note_on = false;

        for step in 0..240 {
            if step % 3 == 0 {
                let bpm = bpm_sweep[(step / 3) % bpm_sweep.len()];
                sequencer.set_bpm(bpm);
            }
            left.fill(0.0);
            right.fill(0.0);
            sequencer.process_block(&mut sink, &mut left, &mut right, 256);

            let voices = sink.synth.active_voice_count();
            max_voices_seen = max_voices_seen.max(voices);
            if voices > 0 {
                saw_note_on = true;
            }
            if sequencer.playhead_tick() > 2_000 && sequencer.playhead_tick() < 3_800 {
                assert_eq!(
                    voices,
                    0,
                    "NoteOff was dropped while sweeping BPM (playhead tick {})",
                    sequencer.playhead_tick()
                );
            }
        }

        assert!(saw_note_on, "NoteOn should have triggered during BPM sweep");
        assert_eq!(
            max_voices_seen, 1,
            "NoteOn double-triggered during BPM sweep (max voices = {max_voices_seen})"
        );
    }

    #[test]
    fn overlapping_same_pitch_notes_do_not_cut_each_other_off() {
        let seq = SequenceData {
            events: vec![
                NoteEvent {
                    tick: 0,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 10,
                    pitch: 60,
                    velocity: 100,
                },
                NoteEvent {
                    tick: 480,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 11,
                    pitch: 60,
                    velocity: 100,
                },
                NoteEvent {
                    tick: 960,
                    kind: NoteEventKind::NoteOff,
                    track_id: 1,
                    note_id: 10,
                    pitch: 60,
                    velocity: 0,
                },
                NoteEvent {
                    tick: 1_440,
                    kind: NoteEventKind::NoteOff,
                    track_id: 1,
                    note_id: 11,
                    pitch: 60,
                    velocity: 0,
                },
            ],
            ..Default::default()
        };

        let loop_region = LoopRegion::bars(0, 1, TimeSignature::FOUR_FOUR, true);
        let mut sink = SingleSynthSink::new(1, 48_000);
        sink.synth.set_adsr(AdsrParams {
            attack_secs: 0.002,
            decay_secs: 0.01,
            sustain_level: 0.8,
            release_secs: 0.005,
        });
        let mut sequencer = Sequencer::new(48_000, seq, loop_region);
        sequencer.set_playing(true, &mut sink);

        let mut left = vec![0.0_f32; 26_400];
        let mut right = vec![0.0_f32; 26_400];
        sequencer.process_block(&mut sink, &mut left, &mut right, 26_400);

        assert_eq!(sink.synth.active_voice_count(), 1);
        assert!(left[26_300..26_400].iter().any(|&s| s.abs() > 0.05));

        let mut tail_l = vec![0.0_f32; 12_000];
        let mut tail_r = vec![0.0_f32; 12_000];
        sequencer.process_block(&mut sink, &mut tail_l, &mut tail_r, 12_000);
        assert_eq!(sink.synth.active_voice_count(), 0);
    }

    #[test]
    fn swap_sequence_preserves_unaffected_sustaining_note_and_releases_removed_note() {
        let initial = SequenceData {
            events: vec![
                NoteEvent {
                    tick: 0,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 1,
                    pitch: 60,
                    velocity: 100,
                },
                NoteEvent {
                    tick: 0,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 2,
                    pitch: 67,
                    velocity: 100,
                },
                NoteEvent {
                    tick: 1_920,
                    kind: NoteEventKind::NoteOff,
                    track_id: 1,
                    note_id: 1,
                    pitch: 60,
                    velocity: 0,
                },
                NoteEvent {
                    tick: 1_920,
                    kind: NoteEventKind::NoteOff,
                    track_id: 1,
                    note_id: 2,
                    pitch: 67,
                    velocity: 0,
                },
            ],
            ..Default::default()
        };

        let loop_region = LoopRegion::bars(0, 1, TimeSignature::FOUR_FOUR, true);
        let mut sink = SingleSynthSink::new(1, 48_000);
        sink.synth.set_adsr(AdsrParams {
            attack_secs: 0.002,
            decay_secs: 0.01,
            sustain_level: 0.8,
            release_secs: 0.005,
        });
        let mut sequencer = Sequencer::new(48_000, initial, loop_region);
        sequencer.set_playing(true, &mut sink);

        let mut left = vec![0.0_f32; 12_000];
        let mut right = vec![0.0_f32; 12_000];
        sequencer.process_block(&mut sink, &mut left, &mut right, 12_000);
        assert_eq!(sink.synth.active_voice_count(), 2);

        let edited = Box::new(SequenceData {
            events: vec![
                NoteEvent {
                    tick: 0,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 1,
                    pitch: 60,
                    velocity: 100,
                },
                NoteEvent {
                    tick: 1_920,
                    kind: NoteEventKind::NoteOff,
                    track_id: 1,
                    note_id: 1,
                    pitch: 60,
                    velocity: 0,
                },
            ],
            ..Default::default()
        });
        let _old = sequencer.swap_sequence(edited, &mut sink);

        let mut after_l = vec![0.0_f32; 2_000];
        let mut after_r = vec![0.0_f32; 2_000];
        sequencer.process_block(&mut sink, &mut after_l, &mut after_r, 2_000);
        assert_eq!(sink.synth.active_voice_count(), 1);
    }

    #[test]
    fn swap_sequence_releases_transposed_or_future_moved_note_while_keeping_unchanged_note() {
        let initial = SequenceData {
            events: vec![
                NoteEvent {
                    tick: 0,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 1,
                    pitch: 60,
                    velocity: 100,
                },
                NoteEvent {
                    tick: 0,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 2,
                    pitch: 64,
                    velocity: 100,
                },
                NoteEvent {
                    tick: 0,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 3,
                    pitch: 67,
                    velocity: 100,
                },
                NoteEvent {
                    tick: 1_920,
                    kind: NoteEventKind::NoteOff,
                    track_id: 1,
                    note_id: 1,
                    pitch: 60,
                    velocity: 0,
                },
                NoteEvent {
                    tick: 1_920,
                    kind: NoteEventKind::NoteOff,
                    track_id: 1,
                    note_id: 2,
                    pitch: 64,
                    velocity: 0,
                },
                NoteEvent {
                    tick: 1_920,
                    kind: NoteEventKind::NoteOff,
                    track_id: 1,
                    note_id: 3,
                    pitch: 67,
                    velocity: 0,
                },
            ],
            ..Default::default()
        };

        let loop_region = LoopRegion::bars(0, 1, TimeSignature::FOUR_FOUR, true);
        let mut sink = SingleSynthSink::new(1, 48_000);
        sink.synth.set_adsr(AdsrParams {
            attack_secs: 0.002,
            decay_secs: 0.01,
            sustain_level: 0.8,
            release_secs: 0.005,
        });
        let mut sequencer = Sequencer::new(48_000, initial, loop_region);
        sequencer.set_playing(true, &mut sink);

        let mut left = vec![0.0_f32; 12_000];
        let mut right = vec![0.0_f32; 12_000];
        sequencer.process_block(&mut sink, &mut left, &mut right, 12_000);
        assert_eq!(sink.synth.active_voice_count(), 3);

        let edited = Box::new(SequenceData {
            events: vec![
                NoteEvent {
                    tick: 0,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 1,
                    pitch: 62,
                    velocity: 100,
                },
                NoteEvent {
                    tick: 0,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 3,
                    pitch: 67,
                    velocity: 100,
                },
                NoteEvent {
                    tick: 960,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 2,
                    pitch: 64,
                    velocity: 100,
                },
                NoteEvent {
                    tick: 1_920,
                    kind: NoteEventKind::NoteOff,
                    track_id: 1,
                    note_id: 1,
                    pitch: 62,
                    velocity: 0,
                },
                NoteEvent {
                    tick: 1_920,
                    kind: NoteEventKind::NoteOff,
                    track_id: 1,
                    note_id: 2,
                    pitch: 64,
                    velocity: 0,
                },
                NoteEvent {
                    tick: 1_920,
                    kind: NoteEventKind::NoteOff,
                    track_id: 1,
                    note_id: 3,
                    pitch: 67,
                    velocity: 0,
                },
            ],
            ..Default::default()
        });

        let _old = sequencer.swap_sequence(edited, &mut sink);

        let mut mid_l = vec![0.0_f32; 2_000];
        let mut mid_r = vec![0.0_f32; 2_000];
        sequencer.process_block(&mut sink, &mut mid_l, &mut mid_r, 2_000);
        assert_eq!(sink.synth.active_voice_count(), 1);

        let mut next_l = vec![0.0_f32; 12_000];
        let mut next_r = vec![0.0_f32; 12_000];
        sequencer.process_block(&mut sink, &mut next_l, &mut next_r, 12_000);
        assert_eq!(sink.synth.active_voice_count(), 2);
    }

    fn expressive_sequence() -> SequenceData {
        let note = |tick, kind| NoteEvent {
            tick,
            kind,
            track_id: 1,
            note_id: 1,
            pitch: 60,
            velocity: 100,
        };
        SequenceData {
            events: vec![
                note(240, NoteEventKind::NoteOn),
                note(480, NoteEventKind::NoteOff),
            ],
            control_events: vec![
                ControlEvent {
                    tick: 0,
                    track_id: 1,
                    kind: MidiControlKind::ControlChange(64),
                    value: 127,
                },
                ControlEvent {
                    tick: 120,
                    track_id: 1,
                    kind: MidiControlKind::ControlChange(1),
                    value: 90,
                },
                ControlEvent {
                    tick: 240,
                    track_id: 1,
                    kind: MidiControlKind::PitchBend,
                    value: 4096,
                },
                ControlEvent {
                    tick: 480,
                    track_id: 1,
                    kind: MidiControlKind::ControlChange(64),
                    value: 0,
                },
            ],
            ..Default::default()
        }
    }

    #[test]
    fn sequencer_merges_controls_sample_accurately_with_notes() {
        // 120 BPM at 48 kHz = 25 samples/tick.
        let loop_region = LoopRegion {
            enabled: false,
            start_tick: 0,
            end_tick: 960,
        };
        let mut sequencer = Sequencer::new(48_000, expressive_sequence(), loop_region);
        let mut sink = RecordingSink::default();
        sequencer.set_playing(true, &mut sink);
        let mut left = vec![0.0_f32; 13_000];
        let mut right = vec![0.0_f32; 13_000];
        sequencer.process_block(&mut sink, &mut left, &mut right, 13_000);
        assert_eq!(
            sink.controls,
            vec![
                (0, MidiControlKind::ControlChange(64), 127),
                (3_000, MidiControlKind::ControlChange(1), 90),
                // Bend at tick 240 fires before the note-on on the same tick.
                (6_000, MidiControlKind::PitchBend, 4096),
                (12_000, MidiControlKind::ControlChange(64), 0),
            ]
        );
        assert_eq!(
            sink.notes,
            vec![
                (6_000, NoteEventKind::NoteOn),
                (12_000, NoteEventKind::NoteOff),
            ]
        );
    }

    #[test]
    fn sequencer_chases_latest_controls_on_seek() {
        let loop_region = LoopRegion {
            enabled: false,
            start_tick: 0,
            end_tick: 1_920,
        };
        let mut sequencer = Sequencer::new(48_000, expressive_sequence(), loop_region);
        let mut sink = RecordingSink::default();
        sequencer.set_playing(true, &mut sink);
        sink.controls.clear();
        // Seek to tick 960 (sample 24_000): latest bend/mod/sustain before it chase in.
        sequencer.seek_tick(960, 1, &mut sink);
        sink.controls.clear();
        let mut left = vec![0.0_f32; 512];
        let mut right = vec![0.0_f32; 512];
        sequencer.process_block(&mut sink, &mut left, &mut right, 512);
        assert_eq!(
            sink.controls,
            vec![
                (0, MidiControlKind::ControlChange(1), 90),
                (0, MidiControlKind::PitchBend, 4096),
                (0, MidiControlKind::ControlChange(64), 0),
            ]
        );
    }

    #[test]
    fn chase_at_scale_is_linear_and_fires_only_the_latest() {
        // Regression test (audit test #6): 20k prior control events must
        // not turn a seek-chase quadratic on the audio thread.
        let control_events: Vec<ControlEvent> = (0..20_000)
            .map(|i| ControlEvent {
                tick: i * 10,
                track_id: 1,
                kind: MidiControlKind::ControlChange(1),
                value: (i % 128) as i16,
            })
            .collect();
        let sequence = SequenceData {
            events: Vec::new(),
            control_events,
            ..Default::default()
        };
        let loop_region = LoopRegion {
            enabled: false,
            start_tick: 0,
            end_tick: 200_000,
        };
        let mut sequencer = Sequencer::new(48_000, sequence, loop_region);
        let mut sink = RecordingSink::default();
        sequencer.set_playing(true, &mut sink);
        sink.controls.clear();
        sequencer.seek_tick(199_990, 1, &mut sink);
        sink.controls.clear();
        let mut left = vec![0.0_f32; 512];
        let mut right = vec![0.0_f32; 512];
        let start = std::time::Instant::now();
        sequencer.process_block(&mut sink, &mut left, &mut right, 512);
        let elapsed = start.elapsed();
        assert!(
            elapsed < std::time::Duration::from_secs(2),
            "20k-event chase took {elapsed:?} (quadratic?)"
        );
        // Chase fires only the latest CC1 strictly before the target
        // (i=19998, value 30); the event AT the target (i=19999, value 31)
        // then fires as a normal scheduled event at offset 0.
        assert_eq!(
            sink.controls,
            vec![
                (0, MidiControlKind::ControlChange(1), 30),
                (0, MidiControlKind::ControlChange(1), 31),
            ]
        );
    }

    #[test]
    fn loop_wrap_does_not_fire_next_bar_controls() {
        // Audit #17: a CC exactly at the loop end belongs to the next pass;
        // firing it inside the loop applies the next bar's state early.
        let loop_region = LoopRegion {
            enabled: true,
            start_tick: 0,
            end_tick: 3_840,
        };
        let sequence = SequenceData {
            events: Vec::new(),
            control_events: vec![
                ControlEvent {
                    tick: 0,
                    track_id: 1,
                    kind: MidiControlKind::ControlChange(1),
                    value: 5,
                },
                ControlEvent {
                    tick: 3_840,
                    track_id: 1,
                    kind: MidiControlKind::ControlChange(1),
                    value: 127,
                },
            ],
            ..Default::default()
        };
        let mut sequencer = Sequencer::new(9_600, sequence, loop_region);
        let mut sink = RecordingSink::default();
        sequencer.set_playing(true, &mut sink);
        let mut left = vec![0.0_f32; 9_600];
        let mut right = vec![0.0_f32; 9_600];
        // 40 000 frames > two 19 200-sample loop passes at 9.6 kHz / 120 BPM.
        for _ in 0..5 {
            sequencer.process_block(&mut sink, &mut left, &mut right, 8_000);
        }
        assert!(
            sink.controls
                .iter()
                .any(|(_, kind, value)| *kind == MidiControlKind::ControlChange(1) && *value == 5),
            "loop-start CC still fires"
        );
        assert!(
            !sink.controls.iter().any(|(_, kind, value)| *kind
                == MidiControlKind::ControlChange(1)
                && *value == 127),
            "next-bar CC must not fire inside the loop"
        );
    }

    #[test]
    fn chase_fires_controllers_before_chased_notes() {
        // Audit #17: a seek into a bent/sustained note must deliver the
        // controller first, or the note starts unshaped and a recording
        // sink captures the wrong order.
        let mut sequence = single_note(0, 3_840);
        sequence.control_events.push(ControlEvent {
            tick: 480,
            track_id: 1,
            kind: MidiControlKind::PitchBend,
            value: -4_096,
        });
        let loop_region = LoopRegion {
            enabled: false,
            start_tick: 0,
            end_tick: 100_000,
        };
        let mut sequencer = Sequencer::new(9_600, sequence, loop_region);
        let mut sink = RecordingSink::default();
        sequencer.set_playing(true, &mut sink);
        sink.order.clear();
        sequencer.seek_tick(1_000, 1, &mut sink);
        let mut left = vec![0.0_f32; 256];
        let mut right = vec![0.0_f32; 256];
        sequencer.process_block(&mut sink, &mut left, &mut right, 256);
        let bend = sink
            .order
            .iter()
            .position(|&kind| kind == 3)
            .expect("chased pitch bend");
        let note = sink
            .order
            .iter()
            .position(|&kind| kind == 0)
            .expect("chased note-on");
        assert!(
            bend < note,
            "bend must reach the sink before the note: {:?}",
            sink.order
        );
    }

    #[test]
    fn chase_covers_tracks_beyond_sixteen() {
        // Regression test (audit #6 / test #2): MAX_TRACKS is 64 now; the
        // chase seen-set and scratch must cover track 25 accurately.
        let mut control_events = Vec::new();
        for track in 1..=25_u64 {
            control_events.push(ControlEvent {
                tick: track * 100,
                track_id: track,
                kind: MidiControlKind::ControlChange(1),
                value: 10,
            });
            control_events.push(ControlEvent {
                tick: track * 100 + 50,
                track_id: track,
                kind: MidiControlKind::ControlChange(1),
                value: if track == 25 { 77 } else { 20 },
            });
        }
        control_events.sort_by_key(|e| e.tick);
        let sequence = SequenceData {
            events: Vec::new(),
            control_events,
            ..Default::default()
        };
        let loop_region = LoopRegion {
            enabled: false,
            start_tick: 0,
            end_tick: 200_000,
        };
        let mut sequencer = Sequencer::new(48_000, sequence, loop_region);
        let mut sink = RecordingSink::default();
        sequencer.set_playing(true, &mut sink);
        sink.controls.clear();
        sequencer.seek_tick(2_600, 1, &mut sink);
        sink.controls.clear();
        let mut left = vec![0.0_f32; 512];
        let mut right = vec![0.0_f32; 512];
        sequencer.process_block(&mut sink, &mut left, &mut right, 512);
        // One chased event per track (25), track 25's latest value is 77.
        assert_eq!(sink.controls.len(), 25, "{:?}", sink.controls);
        assert!(
            sink.controls
                .iter()
                .any(|(_, kind, value)| *kind == MidiControlKind::ControlChange(1) && *value == 77),
            "track 25 latest CC1 must chase: {:?}",
            sink.controls
        );
    }
}
````

### FILE `crates/daw-engine/src/note_fx.rs` (1252 lines, 44.9 KB)

````rust
//! Pre-instrument note FX chain: arpeggiator, chord expansion, scale
//! enforcement, and per-note chance. Fixed-size state, zero allocation on
//! the audio thread; emitted notes go into a fixed-size output buffer the
//! mixer dispatches to the synth / CLAP instrument.

use daw_core::ArpMode;
use daw_core::{GridDivision, MAX_NOTE_FX, NoteFxConfig, PPQ, TimeSignature};

use crate::synth::NoteSource;

/// One note produced by the chain: `(pitch, velocity, is_on)`, tagged with
/// the originating source so dispatch releases the right voice bucket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FxNote {
    pub pitch: u8,
    pub velocity: u8,
    pub on: bool,
    pub source: NoteSource,
    pub note_id: Option<u64>,
}

/// Fixed-size emission buffer for one `note_on`/`note_off`/`tick` call.
#[derive(Debug, Clone, Copy)]
pub struct FxOut {
    pub notes: [FxNote; 128],
    pub len: usize,
}

impl Default for FxOut {
    fn default() -> Self {
        Self::new()
    }
}

impl FxOut {
    pub const fn new() -> Self {
        Self {
            notes: [FxNote {
                pitch: 60,
                velocity: 0,
                on: false,
                source: NoteSource::Sequencer,
                note_id: None,
            }; 128],
            len: 0,
        }
    }

    fn push(
        &mut self,
        pitch: u8,
        velocity: u8,
        on: bool,
        source: NoteSource,
        note_id: Option<u64>,
    ) {
        if self.len < self.notes.len() {
            self.notes[self.len] = FxNote {
                pitch,
                velocity,
                on,
                source,
                note_id,
            };
            self.len += 1;
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = FxNote> + '_ {
        self.notes[..self.len].iter().copied()
    }
}

#[derive(Clone, Copy)]
struct HeldNote {
    /// Pitch actually sounded after scale/chord expansion.
    pitch: u8,
    /// Original input pitch of the physical note that produced this tone.
    /// Note-offs match on it so releasing one key only lifts that key's
    /// expansion, never a sibling chord or a compounded tone.
    root_pitch: u8,
    velocity: u8,
    source: NoteSource,
    /// Root note ID of the originating note (all expanded tones share it).
    note_id: Option<u64>,
    /// Voice ID emitted for this exact tone (root ID, or its chord derivative).
    tone_id: Option<u64>,
}

/// Deterministic per-interval voice identity for chord tones: the root
/// keeps the source note ID, each interval position gets its own.
fn chord_note_id(base: Option<u64>, interval_index: usize) -> Option<u64> {
    base.map(|id| {
        daw_core::derive_note_id(
            id,
            daw_core::NoteSalt::ChordInterval(u8::try_from(interval_index).unwrap_or(u8::MAX)),
        )
    })
}

/// One arpeggiator pitch currently sounding, with its origin.
#[derive(Clone, Copy)]
struct ArpSounding {
    pitch: u8,
    source: NoteSource,
    /// Voice ID emitted for this tone.
    note_id: Option<u64>,
    /// Root note ID of the originating physical note (chase filtering).
    root_note_id: Option<u64>,
    /// Input pitch of the originating physical note before note FX.
    input_pitch: u8,
}

/// Pre-allocated note-FX state for one track channel.
pub struct TrackNoteFxChain {
    configs: [Option<NoteFxConfig>; MAX_NOTE_FX],
    held: [Option<HeldNote>; 64],
    /// Arpeggiator pattern: pitches currently sounding.
    arp_sounding: [Option<ArpSounding>; 16],
    arp_sounding_count: usize,
    arp_index: usize,
    arp_up: bool,
    /// Continuous sample-phase accumulator for the arpeggiator clock:
    /// stepping is driven by rendered frames (not song-tick comparisons),
    /// so it keeps stepping while stopped and resyncs cleanly on seeks.
    arp_phase: f64,
    next_step_phase: Option<f64>,
    gate_off_phase: Option<f64>,
    /// Last tick() call's sample rate / bpm, for step sizing in note_on.
    arp_sr: u32,
    arp_bpm: f32,
    last_tick: u64,
    signature: TimeSignature,
    rng: u32,
}

impl Default for TrackNoteFxChain {
    fn default() -> Self {
        Self::new(48_000)
    }
}

impl TrackNoteFxChain {
    /// Creates a chain whose arpeggiator clock starts at the engine's
    /// sample rate, so a note-on before the first [`Self::tick`] sizes its
    /// first step correctly.
    pub fn new(sample_rate: u32) -> Self {
        Self {
            configs: [None; MAX_NOTE_FX],
            held: [None; 64],
            arp_sounding: [None; 16],
            arp_sounding_count: 0,
            arp_index: 0,
            arp_up: true,
            arp_phase: 0.0,
            next_step_phase: None,
            gate_off_phase: None,
            arp_sr: sample_rate.max(1),
            arp_bpm: 120.0,
            last_tick: 0,
            signature: TimeSignature::FOUR_FOUR,
            rng: 0x9E37_79B9,
        }
    }

    /// Syncs the arpeggiator clock rate/tempo without touching held notes.
    /// Called when the engine tempo changes so the next note-on sizes its
    /// first step at the current tempo even before the next [`Self::tick`].
    pub fn set_tempo(&mut self, sample_rate: u32, bpm: f32) {
        self.arp_sr = sample_rate.max(1);
        if bpm.is_finite() && bpm > 0.0 {
            self.arp_bpm = bpm;
        }
    }

    /// Replaces the configuration and silences any held/arpeggiated notes
    /// (returned in `out` for the mixer to dispatch as note-offs). An
    /// identical configuration is a no-op: unrelated engine syncs re-send
    /// the same configs and must not kill held notes or arpeggios.
    pub fn set_configs(&mut self, configs: &[NoteFxConfig], out: &mut FxOut) {
        let incoming = &configs[..configs.len().min(MAX_NOTE_FX)];
        let current_count = self.configs.iter().filter(|cfg| cfg.is_some()).count();
        if current_count == incoming.len()
            && self
                .configs
                .iter()
                .flatten()
                .zip(incoming.iter())
                .all(|(current, next)| current == next)
        {
            return;
        }
        self.release_all(out);
        self.configs = [None; MAX_NOTE_FX];
        for (slot, cfg) in self
            .configs
            .iter_mut()
            .zip(configs.iter().take(MAX_NOTE_FX))
        {
            *slot = Some(*cfg);
        }
    }

    #[must_use]
    pub fn last_tick(&self) -> u64 {
        self.last_tick
    }

    #[must_use]
    pub fn has_enabled(&self) -> bool {
        self.configs.iter().flatten().any(NoteFxConfig::is_enabled)
    }

    fn arp_config(&self) -> Option<(GridDivision, ArpMode, u8, f32)> {
        self.configs.iter().flatten().find_map(|cfg| match cfg {
            NoteFxConfig::Arpeggiator {
                enabled: true,
                rate,
                mode,
                octaves,
                gate,
            } => Some((*rate, *mode, *octaves, *gate)),
            _ => None,
        })
    }

    fn next_rand(&mut self) -> u32 {
        // xorshift32
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.rng = x;
        x
    }

    fn apply_chance(&mut self, pitch: u8) -> bool {
        let _ = pitch;
        let probability = self.configs.iter().flatten().find_map(|cfg| match cfg {
            NoteFxConfig::NoteChance {
                enabled: true,
                probability,
            } => Some(*probability),
            _ => None,
        });
        match probability {
            Some(p) => (self.next_rand() % 10_000) as f32 / 10_000.0 < p,
            None => true,
        }
    }

    fn snap_scale(&self, pitch: u8) -> u8 {
        for cfg in self.configs.iter().flatten() {
            if let NoteFxConfig::ScaleEnforcer {
                enabled: true,
                root,
                kind,
            } = cfg
            {
                return enforce_scale(pitch, *root, *kind as usize);
            }
        }
        pitch
    }

    /// Feeds a note-on through the chain at song `tick`.
    pub fn note_on(
        &mut self,
        pitch: u8,
        velocity: u8,
        tick: u64,
        source: NoteSource,
        note_id: Option<u64>,
        out: &mut FxOut,
    ) {
        self.last_tick = tick.max(self.last_tick);
        if !self.apply_chance(pitch) {
            return;
        }
        let root_pitch = pitch;
        let pitch = self.snap_scale(pitch);
        // Slot-ordered expansion: Chord configs before the Arpeggiator
        // feed their tones into the held set the arp pattern walks;
        // chords after it harmonize each arp step (in `arp_step`).
        // (pitch, chord interval index, emitted voice ID; -1 = root). The
        // emitted ID preserves `chord_note_id` voice identity so note-off
        // releases exactly the voices note-on started, even with several
        // stacked Chord modules.
        let mut tones: [(u8, i16, Option<u64>); 16] = [(pitch, -1, note_id); 16];
        let mut tone_count = 1_usize;
        let mut seen_arp = false;
        for cfg in self.configs.iter().flatten() {
            match cfg {
                NoteFxConfig::Chord {
                    enabled: true,
                    intervals,
                } if !seen_arp => {
                    let base_count = tone_count;
                    for index in 0..base_count {
                        let (tone_pitch, _, _) = tones[index];
                        for (interval_index, &interval) in
                            intervals.iter().enumerate().filter(|&(_, &i)| i != 0)
                        {
                            let p = i16::from(tone_pitch) + i16::from(interval);
                            if (0..=127).contains(&p) && tone_count < tones.len() {
                                tones[tone_count] = (
                                    p as u8,
                                    interval_index as i16,
                                    chord_note_id(note_id, interval_index),
                                );
                                tone_count += 1;
                            }
                        }
                    }
                }
                NoteFxConfig::Arpeggiator { enabled: true, .. } => {
                    seen_arp = true;
                }
                _ => {}
            }
        }
        // Remember every expanded tone for arpeggiation / chord cleanup,
        // deduplicated by origin+tone so a mount/bypass re-chase never appends
        // a second held entry for the same note.
        for &(tone_pitch, _, tone_id) in &tones[..tone_count] {
            if let Some(existing) = self.held.iter_mut().find(|h| {
                h.is_some_and(|note| {
                    note.source == source
                        && note.note_id == note_id
                        && note.root_pitch == root_pitch
                        && note.pitch == tone_pitch
                })
            }) {
                if let Some(note) = existing {
                    note.pitch = tone_pitch;
                    note.velocity = velocity;
                    note.tone_id = tone_id;
                }
            } else if let Some(slot) = self.held.iter_mut().find(|h| h.is_none()) {
                *slot = Some(HeldNote {
                    pitch: tone_pitch,
                    root_pitch,
                    velocity,
                    source,
                    note_id,
                    tone_id,
                });
            }
        }
        if self.arp_config().is_some() {
            // The arpeggiator owns output while notes are held; start the
            // pattern immediately on the first held note.
            if self.next_step_phase.is_none() {
                self.arp_step(out);
            }
            return;
        }
        for &(tone_pitch, _, tone_id) in &tones[..tone_count] {
            out.push(tone_pitch, velocity, true, source, tone_id);
        }
    }

    /// Feeds a note-off through the chain.
    pub fn note_off(
        &mut self,
        pitch: u8,
        source: NoteSource,
        note_id: Option<u64>,
        out: &mut FxOut,
    ) {
        let root_pitch = pitch.min(127);
        let arp = self.arp_config().is_some();
        let mut released = 0_usize;
        for slot in &mut self.held {
            let Some(note) = *slot else {
                continue;
            };
            // Match the exact physical note that created the expansion:
            // (source, note_id, root_pitch). A live key has no note_id, so
            // the root pitch keeps sibling chord/arp keys held.
            if note.source == source && note.note_id == note_id && note.root_pitch == root_pitch {
                *slot = None;
                released += 1;
                if !arp {
                    out.push(note.pitch, 0, false, note.source, note.tone_id);
                }
            }
        }
        if arp {
            if self.held.iter().all(Option::is_none) {
                self.stop_arp(out);
            }
            return;
        }
        if released == 0 {
            // The chain never expanded this note (chance-dropped, or FX
            // changed mid-note): emit a raw off so nothing hangs.
            out.push(root_pitch, 0, false, source, note_id);
        }
    }

    fn step_samples(&self, rate: GridDivision) -> f64 {
        let bpm = if self.arp_bpm.is_finite() && self.arp_bpm > 0.0 {
            self.arp_bpm as f64
        } else {
            120.0
        };
        (rate.ticks(self.signature).max(1) as f64 / PPQ as f64)
            * (60.0 * f64::from(self.arp_sr.max(1)) / bpm)
    }

    /// Advances the arpeggiator clock by `frames` rendered samples.
    /// Phase-based (not song-tick comparison), so the pattern keeps
    /// stepping while stopped; a backward tick jump (loop wrap / seek)
    /// resyncs the next boundary one step ahead instead of stalling.
    pub fn tick(
        &mut self,
        frames: usize,
        sample_rate: u32,
        bpm: f32,
        signature: TimeSignature,
        now_tick: u64,
        out: &mut FxOut,
    ) {
        self.signature = signature;
        self.arp_sr = sample_rate.max(1);
        if bpm.is_finite() && bpm > 0.0 {
            self.arp_bpm = bpm;
        }
        let backward = now_tick < self.last_tick;
        self.last_tick = now_tick;
        self.arp_phase += frames as f64;
        let Some((rate, _, _, _gate)) = self.arp_config() else {
            return;
        };
        let step_samples = self.step_samples(rate);
        if backward {
            if self.next_step_phase.is_some() {
                self.next_step_phase = Some(self.arp_phase + step_samples);
            }
            return;
        }
        if let Some(off) = self.gate_off_phase
            && self.arp_phase >= off
        {
            self.gate_off_phase = None;
            for slot in self.arp_sounding.iter_mut().take(self.arp_sounding_count) {
                if let Some(entry) = slot.take() {
                    out.push(entry.pitch, 0, false, entry.source, entry.note_id);
                }
            }
            self.arp_sounding_count = 0;
        }
        // Bounded catch-up: a large host buffer must not drop steps, and
        // the drift-free boundary advance in `arp_step` keeps the grid.
        let mut steps = 0_usize;
        while steps < 4
            && self
                .next_step_phase
                .is_some_and(|next| self.arp_phase >= next)
            && self.held.iter().any(Option::is_some)
        {
            self.arp_step(out);
            steps += 1;
        }
        // Still behind after the bounded catch-up (very large block or very
        // short grid): resync one step ahead instead of lagging forever.
        if self
            .next_step_phase
            .is_some_and(|next| self.arp_phase >= next)
        {
            self.next_step_phase = Some(self.arp_phase + step_samples);
        }
    }

    fn stop_arp(&mut self, out: &mut FxOut) {
        for slot in self.arp_sounding.iter_mut().take(self.arp_sounding_count) {
            if let Some(entry) = slot.take() {
                out.push(entry.pitch, 0, false, entry.source, entry.note_id);
            }
        }
        self.arp_sounding_count = 0;
        self.next_step_phase = None;
        self.gate_off_phase = None;
        self.arp_index = 0;
    }

    /// Compacts sounding entries to the front after scoped removal.
    fn compact_arp_sounding(&mut self) {
        let mut write = 0_usize;
        for read in 0..self.arp_sounding.len() {
            if let Some(entry) = self.arp_sounding[read] {
                self.arp_sounding[write] = Some(entry);
                if write != read {
                    self.arp_sounding[read] = None;
                }
                write += 1;
            }
        }
        self.arp_sounding_count = write;
    }

    /// Releases held/arpeggiated notes originating from `source` only.
    pub fn release_source(&mut self, source: NoteSource, out: &mut FxOut) {
        for slot in &mut self.arp_sounding {
            if slot.is_some_and(|entry| entry.source == source) {
                let entry = slot.take().expect("sounding entry present");
                out.push(entry.pitch, 0, false, entry.source, entry.note_id);
            }
        }
        self.compact_arp_sounding();
        for held in self.held.iter_mut() {
            if held.is_some_and(|note| note.source == source) {
                let note = held.take().expect("held entry present");
                Self::release_held(&self.configs, note, out);
            }
        }
        if self.arp_config().is_some() && self.held.iter().all(Option::is_none) {
            self.stop_arp(out);
        }
    }

    /// Releases sequencer notes the `keep` filter rejects (loop/seek chase).
    pub fn release_sequencer_except(
        &mut self,
        track_id: u64,
        keep: &mut impl FnMut(u64, u64, u8) -> bool,
        out: &mut FxOut,
    ) {
        for slot in &mut self.arp_sounding {
            let rejected = slot.is_some_and(|entry| {
                entry.source == NoteSource::Sequencer
                    && !keep(track_id, entry.root_note_id.unwrap_or(0), entry.input_pitch)
            });
            if rejected {
                let entry = slot.take().expect("sounding entry present");
                out.push(entry.pitch, 0, false, entry.source, entry.note_id);
            }
        }
        self.compact_arp_sounding();
        for held in self.held.iter_mut() {
            let rejected = held.is_some_and(|note| {
                note.source == NoteSource::Sequencer
                    && !keep(track_id, note.note_id.unwrap_or(0), note.root_pitch)
            });
            if rejected {
                let note = held.take().expect("held entry present");
                Self::release_held(&self.configs, note, out);
            }
        }
        if self.arp_config().is_some() && self.held.iter().all(Option::is_none) {
            self.stop_arp(out);
        }
    }

    /// Pushes the note-off for one held tone (each expanded tone has its own
    /// held entry, so no re-expansion is needed).
    fn release_held(
        _configs: &[Option<NoteFxConfig>; MAX_NOTE_FX],
        note: HeldNote,
        out: &mut FxOut,
    ) {
        out.push(note.pitch, 0, false, note.source, note.tone_id);
    }

    /// Releases every held and arpeggiated note.
    pub fn release_all(&mut self, out: &mut FxOut) {
        self.stop_arp(out);
        for held in self.held.iter_mut() {
            if let Some(note) = held.take() {
                Self::release_held(&self.configs, note, out);
            }
        }
    }

    fn arp_step(&mut self, out: &mut FxOut) {
        let Some((rate, mode, octaves, gate)) = self.arp_config() else {
            return;
        };
        // Release the previous step unconditionally: within one chunk the
        // catch-up loop may fire several steps, and every note-on must get
        // its matching note-off even when the gate window has not elapsed.
        for slot in self.arp_sounding.iter_mut().take(self.arp_sounding_count) {
            if let Some(entry) = slot.take() {
                out.push(entry.pitch, 0, false, entry.source, entry.note_id);
            }
        }
        self.arp_sounding_count = 0;
        self.gate_off_phase = None;
        // Pattern pitches: held notes expanded over octaves, in mode order.
        let mut pattern: [u8; 64] = [0; 64];
        let mut count = 0_usize;
        let mut held_pitches: [u8; 64] = [0; 64];
        let mut held_count = 0_usize;
        for held in self.held.iter().flatten() {
            if held_count < held_pitches.len() {
                held_pitches[held_count] = held.pitch;
                held_count += 1;
            }
        }
        held_pitches[..held_count].sort_unstable();
        for octave in 0..u32::from(octaves.min(4)) {
            for &pitch in held_pitches[..held_count].iter() {
                let p = i16::from(pitch) + 12 * octave as i16;
                if (0..=127).contains(&p) && count < pattern.len() {
                    pattern[count] = p as u8;
                    count += 1;
                }
            }
        }
        if count == 0 {
            self.next_step_phase = None;
            return;
        }
        let idx = match mode {
            ArpMode::Random => (self.next_rand() as usize) % count,
            ArpMode::Up => {
                let i = self.arp_index % count;
                self.arp_index = self.arp_index.wrapping_add(1);
                i
            }
            ArpMode::Down => {
                let i = (count - 1).saturating_sub(self.arp_index % count);
                self.arp_index = self.arp_index.wrapping_add(1);
                i
            }
            ArpMode::UpDown => {
                if count == 1 {
                    0
                } else {
                    let period = 2 * count - 2;
                    let pos = self.arp_index % period;
                    self.arp_index = (self.arp_index + 1) % period;
                    if pos < count { pos } else { period - pos }
                }
            }
        };
        let _ = self.arp_up;
        let pitch = pattern[idx.min(count - 1)];
        let (velocity, source, root_note_id, root_pitch) = self
            .held
            .iter()
            .flatten()
            .find(|h| h.pitch % 12 == pitch % 12)
            .map_or_else(
                || {
                    self.held
                        .iter()
                        .flatten()
                        .next()
                        .map_or((100, NoteSource::Sequencer, None, pitch), |h| {
                            (h.velocity, h.source, h.note_id, h.root_pitch)
                        })
                },
                |h| (h.velocity, h.source, h.note_id, h.root_pitch),
            );
        // Chord configs after the Arpeggiator harmonize each arp step.
        let mut post_arp_chords: [[i8; 4]; 4] = [[0; 4]; 4];
        let mut post_arp_count = 0_usize;
        if let Some(arp_pos) = self
            .configs
            .iter()
            .position(|cfg| matches!(cfg, Some(NoteFxConfig::Arpeggiator { enabled: true, .. })))
        {
            for cfg in self.configs[arp_pos + 1..].iter().flatten() {
                if let NoteFxConfig::Chord {
                    enabled: true,
                    intervals,
                } = cfg
                    && post_arp_count < post_arp_chords.len()
                {
                    post_arp_chords[post_arp_count] = *intervals;
                    post_arp_count += 1;
                }
            }
        }
        out.push(pitch, velocity, true, source, root_note_id);
        self.arp_sounding_count = 0;
        if self.arp_sounding_count < 16 {
            self.arp_sounding[self.arp_sounding_count] = Some(ArpSounding {
                pitch,
                source,
                note_id: root_note_id,
                root_note_id,
                input_pitch: root_pitch,
            });
            self.arp_sounding_count += 1;
        }
        for intervals in &post_arp_chords[..post_arp_count] {
            for (index, &interval) in intervals.iter().enumerate().filter(|&(_, &i)| i != 0) {
                let p = i16::from(pitch) + i16::from(interval);
                if !(0..=127).contains(&p) {
                    continue;
                }
                let tone_id = chord_note_id(root_note_id, index);
                out.push(p as u8, velocity, true, source, tone_id);
                if self.arp_sounding_count < 16 {
                    self.arp_sounding[self.arp_sounding_count] = Some(ArpSounding {
                        pitch: p as u8,
                        source,
                        note_id: tone_id,
                        root_note_id,
                        input_pitch: root_pitch,
                    });
                    self.arp_sounding_count += 1;
                }
            }
        }
        let step_samples = self.step_samples(rate);
        // Advance from the previous boundary (not from `arp_phase`) so the
        // grid never drifts; only the initial step (no boundary yet) and
        // backward seeks resync to `arp_phase + step`.
        self.next_step_phase = Some(self.next_step_phase.unwrap_or(self.arp_phase) + step_samples);
        self.gate_off_phase = Some(self.arp_phase + (step_samples * f64::from(gate)).max(1.0));
    }
}

/// Snap `pitch` to the nearest in-scale pitch (root pitch-class, kind index
/// into the piano-roll scale table replicated here as degree sets).
pub fn enforce_scale(pitch: u8, root: u8, kind: usize) -> u8 {
    let degrees: &[u8] = match kind {
        0 => &[0, 2, 4, 5, 7, 9, 11], // Major
        1 => &[0, 2, 3, 5, 7, 8, 10], // Natural minor
        2 => &[0, 2, 4, 5, 7, 9, 10], // Mixolydian
        3 => &[0, 2, 4, 7, 9],        // Major pentatonic
        4 => &[0, 3, 5, 7, 10],       // Minor pentatonic
        5 => &[0, 2, 3, 5, 7, 9, 10], // Dorian
        6 => &[0, 2, 3, 5, 7, 8, 11], // Harmonic minor
        _ => &[0, 2, 4, 5, 7, 9, 11],
    };
    let in_scale = |p: u8| {
        let degree = (p % 12 + 12 - root % 12) % 12;
        degrees.contains(&degree)
    };
    if in_scale(pitch) {
        return pitch;
    }
    for distance in 1..=12_i16 {
        let up = i16::from(pitch) + distance;
        if up <= 127 && in_scale(up as u8) {
            return up as u8;
        }
        let down = i16::from(pitch) - distance;
        if down >= 0 && in_scale(down as u8) {
            return down as u8;
        }
    }
    pitch
}

#[cfg(test)]
mod tests {
    use super::*;
    use daw_core::{ArpMode, GridDivision};

    fn out_notes(out: &FxOut) -> Vec<(u8, u8, bool)> {
        out.iter().map(|n| (n.pitch, n.velocity, n.on)).collect()
    }

    #[test]
    fn chord_expands_and_releases() {
        let mut chain = TrackNoteFxChain::new(48_000);
        let mut out = FxOut::new();
        chain.set_configs(
            &[NoteFxConfig::Chord {
                enabled: true,
                intervals: [4, 7, 12, 0],
            }],
            &mut out,
        );
        chain.note_on(60, 100, 0, NoteSource::Sequencer, None, &mut out);
        assert_eq!(
            out_notes(&out),
            vec![
                (60, 100, true),
                (64, 100, true),
                (67, 100, true),
                (72, 100, true)
            ]
        );
        let mut out = FxOut::new();
        chain.note_off(60, NoteSource::Sequencer, None, &mut out);
        assert_eq!(out_notes(&out).len(), 4);
        assert!(out.iter().all(|n| !n.on));
    }

    #[test]
    fn chord_tones_get_distinct_ids_and_sound_as_separate_voices() {
        let mut chain = TrackNoteFxChain::new(48_000);
        let mut out = FxOut::new();
        chain.set_configs(
            &[NoteFxConfig::Chord {
                enabled: true,
                intervals: [4, 7, 12, 0],
            }],
            &mut out,
        );
        chain.note_on(60, 100, 0, NoteSource::Sequencer, Some(7), &mut out);
        let ids: Vec<Option<u64>> = out.iter().map(|n| n.note_id).collect();
        assert_eq!(ids.len(), 4);
        let mut unique = ids.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), 4, "every chord tone has its own voice id");
        // Through the synth, distinct IDs must not retrigger one voice.
        let mut synth = crate::synth::Synth::new(48_000);
        for note in out.iter() {
            synth.note_on(note.pitch, note.velocity, note.source, note.note_id);
        }
        assert_eq!(synth.active_voice_count(), 4);
        let mut out = FxOut::new();
        chain.note_off(60, NoteSource::Sequencer, Some(7), &mut out);
        for note in out.iter() {
            synth.note_off(note.pitch, note.source, note.note_id);
        }
        let (mut l, mut r) = ([0.0_f32; 64], [0.0_f32; 64]);
        synth.render_add(&mut l, &mut r, 64);
        // Voices that never rendered sit at envelope 0, so a released voice
        // deactivates on the first rendered sample.
        assert_eq!(synth.active_voice_count(), 0);
    }

    #[test]
    fn duplicate_note_on_dedupes_held_entry() {
        let mut chain = TrackNoteFxChain::new(48_000);
        let mut out = FxOut::new();
        chain.note_on(60, 100, 0, NoteSource::Sequencer, Some(7), &mut out);
        chain.note_on(60, 100, 0, NoteSource::Sequencer, Some(7), &mut out);
        let mut out = FxOut::new();
        chain.release_all(&mut out);
        let offs: Vec<_> = out.iter().filter(|n| !n.on && n.pitch == 60).collect();
        assert_eq!(offs.len(), 1, "one held entry for a re-chased note");
    }

    #[test]
    fn overlapping_same_pitch_releases_matching_id() {
        let mut chain = TrackNoteFxChain::new(48_000);
        let mut out = FxOut::new();
        chain.note_on(60, 100, 0, NoteSource::Sequencer, Some(1), &mut out);
        chain.note_on(60, 100, 0, NoteSource::Sequencer, Some(2), &mut out);
        let mut out = FxOut::new();
        chain.note_off(60, NoteSource::Sequencer, Some(2), &mut out);
        assert_eq!(out.iter().next().unwrap().note_id, Some(2));
        let mut out = FxOut::new();
        chain.release_all(&mut out);
        assert_eq!(
            out.iter().filter(|n| !n.on).last().unwrap().note_id,
            Some(1),
            "the other overlapping note remains held"
        );
    }

    #[test]
    fn arp_catchup_releases_every_step() {
        let mut chain = TrackNoteFxChain::new(48_000);
        let mut out = FxOut::new();
        chain.set_configs(
            &[NoteFxConfig::Arpeggiator {
                enabled: true,
                rate: GridDivision::Eighth,
                mode: ArpMode::Up,
                octaves: 1,
                gate: 0.9,
            }],
            &mut out,
        );
        let sig = TimeSignature::FOUR_FOUR;
        let mut all: Vec<(u8, bool)> = Vec::new();
        let collect = |out: &FxOut, all: &mut Vec<(u8, bool)>| {
            all.extend(out.iter().map(|n| (n.pitch, n.on)));
        };
        chain.note_on(60, 100, 0, NoteSource::Sequencer, Some(1), &mut out);
        collect(&out, &mut all);
        chain.note_on(64, 100, 0, NoteSource::Sequencer, Some(2), &mut out);
        collect(&out, &mut all);
        // 25_000 frames spans two eighth steps (12_000 samples each).
        let mut out = FxOut::new();
        chain.tick(25_000, 48_000, 120.0, sig, 960, &mut out);
        collect(&out, &mut all);
        let mut out = FxOut::new();
        chain.release_all(&mut out);
        collect(&out, &mut all);
        // Every sounded pitch must be released again. (release_all also
        // emits harmless held-root offs for pitches whose arp voice already
        // gated off; those extra offs have no matching on and are ignored.)
        let mut sounding: Vec<u8> = Vec::new();
        for (pitch, on) in &all {
            if *on {
                sounding.push(*pitch);
            } else if let Some(pos) = sounding.iter().position(|p| p == pitch) {
                sounding.remove(pos);
            }
        }
        assert!(sounding.is_empty(), "stuck arp pitches: {sounding:?}");
        assert!(
            all.iter().filter(|(_, on)| *on).count() >= 3,
            "catch-up emitted multiple steps"
        );
    }

    #[test]
    fn arpeggiator_cycles_up_and_gates_off() {
        let mut chain = TrackNoteFxChain::new(48_000);
        let mut out = FxOut::new();
        chain.set_configs(
            &[NoteFxConfig::Arpeggiator {
                enabled: true,
                rate: GridDivision::Eighth,
                mode: ArpMode::Up,
                octaves: 1,
                gate: 0.5,
            }],
            &mut out,
        );
        let sig = TimeSignature::FOUR_FOUR;
        chain.note_on(60, 100, 0, NoteSource::Sequencer, None, &mut out);
        chain.note_on(64, 100, 0, NoteSource::Sequencer, None, &mut out);
        chain.note_on(67, 100, 0, NoteSource::Sequencer, None, &mut out);
        // First note fires immediately (lowest held pitch in Up mode).
        assert!(
            out.iter().any(|n| n.on && n.pitch == 60),
            "{:?}",
            out_notes(&out)
        );
        let step = GridDivision::Eighth.ticks(sig);
        // One eighth at 120 BPM / 48 kHz = 12000 samples.
        let mut out = FxOut::new();
        chain.tick(12_000, 48_000, 120.0, sig, step, &mut out);
        assert!(
            out.iter().any(|n| n.on && n.pitch == 64),
            "second step should play 64: {:?}",
            out_notes(&out)
        );
        let mut out = FxOut::new();
        chain.tick(12_000, 48_000, 120.0, sig, 2 * step, &mut out);
        assert!(out.iter().any(|n| n.on && n.pitch == 67));
        // Releasing all held notes silences the pattern.
        let mut out = FxOut::new();
        chain.note_off(60, NoteSource::Sequencer, None, &mut out);
        chain.note_off(64, NoteSource::Sequencer, None, &mut out);
        chain.note_off(67, NoteSource::Sequencer, None, &mut out);
        assert!(out.iter().all(|n| !n.on));
    }

    #[test]
    fn arpeggiator_steps_while_stopped_and_resyncs_on_backward_jump() {
        // Regression test (audit #15 / test #2): phase-driven stepping
        // continues with the transport stopped (now_tick frozen at 0)
        // and resyncs cleanly across a backward seek instead of stalling.
        let mut chain = TrackNoteFxChain::new(48_000);
        let mut out = FxOut::new();
        chain.set_configs(
            &[NoteFxConfig::Arpeggiator {
                enabled: true,
                rate: GridDivision::Eighth,
                mode: ArpMode::Up,
                octaves: 1,
                gate: 0.9,
            }],
            &mut out,
        );
        let sig = TimeSignature::FOUR_FOUR;
        chain.note_on(60, 100, 10_000, NoteSource::Sequencer, None, &mut out);
        chain.note_on(64, 100, 10_000, NoteSource::Sequencer, None, &mut out);
        assert!(out.iter().any(|n| n.on && n.pitch == 60));
        // Stopped transport (now_tick pinned at 0): the first call resyncs
        // the boundary (backward from the note_on tick) without stepping…
        let mut out = FxOut::new();
        chain.tick(12_000, 48_000, 120.0, sig, 0, &mut out);
        assert!(
            !out.iter().any(|n| n.on),
            "resync call must not burst: {:?}",
            out_notes(&out)
        );
        // …and the next step interval fires normally while still stopped.
        let mut out = FxOut::new();
        chain.tick(12_000, 48_000, 120.0, sig, 0, &mut out);
        assert!(
            out.iter().any(|n| n.on && n.pitch == 64),
            "stopped stepping should play 64: {:?}",
            out_notes(&out)
        );
        // Forward jump, then a backward seek (loop wrap): resync, then
        // stepping continues from the resynced boundary.
        let mut out = FxOut::new();
        chain.tick(12_000, 48_000, 120.0, sig, 480, &mut out);
        assert!(out.iter().any(|n| n.on && n.pitch == 60));
        let mut out = FxOut::new();
        chain.tick(100, 48_000, 120.0, sig, 0, &mut out);
        assert!(!out.iter().any(|n| n.on), "backward resync must not burst");
        let mut out = FxOut::new();
        chain.tick(12_000, 48_000, 120.0, sig, 0, &mut out);
        assert!(
            out.iter().any(|n| n.on && n.pitch == 64),
            "stepping continues after backward jump: {:?}",
            out_notes(&out)
        );
    }

    #[test]
    fn release_source_only_releases_matching_source() {
        let mut chain = TrackNoteFxChain::new(48_000);
        let mut out = FxOut::new();
        chain.set_configs(
            &[NoteFxConfig::Arpeggiator {
                enabled: true,
                rate: GridDivision::Eighth,
                mode: ArpMode::Up,
                octaves: 1,
                gate: 0.9,
            }],
            &mut out,
        );
        chain.note_on(60, 100, 0, NoteSource::Live, Some(7), &mut out);
        chain.note_on(64, 100, 0, NoteSource::Sequencer, Some(9), &mut out);

        let mut out = FxOut::new();
        chain.release_source(NoteSource::Live, &mut out);
        assert!(
            out.iter()
                .any(|n| !n.on && n.pitch == 60 && n.source == NoteSource::Live),
            "live pitch released: {:?}",
            out.notes[..out.len].iter().collect::<Vec<_>>()
        );
        assert!(
            out.iter().all(|n| n.source == NoteSource::Live),
            "sequencer notes untouched by a live release"
        );
        assert!(
            chain.held.iter().any(|h| h.is_some_and(|h| h.pitch == 64)),
            "sequencer pitch still held"
        );
    }

    #[test]
    fn live_arp_keeps_sibling_keys_held_when_one_is_lifted() {
        // Audit #4: lifting one live key must not remove the other chord
        // tones from the arpeggiator's held set.
        let mut chain = TrackNoteFxChain::new(48_000);
        let mut out = FxOut::new();
        chain.set_configs(
            &[NoteFxConfig::Arpeggiator {
                enabled: true,
                rate: GridDivision::Eighth,
                mode: ArpMode::Up,
                octaves: 1,
                gate: 0.9,
            }],
            &mut out,
        );
        let sig = TimeSignature::FOUR_FOUR;
        chain.note_on(60, 100, 0, NoteSource::Live, None, &mut out);
        chain.note_on(64, 100, 0, NoteSource::Live, None, &mut out);
        chain.note_on(67, 100, 0, NoteSource::Live, None, &mut out);
        let mut out = FxOut::new();
        chain.note_off(60, NoteSource::Live, None, &mut out);
        assert!(
            chain.held.iter().flatten().all(|h| h.root_pitch != 60),
            "only the lifted key's held entries are removed"
        );
        assert!(
            chain.held.iter().flatten().any(|h| h.pitch == 64)
                && chain.held.iter().flatten().any(|h| h.pitch == 67),
            "E4/G4 stay held"
        );
        // The pattern keeps stepping through the surviving keys.
        let mut out = FxOut::new();
        chain.tick(12_000, 48_000, 120.0, sig, 480, &mut out);
        assert!(
            out.iter().any(|n| n.on),
            "arp continues: {:?}",
            out_notes(&out)
        );
    }

    #[test]
    fn stacked_chords_release_every_compounded_tone() {
        // Audit #4: C + [4] then + [7] expands to C/E/G/Bb; release must
        // emit exactly the voices that note-on started.
        let mut chain = TrackNoteFxChain::new(48_000);
        let mut out = FxOut::new();
        chain.set_configs(
            &[
                NoteFxConfig::Chord {
                    enabled: true,
                    intervals: [4, 0, 0, 0],
                },
                NoteFxConfig::Chord {
                    enabled: true,
                    intervals: [7, 0, 0, 0],
                },
            ],
            &mut out,
        );
        chain.note_on(60, 100, 0, NoteSource::Sequencer, Some(11), &mut out);
        let mut ons: Vec<(u8, Option<u64>)> = out.iter().map(|n| (n.pitch, n.note_id)).collect();
        assert_eq!(ons.len(), 4, "root plus both chord layers");
        let mut out = FxOut::new();
        chain.note_off(60, NoteSource::Sequencer, Some(11), &mut out);
        let mut offs: Vec<(u8, Option<u64>)> = out.iter().map(|n| (n.pitch, n.note_id)).collect();
        ons.sort_unstable();
        offs.sort_unstable();
        assert_eq!(offs, ons, "every compounded tone released exactly once");
        assert!(chain.held.iter().all(Option::is_none));
    }

    #[test]
    fn sequencer_chase_keeps_upper_octave_arp_voice() {
        // Audit #4: the chase filter must see the input pitch, not the
        // octave-shifted arp output.
        let mut chain = TrackNoteFxChain::new(48_000);
        let mut out = FxOut::new();
        chain.set_configs(
            &[NoteFxConfig::Arpeggiator {
                enabled: true,
                rate: GridDivision::Eighth,
                mode: ArpMode::Up,
                octaves: 2,
                gate: 0.9,
            }],
            &mut out,
        );
        let sig = TimeSignature::FOUR_FOUR;
        chain.note_on(60, 100, 0, NoteSource::Sequencer, Some(5), &mut out);
        let mut out = FxOut::new();
        chain.tick(12_000, 48_000, 120.0, sig, 480, &mut out);
        assert!(
            out.iter().any(|n| n.on && n.pitch == 72),
            "second step is the upper octave: {:?}",
            out_notes(&out)
        );
        let mut out = FxOut::new();
        chain.release_sequencer_except(
            1,
            &mut |_: u64, note_id: u64, pitch: u8| note_id == 5 && pitch == 60,
            &mut out,
        );
        assert_eq!(
            out.len, 0,
            "the sounding 72 came from input pitch 60 and must survive"
        );
    }

    #[test]
    fn scale_enforcer_and_chance_gate_notes() {
        let mut chain = TrackNoteFxChain::new(48_000);
        let mut out = FxOut::new();
        chain.set_configs(
            &[NoteFxConfig::ScaleEnforcer {
                enabled: true,
                root: 0,
                kind: 0,
            }],
            &mut out,
        );
        chain.note_on(61, 100, 0, NoteSource::Sequencer, None, &mut out);
        assert_eq!(
            out_notes(&out),
            vec![(62, 100, true)],
            "C# snaps to D in C major"
        );
    }
    #[test]
    fn chord_tones_inherit_input_velocity() {
        let mut chain = TrackNoteFxChain::new(48_000);
        let mut out = FxOut::new();
        chain.set_configs(
            &[NoteFxConfig::Chord {
                enabled: true,
                intervals: [4, 7, 12, 0],
            }],
            &mut out,
        );
        chain.note_on(60, 42, 0, NoteSource::Sequencer, None, &mut out);
        assert_eq!(
            out_notes(&out),
            vec![
                (60, 42, true),
                (64, 42, true),
                (67, 42, true),
                (72, 42, true)
            ]
        );
    }

    #[test]
    fn arp_first_step_uses_cold_start_rate_and_bpm() {
        // 44.1 kHz / 60 BPM: an eighth note is 22_050 samples. Before the
        // first tick(), the chain must already step at that rate (not the
        // 48 kHz / 120 BPM defaults, whose eighth is 12_000 samples).
        let mut chain = TrackNoteFxChain::new(44_100);
        chain.set_tempo(44_100, 60.0);
        let mut out = FxOut::new();
        chain.set_configs(
            &[NoteFxConfig::Arpeggiator {
                enabled: true,
                rate: GridDivision::Eighth,
                mode: ArpMode::Up,
                octaves: 1,
                gate: 0.9,
            }],
            &mut out,
        );
        chain.note_on(60, 100, 0, NoteSource::Sequencer, Some(1), &mut out);
        chain.note_on(64, 100, 0, NoteSource::Sequencer, Some(2), &mut out);
        let sig = TimeSignature::FOUR_FOUR;
        let mut out = FxOut::new();
        chain.tick(22_049, 44_100, 60.0, sig, 480, &mut out);
        assert!(
            !out.iter().any(|n| n.on && n.pitch == 64),
            "second step must not fire before 22_050 samples: {:?}",
            out_notes(&out)
        );
        let mut out = FxOut::new();
        chain.tick(1, 44_100, 60.0, sig, 480, &mut out);
        assert!(
            out.iter().any(|n| n.on && n.pitch == 64),
            "second step fires at 22_050 samples: {:?}",
            out_notes(&out)
        );
    }

    #[test]
    fn identical_note_fx_config_does_not_release_held_arp() {
        let mut chain = TrackNoteFxChain::new(48_000);
        let cfg = NoteFxConfig::Arpeggiator {
            enabled: true,
            rate: GridDivision::Eighth,
            mode: ArpMode::Up,
            octaves: 1,
            gate: 0.9,
        };
        let mut out = FxOut::new();
        chain.set_configs(&[cfg], &mut out);
        chain.note_on(60, 100, 0, NoteSource::Sequencer, Some(1), &mut out);
        chain.note_on(64, 100, 0, NoteSource::Sequencer, Some(2), &mut out);
        assert!(out.iter().any(|n| n.on));
        // An unrelated sync re-sends the identical config mid-arp.
        let mut out = FxOut::new();
        chain.set_configs(&[cfg], &mut out);
        assert_eq!(out.len, 0, "identical config must not release notes");
        // The arp is still alive: the next step still fires.
        let sig = TimeSignature::FOUR_FOUR;
        let mut out = FxOut::new();
        chain.tick(12_000, 48_000, 120.0, sig, 480, &mut out);
        assert!(
            out.iter().any(|n| n.on && n.pitch == 64),
            "arp continues after identical re-sync: {:?}",
            out_notes(&out)
        );
    }
}
````

### FILE `crates/daw-engine/src/midi_in.rs` (455 lines, 15.7 KB)

````rust
//! Cross-platform live hardware MIDI input using `midir`.
//!
//! Parsed MIDI channel-voice events (`NoteOn`, `NoteOff`, CC `AllNotesOff`) are
//! forwarded lock-free over an SPSC `rtrb::Producer<LiveMidiEvent>` to `AudioEngine`.

use core::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use daw_core::{LiveMidiEvent, MAX_MIDI_IN_PORTS, TaggedMidiEvent, monotonic_ns};
use midir::{ConnectErrorKind, Ignore, InitError, MidiInput, MidiInputConnection};
use rtrb::{Consumer, Producer, RingBuffer};

const CLIENT_NAME: &str = "OverDAW MIDI Input";
const PORT_CONN_NAME: &str = "overdaw-midi-in";

/// Errors returned when enumerating or connecting hardware MIDI input ports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MidiInputError {
    Init(String),
    PortNotFound(String),
    Connect(String),
    MissingProducer,
}

impl fmt::Display for MidiInputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Init(msg) => write!(f, "failed to initialize MIDI input: {msg}"),
            Self::PortNotFound(name) => write!(f, "MIDI input port not found: {name}"),
            Self::Connect(msg) => write!(f, "failed to open MIDI input port: {msg}"),
            Self::MissingProducer => write!(f, "audio MIDI ring buffer is not attached"),
        }
    }
}

impl std::error::Error for MidiInputError {}

impl From<InitError> for MidiInputError {
    fn from(value: InitError) -> Self {
        Self::Init(value.to_string())
    }
}

/// Parses a single complete hardware MIDI packet into a [`LiveMidiEvent`].
///
/// Ignores unsupported messages (SysEx, clocks, pitch bend, generic CCs) and
/// maps Note On with velocity 0 to [`LiveMidiEvent::NoteOff`].
#[must_use]
pub fn parse_midi_bytes(data: &[u8]) -> Option<LiveMidiEvent> {
    parse_midi_bytes_with_channel(data).map(|(_, event)| event)
}

/// Like [`parse_midi_bytes`], also returning the channel (`0..=15`).
#[must_use]
pub fn parse_midi_bytes_with_channel(data: &[u8]) -> Option<(u8, LiveMidiEvent)> {
    if data.is_empty() {
        return None;
    }

    let status = data[0];
    // System Reset (0xFF)
    if status == 0xFF {
        return Some((0, LiveMidiEvent::AllNotesOff));
    }
    // System Common / Real-Time messages (< 0x80 or >= 0xF0) carry no note events.
    if !(0x80..0xF0).contains(&status) || data.len() < 3 {
        return None;
    }

    let channel = status & 0x0F;
    let kind = status & 0xF0;
    let d1 = data[1] & 0x7F;
    let d2 = data[2] & 0x7F;

    let event = match kind {
        0x90 => {
            if d2 == 0 {
                LiveMidiEvent::NoteOff { pitch: d1 }
            } else {
                LiveMidiEvent::NoteOn {
                    pitch: d1,
                    velocity: d2,
                }
            }
        }
        0x80 => LiveMidiEvent::NoteOff { pitch: d1 },
        // CC 120 (All Sound Off) and CC 123 (All Notes Off)
        0xB0 if d1 == 120 || d1 == 123 => LiveMidiEvent::AllNotesOff,
        0xB0 => LiveMidiEvent::ControlChange { cc: d1, value: d2 },
        0xE0 => LiveMidiEvent::PitchBend((i16::from(d2) << 7 | i16::from(d1)) - 8192),
        _ => return None,
    };
    Some((channel, event))
}

/// Lists all currently available OS MIDI input port names.
pub fn list_midi_input_ports() -> Result<Vec<String>, MidiInputError> {
    let midi_in = MidiInput::new(CLIENT_NAME)?;
    let ports = midi_in.ports();
    let mut names = Vec::with_capacity(ports.len());
    for port in ports {
        if let Ok(name) = midi_in.port_name(&port) {
            names.push(name);
        }
    }
    Ok(names)
}

/// A hardware MIDI event and its arrival time on the [`monotonic_ns`] clock.
pub type TimedMidiEvent = (LiveMidiEvent, u64);

type RecordProducer = Producer<(TaggedMidiEvent, u64)>;
type RecordHandoff = Arc<Mutex<Option<RecordProducer>>>;

struct PortCallbackState {
    port_index: u8,
    tx: Option<Producer<TaggedMidiEvent>>,
    handoff: Arc<Mutex<Option<Producer<TaggedMidiEvent>>>>,
    record_tx: Option<RecordProducer>,
    record_handoff: RecordHandoff,
    activity_count: Arc<AtomicU64>,
    dropped_count: Arc<AtomicU64>,
}

/// Multi-port MIDI input host: up to [`MAX_MIDI_IN_PORTS`] simultaneous
/// connections, each with its own SPSC ring buffer and recording tap.
pub struct MultiMidiInputHost {
    connections: [Option<MidiInputConnection<PortCallbackState>>; MAX_MIDI_IN_PORTS],
    producers: [Option<Producer<TaggedMidiEvent>>; MAX_MIDI_IN_PORTS],
    record_producers: [Option<Producer<(TaggedMidiEvent, u64)>>; MAX_MIDI_IN_PORTS],
    record_consumers: Vec<Consumer<(TaggedMidiEvent, u64)>>,
    names: [Option<String>; MAX_MIDI_IN_PORTS],
    activity_count: Arc<AtomicU64>,
    dropped_count: Arc<AtomicU64>,
}

impl MultiMidiInputHost {
    #[must_use]
    pub fn new(txs: [Producer<TaggedMidiEvent>; MAX_MIDI_IN_PORTS]) -> Self {
        let producers = txs.map(Some);
        let mut record_producers = Vec::with_capacity(MAX_MIDI_IN_PORTS);
        let mut record_consumers = Vec::with_capacity(MAX_MIDI_IN_PORTS);
        for _ in 0..MAX_MIDI_IN_PORTS {
            let (producer, consumer) = RingBuffer::new(1024);
            record_producers.push(Some(producer));
            record_consumers.push(consumer);
        }
        Self {
            connections: std::array::from_fn(|_| None),
            producers,
            record_producers: record_producers
                .try_into()
                .unwrap_or_else(|_| std::array::from_fn(|_| None)),
            record_consumers,
            names: std::array::from_fn(|_| None),
            activity_count: Arc::new(AtomicU64::new(0)),
            dropped_count: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Replaces every engine producer (after an audio-device restart) and
    /// reopens the ports that were connected before.
    pub fn replace_producers(
        &mut self,
        txs: [Producer<TaggedMidiEvent>; MAX_MIDI_IN_PORTS],
    ) -> Result<(), MidiInputError> {
        let names: Vec<String> = self
            .connected_ports()
            .into_iter()
            .map(|(_, name)| name)
            .collect();
        for index in 0..MAX_MIDI_IN_PORTS {
            self.disconnect_slot(index);
        }
        self.producers = txs.map(Some);
        // Attempt every previously connected port: one unplugged controller
        // must not drop the remaining ports on audio restart.
        let mut first_err: Option<MidiInputError> = None;
        for name in &names {
            if let Err(err) = self.connect_port(name)
                && first_err.is_none()
            {
                first_err = Some(err);
            }
        }
        match first_err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    /// Drains recorded (event, arrival timestamp) pairs from all ports.
    pub fn drain_recorded_events(&mut self, out: &mut Vec<(TaggedMidiEvent, u64)>) {
        for consumer in &mut self.record_consumers {
            while let Ok(event) = consumer.pop() {
                out.push(event);
            }
        }
    }

    #[must_use]
    pub fn activity_count(&self) -> u64 {
        self.activity_count.load(Ordering::Relaxed)
    }

    #[must_use]
    pub fn dropped_count(&self) -> u64 {
        self.dropped_count.load(Ordering::Relaxed)
    }

    #[must_use]
    pub fn connected_ports(&self) -> Vec<(u8, String)> {
        self.names
            .iter()
            .enumerate()
            .filter_map(|(index, name)| {
                name.as_ref()
                    .map(|name| (u8::try_from(index).unwrap_or(0), name.clone()))
            })
            .collect()
    }

    #[must_use]
    pub fn connected_port_name(&self) -> Option<&str> {
        self.names.iter().flatten().next().map(String::as_str)
    }

    /// Connects one more port to the first free slot.
    pub fn connect_port(&mut self, port_name: &str) -> Result<u8, MidiInputError> {
        if let Some((index, _)) = self
            .connected_ports()
            .into_iter()
            .find(|(_, name)| name == port_name)
        {
            return Ok(index);
        }
        let slot = self
            .producers
            .iter()
            .position(Option::is_some)
            .ok_or(MidiInputError::MissingProducer)?;
        let producer = self.producers[slot]
            .take()
            .ok_or(MidiInputError::MissingProducer)?;
        let mut midi_in = match MidiInput::new(CLIENT_NAME) {
            Ok(midi_in) => midi_in,
            Err(err) => {
                self.producers[slot] = Some(producer);
                return Err(MidiInputError::from(err));
            }
        };
        midi_in.ignore(Ignore::All);
        let target_port = midi_in
            .ports()
            .into_iter()
            .find(|port| midi_in.port_name(port).ok().as_deref() == Some(port_name));
        let Some(port) = target_port else {
            self.producers[slot] = Some(producer);
            return Err(MidiInputError::PortNotFound(port_name.to_owned()));
        };
        let handoff = Arc::new(Mutex::new(Some(producer)));
        let record_slot = self.record_producers[slot].take();
        let record_handoff = Arc::new(Mutex::new(record_slot));
        let port_index = u8::try_from(slot).unwrap_or(0);
        let state = PortCallbackState {
            port_index,
            tx: None,
            handoff: Arc::clone(&handoff),
            record_tx: None,
            record_handoff: Arc::clone(&record_handoff),
            activity_count: Arc::clone(&self.activity_count),
            dropped_count: Arc::clone(&self.dropped_count),
        };
        match midi_in.connect(
            &port,
            PORT_CONN_NAME,
            |_timestamp_us, bytes, state: &mut PortCallbackState| {
                if state.tx.is_none()
                    && let Ok(mut guard) = state.handoff.try_lock()
                {
                    state.tx = guard.take();
                }
                if state.record_tx.is_none()
                    && let Ok(mut guard) = state.record_handoff.try_lock()
                {
                    state.record_tx = guard.take();
                }
                let Some((channel, event)) = parse_midi_bytes_with_channel(bytes) else {
                    return;
                };
                let tagged = TaggedMidiEvent {
                    port_index: state.port_index,
                    channel,
                    event,
                };
                let mut dropped = false;
                if let Some(record) = state.record_tx.as_mut() {
                    dropped |= record.push((tagged, monotonic_ns())).is_err();
                }
                if let Some(tx) = state.tx.as_mut() {
                    if tx.push(tagged).is_ok() {
                        state.activity_count.fetch_add(1, Ordering::Relaxed);
                    } else {
                        dropped = true;
                    }
                }
                if dropped {
                    state.dropped_count.fetch_add(1, Ordering::Relaxed);
                }
            },
            state,
        ) {
            Ok(connection) => {
                self.connections[slot] = Some(connection);
                self.names[slot] = Some(port_name.to_owned());
                Ok(port_index)
            }
            Err(err) => {
                self.producers[slot] = handoff.lock().ok().and_then(|mut guard| guard.take());
                self.record_producers[slot] = record_handoff
                    .lock()
                    .ok()
                    .and_then(|mut guard| guard.take());
                let message = match err.kind() {
                    ConnectErrorKind::InvalidPort => "invalid or disconnected port".to_owned(),
                    ConnectErrorKind::Other(reason) => reason.to_owned(),
                };
                Err(MidiInputError::Connect(message))
            }
        }
    }

    /// Legacy single-port API: disconnects every port, then opens `port_name`.
    pub fn connect(&mut self, port_name: &str) -> Result<(), MidiInputError> {
        for index in 0..MAX_MIDI_IN_PORTS {
            self.disconnect_slot(index);
        }
        self.connect_port(port_name).map(|_| ())
    }

    pub fn disconnect_port(&mut self, port_name: &str) {
        if let Some(index) = self
            .names
            .iter()
            .position(|name| name.as_deref() == Some(port_name))
        {
            self.disconnect_slot(index);
        }
    }

    fn disconnect_slot(&mut self, slot: usize) {
        if let Some(connection) = self.connections.get_mut(slot).and_then(Option::take) {
            let (_midi_in, state) = connection.close();
            self.producers[slot] = state
                .tx
                .or_else(|| state.handoff.lock().ok().and_then(|mut guard| guard.take()));
            self.record_producers[slot] = state.record_tx.or_else(|| {
                state
                    .record_handoff
                    .lock()
                    .ok()
                    .and_then(|mut guard| guard.take())
            });
            self.names[slot] = None;
        }
    }
}

impl Drop for MultiMidiInputHost {
    fn drop(&mut self) {
        for index in 0..MAX_MIDI_IN_PORTS {
            self.disconnect_slot(index);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_midi_bytes_preserves_every_channel() {
        for channel in 0..16_u8 {
            assert_eq!(
                parse_midi_bytes_with_channel(&[0x90 | channel, 60, 100]),
                Some((
                    channel,
                    LiveMidiEvent::NoteOn {
                        pitch: 60,
                        velocity: 100
                    }
                ))
            );
            assert_eq!(
                parse_midi_bytes_with_channel(&[0x80 | channel, 64, 0]),
                Some((channel, LiveMidiEvent::NoteOff { pitch: 64 }))
            );
            assert_eq!(
                parse_midi_bytes_with_channel(&[0xB0 | channel, 74, 42]),
                Some((channel, LiveMidiEvent::ControlChange { cc: 74, value: 42 }))
            );
            assert_eq!(
                parse_midi_bytes_with_channel(&[0xE0 | channel, 0, 64]),
                Some((channel, LiveMidiEvent::PitchBend(0)))
            );
        }
    }

    #[test]
    fn parse_midi_bytes_decodes_notes_cc_and_ignores_unsupported_messages() {
        assert_eq!(
            parse_midi_bytes(&[0x90, 60, 100]),
            Some(LiveMidiEvent::NoteOn {
                pitch: 60,
                velocity: 100
            })
        );
        // Channel 4 Note On with velocity 0 must act as Note Off per MIDI spec.
        assert_eq!(
            parse_midi_bytes(&[0x93, 64, 0]),
            Some(LiveMidiEvent::NoteOff { pitch: 64 })
        );
        // Channel 16 Note Off
        assert_eq!(
            parse_midi_bytes(&[0x8F, 72, 64]),
            Some(LiveMidiEvent::NoteOff { pitch: 72 })
        );
        // CC 123 (All Notes Off) & CC 120 (All Sound Off)
        assert_eq!(
            parse_midi_bytes(&[0xB0, 123, 0]),
            Some(LiveMidiEvent::AllNotesOff)
        );
        assert_eq!(
            parse_midi_bytes(&[0xB2, 120, 0]),
            Some(LiveMidiEvent::AllNotesOff)
        );
        // System Reset
        assert_eq!(parse_midi_bytes(&[0xFF]), Some(LiveMidiEvent::AllNotesOff));

        // Ignored / malformed packets
        assert_eq!(parse_midi_bytes(&[]), None);
        assert_eq!(parse_midi_bytes(&[0x90, 60]), None);
        assert_eq!(parse_midi_bytes(&[0xF8]), None);
        assert_eq!(
            parse_midi_bytes(&[0xB0, 64, 127]),
            Some(LiveMidiEvent::ControlChange { cc: 64, value: 127 })
        );
        assert_eq!(
            parse_midi_bytes(&[0xE0, 0, 64]),
            Some(LiveMidiEvent::PitchBend(0))
        );
        assert_eq!(parse_midi_bytes(&[0xF0, 0x7E, 0x7F, 0xF7]), None);
    }
}
````

### FILE `crates/daw-engine/src/midi_out.rs` (291 lines, 9.8 KB)

````rust
//! Lock-free MIDI output to hardware ports.
//!
//! The audio thread only pushes fixed-size [`MidiOutPacket`]s into an SPSC
//! ring buffer. A dedicated `overdaw-midi-out` worker thread owns the
//! consumer and the `midir` output connections, draining packets every
//! ~500 µs so hardware timing never depends on the UI frame rate. The UI
//! thread manages ports through an `mpsc` command channel. No locks or OS
//! calls ever run on the audio thread.

use core::fmt;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;
use std::time::Duration;

use daw_core::{MAX_MIDI_OUT_PORTS, MidiOutPacket};
use midir::{ConnectErrorKind, InitError, MidiOutput, MidiOutputConnection};
use rtrb::Consumer;

const CLIENT_NAME: &str = "OverDAW MIDI Output";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MidiOutputError {
    Init(String),
    PortNotFound(String),
    Connect(String),
}

impl fmt::Display for MidiOutputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Init(message) => write!(f, "failed to initialize MIDI output: {message}"),
            Self::PortNotFound(name) => write!(f, "MIDI output port not found: {name}"),
            Self::Connect(message) => write!(f, "failed to open MIDI output port: {message}"),
        }
    }
}

impl std::error::Error for MidiOutputError {}

impl From<InitError> for MidiOutputError {
    fn from(value: InitError) -> Self {
        Self::Init(value.to_string())
    }
}

/// Lists all currently available OS MIDI output port names.
pub fn list_midi_output_ports() -> Result<Vec<String>, MidiOutputError> {
    let output = MidiOutput::new(CLIENT_NAME)?;
    let ports = output.ports();
    let mut names = Vec::with_capacity(ports.len());
    for port in ports {
        if let Ok(name) = output.port_name(&port) {
            names.push(name);
        }
    }
    Ok(names)
}

/// Commands from the UI thread to the MIDI-out worker thread.
enum MidiOutCmd {
    Connect {
        name: String,
        reply: Sender<Result<u8, MidiOutputError>>,
    },
    Disconnect(String),
    ReplaceConsumer(Consumer<MidiOutPacket>),
    Shutdown,
}

/// Opens one output port on the worker thread; returns its slot index.
fn connect_on_worker(
    connections: &mut [Option<MidiOutputConnection>; MAX_MIDI_OUT_PORTS],
    names: &mut [Option<String>; MAX_MIDI_OUT_PORTS],
    port_name: &str,
) -> Result<u8, MidiOutputError> {
    if let Some(index) = names
        .iter()
        .position(|name| name.as_deref() == Some(port_name))
    {
        return Ok(u8::try_from(index).unwrap_or(0));
    }
    let slot = connections
        .iter()
        .position(Option::is_none)
        .ok_or_else(|| MidiOutputError::Connect("all output slots are in use".to_owned()))?;
    let output = MidiOutput::new(CLIENT_NAME)?;
    let target = output
        .ports()
        .into_iter()
        .find(|port| output.port_name(port).ok().as_deref() == Some(port_name));
    let Some(port) = target else {
        return Err(MidiOutputError::PortNotFound(port_name.to_owned()));
    };
    let connection = output
        .connect(&port, CLIENT_NAME)
        .map_err(|err| match err.kind() {
            ConnectErrorKind::InvalidPort => {
                MidiOutputError::Connect("invalid or disconnected port".to_owned())
            }
            ConnectErrorKind::Other(reason) => MidiOutputError::Connect(reason.to_owned()),
        })?;
    connections[slot] = Some(connection);
    names[slot] = Some(port_name.to_owned());
    Ok(u8::try_from(slot).unwrap_or(0))
}

/// Applies one worker command; returns `false` on shutdown.
fn handle_cmd(
    cmd: MidiOutCmd,
    consumer: &mut Consumer<MidiOutPacket>,
    connections: &mut [Option<MidiOutputConnection>; MAX_MIDI_OUT_PORTS],
    names: &mut [Option<String>; MAX_MIDI_OUT_PORTS],
) -> bool {
    match cmd {
        MidiOutCmd::Connect { name, reply } => {
            let _ = reply.send(connect_on_worker(connections, names, &name));
        }
        MidiOutCmd::Disconnect(name) => {
            if let Some(index) = names
                .iter()
                .position(|n| n.as_deref() == Some(name.as_str()))
            {
                connections[index] = None;
                names[index] = None;
            }
        }
        MidiOutCmd::ReplaceConsumer(new_consumer) => {
            *consumer = new_consumer;
        }
        MidiOutCmd::Shutdown => return false,
    }
    true
}

/// Worker loop: owns the consumer and connections, drains packets at a
/// sub-millisecond cadence independent of UI frame rate while any port is
/// open, and blocks (no wakeups) while none is.
fn run_worker(mut consumer: Consumer<MidiOutPacket>, cmd_rx: Receiver<MidiOutCmd>) {
    let mut connections: [Option<MidiOutputConnection>; MAX_MIDI_OUT_PORTS] =
        std::array::from_fn(|_| None);
    let mut names: [Option<String>; MAX_MIDI_OUT_PORTS] = std::array::from_fn(|_| None);
    loop {
        if connections.iter().all(Option::is_none) {
            // Nothing to send to: discard queued packets (so a later
            // connection never receives stale notes) and sleep until a
            // command arrives instead of polling 2000 times a second.
            while consumer.pop().is_ok() {}
            let Ok(cmd) = cmd_rx.recv() else {
                break;
            };
            if !handle_cmd(cmd, &mut consumer, &mut connections, &mut names) {
                break;
            }
            // Packets queued while no port was open are stale; a Connect
            // command must not replay them to the newly opened port.
            while consumer.pop().is_ok() {}
            continue;
        }
        // Handle every pending command before draining packets.
        let mut running = true;
        while let Ok(cmd) = cmd_rx.try_recv() {
            if !handle_cmd(cmd, &mut consumer, &mut connections, &mut names) {
                running = false;
                break;
            }
        }
        if !running {
            break;
        }
        let mut drained = false;
        while let Ok(packet) = consumer.pop() {
            drained = true;
            let Some(connection) = connections
                .get_mut(usize::from(packet.port_index))
                .and_then(Option::as_mut)
            else {
                continue;
            };
            let len = usize::from(packet.len).min(packet.bytes.len());
            let _ = connection.send(&packet.bytes[..len]);
        }
        if !drained {
            std::thread::sleep(Duration::from_micros(500));
        }
    }
}

/// UI-thread handle for hardware MIDI output. A dedicated worker thread
/// (spawned in [`Self::new`]) owns the consumer and connections; this
/// handle only mirrors port names and forwards commands, joining the
/// worker cleanly on drop.
pub struct MidiOutputHost {
    cmd_tx: Option<Sender<MidiOutCmd>>,
    worker: Option<JoinHandle<()>>,
    names: [Option<String>; MAX_MIDI_OUT_PORTS],
}

impl MidiOutputHost {
    #[must_use]
    pub fn new(consumer: Consumer<MidiOutPacket>) -> Self {
        let (cmd_tx, cmd_rx) = channel();
        let worker = std::thread::Builder::new()
            .name("overdaw-midi-out".to_owned())
            .spawn(move || run_worker(consumer, cmd_rx))
            .ok();
        Self {
            cmd_tx: worker.as_ref().map(|_| cmd_tx),
            worker,
            names: std::array::from_fn(|_| None),
        }
    }

    /// Hands the worker a fresh engine consumer (after a device restart).
    pub fn replace_consumer(&mut self, consumer: Consumer<MidiOutPacket>) {
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(MidiOutCmd::ReplaceConsumer(consumer));
        }
    }

    #[must_use]
    pub fn connected_ports(&self) -> Vec<(u8, String)> {
        self.names
            .iter()
            .enumerate()
            .filter_map(|(index, name)| {
                name.as_ref()
                    .map(|name| (u8::try_from(index).unwrap_or(0), name.clone()))
            })
            .collect()
    }

    #[must_use]
    pub fn connected_port_name(&self) -> Option<&str> {
        self.names.iter().flatten().next().map(String::as_str)
    }

    pub fn connect_port(&mut self, port_name: &str) -> Result<u8, MidiOutputError> {
        if let Some((index, _)) = self
            .connected_ports()
            .into_iter()
            .find(|(_, name)| name == port_name)
        {
            return Ok(index);
        }
        let Some(tx) = &self.cmd_tx else {
            return Err(MidiOutputError::Connect(
                "MIDI output thread is not running".to_owned(),
            ));
        };
        let (reply_tx, reply_rx) = channel();
        tx.send(MidiOutCmd::Connect {
            name: port_name.to_owned(),
            reply: reply_tx,
        })
        .map_err(|_| MidiOutputError::Connect("MIDI output thread is not running".to_owned()))?;
        let index = reply_rx
            .recv()
            .map_err(|_| MidiOutputError::Connect("MIDI output thread stopped".to_owned()))??;
        self.names[usize::from(index)] = Some(port_name.to_owned());
        Ok(index)
    }

    pub fn disconnect_port(&mut self, port_name: &str) {
        if let Some(index) = self
            .names
            .iter()
            .position(|name| name.as_deref() == Some(port_name))
        {
            self.names[index] = None;
        }
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(MidiOutCmd::Disconnect(port_name.to_owned()));
        }
    }

    /// Kept for call-site compatibility: the worker thread drains packets
    /// continuously, so there is nothing to poll on the UI thread.
    pub fn poll(&mut self) {}
}

impl Drop for MidiOutputHost {
    fn drop(&mut self) {
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(MidiOutCmd::Shutdown);
        }
        self.cmd_tx = None;
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
````

### FILE `crates/daw-engine/src/ext_tools.rs` (87 lines, 2.7 KB)

````rust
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
````

