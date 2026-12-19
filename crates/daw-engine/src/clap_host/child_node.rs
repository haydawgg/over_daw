//! Child-only nodes: plug-ins that run in `overdaw-plugin-host` with no
//! in-process instance at all (LV2, Linux VST3, and isolated offline Linux CLAP). The DAW side is built from the
//! descriptor the child sends at INIT, so the rack, automation, bypass,
//! crash and latency handling are the same as for isolated CLAP.

use super::*;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use crate::child_host::{ChildDescriptor, ChildInit, ChildMode, ChildState, spawn_child};

/// Live child-only nodes use the same transport quantum as isolated CLAP.
const LIVE_QUANTUM: usize = 256;
const SAVE_TIMEOUT: Duration = Duration::from_millis(250);

/// Main-thread half of a child-only plug-in: the child's control channel
/// and the parameter list it reported, refreshed from each saved state.
pub(super) struct ChildControl {
    state: ChildState,
    params: Vec<ClapParamInfo>,
    labels: HashMap<u32, Vec<(f64, String)>>,
    /// Render templates (LV2 units), by parameter.
    units: HashMap<u32, String>,
    /// The plug-in's own text (VST3) and the value it describes, from the
    /// descriptor or the newest save.
    texts: HashMap<u32, (f64, String)>,
    /// Set by the audio node when a parameter edit reached the child.
    dirty: Arc<AtomicBool>,
}

/// How a control shows `value`: its named value, the plug-in's own text
/// when that describes this value, the value in its unit, or a number.
fn format_value(
    labels: Option<&Vec<(f64, String)>>,
    unit: Option<&String>,
    text: Option<&(f64, String)>,
    stepped: bool,
    value: f64,
) -> String {
    let near = |at: f64| (at - value).abs() <= 1e-6 * at.abs().max(1.0);
    if let Some((_, label)) = labels.into_iter().flatten().find(|(at, _)| near(*at)) {
        return label.clone();
    }
    if let Some((_, text)) = text.filter(|(at, text)| near(*at) && !text.trim().is_empty()) {
        return text.trim().to_owned();
    }
    if let Some(text) = unit.and_then(|unit| super::param_text::render_unit(unit, value, stepped)) {
        return text;
    }
    if stepped {
        format!("{}", value.round() as i64)
    } else {
        format!("{value:.3}")
    }
}

impl ChildControl {
    pub(super) fn state(&self) -> &ChildState {
        &self.state
    }

    pub(super) fn crashed(&self) -> bool {
        self.state.crashed()
    }

    pub(super) fn pending(&self) -> bool {
        !self.state.crashed() && self.state.edit_pending()
    }

    pub(super) fn take_dirty(&self) -> bool {
        self.dirty.swap(false, Ordering::AcqRel)
    }

    pub(super) fn param_count(&self) -> u32 {
        self.params.len() as u32
    }

    pub(super) fn list_params(&self) -> Vec<ClapParamInfo> {
        self.params.clone()
    }

    pub(super) fn format(&self, param_id: u32, value: f64) -> Option<String> {
        let param = self.params.iter().find(|p| p.id == param_id)?;
        Some(self.display(param_id, param.is_stepped, value))
    }

    fn display(&self, id: u32, stepped: bool, value: f64) -> String {
        format_value(
            self.labels.get(&id),
            self.units.get(&id),
            self.texts.get(&id),
            stepped,
            value,
        )
    }

    pub(super) fn save(&mut self, plugin_id: &str) -> Result<Vec<u8>, ClapHostError> {
        let blob = self.state.save(SAVE_TIMEOUT).ok_or_else(|| {
            ClapHostError::State(if self.state.crashed() {
                "isolated plug-in exited or stopped responding. Reload the last captured state"
                    .to_owned()
            } else {
                "isolated state unavailable or pending. Retry after processing".to_owned()
            })
        })?;
        // Refresh the generic controls from the authoritative child. A
        // VST3 reply wraps the project state with the values; the project
        // keeps only the state, as the bridge saves it elsewhere.
        let (values, blob): (Vec<(u32, f64, String)>, Vec<u8>) = if is_vst3_plugin_id(plugin_id)
            && let Some((values, state)) = decode_vst3_state(&blob)
        {
            (values, state.to_vec())
        } else if is_lv2_plugin_id(plugin_id)
            && let Some((values, _)) = decode_lv2_state(&blob)
        {
            let values = values
                .into_iter()
                .map(|(id, value)| (id, f64::from(value), String::new()))
                .collect();
            (values, blob)
        } else {
            // CLAP state is opaque, even if its prefix resembles another format.
            (Vec::new(), blob)
        };
        for (id, value, text) in values {
            let Some(index) = self.params.iter().position(|p| p.id == id) else {
                continue;
            };
            let param = &self.params[index];
            let value = value.clamp(param.min_value, param.max_value);
            if text.trim().is_empty() {
                self.texts.remove(&id);
            } else {
                self.texts.insert(id, (value, text));
            }
            let display = self.display(id, param.is_stepped, value);
            let param = &mut self.params[index];
            param.value = value;
            param.display = display;
        }
        Ok(blob)
    }
}

/// Loads an LV2 plug-in in its own `overdaw-plugin-host`. `live` picks the
/// ring transport (audio thread) over blocking round trips (offline).
#[allow(clippy::too_many_arguments)]
pub(super) fn load_lv2(
    path: &Path,
    plugin_id: &str,
    plugin_name: &str,
    role: ClapPluginRole,
    sample_rate: u32,
    max_frames: usize,
    state: Option<&[u8]>,
    live: bool,
) -> Result<(LoadedClapPlugin, Box<ClapAudioNode>), ClapHostError> {
    if !cfg!(lv2_host) {
        return Err(ClapHostError::InvalidInput(
            "This build of OverDAW cannot host LV2 plug-ins".into(),
        ));
    }
    let bundle = lexically_normalized(path)
        .filter(|bundle| {
            is_lv2_bundle(bundle) && is_inside_search_paths(bundle, &default_clap_search_paths())
        })
        .ok_or_else(|| {
            ClapHostError::InvalidInput(
                "Install this plug-in in a configured LV2 folder (LV2_PATH, ~/.lv2 or /usr/lib/lv2)"
                    .into(),
            )
        })?;
    spawn_child_node(
        &bundle.display().to_string(),
        plugin_id,
        plugin_name,
        role,
        sample_rate,
        max_frames,
        state,
        live,
    )
}

/// Loads a VST3 plug-in in its own `overdaw-plugin-host` (Linux; the
/// bridge hosts VST3 on Windows and macOS).
#[cfg(target_os = "linux")]
#[allow(clippy::too_many_arguments)]
pub(super) fn load_vst3(
    path: &Path,
    plugin_id: &str,
    plugin_name: &str,
    role: ClapPluginRole,
    sample_rate: u32,
    max_frames: usize,
    state: Option<&[u8]>,
    live: bool,
) -> Result<(LoadedClapPlugin, Box<ClapAudioNode>), ClapHostError> {
    let bundle = lexically_normalized(path)
        .filter(|bundle| {
            is_linux_vst3_bundle(bundle)
                && is_inside_search_paths(bundle, &default_clap_search_paths())
        })
        .ok_or_else(|| {
            ClapHostError::InvalidInput(
                "Install this plug-in in a configured VST3 folder (VST3_PATH, ~/.vst3 or /usr/lib/vst3)"
                    .into(),
            )
        })?;
    spawn_child_node(
        &bundle.display().to_string(),
        plugin_id,
        plugin_name,
        role,
        sample_rate,
        max_frames,
        state,
        live,
    )
}

/// Starts `plugin_id` in a child process and builds a node with no
/// in-process instance from what the child reports.
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_child_node(
    bundle_path: &str,
    plugin_id: &str,
    plugin_name: &str,
    role: ClapPluginRole,
    sample_rate: u32,
    max_frames: usize,
    state: Option<&[u8]>,
    live: bool,
) -> Result<(LoadedClapPlugin, Box<ClapAudioNode>), ClapHostError> {
    let plugin_id = plugin_id.trim();
    if plugin_id.is_empty() {
        return Err(ClapHostError::InvalidInput(
            "plugin_id must not be empty".to_owned(),
        ));
    }
    let max_frames = max_frames.clamp(1, crate::MAX_BLOCK_FRAMES);
    let init = ChildInit {
        bundle_path: bundle_path.to_owned(),
        plugin_id: plugin_id.to_owned(),
        plugin_name: plugin_name.to_owned(),
        role,
        sample_rate,
        max_frames: max_frames as u32,
        midi_channel: 0,
        state: state.filter(|blob| !blob.is_empty()).map(<[u8]>::to_vec),
    };
    let mode = if live {
        ChildMode::Live {
            quantum: LIVE_QUANTUM,
        }
    } else {
        ChildMode::Offline
    };
    let child = spawn_child(&init, mode).map_err(ClapHostError::ActivationFailed)?;
    let ChildDescriptor {
        audio_inputs,
        audio_outputs,
        midi_input,
        sidechain_inputs,
        params,
    } = child.descriptor;
    // Dropping the backend on any error below kills the child.
    if role.is_effect() && audio_inputs == 0 {
        return Err(ClapHostError::InvalidInput(
            "Effect has no audio input".into(),
        ));
    }
    if audio_outputs == 0 {
        return Err(ClapHostError::InvalidInput(
            "Plug-in has no audio output".into(),
        ));
    }
    if child.plugin_latency as usize > MAX_PLUGIN_LATENCY {
        return Err(ClapHostError::LatencyTooHigh(child.plugin_latency));
    }

    let mut labels = HashMap::new();
    let mut units = HashMap::new();
    let mut texts = HashMap::new();
    let mut infos: Vec<ClapParamInfo> = Vec::with_capacity(params.len());
    for param in params {
        let valid = param.min.is_finite() && param.max.is_finite() && param.min <= param.max;
        if !valid || infos.iter().any(|info| info.id == param.id) {
            continue;
        }
        let clamp = |value: f64| {
            if value.is_finite() {
                value.clamp(param.min, param.max)
            } else {
                param.min
            }
        };
        let default_value = clamp(param.default);
        let value = clamp(param.value);
        let label_list = (!param.labels.is_empty()).then_some(param.labels);
        let unit = (!param.unit.trim().is_empty()).then_some(param.unit);
        let text = (!param.text.trim().is_empty()).then_some((value, param.text));
        infos.push(ClapParamInfo {
            id: param.id,
            display: format_value(
                label_list.as_ref(),
                unit.as_ref(),
                text.as_ref(),
                param.stepped,
                value,
            ),
            name: param.name,
            module: param.module,
            min_value: param.min,
            max_value: param.max,
            default_value,
            value,
            is_stepped: param.stepped,
            is_readonly: false,
        });
        if let Some(list) = label_list {
            labels.insert(param.id, list);
        }
        if let Some(unit) = unit {
            units.insert(param.id, unit);
        }
        if let Some(text) = text {
            texts.insert(param.id, text);
        }
    }
    let mut specs: Vec<_> = infos
        .iter()
        .map(|p| {
            (
                p.id,
                p.min_value,
                p.max_value,
                p.default_value,
                p.is_stepped,
            )
        })
        .collect();
    specs.sort_by_key(|spec| spec.0);

    // The DAW side always speaks stereo. The child mixes to and from the
    // plug-in's own channel count, sidechain included.
    let has_sidechain = role.is_effect() && sidechain_inputs > 0;
    let inputs: &[(usize, bool)] = match (role.is_effect(), has_sidechain) {
        (true, true) => &[(2, true), (2, false)],
        (true, false) => &[(2, true)],
        (false, _) => &[],
    };
    let name = Some(plugin_name.trim())
        .filter(|name| !name.is_empty())
        .unwrap_or(plugin_id)
        .to_owned();
    let dirty = Arc::new(AtomicBool::new(false));
    let mut node = Box::new(ClapAudioNode::new_processor(
        AudioInstance::Child(Arc::clone(&dirty)),
        role,
        plugin_id.to_owned(),
        name.clone(),
        max_frames,
        child.plugin_latency,
        child.tail.min(CLAP_INFINITE_TAIL),
        specs,
        None,
        false,
        midi_input,
        inputs,
        &[(2, true)],
    ));
    let state = child.backend.state.clone();
    node.isolated = Some(child.backend);
    let loaded = LoadedClapPlugin {
        meter: node.meter.clone(),
        instance_id: node.instance_id(),
        bundle_path: bundle_path.to_owned(),
        plugin_id: plugin_id.to_owned(),
        plugin_name: name,
        role,
        instance: MainInstance::Child(Box::new(ChildControl {
            state,
            params: infos,
            labels,
            units,
            texts,
            dirty,
        })),
        has_sidechain,
        gui_open: false,
        dirty: false,
        tail_frames: node.tail_frames(),
    };
    Ok((loaded, node))
}
