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
    ClapPluginRole, LV2_ID_PREFIX, LV2_UNITS, Lv2ScanRecord, decode_lv2_state, encode_lv2_state,
    lv2_midi_bytes, lv2_predefined_unit, template_from_symbol,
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
/// Bytes per atom sequence buffer: room for hundreds of MIDI events. A
/// port that declares `rsz:minimumSize` gets at least that.
const ATOM_CAPACITY: usize = 32 * 1024;
/// The most bytes given to one atom port, whatever it asks for.
const MAX_ATOM_CAPACITY: usize = 64 * 1024 * 1024;
const MINIMUM_SIZE: &str = "http://lv2plug.in/ns/ext/resize-port#minimumSize";
/// `LV2_Atom_Event` header: a frame time and an `LV2_Atom`.
const ATOM_EVENT_HEADER: usize = 16;
/// `LV2_Atom_Sequence` header: an `LV2_Atom` and the sequence body header.
const SEQUENCE_HEADER: usize = 16;

/// Appends one event to `sequence` from a body that may arrive in two
/// pieces. Returns false, leaving the sequence as it was, when it is full.
fn append_atom_event(
    sequence: &mut LV2AtomSequence,
    time: i64,
    atom_type: u32,
    body: [&[u8]; 2],
) -> bool {
    let size = body[0].len() + body[1].len();
    let Ok(size_u32) = u32::try_from(size) else {
        return false;
    };
    let padded = (ATOM_EVENT_HEADER + size).next_multiple_of(8);
    // `size()` counts the sequence's own atom header; the buffer is that
    // header, the sequence body header and `capacity()` bytes.
    let end = sequence.size();
    if end + padded > sequence.capacity() + SEQUENCE_HEADER {
        return false;
    }
    let base = sequence.as_mut_ptr().cast::<u8>();
    let mut event = [0_u8; ATOM_EVENT_HEADER];
    event[..8].copy_from_slice(&time.to_ne_bytes());
    event[8..12].copy_from_slice(&size_u32.to_ne_bytes());
    event[12..].copy_from_slice(&atom_type.to_ne_bytes());
    // SAFETY: the check above keeps every write inside the sequence's
    // buffer, past its last event; then the sequence's size grows to cover
    // the new event, padded to 8 bytes as LV2 requires.
    unsafe {
        let at = base.add(end);
        std::ptr::copy_nonoverlapping(event.as_ptr(), at, ATOM_EVENT_HEADER);
        let at = at.add(ATOM_EVENT_HEADER);
        std::ptr::copy_nonoverlapping(body[0].as_ptr(), at, body[0].len());
        std::ptr::copy_nonoverlapping(body[1].as_ptr(), at.add(body[0].len()), body[1].len());
        let header = &mut (*sequence.as_mut_ptr()).atom;
        header.size += padded as u32;
    }
    true
}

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

/// The render template of `port`'s `units:unit`: a unit the units
/// extension defines, or the plug-in's own with its `units:render` or
/// `units:symbol`. Empty when the port names no unit.
fn unit_template(world: &livi::lilv::World, port: &livi::lilv::port::Port) -> String {
    let unit_predicate = world.new_uri(&format!("{LV2_UNITS}unit"));
    let Some(unit) = port.get(&unit_predicate) else {
        return String::new();
    };
    if let Some(template) = unit.as_uri().and_then(lv2_predefined_unit) {
        return template.to_owned();
    }
    let text = |name: &str| {
        let predicate = world.new_uri(&format!("{LV2_UNITS}{name}"));
        world
            .get(Some(&unit), Some(&predicate), None)
            .and_then(|node| node.as_str().map(str::to_owned))
            .filter(|text| !text.trim().is_empty())
    };
    text("render")
        .or_else(|| text("symbol").map(|symbol| template_from_symbol(&symbol)))
        .unwrap_or_default()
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
    /// `units:render` template, or empty.
    unit: String,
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
    /// Indices into `audio_in`: the main inputs, then the `lv2:isSideChain`
    /// inputs that the DAW's sidechain feeds.
    main_in: Vec<usize>,
    side_in: Vec<usize>,
    audio_out: Vec<Vec<f32>>,
    atom_in: Vec<LV2AtomSequence>,
    atom_out: Vec<LV2AtomSequence>,
    /// Index into `atom_in` of the port that takes MIDI.
    midi_port: Option<usize>,
    /// The port index of each `atom_in` and `atom_out` buffer.
    atom_in_ports: Vec<u32>,
    atom_out_ports: Vec<u32>,
    /// The DSP's ends of the editor's atom rings, once one is attached.
    ui_atoms: Option<crate::lv2_ui::DspAtoms>,
    midi_urid: u32,
    cv_in: Vec<Vec<f32>>,
    cv_out: Vec<Vec<f32>>,
    controls: Vec<Control>,
    /// The `lv2:latency` output port, read after every run.
    latency_port: Option<usize>,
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

/// Writes a stereo source into the audio input buffers at `ports`: a lone
/// mono port hears both sides, a third port and beyond hear silence, and no
/// source means silence everywhere.
fn feed_inputs(
    buffers: &mut [Vec<f32>],
    ports: &[usize],
    source: Option<(&[f32], &[f32])>,
    frames: usize,
) {
    let Some((left, right)) = source else {
        for &port in ports {
            buffers[port][..frames].fill(0.0);
        }
        return;
    };
    match ports {
        [] => {}
        &[mono] => {
            let buffer = &mut buffers[mono][..frames];
            for ((out, l), r) in buffer.iter_mut().zip(left).zip(right) {
                *out = 0.5 * (l + r);
            }
        }
        &[l, r, ref rest @ ..] => {
            buffers[l][..frames].copy_from_slice(&left[..frames]);
            buffers[r][..frames].copy_from_slice(&right[..frames]);
            for &extra in rest {
                buffers[extra][..frames].fill(0.0);
            }
        }
    }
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
                unit: unit_template(raw_world, &raw),
            });
        }

        let counts = instance.port_counts();
        let is_side_chain = property(LV2_CORE, "isSideChain");
        let (mut main_in, mut side_in) = (Vec::new(), Vec::new());
        for (buffer, port) in plugin.ports_with_type(PortType::AudioInput).enumerate() {
            let side = plugin
                .raw()
                .port_by_index(port.index.0)
                .is_some_and(|raw| raw.has_property(&is_side_chain));
            if side { &mut side_in } else { &mut main_in }.push(buffer);
        }
        let midi_port = plugin
            .ports_with_type(PortType::AtomSequenceInput)
            .position(|port| takes_midi(&plugin, &port, &midi));
        let midi_urid = features.midi_urid();
        let block = |count: usize| vec![vec![0.0_f32; crate::MAX_BLOCK_FRAMES]; count];
        let minimum_size = raw_world.new_uri(MINIMUM_SIZE);
        let atom_ports = |port_type: PortType| -> Vec<(u32, usize)> {
            plugin
                .ports_with_type(port_type)
                .map(|port| {
                    let wanted = plugin
                        .raw()
                        .port_by_index(port.index.0)
                        .and_then(|raw| raw.get(&minimum_size))
                        .and_then(|size| size.as_int())
                        .map_or(0, |size| size.max(0) as usize);
                    (
                        port.index.0 as u32,
                        wanted.clamp(ATOM_CAPACITY, MAX_ATOM_CAPACITY),
                    )
                })
                .collect()
        };
        let (atom_in_ports, atom_out_ports) = (
            atom_ports(PortType::AtomSequenceInput),
            atom_ports(PortType::AtomSequenceOutput),
        );
        let sequences = |ports: &[(u32, usize)]| {
            ports
                .iter()
                .map(|&(_, capacity)| LV2AtomSequence::new(&features, capacity))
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
            main_in,
            side_in,
            audio_out: block(counts.audio_outputs),
            atom_in: sequences(&atom_in_ports),
            atom_out: sequences(&atom_out_ports),
            atom_in_ports: atom_in_ports.iter().map(|&(port, _)| port).collect(),
            atom_out_ports: atom_out_ports.iter().map(|&(port, _)| port).collect(),
            ui_atoms: None,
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
            latency_port,
            latency: 0,
            bypassed: false,
            failed: false,
        };
        if let Some(blob) = state.filter(|blob| !blob.is_empty()) {
            lv2.load_state(blob)?;
        }
        lv2.apply_controls();
        if latency_port.is_some() {
            // The latency output is valid only after a run (as in jalv).
            let frames = max_frames.min(256);
            lv2.run(frames)
                .map_err(|err| format!("{uri} failed to run: {err}"))?;
            lv2.read_latency();
        }
        Ok(lv2)
    }

    /// Reads the latency the plug-in reports on its `lv2:latency` port.
    fn read_latency(&mut self) {
        let Some(port) = self.latency_port else {
            return;
        };
        let latency = self.instance.control_output(PortIndex(port)).unwrap_or(0.0);
        self.latency = if latency.is_finite() {
            latency.max(0.0).round().min(u32::MAX as f32) as u32
        } else {
            0
        };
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
        let Some((spec, atoms)) = self.editor_spec() else {
            return false;
        };
        self.ui = Some(Arc::clone(&spec.shared));
        self.ui_atoms = atoms;
        self.publish_controls();
        main.send(crate::child_main::MainRequest::AttachLv2Ui(Box::new(spec)))
    }

    /// The plug-in's first X11 editor whose required features the host
    /// provides, and the DSP's ends of its atom rings.
    fn editor_spec(&self) -> Option<(crate::lv2_ui::Lv2UiSpec, Option<crate::lv2_ui::DspAtoms>)> {
        use crate::lv2_ui::{Lv2UiSpec, UiShared, X11_UI, atom_rings, supported_ui_feature};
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
            let mut is_atom_input = vec![false; port_count];
            for &index in &self.atom_in_ports {
                if let Some(slot) = is_atom_input.get_mut(index as usize) {
                    *slot = true;
                }
            }
            // Room for a few of the largest messages each way: an editor's
            // writes are small, but a DSP may send whole graphs per block.
            let largest = |sequences: &[LV2AtomSequence]| {
                sequences.iter().map(LV2AtomSequence::capacity).max()
            };
            let (ui_atoms, dsp_atoms) = match (largest(&self.atom_in), largest(&self.atom_out)) {
                (None, None) => (None, None),
                (to_dsp, to_ui) => {
                    let (ui, dsp) = atom_rings(
                        to_dsp.unwrap_or(0).clamp(64 * 1024, 4 * 1024 * 1024),
                        (2 * to_ui.unwrap_or(0)).clamp(1024 * 1024, MAX_ATOM_CAPACITY),
                    );
                    (Some(Arc::new(std::sync::Mutex::new(ui))), Some(dsp))
                }
            };
            let spec = Lv2UiSpec {
                plugin_uri: CString::new(self.uri.clone()).ok()?,
                ui_uri: CString::new(ui_uri).ok()?,
                bundle_path: CString::new(bundle_path).ok()?,
                binary,
                features: Arc::clone(&self.features),
                instance_handle,
                shared: Arc::new(UiShared::new(is_control, is_atom_input)),
                atoms: ui_atoms,
                port_symbols,
                sample_rate: self.sample_rate as f32,
                resizable,
            };
            return Some((spec, dsp_atoms));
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

    /// Moves the editor's atom messages into the DSP's atom inputs, at the
    /// start of the block. Messages that do not fit wait for the next one.
    fn apply_ui_atoms(&mut self) {
        let Some(atoms) = &mut self.ui_atoms else {
            return;
        };
        loop {
            // Look before taking: a message stays queued while its port's
            // buffer is full.
            let Ok(chunk) = atoms.from_ui.read_chunk(12) else {
                return;
            };
            let (first, second) = chunk.as_slices();
            let mut header = [0_u8; 12];
            header[..first.len()].copy_from_slice(first);
            header[first.len()..].copy_from_slice(second);
            let size = u32::from_le_bytes(header[8..].try_into().expect("4 bytes")) as usize;
            let port = u32::from_le_bytes(header[..4].try_into().expect("4 bytes"));
            let event = (ATOM_EVENT_HEADER + size).next_multiple_of(8);
            // A message too big for even an empty buffer is dropped, so it
            // cannot hold up the ones behind it.
            let target = self
                .atom_in_ports
                .iter()
                .position(|&known| known == port)
                .filter(|&index| event <= self.atom_in[index].capacity());
            if let Some(index) = target {
                let sequence = &self.atom_in[index];
                if sequence.size() + event > sequence.capacity() + SEQUENCE_HEADER {
                    return;
                }
            }
            let atom_in = &mut self.atom_in;
            crate::lv2_ui::pop_atom(&mut atoms.from_ui, |_, atom_type, body| {
                if let Some(index) = target {
                    append_atom_event(&mut atom_in[index], 0, atom_type, body);
                }
            });
        }
    }

    /// Sends the editor the events the DSP wrote to its atom outputs.
    fn forward_atom_outputs(&mut self) {
        let (Some(atoms), Some(ui)) = (&mut self.ui_atoms, &self.ui) else {
            return;
        };
        if !ui.open.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        for (sequence, &port) in self.atom_out.iter().zip(&self.atom_out_ports) {
            for event in sequence.iter() {
                // A full ring drops the rest of this block's messages; the
                // editor gets fresh ones next block.
                if !crate::lv2_ui::push_atom(
                    &mut atoms.to_ui,
                    port,
                    event.event.body.type_,
                    event.data,
                ) {
                    return;
                }
            }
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
            audio_inputs: self.main_in.len().min(2) as u8,
            audio_outputs: self.audio_out.len().min(2) as u8,
            midi_input: self.midi_port.is_some(),
            sidechain_inputs: self.side_in.len().min(2) as u8,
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
                    unit: control.unit.clone(),
                    text: String::new(),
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
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn process(
        &mut self,
        in_l: &[f32],
        in_r: &[f32],
        sidechain: Option<(&[f32], &[f32])>,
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
        // Editor messages go first: atom events must be in time order.
        if !(self.bypassed || self.failed) {
            self.apply_ui_atoms();
        }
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
        feed_inputs(
            &mut self.audio_in,
            &self.main_in,
            Some((in_l, in_r)),
            frames,
        );
        // An unrouted sidechain is silence, never the last routed block.
        let sidechain = sidechain.filter(|(l, r)| l.len() >= frames && r.len() >= frames);
        feed_inputs(&mut self.audio_in, &self.side_in, sidechain, frames);
        self.apply_ui_edits();
        let ran = self.run(frames);
        if ran.is_ok() {
            // A plug-in may change its latency as its controls change.
            self.read_latency();
        }
        self.publish_controls();
        if ran.is_err() {
            self.failed = true;
            passthrough(out_l, out_r, self.role);
            return false;
        }
        self.forward_atom_outputs();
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

    #[test]
    fn editor_atoms_join_the_input_sequence_until_it_is_full() {
        let world = livi::World::new();
        let features = world
            .try_build_features(livi::FeaturesBuilder {
                min_block_length: 1,
                max_block_length: 64,
            })
            .unwrap();
        let mut sequence = LV2AtomSequence::new(&features, 64);
        let body = [1_u8, 2, 3, 4, 5];
        // Two 24-byte events fit in 64 bytes; a third does not.
        assert!(append_atom_event(
            &mut sequence,
            0,
            7,
            [&body[..2], &body[2..]]
        ));
        assert!(append_atom_event(&mut sequence, 3, 8, [&body, &[]]));
        assert!(!append_atom_event(&mut sequence, 4, 9, [&body, &[]]));
        let events: Vec<(i64, u32, Vec<u8>)> = sequence
            .iter()
            .map(|event| {
                (
                    event.event.time_in_frames,
                    event.event.body.type_,
                    event.data.to_vec(),
                )
            })
            .collect();
        assert_eq!(events, [(0, 7, body.to_vec()), (3, 8, body.to_vec())]);
    }

    /// Writes a 48 kHz mono WAV of a 440 Hz tone.
    fn write_tone(path: &Path) {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 48_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(path, spec).unwrap();
        for i in 0..48_000 {
            let phase = i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0;
            writer
                .write_sample((phase.sin() * 0.5 * f32::from(i16::MAX)) as i16)
                .unwrap();
        }
        writer.finalize().unwrap();
    }

    /// Plays notes 24..=108 for a few blocks and returns the peak level.
    fn peak_of_notes(lv2: &mut Lv2Instance) -> f32 {
        let notes: Vec<IsolationEvent> = (24..=108)
            .map(|note| IsolationEvent {
                sample_offset: 0,
                kind: crate::plugin_isolation::EVENT_NOTE_ON,
                a: note,
                b: 100,
                value: 0.0,
                note_id: None,
                channel: None,
            })
            .collect();
        let (silence, mut l, mut r) = (vec![0.0; 512], vec![0.0; 512], vec![0.0; 512]);
        let mut peak = 0.0_f32;
        for block in 0..40 {
            let events = if block == 0 { &notes[..] } else { &[] };
            assert!(lv2.process(&silence, &silence, None, &mut l, &mut r, 512, events));
            peak = l.iter().chain(&r).fold(peak, |peak, s| peak.max(s.abs()));
        }
        let offs: Vec<IsolationEvent> = notes
            .iter()
            .map(|event| IsolationEvent {
                kind: crate::plugin_isolation::EVENT_NOTE_OFF,
                ..*event
            })
            .collect();
        for block in 0..40 {
            let events = if block == 0 { &offs[..] } else { &[] };
            lv2.process(&silence, &silence, None, &mut l, &mut r, 512, events);
        }
        peak
    }

    /// Opt-in: `cargo test -p daw-engine --lib lsp_sampler -- --ignored`
    /// with lsp-plugins-lv2 installed. Sends LSP Sampler the `patch:Set`
    /// its editor sends when the user picks a file, through the same rings,
    /// and checks the sample plays and comes back with the saved state.
    #[test]
    #[ignore = "needs lsp-plugins-lv2 installed"]
    fn installed_lsp_sampler_loads_a_file_its_editor_sends() {
        use crate::lv2_ui::{UiAtoms, push_atom};
        use std::sync::atomic::Ordering;
        let bundle = Path::new("/usr/lib/lv2/lsp-plugins.lv2");
        assert!(bundle.exists(), "lsp-plugins-lv2 is not installed");
        const ID: &str = "lv2:http://lsp-plug.in/plugins/lv2/sampler_mono";
        let dir = std::env::temp_dir().join(format!("overdaw-lsp-sampler-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wav = dir.join("tone.wav");
        write_tone(&wav);

        let load = |state: Option<&[u8]>| {
            let mut lv2 = Lv2Instance::load(
                bundle,
                ID,
                ClapPluginRole::Instrument,
                48_000,
                512,
                0,
                state,
            )
            .unwrap();
            let (spec, dsp) = lv2.editor_spec().expect("LSP Sampler has an X11 editor");
            lv2.ui = Some(Arc::clone(&spec.shared));
            lv2.ui_atoms = dsp;
            spec.shared.open.store(true, Ordering::Release);
            (lv2, spec.atoms.expect("LSP Sampler has atom ports"))
        };
        let drain = |ui: &mut UiAtoms| {
            while crate::lv2_ui::pop_atom(&mut ui.from_dsp, |_, _, _| ()).is_some() {}
        };

        let (mut lv2, ui) = load(None);
        let silent = peak_of_notes(&mut lv2);
        assert!(silent < 1e-4, "an empty sampler played {silent}");

        // patch:Set { patch:property ports#sf_0, patch:value "<path>" }.
        let urid = |uri: &str| {
            lv2.features
                .urid(&std::ffi::CString::new(uri).unwrap())
                .to_ne_bytes()
        };
        let mut path = wav.to_str().unwrap().as_bytes().to_vec();
        path.push(0);
        let mut body = Vec::new();
        body.extend_from_slice(&0_u32.to_ne_bytes());
        body.extend_from_slice(&urid("http://lv2plug.in/ns/ext/patch#Set"));
        body.extend_from_slice(&urid("http://lv2plug.in/ns/ext/patch#property"));
        body.extend_from_slice(&0_u32.to_ne_bytes());
        body.extend_from_slice(&4_u32.to_ne_bytes());
        body.extend_from_slice(&urid("http://lv2plug.in/ns/ext/atom#URID"));
        body.extend_from_slice(&urid(
            "http://lsp-plug.in/plugins/lv2/sampler_mono/ports#sf_0",
        ));
        body.extend_from_slice(&[0; 4]);
        body.extend_from_slice(&urid("http://lv2plug.in/ns/ext/patch#value"));
        body.extend_from_slice(&0_u32.to_ne_bytes());
        body.extend_from_slice(&(path.len() as u32).to_ne_bytes());
        body.extend_from_slice(&urid("http://lv2plug.in/ns/ext/atom#Path"));
        body.extend_from_slice(&path);
        body.resize(body.len().next_multiple_of(8), 0);
        let object = u32::from_ne_bytes(urid("http://lv2plug.in/ns/ext/atom#Object"));
        let port = lv2.atom_in_ports[0];
        assert!(push_atom(
            &mut ui.lock().unwrap().to_dsp,
            port,
            object,
            &body
        ));

        // LSP loads the file on its worker thread.
        let mut played = 0.0;
        for _ in 0..50 {
            drain(&mut ui.lock().unwrap());
            played = peak_of_notes(&mut lv2);
            if played > 0.01 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert!(played > 0.01, "the loaded sample never played");

        let state = lv2.save_state().expect("LSP Sampler saves its state");
        drop(lv2);
        let (mut restored, ui) = load(Some(&state));
        let mut replayed = 0.0;
        for _ in 0..50 {
            drain(&mut ui.lock().unwrap());
            replayed = peak_of_notes(&mut restored);
            if replayed > 0.01 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            replayed > 0.01,
            "the sample did not come back with the state"
        );
    }
}
