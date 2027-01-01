//! VST3 on Linux, `overdaw-plugin-host` side, through plughost's VST3 host
//! (vendored with Linux module loading, X11 editors and the host run loop:
//! see `vendor/plughost-formats/OVERDAW.md`).
//!
//! A VST3 instance is confined to the thread that created it, so it lives on
//! the child's main thread ([`Vst3Main`], next to the editor), while its
//! block processor runs on the protocol thread ([`Vst3Audio`]). The DAW sees
//! a child-only plug-in, as for LV2: generic controls from the descriptor,
//! values on a 0..1 scale or, for stepped parameters, by step.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use clack_host::events::event_types::{TransportEvent, TransportFlags};
use plughost_core::{
    AudioBusConfig, AudioBusRole, AudioConfig, AudioDirection, BarPosition, BlockContext, Event,
    EventConfig, Events, HostIdentity, Layout, LoopRegion, ParameterChange, ParameterEvent,
    PluginKind, PluginState, ProcessConfig, ProcessMode, SampleFormat, StatePurpose, TimeSignature,
    Transport,
};
use plughost_formats::{BlockProcessor, EditorRequest, EditorView, HostedPlugin, ResizeRequest};

use crate::child_host::{ChildDescriptor, ChildParam, LoadSpec};
use crate::child_main::LoadReport;
use crate::clap_host::{
    CLAP_INFINITE_TAIL, ClapPluginRole, Vst3ScanRecord, encode_vst3_state, lv2_midi_bytes,
};
use crate::plugin_isolation::{
    EVENT_BYPASS, EVENT_CHOKE, EVENT_PARAM, EVENT_PARAM_MOD, EVENT_RESET, IsolationEvent,
};

/// Stepped parameters with at most this many steps get their choices'
/// names as labels.
const MAX_LABELED_STEPS: u32 = 128;

fn host_identity() -> HostIdentity {
    HostIdentity::new("OverDAW", "OverDAW", env!("CARGO_PKG_VERSION"))
}

/// `overdaw-plugin-host --scan-vst3`: the bundle's effect and instrument
/// classes. Loads the module (its code runs here, in the helper).
pub(crate) fn scan_bundle(bundle: &Path) -> Result<Vec<Vst3ScanRecord>, String> {
    // SAFETY: running the module's code is the scan's purpose, and it runs
    // in this throwaway helper process.
    let module =
        unsafe { plughost_formats::vst3::Module::load_with_host(bundle, &host_identity()) }
            .map_err(|err| err.to_string())?;
    Ok(module
        .classes()
        .into_iter()
        .map(|info| Vst3ScanRecord {
            class_id: info.id.class_id().as_str().to_owned(),
            name: info.name,
            vendor: info.vendor,
            version: info.version,
            instrument: info.kind == PluginKind::Instrument,
            effect: matches!(info.kind, PluginKind::Effect | PluginKind::MusicEffect),
            categories: info.categories,
        })
        .collect())
}

/// How the DAW's control value maps to the plug-in's normalized value.
#[derive(Clone, Copy)]
struct ParamScale {
    /// 0 for continuous parameters (the DAW sees 0..1).
    steps: u32,
}

impl ParamScale {
    fn normalized(self, value: f64) -> f64 {
        let value = if self.steps == 0 {
            value
        } else {
            value.round() / f64::from(self.steps)
        };
        value.clamp(0.0, 1.0)
    }

    fn control(self, normalized: f64) -> f64 {
        let normalized = normalized.clamp(0.0, 1.0);
        if self.steps == 0 {
            normalized
        } else {
            (normalized * f64::from(self.steps)).round()
        }
    }
}

/// The plug-in's own text for `normalized`, with its unit label unless the
/// text already ends with it. Empty when the plug-in gives none.
fn own_text(plugin: &mut dyn HostedPlugin, id: u32, normalized: f64, units: &str) -> String {
    let Ok(text) = plugin.parameter_text(u64::from(id), normalized.clamp(0.0, 1.0)) else {
        return String::new();
    };
    let (text, units) = (text.trim(), units.trim());
    if text.is_empty() || units.is_empty() || text.ends_with(units) {
        text.to_owned()
    } else {
        format!("{text} {units}")
    }
}

/// Values the DAW sent the processor, for the controller to show: the
/// newest per parameter, normalized.
type Shown = Arc<Mutex<Vec<(u32, f64)>>>;

/// The main-thread half: the instance, its editor and its state.
pub(crate) struct Vst3Main {
    plugin: plughost_formats::vst3::Plugin,
    shown: Shown,
    config: ProcessConfig,
    /// Only negotiate a new sidechain when the DAW was offered one at load.
    try_sidechain: bool,
    sidechain_layout: Arc<AtomicU32>,
    scales: Vec<(u32, ParamScale)>,
    /// Each control's unit label (`ParameterInfo::units`), when it has one.
    units: HashMap<u32, String>,
    /// The editor changed a value since the protocol thread last looked.
    edited: Arc<AtomicBool>,
    /// The plug-in asked to restart; the protocol thread holds processing
    /// until this thread has prepared it again.
    restart: Arc<AtomicBool>,
    /// The plug-in's latency, read again after each restart.
    latency: Arc<AtomicU32>,
}

/// The protocol-thread half: the block processor.
pub(crate) struct Vst3Audio {
    processor: Box<dyn BlockProcessor>,
    role: ClapPluginRole,
    /// Prepared input channels: 0 (none), 1 (fed L+R averaged) or 2.
    in_channels: usize,
    /// Prepared output channels: 1 (copied to both sides) or 2.
    out_channels: usize,
    /// The auxiliary input bus fed by the sidechain, when one is prepared.
    sidechain_layout: Arc<AtomicU32>,
    /// The averaged input for a mono plug-in; never grows.
    mono_in: Vec<f32>,
    /// The averaged sidechain for a mono auxiliary bus; never grows.
    mono_side: Vec<f32>,
    /// What an unrouted sidechain hears; never written.
    silence: Vec<f32>,
    midi_channel: u8,
    /// Whether the plug-in has an event input. Most effects have none, and a
    /// block that carries an event for a missing input is refused.
    takes_events: bool,
    sample_rate: f64,
    bypassed: bool,
    failed: bool,
    /// Base and modulation per control, in the DAW's units.
    params: HashMap<u32, (ParamScale, f64, f64)>,
    automation: Vec<ParameterChange>,
    events: Events,
    produced: Events,
    edited: Arc<AtomicBool>,
    restart: Arc<AtomicBool>,
    shown: Shown,
    latency: Arc<AtomicU32>,
}

/// The auxiliary input bus prepared as the sidechain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SidechainBus {
    /// 1 (fed L+R averaged) or 2.
    channels: usize,
    /// The plug-in numbers it before its main input bus, so its channels
    /// come first.
    first: bool,
}

impl SidechainBus {
    // Both threads must see width and order from the same completed preparation.
    // Zero is main-only; only the two supported widths and native order are encoded.
    fn encode(bus: Option<Self>) -> u32 {
        bus.map_or(0, |bus| (bus.channels as u32) | (u32::from(bus.first) << 2))
    }

    fn decode(layout: u32) -> Option<Self> {
        (layout != 0).then_some(Self {
            channels: (layout & 3) as usize,
            first: layout & 4 != 0,
        })
    }
}

/// Prepares an effect again with its first auxiliary input bus active
/// beside the main buses of `config`, as its sidechain, the way the
/// Windows/macOS bridge does. `Ok(None)` leaves it prepared with `config`
/// alone: it has no such bus, or refused it. `Err` when it then refuses
/// `config` too.
fn prepare_sidechain(
    hosted: &mut dyn HostedPlugin,
    config: &ProcessConfig,
    main_prepared: bool,
) -> Result<Option<SidechainBus>, String> {
    let prepare_main = |hosted: &mut dyn HostedPlugin| {
        hosted
            .prepare(config)
            .map(|()| None)
            .map_err(|err| format!("the plug-in refused its audio layout: {err}"))
    };
    let Some(found) = sidechain_config(hosted, config) else {
        return if main_prepared {
            Ok(None)
        } else {
            prepare_main(hosted)
        };
    };
    let (audio, bus, main_id, aux_id, side) = found;
    let refused = match hosted.prepare_audio(&audio) {
        Ok(negotiated) => {
            // Only a plug-in that kept both buses as asked is fed this way.
            let kept = |id, layout: Layout| {
                negotiated.iter().any(|bus| {
                    bus.direction == AudioDirection::Input
                        && bus.id == id
                        && bus.active != Some(false)
                        && bus.channels as usize == layout.channels()
                })
            };
            if kept(main_id, config.input) && kept(aux_id, side) {
                return Ok(Some(bus));
            }
            "it changed the buses".to_owned()
        }
        Err(err) => err.to_string(),
    };
    eprintln!("overdaw-plugin-host: VST3 sidechain bus not used: {refused}");
    prepare_main(hosted)
}

/// The buses [`prepare_sidechain`] asks for, with the sidechain bus, the
/// main input and auxiliary bus IDs and the auxiliary layout; `None` when
/// the effect has no auxiliary input bus.
fn sidechain_config(
    hosted: &mut dyn HostedPlugin,
    config: &ProcessConfig,
) -> Option<(AudioConfig, SidechainBus, u64, u64, Layout)> {
    let buses = hosted.audio_buses().ok()?;
    let find = |direction, role| {
        buses
            .iter()
            .find(|bus| bus.direction == direction && bus.role == role)
    };
    let main_in = find(AudioDirection::Input, AudioBusRole::Main)?;
    let main_out = find(AudioDirection::Output, AudioBusRole::Main)?;
    let aux =
        find(AudioDirection::Input, AudioBusRole::Auxiliary).filter(|bus| bus.channels > 0)?;
    if config.input == Layout::None {
        return None;
    }
    let side = if aux.channels == 1 {
        Layout::Mono
    } else {
        Layout::Stereo
    };
    // The event ports main-bus preparation activates: the first of each.
    let ports = hosted.event_ports().unwrap_or_default();
    let first = |direction| -> Vec<u64> {
        ports
            .iter()
            .any(|port| port.direction == direction)
            .then_some(0)
            .into_iter()
            .collect()
    };
    let audio = AudioConfig::new(
        config.sample_rate,
        config.max_block_size,
        config.sample_format,
        vec![
            AudioBusConfig::new(main_in.id, config.input, true),
            AudioBusConfig::new(aux.id, side, true),
        ],
        vec![AudioBusConfig::new(main_out.id, config.output, true)],
    )
    .with_mode(config.mode)
    .with_events(EventConfig::new(
        first(AudioDirection::Input),
        first(AudioDirection::Output),
    ));
    let bus = SidechainBus {
        channels: side.channels(),
        first: aux.index < main_in.index,
    };
    Some((audio, bus, main_in.id, aux.id, side))
}

/// Loads `spec` on the main thread.
pub(crate) fn load(spec: &LoadSpec) -> Result<(Vst3Main, Box<Vst3Audio>, LoadReport), String> {
    let class = spec
        .plugin_id
        .strip_prefix(crate::clap_host::VST3_ID_PREFIX)
        .ok_or_else(|| format!("{} is not a VST3 plug-in ID", spec.plugin_id))?;
    let host = host_identity();
    // SAFETY: the plug-in's code runs in this helper process, which is what
    // the helper is for.
    let module =
        unsafe { plughost_formats::vst3::Module::load_with_host(Path::new(&spec.bundle), &host) }
            .map_err(|err| err.to_string())?;
    let plugin = plughost_formats::vst3::Plugin::new(&module, class, &host)
        .map_err(|err| err.to_string())?;
    let has_editor = crate::child_editor::x11_available() && plugin.has_editor();
    let mut plugin = plugin;
    // The format-neutral API; the concrete type's own methods differ.
    let hosted: &mut dyn HostedPlugin = &mut plugin;
    let instrument = !spec.role.is_effect();
    let sample_rate = f64::from(spec.sample_rate);
    // The plug-in's own main buses first (mono plug-ins refuse stereo, as
    // the Windows/macOS bridge also allows for), then stereo.
    let width = |channels: u32| match channels {
        0 => Layout::None,
        1 => Layout::Mono,
        _ => Layout::Stereo,
    };
    let buses = hosted.audio_buses().ok();
    let main = |direction| {
        buses.as_ref().map(|buses| {
            buses
                .iter()
                .find(|bus| bus.direction == direction && bus.role == AudioBusRole::Main)
                .map_or(0, |bus| bus.channels)
        })
    };
    let own = main(AudioDirection::Input)
        .zip(main(AudioDirection::Output))
        .map(|(input, output)| (width(input), width(output.max(1))))
        .filter(|&(input, _)| instrument || input != Layout::None);
    let mut layouts = Vec::with_capacity(3);
    layouts.extend(own);
    if instrument {
        layouts.push((Layout::None, Layout::Stereo));
    }
    layouts.push((Layout::Stereo, Layout::Stereo));
    layouts.dedup();
    let mut prepared = Err("no layout to try".to_owned());
    for (input, output) in layouts {
        let config = ProcessConfig::new(
            sample_rate,
            spec.max_frames.max(1),
            SampleFormat::F32,
            input,
            output,
        )
        .with_mode(ProcessMode::Realtime);
        match hosted.prepare(&config) {
            Ok(()) => {
                prepared = Ok(config);
                break;
            }
            Err(err) => prepared = Err(err.to_string()),
        }
    }
    let config = prepared.map_err(|err| format!("the plug-in refused its audio layout: {err}"))?;
    let sidechain = if instrument {
        None
    } else {
        prepare_sidechain(hosted, &config, true)?
    };
    // Restore only once the plug-in knows its sample rate and block size:
    // LSP's VST3s crash (SIGFPE, SIGSEGV) when given a state before
    // setupProcessing. The Windows/macOS helper restores before preparing, so
    // there the vendored plughost-formats sets the plug-in up first.
    if let Some(blob) = spec.state.as_deref().filter(|blob| !blob.is_empty()) {
        let state = PluginState::from_bytes(blob)
            .map_err(|err| format!("saved VST3 state is unreadable: {err}"))?;
        hosted
            .restore_state(&state, StatePurpose::Project)
            .map_err(|err| format!("the plug-in refused its saved state: {err}"))?;
    }

    let mut descriptor = ChildDescriptor {
        audio_inputs: if config.input == Layout::None { 0 } else { 2 },
        audio_outputs: 2,
        midi_input: true,
        sidechain_inputs: sidechain.map_or(0, |bus| bus.channels as u8),
        params: Vec::new(),
    };
    let mut scales = Vec::new();
    let mut units = HashMap::new();
    for (info, value) in hosted.parameters() {
        let flags = info.flags;
        if flags.hidden || flags.read_only || flags.bypass {
            continue;
        }
        let Ok(id) = u32::try_from(info.id) else {
            continue;
        };
        let scale = ParamScale {
            steps: info.step_count,
        };
        let normalized = value.or(info.default_value).unwrap_or(0.0);
        let default = info.default_value.unwrap_or(normalized);
        let labels = if (1..=MAX_LABELED_STEPS).contains(&scale.steps) {
            hosted
                .parameter_choices(info.id, 0, scale.steps + 1)
                .map(|page| {
                    page.choices
                        .into_iter()
                        .map(|choice| (choice.index as f64, choice.text))
                        .collect()
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let name = if info.title.trim().is_empty() {
            format!("Parameter {id}")
        } else if info.units.trim().is_empty() {
            info.title.clone()
        } else {
            format!("{} ({})", info.title, info.units.trim())
        };
        let text = own_text(hosted, id, normalized, &info.units);
        descriptor.params.push(ChildParam {
            id,
            name,
            module: String::new(),
            min: 0.0,
            max: if scale.steps == 0 {
                1.0
            } else {
                f64::from(scale.steps)
            },
            default: scale.control(default),
            value: scale.control(normalized),
            stepped: scale.steps > 0,
            labels,
            unit: String::new(),
            text,
        });
        scales.push((id, scale));
        if !info.units.trim().is_empty() {
            units.insert(id, info.units.trim().to_owned());
        }
    }
    let (latency, tail) = hosted.timing().map_or((0, 0), |timing| {
        let tail = match timing.tail {
            plughost_core::render::Tail::Samples(frames) => frames.min(CLAP_INFINITE_TAIL),
            _ => CLAP_INFINITE_TAIL,
        };
        (timing.latency, tail)
    });
    let edited = Arc::new(AtomicBool::new(false));
    let restart = Arc::new(AtomicBool::new(false));
    let latency_now = Arc::new(AtomicU32::new(latency));
    let sidechain_layout = Arc::new(AtomicU32::new(SidechainBus::encode(sidechain)));
    let shown: Shown = Arc::new(Mutex::new(Vec::with_capacity(scales.len().min(4096))));
    let params = descriptor
        .params
        .iter()
        .zip(&scales)
        .map(|(param, &(id, scale))| (id, (scale, param.value, 0.0)))
        .collect();
    let takes_events = hosted
        .event_ports()
        .unwrap_or_default()
        .iter()
        .any(|port| port.direction == AudioDirection::Input);
    let audio = Box::new(Vst3Audio {
        processor: hosted.processor(),
        role: spec.role,
        in_channels: config.input.channels(),
        out_channels: config.output.channels(),
        sidechain_layout: Arc::clone(&sidechain_layout),
        mono_in: vec![0.0; crate::MAX_BLOCK_FRAMES],
        mono_side: vec![0.0; crate::MAX_BLOCK_FRAMES],
        silence: vec![0.0; crate::MAX_BLOCK_FRAMES],
        midi_channel: spec.midi_channel,
        takes_events,
        sample_rate,
        bypassed: false,
        failed: false,
        params,
        automation: Vec::with_capacity(plughost_core::MAX_BLOCK_EVENTS),
        events: Events::for_block(),
        produced: Events::for_block(),
        edited: Arc::clone(&edited),
        restart: Arc::clone(&restart),
        shown: Arc::clone(&shown),
        latency: Arc::clone(&latency_now),
    });
    let main = Vst3Main {
        plugin,
        shown,
        config,
        try_sidechain: sidechain.is_some(),
        sidechain_layout,
        scales,
        units,
        edited,
        restart,
        latency: latency_now,
    };
    let report = LoadReport {
        latency,
        tail,
        descriptor,
        has_editor,
    };
    Ok((main, audio, report))
}

impl Vst3Main {
    /// The project state, wrapped with the controls' values (see
    /// `clap_host::vst3`).
    pub(crate) fn save_state(&mut self) -> Option<Vec<u8>> {
        let state = HostedPlugin::save_state(&mut self.plugin, StatePurpose::Project).ok()?;
        let plugin: &mut dyn HostedPlugin = &mut self.plugin;
        let values: Vec<(u32, f64, String)> = self
            .scales
            .iter()
            .filter_map(|&(id, scale)| {
                let normalized = plugin.parameter_value(u64::from(id)).ok()??;
                let units = self.units.get(&id).map_or("", String::as_str);
                let text = own_text(plugin, id, normalized, units);
                Some((id, scale.control(normalized), text))
            })
            .collect();
        Some(encode_vst3_state(&values, &state.to_bytes()))
    }

    pub(crate) fn load_state(&mut self, blob: &[u8]) -> bool {
        PluginState::from_bytes(blob).ok().is_some_and(|state| {
            HostedPlugin::restore_state(&mut self.plugin, &state, StatePurpose::Project).is_ok()
        })
    }

    /// Main-thread housekeeping: the plug-in's own requests, its editor's
    /// edits, and a restart it asked for.
    pub(crate) fn poll(&mut self) {
        HostedPlugin::idle(&mut self.plugin);
        // Drain, keeping the queue's capacity: the audio thread never
        // grows it.
        let shown: Vec<(u32, f64)> = self
            .shown
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain(..)
            .collect();
        for (id, normalized) in shown {
            self.plugin.show_parameter(u64::from(id), normalized);
        }
        let batch = HostedPlugin::take_parameter_events(&mut self.plugin);
        if batch.resync_required
            || batch.events.iter().any(|event| {
                matches!(
                    event,
                    ParameterEvent::Value { .. }
                        | ParameterEvent::EndEdit { .. }
                        | ParameterEvent::ValuesChanged
                )
            })
        {
            self.edited.store(true, Ordering::Release);
        }
        if self.restart.load(Ordering::Acquire) {
            let prepared = if self.try_sidechain {
                // While active, the vendor adapter returns cached bus geometry.
                // Stop it first, then try the freshly reported aux layout. A
                // still-valid sidechain must not require a main-only activation.
                self.plugin.unprepare();
                prepare_sidechain(&mut self.plugin, &self.config, false)
            } else {
                HostedPlugin::prepare(&mut self.plugin, &self.config)
                    .map(|()| None)
                    .map_err(|err| err.to_string())
            };
            match prepared {
                Ok(sidechain) => {
                    self.sidechain_layout
                        .store(SidechainBus::encode(sidechain), Ordering::Release);
                    // A restart is how VST3 applies a new latency: publish
                    // it before processing resumes.
                    if let Ok(timing) = HostedPlugin::timing(&self.plugin) {
                        self.latency.store(timing.latency, Ordering::Release);
                    }
                    self.restart.store(false, Ordering::Release);
                }
                Err(err) => {
                    eprintln!("overdaw-plugin-host: VST3 restart failed: {err}");
                    // Stay held: effects pass dry audio, instruments remain silent.
                }
            }
        }
    }

    /// Opens the editor in the X11 window `parent`.
    pub(crate) fn open_editor(
        &mut self,
        parent: u32,
        resize: ResizeRequest,
    ) -> Result<EditorView, String> {
        // SAFETY: `parent` is a live X11 window that the editor host keeps
        // until after `close_editor`; VST3 passes the window ID as the
        // pointer value.
        unsafe {
            HostedPlugin::open_editor(
                &mut self.plugin,
                parent as usize as *mut std::ffi::c_void,
                resize,
            )
        }
        .map_err(|err| err.to_string())
    }

    pub(crate) fn close_editor(&mut self) {
        HostedPlugin::close_editor(&mut self.plugin);
    }

    pub(crate) fn editor_can_resize(&mut self) -> bool {
        HostedPlugin::editor_can_resize(&mut self.plugin)
    }

    pub(crate) fn resize_editor(&mut self, width: u32, height: u32) -> Option<(u32, u32)> {
        HostedPlugin::resize_editor(&mut self.plugin, width, height)
    }

    /// The editor closed its own window.
    pub(crate) fn editor_closed_itself(&mut self) -> bool {
        matches!(
            HostedPlugin::take_editor_request(&mut self.plugin),
            Some(EditorRequest::Closed)
        )
    }
}

impl Vst3Audio {
    /// The plug-in's latency as of its last restart.
    pub(crate) fn latency(&self) -> u32 {
        self.latency.load(Ordering::Acquire)
    }

    /// Whether the editor changed a value since the last call.
    pub(crate) fn take_edits(&self) -> bool {
        self.edited.swap(false, Ordering::AcqRel)
    }

    /// Runs one block. Returns false when the plug-in failed it.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn process(
        &mut self,
        in_l: &[f32],
        in_r: &[f32],
        sidechain: Option<(&[f32], &[f32])>,
        out_l: &mut [f32],
        out_r: &mut [f32],
        frames: usize,
        transport: Option<&TransportEvent>,
        events: &[IsolationEvent],
    ) -> bool {
        let frames = frames
            .min(in_l.len())
            .min(in_r.len())
            .min(out_l.len())
            .min(out_r.len())
            .min(crate::MAX_BLOCK_FRAMES);
        self.automation.clear();
        self.events.clear();
        let last = frames.saturating_sub(1);
        for event in events {
            let offset = (event.sample_offset as usize).min(last);
            match event.kind {
                EVENT_PARAM | EVENT_PARAM_MOD => {
                    let Some((scale, base, modulation)) = self.params.get_mut(&event.a) else {
                        continue;
                    };
                    if !event.value.is_finite() {
                        continue;
                    }
                    if event.kind == EVENT_PARAM {
                        *base = event.value;
                    } else {
                        *modulation = event.value;
                    }
                    let normalized = scale.normalized(*base + *modulation);
                    if self.automation.len() < self.automation.capacity() {
                        self.automation.push(ParameterChange::new(
                            u64::from(event.a),
                            offset,
                            normalized,
                        ));
                    }
                    // Never wait for the main thread here; a value missed
                    // now is shown with the next one.
                    if let Ok(mut shown) = self.shown.try_lock() {
                        if let Some(entry) = shown.iter_mut().find(|(id, _)| *id == event.a) {
                            entry.1 = normalized;
                        } else if shown.len() < shown.capacity() {
                            shown.push((event.a, normalized));
                        }
                    }
                }
                EVENT_BYPASS => {
                    self.bypassed = event.a != 0;
                    self.all_notes_off();
                }
                EVENT_RESET | EVENT_CHOKE => self.all_notes_off(),
                _ => {
                    if let Some((bytes, _)) = lv2_midi_bytes(event, self.midi_channel) {
                        let _ = self.events.push_within_capacity(Event::midi(offset, bytes));
                    }
                }
            }
        }
        if !self.takes_events {
            self.events.clear();
        }
        self.automation.sort_by_key(|change| change.offset);
        self.events.sort_by_offset();

        let effect = self.role.is_effect();
        let passthrough = |out_l: &mut [f32], out_r: &mut [f32]| {
            if effect {
                out_l[..frames].copy_from_slice(&in_l[..frames]);
                out_r[..frames].copy_from_slice(&in_r[..frames]);
            } else {
                out_l[..frames].fill(0.0);
                out_r[..frames].fill(0.0);
            }
        };
        if self.bypassed || self.failed || frames == 0 {
            passthrough(out_l, out_r);
            return !self.failed;
        }
        if self.restart.load(Ordering::Acquire) {
            passthrough(out_l, out_r);
            return true;
        }
        // kLatencyChanged does not imply kIoChanged. Both need reactivation
        // before the plug-in's new latency is authoritative. timing() reads
        // cached flags under the same engine lock as restart_required().
        if self
            .processor
            .timing()
            .is_ok_and(|timing| timing.restart_required || timing.latency_changed)
        {
            self.restart.store(true, Ordering::Release);
            passthrough(out_l, out_r);
            return true;
        }
        let mut context = BlockContext::new(frames);
        if let Some(transport) = transport.and_then(|t| plughost_transport(t, self.sample_rate)) {
            context = context.with_transport(transport);
        }
        if self.in_channels == 1 {
            for ((mono, l), r) in self.mono_in[..frames]
                .iter_mut()
                .zip(&in_l[..frames])
                .zip(&in_r[..frames])
            {
                *mono = 0.5 * (l + r);
            }
        }
        // An unrouted sidechain is silence.
        let (side_l, side_r) = sidechain
            .filter(|(l, r)| l.len() >= frames && r.len() >= frames)
            .unwrap_or((&self.silence, &self.silence));
        let bus_layout = SidechainBus::decode(self.sidechain_layout.load(Ordering::Acquire));
        if bus_layout.is_some_and(|bus| bus.channels == 1) {
            for ((mono, l), r) in self.mono_side[..frames]
                .iter_mut()
                .zip(&side_l[..frames])
                .zip(&side_r[..frames])
            {
                *mono = 0.5 * (l + r);
            }
        }
        let main: [&[f32]; 2] = match self.in_channels {
            0 => [&[], &[]],
            1 => [&self.mono_in[..frames], &[]],
            _ => [&in_l[..frames], &in_r[..frames]],
        };
        let side: [&[f32]; 2] = match bus_layout {
            None => [&[], &[]],
            Some(bus) if bus.channels == 1 => [&self.mono_side[..frames], &[]],
            Some(_) => [&side_l[..frames], &side_r[..frames]],
        };
        let main = &main[..self.in_channels.min(2)];
        let side = &side[..bus_layout.map_or(0, |bus| bus.channels.min(2))];
        // Native bus order; a fixed array keeps the block free of allocation.
        let (first, second) = if bus_layout.is_some_and(|bus| bus.first) {
            (side, main)
        } else {
            (main, side)
        };
        let mut ordered: [&[f32]; 4] = [&[]; 4];
        for (slot, channel) in ordered.iter_mut().zip(first.iter().chain(second)) {
            *slot = channel;
        }
        let inputs = &ordered[..first.len() + second.len()];
        let result = if self.out_channels == 1 {
            let mut outputs: [&mut [f32]; 1] = [&mut out_l[..frames]];
            self.processor.process_audio_f32(
                &context,
                inputs,
                &mut outputs,
                &self.automation,
                &self.events,
                &mut self.produced,
            )
        } else {
            let mut outputs: [&mut [f32]; 2] = [&mut out_l[..frames], &mut out_r[..frames]];
            self.processor.process_audio_f32(
                &context,
                inputs,
                &mut outputs,
                &self.automation,
                &self.events,
                &mut self.produced,
            )
        };
        if result.is_ok() && self.out_channels == 1 {
            out_r[..frames].copy_from_slice(&out_l[..frames]);
        }
        match result {
            Ok(()) => true,
            Err(err) if err.kind() == plughost_core::FailureKind::NotPrepared => {
                self.restart.store(true, Ordering::Release);
                passthrough(out_l, out_r);
                true
            }
            Err(err) => {
                eprintln!("overdaw-plugin-host: VST3 block failed: {err}");
                self.failed = true;
                passthrough(out_l, out_r);
                false
            }
        }
    }

    fn all_notes_off(&mut self) {
        for channel in 0..16_u8 {
            for controller in [123_u8, 64] {
                let _ = self
                    .events
                    .push_within_capacity(Event::control_change(0, channel, controller, 0));
            }
        }
    }
}

/// The DAW's CLAP transport as plughost's, or `None` when it does not
/// validate.
fn plughost_transport(t: &TransportEvent, sample_rate: f64) -> Option<Transport> {
    let seconds = t.song_pos_seconds.to_float();
    let mut transport = Transport::new(
        (seconds * sample_rate).round() as i64,
        t.flags.contains(TransportFlags::IS_PLAYING),
    );
    if t.flags.contains(TransportFlags::HAS_BEATS_TIMELINE) {
        transport.beat_position = Some(t.song_pos_beats.to_float());
        transport.bar_position = Some(BarPosition::new(t.bar_start.to_float(), t.bar_number));
    }
    if t.flags.contains(TransportFlags::HAS_TEMPO) && t.tempo > 0.0 {
        transport.tempo = Some(t.tempo);
    }
    if t.flags.contains(TransportFlags::HAS_TIME_SIGNATURE)
        && t.time_signature_numerator > 0
        && t.time_signature_denominator > 0
    {
        transport.time_signature = Some(TimeSignature::new(
            t.time_signature_numerator,
            t.time_signature_denominator,
        ));
    }
    if t.flags.contains(TransportFlags::IS_LOOP_ACTIVE)
        && t.flags.contains(TransportFlags::HAS_BEATS_TIMELINE)
    {
        let start = t.loop_start_seconds.to_float() * sample_rate;
        let end = t.loop_end_seconds.to_float() * sample_rate;
        transport.loop_region = Some(LoopRegion::new(
            t.loop_start_beats.to_float(),
            t.loop_end_beats.to_float(),
            start.round() as i64,
            end.round() as i64,
        ));
    }
    if transport.validate().is_ok() {
        return Some(transport);
    }
    transport.loop_region = None;
    transport.validate().is_ok().then_some(transport)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stepped_controls_map_to_whole_steps_and_continuous_to_0_1() {
        let stepped = ParamScale { steps: 4 };
        assert_eq!(stepped.control(0.5), 2.0);
        assert_eq!(stepped.normalized(2.4), 0.5, "rounded to a step");
        assert_eq!(stepped.normalized(9.0), 1.0, "clamped");
        let continuous = ParamScale { steps: 0 };
        assert_eq!(continuous.control(0.3), 0.3);
        assert_eq!(continuous.normalized(-1.0), 0.0);
    }
}
