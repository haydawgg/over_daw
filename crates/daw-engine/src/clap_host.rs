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
use clack_extensions::timer::{HostTimer, HostTimerImpl, PluginTimer, TimerError, TimerId};
use clack_host::events::event_types::{
    MidiEvent, NoteChokeEvent, NoteOffEvent, NoteOnEvent, ParamModEvent, ParamValueEvent,
    TransportEvent, TransportFlags,
};
use clack_host::events::io::{OutputEventBuffer, TryPushError};
use clack_host::events::spaces::CoreEventSpace;
use clack_host::events::{EventFlags, EventHeader, Match, Pckn, UnknownEvent};
use clack_host::prelude::*;
use clack_host::utils::{BeatTime, ClapId, SecondsTime};
use daw_core::{MAX_TRACKS, PPQ, SignatureMap};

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
    ProcessingFailed(String),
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
            Self::ProcessingFailed(msg) => {
                write!(f, "CLAP plugin failed while processing audio: {msg}")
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
    child_state: std::sync::Mutex<Option<crate::child_host::ChildState>>,
    log_warning_or_error_count: AtomicU64,
    audio_ports: OnceLock<Option<PluginAudioPorts>>,
    note_ports: OnceLock<Option<PluginNotePorts>>,
    params: OnceLock<Option<PluginParams>>,
    state: OnceLock<Option<PluginState>>,
    latency: OnceLock<Option<PluginLatency>>,
    tail: OnceLock<Option<PluginTail>>,
    gui: OnceLock<Option<PluginGui>>,
    timer: OnceLock<Option<PluginTimer>>,
    /// The plug-in reported its floating editor window was closed (by the user or itself).
    gui_closed: AtomicBool,
    gui_show_requested: AtomicBool,
    gui_hide_requested: AtomicBool,
}

impl OverDawSharedHandler {
    fn child_state(&self) -> Option<crate::child_host::ChildState> {
        self.child_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn set_child_state(&self, state: crate::child_host::ChildState) {
        *self
            .child_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(state);
    }

    fn clear_child_state(&self) {
        *self
            .child_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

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
        let _ = self.timer.set(instance.get_extension());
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
    timers: std::cell::RefCell<Vec<(TimerId, std::time::Duration, std::time::Instant)>>,
    next_timer: std::cell::Cell<u32>,
}

impl<'a> OverDawMainThreadHandler<'a> {
    fn new(shared: &'a OverDawSharedHandler) -> Self {
        Self {
            shared,
            state_dirty: AtomicBool::new(false),
            params_rescan_flags: AtomicU32::new(0),
            latency_changed: AtomicBool::new(false),
            ports_rescan_requested: AtomicBool::new(false),
            timers: Default::default(),
            next_timer: Default::default(),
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

impl HostTimerImpl for OverDawMainThreadHandler<'_> {
    fn register_timer(&self, ms: u32) -> Result<TimerId, HostError> {
        let id = self
            .next_timer
            .get()
            .checked_add(1)
            .ok_or(TimerError::RegisterError)?;
        self.next_timer.set(id);
        let period = std::time::Duration::from_millis(ms.max(1).into());
        self.timers
            .borrow_mut()
            .push((TimerId(id), period, std::time::Instant::now() + period));
        Ok(TimerId(id))
    }
    fn unregister_timer(&self, id: TimerId) -> Result<(), HostError> {
        let mut timers = self.timers.borrow_mut();
        let index = timers
            .iter()
            .position(|t| t.0 == id)
            .ok_or(TimerError::UnregisterError)?;
        timers.swap_remove(index);
        Ok(())
    }
}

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
            .register::<HostTimer>()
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

    /// The shadow instance can outlive a crashed child. It must never
    /// stand in for the child when writing a project or user preset.
    pub fn child_exited(&self) -> bool {
        self.instance.access_shared_handler(|h| {
            h.child_state()
                .as_ref()
                .is_some_and(crate::child_host::ChildState::crashed)
        })
    }

    /// Saves the plugin's opaque state via the CLAP `state` extension if supported;
    /// otherwise a snapshot of its parameter values (see [`PARAM_SNAPSHOT_MAGIC`]), empty
    /// when it has neither extension.
    pub fn save_state(&mut self) -> Result<Vec<u8>, ClapHostError> {
        if let Some(child) = self
            .instance
            .access_shared_handler(OverDawSharedHandler::child_state)
        {
            let state = child.save(std::time::Duration::from_millis(250)).ok_or_else(|| {
                ClapHostError::State(if child.crashed() {
                    "isolated plug-in exited or stopped responding. Reload the last captured state".to_owned()
                } else {
                    "isolated state unavailable or pending. Retry after processing".to_owned()
                })
            })?;
            // Refresh generic editor readback from the authoritative child.
            if !state.is_empty() {
                let _ = try_load_instance_state(&mut self.instance, &state);
            }
            return Ok(state);
        }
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
        // Preset/undo changes must remount both halves together. Updating
        // just the shadow would leave the audible child on the old preset.
        if self
            .instance
            .access_shared_handler(|h| h.child_state().is_some())
        {
            return Err(ClapHostError::State(
                "reload the isolated instance".to_owned(),
            ));
        }
        try_load_instance_state(&mut self.instance, blob)
    }

    /// Timers may run even without a visible editor. Wake the idle UI for
    /// the next deadline without making every plugin poll continuously.
    pub fn next_timer(&self) -> Option<std::time::Instant> {
        self.instance
            .access_handler(|h| h.timers.borrow().iter().map(|t| t.2).min())
    }

    /// Dispatches any pending main-thread callbacks requested by the plugin.
    pub fn poll_main_thread(&mut self) {
        // Release handler borrows before entering plugin code. A callback can
        // unregister itself or another pending timer.
        if let Some(timer) = self
            .instance
            .access_shared_handler(|h| h.timer.get().copied().flatten())
        {
            let now = std::time::Instant::now();
            let due = self.instance.access_handler(|h| {
                h.timers
                    .borrow()
                    .iter()
                    .filter(|t| t.2 <= now)
                    .map(|t| t.0)
                    .collect::<Vec<_>>()
            });
            for id in due {
                if self.instance.access_handler(|h| {
                    let mut timers = h.timers.borrow_mut();
                    let Some(t) = timers.iter_mut().find(|t| t.0 == id) else {
                        return false;
                    };
                    t.2 = now + t.1;
                    true
                }) {
                    timer.on_timer(&self.instance.plugin_handle(), id);
                }
            }
        }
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
        // A partial quantum is normal during playback. Delay background
        // capture until the child confirms it, but reject forced saves.
        if self.instance.access_shared_handler(|h| {
            h.child_state()
                .is_some_and(|child| !child.crashed() && child.edit_pending())
        }) {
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
        // The native window would edit only the inactive shadow. Keep
        // isolated edits on the generic controls that reach child audio.
        let gui = self.instance.access_shared_handler(|h| {
            if h.child_state().is_some() {
                return None;
            }
            h.gui.get().copied().flatten()
        })?;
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
        if node.is_isolated() {
            self.instance
                .access_shared_handler(OverDawSharedHandler::clear_child_state);
        }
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
    /// Always-zero input fed to the isolation client for plug-ins with no
    /// audio input port (instruments): their blocks are silence in, notes
    /// in the event stream, audio out.
    iso_silence: Vec<f32>,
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
            iso_silence: vec![0.0; max_frames],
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
            if backend.crashed() {
                0
            } else if backend.process_failed() {
                backend.ring_latency() as usize
            } else {
                backend.total_latency() as usize
            }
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
    /// for parameter enumeration. Its native editor is unavailable.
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
        self.processor
            .access_shared_handler(|h| h.set_child_state(backend.state.clone()));
        self.isolated = Some(backend);
        // The child starts unbypassed; sync an already-bypassed node so
        // its first forwarded block starts from the same state.
        if self.bypassed {
            self.mirror_isolation_event(crate::plugin_isolation::EVENT_BYPASS, 0, 1, 0, 0.0, None);
        }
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
        a: u32,
        b: u32,
        value: f64,
        note_id: Option<u64>,
    ) {
        if self.isolated.is_some() {
            self.iso_events
                .push(crate::plugin_isolation::IsolationEvent {
                    sample_offset,
                    kind,
                    a,
                    b,
                    value,
                    note_id,
                });
        }
    }

    /// The child exited, hung, or the plug-in failed to start or process.
    /// The node is passing audio through (effects) or silent
    /// (instruments) instead of processing.
    #[must_use]
    pub fn processing_failed(&self) -> bool {
        self.start_failed
            || self.isolated.as_ref().is_some_and(|backend| {
                backend.crashed() || backend.process_failed() || backend.stalled()
            })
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

    pub fn set_bypassed(&mut self, bypassed: bool) {
        self.bypassed = bypassed;
        // Lifecycle sync for an isolated child: drop every mirrored event
        // queued so far (they describe the pre-toggle world) and tell the
        // child about the toggle. Without this, events captured before
        // the switch would replay after unbypassing — including note-ons
        // whose note-offs were swallowed while bypassed, which would
        // stick forever.
        self.iso_events.clear();
        self.mirror_isolation_event(
            crate::plugin_isolation::EVENT_BYPASS,
            0,
            u32::from(bypassed),
            0,
            0.0,
            None,
        );
    }

    /// Queues a real-time allocation-free parameter value change for the next `process_block`.
    pub fn queue_param_value(&mut self, param_id: u32, value: f64) {
        if self.push_param_event(param_id, value, true) {
            // A user edit: the UI re-saves the plug-in's state into the project.
            self.param_pending = true;
        }
    }

    /// Like [`Self::queue_param_value`], for automation playback: the project's saved
    /// state is left alone, so playing automation doesn't mark the project edited.
    /// Returns whether the event was queued (callers must not treat a
    /// dropped value as sent).
    pub fn queue_automation_value(&mut self, param_id: u32, value: f64) -> bool {
        self.push_param_event(param_id, value, false)
    }

    fn push_param_event(&mut self, param_id: u32, value: f64, user_edit: bool) -> bool {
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
        let edit_sequence = match &self.isolated {
            Some(backend) if user_edit => backend.begin_edit(),
            _ => 0,
        };
        self.mirror_isolation_event(
            crate::plugin_isolation::EVENT_PARAM,
            0,
            param_id,
            edit_sequence,
            value,
            None,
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
            param_id,
            0,
            amount,
            None,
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
            u32::from(pitch),
            u32::from(vel_byte),
            0.0,
            note_id,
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
        self.push_note_off(sample_offset, pitch, clap_match, channel, note_id);
    }

    /// Pushes a note-off in the plug-in's dialect. `clap_id` is the CLAP
    /// note ID to stop; `None` means the sequenced note-on was refused
    /// (held-note table full) and never started, so nothing is pushed in
    /// either dialect — a MIDI note-off would cut an earlier held voice on
    /// the same pitch. `channel` is the channel the matching note-on used.
    fn push_note_off(
        &mut self,
        sample_offset: u32,
        pitch: u8,
        clap_id: Option<u32>,
        channel: u8,
        note_id: Option<u64>,
    ) {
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
                u32::from(pitch),
                0,
                0.0,
                note_id,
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
            u32::from(cc.min(127)),
            u32::from(value.min(127)),
            0.0,
            None,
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
            bend.clamp(-8192, 8191) as u32,
            0,
            0.0,
            None,
        );
    }

    /// Releases all currently held sequencer notes without disturbing live keyboard notes.
    pub fn release_sequencer_notes(&mut self) {
        for i in 0..self.held_seq_notes.len() {
            if let Some(held) = self.held_seq_notes[i].take() {
                self.push_note_off(
                    0,
                    held.pitch,
                    Some(held.clap_id),
                    held.channel,
                    Some(held.note_id),
                );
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
                self.push_note_off(
                    0,
                    held.pitch,
                    Some(held.clap_id),
                    held.channel,
                    Some(held.note_id),
                );
            }
        }
    }

    /// Queues an all-notes choke / MIDI all-notes-off event (allocation-free).
    pub fn queue_all_notes_off(&mut self) {
        if self.supports_clap_notes || self.supports_midi_notes {
            self.mirror_isolation_event(crate::plugin_isolation::EVENT_CHOKE, 0, 0, 0, 0.0, None);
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
        let Some(out_main) = self.out_map.main else {
            self.iso_events.clear();
            return false;
        };
        // No audio input port (instruments): feed silence and still
        // forward the block — returning `false` here silenced every
        // isolated instrument. The dedicated silence buffer is never
        // written, so both channels can borrow it.
        let in_main = self.in_map.main;
        let in_right = self.in_map.right;
        let out_right = self.out_map.right;
        let sc_port = self.in_map.sidechain;
        let events = self.iso_events.as_slice();
        let param_output = {
            let (in_l, in_r): (&[f32], &[f32]) = match in_main {
                Some(main) => {
                    let left = &self.in_bufs[main][0][..frames];
                    let right = match in_right {
                        // Stereo split across two mono ports.
                        Some(port) => &self.in_bufs[port][0][..frames],
                        // One stereo port: channel 1 is the right side
                        // (feeding L into both would collapse the image).
                        // A mono port falls back to channel 0 for both.
                        None if self.in_bufs[main].len() > 1 => &self.in_bufs[main][1][..frames],
                        None => left,
                    };
                    (left, right)
                }
                None => {
                    let silence = &self.iso_silence[..frames];
                    (silence, silence)
                }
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
                // Reuse the normal failure reporting, dry effect fallback,
                // silent instrument fallback and latency removal.
                self.start_failed = true;
                self.iso_events.clear();
                return false;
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
                // Stereo split across two mono ports.
                Some(port) => {
                    self.out_bufs[port][0][..frames].copy_from_slice(&self.iso_scratch_r[..frames]);
                }
                // One stereo port: channel 1 takes the right side. (The
                // old code wrote it into channel 0, overwriting the left
                // and leaving the right silent.) A mono port keeps only
                // the left result; the caller duplicates it to both sides.
                None => {
                    if self.out_bufs[out_main].len() > 1 {
                        self.out_bufs[out_main][1][..frames]
                            .copy_from_slice(&self.iso_scratch_r[..frames]);
                    }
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
        // Same lifecycle sync as bypass toggling: pending mirrored events
        // belong to the pre-reset world, and the child must reset too or
        // its held notes/stale events survive ours.
        self.iso_events.clear();
        self.mirror_isolation_event(crate::plugin_isolation::EVENT_RESET, 0, 0, 0, 0.0, None);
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
            if let Some(backend) = &mut self.isolated {
                // Forward edits while bypassed, without running the shadow
                // processor or playing the child's delayed output.
                let silence = &self.iso_silence[..frames];
                backend.process_sc(
                    silence,
                    silence,
                    None,
                    &mut self.iso_scratch_l[..frames],
                    &mut self.iso_scratch_r[..frames],
                    self.iso_events.as_slice(),
                );
                self.iso_events.clear();
                self.acknowledge_params();
                self.input_events.clear();
            } else {
                self.flush_bypassed();
            }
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
            // Latch both failure modes into `start_failed` (reported by
            // `processing_failed`): a refused `start_processing` *and* a
            // `process` that returns Err. Without the latter a plug-in
            // erroring mid-render silently passed audio through (or
            // silence) and offline export happily wrote the result.
            let mut started = None;
            if !self.start_failed {
                match self.processor.ensure_processing_started() {
                    Ok(processor) => started = Some(processor),
                    Err(_) => self.start_failed = true,
                }
            }
            let processed = match started {
                Some(processor) => Some(processor.process(
                    &input_audio,
                    &mut output_audio,
                    &input_events,
                    &mut output_events,
                    Some(self.steady_time),
                    transport,
                )),
                None => None,
            };
            match processed {
                Some(Ok(_)) => true,
                Some(Err(_)) => {
                    self.start_failed = true;
                    false
                }
                None => false,
            }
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

pub(crate) fn transport_event(ctx: AudioRenderContext<'_>, meter: &SignatureMap) -> TransportEvent {
    let tick = ctx
        .tempo_map
        .sample_to_tick_floor(ctx.start_sample, ctx.sample_rate);
    let signature = meter.at(tick);
    let numerator = signature.numerator.max(1);
    let denominator = signature.denominator.max(1);
    let sample_rate = f64::from(ctx.sample_rate.max(1));
    let time_at = |samples: u64| samples as f64 / sample_rate;
    let ppq = f64::from(PPQ);
    let beat = ctx
        .tempo_map
        .sample_to_tick_f64(ctx.start_sample, ctx.sample_rate)
        / ppq;
    let bar_number = meter.bar_index(tick);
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
        bar_start: BeatTime::from_float(meter.bar_tick(bar_number) as f64 / ppq),
        bar_number: bar_number.min(i32::MAX as u64) as i32,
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

    /// First active (non-bypassed) node reporting a processing failure,
    /// as `(role, plugin_id)`. Bypassed nodes are excluded: their
    /// failure cannot affect the audible/rendered result.
    fn first_failed_plugin(&self) -> Option<(ClapPluginRole, &str)> {
        if let Some(node) = &self.instrument
            && !node.is_bypassed()
            && node.processing_failed()
        {
            return Some((ClapPluginRole::Instrument, node.plugin_id()));
        }
        for (index, node) in self.effects.iter().enumerate() {
            if let Some(node) = node
                && !node.is_bypassed()
                && node.processing_failed()
            {
                return Some((ClapPluginRole::Effect(index as u8), node.plugin_id()));
            }
        }
        None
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

    /// Whether the node currently mounted at `(track_id, role)` runs out-of-process.
    pub(crate) fn is_node_isolated(&self, track_id: u64, role: ClapPluginRole) -> bool {
        self.find_slot(track_id)
            .and_then(|slot| slot.node(role))
            .and_then(Option::as_ref)
            .is_some_and(|node| node.is_isolated())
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

    /// First active (non-bypassed) plug-in reporting a processing
    /// failure, as `(track_id, plugin_id)` — used by offline export to
    /// fail the render instead of writing passthrough/silence audio
    /// produced by a dead plug-in. Master inserts report
    /// [`daw_core::MASTER_BUS_ID`].
    pub(crate) fn first_failed_plugin(&self) -> Option<(u64, String)> {
        for slot in &self.slots {
            if slot.track_id != 0
                && let Some((_, plugin_id)) = slot.first_failed_plugin()
            {
                return Some((slot.track_id, plugin_id.to_owned()));
            }
        }
        self.master_slot
            .first_failed_plugin()
            .map(|(_, plugin_id)| (daw_core::MASTER_BUS_ID, plugin_id.to_owned()))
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
                    u32::from(bytes[1]),
                    u32::from(bytes[2]),
                    0.0,
                    None,
                ),
                0x80 | 0x90 => inst.mirror_isolation_event(
                    crate::plugin_isolation::EVENT_NOTE_OFF,
                    0,
                    u32::from(bytes[1]),
                    0,
                    0.0,
                    None,
                ),
                0xB0 => inst.mirror_isolation_event(
                    crate::plugin_isolation::EVENT_CC,
                    0,
                    u32::from(bytes[1]),
                    u32::from(bytes[2]),
                    0.0,
                    None,
                ),
                0xE0 => inst.mirror_isolation_event(
                    crate::plugin_isolation::EVENT_PITCH_BEND,
                    0,
                    (((i32::from(bytes[2]) << 7) | i32::from(bytes[1])) - 8192) as u32,
                    0,
                    0.0,
                    None,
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

    #[test]
    fn timer_registration_is_per_instance_and_removal_is_exact() {
        let shared = OverDawSharedHandler::default();
        let handler = OverDawMainThreadHandler::new(&shared);
        let other = OverDawMainThreadHandler::new(&shared);
        let first = handler.register_timer(16).unwrap();
        let second = handler.register_timer(32).unwrap();
        assert_ne!(first, second);
        assert!(other.unregister_timer(first).is_err());
        handler.unregister_timer(first).unwrap();
        assert!(handler.unregister_timer(first).is_err());
        assert_eq!(handler.timers.borrow()[0].0, second);
        handler.unregister_timer(second).unwrap();
        assert!(handler.timers.borrow().is_empty());
    }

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

    /// Effect whose `process` always returns Err (after starting fine):
    /// proves the host latches mid-render process failures instead of
    /// silently passing audio through.
    struct TestFailingEffectPlugin;
    struct TestFailingEffectMainThread;
    struct TestFailingEffectProcessor;

    impl Plugin for TestFailingEffectPlugin {
        type AudioProcessor<'a> = TestFailingEffectProcessor;
        type Shared<'a> = ();
        type MainThread<'a> = TestFailingEffectMainThread;

        fn declare_extensions(
            builder: &mut PluginExtensions<Self>,
            _shared: Option<&Self::Shared<'_>>,
        ) {
            let _ = builder;
        }
    }

    impl PluginMainThread<'_, ()> for TestFailingEffectMainThread {}

    impl DefaultPluginFactory for TestFailingEffectPlugin {
        fn get_descriptor() -> PluginDescriptor {
            use clack_plugin::plugin::features::{AUDIO_EFFECT, STEREO};
            PluginDescriptor::new("org.overdaw.test.failing", "Test Failing FX")
                .with_features([AUDIO_EFFECT, STEREO])
        }

        fn new_shared(_host: HostSharedHandle<'_>) -> Result<Self::Shared<'_>, PluginError> {
            Ok(())
        }

        fn new_main_thread<'a>(
            _host: HostMainThreadHandle<'a>,
            _shared: &'a Self::Shared<'a>,
        ) -> Result<Self::MainThread<'a>, PluginError> {
            Ok(TestFailingEffectMainThread)
        }
    }

    impl<'a> ClapPluginAudioProcessor<'a, (), TestFailingEffectMainThread>
        for TestFailingEffectProcessor
    {
        fn activate(
            _host: HostAudioProcessorHandle<'a>,
            _main_thread: &TestFailingEffectMainThread,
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
            Err(PluginError::Message("simulated process failure"))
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
    fn process_error_is_latched_as_processing_failed() {
        let entry = load_failing_entry();
        let (mut loaded, mut node) = LoadedClapPlugin::load_from_entry(
            &entry,
            "/virtual/failing.clap",
            "org.overdaw.test.failing",
            "Test Failing FX",
            ClapPluginRole::Effect(0),
            48_000,
            256,
            None,
        )
        .unwrap();
        assert!(!node.processing_failed());
        let mut out_l = [0.0_f32; 32];
        let mut out_r = [0.0_f32; 32];
        node.process_block(&[0.25; 32], &[0.25; 32], &mut out_l, &mut out_r, 32, None);
        assert!(
            node.processing_failed(),
            "a process() Err must latch like a start_processing failure"
        );
        // Effects pass audio through on failure (status_ok == false).
        assert_eq!(out_l, [0.25; 32]);
        loaded.deactivate_node(node);

        // A bypassed failing plug-in never processes, so it never latches
        // (and offline export must not fail on it).
        let entry = load_failing_entry();
        let (mut loaded, mut node) = LoadedClapPlugin::load_from_entry(
            &entry,
            "/virtual/failing.clap",
            "org.overdaw.test.failing",
            "Test Failing FX",
            ClapPluginRole::Effect(0),
            48_000,
            256,
            None,
        )
        .unwrap();
        node.set_bypassed(true);
        node.process_block(&[0.25; 32], &[0.25; 32], &mut out_l, &mut out_r, 32, None);
        assert!(
            !node.processing_failed(),
            "bypassed plug-ins do not process"
        );
        loaded.deactivate_node(node);
    }

    /// Paces an isolated-node test: waits until the child host has
    /// completed `quanta` submitted 256-frame quanta. Without this, a
    /// tight feeding loop outruns the host thread and the transport
    /// misses every playback deadline (all-silence), failing even a
    /// correct implementation — the in-process transport tests pace
    /// the same way (`wait_for_host` in `plugin_isolation`).
    fn wait_for_iso_quanta(iso: &ClapAudioNode, quanta: u64) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let backend = iso.isolated.as_ref().expect("isolated backend");
        while backend.host_blocks() < quanta {
            assert!(
                std::time::Instant::now() < deadline,
                "child host did not complete quantum {quanta} (crashed={})",
                backend.crashed()
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    #[test]
    fn isolated_edits_reopen_in_native_and_child_instances_after_exit() {
        let path = Path::new(BUILTIN_BUNDLE_PATH);
        let id = "org.overdaw.compressor";
        let role = ClapPluginRole::Effect(0);
        let mount = |state: &[u8], isolated: bool| {
            let (loaded, mut node) =
                LoadedClapPlugin::load_from_path(path, id, "", role, 48_000, 256, Some(state))
                    .unwrap();
            if isolated {
                node.isolate(path, 48_000, Some(state.to_vec())).unwrap();
            }
            (loaded, node)
        };
        let preset = &factory_presets(id)[0].state_blob;
        let (mut loaded, mut node) = mount(preset, true);
        assert!(!loaded.has_editor());
        assert!(loaded.open_editor("Isolated").is_err());
        let before = loaded.save_state().unwrap();
        let param = loaded.list_params()[0].clone();
        let value = if param.value == param.min_value {
            param.max_value
        } else {
            param.min_value
        };
        node.queue_param_value(param.id, value);
        let mut left = [0.0; 256];
        let mut right = [0.0; 256];
        node.process_block(&[0.2; 128], &[0.3; 128], &mut left, &mut right, 128, None);
        // A half-filled quantum has not reached the child yet.
        assert!(loaded.save_state_if_dirty().is_none());
        assert!(loaded.save_state_clearing_dirty().is_err());
        node.process_block(&[0.2; 128], &[0.3; 128], &mut left, &mut right, 128, None);
        wait_for_iso_quanta(&node, 1);
        let saved = loaded.save_state_if_dirty().unwrap().unwrap();
        assert_ne!(before, saved);
        assert_eq!(loaded.list_params()[0].value, value);
        assert!(
            loaded.load_state(preset).is_err(),
            "must remount both halves"
        );

        // Persist the captured audio state through a real project copy and
        // reopen. Both instances must start from the same edited sound.
        let mut project = daw_core::Project::demo_4bar();
        let track = project.tracks[0].id;
        project.tracks[0]
            .clap_effects
            .push(daw_core::ClapPluginConfig {
                plugin_id: id.into(),
                bundle_path: BUILTIN_BUNDLE_PATH.into(),
                isolated: true,
                state_blob: saved.clone().into(),
                ..Default::default()
            });
        let copy = project.duplicate_track(track).unwrap();
        project.track_mut(copy).unwrap().clap_effects[0].isolated = false;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("isolated.overdaw.json");
        project.save_to_file(&file).unwrap();
        let reopened = daw_core::Project::load_from_file(&file).unwrap();
        let restore = |tid| {
            let cfg = &reopened.track(tid).unwrap().clap_effects[0];
            mount(&cfg.state_blob, cfg.isolated)
        };
        let (mut duplicate, mut native) = restore(copy);
        assert!(!native.is_isolated());
        assert_eq!(duplicate.list_params()[0].value, value);
        node.isolated.as_ref().unwrap().simulate_exit();
        assert!(loaded.save_state().is_err());
        assert!(loaded.child_exited());
        node.process_block(&[0.2; 256], &[0.3; 256], &mut left, &mut right, 256, None);
        let mut rack = ClapPluginRack::new(256);
        rack.swap_node(11, role, Some(node)).unwrap();
        rack.swap_node(22, role, Some(native)).unwrap();
        assert_eq!(rack.first_failed_plugin(), Some((11, id.to_owned())));
        assert_eq!(rack.failed_mask(11), 2);
        assert_eq!(rack.failed_mask(22), 0);
        let (mut recovered, mut replacement) = restore(track);
        assert!(replacement.is_isolated());
        assert_eq!(recovered.save_state().unwrap(), saved);
        loaded.deactivate_node(rack.swap_node(11, role, None).unwrap().unwrap());
        native = rack.swap_node(22, role, None).unwrap().unwrap();
        let mut expected = Vec::new();
        let mut actual = Vec::new();
        for block in 1..=8 {
            for (processor, output) in [
                (&mut native, &mut expected),
                (&mut replacement, &mut actual),
            ] {
                processor.process_block(
                    &[0.2; 256],
                    &[-0.3; 256],
                    &mut left,
                    &mut right,
                    256,
                    None,
                );
                output.extend_from_slice(&left);
                output.extend_from_slice(&right);
            }
            wait_for_iso_quanta(&replacement, block);
        }
        assert!(expected.iter().any(|sample| sample.abs() > 0.001));
        assert_eq!(&actual[1024..], &expected[..expected.len() - 1024]);
        // Bypassing must keep the dry signal and still deliver edits to
        // the child. The separate native instance keeps its own value.
        replacement.set_bypassed(true);
        replacement.queue_param_value(param.id, param.value);
        replacement.process_block(&[0.1; 256], &[-0.1; 256], &mut left, &mut right, 256, None);
        wait_for_iso_quanta(&replacement, 9);
        assert_eq!(left, [0.1; 256]);
        assert_eq!(right, [-0.1; 256]);
        assert_eq!(recovered.save_state().unwrap(), before);
        assert_eq!(duplicate.save_state().unwrap(), saved);
        duplicate.deactivate_node(native);
        recovered.deactivate_node(replacement);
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
        // Mandatory, not skippable: CI builds `overdaw-plugin-host`
        // before the test suite. A missing/unusable host binary must
        // fail loudly here instead of letting the isolation path rot
        // behind a silent skip (which is how the stereo bugs this test
        // catches shipped).
        iso.isolate(Path::new(BUILTIN_BUNDLE_PATH), 48_000, None)
            .expect(
                "isolation e2e requires the overdaw-plugin-host binary \
                     (cargo build -p daw-engine --bin overdaw-plugin-host)",
            );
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
        for blk in 0..blocks {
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
            // Every 4 blocks completes one submitted 256-frame quantum;
            // let the child finish it before its playback deadline.
            if blk % 4 == 3 {
                wait_for_iso_quanta(&iso, (blk / 4 + 1) as u64);
            }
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

        // Kill the actual child without setting the parent's crash flag.
        assert!(!iso.processing_failed());
        iso.isolated.as_ref().expect("backend").simulate_exit();
        let mut out_l = [0.5_f32; 64];
        let mut out_r = [0.5_f32; 64];
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while !iso.processing_failed() {
            assert!(
                std::time::Instant::now() < deadline,
                "child exit went undetected"
            );
            iso.process_block(&[0.25; 64], &[-0.25; 64], &mut out_l, &mut out_r, 64, None);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        // One more block after failure detection exercises the dry-passthrough fallback.
        iso.process_block(&[0.25; 64], &[-0.25; 64], &mut out_l, &mut out_r, 64, None);
        assert_eq!(out_l, [0.25; 64]);
        assert_eq!(out_r, [-0.25; 64]);
        assert_eq!(iso.latency(), 0);
        assert!(loaded_iso.child_exited());
        let mut loaded_iso = loaded_iso;
        assert!(loaded_iso.save_state().is_err());
        assert!(!direct.processing_failed());
        drop(iso);
        drop(direct);
        drop(loaded_iso);
        drop(loaded_direct);
    }

    #[test]
    fn isolated_instrument_produces_audio_and_matches_direct() {
        // Instruments have no audio input port: the isolated path used to
        // bail out (`in_map.main == None`) and stay silent. Feed silence,
        // trigger one sequenced note (its note ID must reach the child),
        // and require the same render as the direct node, delayed by the
        // 512-frame transport latency.
        use crate::MAX_BLOCK_FRAMES;
        use std::path::Path;

        let load = || {
            LoadedClapPlugin::load_from_path(
                Path::new(BUILTIN_BUNDLE_PATH),
                "org.overdaw.fm-keys",
                "",
                ClapPluginRole::Instrument,
                48_000,
                MAX_BLOCK_FRAMES,
                None,
            )
            .unwrap()
        };
        let (loaded_direct, mut direct) = load();
        let (loaded_iso, mut iso) = load();
        iso.isolate(Path::new(BUILTIN_BUNDLE_PATH), 48_000, None)
            .expect(
                "isolation e2e requires the overdaw-plugin-host binary \
                     (cargo build -p daw-engine --bin overdaw-plugin-host)",
            );

        direct.queue_note_on(0, 60, 100, Some(7));
        iso.queue_note_on(0, 60, 100, Some(7));
        let mut direct_out = Vec::new();
        let mut iso_out = Vec::new();
        for blk in 0..200 {
            let (mut dl, mut dr) = ([0.0_f32; 64], [0.0_f32; 64]);
            direct.process_block(&[0.0; 64], &[0.0; 64], &mut dl, &mut dr, 64, None);
            direct_out.extend_from_slice(&dl);
            direct_out.extend_from_slice(&dr);
            let (mut il, mut ir) = ([0.0_f32; 64], [0.0_f32; 64]);
            iso.process_block(&[0.0; 64], &[0.0; 64], &mut il, &mut ir, 64, None);
            iso_out.extend_from_slice(&il);
            iso_out.extend_from_slice(&ir);
            if blk % 4 == 3 {
                wait_for_iso_quanta(&iso, (blk / 4 + 1) as u64);
            }
        }
        assert!(
            direct_out.iter().any(|s| s.abs() > 1e-3),
            "direct instrument render must be audible (test premise)"
        );
        let delayed = 512 * 2;
        let mut max_diff = 0.0_f32;
        for i in delayed..direct_out.len().min(iso_out.len()) {
            max_diff = max_diff.max((iso_out[i] - direct_out[i - delayed]).abs());
        }
        assert!(
            max_diff < 1e-4,
            "isolated instrument diverges from direct by {max_diff}"
        );
        assert!(
            iso_out[delayed..].iter().any(|s| s.abs() > 1e-3),
            "isolated instrument must actually sound, not just match silence"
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

    static FAILING_ENTRY: EntryDescriptor =
        clack_entry!(SinglePluginEntry<TestFailingEffectPlugin>);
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

    pub(crate) fn load_failing_entry() -> PluginEntry {
        unsafe { PluginEntry::load_from_raw(&FAILING_ENTRY, c"/virtual/failing.clap") }.unwrap()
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
            &SignatureMap::new(
                daw_core::TimeSignature {
                    numerator: 3,
                    denominator: 4,
                },
                &[],
            ),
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
