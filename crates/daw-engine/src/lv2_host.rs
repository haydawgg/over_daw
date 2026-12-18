//! LV2 hosting through livi/lilv, inside `overdaw-plugin-host` only.
//!
//! The DAW never compiles a path that calls into this module: the child
//! host binary does, for `lv2:` plug-ins and for `--scan-lv2`. A crashing
//! or hanging plug-in therefore takes down only its child process. See
//! `docs/linux-plugins.md` for what phase 1 covers.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use livi::event::LV2AtomSequence;
use livi::{PortConnections, PortIndex, PortType};

use crate::child_host::{ChildDescriptor, ChildParam};
use crate::clap_host::{
    ClapPluginRole, LV2_ID_PREFIX, Lv2ScanRecord, decode_lv2_state, encode_lv2_state,
    lv2_midi_bytes,
};
use crate::plugin_isolation::{
    EVENT_BYPASS, EVENT_CHOKE, EVENT_PARAM, EVENT_PARAM_MOD, EVENT_RESET, IsolationEvent,
};

const LV2_CORE: &str = "http://lv2plug.in/ns/lv2core#";
const PORT_PROPS: &str = "http://lv2plug.in/ns/ext/port-props#";
const MIDI_EVENT: &str = "http://lv2plug.in/ns/ext/midi#MidiEvent";
const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
const DOAP_NAME: &str = "http://usefulinc.com/ns/doap#name";
/// Subject URI of the saved state (any stable URI works for lilv).
const STATE_SUBJECT: &str = "urn:overdaw:lv2-state";
/// Bytes per atom sequence buffer: room for hundreds of MIDI events.
const ATOM_CAPACITY: usize = 32 * 1024;

/// `file://` URI of a bundle directory, with the trailing slash lilv wants.
pub(crate) fn bundle_uri(bundle: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut uri = String::from("file://");
    for &byte in bundle.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            uri.push(byte as char);
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    if !uri.ends_with('/') {
        uri.push('/');
    }
    uri
}

fn uri_strings(nodes: livi::lilv::node::Nodes) -> Vec<String> {
    nodes
        .iter()
        .filter_map(|node| node.as_uri().map(str::to_owned))
        .collect()
}

/// Whether `plugin`'s atom input `port` accepts MIDI events.
fn takes_midi(plugin: &livi::Plugin, port: &livi::Port, midi: &livi::lilv::node::Node) -> bool {
    plugin
        .raw()
        .port_by_index(port.index.0)
        .is_some_and(|raw| raw.supports_event(midi))
}

/// Describes every plug-in in `bundle` without instantiating any.
pub(crate) fn scan_bundle(bundle: &Path) -> Vec<Lv2ScanRecord> {
    let world = livi::World::with_load_bundle(&bundle_uri(bundle));
    let raw_world = world.raw();
    let rdf_type = raw_world.new_uri(RDF_TYPE);
    let doap_name = raw_world.new_uri(DOAP_NAME);
    let midi = raw_world.new_uri(MIDI_EVENT);
    world
        .iter_plugins()
        .map(|plugin| {
            let raw = plugin.raw();
            let mut classes = uri_strings(raw.value(&rdf_type));
            if let Some(class) = raw
                .class()
                .uri()
                .and_then(|n| n.as_uri().map(str::to_owned))
                && !classes.contains(&class)
            {
                classes.push(class);
            }
            let author = raw
                .author_name()
                .and_then(|n| n.as_str().map(str::to_owned))
                .or_else(|| {
                    let project = raw.project()?;
                    let name = raw_world.get(Some(&project), Some(&doap_name), None)?;
                    name.as_str().map(str::to_owned)
                });
            let counts = plugin.port_counts();
            Lv2ScanRecord {
                uri: plugin.uri(),
                name: plugin.name(),
                author,
                classes,
                audio_inputs: counts.audio_inputs as u32,
                audio_outputs: counts.audio_outputs as u32,
                midi_input: plugin
                    .ports_with_type(PortType::AtomSequenceInput)
                    .any(|port| takes_midi(&plugin, &port, &midi)),
            }
        })
        .collect()
}

/// One input control port, exposed as a generic parameter (ID = port index).
struct Control {
    index: u32,
    min: f64,
    max: f64,
    base: f64,
    modulation: f64,
    stepped: bool,
    /// Descriptor fields, filled once at load.
    name: String,
    default: f64,
    labels: Vec<(f64, String)>,
}

impl Control {
    fn effective(&self) -> f32 {
        let value = (self.base + self.modulation).clamp(self.min, self.max);
        (if self.stepped { value.round() } else { value }) as f32
    }
}

/// One LV2 instance and its port buffers.
pub(crate) struct Lv2Instance {
    world: livi::World,
    features: Arc<livi::Features>,
    instance: livi::Instance,
    role: ClapPluginRole,
    midi_channel: u8,
    audio_in: Vec<Vec<f32>>,
    audio_out: Vec<Vec<f32>>,
    atom_in: Vec<LV2AtomSequence>,
    atom_out: Vec<LV2AtomSequence>,
    /// Index into `atom_in` of the port that takes MIDI.
    midi_port: Option<usize>,
    midi_urid: u32,
    cv_in: Vec<Vec<f32>>,
    cv_out: Vec<Vec<f32>>,
    controls: Vec<Control>,
    latency: u32,
    bypassed: bool,
    failed: bool,
    /// `lv2:<uri>` without the prefix, to look up the plug-in's editor.
    uri: String,
    sample_rate: u32,
    /// Every control port, input or output, for the editor.
    control_ports: Vec<(u32, bool)>,
    /// Shared with the editor once it has been offered to the main thread.
    ui: Option<Arc<crate::lv2_ui::UiShared>>,
    /// The editor changed a control since the last block.
    ui_edited: bool,
}

impl Lv2Instance {
    /// Loads `plugin_id` (`lv2:<uri>`) from `bundle`, restores `state` and
    /// runs one silent block to read the reported latency.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn load(
        bundle: &Path,
        plugin_id: &str,
        role: ClapPluginRole,
        sample_rate: u32,
        max_frames: usize,
        midi_channel: u8,
        state: Option<&[u8]>,
    ) -> Result<Self, String> {
        let uri = plugin_id
            .strip_prefix(LV2_ID_PREFIX)
            .ok_or_else(|| format!("{plugin_id} is not an LV2 plug-in ID"))?;
        let world = livi::World::with_load_bundle(&bundle_uri(bundle));
        let plugin = world.plugin_by_uri(uri).ok_or_else(|| {
            format!(
                "LV2 plug-in {uri} not found in {} (or it needs host features OverDAW lacks)",
                bundle.display()
            )
        })?;
        let max_frames = max_frames.clamp(1, crate::MAX_BLOCK_FRAMES);
        let features = world
            .try_build_features(livi::FeaturesBuilder {
                min_block_length: 1,
                max_block_length: crate::MAX_BLOCK_FRAMES,
            })
            .map_err(|err| format!("LV2 features: {err:?}"))?;
        // SAFETY: livi validated the plug-in's required features and port
        // types against what it supports. The rest of the contract (native
        // code obeying LV2) cannot be checked, which is why this runs only
        // in the isolated child process.
        let instance = unsafe { plugin.instantiate(Arc::clone(&features), f64::from(sample_rate)) }
            .map_err(|err| format!("could not instantiate {uri}: {err:?}"))?;

        let raw_world = world.raw();
        let midi = raw_world.new_uri(MIDI_EVENT);
        let property = |base: &str, name: &str| raw_world.new_uri(&format!("{base}{name}"));
        let (toggled, integer, enumeration, not_on_gui) = (
            property(LV2_CORE, "toggled"),
            property(LV2_CORE, "integer"),
            property(LV2_CORE, "enumeration"),
            property(PORT_PROPS, "notOnGUI"),
        );
        let mut controls = Vec::new();
        for port in plugin.ports_with_type(PortType::ControlInput) {
            let Some(raw) = plugin.raw().port_by_index(port.index.0) else {
                continue;
            };
            if raw.has_property(&not_on_gui) {
                continue;
            }
            let is_toggle = raw.has_property(&toggled);
            let stepped = is_toggle || raw.has_property(&integer) || raw.has_property(&enumeration);
            let (mut min, mut max) = (
                f64::from(port.min_value.unwrap_or(0.0)),
                f64::from(port.max_value.unwrap_or(1.0)),
            );
            if is_toggle {
                (min, max) = (0.0, 1.0);
            }
            if !(min.is_finite() && max.is_finite()) || min > max {
                continue;
            }
            let default = f64::from(port.default_value).clamp(min, max);
            let labels = raw
                .scale_points()
                .iter()
                .filter_map(|point| {
                    let value = point.value();
                    let value = value
                        .as_float()
                        .or_else(|| value.as_int().map(|v| v as f32))?;
                    Some((f64::from(value), point.label().as_str()?.to_owned()))
                })
                .collect();
            controls.push(Control {
                index: port.index.0 as u32,
                min,
                max,
                base: default,
                modulation: 0.0,
                stepped,
                name: port.name.clone(),
                default,
                labels,
            });
        }

        let counts = instance.port_counts();
        let midi_port = plugin
            .ports_with_type(PortType::AtomSequenceInput)
            .position(|port| takes_midi(&plugin, &port, &midi));
        let midi_urid = features.midi_urid();
        let block = |count: usize| vec![vec![0.0_f32; crate::MAX_BLOCK_FRAMES]; count];
        let sequences = |count: usize| {
            (0..count)
                .map(|_| LV2AtomSequence::new(&features, ATOM_CAPACITY))
                .collect()
        };
        let latency_port = plugin.raw().latency_port_index();
        let control_ports = plugin
            .ports()
            .filter_map(|port| match port.port_type {
                PortType::ControlInput => Some((port.index.0 as u32, true)),
                PortType::ControlOutput => Some((port.index.0 as u32, false)),
                _ => None,
            })
            .collect();
        let mut lv2 = Self {
            uri: uri.to_owned(),
            sample_rate,
            control_ports,
            ui: None,
            ui_edited: false,
            audio_in: block(counts.audio_inputs),
            audio_out: block(counts.audio_outputs),
            atom_in: sequences(counts.atom_sequence_inputs),
            atom_out: sequences(counts.atom_sequence_outputs),
            cv_in: block(counts.cv_inputs),
            cv_out: block(counts.cv_outputs),
            world,
            features,
            instance,
            role,
            midi_channel: midi_channel.min(15),
            midi_port,
            midi_urid,
            controls,
            latency: 0,
            bypassed: false,
            failed: false,
        };
        if let Some(blob) = state.filter(|blob| !blob.is_empty()) {
            lv2.load_state(blob)?;
        }
        lv2.apply_controls();
        if let Some(port) = latency_port {
            // The latency output is valid only after a run (as in jalv).
            let frames = max_frames.min(256);
            lv2.run(frames)
                .map_err(|err| format!("{uri} failed to run: {err}"))?;
            let latency = lv2.instance.control_output(PortIndex(port)).unwrap_or(0.0);
            lv2.latency = if latency.is_finite() {
                latency.max(0.0).round() as u32
            } else {
                0
            };
        }
        Ok(lv2)
    }

    pub(crate) fn latency(&self) -> u32 {
        self.latency
    }

    /// Hands the plug-in's editor, if it has one OverDAW can show, to the
    /// main thread. Returns whether there is one.
    pub(crate) fn attach_editor(&mut self, main: &crate::child_main::MainLink) -> bool {
        if !crate::child_editor::x11_available() {
            return false;
        }
        let Some(spec) = self.editor_spec() else {
            return false;
        };
        self.ui = Some(Arc::clone(&spec.shared));
        self.publish_controls();
        main.send(crate::child_main::MainRequest::AttachLv2Ui(Box::new(spec)))
    }

    /// The plug-in's first X11 editor whose required features the host
    /// provides.
    fn editor_spec(&self) -> Option<crate::lv2_ui::Lv2UiSpec> {
        use crate::lv2_ui::{Lv2UiSpec, UiShared, X11_UI, supported_ui_feature};
        use std::ffi::CString;
        let plugin = self.world.plugin_by_uri(&self.uri)?;
        let raw_world = self.world.raw();
        let x11 = raw_world.new_uri(X11_UI);
        let required = raw_world.new_uri(&format!("{LV2_CORE}requiredFeature"));
        let optional = raw_world.new_uri(&format!("{LV2_CORE}optionalFeature"));
        let fixed = [
            raw_world.new_uri("http://lv2plug.in/ns/extensions/ui#noUserResize"),
            raw_world.new_uri("http://lv2plug.in/ns/extensions/ui#fixedSize"),
        ];
        let file_path = |node: Option<livi::lilv::node::Node>| -> Option<PathBuf> {
            Some(PathBuf::from(node?.path()?.1))
        };
        let uis = plugin.raw().uis()?;
        for ui in uis.iter() {
            if !ui.is_a(&x11) {
                continue;
            }
            let ui_node = ui.uri();
            // A UI's own data may sit in a separate file (rdfs:seeAlso).
            let _ = raw_world.load_resource(&ui_node);
            let needs: Vec<String> = raw_world
                .find_nodes(Some(&ui_node), &required, None)
                .iter()
                .filter_map(|node| node.as_uri().map(str::to_owned))
                .collect();
            if needs.iter().any(|uri| !supported_ui_feature(uri)) {
                continue;
            }
            let instance_access = needs
                .iter()
                .any(|uri| uri == "http://lv2plug.in/ns/ext/instance-access");
            let resizable = !fixed.iter().any(|flag| {
                raw_world.ask(Some(&ui_node), Some(&required), Some(flag))
                    || raw_world.ask(Some(&ui_node), Some(&optional), Some(flag))
            });
            let (Some(binary), Some(bundle), Some(ui_uri)) = (
                file_path(ui.binary_uri()),
                file_path(ui.bundle_uri()),
                ui_node.as_uri().map(str::to_owned),
            ) else {
                continue;
            };
            let mut bundle_path = bundle.display().to_string();
            if !bundle_path.ends_with('/') {
                bundle_path.push('/');
            }
            let port_count = plugin.raw().ports_count();
            let mut is_control = vec![false; port_count];
            for &(index, _) in &self.control_ports {
                if let Some(slot) = is_control.get_mut(index as usize) {
                    *slot = true;
                }
            }
            let port_symbols = (0..port_count)
                .filter_map(|index| {
                    let port = plugin.raw().port_by_index(index)?;
                    let symbol = port.symbol()?.as_str()?.to_owned();
                    Some((CString::new(symbol).ok()?, index as u32))
                })
                .collect();
            let instance_handle =
                instance_access.then(|| self.instance.raw().instance().handle() as usize);
            return Some(Lv2UiSpec {
                plugin_uri: CString::new(self.uri.clone()).ok()?,
                ui_uri: CString::new(ui_uri).ok()?,
                bundle_path: CString::new(bundle_path).ok()?,
                binary,
                features: Arc::clone(&self.features),
                instance_handle,
                shared: Arc::new(UiShared::new(is_control)),
                port_symbols,
                sample_rate: self.sample_rate as f32,
                resizable,
            });
        }
        None
    }

    /// Whether the editor changed a control since the last block.
    pub(crate) fn take_ui_edits(&mut self) -> bool {
        std::mem::take(&mut self.ui_edited)
    }

    /// Applies control values the editor wrote. They become base values,
    /// like a move of the generic control.
    fn apply_ui_edits(&mut self) {
        let Some(ui) = &self.ui else {
            return;
        };
        // Never wait on the editor thread here.
        let edits = match ui.edits.try_lock() {
            Ok(mut edits) if !edits.is_empty() => std::mem::take(&mut *edits),
            _ => return,
        };
        for (port, value) in edits {
            if self.controls.iter().any(|control| control.index == port) {
                self.set_control(port, Some(f64::from(value)), None);
            } else if self.control_ports.contains(&(port, true)) {
                // An input the generic controls hide (notOnGUI).
                self.instance
                    .set_control_input(PortIndex(port as usize), value);
            } else {
                continue;
            }
            self.ui_edited = true;
        }
    }

    /// Publishes every control port's value for the editor.
    fn publish_controls(&self) {
        let Some(ui) = &self.ui else {
            return;
        };
        for &(index, input) in &self.control_ports {
            let value = if input {
                self.instance.control_input(PortIndex(index as usize))
            } else {
                self.instance.control_output(PortIndex(index as usize))
            };
            if let Some(value) = value.filter(|v| v.is_finite()) {
                ui.publish(index, value);
            }
        }
    }

    pub(crate) fn descriptor(&self) -> ChildDescriptor {
        ChildDescriptor {
            audio_inputs: self.audio_in.len().min(2) as u8,
            audio_outputs: self.audio_out.len().min(2) as u8,
            midi_input: self.midi_port.is_some(),
            params: self
                .controls
                .iter()
                .map(|control| ChildParam {
                    id: control.index,
                    name: control.name.clone(),
                    module: String::new(),
                    min: control.min,
                    max: control.max,
                    default: control.default,
                    value: control.base,
                    stepped: control.stepped,
                    labels: control.labels.clone(),
                })
                .collect(),
        }
    }

    fn apply_controls(&mut self) {
        for control in &self.controls {
            self.instance
                .set_control_input(PortIndex(control.index as usize), control.effective());
        }
    }

    fn set_control(&mut self, index: u32, base: Option<f64>, modulation: Option<f64>) {
        let Some(control) = self.controls.iter_mut().find(|c| c.index == index) else {
            return;
        };
        if let Some(base) = base.filter(|v| v.is_finite()) {
            control.base = base.clamp(control.min, control.max);
        }
        if let Some(modulation) = modulation.filter(|v| v.is_finite()) {
            control.modulation = modulation;
        }
        let value = control.effective();
        self.instance
            .set_control_input(PortIndex(index as usize), value);
    }

    /// Queues CC 123 (all notes off) and a sustain release on every channel.
    fn all_notes_off(&mut self) {
        let Some(port) = self.midi_port else {
            return;
        };
        let sequence = &mut self.atom_in[port];
        for channel in 0..16_u8 {
            for controller in [123_u8, 64] {
                let _ = sequence.push_midi_event::<3>(
                    0,
                    self.midi_urid,
                    &[0xB0 | channel, controller, 0],
                );
            }
        }
    }

    fn run(&mut self, frames: usize) -> Result<(), String> {
        for buffer in &mut self.audio_out {
            buffer[..frames].fill(0.0);
        }
        let ports = PortConnections {
            audio_inputs: self.audio_in.iter().map(|b| &b[..frames]),
            audio_outputs: self.audio_out.iter_mut().map(|b| &mut b[..frames]),
            atom_sequence_inputs: self.atom_in.iter(),
            atom_sequence_outputs: self.atom_out.iter_mut(),
            cv_inputs: self.cv_in.iter().map(|b| &b[..frames]),
            cv_outputs: self.cv_out.iter_mut().map(|b| &mut b[..frames]),
        };
        // SAFETY: every buffer is at least `frames` long and lives for the
        // call; atom buffers use this instance's URID map. See `load`.
        let result = unsafe { self.instance.run(frames, ports) };
        for sequence in &mut self.atom_in {
            sequence.clear();
        }
        result.map_err(|err| format!("{err:?}"))
    }

    /// Applies `events` and runs one block. Returns false when the plug-in
    /// could not run (the output is then silence or dry input).
    pub(crate) fn process(
        &mut self,
        in_l: &[f32],
        in_r: &[f32],
        out_l: &mut [f32],
        out_r: &mut [f32],
        frames: usize,
        events: &[IsolationEvent],
    ) -> bool {
        let frames = frames
            .min(in_l.len())
            .min(in_r.len())
            .min(out_l.len())
            .min(out_r.len())
            .min(crate::MAX_BLOCK_FRAMES);
        let mut last_offset = 0_i64;
        for event in events {
            match event.kind {
                EVENT_PARAM => self.set_control(event.a, Some(event.value), None),
                EVENT_PARAM_MOD => self.set_control(event.a, None, Some(event.value)),
                EVENT_BYPASS => {
                    self.bypassed = event.a != 0;
                    self.all_notes_off();
                }
                EVENT_RESET | EVENT_CHOKE => self.all_notes_off(),
                _ => {
                    if let (Some(port), Some((bytes, len))) =
                        (self.midi_port, lv2_midi_bytes(event, self.midi_channel))
                    {
                        // Atom sequences must be in time order.
                        let offset = i64::from(event.sample_offset)
                            .min(frames.saturating_sub(1) as i64)
                            .max(last_offset);
                        last_offset = offset;
                        let _ = self.atom_in[port].push_midi_event::<3>(
                            offset,
                            self.midi_urid,
                            &bytes[..len],
                        );
                    }
                }
            }
        }
        let passthrough = |out_l: &mut [f32], out_r: &mut [f32], role: ClapPluginRole| {
            if role.is_effect() {
                out_l[..frames].copy_from_slice(&in_l[..frames]);
                out_r[..frames].copy_from_slice(&in_r[..frames]);
            } else {
                out_l[..frames].fill(0.0);
                out_r[..frames].fill(0.0);
            }
        };
        if self.bypassed || self.failed || frames == 0 {
            for sequence in &mut self.atom_in {
                sequence.clear();
            }
            passthrough(out_l, out_r, self.role);
            return !self.failed;
        }
        match self.audio_in.as_mut_slice() {
            [] => {}
            [mono] => {
                for ((out, l), r) in mono[..frames].iter_mut().zip(in_l).zip(in_r) {
                    *out = 0.5 * (l + r);
                }
            }
            [left, right, rest @ ..] => {
                left[..frames].copy_from_slice(&in_l[..frames]);
                right[..frames].copy_from_slice(&in_r[..frames]);
                for extra in rest {
                    extra[..frames].fill(0.0);
                }
            }
        }
        self.apply_ui_edits();
        let ran = self.run(frames);
        self.publish_controls();
        if ran.is_err() {
            self.failed = true;
            passthrough(out_l, out_r, self.role);
            return false;
        }
        let clean = |sample: f32| if sample.is_finite() { sample } else { 0.0 };
        match self.audio_out.as_slice() {
            [] => {
                out_l[..frames].fill(0.0);
                out_r[..frames].fill(0.0);
            }
            [mono] => {
                for i in 0..frames {
                    out_l[i] = clean(mono[i]);
                    out_r[i] = out_l[i];
                }
            }
            [left, right, ..] => {
                for i in 0..frames {
                    out_l[i] = clean(left[i]);
                    out_r[i] = clean(right[i]);
                }
            }
        }
        true
    }

    /// The plug-in's state (LV2 State extension and port values), in the
    /// project blob format (see `clap_host::lv2`).
    pub(crate) fn save_state(&self) -> Option<Vec<u8>> {
        let state = self.instance.state().ok()?;
        let turtle = state.to_string(STATE_SUBJECT).ok()?;
        let values: Vec<(u32, f32)> = self
            .controls
            .iter()
            .map(|control| {
                let value = self
                    .instance
                    .control_input(PortIndex(control.index as usize))
                    .unwrap_or(control.base as f32);
                (control.index, value)
            })
            .collect();
        Some(encode_lv2_state(&values, &turtle))
    }

    /// Restores a blob from [`Self::save_state`] (or plain lilv Turtle).
    pub(crate) fn load_state(&mut self, blob: &[u8]) -> Result<(), String> {
        let turtle = match decode_lv2_state(blob) {
            Some((_, turtle)) => turtle.to_owned(),
            None => String::from_utf8(blob.to_vec())
                .map_err(|_| "LV2 state is neither OverDAW's format nor Turtle".to_owned())?,
        };
        let state = self
            .world
            .state_from_string(&self.features, &turtle)
            .map_err(|err| format!("could not read LV2 state: {err:?}"))?;
        self.instance
            .restore_state(&state)
            .map_err(|err| format!("could not restore LV2 state: {err:?}"))?;
        // Restored port values become the new base values.
        for control in &mut self.controls {
            if let Some(value) = self
                .instance
                .control_input(PortIndex(control.index as usize))
            {
                control.base = f64::from(value).clamp(control.min, control.max);
                control.modulation = 0.0;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundle_uris_are_escaped_file_uris_with_a_trailing_slash() {
        assert_eq!(
            bundle_uri(Path::new("/usr/lib/lv2/x42-eq.lv2")),
            "file:///usr/lib/lv2/x42-eq.lv2/"
        );
        assert_eq!(
            bundle_uri(Path::new("/home/me/My Plugins/a+b.lv2/")),
            "file:///home/me/My%20Plugins/a%2Bb.lv2/"
        );
        assert_eq!(
            bundle_uri(Path::new("/tmp/é.lv2")),
            "file:///tmp/%C3%A9.lv2/"
        );
    }
}
