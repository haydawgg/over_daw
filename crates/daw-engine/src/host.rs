//! Cross-platform `cpal` audio output host supporting WASAPI/ALSA by default
//! and optional `asio`, `jack`, `pipewire`, `realtime`, and `realtime-dbus` backends.

use core::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub use cpal::HostId;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, StreamConfig};
use daw_core::{MAX_OUTPUT_CHANNELS, Project};

use crate::graph::{AudioEngine, EngineChannels};

/// Summary of an available CPAL audio backend host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioHostInfo {
    pub id: HostId,
    pub name: &'static str,
    pub is_default: bool,
}

/// Summary of an available system audio device (input or output).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputDeviceInfo {
    pub name: String,
    pub is_default: bool,
    /// Channel count of the device's default stream config (0 when unknown).
    pub channels: u16,
}

/// Sample rates offered in the UI when a device supports them.
pub const STANDARD_SAMPLE_RATES: [u32; 5] = [44_100, 48_000, 88_200, 96_000, 192_000];

/// User-chosen output stream parameters; `None` means "device/driver default".
#[derive(Debug, Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
pub struct AudioOutputOptions {
    /// Requested output sample rate in Hz.
    pub sample_rate: Option<u32>,
    /// Requested fixed buffer size in frames.
    pub buffer_size: Option<u32>,
}

/// What an output device can actually do, for building settings pickers.
#[derive(Debug, Clone, Default)]
pub struct DeviceCapabilities {
    /// Standard rates inside some supported range, ascending.
    pub supported_rates: Vec<u32>,
    pub min_buffer_size: Option<u32>,
    pub max_buffer_size: Option<u32>,
}

/// Clamps a requested buffer size to the universally safe 16..=8192 window
/// intersected with the device's advertised range.
#[must_use]
pub fn clamp_buffer_size(requested: u32, min: Option<u32>, max: Option<u32>) -> u32 {
    let lo = min.unwrap_or(16).max(16);
    let hi = max.unwrap_or(8192).min(8192).max(lo);
    requested.clamp(lo, hi)
}

fn format_rank(format: SampleFormat) -> u8 {
    match format {
        SampleFormat::F32 => 0,
        SampleFormat::I32 => 1,
        SampleFormat::I16 => 2,
        _ => 3,
    }
}

/// Enumerates what `device_name` on `host_id` supports (empty when unknown).
#[must_use]
pub fn query_output_capabilities(
    host_id: Option<HostId>,
    device_name: Option<&str>,
) -> DeviceCapabilities {
    let Ok(host) = resolve_host(host_id) else {
        return DeviceCapabilities::default();
    };
    let Ok(device) = resolve_output_device(&host, device_name) else {
        return DeviceCapabilities::default();
    };
    let mut caps = DeviceCapabilities::default();
    if let Ok(ranges) = device.supported_output_configs() {
        for range in ranges {
            for rate in STANDARD_SAMPLE_RATES {
                if range.min_sample_rate() <= rate
                    && rate <= range.max_sample_rate()
                    && !caps.supported_rates.contains(&rate)
                {
                    caps.supported_rates.push(rate);
                }
            }
            if let cpal::SupportedBufferSize::Range { min, max } = range.buffer_size() {
                caps.min_buffer_size = Some(caps.min_buffer_size.map_or(*min, |m| m.min(*min)));
                caps.max_buffer_size = Some(caps.max_buffer_size.map_or(*max, |m| m.max(*max)));
            }
        }
    }
    caps.supported_rates.sort_unstable();
    caps
}

fn resolve_output_device(
    host: &cpal::Host,
    device_name: Option<&str>,
) -> Result<cpal::Device, AudioHostError> {
    match device_name {
        Some(target) => {
            let devices = host
                .output_devices()
                .map_err(|e| AudioHostError::DeviceName(e.to_string()))?;
            for dev in devices {
                if let Ok(desc) = dev.description()
                    && desc.name() == target
                {
                    return Ok(dev);
                }
            }
            Err(AudioHostError::DeviceNotFound(target.to_owned()))
        }
        None => host
            .default_output_device()
            .ok_or(AudioHostError::NoOutputDevice),
    }
}

/// Errors that can occur while enumerating or opening an audio output stream.
#[derive(Debug)]
pub enum AudioHostError {
    HostUnavailable(String),
    NoOutputDevice,
    NoInputDevice,
    DeviceNotFound(String),
    DeviceName(String),
    Config(String),
    BuildStream(String),
    PlayStream(String),
    UnsupportedSampleFormat(SampleFormat),
}

impl fmt::Display for AudioHostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HostUnavailable(err) => write!(f, "audio backend unavailable: {err}"),
            Self::NoOutputDevice => write!(f, "no audio output device found"),
            Self::NoInputDevice => write!(
                f,
                "no audio input device found (connect a microphone or interface)"
            ),
            Self::DeviceNotFound(name) => write!(f, "audio output device not found: {name}"),
            Self::DeviceName(err) => write!(f, "failed to query audio devices: {err}"),
            Self::Config(err) => write!(f, "failed to get output stream config: {err}"),
            Self::BuildStream(err) => write!(f, "failed to build audio output stream: {err}"),
            Self::PlayStream(err) => write!(f, "failed to start audio output stream: {err}"),
            Self::UnsupportedSampleFormat(fmt) => {
                write!(f, "unsupported audio sample format: {fmt:?}")
            }
        }
    }
}

impl std::error::Error for AudioHostError {}

/// Lists all compiled and currently available CPAL audio hosts on this system.
#[must_use]
pub fn list_available_hosts() -> Vec<AudioHostInfo> {
    let default_id = cpal::default_host().id();
    cpal::available_hosts()
        .into_iter()
        .map(|id| AudioHostInfo {
            id,
            name: id.name(),
            is_default: id == default_id,
        })
        .collect()
}

pub(crate) fn resolve_host(host_id: Option<HostId>) -> Result<cpal::Host, AudioHostError> {
    match host_id {
        Some(id) => {
            cpal::host_from_id(id).map_err(|e| AudioHostError::HostUnavailable(e.to_string()))
        }
        None => Ok(cpal::default_host()),
    }
}

/// Enumerates output devices on the specified CPAL host (or the default host when `None`).
pub fn list_output_devices(
    host_id: Option<HostId>,
) -> Result<Vec<OutputDeviceInfo>, AudioHostError> {
    let host = resolve_host(host_id)?;
    let default_name = host
        .default_output_device()
        .and_then(|d| d.description().ok().map(|desc| desc.name().to_owned()));

    let devices = host
        .output_devices()
        .map_err(|e| AudioHostError::DeviceName(e.to_string()))?;

    let mut out = Vec::new();
    for device in devices {
        if let Ok(desc) = device.description() {
            let name = desc.name().to_owned();
            let is_default = default_name.as_deref() == Some(name.as_str());
            let channels = widest_output_channels(&device);
            out.push(OutputDeviceInfo {
                name,
                is_default,
                channels,
            });
        }
    }
    Ok(out)
}

/// Widest supported output channel count (capped to the mixer's hardware
/// output pairs), falling back to the device default when probing fails.
fn widest_output_channels(device: &cpal::Device) -> u16 {
    let default = device
        .default_output_config()
        .map(|config| config.channels())
        .unwrap_or(0);
    let widest = device
        .supported_output_configs()
        .ok()
        .and_then(|ranges| {
            ranges
                .filter(|range| supported_stream_format(range.sample_format()))
                .map(|range| range.channels().min(MAX_OUTPUT_CHANNELS as u16))
                .max()
        })
        .unwrap_or(0);
    widest.max(default)
}

/// Enumerates input devices (microphones, interfaces) on the CPAL host.
pub fn list_input_devices(
    host_id: Option<HostId>,
) -> Result<Vec<OutputDeviceInfo>, AudioHostError> {
    let host = resolve_host(host_id)?;
    let default_name = host
        .default_input_device()
        .and_then(|d| d.description().ok().map(|desc| desc.name().to_owned()));
    let devices = host
        .input_devices()
        .map_err(|e| AudioHostError::DeviceName(e.to_string()))?;
    let mut out = Vec::new();
    for device in devices {
        if let Ok(desc) = device.description() {
            let name = desc.name().to_owned();
            let is_default = default_name.as_deref() == Some(name.as_str());
            let channels = device
                .default_input_config()
                .map(|config| config.channels())
                .unwrap_or(0);
            out.push(OutputDeviceInfo {
                name,
                is_default,
                channels,
            });
        }
    }
    Ok(out)
}

/// Owns the running `cpal::Stream`. Dropping [`AudioHost`] stops the stream on the
/// caller (UI) thread before any remaining engine state is dropped.
pub struct AudioHost {
    _stream: cpal::Stream,
    pub host_id: HostId,
    pub sample_rate: u32,
    pub channels: u16,
    pub device_name: String,
    pub error_count: Arc<AtomicU64>,
    /// Output buffer underruns reported explicitly by the backend.
    pub xruns: Arc<AtomicU64>,
    /// Driver prediction from callback to playback, zero when unavailable.
    pub playback_delay_us: Arc<AtomicU64>,
    /// Most recent stream error reported by the driver (the callback
    /// that increments `error_count`), for surfacing disconnects.
    pub last_error: Arc<std::sync::Mutex<Option<String>>>,
    /// Set once the engine panicked inside the audio callback. The stream
    /// then outputs silence until it is rebuilt (restart the audio device).
    pub engine_panicked: Arc<AtomicBool>,
    /// Buffer size actually requested from the driver, when the user picked one.
    pub requested_buffer_size: Option<u32>,
    /// Why a requested rate/buffer fell back, when it did.
    pub fallback_note: Option<String>,
    /// The driver rejected the widest multichannel layout and the stream
    /// fell back to a narrower (usually stereo) one.
    pub channel_fallback: bool,
}

impl AudioHost {
    /// Opens and starts an output stream on `host_id` / `device_name` seeded from `project`.
    pub fn start(
        host_id: Option<HostId>,
        device_name: Option<&str>,
        project: &Project,
    ) -> Result<(Self, EngineChannels), AudioHostError> {
        Self::start_with_options(host_id, device_name, AudioOutputOptions::default(), project)
    }

    /// Opens an output stream honoring the requested sample rate / buffer
    /// size when the device supports them, falling back to device defaults
    /// (recorded in `fallback_note`) when it does not.
    pub fn start_with_options(
        host_id: Option<HostId>,
        device_name: Option<&str>,
        options: AudioOutputOptions,
        project: &Project,
    ) -> Result<(Self, EngineChannels), AudioHostError> {
        let host = resolve_host(host_id)?;
        let resolved_host_id = host.id();
        let device = resolve_output_device(&host, device_name)?;
        let resolved_name = device
            .description()
            .map(|d| d.name().to_owned())
            .unwrap_or_else(|_| "Default Output".to_owned());

        let mut fallback_notes: Vec<String> = Vec::new();
        let supported = pick_supported_config(&device, options.sample_rate, &mut fallback_notes)?;
        let sample_format = supported.sample_format();
        let requested_buffer_size = options.buffer_size.map(|n| {
            let (min, max) = match supported.buffer_size() {
                cpal::SupportedBufferSize::Range { min, max } => (Some(*min), Some(*max)),
                cpal::SupportedBufferSize::Unknown => (None, None),
            };
            clamp_buffer_size(n, min, max)
        });
        let mut config: StreamConfig = supported.into();
        if let Some(frames) = requested_buffer_size {
            config.buffer_size = cpal::BufferSize::Fixed(frames);
        }
        let mut chosen_rate = config.sample_rate;
        let mut chosen_channels = config.channels;
        let chosen_format = sample_format;

        let error_count = Arc::new(AtomicU64::new(0));
        let xruns = Arc::new(AtomicU64::new(0));
        let playback_delay_us = Arc::new(AtomicU64::new(0));
        let stream_last_error: Arc<std::sync::Mutex<Option<String>>> =
            Arc::new(std::sync::Mutex::new(None));
        let engine_panicked = Arc::new(AtomicBool::new(false));
        let shared = StreamShared {
            error_count: Arc::clone(&error_count),
            xruns: Arc::clone(&xruns),
            playback_delay_us: Arc::clone(&playback_delay_us),
            last_error: Arc::clone(&stream_last_error),
            engine_panicked: Arc::clone(&engine_panicked),
        };
        let build_once = |config: StreamConfig,
                          sample_format: SampleFormat,
                          sample_rate: u32|
         -> Result<(cpal::Stream, EngineChannels), AudioHostError> {
            // Live playback: delay lines grow on demand instead of
            // preallocating the worst case for every channel.
            let (engine, engine_channels) = AudioEngine::from_project_live(sample_rate, project);
            // CPAL moves the callback through several layers on stream
            // creation. Only move a pointer to the preallocated engine,
            // especially on Windows' small default main-thread stack.
            let engine = Box::new(engine);
            let stream = match sample_format {
                SampleFormat::F32 => build_stream::<f32>(&device, config, engine, shared.clone())?,
                SampleFormat::I16 => build_stream::<i16>(&device, config, engine, shared.clone())?,
                SampleFormat::U16 => build_stream::<u16>(&device, config, engine, shared.clone())?,
                SampleFormat::I32 => build_stream::<i32>(&device, config, engine, shared.clone())?,
                SampleFormat::I24 => {
                    build_stream::<cpal::I24>(&device, config, engine, shared.clone())?
                }
                SampleFormat::U24 => {
                    build_stream::<cpal::U24>(&device, config, engine, shared.clone())?
                }
                SampleFormat::U32 => build_stream::<u32>(&device, config, engine, shared.clone())?,
                SampleFormat::F64 => build_stream::<f64>(&device, config, engine, shared.clone())?,
                other => return Err(AudioHostError::UnsupportedSampleFormat(other)),
            };
            stream
                .play()
                .map_err(|e| AudioHostError::PlayStream(e.to_string()))?;
            Ok((stream, engine_channels))
        };

        let mut effective_buffer_size = requested_buffer_size;
        let mut last_error = None;
        let mut built = None;
        match build_once(config, chosen_format, chosen_rate) {
            Ok(pair) => built = Some(pair),
            Err(err) => {
                last_error = Some(err);
                if let Some(frames) = requested_buffer_size {
                    fallback_notes.push(format!(
                        "Requested buffer size of {frames} samples wasn't accepted by the driver; using the driver default."
                    ));
                    let mut fallback_config = config;
                    fallback_config.buffer_size = cpal::BufferSize::Default;
                    effective_buffer_size = None;
                    match build_once(fallback_config, chosen_format, chosen_rate) {
                        Ok(pair) => built = Some(pair),
                        Err(err) => last_error = Some(err),
                    }
                }
            }
        }
        if built.is_none()
            && let Some(want) = options.sample_rate
        {
            // The driver may reject the requested rate at stream-build time
            // (shared-mode mixer restrictions, hardware exclusive mode).
            let fallback = default_supported_config(&device)?;
            let fallback_format = fallback.sample_format();
            let fallback_config: StreamConfig = fallback.into();
            fallback_notes.push(format!(
                "Requested sample rate {want} Hz wasn't accepted by the driver; using {} Hz.",
                fallback_config.sample_rate
            ));
            effective_buffer_size = None;
            chosen_rate = fallback_config.sample_rate;
            chosen_channels = fallback_config.channels;
            match build_once(fallback_config, fallback_format, chosen_rate) {
                Ok(pair) => built = Some(pair),
                Err(err) => last_error = Some(err),
            }
        }
        let mut channel_fallback = false;
        if built.is_none() && chosen_channels > 2 {
            // Some drivers advertise a multichannel range they cannot open
            // in shared mode. Fall back to the narrowest stereo/default range
            // instead of leaving the user with no audio device at all.
            if let Some(fallback) = narrow_supported_config(&device, Some(chosen_rate)) {
                let fallback_format = fallback.sample_format();
                let fallback_config: StreamConfig = fallback.into();
                fallback_notes.push(format!(
                    "Could not open {} output channels; using {}. Higher hardware outputs are unavailable.",
                    chosen_channels, fallback_config.channels
                ));
                effective_buffer_size = None;
                chosen_rate = fallback_config.sample_rate;
                chosen_channels = fallback_config.channels;
                channel_fallback = true;
                match build_once(fallback_config, fallback_format, chosen_rate) {
                    Ok(pair) => built = Some(pair),
                    Err(err) => last_error = Some(err),
                }
            }
        }
        let Some((stream, engine_channels)) = built else {
            return Err(last_error
                .unwrap_or_else(|| AudioHostError::PlayStream("no output config".to_owned())));
        };

        Ok((
            Self {
                _stream: stream,
                host_id: resolved_host_id,
                sample_rate: chosen_rate,
                channels: chosen_channels,
                device_name: resolved_name,
                error_count,
                xruns,
                playback_delay_us,
                last_error: stream_last_error,
                engine_panicked,
                requested_buffer_size: effective_buffer_size,
                fallback_note: (!fallback_notes.is_empty()).then(|| fallback_notes.join(" ")),
                channel_fallback,
            },
            engine_channels,
        ))
    }

    /// The most recent stream error string reported by the driver, if
    /// any (see `last_error`).
    #[must_use]
    pub fn last_stream_error(&self) -> Option<String> {
        self.last_error.lock().ok().and_then(|slot| slot.clone())
    }

    /// Whether the engine panicked in the audio callback and the stream is
    /// now silent until the device is restarted.
    #[must_use]
    pub fn engine_panicked(&self) -> bool {
        self.engine_panicked.load(Ordering::Acquire)
    }
}

fn supported_stream_format(format: SampleFormat) -> bool {
    matches!(
        format,
        SampleFormat::F32
            | SampleFormat::I16
            | SampleFormat::U16
            | SampleFormat::I32
            | SampleFormat::I24
            | SampleFormat::U24
            | SampleFormat::U32
            | SampleFormat::F64
    )
}

fn default_supported_config(
    device: &cpal::Device,
) -> Result<cpal::SupportedStreamConfig, AudioHostError> {
    let supported = device
        .default_output_config()
        .map_err(|e| AudioHostError::Config(e.to_string()))?;
    if !supported_stream_format(supported.sample_format()) {
        let unsupported = supported.sample_format();
        return device
            .supported_output_configs()
            .map_err(|e| AudioHostError::Config(e.to_string()))?
            .filter(|range| {
                matches!(
                    range.sample_format(),
                    SampleFormat::F32 | SampleFormat::I32 | SampleFormat::I16
                )
            })
            .map(|range| {
                let rate = 48_000u32.clamp(range.min_sample_rate(), range.max_sample_rate());
                range.with_sample_rate(rate)
            })
            .min_by_key(|cfg| {
                config_rank(
                    cfg.channels(),
                    cfg.sample_format(),
                    cfg.sample_rate(),
                    48_000,
                )
            })
            .ok_or(AudioHostError::UnsupportedSampleFormat(unsupported));
    }
    // Open the device as wide as it supports (up to the mixer's 16 output
    // channels) so direct hardware outputs are available without reopening.
    let default_rate = supported.sample_rate();
    if supported.channels() < MAX_OUTPUT_CHANNELS as u16
        && let Some(wider) = device.supported_output_configs().ok().and_then(|ranges| {
            ranges
                .filter(|range| {
                    supported_stream_format(range.sample_format())
                        && range.channels() > supported.channels()
                        && range.min_sample_rate() <= default_rate
                        && default_rate <= range.max_sample_rate()
                })
                .min_by_key(|range| {
                    config_rank(
                        range.channels(),
                        range.sample_format(),
                        range.min_sample_rate(),
                        default_rate,
                    )
                })
        })
    {
        return Ok(wider.with_sample_rate(default_rate));
    }
    Ok(supported)
}

/// Ranking key for choosing a supported output config: stereo-or-wider
/// first, then the widest usable hardware output count (capped at 16
/// channels), then sample format, then closeness to the requested rate.
/// A mono F32 range must never win over stereo I32.
fn config_rank(
    channels: u16,
    format: SampleFormat,
    min_rate: u32,
    want: u32,
) -> (bool, u16, u8, u32) {
    let usable = channels.min(MAX_OUTPUT_CHANNELS as u16);
    (
        channels < 2,
        u16::MAX - usable,
        format_rank(format),
        min_rate.abs_diff(want),
    )
}

/// Picks a supported config for `want_rate`, preferring the widest
/// multichannel layout, falling back to the device default with a note when
/// the requested rate is unsupported.
fn pick_supported_config(
    device: &cpal::Device,
    want_rate: Option<u32>,
    fallback_notes: &mut Vec<String>,
) -> Result<cpal::SupportedStreamConfig, AudioHostError> {
    let Some(want) = want_rate else {
        return default_supported_config(device);
    };
    let picked = device
        .supported_output_configs()
        .map_err(|e| AudioHostError::Config(e.to_string()))?
        .filter(|range| {
            matches!(
                range.sample_format(),
                SampleFormat::F32 | SampleFormat::I32 | SampleFormat::I16
            ) && range.min_sample_rate() <= want
                && want <= range.max_sample_rate()
        })
        .min_by_key(|range| {
            config_rank(
                range.channels(),
                range.sample_format(),
                range.min_sample_rate(),
                want,
            )
        })
        .map(|range| range.with_sample_rate(want));
    match picked {
        Some(config) => Ok(config),
        None => {
            fallback_notes.push(format!(
                "Requested sample rate {want} Hz isn't supported; using the device default."
            ));
            default_supported_config(device)
        }
    }
}

/// Narrowest viable stereo/default configuration, used only when the driver
/// refuses to open the wider hardware-output layout.
fn narrow_supported_config(
    device: &cpal::Device,
    want_rate: Option<u32>,
) -> Option<cpal::SupportedStreamConfig> {
    let ranges = device.supported_output_configs().ok()?;
    let want = want_rate.unwrap_or(48_000);
    ranges
        .filter(|range| {
            matches!(
                range.sample_format(),
                SampleFormat::F32 | SampleFormat::I32 | SampleFormat::I16
            )
        })
        .map(|range| {
            let rate = want.clamp(range.min_sample_rate(), range.max_sample_rate());
            (range, rate)
        })
        .min_by_key(|(range, rate)| {
            (
                range.channels() < 2,
                range.channels().abs_diff(2),
                format_rank(range.sample_format()),
                rate.abs_diff(want),
            )
        })
        .map(|(range, rate)| range.with_sample_rate(rate))
        .or_else(|| device.default_output_config().ok())
}

/// Atomics shared between the stream callbacks and [`AudioHost`].
#[derive(Clone)]
struct StreamShared {
    error_count: Arc<AtomicU64>,
    xruns: Arc<AtomicU64>,
    playback_delay_us: Arc<AtomicU64>,
    last_error: Arc<std::sync::Mutex<Option<String>>>,
    engine_panicked: Arc<AtomicBool>,
}

/// Status text published when the engine panics inside the callback.
pub const ENGINE_PANIC_MESSAGE: &str =
    "the audio engine stopped after an internal error; restart the audio device";

/// Runs one output callback with a panic guard.
///
/// A panic must never unwind out of the driver callback: on CoreAudio and
/// ASIO the callback is entered from C, so unwinding aborts the whole app
/// (losing unsaved work), and on ALSA it silently kills the audio thread.
/// After the first panic `render` is never called again and the stream
/// outputs `silence` until it is rebuilt. Returns `true` only for the call
/// that caught the panic, so the caller can report it once.
fn render_guarded<T: Copy>(
    output: &mut [T],
    silence: T,
    panicked: &AtomicBool,
    render: impl FnOnce(&mut [T]),
) -> bool {
    if panicked.load(Ordering::Relaxed) {
        output.fill(silence);
        return false;
    }
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| render(&mut *output)));
    match caught {
        Ok(()) => false,
        Err(payload) => {
            output.fill(silence);
            panicked.store(true, Ordering::Release);
            // Dropping the payload frees it on this thread; this happens at
            // most once per stream, which beats aborting the process.
            drop(payload);
            true
        }
    }
}

fn build_stream<T>(
    device: &cpal::Device,
    config: StreamConfig,
    mut engine: Box<AudioEngine>,
    shared: StreamShared,
) -> Result<cpal::Stream, AudioHostError>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = config.channels as usize;
    let StreamShared {
        error_count,
        xruns,
        playback_delay_us,
        last_error,
        engine_panicked,
    } = shared;
    let data_error_count = Arc::clone(&error_count);
    let data_last_error = Arc::clone(&last_error);
    device
        .build_output_stream(
            config,
            move |data: &mut [T], info: &cpal::OutputCallbackInfo| {
                let timestamp = info.timestamp();
                let delay = timestamp.playback.duration_since(timestamp.callback);
                playback_delay_us.store(delay.as_micros() as u64, Ordering::Relaxed);
                let newly_panicked =
                    render_guarded(data, T::EQUILIBRIUM, &engine_panicked, |out| {
                        engine.render_interleaved_with(out, channels, T::from_sample);
                    });
                if newly_panicked {
                    // Never block the audio thread on the UI: skip the text
                    // if the UI happens to hold the lock; the counter and
                    // `engine_panicked` still report it.
                    if let Ok(mut slot) = data_last_error.try_lock() {
                        *slot = Some(ENGINE_PANIC_MESSAGE.to_owned());
                    }
                    data_error_count.fetch_add(1, Ordering::Relaxed);
                }
            },
            move |err| {
                if err.kind() == cpal::ErrorKind::Xrun {
                    xruns.fetch_add(1, Ordering::Relaxed);
                }
                error_count.fetch_add(1, Ordering::Relaxed);
                // Best-effort decode of the error text for the UI. Some
                // backends (ALSA) call this on the audio thread, so never
                // wait for the lock, and a poisoned lock must never panic.
                if let Ok(mut slot) = last_error.try_lock() {
                    *slot = Some(err.to_string());
                }
            },
            None,
        )
        .map_err(|e| AudioHostError::BuildStream(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cpal::Sample as _;

    #[test]
    fn a_panicking_render_outputs_silence_and_is_never_called_again() {
        let panicked = AtomicBool::new(false);
        let mut out = [0.5_f32; 8];
        let caught = render_guarded(&mut out, 0.0, &panicked, |buf| {
            buf[0] = 1.0;
            panic!("simulated engine panic");
        });
        assert!(caught, "the first panic is reported");
        assert!(panicked.load(Ordering::Acquire));
        assert_eq!(out, [0.0; 8], "partial output is replaced by silence");

        let mut calls = 0;
        let mut next = [0.5_f32; 8];
        let caught_again = render_guarded(&mut next, 0.0, &panicked, |_| calls += 1);
        assert!(!caught_again, "the panic is reported only once");
        assert_eq!(calls, 0, "a panicked engine is never rendered again");
        assert_eq!(next, [0.0; 8]);
    }

    #[test]
    fn a_healthy_render_is_untouched_and_uses_the_format_silence() {
        let panicked = AtomicBool::new(false);
        let mut out = [0_u16; 4];
        assert!(!render_guarded(
            &mut out,
            u16::EQUILIBRIUM,
            &panicked,
            |buf| {
                buf.fill(7);
            }
        ));
        assert_eq!(out, [7; 4]);
        assert!(!panicked.load(Ordering::Acquire));

        panicked.store(true, Ordering::Release);
        render_guarded(&mut out, u16::EQUILIBRIUM, &panicked, |_| {});
        assert_eq!(out, [u16::EQUILIBRIUM; 4], "unsigned silence is mid-scale");
    }

    #[test]
    fn stereo_beats_mono_even_with_a_preferred_sample_format() {
        let mono_f32 = config_rank(1, SampleFormat::F32, 48_000, 48_000);
        let stereo_i32 = config_rank(2, SampleFormat::I32, 48_000, 48_000);
        assert!(stereo_i32 < mono_f32, "{stereo_i32:?} < {mono_f32:?}");
    }

    #[test]
    fn wider_hardware_layouts_rank_ahead_of_stereo_up_to_the_mixer_limit() {
        let stereo_f32 = config_rank(2, SampleFormat::F32, 48_000, 48_000);
        let eight_i32 = config_rank(8, SampleFormat::I32, 48_000, 48_000);
        assert!(eight_i32 < stereo_f32, "{eight_i32:?} < {stereo_f32:?}");
        let sixteen = config_rank(16, SampleFormat::F32, 48_000, 48_000);
        let thirty_two = config_rank(32, SampleFormat::F32, 48_000, 48_000);
        assert_eq!(
            sixteen, thirty_two,
            "channel counts past the 16-channel mixer limit rank equally"
        );
    }

    #[test]
    fn buffer_size_clamps_to_safe_and_device_ranges() {
        assert_eq!(clamp_buffer_size(128, None, None), 128);
        assert_eq!(clamp_buffer_size(4, None, None), 16);
        assert_eq!(clamp_buffer_size(99_999, None, None), 8192);
        assert_eq!(clamp_buffer_size(64, Some(128), Some(512)), 128);
        assert_eq!(clamp_buffer_size(4096, Some(128), Some(512)), 512);
        // A degenerate device range still yields a sane window.
        assert_eq!(clamp_buffer_size(128, Some(1024), Some(64)), 1024);
    }
}
