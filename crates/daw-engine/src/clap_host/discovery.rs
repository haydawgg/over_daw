//! Finding, scanning and describing plug-in bundles (CLAP, plus VST3/AU through the bridge and
//! LV2 through the child host), built-ins, relinking and state packing helpers.

use super::*;

/// Returns standard OS-specific plug-in search directories (plus `CLAP_PATH` overrides).
/// With LV2 support this includes the LV2 directories (see [`default_lv2_search_paths`]).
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

    #[cfg(lv2_host)]
    for path in default_lv2_search_paths() {
        push_unique(path);
    }

    #[cfg(target_os = "linux")]
    for path in default_vst3_search_paths() {
        push_unique(path);
    }

    #[cfg(plugin_bridge)]
    {
        if let Some(extra) = std::env::var_os("VST3_PATH") {
            for path in std::env::split_paths(&extra) {
                push_unique(path);
            }
        }
        #[cfg(windows)]
        {
            let common = std::env::var_os("COMMONPROGRAMFILES")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(r"C:\Program Files\Common Files"));
            push_unique(common.join("VST3"));
            if let Some(local) = std::env::var_os("LOCALAPPDATA") {
                push_unique(PathBuf::from(local).join("Programs/Common/VST3"));
            }
        }
        #[cfg(target_os = "macos")]
        for base in
            std::iter::once(PathBuf::from("/")).chain(std::env::var_os("HOME").map(PathBuf::from))
        {
            push_unique(base.join("Library/Audio/Plug-Ins/VST3"));
            push_unique(base.join("Library/Audio/Plug-Ins/Components"));
        }
    }
    paths
}

/// These formats always run in a helper process, even in imported projects:
/// VST3 and AU through the bridge, LV2 (and VST3 on Linux) through
/// `overdaw-plugin-host`.
pub fn requires_plugin_bridge(path: &Path) -> bool {
    is_lv2_bundle(path)
        || is_linux_vst3_bundle(path)
        || cfg!(plugin_bridge)
            && path.extension().is_some_and(|ext| {
                ext.eq_ignore_ascii_case("vst3")
                    || (cfg!(target_os = "macos") && ext.eq_ignore_ascii_case("component"))
            })
}

impl DiscoveredClapPlugin {
    /// Whether a new mount of this plug-in runs in a separate process.
    /// Third-party plug-ins do wherever the helper can also show their own
    /// editor: through the native bridge (Windows, macOS) or the X11 editor
    /// host in `overdaw-plugin-host` (Linux). LV2 always does.
    pub fn default_isolation(&self) -> bool {
        is_lv2_plugin_id(&self.id)
            || ((cfg!(plugin_bridge) || cfg!(target_os = "linux"))
                && !is_builtin_bundle(&self.path))
    }

    pub fn format_name(&self) -> &'static str {
        if is_lv2_plugin_id(&self.id) {
            return "LV2";
        }
        match self.path.extension().and_then(|e| e.to_str()) {
            Some(e) if e.eq_ignore_ascii_case("vst3") => "VST3",
            Some(e) if e.eq_ignore_ascii_case("component") => "AU",
            _ => "CLAP",
        }
    }
}

/// Scans [`default_clap_search_paths()`] for supported plug-in bundles and returns discovered descriptors.
#[must_use]
pub fn scan_clap_plugins() -> Vec<DiscoveredClapPlugin> {
    let paths = default_clap_search_paths();
    scan_clap_plugins_in(&paths)
}

/// Scans the provided `search_paths` directories for supported plug-in bundles.
#[must_use]
pub fn scan_clap_plugins_in(search_paths: &[PathBuf]) -> Vec<DiscoveredClapPlugin> {
    let bundle_paths = clap_bundle_paths(search_paths);
    scan_bundles(bundle_paths)
}

/// Like [`scan_clap_plugins_in`], but returns the first bridge scanner failure
/// (missing/crashed helper) instead of reporting an empty success.
pub fn scan_clap_plugins_in_checked(
    search_paths: &[PathBuf],
) -> Result<Vec<DiscoveredClapPlugin>, ClapHostError> {
    scan_bundles_checked(clap_bundle_paths(search_paths))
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
        // LV2 specification bundles share the plug-in folders.
        .filter(|p| !is_lv2_bundle(p) || lv2::lv2_bundle_has_plugins(p))
        .collect();
    bundles.sort();
    // Two links to one bundle are one plug-in.
    let mut seen = HashSet::new();
    bundles.retain(|p| seen.insert(p.canonicalize().unwrap_or_else(|_| p.clone())));
    bundles
}

/// Absolute form of `path` with `.` and `..` resolved by name, keeping symlinks as they are.
pub(super) fn lexically_normalized(path: &Path) -> Option<PathBuf> {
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
pub(super) fn is_inside_search_paths(path: &Path, roots: &[PathBuf]) -> bool {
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

pub(super) fn builtin_entry() -> Result<PluginEntry, ClapHostError> {
    PluginEntry::load_from_clack::<daw_plugins::OverDawEntry>(c"builtin:overdaw")
        .map_err(|err| ClapHostError::EntryLoad(err.to_string()))
}

/// Whether a saved `bundle_path` can load on this machine as-is: an
/// existing bundle inside a configured plug-in directory (or a built-in).
#[must_use]
pub fn bundle_path_loads_here(bundle_path: &str) -> bool {
    let path = Path::new(bundle_path);
    if is_builtin_bundle(path) {
        return true;
    }
    lexically_normalized(path).is_some_and(|path| {
        path.exists()
            && is_plugin_bundle(&path)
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

pub(super) fn scan_bundles(bundle_paths: Vec<PathBuf>) -> Vec<DiscoveredClapPlugin> {
    scan_bundles_checked(bundle_paths).unwrap_or_default()
}

fn scan_bundles_checked(
    bundle_paths: Vec<PathBuf>,
) -> Result<Vec<DiscoveredClapPlugin>, ClapHostError> {
    let mut discovered = Vec::new();
    let mut seen_plugins = HashSet::new();
    // The first helper failure (missing, crashed or hung scanner).
    let mut helper_error: Option<ClapHostError> = None;

    for bundle_path in bundle_paths {
        if is_lv2_bundle(&bundle_path) {
            match crate::child_host::scan_lv2_bundle(&bundle_path) {
                Ok(plugins) => discovered.extend(plugins),
                Err(err) => {
                    helper_error.get_or_insert(ClapHostError::EntryLoad(err));
                }
            }
            continue;
        }
        if is_linux_vst3_bundle(&bundle_path) {
            match crate::child_host::scan_vst3_bundle(&bundle_path) {
                Ok(plugins) => discovered.extend(plugins),
                Err(err) => {
                    helper_error.get_or_insert(ClapHostError::EntryLoad(err));
                }
            }
            continue;
        }
        #[cfg(plugin_bridge)]
        if requires_plugin_bridge(&bundle_path) {
            match bridge::scan(&bundle_path) {
                Ok(plugins) => discovered.extend(plugins),
                Err(err) => {
                    helper_error.get_or_insert(err);
                }
            }
            continue;
        }
        // SAFETY: `PluginEntry::load` invokes external dynamic library entrypoints per CLAP spec.
        let Ok(entry) = (unsafe { PluginEntry::load(&bundle_path) }) else {
            continue;
        };
        describe_entry(&entry, &bundle_path, &mut seen_plugins, &mut discovered);
    }

    if let Some(err) = helper_error {
        return Err(err);
    }
    discovered.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(discovered)
}

pub(super) fn describe_entry(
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

            let has_sidechain = matches!(
                id.as_str(),
                daw_plugins::COMPRESSOR_ID
                    | daw_plugins::DYNAMIC_EQ_ID
                    | daw_plugins::LOOKAHEAD_EQ_ID
            );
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
pub(super) fn is_clap_bundle(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("clap"))
        && (cfg!(target_os = "macos") || !path.is_dir())
}

pub(super) fn is_plugin_bundle(path: &Path) -> bool {
    is_clap_bundle(path) || requires_plugin_bridge(path)
}

pub(super) fn collect_clap_bundles(
    dir: &Path,
    depth: usize,
    visited: &mut HashSet<PathBuf>,
    out: &mut Vec<PathBuf>,
) {
    if depth > MAX_SCAN_DEPTH || !dir.exists() {
        return;
    }
    if is_plugin_bundle(dir) {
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
        if is_plugin_bundle(&path) {
            if visited.insert(path.clone()) {
                out.push(path);
            }
        } else if path.is_dir() {
            collect_clap_bundles(&path, depth + 1, visited, out);
        }
    }
}
