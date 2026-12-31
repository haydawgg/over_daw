//! Third-party plug-ins live entirely in the helper. Only the fixed-size
//! shared-memory endpoint crosses to the hardware callback. The synchronous
//! endpoint is reserved for the export worker and isolated safety probes.

use super::*;
mod audio;
mod control;
#[cfg(test)]
mod tests;

use control::{parameters, restore};
use plughost as ph;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub(super) static APPLICATION: OnceLock<PathBuf> = OnceLock::new();

fn helper() -> Result<PathBuf, ClapHostError> {
    std::env::var_os("OVERDAW_PLUGIN_HOST_PATH")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .or_else(|| APPLICATION.get().cloned())
        .or_else(crate::child_host::resolve_host_executable)
        .ok_or_else(|| {
            ClapHostError::EntryLoad(
                "overdaw-plugin-host is missing. Build or install it alongside the DAW".into(),
            )
        })
}

pub(super) fn scan(path: &Path) -> Result<Vec<DiscoveredClapPlugin>, ClapHostError> {
    let helper = helper()?;
    let scan = ph::Scanner::without_cache(&helper)
        .retry(path)
        .map_err(load_error)?;
    Ok(scan
        .plugins()
        .into_iter()
        .filter_map(|(plugin, info)| {
            let format = match plugin.id().format() {
                ph::PluginFormat::Vst3 => "vst3",
                ph::PluginFormat::AudioUnit => "au",
                _ => return None,
            };
            let instrument = info.kind == ph::PluginKind::Instrument;
            let effect = matches!(
                info.kind,
                ph::PluginKind::Effect | ph::PluginKind::MusicEffect
            );
            if !instrument && !effect {
                return None;
            }
            Some(DiscoveredClapPlugin {
                path: path.to_owned(),
                id: format!("{format}:{}", plugin.id().class_id().as_str()),
                name: info.name.clone(),
                vendor: Some(info.vendor.clone()),
                version: Some(info.version.clone()),
                description: None,
                features: info.categories.clone(),
                is_instrument: instrument,
                is_effect: effect,
                has_sidechain: false,
            })
        })
        .collect())
}

fn reference(path: &Path, id: &str) -> Result<ph::PluginRef, ClapHostError> {
    let path = lexically_normalized(path)
        .filter(|p| {
            p.exists()
                && is_plugin_bundle(p)
                && is_inside_search_paths(p, &default_clap_search_paths())
        })
        .ok_or_else(|| {
            ClapHostError::InvalidInput(
                "Install this plug-in in a configured plug-in folder".into(),
            )
        })?;
    if is_clap_bundle(&path) {
        return Ok(ph::PluginRef::clap(path, id));
    }
    if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("vst3"))
    {
        if let Some(class) = id.strip_prefix("vst3:") {
            return Ok(ph::PluginRef::vst3(path, class));
        }
    } else if let Some(class) = id.strip_prefix("au:") {
        return Ok(ph::PluginRef::audio_unit_bundle(path, class));
    }
    Err(ClapHostError::InvalidInput(
        "Plug-in format and class ID disagree".into(),
    ))
}

fn load_error(e: ph::Error) -> ClapHostError {
    ClapHostError::ActivationFailed(e.to_string())
}
fn state_error(e: impl std::fmt::Display) -> ClapHostError {
    ClapHostError::State(e.to_string())
}

#[derive(Default)]
struct Shared {
    dirty: AtomicBool,
    pending: AtomicBool,
    failed: AtomicBool,
}

pub(super) struct Control {
    chain: Arc<Mutex<ph::Chain>>,
    shared: Arc<Shared>,
    pub(super) params: Vec<ClapParamInfo>,
    pub(super) has_editor: bool,
    clap: bool,
    offline: bool,
    rescan: bool,
    /// The helper reported a timing change (new latency, restart request)
    /// that only a reload applies: the node's delay compensation is fixed.
    reload: bool,
    /// Latency the realtime endpoint reported when it started: the plug-in's
    /// plus the helper's quantum. The node adds a quantum of its own.
    endpoint_latency: u32,
    /// Most recently reported native tail, in frames.
    tail: u32,
    last_poll: Instant,
}

fn normalize(value: f64, min: f64, max: f64) -> f64 {
    if max > min {
        ((value - min) / (max - min)).clamp(0., 1.)
    } else {
        0.
    }
}

/// Allocate all buffers on the loading thread. Offline calls run on the
/// rendering worker and never enter the device callback.
enum Endpoint {
    Live(Box<ph::RealtimeEndpoint>),
    Offline(Arc<Mutex<ph::Chain>>),
}

struct Parameter {
    id: u32,
    min: f64,
    max: f64,
    base: f64,
    modulation: f64,
}

pub(super) struct Audio {
    endpoint: Endpoint,
    shared: Arc<Shared>,
    rate: f64,
    input: [Vec<f32>; 4],
    output: [Vec<f32>; 2],
    main: usize,
    side: usize,
    channels: usize,
    notes: bool,
    events: ph::Events,
    produced: ph::Events,
    changes: Vec<ph::AutomationEvent>,
    ranges: Vec<Parameter>,
    held: Vec<ph::Note>,
    position: usize,
    transport: Option<ph::Transport>,
    edited: bool,
    awaiting: bool,
    release: bool,
}

pub(super) fn load(
    path: &Path,
    id: &str,
    role: ClapPluginRole,
    sample_rate: u32,
    max_frames: usize,
    state: Option<&[u8]>,
    live_buffer: Option<usize>,
) -> Result<(LoadedClapPlugin, Box<ClapAudioNode>), ClapHostError> {
    let plugin = reference(path, id)?;
    let clap = is_clap_bundle(path);
    let mut options = ph::SpawnOptions::default();
    // A blocked native call must not tie up the UI for the library's
    // default five-minute loading timeout.
    options.timeouts.load = Duration::from_secs(10);
    options.timeouts.control = Duration::from_secs(2);
    let mut chain = ph::Chain::spawn(&helper()?, &[plugin.into()], &options).map_err(load_error)?;
    let name = chain.plugins()[0].name.clone();
    let rate = f64::from(sample_rate);
    let max_frames = max_frames.max(1);
    let block = live_buffer.map_or(max_frames, |n| n.clamp(128, crate::MAX_BLOCK_FRAMES));
    if let Some(blob) = state.filter(|b| !b.is_empty()) {
        restore(&mut chain, clap, blob)?;
    }
    let buses = chain.audio_buses(0).map_err(load_error)?;
    let bus = |direction, role| {
        buses
            .iter()
            .find(|b| b.direction == direction && b.role == role)
    };
    use ph::{
        AudioBusRole::{Auxiliary, Main},
        AudioDirection::{Input, Output},
        Layout,
    };
    let layout = |channels: usize| match channels {
        0 => Layout::None,
        1 => Layout::Mono,
        _ => Layout::Stereo,
    };
    let width = |bus: &ph::AudioBusInfo| if bus.channels == 1 { 1 } else { 2 };
    let main = bus(Input, Main).map_or(0, width);
    let channels = bus(Output, Main).map_or(2, width);
    if role.is_effect() && main == 0 {
        return Err(ClapHostError::InvalidInput(
            "Effect has no audio input".into(),
        ));
    }
    let mut config = chain
        .main_bus_config(rate, block, layout(main), &[layout(channels)])
        .map_err(load_error)?;
    if live_buffer.is_some() {
        config.mode = ph::ProcessMode::Realtime;
    }
    let mut side = 0;
    if let Some(aux) = bus(Input, Auxiliary).filter(|_| main > 0) {
        side = width(aux);
        config.inputs.push(layout(side));
        config.slots[0].inputs.push(ph::AudioInputRoute::new(
            ph::AudioBusConfig::new(aux.id, layout(side), true),
            ph::AudioSource::External { bus: 1 },
        ));
    }
    chain.prepare_audio(&config).map_err(load_error)?;
    let notes = !config.slots[0].events.inputs.is_empty();
    let caps = chain.capabilities(0).map_err(load_error)?;
    let has_editor = caps.plugin.embedded_editor != ph::Support::Unsupported;
    let params = parameters(&mut chain, clap)?;
    let specs = params
        .iter()
        .filter(|p| !p.is_readonly)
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
    let tail = match chain.tail() {
        ph::Tail::Samples(n) => n.min(CLAP_INFINITE_TAIL),
        _ => CLAP_INFINITE_TAIL,
    };
    let mut latency = chain.latency();
    let mut endpoint_latency = latency;
    let rt = if live_buffer.is_some() {
        let mut settings = ph::RealtimeConfig::new(block);
        if main == channels && side == 0 {
            settings.fallback = ph::Fallback::Dry;
        }
        let rt = chain.realtime_endpoint(&settings).map_err(load_error)?;
        endpoint_latency = chain.start_realtime().map_err(load_error)?;
        latency = endpoint_latency.saturating_add(block as u32);
        Some(rt)
    } else {
        None
    };
    if latency as usize > MAX_PLUGIN_LATENCY {
        return Err(ClapHostError::LatencyTooHigh(latency));
    }
    let chain = Arc::new(Mutex::new(chain));
    let shared = Arc::new(Shared::default());
    let endpoint = match rt {
        Some(rt) => Endpoint::Live(Box::new(rt)),
        None => Endpoint::Offline(chain.clone()),
    };
    let audio = Audio {
        endpoint,
        shared: shared.clone(),
        rate,
        main,
        side,
        channels,
        notes,
        input: std::array::from_fn(|_| vec![0.; block]),
        output: std::array::from_fn(|_| vec![0.; block]),
        events: ph::Events::for_block(),
        produced: ph::Events::for_block(),
        changes: Vec::with_capacity(ph::MAX_BLOCK_EVENTS),
        ranges: params
            .iter()
            .filter(|p| !p.is_readonly)
            .map(|p| Parameter {
                id: p.id,
                min: p.min_value,
                max: p.max_value,
                base: p.value,
                modulation: 0.,
            })
            .collect(),
        held: Vec::with_capacity(MAX_HELD_SEQ_NOTES + 128),
        position: 0,
        transport: None,
        edited: false,
        awaiting: false,
        release: false,
    };
    let control = Control {
        chain,
        shared,
        params,
        has_editor,
        clap,
        offline: live_buffer.is_none(),
        rescan: false,
        reload: false,
        endpoint_latency,
        tail,
        last_poll: Instant::now(),
    };
    let mut node = Box::new(ClapAudioNode::new_processor(
        AudioInstance::Remote(Box::new(audio)),
        role,
        id.into(),
        name.clone(),
        max_frames,
        latency,
        tail,
        specs,
        None,
        notes,
        notes,
        &[],
        &[],
    ));
    node.in_map.sidechain = (side != 0).then_some(1);
    let loaded = LoadedClapPlugin {
        meter: node.meter.clone(),
        instance_id: node.instance_id(),
        bundle_path: path.display().to_string(),
        plugin_id: id.into(),
        plugin_name: name,
        role,
        instance: MainInstance::Remote(Box::new(control)),
        has_sidechain: side != 0,
        gui_open: false,
        dirty: false,
        tail_frames: tail,
    };
    Ok((loaded, node))
}
