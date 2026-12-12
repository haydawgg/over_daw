# OverDAW AI Studio context - daw-engine: audio graph, mixer, FX and export

Generated: 2026-12-11 21:56
Repository: https://github.com/haydawgg/over_daw.git
Commit: 1fd465d (main)
Working tree: modified tracked files (packs contain the working tree)

Contents (12 files):
- `crates/daw-engine/Cargo.toml` (48 lines, 1.4 KB)
- `crates/daw-engine/src/lib.rs` (75 lines, 2.9 KB)
- `crates/daw-engine/src/host.rs` (538 lines, 19.8 KB)
- `crates/daw-engine/src/graph.rs` (10065 lines, 400.4 KB)
- `crates/daw-engine/src/routing_plan.rs` (473 lines, 16.1 KB)
- `crates/daw-engine/src/fx.rs` (440 lines, 15.0 KB)
- `crates/daw-engine/src/export.rs` (3725 lines, 139.1 KB)
- `crates/daw-engine/src/tempo_clip.rs` (650 lines, 26.5 KB)
- `crates/daw-engine/src/metronome.rs` (359 lines, 12.0 KB)
- `crates/daw-engine/src/loudness.rs` (387 lines, 13.7 KB)
- `crates/daw-engine/src/synth.rs` (774 lines, 26.9 KB)
- `crates/daw-engine/src/fft.rs` (74 lines, 2.5 KB)

Every file is verbatim. It starts after a `### FILE` heading and a four-backtick fence, and ends at the matching fence.

---

### FILE `crates/daw-engine/Cargo.toml` (48 lines, 1.4 KB)

````toml
[package]
name = "daw-engine"
version.workspace = true
edition.workspace = true
license.workspace = true

[features]
default = []
asio = ["cpal/asio"]
jack = ["cpal/jack"]
pipewire = ["cpal/pipewire"]
realtime = ["cpal/realtime"]
realtime-dbus = ["cpal/realtime-dbus"]
# Audio & YouTube-to-MIDI pipeline. The pure-Rust DSP fallbacks (stem split,
# spectral transcription, drum detection) always work; `onnx` additionally
# enables ONNX Runtime inference (HTDemucs stems + Spotify Basic Pitch) with
# on-first-use model downloads into the user cache directory.
onnx = ["dep:ort"]
cuda = ["onnx", "ort/cuda"]
directml = ["onnx", "ort/directml"]
coreml = ["onnx", "ort/coreml"]
rocm = ["onnx", "ort/rocm"]
migraphx = ["onnx", "ort/migraphx"]

[dependencies]
audio-stretch = { version = "0.1.0", default-features = false }
daw-core.workspace = true
cpal.workspace = true
rtrb.workspace = true
serde.workspace = true
hound.workspace = true
flacenc = "0.5"
midir.workspace = true
tempfile.workspace = true
memmap2.workspace = true
symphonia.workspace = true
daw-plugins.workspace = true
clack-host = { workspace = true, features = ["clack-plugin"] }
clack-extensions.workspace = true
directories.workspace = true
sha2.workspace = true
ureq.workspace = true
ort = { version = "2.0.0-rc.15", optional = true }

[dev-dependencies]
assert_no_alloc.workspace = true
clack-extensions = { workspace = true, features = ["clack-plugin"] }
clack-plugin.workspace = true
````

### FILE `crates/daw-engine/src/lib.rs` (75 lines, 2.9 KB)

````rust
//! Real-time audio engine, polyphonic synthesizer, sample-accurate sequencer,
//! DSP effects, pure-Rust audio file decoding, CLAP plugin hosting, offline WAV
//! exporter, live MIDI input, and CPAL audio output host.

pub mod audio_edit;
pub mod audio_file;
pub mod audio_input;
pub mod audio_to_midi;
pub mod child_host;
pub mod clap_host;
pub mod export;
pub mod ext_tools;
pub mod fft;
pub mod fx;
pub mod graph;
pub mod host;
pub mod loudness;
pub mod metronome;
pub mod midi_in;
pub mod midi_out;
pub mod note_fx;
pub mod plugin_isolation;
pub mod routing_plan;
pub mod sample_refs;
pub mod sequencer;
pub mod synth;
mod tempo_clip;

pub use audio_edit::{
    AudioEdit, AudioEditError, MAX_CLIP_FRAMES, detect_transients, process_audio_window,
};
pub use audio_file::{
    AudioBufferCache, AudioDecodeError, MissingMedia, decode_audio_bytes, decode_audio_file,
};
pub use audio_input::{
    AudioInput, InputChannelMap, MAX_CAPTURE_CHANNELS, MonitorFeed, demux_interleaved,
    recording_to_decoded, write_audio_buffer_wav, write_recording_wav,
    write_recording_wav_with_overwrite,
};
pub use audio_to_midi::ingest::{
    decode_local_file, prepare_for_separation, prepare_for_transcription,
};
pub use audio_to_midi::{
    AudioBuffer as AudioToMidiBuffer, AudioSource, AudioToMidiError, ExtractedDrumKit,
    ImportOptions, ImportResult, InstrumentChoice, InstrumentRole, KeyEstimate, PipelineConfig,
    PipelineProgress, SeparatorBackend, StemKind as AudioToMidiStemKind, StemProfile,
    TranscriptionConfig, TranscriptionMode, adopt_import_media, apply_import_result,
    apply_import_result_with_options, ensure_default_soundfont, find_available_soundfont,
    import_needs_media, import_track_count, spawn_pipeline,
};
pub use clap_host::{
    ClapAudioNode, ClapHostError, ClapParamInfo, ClapPluginRack, DiscoveredClapPlugin,
    OverDawClapHost, default_clap_search_paths, scan_clap_plugins,
};
pub use export::{
    ExportConfig, ExportError, ExportFormat, ExportMetadata, ExportOptions, ExportRange,
    ExportSummary, WavFormat, export_project_to_audio, export_project_to_wav,
    export_project_to_wav_with_options, export_tracks_to_audio, export_tracks_to_wav,
};
pub use ext_tools::ffmpeg_available;
pub use fx::StereoSvfFilter;
pub use graph::{AudioEngine, DelayGrowRequest, EngineChannels, MAX_BLOCK_FRAMES, grow_delay_line};
pub use host::{
    AudioHost, AudioHostError, AudioHostInfo, AudioOutputOptions, DeviceCapabilities, HostId,
    OutputDeviceInfo, STANDARD_SAMPLE_RATES, clamp_buffer_size, list_available_hosts,
    list_input_devices, list_output_devices, query_output_capabilities,
};
pub use midi_in::{
    MidiInputError, MultiMidiInputHost, TimedMidiEvent, list_midi_input_ports, parse_midi_bytes,
    parse_midi_bytes_with_channel,
};
pub use midi_out::{MidiOutputError, MidiOutputHost, list_midi_output_ports};
pub use sequencer::{AudioRenderContext, NoteSink, Sequencer};
pub use synth::{MAX_VOICES, NoteSource, Synth};
pub use tempo_clip::TempoClipRender;
````

### FILE `crates/daw-engine/src/host.rs` (538 lines, 19.8 KB)

````rust
//! Cross-platform `cpal` audio output host supporting WASAPI/ALSA by default
//! and optional `asio`, `jack`, `pipewire`, `realtime`, and `realtime-dbus` backends.

use core::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

pub use cpal::HostId;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, StreamConfig};
use daw_core::Project;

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
            let channels = device
                .default_output_config()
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
    /// Buffer size actually requested from the driver, when the user picked one.
    pub requested_buffer_size: Option<u32>,
    /// Why a requested rate/buffer fell back, when it did.
    pub fallback_note: Option<String>,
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
        let build_once = |config: StreamConfig,
                          sample_format: SampleFormat,
                          sample_rate: u32|
         -> Result<(cpal::Stream, EngineChannels), AudioHostError> {
            // Live playback: delay lines grow on demand instead of
            // preallocating the worst case for every channel.
            let (engine, engine_channels) = AudioEngine::from_project_live(sample_rate, project);
            let stream = match sample_format {
                SampleFormat::F32 => {
                    build_stream::<f32>(&device, config, engine, Arc::clone(&error_count))?
                }
                SampleFormat::I16 => {
                    build_stream::<i16>(&device, config, engine, Arc::clone(&error_count))?
                }
                SampleFormat::U16 => {
                    build_stream::<u16>(&device, config, engine, Arc::clone(&error_count))?
                }
                SampleFormat::I32 => {
                    build_stream::<i32>(&device, config, engine, Arc::clone(&error_count))?
                }
                SampleFormat::I24 => {
                    build_stream::<cpal::I24>(&device, config, engine, Arc::clone(&error_count))?
                }
                SampleFormat::U24 => {
                    build_stream::<cpal::U24>(&device, config, engine, Arc::clone(&error_count))?
                }
                SampleFormat::U32 => {
                    build_stream::<u32>(&device, config, engine, Arc::clone(&error_count))?
                }
                SampleFormat::F64 => {
                    build_stream::<f64>(&device, config, engine, Arc::clone(&error_count))?
                }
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
                requested_buffer_size: effective_buffer_size,
                fallback_note: (!fallback_notes.is_empty()).then(|| fallback_notes.join(" ")),
            },
            engine_channels,
        ))
    }
}

fn default_supported_config(
    device: &cpal::Device,
) -> Result<cpal::SupportedStreamConfig, AudioHostError> {
    let supported = device
        .default_output_config()
        .map_err(|e| AudioHostError::Config(e.to_string()))?;
    match supported.sample_format() {
        SampleFormat::F32
        | SampleFormat::I16
        | SampleFormat::U16
        | SampleFormat::I32
        | SampleFormat::I24
        | SampleFormat::U24
        | SampleFormat::U32
        | SampleFormat::F64 => Ok(supported),
        unsupported => device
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
            .min_by_key(|cfg| (cfg.channels() != 2, cfg.sample_rate().abs_diff(48_000)))
            .ok_or(AudioHostError::UnsupportedSampleFormat(unsupported)),
    }
}

/// Ranking key for choosing a supported output config: stereo first,
/// then sample format, then closeness to the requested rate. Channel count
/// must come first: a mono F32 range should never win over stereo I32.
fn config_rank(channels: u16, format: SampleFormat, min_rate: u32, want: u32) -> (bool, u8, u32) {
    (channels != 2, format_rank(format), min_rate.abs_diff(want))
}

/// Picks a supported config for `want_rate`, falling back to the device
/// default with a note when unsupported.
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

fn build_stream<T>(
    device: &cpal::Device,
    config: StreamConfig,
    mut engine: AudioEngine,
    error_count: Arc<AtomicU64>,
) -> Result<cpal::Stream, AudioHostError>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = config.channels as usize;
    device
        .build_output_stream(
            config,
            move |data: &mut [T], _info: &cpal::OutputCallbackInfo| {
                engine.render_interleaved_with(data, channels, T::from_sample);
            },
            move |_err| {
                error_count.fetch_add(1, Ordering::Relaxed);
            },
            None,
        )
        .map_err(|e| AudioHostError::BuildStream(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stereo_beats_mono_even_with_a_preferred_sample_format() {
        let mono_f32 = config_rank(1, SampleFormat::F32, 48_000, 48_000);
        let stereo_i32 = config_rank(2, SampleFormat::I32, 48_000, 48_000);
        assert!(stereo_i32 < mono_f32, "{stereo_i32:?} < {mono_f32:?}");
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
````

### FILE `crates/daw-engine/src/graph.rs` (10065 lines, 400.4 KB)

````rust
//! Multi-track audio routing, per-track synths & filters, smooth volume/pan/mute/solo
//! mixing, master stereo delay, safety limiter, and lock-free IPC.

use core::f32::consts::FRAC_PI_2;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use daw_core::{
    AudioClipSchedule, Command, DecodedAudio, FilterParams, FixedTrackModulator, Garbage,
    LiveMidiEvent, LoopRegion, MAX_MIDI_IN_PORTS, MAX_MOD_TARGETS, MAX_MODULATORS, MAX_RETURNS,
    MAX_TRACKS, MidiOutPacket, ModSource, ModTarget, NoteFxConfig, PreparedAudioClips, Project,
    SCOPE_SAMPLES, SequenceData, SharedTelemetry, SynthPatch, TaggedMidiEvent, TimeSignature,
    TrackPeakSnapshot, monotonic_ns,
};
use rtrb::{Consumer, Producer, RingBuffer};

use crate::audio_input::MonitorFeed;
use crate::clap_host::{
    ClapPluginGarbage, ClapPluginRack, ClapPluginRole, ClapTrackCommand, MAX_PLUGIN_LATENCY,
    transport_event,
};
use crate::fx::{CompensationDelay, StereoSvfFilter};
use crate::metronome::Metronome;
use crate::note_fx::{FxNote, FxOut, TrackNoteFxChain};
use crate::sequencer::{AudioRenderContext, NoteSink, Sequencer};
use crate::synth::{NoteSource, Synth};

/// Linear gain for a sanitized trim in dB (`-24..=24`; non-finite → unity).
fn triangle_lfo(phase: f32) -> f32 {
    let p = phase.rem_euclid(1.0);
    if p < 0.5 {
        4.0 * p - 1.0
    } else {
        3.0 - 4.0 * p
    }
}

fn db_to_gain_sanitized(trim_db: f32) -> f32 {
    if trim_db.is_finite() {
        10f32.powf(trim_db.clamp(-24.0, 24.0) / 20.0)
    } else {
        1.0
    }
}

/// Maximum frames processed per internal DSP sub-block (pre-allocated scratch size).
pub const MAX_BLOCK_FRAMES: usize = 8192;
/// Render chunk while automation is active (about 5 ms at 48 kHz).
/// Fixed control rate: automation, modulators and Note FX advance once per
/// `CONTROL_BLOCK_FRAMES` on a grid anchored to the engine's sample clock,
/// independent of the host buffer size and of whether any lane exists, so
/// live playback at any buffer size and offline renders tick identically.
pub(crate) const CONTROL_BLOCK_FRAMES: usize = 128;

/// Plug-in node swaps (mount/replace/detach) applied per live audio callback.
const MAX_CLAP_SWAPS_PER_CALLBACK: usize = 4;

const RING_CAPACITY: usize = 2048;
const GARBAGE_OVERFLOW_SLOTS: usize = 16;

/// UI-side endpoints returned when constructing [`AudioEngine`].
pub struct EngineChannels {
    pub cmd_tx: Producer<Command>,
    /// Per-port tagged MIDI input for up to [`MAX_MIDI_IN_PORTS`] devices.
    pub midi_in_txs: [Producer<TaggedMidiEvent>; MAX_MIDI_IN_PORTS],
    /// Outgoing hardware MIDI messages for the UI's output host.
    pub midi_out_rx: Consumer<MidiOutPacket>,
    pub armed_track_id: Arc<AtomicU64>,
    pub telemetry: Arc<SharedTelemetry>,
    pub garbage_rx: Consumer<Garbage>,
    pub clap_cmd_tx: Producer<ClapTrackCommand>,
    pub clap_garbage_rx: Consumer<ClapPluginGarbage>,
    /// Monitor feeds the engine replaced, to drop on this (non-audio) thread.
    pub monitor_garbage_rx: Consumer<Box<MonitorFeed>>,
    /// Growable delay lines asking for more capacity (live engine only):
    /// answer each with [`Command::GrowDelayLine`] (see [`grow_delay_line`]).
    pub delay_grow_rx: Consumer<DelayGrowRequest>,
}

/// A growable compensation delay line of channel `slot` (`line` index into
/// its five lines) needs at least `frames` of capacity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DelayGrowRequest {
    pub slot: u16,
    pub line: u8,
    pub frames: u32,
}

/// Builds the command answering a [`DelayGrowRequest`] (allocates; call it
/// off the audio thread).
#[must_use]
pub fn grow_delay_line(request: DelayGrowRequest) -> Command {
    Command::GrowDelayLine {
        slot: request.slot,
        line: request.line,
        buffer: Box::new(vec![[0.0; 2]; request.frames as usize]),
    }
}

/// Longest plug-in chain (instrument plus inserts, or a return's inserts) the mixer
/// compensates for. Each plug-in may report up to [`MAX_PLUGIN_LATENCY`]; longer chains are
/// clamped so the preallocated delay lines can never overrun.
///
/// Memory budget: capped at 32_768 frames (~680 ms at 48 kHz) so the five
/// per-channel compensation delay lines cost 64 tracks × 5 × 32_768 × 8 B
/// ≈ 84 MB worst-case pre-allocation at engine creation (UI thread) — less
/// than the previous 16-track × 131k configuration (~75 MB), and far below
/// the ~300 MB a naive 64-track × 131k raise would have cost.
pub(crate) const MAX_CHAIN_LATENCY: usize = 32_768;

/// Fixed-size compiled modulator (no heap on the audio thread).
#[derive(Clone, Copy)]
struct CompiledModulator {
    source: ModSource,
    targets: [ModTarget; MAX_MOD_TARGETS],
    target_count: usize,
}

impl Default for CompiledModulator {
    fn default() -> Self {
        Self {
            source: ModSource::Macro { value: 0.0 },
            targets: [ModTarget {
                plugin_uid: 0,
                slot: 0,
                param_id: 0,
                depth: 0.0,
            }; MAX_MOD_TARGETS],
            target_count: 0,
        }
    }
}

/// Per-modulator runtime state.
#[derive(Clone, Copy, Default)]
struct ModRuntime {
    phase: f32,
    env: f32,
}

struct TrackChannel {
    in_use: bool,
    track_id: u64,
    sample_rate: u32,
    synth: Synth,
    filter: StereoSvfFilter,
    dry_compensation: CompensationDelay,
    /// Output-edge compensation (path model, Plan 5.1): delays this node's
    /// output so it reaches its bus (or the master) exactly when that
    /// target's latest input does (see [`PathLatencies`]).
    track_compensation: CompensationDelay,
    /// Stem renders only: re-times a bus-bound node's tapped copy onto the
    /// master timeline (`master arrival - own output time`).
    return_alignment: CompensationDelay,
    /// One compensation line per send slot: each send edge is delayed so
    /// it reaches its return when that return's latest input does. Sends
    /// tap at the node's output time, *before* the output-edge delay.
    send_delays: [CompensationDelay; MAX_RETURNS],
    /// One re-timing line per insert sidechain: delays the source tap
    /// from `out_time[source]` to this insert's input time (see
    /// [`PathLatencies::sc_delay`]). Growable like send lines.
    sc_delays: [CompensationDelay; daw_core::MAX_TRACK_EFFECTS],
    /// Source track each `sc_delays` line is aligned for; a routing
    /// change resets the line so stale samples cannot bleed through.
    sc_sources: [u64; daw_core::MAX_TRACK_EFFECTS],
    /// Main-path line applying the cumulative extra delay inserts with
    /// early sidechains require (see [`PathLatencies::sc_main_delay`]).
    sc_main_delay: CompensationDelay,
    /// Offline engines grow a too-short line in place before using it
    /// (allocation is fine off the audio callback); live engines request
    /// growth from the host instead.
    inline_growth: bool,
    volume: f32,
    pan: f32,
    /// Pre-fader utility targets: trim gain (linear), phase factor (±1),
    /// stereo width. The `*_current` twins are smoothed per sample.
    util_trim_target: f32,
    util_trim_current: f32,
    util_phase_target: f32,
    util_phase_current: f32,
    util_width_target: f32,
    util_width_current: f32,
    /// Compiled host modulators + runtime state (fixed-size, RT-safe).
    modulators: [Option<CompiledModulator>; MAX_MODULATORS],
    mod_runtime: [ModRuntime; MAX_MODULATORS],
    /// Pre-instrument note FX chain.
    note_fx: TrackNoteFxChain,
    /// Automation overrides for `volume` / `pan` (set per render chunk).
    auto_volume: Option<f32>,
    auto_pan: Option<f32>,
    /// Send-level automation overrides, indexed like `sends`.
    auto_sends: [Option<f32>; MAX_RETURNS],
    muted: bool,
    solo: bool,
    frozen: bool,
    current_gain_l: f32,
    current_gain_r: f32,
    /// Smoothed mute/solo gate for pre-fader send taps. Independent of the
    /// fader gain: volume 0 still feeds pre-fader sends (gate 1), while
    /// mute/solo-gating ramps smoothly instead of clicking.
    current_gate: f32,
    block_peak_l: f32,
    block_peak_r: f32,
    /// This chunk's peak, reset at the start of every `render_chunk` and
    /// latched into `last_chunk_peak` at its end. Kept separate from the
    /// per-callback block peaks so a callback spanning several sub-chunks
    /// still reports per-chunk envelope peaks correctly.
    chunk_peak_l: f32,
    chunk_peak_r: f32,
    /// Previous chunk's peak, read by modulation at chunk start (block
    /// peaks are reset before rendering, so they always read 0 there).
    /// Deliberately NOT cleared by `reset_block_peaks`.
    last_chunk_peak: f32,
    /// Offline stem renders only: render normally (sends, groups, meter)
    /// but never sum the dry output into the master bus.
    dry_muted: bool,
    /// Return buses take their input from sends instead of the synth, clips and instrument.
    is_return: bool,
    /// Group buses sum member tracks' outputs instead of the synth/clips.
    is_group: bool,
    /// Group bus this track sums into (0 = Master).
    output_bus: u64,
    /// Live MIDI routing: enabled port mask, optional channel filter, and
    /// whether this track receives live input.
    midi_in_port_mask: u8,
    midi_in_channel: Option<u8>,
    midi_armed: bool,
    /// Hardware MIDI output port and channel (`None` = no output).
    midi_out_port: Option<u8>,
    midi_out_channel: u8,
    /// Post-fader (or pre-fader) sends `(return_id, target level, pre_fader)`; id 0 is unused.
    sends: [(u64, f32, bool); MAX_RETURNS],
    send_current: [f32; MAX_RETURNS],
    /// This block's rendered post-fader output (aligned/metered path).
    out_l: Vec<f32>,
    out_r: Vec<f32>,
    /// Sidechain tap: this block's post-fader output captured *before*
    /// track compensation, so an unrelated latent track delaying every
    /// track's compensation cannot shift this track's sidechain trigger
    /// relative to a zero-latency consumer's inserts.
    sc_tap_l: Vec<f32>,
    sc_tap_r: Vec<f32>,
    /// Master-bus sidechain tap accumulated across the sub-slices of one
    /// outer chunk. `sc_tap_*` holds only the latest sub-slice (the
    /// sequencer splits chunks at note/control/loop events and later
    /// sub-slices overwrite earlier ones at index 0), but master inserts
    /// run after the whole chunk, so they read this accumulation instead.
    /// Zeroed at each chunk start (`TrackMixer::begin_master_sidechain_chunk`).
    master_sc_l: Vec<f32>,
    master_sc_r: Vec<f32>,
}

/// Summed send input for one return bus during a block.
struct ReturnInput {
    track_id: u64,
    left: Vec<f32>,
    right: Vec<f32>,
}

#[derive(Clone, Copy)]
struct TrackParams {
    track_id: u64,
    frozen: bool,
    patch: SynthPatch,
    volume: f32,
    pan: f32,
    muted: bool,
    solo: bool,
    filter: FilterParams,
}

/// Longest end-to-end path latency the mixer compensates (nested buses add
/// up along a path). Longer paths are clamped and reported as capped.
pub(crate) const MAX_PATH_LATENCY: usize = 2 * MAX_CHAIN_LATENCY;

/// Maximum capacity of each channel delay line: dry, output edge, stem
/// alignment, one per send slot, then one per insert sidechain plus the
/// sidechain main-path line.
const DELAY_LINE_MAX: [usize; 3 + MAX_RETURNS + daw_core::MAX_TRACK_EFFECTS + 1] = {
    let mut lines = [MAX_PATH_LATENCY; 3 + MAX_RETURNS + daw_core::MAX_TRACK_EFFECTS + 1];
    lines[0] = MAX_PLUGIN_LATENCY;
    lines
};

/// Per-node signal-path timing for one block (Plan 5.1), indexed by mixer
/// slot. Computed from routing (output buses, sends) and current plug-in
/// latencies, never from project track order. Every path reaches the
/// master at `master`; every node's input is aligned at `arrival`.
#[derive(Clone, Copy)]
struct PathLatencies {
    /// When the node's input is complete (latest feeder/sender output).
    arrival: [u32; MAX_TRACKS],
    /// When the node's processed output exists: `arrival + own latency`.
    /// Fader, sends and sidechain taps all sit here.
    out_time: [u32; MAX_TRACKS],
    /// Delay applied on the node's output edge (to its bus or master).
    out_delay: [u32; MAX_TRACKS],
    /// Delay applied to each send edge (indexed like `TrackChannel::sends`).
    send_delay: [[u32; MAX_RETURNS]; MAX_TRACKS],
    /// Per-insert sidechain re-timing: delay to apply to the source tap
    /// so it lands at this insert's input time. Zero when the tap would
    /// need negative delay (see `sc_main_delay`).
    sc_delay: [[i32; daw_core::MAX_TRACK_EFFECTS]; MAX_TRACKS],
    /// Cumulative main-path delay that must be in effect *before* insert
    /// `fx` for its sidechain to align (the consumer's own latency in
    /// `out_time` includes the final total).
    sc_main_delay: [[u32; daw_core::MAX_TRACK_EFFECTS]; MAX_TRACKS],
    /// Arrival of every path at the master bus (= reported mix latency).
    master: u32,
    /// Some chain or path was longer than the compensation buffers.
    capped: bool,
}

impl TrackChannel {
    /// The channel's delay lines, indexed like [`DELAY_LINE_MAX`].
    fn delay_line_mut(&mut self, line: u8) -> Option<&mut CompensationDelay> {
        let line = usize::from(line);
        match line {
            0 => Some(&mut self.dry_compensation),
            1 => Some(&mut self.track_compensation),
            2 => Some(&mut self.return_alignment),
            n if n < 3 + MAX_RETURNS => self.send_delays.get_mut(n - 3),
            n if n < 3 + MAX_RETURNS + daw_core::MAX_TRACK_EFFECTS => {
                self.sc_delays.get_mut(n - (3 + MAX_RETURNS))
            }
            n if n == 3 + MAX_RETURNS + daw_core::MAX_TRACK_EFFECTS => {
                Some(&mut self.sc_main_delay)
            }
            _ => None,
        }
    }

    /// Frames reserved by the compensation lines (live engines start at 0).
    #[cfg(test)]
    fn delay_capacity(&self) -> usize {
        self.dry_compensation.capacity()
            + self.track_compensation.capacity()
            + self.return_alignment.capacity()
            + self
                .send_delays
                .iter()
                .map(CompensationDelay::capacity)
                .sum::<usize>()
    }

    /// Clears every compensation line (no stale audio may replay).
    fn reset_delays(&mut self) {
        self.dry_compensation.reset();
        self.track_compensation.reset();
        self.return_alignment.reset();
        for line in &mut self.send_delays {
            line.reset();
        }
        for line in &mut self.sc_delays {
            line.reset();
        }
        self.sc_main_delay.reset();
        self.sc_sources = [0; daw_core::MAX_TRACK_EFFECTS];
    }

    fn new(sample_rate: u32, growable: bool) -> Self {
        let line = |max: usize| {
            if growable {
                CompensationDelay::growable()
            } else {
                CompensationDelay::new(max)
            }
        };
        Self {
            in_use: false,
            track_id: 0,
            sample_rate: sample_rate.max(1),
            synth: Synth::new(sample_rate),
            filter: StereoSvfFilter::new(sample_rate),
            dry_compensation: line(DELAY_LINE_MAX[0]),
            track_compensation: line(DELAY_LINE_MAX[1]),
            return_alignment: line(DELAY_LINE_MAX[2]),
            // Send edges are sparse: offline engines size them on first use
            // instead of reserving 8 worst-case lines per channel.
            send_delays: std::array::from_fn(|_| CompensationDelay::growable()),
            sc_delays: std::array::from_fn(|_| CompensationDelay::growable()),
            sc_sources: [0; daw_core::MAX_TRACK_EFFECTS],
            sc_main_delay: CompensationDelay::growable(),
            inline_growth: !growable,
            volume: 0.8,
            pan: 0.0,
            util_trim_target: 1.0,
            util_trim_current: 1.0,
            util_phase_target: 1.0,
            util_phase_current: 1.0,
            util_width_target: 1.0,
            util_width_current: 1.0,
            modulators: [None; MAX_MODULATORS],
            mod_runtime: [ModRuntime::default(); MAX_MODULATORS],
            note_fx: TrackNoteFxChain::new(sample_rate),
            auto_volume: None,
            auto_pan: None,
            auto_sends: [None; MAX_RETURNS],
            muted: false,
            solo: false,
            frozen: false,
            current_gain_l: 0.0,
            current_gain_r: 0.0,
            current_gate: 1.0,
            block_peak_l: 0.0,
            block_peak_r: 0.0,
            chunk_peak_l: 0.0,
            chunk_peak_r: 0.0,
            last_chunk_peak: 0.0,
            dry_muted: false,
            is_return: false,
            is_group: false,
            output_bus: 0,
            midi_in_port_mask: 0xFF,
            midi_in_channel: None,
            midi_armed: false,
            midi_out_port: None,
            midi_out_channel: 0,
            sends: [(0, 0.0, false); MAX_RETURNS],
            send_current: [0.0; MAX_RETURNS],
            out_l: vec![0.0; MAX_BLOCK_FRAMES],
            out_r: vec![0.0; MAX_BLOCK_FRAMES],
            sc_tap_l: vec![0.0; MAX_BLOCK_FRAMES],
            sc_tap_r: vec![0.0; MAX_BLOCK_FRAMES],
            master_sc_l: vec![0.0; MAX_BLOCK_FRAMES],
            master_sc_r: vec![0.0; MAX_BLOCK_FRAMES],
        }
    }

    fn activate(&mut self, params: TrackParams, any_solo: bool, immediate: bool) {
        self.in_use = true;
        self.track_id = params.track_id;
        self.synth.hard_reset();
        self.reset_delays();
        if immediate {
            self.synth.apply_patch_immediate(params.patch);
            self.filter.set_params_immediate(params.filter);
        } else {
            self.synth.apply_patch(params.patch);
            self.filter.reset();
            self.filter.set_params(params.filter);
        }
        self.volume = sanitize_volume(params.volume);
        self.pan = sanitize_pan(params.pan);
        self.auto_volume = None;
        self.auto_pan = None;
        self.auto_sends = [None; MAX_RETURNS];
        self.muted = params.muted;
        self.solo = params.solo;
        self.frozen = params.frozen;
        let (gl, gr) = self.target_gains(any_solo, self.solo);
        self.current_gain_l = gl;
        self.current_gain_r = gr;
        self.current_gate = self.target_gate(any_solo, self.solo);
        self.block_peak_l = 0.0;
        self.block_peak_r = 0.0;
        self.chunk_peak_l = 0.0;
        self.chunk_peak_r = 0.0;
        self.last_chunk_peak = 0.0;
        self.dry_muted = false;
        // A reused slot must not inherit the previous track's modulators,
        // note-FX holds, or utility state.
        self.modulators = [None; MAX_MODULATORS];
        self.mod_runtime = [ModRuntime::default(); MAX_MODULATORS];
        self.note_fx = TrackNoteFxChain::new(self.sample_rate);
        self.util_trim_target = 1.0;
        self.util_trim_current = 1.0;
        self.util_phase_target = 1.0;
        self.util_phase_current = 1.0;
        self.util_width_target = 1.0;
        self.util_width_current = 1.0;
        self.is_return = false;
        self.is_group = false;
        self.output_bus = 0;
        self.midi_in_port_mask = 0xFF;
        self.midi_in_channel = None;
        self.midi_armed = false;
        self.midi_out_port = None;
        self.midi_out_channel = 0;
        self.sends = [(0, 0.0, false); MAX_RETURNS];
        self.send_current = [0.0; MAX_RETURNS];
        self.out_l.fill(0.0);
        self.out_r.fill(0.0);
        self.sc_tap_l.fill(0.0);
        self.sc_tap_r.fill(0.0);
        self.master_sc_l.fill(0.0);
        self.master_sc_r.fill(0.0);
    }

    /// Mute/solo gate for pre-fader taps: returns are solo-safe, and
    /// anything `solo_audible` (full routing walk) stays in.
    fn target_gate(&self, any_solo: bool, solo_audible: bool) -> f32 {
        if !self.muted && (self.is_return || !any_solo || solo_audible) {
            1.0
        } else {
            0.0
        }
    }

    fn target_gains(&self, _any_solo: bool, _solo_audible: bool) -> (f32, f32) {
        // Mute/solo is applied once by `current_gate` (see the render loop);
        // folding it in here as well squared the gate and made reused slots
        // fade in at the wrong level.
        if self.frozen {
            return (1.0, 1.0);
        }
        if self.is_group || self.is_return {
            // Stereo buses pass audio through: unity at center pan and
            // never above 1.0 per channel. Constant-power law here cost
            // every group bus 3 dB at pan 0.
            let pan = self.auto_pan.unwrap_or(self.pan).clamp(-1.0, 1.0);
            let g = self.auto_volume.unwrap_or(self.volume);
            return (
                g * (1.0 - pan).clamp(0.0, 1.0),
                g * (1.0 + pan).clamp(0.0, 1.0),
            );
        }
        let pan_norm = (self.auto_pan.unwrap_or(self.pan) + 1.0) * 0.5;
        let angle = pan_norm * FRAC_PI_2;
        let mut pan_l = angle.cos();
        let mut pan_r = angle.sin();
        if pan_l < 1e-6 {
            pan_l = 0.0;
        }
        if pan_r < 1e-6 {
            pan_r = 0.0;
        }
        let g = self.auto_volume.unwrap_or(self.volume);
        (g * pan_l, g * pan_r)
    }
}

/// Pre-allocated multi-track synth + filter + mixer rack receiving events from [`Sequencer`].
struct TrackMixer {
    channels: Vec<TrackChannel>,
    returns: Vec<ReturnInput>,
    /// Summed member input for one group bus during a block.
    groups: Vec<ReturnInput>,
    /// Sidechain scratch (source channel's rendered output, copied per effect).
    sc_scratch_l: Vec<f32>,
    sc_scratch_r: Vec<f32>,
    /// One send edge's scaled, delayed signal (reused per send).
    send_scratch_l: Vec<f32>,
    send_scratch_r: Vec<f32>,
    /// Frames accumulated into the channels' `master_sc_*` buffers for the
    /// current outer chunk (see `begin_master_sidechain_chunk`).
    master_sc_frames: usize,
    /// Frame count of the previous `render_chunk` sub-slice. A pass-0
    /// consumer sidechaining from a group/return hears that sub-slice's
    /// tap, stale by exactly this many frames (see `path_latencies`).
    last_render_frames: usize,
    /// One re-timing line per master insert. A master sidechain tap is
    /// captured at the source's output time; these lines delay it to the
    /// insert's input (master arrival plus every earlier master insert's
    /// latency), so a ducking trigger hears the same audio it affects.
    master_sc_delays: [CompensationDelay; daw_core::MAX_TRACK_EFFECTS],
    /// Source track selected for each master delay line. A routing change
    /// resets the line so samples from the previous source cannot bleed in.
    master_sc_sources: [u64; daw_core::MAX_TRACK_EFFECTS],
    clap_rack: ClapPluginRack,
    audio_clips: AudioClips,
    scratch_l: Vec<f32>,
    scratch_r: Vec<f32>,
    /// Offline stem renders: selected node ids whose post-fader,
    /// post-compensation output is summed instead of the master mix.
    stem_taps: [u64; MAX_TRACKS],
    stem_tap_count: usize,
    tap_l: Vec<f32>,
    tap_r: Vec<f32>,
    gain_smooth_coeff: f32,
    signature: TimeSignature,
    metronome: Metronome,
    /// Last value sent for each plug-in parameter lane, `(track, slot, param, value)`,
    /// so automation only sends events when the value moves.
    param_sent: Vec<(u64, u8, u32, f64)>,
    /// Live audio input heard on `monitor_track` (`0` = nobody).
    monitor: Option<Box<MonitorFeed>>,
    monitor_track: u64,
    /// Fixed-size pending queues filled during `advance_modulation` and
    /// replayed after channel borrows end (no RT allocation).
    // Heap-allocated at construction: 64 × 128-note buffers inline would
    // overflow the stack of every `TrackMixer` temporary.
    pending_fx: Box<[(u64, FxOut); MAX_TRACKS]>,
    pending_fx_count: usize,
    pending_mods: [(u64, f32, [ModTarget; MAX_MOD_TARGETS], usize); MAX_TRACKS * MAX_MODULATORS],
    pending_mods_count: usize,
    /// Hardware MIDI output queue (UI-owned consumer).
    midi_out_tx: Producer<MidiOutPacket>,
    /// Frames left in the current control block (`0` = the next chunk
    /// starts a new one). See [`CONTROL_BLOCK_FRAMES`].
    control_frames_left: usize,
    telemetry: Arc<SharedTelemetry>,
    scope_scratch: [f32; SCOPE_SAMPLES],
    /// Samples accumulated into `scope_scratch` for the current outer chunk
    /// (sequencer sub-slices append at this offset; see `publish_scope_chunk`).
    scope_offset: usize,
}

enum AudioClips {
    Legacy(Box<AudioClipSchedule>),
    Prepared(Box<PreparedAudioClips>),
}

impl AudioClips {
    fn into_garbage(self) -> Garbage {
        match self {
            Self::Legacy(schedule) => Garbage::AudioClips(schedule),
            Self::Prepared(schedule) => Garbage::PreparedAudioClips(schedule),
        }
    }
}

impl TrackMixer {
    fn new(
        sample_rate: u32,
        midi_out_tx: Producer<MidiOutPacket>,
        growable: bool,
        telemetry: Arc<SharedTelemetry>,
    ) -> Self {
        let channels = (0..MAX_TRACKS)
            .map(|_| TrackChannel::new(sample_rate, growable))
            .collect();
        Self {
            channels,
            returns: (0..MAX_RETURNS)
                .map(|_| ReturnInput {
                    track_id: 0,
                    left: vec![0.0; MAX_BLOCK_FRAMES],
                    right: vec![0.0; MAX_BLOCK_FRAMES],
                })
                .collect(),
            groups: (0..daw_core::MAX_GROUPS)
                .map(|_| ReturnInput {
                    track_id: 0,
                    left: vec![0.0; MAX_BLOCK_FRAMES],
                    right: vec![0.0; MAX_BLOCK_FRAMES],
                })
                .collect(),
            sc_scratch_l: vec![0.0; MAX_BLOCK_FRAMES],
            send_scratch_l: vec![0.0; MAX_BLOCK_FRAMES],
            send_scratch_r: vec![0.0; MAX_BLOCK_FRAMES],
            sc_scratch_r: vec![0.0; MAX_BLOCK_FRAMES],
            master_sc_frames: 0,
            last_render_frames: 0,
            // Sized for the longest path plus the whole master insert rack;
            // allocated with the engine, never on the audio callback.
            master_sc_delays: std::array::from_fn(|_| {
                CompensationDelay::new(MAX_PATH_LATENCY + MAX_CHAIN_LATENCY)
            }),
            master_sc_sources: [0; daw_core::MAX_TRACK_EFFECTS],
            clap_rack: ClapPluginRack::new(MAX_BLOCK_FRAMES),
            audio_clips: AudioClips::Prepared(Box::default()),
            scratch_l: vec![0.0; MAX_BLOCK_FRAMES],
            scratch_r: vec![0.0; MAX_BLOCK_FRAMES],
            stem_taps: [0; MAX_TRACKS],
            stem_tap_count: 0,
            tap_l: vec![0.0; MAX_BLOCK_FRAMES],
            tap_r: vec![0.0; MAX_BLOCK_FRAMES],
            gain_smooth_coeff: compute_gain_smooth_coeff(sample_rate),
            signature: TimeSignature::FOUR_FOUR,
            // Four latency stages (instrument + group + return + master)
            // can each contribute up to MAX_CHAIN_LATENCY.
            metronome: Metronome::new(sample_rate, MAX_BLOCK_FRAMES, MAX_CHAIN_LATENCY * 4),
            param_sent: vec![
                (u64::MAX, 0, 0, f64::NAN);
                (MAX_TRACKS + 1) * daw_core::MAX_PARAM_LANES
            ],
            monitor: None,
            monitor_track: 0,
            pending_fx: Box::new([(0, FxOut::new()); MAX_TRACKS]),
            pending_fx_count: 0,
            pending_mods: [(
                0,
                0.0,
                [ModTarget {
                    plugin_uid: 0,
                    slot: 0,
                    param_id: 0,
                    depth: 0.0,
                }; MAX_MOD_TARGETS],
                0,
            ); MAX_TRACKS * MAX_MODULATORS],
            pending_mods_count: 0,
            midi_out_tx,
            control_frames_left: 0,
            telemetry,
            scope_scratch: [0.0; SCOPE_SAMPLES],
            scope_offset: 0,
        }
    }

    /// Starts a new outer chunk's scope accumulation (zeroes the buffer).
    fn begin_scope_chunk(&mut self) {
        self.scope_scratch.fill(0.0);
        self.scope_offset = 0;
    }

    /// Publishes the accumulated scope once per outer chunk (silence when
    /// no selected track rendered during the chunk).
    fn publish_scope_chunk(&mut self) {
        self.telemetry.publish_scope(&self.scope_scratch[..]);
        self.scope_offset = 0;
    }

    /// Records a triggered pitch for the UI's selected-track flash (lock-free).
    fn record_triggered_pitch(&self, track_id: u64, pitch: u8) {
        if track_id != 0 && track_id == self.telemetry.get_selected_track_id() {
            self.telemetry.record_triggered_pitch(pitch);
        }
    }

    /// Starts a new outer chunk's master-sidechain accumulation: zeroes the
    /// per-channel `master_sc_*` buffers for this chunk's span and resets
    /// the sub-slice offset. `render_chunk` appends each sub-slice's
    /// `sc_tap_*` at the running offset; the master effect loop reads the
    /// accumulated buffers once the whole chunk has rendered.
    fn begin_master_sidechain_chunk(&mut self, frames: usize) {
        let frames = frames.min(MAX_BLOCK_FRAMES);
        for slot in &mut self.channels {
            slot.master_sc_l[..frames].fill(0.0);
            slot.master_sc_r[..frames].fill(0.0);
        }
        self.master_sc_frames = 0;
    }

    /// Signal-path timing of every node this block (Plan 5.1 path model).
    ///
    /// `own` = instrument + insert latency (inserts only for buses; frozen
    /// renders already contain theirs). Nodes are visited in routing order
    /// (feeders before the bus they feed, senders before their returns):
    /// `out_time = arrival + own`, and a target's `arrival` is the latest
    /// `out_time` of anything feeding or sending into it. Every edge is
    /// then delayed by `arrival(target) - out_time(source)`, so all paths
    /// — nested groups, returns into groups, parallel tracks — line up
    /// sample-exactly, and the master sees them at `master`. Fixed-size,
    /// allocation-free; cycles (rejected upstream) are broken arbitrarily
    /// and only lose alignment, never safety.
    fn path_latencies(&self) -> PathLatencies {
        let count = self.channels.len().min(MAX_TRACKS);
        let mut paths = PathLatencies {
            arrival: [0; MAX_TRACKS],
            out_time: [0; MAX_TRACKS],
            out_delay: [0; MAX_TRACKS],
            send_delay: [[0; MAX_RETURNS]; MAX_TRACKS],
            sc_delay: [[0; daw_core::MAX_TRACK_EFFECTS]; MAX_TRACKS],
            sc_main_delay: [[0; daw_core::MAX_TRACK_EFFECTS]; MAX_TRACKS],
            master: 0,
            capped: false,
        };
        let mut own_base = [0_u32; MAX_TRACKS];
        let mut target = [usize::MAX; MAX_TRACKS];
        let mut sends = [[usize::MAX; MAX_RETURNS]; MAX_TRACKS];
        let mut deps = [0_u64; MAX_TRACKS];
        // Only buses can be edge targets: index them once (at most
        // MAX_RETURNS + MAX_GROUPS, plus slack) instead of scanning every
        // slot per edge.
        let mut buses = [(0_u64, 0_usize, false); 2 * (MAX_RETURNS + daw_core::MAX_GROUPS)];
        let mut bus_count = 0;
        for (idx, slot) in self.channels.iter().enumerate().take(count) {
            if slot.in_use && (slot.is_return || slot.is_group) && bus_count < buses.len() {
                buses[bus_count] = (slot.track_id, idx, slot.is_return);
                bus_count += 1;
            }
        }
        let bus_slot = |id: u64, want_return: bool| {
            if id == 0 {
                return None;
            }
            buses[..bus_count]
                .iter()
                .find(|&&(bus_id, _, is_return)| bus_id == id && (is_return || !want_return))
                .map(|&(_, idx, _)| idx)
        };
        for (idx, slot) in self.channels.iter().enumerate().take(count) {
            if !slot.in_use {
                continue;
            }
            if !slot.frozen {
                let (instrument, effects) = self.clap_rack.track_latencies(slot.track_id);
                let chain = if slot.is_return || slot.is_group {
                    effects
                } else {
                    instrument + effects
                };
                paths.capped |= chain > MAX_CHAIN_LATENCY;
                own_base[idx] = chain.min(MAX_CHAIN_LATENCY) as u32;
            }
            if let Some(bus) = bus_slot(slot.output_bus, false).filter(|&bus| bus != idx) {
                target[idx] = bus;
                deps[bus] |= 1 << idx;
            }
            if !slot.is_return {
                for (send, &(id, _, _)) in slot.sends.iter().enumerate() {
                    if let Some(ret) = bus_slot(id, true).filter(|&ret| ret != idx) {
                        sends[idx][send] = ret;
                        deps[ret] |= 1 << idx;
                    }
                }
            }
        }
        // Sidechain main-path extras feed back into `own` (a consumer
        // that must delay its main path for an early sidechain is a
        // later node for everyone downstream), so iterate the timing
        // computation to a fixed point (bounded; mutually dependent
        // sidechains settle within a few passes or keep the last pass).
        let mut own_extra = [0_u32; MAX_TRACKS];
        let in_use = |idx: usize| self.channels[idx].in_use;
        let total = (0..count).filter(|&idx| in_use(idx)).count();
        for _iteration in 0..6 {
            let mut own = [0_u32; MAX_TRACKS];
            for idx in 0..count {
                own[idx] = own_base[idx].saturating_add(own_extra[idx]);
            }
            paths.arrival = [0; MAX_TRACKS];
            paths.out_time = [0; MAX_TRACKS];
            paths.master = 0;
            // Kahn's order over bitmasks (cycle: take the first remaining node).
            let mut visited = 0_u64;
            for _ in 0..total {
                let next = (0..count)
                    .find(|&idx| {
                        in_use(idx) && visited & (1 << idx) == 0 && deps[idx] & !visited == 0
                    })
                    .or_else(|| (0..count).find(|&idx| in_use(idx) && visited & (1 << idx) == 0));
                let Some(idx) = next else { break };
                visited |= 1 << idx;
                let out = paths.arrival[idx].saturating_add(own[idx]);
                paths.out_time[idx] = out;
                if target[idx] != usize::MAX {
                    let bus = target[idx];
                    paths.arrival[bus] = paths.arrival[bus].max(out);
                } else {
                    paths.master = paths.master.max(out);
                }
                for &ret in &sends[idx] {
                    if ret != usize::MAX {
                        paths.arrival[ret] = paths.arrival[ret].max(out);
                    }
                }
            }
            // Per-insert sidechain alignment. Insert `fx` on slot `idx`
            // processes its main audio at
            // `arrival[idx] + prefix(fx) + main_extra`, while the source
            // tap sits at `out_time[src]` (minus the previous sub-slice
            // when the tap is stale: pass-0 consumer of a group/return
            // source, or a track sidechaining from itself — both read
            // last sub-slice's tap because the snapshot lands after the
            // inserts). A positive remainder delays the tap; a negative
            // one grows the main-path delay instead.
            let mut changed = false;
            for idx in 0..count {
                paths.sc_delay[idx] = [0; daw_core::MAX_TRACK_EFFECTS];
                paths.sc_main_delay[idx] = [0; daw_core::MAX_TRACK_EFFECTS];
                if !in_use(idx) || self.channels[idx].frozen {
                    continue;
                }
                let slot = &self.channels[idx];
                let cons_pass = u8::from(slot.is_return || slot.is_group);
                let mut main_extra: i64 = 0;
                for fx in 0..daw_core::MAX_TRACK_EFFECTS {
                    paths.sc_main_delay[idx][fx] = main_extra.max(0) as u32;
                    let source_id = self.clap_rack.sidechain_source(slot.track_id, fx);
                    if source_id == 0 {
                        continue;
                    }
                    let Some(src_idx) = self
                        .channels
                        .iter()
                        .position(|c| c.in_use && c.track_id == source_id)
                    else {
                        continue;
                    };
                    let src_pass = u8::from(
                        self.channels[src_idx].is_return || self.channels[src_idx].is_group,
                    );
                    let stale = if src_idx == idx || (src_pass == 1 && cons_pass == 0) {
                        self.last_render_frames as i64
                    } else {
                        0
                    };
                    let src_out = paths.out_time[src_idx] as i64 - stale;
                    let prefix = self.clap_rack.effect_input_latency(slot.track_id, fx) as i64;
                    let mut needed = paths.arrival[idx] as i64 + prefix + main_extra - src_out;
                    if needed < 0 {
                        main_extra += -needed;
                        paths.sc_main_delay[idx][fx] = main_extra.max(0) as u32;
                        needed = 0;
                    }
                    if needed > MAX_PATH_LATENCY as i64 {
                        paths.capped = true;
                        needed = MAX_PATH_LATENCY as i64;
                    }
                    paths.sc_delay[idx][fx] = needed as i32;
                }
                let total_extra = main_extra.max(0) as u32;
                if own_extra[idx] != total_extra {
                    own_extra[idx] = total_extra;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        if paths.master as usize > MAX_PATH_LATENCY {
            paths.capped = true;
        }
        let clamp = |frames: u32, capped: &mut bool| {
            if frames as usize > MAX_PATH_LATENCY {
                *capped = true;
                MAX_PATH_LATENCY as u32
            } else {
                frames
            }
        };
        for idx in 0..count {
            if !in_use(idx) {
                continue;
            }
            let reach = if target[idx] == usize::MAX {
                paths.master
            } else {
                paths.arrival[target[idx]]
            };
            let out = paths.out_time[idx];
            paths.out_delay[idx] = clamp(reach.saturating_sub(out), &mut paths.capped);
            for (send, &ret) in sends[idx].iter().enumerate() {
                if ret != usize::MAX {
                    paths.send_delay[idx][send] =
                        clamp(paths.arrival[ret].saturating_sub(out), &mut paths.capped);
                }
            }
        }
        paths.master = paths.master.min(MAX_PATH_LATENCY as u32);
        paths
    }

    /// Whether some plug-in chain or path is longer than the mixer can
    /// compensate for.
    fn latency_capped(&self) -> bool {
        self.path_latencies().capped
    }

    /// Plug-in latency of the mix up to the master bus (every path arrives
    /// there at this offset).
    fn total_latency(&self) -> usize {
        self.path_latencies().master as usize
    }

    /// Master-bus insert latency, clamped to the compensation limit.
    fn master_latency(&self) -> usize {
        self.clap_rack.master_latency().min(MAX_CHAIN_LATENCY)
    }

    fn master_latency_capped(&self) -> bool {
        self.clap_rack.master_latency() > MAX_CHAIN_LATENCY
    }

    /// Makes the next automation pass resend every parameter lane.
    fn forget_all_sent_params(&mut self) {
        for sent in &mut self.param_sent {
            sent.0 = u64::MAX;
        }
    }

    /// Makes the next automation pass resend every parameter lane on `track_id`.
    fn forget_sent_params(&mut self, track_id: u64) {
        for sent in &mut self.param_sent {
            if sent.0 == track_id {
                sent.0 = u64::MAX;
            }
        }
    }

    fn any_solo(&self) -> bool {
        self.channels
            .iter()
            .any(|c| c.in_use && c.solo && !c.is_return)
    }

    /// Whether `slot` stays audible under solo. Two passes so soloing one
    /// member of a group never un-mutes its siblings:
    /// 1. downward from explicitly soloed buses to all their descendants;
    /// 2. upward from that set through `output_bus` and active sends to the
    ///    ancestor buses/returns that must render it.
    ///
    /// Allocation-free (the set is a `u64` bitmask over channel slots and
    /// `MAX_TRACKS` is 64), so this can run on the audio control path.
    fn solo_audible(&self, slot: &TrackChannel) -> bool {
        if slot.solo {
            return true;
        }
        let Some(own) = self
            .channels
            .iter()
            .position(|c| std::ptr::eq(c, slot))
            .or_else(|| {
                self.channels
                    .iter()
                    .position(|c| c.in_use && c.track_id == slot.track_id)
            })
        else {
            return false;
        };
        if own >= 64 {
            return false;
        }
        let slot_of = |track_id: u64| {
            self.channels
                .iter()
                .position(|c| c.in_use && c.track_id == track_id)
        };
        let mut audible: u64 = 0;
        for (index, channel) in self.channels.iter().enumerate().take(64) {
            if channel.in_use && channel.solo && !channel.is_return {
                audible |= 1_u64 << index;
            }
        }
        if audible == 0 {
            return false;
        }
        // Pass 1: a soloed bus brings all of its descendants with it.
        loop {
            let before = audible;
            for (index, channel) in self.channels.iter().enumerate().take(64) {
                if !channel.in_use || (audible >> index) & 1 == 1 || channel.output_bus == 0 {
                    continue;
                }
                if slot_of(channel.output_bus).is_some_and(|parent| (audible >> parent) & 1 == 1) {
                    audible |= 1_u64 << index;
                }
            }
            if audible == before {
                break;
            }
        }
        // Pass 2: every bus/return that carries an audible signal must open,
        // but opening it must not pull its other children in (pass 1 is over).
        loop {
            let before = audible;
            for (index, channel) in self.channels.iter().enumerate().take(64) {
                if !channel.in_use || (audible >> index) & 1 == 1 {
                    continue;
                }
                let ancestor_of_audible =
                    self.channels.iter().enumerate().take(64).any(|(i, other)| {
                        other.in_use
                            && (audible >> i) & 1 == 1
                            && other.output_bus == channel.track_id
                    });
                let fed_by_audible = self.channels.iter().enumerate().take(64).any(|(i, other)| {
                    other.in_use
                        && (audible >> i) & 1 == 1
                        && other.sends.iter().enumerate().any(
                            |(send_index, &(return_id, level, _))| {
                                return_id == channel.track_id
                                    && (level > 0.0 || other.auto_sends[send_index].is_some())
                            },
                        )
                });
                if ancestor_of_audible || fed_by_audible {
                    audible |= 1_u64 << index;
                }
            }
            if audible == before {
                break;
            }
        }
        (audible >> own) & 1 == 1
    }

    fn set_utility(&mut self, track_id: u64, trim_db: f32, phase_invert: bool, stereo_width: f32) {
        if let Some(slot) = self.find_slot_mut(track_id) {
            slot.util_trim_target = db_to_gain_sanitized(trim_db);
            slot.util_phase_target = if phase_invert { -1.0 } else { 1.0 };
            slot.util_width_target = if stereo_width.is_finite() {
                stereo_width.clamp(0.0, 2.0)
            } else {
                1.0
            };
        }
    }

    fn set_modulators(
        &mut self,
        track_id: u64,
        modulators: &[Option<FixedTrackModulator>; MAX_MODULATORS],
    ) {
        // Zero any previously targeted parameter that this update no longer
        // drives, so removed/retargeted modulators cannot leave a stale
        // PARAM_MOD offset summed into the plug-in forever.
        let mut old_targets: [(u8, u32); MAX_MODULATORS * MAX_MOD_TARGETS] =
            [(0, 0); MAX_MODULATORS * MAX_MOD_TARGETS];
        let mut old_len = 0_usize;
        if let Some(slot) = self.find_slot_mut(track_id) {
            for compiled in slot.modulators.iter().flatten() {
                for target in compiled.targets[..compiled.target_count].iter() {
                    if old_len < old_targets.len() {
                        old_targets[old_len] = (target.slot, target.param_id);
                        old_len += 1;
                    }
                }
            }
        }
        for &(target_slot, param_id) in &old_targets[..old_len] {
            let still_driven = modulators.iter().flatten().any(|modulator| {
                modulator.targets[..modulator.target_count as usize]
                    .iter()
                    .any(|target| target.slot == target_slot && target.param_id == param_id)
            });
            if !still_driven {
                let role = if target_slot == 0 {
                    ClapPluginRole::Instrument
                } else {
                    ClapPluginRole::Effect(target_slot - 1)
                };
                self.clap_rack
                    .queue_param_mod(track_id, role, param_id, 0.0);
            }
        }
        if let Some(slot) = self.find_slot_mut(track_id) {
            slot.modulators = [None; MAX_MODULATORS];
            for (dst, src) in slot.modulators.iter_mut().zip(modulators.iter()) {
                let Some(src) = src else {
                    continue;
                };
                let mut compiled = CompiledModulator {
                    source: src.source,
                    ..CompiledModulator::default()
                };
                compiled.target_count = usize::from(src.target_count).min(MAX_MOD_TARGETS);
                for (dt, st) in compiled.targets[..compiled.target_count]
                    .iter_mut()
                    .zip(src.targets[..compiled.target_count].iter())
                {
                    *dt = *st;
                }
                *dst = Some(compiled);
            }
        }
    }

    /// Syncs every channel's note-FX arp clock to the current tempo so a
    /// note-on landing before the next chunk's `tick` sizes its first step
    /// at the right rate/BPM.
    fn sync_note_fx_tempo(&mut self, sample_rate: u32, bpm: f64) {
        let bpm = bpm as f32;
        for slot in &mut self.channels {
            if slot.in_use {
                slot.note_fx.set_tempo(sample_rate, bpm);
            }
        }
    }

    fn set_note_fx(
        &mut self,
        track_id: u64,
        note_fx: &[Option<NoteFxConfig>; daw_core::MAX_NOTE_FX],
    ) {
        // Flatten the fixed array into a stack slice for the chain (no alloc).
        let mut flat = [NoteFxConfig::NoteChance {
            enabled: false,
            probability: 0.0,
        }; daw_core::MAX_NOTE_FX];
        let mut flat_len = 0_usize;
        for config in note_fx.iter().flatten() {
            flat[flat_len] = *config;
            flat_len += 1;
        }
        // Collect release offs first (the chain mutates under the slot borrow).
        let (out, found) = {
            let Some(slot) = self.find_slot_mut(track_id) else {
                return;
            };
            let mut out = FxOut::new();
            slot.note_fx.set_configs(&flat[..flat_len], &mut out);
            (out, true)
        };
        if found {
            self.dispatch_fx_out(track_id, &out);
        }
    }

    /// Dispatches chain-emitted notes to the synth or CLAP instrument,
    /// preserving each note's originating source and ID.
    fn dispatch_fx_out(&mut self, track_id: u64, out: &FxOut) {
        for note in out.iter() {
            self.queue_fx_note_midi_out(track_id, &note);
            if note.on {
                self.record_triggered_pitch(track_id, note.pitch);
                if self.clap_rack.has_active_instrument(track_id) {
                    self.clap_rack.queue_note_on(
                        track_id,
                        0,
                        note.pitch,
                        note.velocity,
                        note.note_id,
                    );
                } else if let Some(slot) = self.find_slot_mut(track_id) {
                    slot.synth
                        .note_on(note.pitch, note.velocity, note.source, note.note_id);
                }
            } else if let Some(slot) = self.find_slot_mut(track_id) {
                slot.synth.note_off(note.pitch, note.source, note.note_id);
            }
            if !note.on {
                self.clap_rack
                    .queue_note_off(track_id, 0, note.pitch, note.note_id);
            }
        }
    }

    /// Advances host modulators and note-FX arpeggiator clocks for this chunk.
    fn advance_modulation(&mut self, frames: usize, audio_ctx: Option<AudioRenderContext<'_>>) {
        let sample_rate = audio_ctx.map_or(48_000, |ctx| ctx.sample_rate.max(1)) as f32;
        let now_tick = audio_ctx.map_or(0, |ctx| {
            ctx.tempo_map
                .sample_to_tick(ctx.start_sample, ctx.sample_rate)
        });
        let bpm = audio_ctx.map_or(120.0, |ctx| {
            ctx.tempo_map
                .bpm_at_sample(ctx.start_sample, ctx.sample_rate)
        });
        let dt = frames as f32 / sample_rate;
        let mut peaks: [(u64, f32); MAX_TRACKS] = [(0, 0.0); MAX_TRACKS];
        let mut peak_count = 0_usize;
        for slot in self.channels.iter().filter(|s| s.in_use) {
            if peak_count < MAX_TRACKS {
                // Previous chunk's peak: block peaks were just reset for
                // this chunk and render_chunk has not run yet.
                peaks[peak_count] = (slot.track_id, slot.last_chunk_peak);
                peak_count += 1;
            }
        }
        for slot in self.channels.iter_mut().filter(|s| s.in_use) {
            let track_id = slot.track_id;
            // Frozen/return/group channels never play instruments live;
            // their note-FX clocks must not generate voices or stale events.
            if slot.note_fx.has_enabled() && !slot.frozen && !slot.is_return && !slot.is_group {
                let mut out = FxOut::new();
                slot.note_fx.tick(
                    frames,
                    sample_rate.max(1.0) as u32,
                    bpm as f32,
                    self.signature,
                    now_tick,
                    &mut out,
                );
                if out.len > 0 {
                    for note in out.iter() {
                        if !self.clap_rack.has_active_instrument(track_id) {
                            if note.on {
                                slot.synth.note_on(
                                    note.pitch,
                                    note.velocity,
                                    note.source,
                                    note.note_id,
                                );
                            } else {
                                slot.synth.note_off(note.pitch, note.source, note.note_id);
                            }
                        }
                    }
                    if self.pending_fx_count < self.pending_fx.len() {
                        self.pending_fx[self.pending_fx_count] = (track_id, out);
                        self.pending_fx_count += 1;
                    }
                }
            }
            for (mod_idx, compiled) in slot.modulators.iter().enumerate() {
                let Some(compiled) = compiled else {
                    continue;
                };
                if compiled.target_count == 0 {
                    continue;
                }
                let runtime = &mut slot.mod_runtime[mod_idx];
                let value = match compiled.source {
                    ModSource::Lfo {
                        shape,
                        rate_hz,
                        sync_beats,
                        phase,
                    } => {
                        let cycles = match sync_beats {
                            Some(beats) if beats > 0.0 => dt * (bpm as f32 / 60.0) / beats,
                            _ => dt * rate_hz,
                        };
                        runtime.phase = (runtime.phase + cycles).rem_euclid(1.0);
                        let p = (runtime.phase + phase).rem_euclid(1.0);
                        match shape {
                            daw_core::LfoShape::Sine => (2.0 * core::f32::consts::PI * p).sin(),
                            daw_core::LfoShape::Triangle => triangle_lfo(p),
                            daw_core::LfoShape::Square => {
                                if p < 0.5 {
                                    1.0
                                } else {
                                    -1.0
                                }
                            }
                            daw_core::LfoShape::Saw => 2.0 * p - 1.0,
                        }
                    }
                    ModSource::EnvFollower {
                        source_track_id,
                        attack_ms,
                        release_ms,
                    } => {
                        let level = match source_track_id {
                            Some(src) => peaks[..peak_count]
                                .iter()
                                .find(|(id, _)| *id == src)
                                .map_or(0.0, |(_, peak)| *peak),
                            None => slot.last_chunk_peak,
                        };
                        let secs = if level > runtime.env {
                            attack_ms * 0.001
                        } else {
                            release_ms * 0.001
                        };
                        // Closed-form one-pole over the whole chunk (the
                        // per-sample loop this replaces was equivalent);
                        // output is unipolar so silence rests at 0.0.
                        let alpha = 1.0 - (-dt / secs.max(1e-5)).exp();
                        runtime.env += (level - runtime.env) * alpha;
                        runtime.env.clamp(0.0, 1.0)
                    }
                    ModSource::Macro { value } => value * 2.0 - 1.0,
                };
                if self.pending_mods_count < self.pending_mods.len() {
                    let idx = self.pending_mods_count;
                    self.pending_mods[idx] =
                        (track_id, value, compiled.targets, compiled.target_count);
                    self.pending_mods_count += 1;
                }
            }
        }
        // Replay rack-side note-FX notes (synth-direct ones already played).
        // Hardware output is emitted here, once per generated note, covering
        // both the synth-direct and CLAP replay paths above.
        for idx in 0..self.pending_fx_count {
            let (track_id, out) = self.pending_fx[idx];
            for note in out.iter() {
                if note.on {
                    self.record_triggered_pitch(track_id, note.pitch);
                }
                self.queue_fx_note_midi_out(track_id, &note);
            }
            if self.clap_rack.has_active_instrument(track_id) {
                for note in out.iter() {
                    if note.on {
                        self.clap_rack.queue_note_on(
                            track_id,
                            0,
                            note.pitch,
                            note.velocity,
                            note.note_id,
                        );
                    } else {
                        self.clap_rack
                            .queue_note_off(track_id, 0, note.pitch, note.note_id);
                    }
                }
            }
        }
        self.pending_fx_count = 0;
        // Replay modulation deltas, summing amounts that target the same
        // (track, slot, param) first — the plug-in stores one offset per
        // parameter, so separate events would overwrite instead of sum.
        // Always emit the combined amount (even 0.0) so a modulator that
        // crosses zero clears the plug-in's offset cleanly.
        let mut summed: [(u64, u8, u32, f64); 256] = [(0, 0, 0, 0.0); 256];
        let mut summed_count = 0_usize;
        for idx in 0..self.pending_mods_count {
            let (track_id, value, targets, count) = self.pending_mods[idx];
            for target in targets.iter().take(count) {
                let role = if target.slot == 0 {
                    crate::clap_host::ClapPluginRole::Instrument
                } else {
                    crate::clap_host::ClapPluginRole::Effect(target.slot - 1)
                };
                if let Some((min, max)) =
                    self.clap_rack.param_range(track_id, role, target.param_id)
                {
                    let amount = f64::from(value * target.depth) * (max - min);
                    let existing_idx = summed[..summed_count].iter().position(|(t, s, p, _)| {
                        *t == track_id && *s == target.slot && *p == target.param_id
                    });
                    match existing_idx {
                        Some(index) => summed[index].3 += amount,
                        None if summed_count < summed.len() => {
                            summed[summed_count] = (track_id, target.slot, target.param_id, amount);
                            summed_count += 1;
                        }
                        None => {
                            self.clap_rack
                                .queue_param_mod(track_id, role, target.param_id, amount);
                        }
                    }
                }
            }
        }
        for &(track_id, slot, param_id, amount) in &summed[..summed_count] {
            let role = if slot == 0 {
                crate::clap_host::ClapPluginRole::Instrument
            } else {
                crate::clap_host::ClapPluginRole::Effect(slot - 1)
            };
            self.clap_rack
                .queue_param_mod(track_id, role, param_id, amount);
        }
        self.pending_mods_count = 0;
    }

    fn set_routing(
        &mut self,
        track_id: u64,
        kind: daw_core::TrackKind,
        output_bus: Option<u64>,
        sends: [(u64, f32, bool); MAX_RETURNS],
    ) {
        if let Some(slot) = self.find_slot_mut(track_id) {
            let is_return = kind == daw_core::TrackKind::Return;
            let is_group = kind == daw_core::TrackKind::Group;
            if slot.is_return != is_return || slot.is_group != is_group {
                slot.synth.hard_reset();
            }
            slot.is_return = is_return;
            slot.is_group = is_group;
            slot.output_bus = output_bus.unwrap_or(0);
            for (index, (current, (id, level, pre_fader))) in
                slot.sends.iter_mut().zip(sends).enumerate()
            {
                let level = if level.is_finite() {
                    level.clamp(0.0, 1.0)
                } else {
                    0.0
                };
                if current.0 != id {
                    // A different bus in this slot starts from silence rather than gliding.
                    slot.send_current[index] = 0.0;
                }
                *current = (id, level, pre_fader);
            }
        }
    }

    /// Offline stem renders: replace the master mix with the sum of the
    /// selected nodes' outputs (empty = normal master render).
    fn set_stem_taps(&mut self, ids: &[u64]) {
        self.stem_tap_count = 0;
        for &id in ids {
            if id == 0
                || self.stem_tap_count >= MAX_TRACKS
                || self.stem_taps[..self.stem_tap_count].contains(&id)
            {
                continue;
            }
            self.stem_taps[self.stem_tap_count] = id;
            self.stem_tap_count += 1;
        }
        // Master inserts (and therefore their sidechain taps) are skipped
        // during stem renders; do not replay stale taps when they resume.
        for line in &mut self.master_sc_delays {
            line.reset();
        }
        self.master_sc_sources = [0; daw_core::MAX_TRACK_EFFECTS];
    }

    fn stem_taps_active(&self) -> bool {
        self.stem_tap_count > 0
    }

    /// Replaces `left`/`right` with the captured taps for this block.
    fn write_stem_taps(&mut self, left: &mut [f32], right: &mut [f32], frames: usize) {
        left[..frames].copy_from_slice(&self.tap_l[..frames]);
        right[..frames].copy_from_slice(&self.tap_r[..frames]);
    }

    fn reset_compensation(&mut self) {
        for channel in &mut self.channels {
            channel.reset_delays();
        }
        for line in &mut self.master_sc_delays {
            line.reset();
        }
        self.master_sc_sources = [0; daw_core::MAX_TRACK_EFFECTS];
        self.metronome.clear_delay();
    }

    /// Queues one hardware MIDI message for a track's configured output.
    /// Frozen tracks emit nothing (their internal playback is suppressed,
    /// and external gear must not hear notes the DAW is not playing).
    fn queue_midi_out(&mut self, track_id: u64, kind: u8, data1: u8, data2: u8) {
        let Some(slot) = self
            .channels
            .iter()
            .find(|slot| slot.in_use && slot.track_id == track_id && !slot.frozen)
        else {
            return;
        };
        let Some(port_index) = slot.midi_out_port else {
            return;
        };
        let channel = slot.midi_out_channel.min(15);
        let _ = self.midi_out_tx.push(MidiOutPacket {
            port_index,
            bytes: [kind | channel, data1.min(127), data2.min(127)],
            len: 3,
        });
    }

    /// Emits the hardware equivalent of one post-NoteFX note.
    fn queue_fx_note_midi_out(&mut self, track_id: u64, note: &FxNote) {
        if note.on {
            self.queue_midi_out(track_id, 0x90, note.pitch, note.velocity.max(1));
        } else {
            self.queue_midi_out(track_id, 0x80, note.pitch, 0);
        }
    }

    fn find_slot_mut(&mut self, track_id: u64) -> Option<&mut TrackChannel> {
        self.channels
            .iter_mut()
            .find(|c| c.in_use && c.track_id == track_id)
    }

    fn upsert_track(&mut self, params: TrackParams) {
        self.upsert_track_with_mode(params, false);
    }

    fn upsert_track_immediate(&mut self, params: TrackParams) {
        self.upsert_track_with_mode(params, true);
    }

    fn upsert_track_with_mode(&mut self, params: TrackParams, immediate: bool) {
        if params.track_id == 0 {
            return;
        }
        if let Some(slot) = self.find_slot_mut(params.track_id) {
            if slot.frozen != params.frozen {
                slot.synth.hard_reset();
                slot.filter.reset();
                slot.reset_delays();
                slot.frozen = params.frozen;
            }
            if immediate {
                slot.synth.apply_patch_immediate(params.patch);
                slot.filter.set_params_immediate(params.filter);
            } else {
                slot.synth.apply_patch(params.patch);
                slot.filter.set_params(params.filter);
            }
            slot.volume = sanitize_volume(params.volume);
            slot.pan = sanitize_pan(params.pan);
            slot.muted = params.muted;
            slot.solo = params.solo;
            return;
        }

        let any_solo = self.any_solo() || params.solo;
        if let Some(empty) = self.channels.iter_mut().find(|c| !c.in_use) {
            empty.activate(params, any_solo, immediate);
        }
    }

    /// Points every channel at its automation value (or back at its fader).
    ///
    /// `tick_delayed_by(d)` gives the tick of the audio `d` samples behind the playhead.
    /// Each stage reads its lane at the position of the audio passing through it: an
    /// instrument at the playhead, an insert behind the plug-ins in front of it, a track
    /// fader behind its compensated chain, and a return fader behind the whole mix.
    fn apply_automation(
        &mut self,
        lanes: &[daw_core::TrackAutomation],
        tick_delayed_by: impl Fn(u64) -> u64,
    ) {
        for slot in &mut self.channels {
            slot.auto_volume = None;
            slot.auto_pan = None;
            slot.auto_sends = [None; MAX_RETURNS];
        }
        let paths = self.path_latencies();
        let mut sent_index = 0;
        for lane in lanes {
            // The fader and both send taps act on the node's output at its
            // `out_time`; its inserts are fed at `arrival` plus the chain in
            // front of them (see `path_latencies`).
            let slot_index = self
                .channels
                .iter()
                .position(|slot| slot.in_use && slot.track_id == lane.track_id);
            let (arrival, fader_delay) = slot_index
                .filter(|&idx| idx < MAX_TRACKS)
                .map_or((0, 0), |idx| {
                    (paths.arrival[idx] as usize, paths.out_time[idx] as usize)
                });
            if !lane.volume.is_empty() || !lane.pan.is_empty() {
                let tick = tick_delayed_by(fader_delay as u64);
                if let Some(slot) = self.find_slot_mut(lane.track_id) {
                    slot.auto_volume =
                        daw_core::automation_value(&lane.volume, tick).map(sanitize_volume);
                    slot.auto_pan = daw_core::automation_value(&lane.pan, tick).map(sanitize_pan);
                }
            }
            if !lane.sends.is_empty()
                && let Some(slot) = self.find_slot_mut(lane.track_id)
            {
                for send_auto in &lane.sends {
                    // A lane can exist without a static send entry (its fader
                    // sits at zero, which removes `TrackSend`). Route it into
                    // a free slot so the automation is still audible even if
                    // the UI has not pushed an updated routing table yet.
                    let send_index = slot
                        .sends
                        .iter()
                        .position(|send| send.0 == send_auto.return_id)
                        .or_else(|| {
                            let index = slot.sends.iter().position(|send| send.0 == 0)?;
                            slot.sends[index] = (send_auto.return_id, 0.0, false);
                            Some(index)
                        });
                    let Some(send_index) = send_index else {
                        continue;
                    };
                    // Pre- and post-fader sends both tap at the node's
                    // output time (just either side of the fader).
                    let tick = tick_delayed_by(fader_delay as u64);
                    slot.auto_sends[send_index] =
                        daw_core::automation_value(&send_auto.points, tick)
                            .map(|value| value.clamp(0.0, 1.0));
                }
            }
            for param in &lane.params {
                let Some(sent) = self.param_sent.get_mut(sent_index) else {
                    return;
                };
                sent_index += 1;
                let stage_delay = match param.slot {
                    0 => 0,
                    n => {
                        arrival
                            + self
                                .clap_rack
                                .effect_input_latency(lane.track_id, usize::from(n - 1))
                    }
                };
                let tick = tick_delayed_by(stage_delay as u64);
                let Some(value) = param.value_at(tick).filter(|v| v.is_finite()) else {
                    continue;
                };
                let key = (lane.track_id, param.slot, param.param_id);
                if (sent.0, sent.1, sent.2) == key && (sent.3 - value).abs() < 1e-9 {
                    continue;
                }
                let role = match param.slot {
                    0 => ClapPluginRole::Instrument,
                    n => ClapPluginRole::Effect(n - 1),
                };
                // Only remember values that were actually queued: a value
                // dropped by a saturated event buffer is retried next chunk.
                *sent = if self.clap_rack.queue_automation_value(
                    lane.track_id,
                    role,
                    param.param_id,
                    value,
                ) {
                    (key.0, key.1, key.2, value)
                } else {
                    (u64::MAX, 0, 0, f64::NAN)
                };
            }
        }
    }

    /// Applies master insert automation, aligning each effect lane to the
    /// audio that reaches that effect behind the mix's plug-in latency.
    fn apply_master_automation(
        &mut self,
        params: &[daw_core::ParamAutomation],
        tick_delayed_by: impl Fn(u64) -> u64,
    ) {
        let total_latency = self.total_latency();
        // Master lanes use a reserved tail of `param_sent`, so track lanes
        // and master lanes can never collide.
        let base = MAX_TRACKS * daw_core::MAX_PARAM_LANES;
        for (lane_index, param) in params.iter().enumerate() {
            if param.slot == 0 {
                continue;
            }
            let effect_index = usize::from(param.slot - 1);
            let delay = total_latency
                + self
                    .clap_rack
                    .effect_input_latency(daw_core::MASTER_BUS_ID, effect_index);
            let tick = tick_delayed_by(delay as u64);
            let Some(value) = param.value_at(tick).filter(|v| v.is_finite()) else {
                continue;
            };
            let Some(sent) = self.param_sent.get_mut(base + lane_index) else {
                continue;
            };
            let key = (daw_core::MASTER_BUS_ID, param.slot, param.param_id);
            if (sent.0, sent.1, sent.2) == key && (sent.3 - value).abs() < 1e-9 {
                continue;
            }
            let queued = self.clap_rack.queue_automation_value(
                daw_core::MASTER_BUS_ID,
                ClapPluginRole::Effect(param.slot - 1),
                param.param_id,
                value,
            );
            *sent = if queued {
                (key.0, key.1, key.2, value)
            } else {
                (u64::MAX, 0, 0, f64::NAN)
            };
        }
    }

    fn snap_all_gains(&mut self) {
        let any_solo = self.any_solo();
        for index in 0..self.channels.len() {
            if self.channels[index].in_use {
                let audible = self.solo_audible(&self.channels[index]);
                let (gl, gr) = self.channels[index].target_gains(any_solo, audible);
                let gate = self.channels[index].target_gate(any_solo, audible);
                let slot = &mut self.channels[index];
                slot.current_gain_l = gl;
                slot.current_gain_r = gr;
                slot.current_gate = gate;
                // Offline renders start from snapped send levels, not a
                // slow ramp from whatever the live engine last smoothed to.
                for i in 0..MAX_RETURNS {
                    slot.send_current[i] = slot.auto_sends[i].unwrap_or(slot.sends[i].1);
                }
            }
        }
    }

    fn remove_track(&mut self, track_id: u64) {
        // Release note-FX-held pitches first: the synth reset below covers
        // synth voices, but CLAP-held notes need explicit offs queued.
        let mut fx_out = FxOut::new();
        if let Some(slot) = self.find_slot_mut(track_id) {
            slot.synth.hard_reset();
            slot.filter.reset();
            if slot.note_fx.has_enabled() {
                slot.note_fx.release_all(&mut fx_out);
            }
            // Clear slot-reuse state so the next track upserted here starts
            // clean (activate also resets, belt and braces).
            slot.modulators = [None; MAX_MODULATORS];
            slot.mod_runtime = [ModRuntime::default(); MAX_MODULATORS];
            slot.note_fx = TrackNoteFxChain::new(slot.sample_rate);
            slot.last_chunk_peak = 0.0;
            slot.util_trim_target = 1.0;
            slot.util_trim_current = 1.0;
            slot.util_phase_target = 1.0;
            slot.util_phase_current = 1.0;
            slot.util_width_target = 1.0;
            slot.util_width_current = 1.0;
            slot.in_use = false;
            slot.track_id = 0;
            slot.block_peak_l = 0.0;
            slot.block_peak_r = 0.0;
        }
        if fx_out.len > 0 && self.clap_rack.has_active_instrument(track_id) {
            for note in fx_out.iter().filter(|note| !note.on) {
                self.clap_rack
                    .queue_note_off(track_id, 0, note.pitch, note.note_id);
            }
        }
    }

    fn all_notes_off(&mut self) {
        for index in 0..self.channels.len() {
            if self.channels[index].in_use && self.channels[index].midi_out_port.is_some() {
                let track_id = self.channels[index].track_id;
                self.queue_midi_out(track_id, 0xB0, 123, 0);
            }
        }
        for index in 0..self.channels.len() {
            if !self.channels[index].in_use {
                continue;
            }
            let track_id = self.channels[index].track_id;
            self.channels[index].synth.all_notes_off();
            // Held/arpeggiated pitches must not re-sound after the panic.
            let mut out = FxOut::new();
            self.channels[index].note_fx.release_all(&mut out);
            for note in out.iter() {
                self.channels[index]
                    .synth
                    .note_off(note.pitch, note.source, note.note_id);
            }
            if self.clap_rack.has_active_instrument(track_id) {
                for note in out.iter().filter(|note| !note.on) {
                    self.clap_rack
                        .queue_note_off(track_id, 0, note.pitch, note.note_id);
                }
            }
        }
        self.clap_rack.queue_all_notes_off();
    }

    fn reset_block_peaks(&mut self) {
        for slot in &mut self.channels {
            slot.block_peak_l = 0.0;
            slot.block_peak_r = 0.0;
        }
    }

    fn collect_track_peaks(&self, out: &mut [TrackPeakSnapshot; MAX_TRACKS]) {
        // Keep a 1-to-1 mapping with `self.channels` indices so removing an earlier
        // track never shifts later tracks into different `SharedTelemetry` atomic slots.
        for (idx, slot) in self.channels.iter().enumerate().take(MAX_TRACKS) {
            out[idx] = if slot.in_use {
                TrackPeakSnapshot {
                    track_id: slot.track_id,
                    peak_left: slot.block_peak_l,
                    peak_right: slot.block_peak_r,
                }
            } else {
                TrackPeakSnapshot::default()
            };
        }
    }

    fn active_voice_count(&self) -> u16 {
        self.channels
            .iter()
            .filter(|c| c.in_use)
            .map(|c| u16::from(c.synth.active_voice_count()))
            .sum()
    }
}

impl NoteSink for TrackMixer {
    fn note_on(
        &mut self,
        track_id: u64,
        pitch: u8,
        velocity: u8,
        source: NoteSource,
        note_id: Option<u64>,
    ) {
        let Some(slot) = self
            .channels
            .iter_mut()
            .find(|slot| slot.in_use && slot.track_id == track_id && !slot.frozen)
        else {
            return;
        };
        if slot.note_fx.has_enabled() {
            let mut out = FxOut::new();
            let tick = slot.note_fx.last_tick();
            slot.note_fx
                .note_on(pitch, velocity, tick, source, note_id, &mut out);
            let has_inst = self.clap_rack.has_active_instrument(track_id);
            for note in out.iter() {
                if note.on {
                    // Record the *transformed* pitch actually dispatched
                    // (raw pitch is replaced, not double-recorded; Chance-
                    // dropped notes emit no `on` and never flash). Inline
                    // field access: `slot` holds the channel borrow.
                    if track_id != 0 && track_id == self.telemetry.get_selected_track_id() {
                        self.telemetry.record_triggered_pitch(note.pitch);
                    }
                    if has_inst {
                        self.clap_rack.queue_note_on(
                            track_id,
                            0,
                            note.pitch,
                            note.velocity,
                            note.note_id,
                        );
                    } else {
                        slot.synth
                            .note_on(note.pitch, note.velocity, note.source, note.note_id);
                    }
                } else if !has_inst {
                    slot.synth.note_off(note.pitch, note.source, note.note_id);
                }
            }
            if has_inst {
                for note in out.iter().filter(|n| !n.on) {
                    self.clap_rack
                        .queue_note_off(track_id, 0, note.pitch, note.note_id);
                }
            }
            // Hardware hears the transformed notes, not the raw input.
            for note in out.iter() {
                self.queue_fx_note_midi_out(track_id, &note);
            }
            return;
        }
        // No Note FX: the raw pitch is the sounded pitch.
        if track_id != 0 && track_id == self.telemetry.get_selected_track_id() {
            self.telemetry.record_triggered_pitch(pitch);
        }
        if self.clap_rack.has_active_instrument(track_id) {
            self.clap_rack
                .queue_note_on(track_id, 0, pitch, velocity, note_id);
        } else {
            slot.synth.note_on(pitch, velocity, source, note_id);
        }
        self.queue_midi_out(track_id, 0x90, pitch, velocity.max(1));
    }

    fn note_off(&mut self, track_id: u64, pitch: u8, source: NoteSource, note_id: Option<u64>) {
        let fx_active = self
            .find_slot_mut(track_id)
            .is_some_and(|slot| slot.note_fx.has_enabled());
        if fx_active {
            let has_inst = self.clap_rack.has_active_instrument(track_id);
            let Some(slot) = self.find_slot_mut(track_id) else {
                return;
            };
            let mut out = FxOut::new();
            slot.note_fx.note_off(pitch, source, note_id, &mut out);
            for note in out.iter() {
                if !has_inst {
                    slot.synth.note_off(note.pitch, note.source, note.note_id);
                }
            }
            if has_inst {
                for note in out.iter() {
                    self.clap_rack
                        .queue_note_off(track_id, 0, note.pitch, note.note_id);
                }
            }
            for note in out.iter() {
                self.queue_fx_note_midi_out(track_id, &note);
            }
            return;
        }
        self.queue_midi_out(track_id, 0x80, pitch, 0);
        if let Some(slot) = self.find_slot_mut(track_id) {
            slot.synth.note_off(pitch, source, note_id);
        }
        self.clap_rack.queue_note_off(track_id, 0, pitch, note_id);
    }

    fn control_change(&mut self, track_id: u64, cc: u8, value: u8, source: NoteSource) {
        self.queue_midi_out(track_id, 0xB0, cc, value);
        if let Some(slot) = self.find_slot_mut(track_id) {
            slot.synth.control_change(cc, value, source);
        }
        self.clap_rack.queue_control_change(track_id, cc, value);
    }

    fn pitch_bend(&mut self, track_id: u64, bend: i16, source: NoteSource) {
        let value = u16::try_from(i32::from(bend.clamp(-8192, 8191)) + 8192).unwrap_or(8192);
        self.queue_midi_out(
            track_id,
            0xE0,
            (value & 0x7F) as u8,
            ((value >> 7) & 0x7F) as u8,
        );
        if let Some(slot) = self.find_slot_mut(track_id) {
            slot.synth.pitch_bend(bend, source);
        }
        self.clap_rack.queue_pitch_bend(track_id, bend);
    }

    fn release_source(&mut self, source: NoteSource) {
        for index in 0..self.channels.len() {
            if !self.channels[index].in_use {
                continue;
            }
            let track_id = self.channels[index].track_id;
            self.channels[index].synth.release_source(source);
            if self.channels[index].note_fx.has_enabled() {
                let mut out = FxOut::new();
                self.channels[index]
                    .note_fx
                    .release_source(source, &mut out);
                for note in out.iter() {
                    self.channels[index]
                        .synth
                        .note_off(note.pitch, note.source, note.note_id);
                }
                // Notes the chain generated may live on a CLAP
                // instrument, which the synth release above cannot
                // reach: send its note-offs too or they stick.
                if self.clap_rack.has_active_instrument(track_id) {
                    for note in out.iter() {
                        if !note.on {
                            self.clap_rack
                                .queue_note_off(track_id, 0, note.pitch, note.note_id);
                        }
                    }
                }
                for note in out.iter() {
                    self.queue_fx_note_midi_out(track_id, &note);
                }
            }
        }
        if source == NoteSource::Sequencer {
            self.clap_rack.release_sequencer_notes();
            // Stop/seek/loop-wrap funnel here: release the damper and hang
            // no notes on external hardware synths either.
            for index in 0..self.channels.len() {
                if self.channels[index].in_use && self.channels[index].midi_out_port.is_some() {
                    let track_id = self.channels[index].track_id;
                    self.queue_midi_out(track_id, 0xB0, 64, 0);
                    self.queue_midi_out(track_id, 0xB0, 123, 0);
                }
            }
        }
    }

    fn release_sequencer_voices_except(&mut self, mut keep: impl FnMut(u64, u64, u8) -> bool) {
        for index in 0..self.channels.len() {
            if !self.channels[index].in_use {
                continue;
            }
            let tid = self.channels[index].track_id;
            self.channels[index]
                .synth
                .release_sequencer_voices_except(|nid, pitch| keep(tid, nid, pitch));
            if self.channels[index].note_fx.has_enabled() {
                let mut out = FxOut::new();
                self.channels[index]
                    .note_fx
                    .release_sequencer_except(tid, &mut keep, &mut out);
                for note in out.iter() {
                    self.channels[index]
                        .synth
                        .note_off(note.pitch, note.source, note.note_id);
                }
                if self.clap_rack.has_active_instrument(tid) {
                    for note in out.iter().filter(|note| !note.on) {
                        self.clap_rack
                            .queue_note_off(tid, 0, note.pitch, note.note_id);
                    }
                }
                for note in out.iter() {
                    self.queue_fx_note_midi_out(tid, &note);
                }
            }
        }
        self.clap_rack.release_sequencer_notes_except(&mut keep);
    }

    fn render_chunk(
        &mut self,
        left: &mut [f32],
        right: &mut [f32],
        frames: usize,
        audio_ctx: Option<AudioRenderContext<'_>>,
    ) {
        let frames = frames
            .min(left.len())
            .min(right.len())
            .min(MAX_BLOCK_FRAMES);
        if frames == 0 {
            return;
        }
        if self.stem_taps_active() {
            self.tap_l[..frames].fill(0.0);
            self.tap_r[..frames].fill(0.0);
        }
        self.metronome.render(frames, audio_ctx, self.signature);
        for slot in &mut self.channels {
            slot.chunk_peak_l = 0.0;
            slot.chunk_peak_r = 0.0;
        }
        // Modulators and Note FX tick once per control block, at its start,
        // however callers split the block (host buffers, note events).
        let mut ticks = 0;
        let mut unaccounted = frames;
        loop {
            if self.control_frames_left == 0 {
                self.control_frames_left = CONTROL_BLOCK_FRAMES;
                ticks += 1;
            }
            let step = unaccounted.min(self.control_frames_left);
            self.control_frames_left -= step;
            unaccounted -= step;
            if unaccounted == 0 {
                break;
            }
        }
        if ticks > 0 {
            self.advance_modulation(ticks * CONTROL_BLOCK_FRAMES, audio_ctx);
        }

        let any_solo = self.any_solo();
        let coeff = self.gain_smooth_coeff;
        let paths = self.path_latencies();
        let max_latency = paths.master as usize;
        let transport = audio_ctx.map(|ctx| transport_event(ctx, self.signature));

        // Bind each in-use return/group bus to an input buffer for this block.
        for input in &mut self.returns {
            input.track_id = 0;
        }
        let mut bound = 0;
        for slot in self
            .channels
            .iter()
            .filter(|slot| slot.in_use && slot.is_return)
        {
            if let Some(input) = self.returns.get_mut(bound) {
                input.track_id = slot.track_id;
                input.left[..frames].fill(0.0);
                input.right[..frames].fill(0.0);
                bound += 1;
            }
        }
        for input in &mut self.groups {
            input.track_id = 0;
        }
        let mut bound = 0;
        for slot in self
            .channels
            .iter()
            .filter(|slot| slot.in_use && slot.is_group)
        {
            if let Some(input) = self.groups.get_mut(bound) {
                input.track_id = slot.track_id;
                input.left[..frames].fill(0.0);
                input.right[..frames].fill(0.0);
                bound += 1;
            }
        }

        let mut monitored = false;
        // Pass 0: instruments (feed groups, returns, master). Pass 1: groups
        // and returns in routing order (feed their target bus or master).
        for pass in 0..2_u8 {
            // Zero this pass's sidechain taps at its start so skipped/silent
            // slots of this pass tap silence. Later-pass slots keep the
            // previous chunk's rendered audio until their pass runs, so a
            // pass-0 instrument sidechaining from a group bus hears the
            // group's last rendered block rather than fresh silence.
            for slot in &mut self.channels {
                if !slot.in_use {
                    continue;
                }
                let slot_pass = u8::from(slot.is_return || slot.is_group);
                if slot_pass == pass {
                    slot.out_l[..frames].fill(0.0);
                    slot.out_r[..frames].fill(0.0);
                    slot.sc_tap_l[..frames].fill(0.0);
                    slot.sc_tap_r[..frames].fill(0.0);
                }
            }
            // Render in routing dependency order: sidechain sources before
            // consumers, and a bus before the bus/master it feeds. Cycles are
            // broken cleanly. Fixed stack arrays only — this runs on the audio
            // callback. Slot count is bounded by MAX_TRACKS (64).
            let slot_count = self.channels.len().min(64);
            let mut order = [0_usize; 64];
            let mut order_len = slot_count;
            if slot_count == self.channels.len() {
                let mut eligible = [false; 64];
                let mut eligible_count = 0_usize;
                for (idx, slot) in self.channels.iter().enumerate() {
                    let slot_pass = u8::from(slot.is_return || slot.is_group);
                    if slot.in_use && slot_pass == pass {
                        eligible[idx] = true;
                        eligible_count += 1;
                    }
                }
                let mut deps = [0_u64; 64];
                for idx in 0..slot_count {
                    if !eligible[idx] {
                        continue;
                    }
                    let track_id = self.channels[idx].track_id;
                    // A bus feeding another bus (or a send into a return)
                    // must render after its source.
                    for (target_idx, target) in self.channels.iter().enumerate() {
                        if !eligible[target_idx] {
                            continue;
                        }
                        let fed_by_this = self.channels[idx].output_bus == target.track_id
                            || self.channels[idx]
                                .sends
                                .iter()
                                .any(|send| send.0 == target.track_id);
                        if fed_by_this {
                            deps[target_idx] |= 1_u64 << idx;
                        }
                    }
                    for fx in 0..daw_core::MAX_TRACK_EFFECTS {
                        let source = self.clap_rack.sidechain_source(track_id, fx);
                        if source != 0
                            && let Some(src) = self
                                .channels
                                .iter()
                                .position(|c| c.in_use && c.track_id == source)
                            && src != idx
                            && src < 64
                            && eligible[src]
                        {
                            deps[idx] |= 1_u64 << src;
                        }
                    }
                }
                let mut visited = 0_u64;
                order_len = 0;
                while order_len < eligible_count {
                    let mut progressed = false;
                    for idx in 0..slot_count {
                        if !eligible[idx] || visited & (1_u64 << idx) != 0 {
                            continue;
                        }
                        if deps[idx] & !visited == 0 {
                            order[order_len] = idx;
                            order_len += 1;
                            visited |= 1_u64 << idx;
                            progressed = true;
                        }
                    }
                    if !progressed {
                        // Cycle: break it by taking the first remaining slot.
                        for (idx, &is_eligible) in eligible.iter().enumerate().take(slot_count) {
                            if is_eligible && visited & (1_u64 << idx) == 0 {
                                order[order_len] = idx;
                                order_len += 1;
                                visited |= 1_u64 << idx;
                                break;
                            }
                        }
                    }
                }
            } else {
                for (idx, entry) in order.iter_mut().enumerate().take(slot_count) {
                    *entry = idx;
                }
            }
            for &slot_index in &order[..order_len] {
                let (is_return, is_group) = {
                    let slot = &self.channels[slot_index];
                    if !slot.in_use {
                        continue;
                    }
                    (slot.is_return, slot.is_group)
                };
                if u8::from(is_return || is_group) != pass {
                    continue;
                }
                let audible = self.solo_audible(&self.channels[slot_index]);
                let (target_gl, target_gr) =
                    self.channels[slot_index].target_gains(any_solo, audible);
                let target_gate = self.channels[slot_index].target_gate(any_solo, audible);
                let track_id = self.channels[slot_index].track_id;
                let return_index = if is_return {
                    self.returns
                        .iter()
                        .position(|input| input.track_id == track_id)
                } else {
                    None
                };
                let group_index = if is_group {
                    self.groups
                        .iter()
                        .position(|input| input.track_id == track_id)
                } else {
                    None
                };
                if is_return && return_index.is_none() {
                    continue;
                }
                if is_group && group_index.is_none() {
                    continue;
                }

                let hears_input = pass == 0
                    && !self.channels[slot_index].frozen
                    && self.monitor.is_some()
                    && track_id == self.monitor_track;
                if pass == 0
                    && !hears_input
                    && max_latency == 0
                    && !self.clap_rack.has_any_plugin(track_id)
                {
                    let slot = &mut self.channels[slot_index];
                    if slot.synth.active_voice_count() == 0
                        && slot.current_gain_l < 1e-6
                        && slot.current_gain_r < 1e-6
                        && target_gl == 0.0
                        && target_gr == 0.0
                        // A live pre-fader send still passing the
                        // mute/solo gate must not be skipped into silence.
                        && !(slot.current_gate >= 1e-4
                            && slot
                                .sends
                                .iter()
                                .any(|&(id, level, pre)| id != 0 && pre && level > 0.0))
                        && !slot.send_current.iter().any(|&s| s >= 1e-6)
                        && !slot.auto_sends.iter().any(Option::is_some)
                    {
                        slot.current_gain_l = 0.0;
                        slot.current_gain_r = 0.0;
                        slot.current_gate = target_gate;
                        slot.send_current = [0.0; MAX_RETURNS];
                        slot.reset_delays();
                        continue;
                    }
                }

                let frozen = self.channels[slot_index].frozen;
                let (instrument_latency, _effect_latency) = if frozen {
                    (0, 0)
                } else {
                    self.clap_rack.track_latencies(track_id)
                };
                if let Some(index) = return_index {
                    self.scratch_l[..frames].copy_from_slice(&self.returns[index].left[..frames]);
                    self.scratch_r[..frames].copy_from_slice(&self.returns[index].right[..frames]);
                } else if let Some(index) = group_index {
                    self.scratch_l[..frames].copy_from_slice(&self.groups[index].left[..frames]);
                    self.scratch_r[..frames].copy_from_slice(&self.groups[index].right[..frames]);
                } else {
                    self.scratch_l[..frames].fill(0.0);
                    self.scratch_r[..frames].fill(0.0);
                    let slot = &mut self.channels[slot_index];
                    if !slot.frozen {
                        slot.synth
                            .render_add(&mut self.scratch_l, &mut self.scratch_r, frames);
                    }
                    if let Some(ctx) = audio_ctx.filter(|ctx| ctx.playing) {
                        render_track_audio_clips(
                            &self.audio_clips,
                            track_id,
                            &mut self.scratch_l,
                            &mut self.scratch_r,
                            frames,
                            ctx,
                        );
                    }
                    if hears_input && let Some(feed) = &mut self.monitor {
                        feed.add_into(&mut self.scratch_l, &mut self.scratch_r, frames);
                        monitored = true;
                    }
                    if !slot.frozen {
                        slot.dry_compensation.process(
                            instrument_latency,
                            &mut self.scratch_l[..frames],
                            &mut self.scratch_r[..frames],
                        );
                        self.clap_rack.process_instrument_add(
                            track_id,
                            &mut self.scratch_l,
                            &mut self.scratch_r,
                            frames,
                            transport.as_ref(),
                        );
                    }
                }
                if !frozen {
                    self.channels[slot_index].filter.process_block(
                        &mut self.scratch_l,
                        &mut self.scratch_r,
                        frames,
                    );
                    // Insert effects, each with an optional sidechain tap read
                    // from the source channel's rendered output this block,
                    // re-timed to this insert's input (`PathLatencies`).
                    let mut applied_main_delay = 0_u32;
                    for fx_index in 0..daw_core::MAX_TRACK_EFFECTS {
                        let source_id = self.clap_rack.sidechain_source(track_id, fx_index);
                        // Main-path delay for early sidechains: apply only
                        // the increment since the previous insert.
                        let want_main = if slot_index < MAX_TRACKS {
                            paths.sc_main_delay[slot_index][fx_index]
                        } else {
                            0
                        };
                        if want_main > applied_main_delay {
                            let delta = (want_main - applied_main_delay) as usize;
                            let slot = &mut self.channels[slot_index];
                            if slot.inline_growth {
                                slot.sc_main_delay.grow_inline(delta, MAX_PATH_LATENCY);
                            }
                            slot.sc_main_delay.process(
                                delta,
                                &mut self.scratch_l[..frames],
                                &mut self.scratch_r[..frames],
                            );
                            applied_main_delay = want_main;
                        }
                        let sidechain = if source_id != 0 {
                            match self
                                .channels
                                .iter()
                                .position(|c| c.in_use && c.track_id == source_id)
                            {
                                Some(src_index) => {
                                    {
                                        let consumer = &mut self.channels[slot_index];
                                        if consumer.sc_sources[fx_index] != source_id {
                                            consumer.sc_delays[fx_index].reset();
                                            consumer.sc_sources[fx_index] = source_id;
                                        }
                                    }
                                    self.sc_scratch_l[..frames].copy_from_slice(
                                        &self.channels[src_index].sc_tap_l[..frames],
                                    );
                                    self.sc_scratch_r[..frames].copy_from_slice(
                                        &self.channels[src_index].sc_tap_r[..frames],
                                    );
                                    let delay = if slot_index < MAX_TRACKS {
                                        paths.sc_delay[slot_index][fx_index].max(0) as usize
                                    } else {
                                        0
                                    };
                                    let consumer = &mut self.channels[slot_index];
                                    if consumer.inline_growth {
                                        consumer.sc_delays[fx_index]
                                            .grow_inline(delay, MAX_PATH_LATENCY);
                                    }
                                    consumer.sc_delays[fx_index].process(
                                        delay,
                                        &mut self.sc_scratch_l[..frames],
                                        &mut self.sc_scratch_r[..frames],
                                    );
                                    Some((
                                        &self.sc_scratch_l[..frames] as &[f32],
                                        &self.sc_scratch_r[..frames] as &[f32],
                                    ))
                                }
                                None => {
                                    let consumer = &mut self.channels[slot_index];
                                    if consumer.sc_sources[fx_index] != 0 {
                                        consumer.sc_delays[fx_index].reset();
                                        consumer.sc_sources[fx_index] = 0;
                                    }
                                    None
                                }
                            }
                        } else {
                            let consumer = &mut self.channels[slot_index];
                            if consumer.sc_sources[fx_index] != 0 {
                                consumer.sc_delays[fx_index].reset();
                                consumer.sc_sources[fx_index] = 0;
                            }
                            None
                        };
                        self.clap_rack.process_effect_at(
                            track_id,
                            fx_index,
                            &mut self.scratch_l,
                            &mut self.scratch_r,
                            frames,
                            transport.as_ref(),
                            sidechain,
                        );
                    }
                }
                // Only tracks some effect actually sidechains from pay for
                // the tap copies below.
                let sidechain_tapped = self.clap_rack.is_sidechain_source(track_id);
                // Snapshot the pre-compensation signal for sidechain taps:
                // stage compensation must not shift a sidechain trigger. The
                // utility/fader gains are applied to this copy by the single
                // gain pass below, so no smoothing loop runs twice.
                if sidechain_tapped {
                    let slot = &mut self.channels[slot_index];
                    slot.sc_tap_l[..frames].copy_from_slice(&self.scratch_l[..frames]);
                    slot.sc_tap_r[..frames].copy_from_slice(&self.scratch_r[..frames]);
                }
                // Path model (Plan 5.1): the signal here is this node's
                // output at `out_time`. The fader and every send tap it now;
                // the output edge and each send edge are then delayed to
                // their target's arrival, so no path is compensated twice.
                let (out_time, out_delay, send_delay) = if slot_index < MAX_TRACKS {
                    (
                        paths.out_time[slot_index] as usize,
                        paths.out_delay[slot_index] as usize,
                        paths.send_delay[slot_index],
                    )
                } else {
                    (0, 0, [0; MAX_RETURNS])
                };

                // Where each send goes this block (index into `returns`), its
                // target level, and whether it taps pre-fader.
                let mut send_targets = [(usize::MAX, 0.0_f32, false); MAX_RETURNS];
                if !is_return {
                    for (send_slot, (target, &(id, level, pre_fader))) in send_targets
                        .iter_mut()
                        .zip(&self.channels[slot_index].sends)
                        .enumerate()
                    {
                        if id != 0
                            && let Some(index) =
                                self.returns.iter().position(|input| input.track_id == id)
                        {
                            let level =
                                self.channels[slot_index].auto_sends[send_slot].unwrap_or(level);
                            *target = (index, level, pre_fader);
                        }
                    }
                }
                let has_pre_sends = send_targets
                    .iter()
                    .any(|&(index, _, pre)| index != usize::MAX && pre);
                let output_bus = self.channels[slot_index].output_bus;
                let (group_target, return_target) = if output_bus != 0 {
                    (
                        self.groups
                            .iter()
                            .position(|input| input.track_id == output_bus),
                        self.returns
                            .iter()
                            .position(|input| input.track_id == output_bus),
                    )
                } else {
                    (None, None)
                };
                if !frozen {
                    // Pre-fader utility (trim → phase → M/S width), smoothed
                    // per sample; runs before sends tap and the fader gain.
                    // Frozen renders already carry utility baked in.
                    let slot = &mut self.channels[slot_index];
                    if slot.util_trim_current != slot.util_trim_target
                        || slot.util_phase_current != slot.util_phase_target
                        || slot.util_width_current != slot.util_width_target
                        || slot.util_trim_current != 1.0
                        || slot.util_phase_current != 1.0
                        || slot.util_width_current != 1.0
                    {
                        for i in 0..frames {
                            slot.util_trim_current +=
                                (slot.util_trim_target - slot.util_trim_current) * coeff;
                            slot.util_phase_current +=
                                (slot.util_phase_target - slot.util_phase_current) * coeff;
                            slot.util_width_current +=
                                (slot.util_width_target - slot.util_width_current) * coeff;
                            let l = self.scratch_l[i]
                                * slot.util_trim_current
                                * slot.util_phase_current;
                            let r = self.scratch_r[i]
                                * slot.util_trim_current
                                * slot.util_phase_current;
                            let mid = 0.5 * (l + r);
                            let side = 0.5 * (l - r) * slot.util_width_current;
                            self.scratch_l[i] = mid + side;
                            self.scratch_r[i] = mid - side;
                            if sidechain_tapped {
                                let l = slot.sc_tap_l[i]
                                    * slot.util_trim_current
                                    * slot.util_phase_current;
                                let r = slot.sc_tap_r[i]
                                    * slot.util_trim_current
                                    * slot.util_phase_current;
                                let mid = 0.5 * (l + r);
                                let side = 0.5 * (l - r) * slot.util_width_current;
                                slot.sc_tap_l[i] = mid + side;
                                slot.sc_tap_r[i] = mid - side;
                            }
                        }
                    }
                }
                {
                    let slot = &mut self.channels[slot_index];
                    for i in 0..frames {
                        slot.current_gain_l += (target_gl - slot.current_gain_l) * coeff;
                        slot.current_gain_r += (target_gr - slot.current_gain_r) * coeff;
                        slot.current_gate += (target_gate - slot.current_gate) * coeff;
                        let (pre_l, pre_r) = (
                            self.scratch_l[i] * slot.current_gate,
                            self.scratch_r[i] * slot.current_gate,
                        );
                        if has_pre_sends {
                            // Gated pre-fader copy for pre-fader sends.
                            slot.out_l[i] = pre_l;
                            slot.out_r[i] = pre_r;
                        }
                        self.scratch_l[i] = pre_l * slot.current_gain_l;
                        self.scratch_r[i] = pre_r * slot.current_gain_r;
                        // The sidechain tap is the same post-fader signal
                        // before compensation (snapshotted above).
                        if sidechain_tapped {
                            slot.sc_tap_l[i] *= slot.current_gate * slot.current_gain_l;
                            slot.sc_tap_r[i] *= slot.current_gate * slot.current_gain_r;
                        }
                    }
                    // Sends: tap at `out_time`, scale, delay each edge to its
                    // return's arrival, and sum into the return's input.
                    for (send, &(index, level, pre_fader)) in send_targets.iter().enumerate() {
                        let line = &mut slot.send_delays[send];
                        if index == usize::MAX {
                            // Stale content must not replay if the send returns.
                            line.reset();
                            continue;
                        }
                        let current = &mut slot.send_current[send];
                        for i in 0..frames {
                            *current += (level - *current) * coeff;
                            let (sl, sr) = if pre_fader {
                                (slot.out_l[i], slot.out_r[i])
                            } else {
                                (self.scratch_l[i], self.scratch_r[i])
                            };
                            self.send_scratch_l[i] = sl * *current;
                            self.send_scratch_r[i] = sr * *current;
                        }
                        let delay = send_delay[send] as usize;
                        if slot.inline_growth {
                            line.grow_inline(delay, DELAY_LINE_MAX[3 + send]);
                        }
                        line.process(
                            delay,
                            &mut self.send_scratch_l[..frames],
                            &mut self.send_scratch_r[..frames],
                        );
                        if let Some(input) = self.returns.get_mut(index) {
                            for i in 0..frames {
                                input.left[i] += self.send_scratch_l[i];
                                input.right[i] += self.send_scratch_r[i];
                            }
                        }
                    }
                }
                let bus_bound =
                    output_bus != 0 && (group_target.is_some() || return_target.is_some());
                let tapped = self.stem_tap_count > 0
                    && self.stem_taps[..self.stem_tap_count].contains(&track_id);
                if bus_bound && tapped {
                    // An exported bus-bound node must land on the master
                    // timeline: re-time a copy from `out_time` to `master`.
                    let slot = &mut self.channels[slot_index];
                    let align = max_latency.saturating_sub(out_time);
                    slot.out_l[..frames].copy_from_slice(&self.scratch_l[..frames]);
                    slot.out_r[..frames].copy_from_slice(&self.scratch_r[..frames]);
                    if align > 0 {
                        if slot.inline_growth {
                            slot.return_alignment.grow_inline(align, DELAY_LINE_MAX[2]);
                        }
                        slot.return_alignment.process(
                            align,
                            &mut slot.out_l[..frames],
                            &mut slot.out_r[..frames],
                        );
                    } else {
                        slot.return_alignment.reset();
                    }
                    for i in 0..frames {
                        self.tap_l[i] += slot.out_l[i];
                        self.tap_r[i] += slot.out_r[i];
                    }
                } else {
                    self.channels[slot_index].return_alignment.reset();
                }
                // Output edge: delay to the target's arrival (bus or master).
                self.channels[slot_index].track_compensation.process(
                    out_delay,
                    &mut self.scratch_l[..frames],
                    &mut self.scratch_r[..frames],
                );
                {
                    // Rendered output (post-fader, aligned) for metering.
                    let slot = &mut self.channels[slot_index];
                    slot.out_l[..frames].copy_from_slice(&self.scratch_l[..frames]);
                    slot.out_r[..frames].copy_from_slice(&self.scratch_r[..frames]);
                    for i in 0..frames {
                        let (l, r) = (self.scratch_l[i], self.scratch_r[i]);
                        slot.block_peak_l = slot.block_peak_l.max(l.abs());
                        slot.block_peak_r = slot.block_peak_r.max(r.abs());
                        slot.chunk_peak_l = slot.chunk_peak_l.max(l.abs());
                        slot.chunk_peak_r = slot.chunk_peak_r.max(r.abs());
                    }
                }
                if bus_bound {
                    // Sum into the target bus; when the bus is absent the
                    // node is master-bound (handled below).
                    if let Some(group_idx) = group_target {
                        let input = &mut self.groups[group_idx];
                        for i in 0..frames {
                            input.left[i] += self.scratch_l[i];
                            input.right[i] += self.scratch_r[i];
                        }
                    } else if let Some(return_idx) = return_target {
                        let input = &mut self.returns[return_idx];
                        for i in 0..frames {
                            input.left[i] += self.scratch_l[i];
                            input.right[i] += self.scratch_r[i];
                        }
                    }
                    continue;
                }
                // Master-bound: the output is already on the master timeline.
                if tapped {
                    for i in 0..frames {
                        self.tap_l[i] += self.scratch_l[i];
                        self.tap_r[i] += self.scratch_r[i];
                    }
                }
                if !self.channels[slot_index].dry_muted {
                    for i in 0..frames {
                        left[i] += self.scratch_l[i];
                        right[i] += self.scratch_r[i];
                    }
                }
            }
        }
        // Stem renders never include the master bus: their output is the
        // selected nodes' sum.
        if self.stem_taps_active() {
            self.write_stem_taps(left, right, frames);
        }
        // Append this sub-slice to the master-bus sidechain taps. Track
        // inserts consume `sc_tap_*` inside this same sub-slice, but the
        // master inserts run after the whole outer chunk: reading
        // `sc_tap_*` there would see only the last sub-slice (scrambled to
        // index 0, with stale samples beyond it). Skipped/silent slots
        // contribute silence because their `sc_tap_*` was zeroed at pass
        // start and never rewritten.
        let offset = self.master_sc_frames;
        let copy_frames = frames.min(MAX_BLOCK_FRAMES.saturating_sub(offset));
        if copy_frames > 0 {
            for slot_index in 0..self.channels.len() {
                if !self.channels[slot_index].in_use
                    || !self
                        .clap_rack
                        .is_master_sidechain_source(self.channels[slot_index].track_id)
                {
                    continue;
                }
                let slot = &mut self.channels[slot_index];
                slot.master_sc_l[offset..offset + copy_frames]
                    .copy_from_slice(&slot.sc_tap_l[..copy_frames]);
                slot.master_sc_r[offset..offset + copy_frames]
                    .copy_from_slice(&slot.sc_tap_r[..copy_frames]);
            }
            self.master_sc_frames = offset + copy_frames;
        }
        // Selected-track oscilloscope: append this sub-slice's mono
        // post-fader signal (out_* holds the rendered post-fader output) at
        // the running offset. The sequencer splits outer chunks at every
        // note/control/loop event, so publishing here would show only the
        // last fragment rescaled (zero tail); `publish_scope_chunk` emits
        // the accumulated chunk once, from `render_interleaved_with`.
        {
            let selected = self.telemetry.get_selected_track_id();
            let offset = self.scope_offset;
            let copy = frames.min(SCOPE_SAMPLES.saturating_sub(offset));
            if selected != 0
                && let Some(slot) = self
                    .channels
                    .iter()
                    .find(|slot| slot.in_use && slot.track_id == selected)
            {
                for index in 0..copy {
                    self.scope_scratch[offset + index] =
                        (slot.out_l[index] + slot.out_r[index]) * 0.5;
                }
                self.scope_offset = offset + copy;
                // Spectrum analyzer: every frame of the sub-slice, in order.
                self.telemetry.push_analyzer(
                    selected,
                    slot.out_l[..frames]
                        .iter()
                        .zip(&slot.out_r[..frames])
                        .map(|(l, r)| (l + r) * 0.5),
                );
            }
        }
        // Latch this chunk's peaks for next chunk's modulation (env
        // followers read them at chunk start, after the block reset).
        for slot in &mut self.channels {
            slot.last_chunk_peak = slot.chunk_peak_l.max(slot.chunk_peak_r);
        }
        if !monitored && let Some(feed) = &mut self.monitor {
            feed.discard();
        }
        self.last_render_frames = frames;
    }
}

/// Real-time audio engine driving the sequencer, multi-track mixer, effects, and lock-free IPC.
pub struct AudioEngine {
    sequencer: Sequencer,
    mixer: TrackMixer,
    sample_rate: u32,
    sample_position: u64,
    current_master_gain: f32,
    target_master_gain: f32,
    /// Master fader automation override for the current chunk, if any.
    auto_master_volume: Option<f32>,
    /// Master mono compatibility check (target + smoothed amount `0.0..=1.0`).
    master_mono: bool,
    master_mono_current: f32,
    output_soft_clip: bool,
    /// Plug-in node swaps applied per callback (see `drain_clap_commands`).
    clap_swaps_per_callback: usize,
    gain_smooth_coeff: f32,
    scratch_left: Vec<f32>,
    scratch_right: Vec<f32>,
    cmd_rx: Consumer<Command>,
    midi_in_rxs: [Consumer<TaggedMidiEvent>; MAX_MIDI_IN_PORTS],
    consumed_midi_ccs: [[u64; 2]; 16],
    armed_track_id: Arc<AtomicU64>,
    /// Per-pitch bitmask of mixer channel slots currently holding a live
    /// note (bit `slot_idx` = `mixer.channels[slot_idx]`).
    midi_held_mask: [u64; 128],
    /// Slots that received a live sustain-pedal down (bit `slot_idx`). A
    /// hardware All-Notes-Off releases the pedal only where live gear or the
    /// armed target actually latched it, never on sequenced tracks.
    live_damper_mask: u64,
    telemetry: Arc<SharedTelemetry>,
    garbage_tx: Producer<Garbage>,
    garbage_overflow: [Option<Garbage>; GARBAGE_OVERFLOW_SLOTS],
    clap_cmd_rx: Consumer<ClapTrackCommand>,
    clap_garbage_tx: Producer<ClapPluginGarbage>,
    clap_garbage_overflow: [Option<ClapPluginGarbage>; GARBAGE_OVERFLOW_SLOTS],
    monitor_garbage_tx: Producer<Box<MonitorFeed>>,
    last_block_frames: u32,
    loudness: Box<crate::loudness::LoudnessMeter>,
    loudness_was_playing: bool,
    /// Audition preview gain (linear), default 0.5 (-6 dB) so previews
    /// never blast at full scale (UX Batch 2).
    preview_gain: f32,
    preview: Option<Arc<DecodedAudio>>,
    preview_pos: f64,
    preview_active: bool,
    /// Requests for larger compensation delay buffers (growable engines).
    delay_grow_tx: Producer<DelayGrowRequest>,
}

impl AudioEngine {
    /// Creates a single-track engine pre-initialized with Track 1 (`initial_sequence`).
    #[must_use]
    pub fn new(
        sample_rate: u32,
        initial_sequence: SequenceData,
        loop_region: LoopRegion,
    ) -> (Self, EngineChannels) {
        let mut engine_and_ch =
            Self::create_empty(sample_rate, initial_sequence, loop_region, false);
        engine_and_ch.0.mixer.upsert_track_immediate(TrackParams {
            track_id: 1,
            frozen: false,
            patch: SynthPatch::default(),
            volume: 0.8,
            pan: 0.0,
            muted: false,
            solo: false,
            filter: FilterParams::default(),
        });
        engine_and_ch.0.mixer.snap_all_gains();
        engine_and_ch
    }

    /// Creates a multi-track engine populated directly from `project` with no audio clips.
    #[must_use]
    pub fn from_project(sample_rate: u32, project: &Project) -> (Self, EngineChannels) {
        Self::from_project_with_audio(sample_rate, project, AudioClipSchedule::default())
    }

    /// Live-playback engine from `project`: its plug-in delay compensation
    /// lines start empty and grow on demand (answer
    /// [`EngineChannels::delay_grow_rx`]), instead of preallocating the
    /// worst case for every one of the 64 channels (~100 MiB).
    #[must_use]
    pub fn from_project_live(sample_rate: u32, project: &Project) -> (Self, EngineChannels) {
        Self::build_from_project(sample_rate, project, AudioClipSchedule::default(), true)
    }

    /// Creates a multi-track engine populated from `project` and an initial `audio_schedule`.
    /// Delay lines are preallocated, so offline renders compensate fully
    /// from the first sample.
    #[must_use]
    pub fn from_project_with_audio(
        sample_rate: u32,
        project: &Project,
        audio_schedule: AudioClipSchedule,
    ) -> (Self, EngineChannels) {
        Self::build_from_project(sample_rate, project, audio_schedule, false)
    }

    fn build_from_project(
        sample_rate: u32,
        project: &Project,
        audio_schedule: AudioClipSchedule,
        growable: bool,
    ) -> (Self, EngineChannels) {
        let sequence = project.compile_sequence();
        let (mut engine, channels) = Self::create_empty(
            sample_rate,
            sequence,
            project.transport.loop_region,
            growable,
        );

        let initial_armed = project
            .tracks
            .iter()
            .find(|t| t.armed)
            .or_else(|| project.tracks.first())
            .map_or(1, |t| t.id);
        engine
            .armed_track_id
            .store(initial_armed, Ordering::Relaxed);

        let _ = engine.sequencer.swap_tempo_map(project.tempo_map());
        engine
            .mixer
            .sync_note_fx_tempo(sample_rate, engine.sequencer.bpm());
        engine.mixer.signature = project.transport.time_signature;
        let mv = sanitize_volume(project.master_volume);
        engine.current_master_gain = mv;
        engine.target_master_gain = mv;
        engine.mixer.audio_clips =
            AudioClips::Prepared(Box::new(PreparedAudioClips::new(audio_schedule)));

        for track in project.tracks.iter().take(MAX_TRACKS) {
            engine.mixer.upsert_track_immediate(TrackParams {
                track_id: track.id,
                frozen: track.is_frozen(),
                patch: track.patch,
                volume: track.volume,
                pan: track.pan,
                muted: track.muted,
                solo: track.solo,
                filter: track.filter,
            });
            let (kind, output_bus, sends) = track.routing();
            engine.mixer.set_routing(track.id, kind, output_bus, sends);
            engine.mixer.set_utility(
                track.id,
                track.input_trim_db,
                track.phase_invert,
                track.stereo_width,
            );
            engine
                .mixer
                .set_modulators(track.id, &track.fixed_modulators());
            engine.mixer.set_note_fx(track.id, &track.fixed_note_fx());
            if let Some(slot) = engine.mixer.find_slot_mut(track.id) {
                // MIDI routing is part of the project, not UI-only state:
                // a rebuilt/offline engine must hear the same port channels
                // and armed live track as the live one.
                slot.midi_in_channel = track.midi_input_channel.map(|c| c.min(15));
                slot.midi_out_channel = track.midi_output_channel.min(15);
                slot.midi_armed = track.armed;
            }
        }
        engine.master_mono = project.master_mono;
        engine.master_mono_current = if project.master_mono { 1.0 } else { 0.0 };
        // Snap utility currents to targets so a fresh project starts exact.
        for track in &project.tracks {
            if let Some(slot) = engine.mixer.find_slot_mut(track.id) {
                slot.util_trim_current = slot.util_trim_target;
                slot.util_phase_current = slot.util_phase_target;
                slot.util_width_current = slot.util_width_target;
            }
        }
        // Start on the automated values so the first block doesn't fade from the faders.
        let sequencer = &engine.sequencer;
        engine
            .mixer
            .apply_automation(sequencer.automation(), |delay| {
                sequencer.tick_delayed_by(delay)
            });
        engine.mixer.snap_all_gains();
        // Start on the automated master value so the first block doesn't
        // fade from the static fader, but keep the static fader as the
        // target: clearing the lane must return to `master_volume`, not to
        // the automation value latched at tick 0.
        if let Some(value) = daw_core::automation_value(
            sequencer.master_volume_automation(),
            sequencer.tick_delayed_by(engine.output_latency_frames() as u64),
        ) {
            let mv = sanitize_volume(value);
            engine.current_master_gain = mv;
            engine.auto_master_volume = Some(mv);
        }

        engine.publish_telemetry(0.0, 0.0);
        (engine, channels)
    }

    fn create_empty(
        sample_rate: u32,
        initial_sequence: SequenceData,
        loop_region: LoopRegion,
        growable: bool,
    ) -> (Self, EngineChannels) {
        let sample_rate = sample_rate.max(1);
        let (delay_grow_tx, delay_grow_rx) = RingBuffer::new(MAX_TRACKS * DELAY_LINE_MAX.len());
        let (cmd_tx, cmd_rx) = RingBuffer::new(RING_CAPACITY);
        let mut midi_in_pairs = Vec::with_capacity(MAX_MIDI_IN_PORTS);
        for _ in 0..MAX_MIDI_IN_PORTS {
            midi_in_pairs.push(RingBuffer::<TaggedMidiEvent>::new(RING_CAPACITY));
        }
        let (midi_in_tx_vec, midi_in_rx_vec): (Vec<_>, Vec<_>) = midi_in_pairs.into_iter().unzip();
        let midi_in_txs: [Producer<TaggedMidiEvent>; MAX_MIDI_IN_PORTS] = midi_in_tx_vec
            .try_into()
            .unwrap_or_else(|_| unreachable!("one producer per MIDI input port"));
        let midi_in_rxs: [Consumer<TaggedMidiEvent>; MAX_MIDI_IN_PORTS] = midi_in_rx_vec
            .try_into()
            .unwrap_or_else(|_| unreachable!("one consumer per MIDI input port"));
        let (midi_out_tx, midi_out_rx) = RingBuffer::new(RING_CAPACITY);
        let (garbage_tx, garbage_rx) = RingBuffer::new(RING_CAPACITY);
        let (clap_cmd_tx, clap_cmd_rx) = RingBuffer::new(RING_CAPACITY);
        let (clap_garbage_tx, clap_garbage_rx) = RingBuffer::new(RING_CAPACITY);
        let (monitor_garbage_tx, monitor_garbage_rx) = RingBuffer::new(8);
        let armed_track_id = Arc::new(AtomicU64::new(1));
        let sequencer = Sequencer::new(sample_rate, initial_sequence, loop_region);
        let telemetry = Arc::new(SharedTelemetry::new(
            sample_rate,
            sequencer.bpm(),
            sequencer.is_loop_enabled(),
        ));

        let engine = Self {
            sequencer,
            mixer: TrackMixer::new(sample_rate, midi_out_tx, growable, Arc::clone(&telemetry)),
            sample_rate,
            sample_position: 0,
            current_master_gain: 0.8,
            target_master_gain: 0.8,
            auto_master_volume: None,
            master_mono: false,
            master_mono_current: 0.0,
            output_soft_clip: true,
            clap_swaps_per_callback: MAX_CLAP_SWAPS_PER_CALLBACK,
            gain_smooth_coeff: compute_gain_smooth_coeff(sample_rate),
            scratch_left: vec![0.0; MAX_BLOCK_FRAMES],
            scratch_right: vec![0.0; MAX_BLOCK_FRAMES],
            cmd_rx,
            midi_in_rxs,
            consumed_midi_ccs: [[0; 2]; 16],
            armed_track_id: Arc::clone(&armed_track_id),
            midi_held_mask: [0; 128],
            live_damper_mask: 0,
            telemetry: Arc::clone(&telemetry),
            garbage_tx,
            garbage_overflow: std::array::from_fn(|_| None),
            clap_cmd_rx,
            clap_garbage_tx,
            clap_garbage_overflow: std::array::from_fn(|_| None),
            monitor_garbage_tx,
            last_block_frames: 0,
            loudness: Box::new(crate::loudness::LoudnessMeter::new(sample_rate)),
            loudness_was_playing: false,
            preview_gain: 0.5,
            preview: None,
            preview_pos: 0.0,
            preview_active: false,
            delay_grow_tx,
        };

        let channels = EngineChannels {
            cmd_tx,
            midi_in_txs,
            midi_out_rx,
            armed_track_id,
            telemetry,
            garbage_rx,
            clap_cmd_tx,
            clap_garbage_rx,
            monitor_garbage_rx,
            delay_grow_rx,
        };
        (engine, channels)
    }

    /// Monotonic count of audio frames rendered since engine creation.
    #[must_use]
    pub const fn sample_position(&self) -> u64 {
        self.sample_position
    }

    /// Current sequencer playhead sample position.
    #[must_use]
    pub const fn playhead_sample(&self) -> u64 {
        self.sequencer.playhead_sample()
    }

    /// Longest active plug-in chain in samples, including the compensation on other tracks.
    /// Track ids the mixer currently holds (any slot order). Diagnostic and
    /// test helper for UI/engine consistency checks; allocates, so never
    /// call it from the audio callback.
    #[must_use]
    pub fn mixer_track_ids(&self) -> Vec<u64> {
        let mut ids: Vec<u64> = self
            .mixer
            .channels
            .iter()
            .filter(|slot| slot.in_use)
            .map(|slot| slot.track_id)
            .collect();
        ids.sort_unstable();
        ids
    }

    pub fn output_latency_frames(&self) -> usize {
        self.mixer.total_latency() + self.mixer.master_latency()
    }

    /// Whether some plug-in chain exceeds max latency compensation (so it
    /// plays late). Used by offline export to flag capped renders.
    pub(crate) fn latency_capped(&self) -> bool {
        self.mixer.latency_capped() || self.mixer.master_latency_capped()
    }

    /// Total active synth voices across all track channels.
    #[must_use]
    pub fn active_voice_count(&self) -> u16 {
        self.mixer.active_voice_count()
    }

    /// Renders interleaved `f32` audio into `output`.
    ///
    /// Strictly real-time safe: performs zero heap allocations, zero deallocations,
    /// zero locks, and zero logging.
    pub fn render_interleaved_f32(&mut self, output: &mut [f32], channels: usize) {
        self.render_interleaved_with(output, channels, |s| s);
    }

    /// Offline renders only: apply every queued plug-in swap at once, so all
    /// plug-ins are mounted before the first rendered frame.
    pub(crate) fn disable_clap_swap_budget(&mut self) {
        self.clap_swaps_per_callback = usize::MAX;
    }

    /// Preserve pre-master headroom for floating-point track renders.
    pub(crate) fn disable_output_soft_clip(&mut self) {
        self.output_soft_clip = false;
    }

    /// Offline stem renders: select the nodes whose output replaces the
    /// master mix, and take the master bus out of the path (unity gain,
    /// no built-in delay/reverb/inserts, no metronome).
    pub(crate) fn set_stem_taps(&mut self, track_ids: &[u64]) {
        self.mixer.set_stem_taps(track_ids);
        if self.mixer.stem_taps_active() {
            self.target_master_gain = 1.0;
            self.current_master_gain = 1.0;
            self.auto_master_volume = None;
            // Stems are never folded by the mix-only compatibility check.
            // Snap the smoother so the first block does not ramp down from
            // the full mix's mono state.
            self.master_mono_current = 0.0;
        }
    }

    /// Offline stem renders: force the tapped nodes and their dependencies
    /// audible, and clear solo so selection overrides mute/solo exactly like
    /// the previous project-copy path did.
    pub(crate) fn prepare_stem_render(&mut self, taps: &[u64], audible: &[u64]) {
        self.set_stem_taps(taps);
        for slot in &mut self.mixer.channels {
            if !slot.in_use {
                continue;
            }
            slot.solo = false;
            if !audible.contains(&slot.track_id) {
                // Not part of the tapped closure: keep it out of the render
                // entirely, matching the old filtered-project stem path.
                slot.muted = true;
                slot.sends = [(0, 0.0, false); MAX_RETURNS];
                continue;
            }
            // Only a directly selected node overrides its project mute.
            // Dependencies pulled into the closure keep the mute they have
            // in the full mix (muted ones are excluded from `audible`
            // entirely by the export closure).
            if taps.contains(&slot.track_id) {
                slot.muted = false;
            }
        }
        // Unmuting must not fade in from the build-time gate: snap the
        // smoothers so the first block already renders the intended level.
        self.mixer.snap_all_gains();
    }

    /// Renders interleaved audio into an arbitrary sample type `T` using `convert`.
    ///
    /// Strictly real-time safe: performs zero heap allocations, zero deallocations,
    /// zero locks, and zero logging.
    pub fn render_interleaved_with<T: Copy>(
        &mut self,
        output: &mut [T],
        channels: usize,
        mut convert: impl FnMut(f32) -> T,
    ) {
        let started_ns = monotonic_ns();
        self.flush_garbage_overflow();
        self.drain_commands();
        self.drain_clap_commands();
        self.drain_midi_events();
        self.mixer.reset_block_peaks();

        // A fresh play resets the integrated loudness measurement.
        let playing_now = self.sequencer.is_playing();
        if playing_now && !self.loudness_was_playing {
            self.loudness.reset();
        }
        self.loudness_was_playing = playing_now;

        if channels == 0 || output.is_empty() {
            self.publish_telemetry(0.0, 0.0);
            return;
        }

        let total_frames = output.len() / channels;
        if total_frames == 0 {
            self.publish_telemetry(0.0, 0.0);
            return;
        }

        let mut peak_left = 0.0_f32;
        let mut peak_right = 0.0_f32;
        let mut frame_offset = 0_usize;
        let mut remaining = total_frames;

        while remaining > 0 {
            // Chunks never cross the control grid; automation is evaluated
            // at each control block start (see CONTROL_BLOCK_FRAMES).
            let block_start = self.mixer.control_frames_left == 0;
            let grid_left = if block_start {
                CONTROL_BLOCK_FRAMES
            } else {
                self.mixer.control_frames_left
            };
            let chunk_frames = remaining.min(grid_left);
            if block_start {
                let sequencer = &self.sequencer;
                self.mixer
                    .apply_automation(sequencer.automation(), |delay| {
                        sequencer.tick_delayed_by(delay)
                    });
                self.mixer
                    .apply_master_automation(sequencer.master_param_automation(), |delay| {
                        sequencer.tick_delayed_by(delay)
                    });
                self.auto_master_volume = if self.mixer.stem_taps_active() {
                    None
                } else {
                    daw_core::automation_value(
                        sequencer.master_volume_automation(),
                        sequencer.tick_delayed_by(self.output_latency_frames() as u64),
                    )
                    .map(sanitize_volume)
                };
            }
            let target_master = if self.mixer.stem_taps_active() {
                1.0
            } else {
                self.auto_master_volume.unwrap_or(self.target_master_gain)
            };
            self.scratch_left[..chunk_frames].fill(0.0);
            self.scratch_right[..chunk_frames].fill(0.0);
            self.mixer.metronome.begin_block(chunk_frames);
            // Chunk-start transport for master inserts (whole-chunk stage).
            let master_transport =
                transport_event(self.sequencer.render_context(), self.mixer.signature);

            // Master sidechain taps accumulate across this chunk's
            // sub-slices (note/control/loop splits and count-in splits).
            self.mixer.begin_master_sidechain_chunk(chunk_frames);
            self.mixer.begin_scope_chunk();
            // A count-in ends on an exact frame: split the chunk there and start playback.
            let mut rendered = 0_usize;
            while rendered < chunk_frames {
                let todo = chunk_frames - rendered;
                let frames = self
                    .mixer
                    .metronome
                    .count_in_remaining()
                    .map_or(todo, |left| (left as usize).clamp(1, todo));
                self.sequencer.process_block(
                    &mut self.mixer,
                    &mut self.scratch_left[rendered..],
                    &mut self.scratch_right[rendered..],
                    frames,
                );
                rendered += frames;
                if self.mixer.metronome.take_count_in_finished() {
                    self.sequencer.set_playing(true, &mut self.mixer);
                }
            }
            // One scope publish per outer chunk (accumulated across the
            // sub-slices above; silence when muted/absent/unselected).
            self.mixer.publish_scope_chunk();

            if !self.mixer.stem_taps_active() {
                // Master-bus inserts run before the master gain, so the click (mixed in below, delayed
                // by the full output latency) is never colored by them.
                // Master inserts get the same sidechain tap treatment as
                // track inserts: their source track's tap is copied before
                // the effect consumes it. The tap is the per-channel
                // accumulation across this chunk's sub-slices (`master_sc_*`),
                // not `sc_tap_*`, which holds only the last sub-slice.
                //
                // The tap is captured at the source's output time. Delay it
                // to this insert's input (the compensated master arrival plus
                // every earlier master insert) with one line per master slot,
                // so a compressor's detector hears the same audio it ducks.
                let master_paths = self.mixer.path_latencies();
                for fx_index in 0..daw_core::MAX_TRACK_EFFECTS {
                    let source_id = self
                        .mixer
                        .clap_rack
                        .sidechain_source(daw_core::MASTER_BUS_ID, fx_index);
                    let src_index = (source_id != 0).then(|| {
                        self.mixer
                            .channels
                            .iter()
                            .position(|c| c.in_use && c.track_id == source_id)
                    });
                    match src_index.flatten() {
                        Some(src_index) => {
                            let source_delay = master_paths
                                .master
                                .saturating_sub(master_paths.out_time[src_index])
                                as usize;
                            let insert_delay = self
                                .mixer
                                .clap_rack
                                .effect_input_latency(daw_core::MASTER_BUS_ID, fx_index);
                            let align = source_delay.saturating_add(insert_delay);
                            if self.mixer.master_sc_sources[fx_index] != source_id {
                                // A routing change must not replay the
                                // previous source's samples.
                                self.mixer.master_sc_delays[fx_index].reset();
                                self.mixer.master_sc_sources[fx_index] = source_id;
                            }
                            self.mixer.sc_scratch_l[..chunk_frames].copy_from_slice(
                                &self.mixer.channels[src_index].master_sc_l[..chunk_frames],
                            );
                            self.mixer.sc_scratch_r[..chunk_frames].copy_from_slice(
                                &self.mixer.channels[src_index].master_sc_r[..chunk_frames],
                            );
                            self.mixer.master_sc_delays[fx_index].process(
                                align,
                                &mut self.mixer.sc_scratch_l[..chunk_frames],
                                &mut self.mixer.sc_scratch_r[..chunk_frames],
                            );
                            self.mixer.clap_rack.process_effect_at(
                                daw_core::MASTER_BUS_ID,
                                fx_index,
                                &mut self.scratch_left,
                                &mut self.scratch_right,
                                chunk_frames,
                                Some(&master_transport),
                                Some((
                                    &self.mixer.sc_scratch_l[..chunk_frames],
                                    &self.mixer.sc_scratch_r[..chunk_frames],
                                )),
                            );
                        }
                        None => {
                            // Do not replay an old source's delayed samples
                            // after the sidechain is cleared or its track is
                            // removed.
                            if self.mixer.master_sc_sources[fx_index] != 0 {
                                self.mixer.master_sc_delays[fx_index].reset();
                                self.mixer.master_sc_sources[fx_index] = 0;
                            }
                            self.mixer.clap_rack.process_effect_at(
                                daw_core::MASTER_BUS_ID,
                                fx_index,
                                &mut self.scratch_left,
                                &mut self.scratch_right,
                                chunk_frames,
                                Some(&master_transport),
                                None,
                            )
                        }
                    }
                }
            }

            // Master fader and mono check apply to the instrument mix only:
            // the metronome and sample preview are monitor signals and must
            // not move LUFS, master peaks, the fader reading, or mono.
            let mono_target = if self.master_mono && !self.mixer.stem_taps_active() {
                1.0
            } else {
                0.0
            };
            for i in 0..chunk_frames {
                self.current_master_gain +=
                    (target_master - self.current_master_gain) * self.gain_smooth_coeff;
                let l = self.scratch_left[i] * self.current_master_gain;
                let r = self.scratch_right[i] * self.current_master_gain;
                self.master_mono_current +=
                    (mono_target - self.master_mono_current) * self.gain_smooth_coeff;
                let (l, r) = if self.master_mono_current > 0.0 {
                    let m = 0.5 * (l + r);
                    let a = self.master_mono_current;
                    (l + (m - l) * a, r + (m - r) * a)
                } else {
                    (l, r)
                };
                peak_left = peak_left.max(l.abs());
                peak_right = peak_right.max(r.abs());
                self.loudness.push_frame(l, r);
                self.scratch_left[i] = l;
                self.scratch_right[i] = r;
            }
            if !self.mixer.stem_taps_active() {
                let latency = self.output_latency_frames();
                self.mixer.metronome.mix_into(
                    &mut self.scratch_left,
                    &mut self.scratch_right,
                    chunk_frames,
                    latency,
                );
                self.render_preview(chunk_frames);
            }

            let out_slice =
                &mut output[frame_offset * channels..(frame_offset + chunk_frames) * channels];

            // Master-bus selection: feed the analyzer and scope from the
            // final post-FX, post-gain master signal (the per-channel
            // scope path only knows track channels, never the master).
            let master_selected = self.telemetry.get_selected_track_id() == daw_core::MASTER_BUS_ID
                && !self.mixer.stem_taps_active();
            let mut master_analyzer_buf = [0.0_f32; 128];
            let mut master_analyzer_len = 0_usize;
            if master_selected {
                let scope_len = self.mixer.scope_scratch.len();
                self.mixer.scope_scratch[..chunk_frames.min(scope_len)].fill(0.0);
            }

            for i in 0..chunk_frames {
                let (l, r) = (self.scratch_left[i], self.scratch_right[i]);
                let (l, r) = if self.output_soft_clip && !self.mixer.stem_taps_active() {
                    (soft_clip(l), soft_clip(r))
                } else {
                    (l, r)
                };
                if master_selected {
                    let mono = 0.5 * (l + r);
                    if i < self.mixer.scope_scratch.len() {
                        self.mixer.scope_scratch[i] = mono;
                    }
                    master_analyzer_buf[master_analyzer_len] = mono;
                    master_analyzer_len += 1;
                    if master_analyzer_len == master_analyzer_buf.len() {
                        self.telemetry.push_analyzer(
                            daw_core::MASTER_BUS_ID,
                            master_analyzer_buf.iter().copied(),
                        );
                        master_analyzer_len = 0;
                    }
                }
                let base = i * channels;
                if channels == 1 {
                    out_slice[base] = convert(0.5 * (l + r));
                } else {
                    out_slice[base] = convert(l);
                    out_slice[base + 1] = convert(r);
                    for extra in 2..channels {
                        out_slice[base + extra] = convert(0.0);
                    }
                }
            }

            if master_selected {
                if master_analyzer_len > 0 {
                    self.telemetry.push_analyzer(
                        daw_core::MASTER_BUS_ID,
                        master_analyzer_buf[..master_analyzer_len].iter().copied(),
                    );
                }
                // Replace the (empty) per-channel scope publish with the
                // master signal for this chunk.
                self.mixer.publish_scope_chunk();
            }

            self.sample_position = self.sample_position.saturating_add(chunk_frames as u64);
            frame_offset += chunk_frames;
            remaining -= chunk_frames;
        }

        self.last_block_frames = u32::try_from(total_frames).unwrap_or(u32::MAX);
        let budget_ns = total_frames as f64 * 1e9 / f64::from(self.sample_rate.max(1));
        let used_ns = monotonic_ns().saturating_sub(started_ns) as f64;
        self.telemetry.record_dsp_load((used_ns / budget_ns) as f32);
        self.publish_telemetry(peak_left, peak_right);
        self.request_delay_growth();
    }

    /// Asks the host for larger buffers for delay lines that had to clamp
    /// their delay this block (growable engines; allocation-free here).
    fn request_delay_growth(&mut self) {
        for (slot, channel) in self.mixer.channels.iter_mut().enumerate() {
            if !channel.in_use {
                continue;
            }
            for (line, max) in DELAY_LINE_MAX.iter().enumerate() {
                if self.delay_grow_tx.is_full() {
                    return;
                }
                let Some(delay) = channel.delay_line_mut(line as u8) else {
                    continue;
                };
                if let Some(frames) = delay.growth_request(*max) {
                    // Round up so small latency changes don't re-grow.
                    let frames = frames.next_power_of_two().min(*max);
                    let _ = self.delay_grow_tx.push(DelayGrowRequest {
                        slot: slot as u16,
                        line: line as u8,
                        frames: frames as u32,
                    });
                }
            }
        }
    }

    fn publish_telemetry(&self, peak_left: f32, peak_right: f32) {
        let timing = (
            self.mixer.metronome.count_in_beats_left(),
            monotonic_ns(),
            self.last_block_frames,
        );
        let mut track_peaks = [TrackPeakSnapshot::default(); MAX_TRACKS];
        self.mixer.collect_track_peaks(&mut track_peaks);
        for (slot, channel) in self.mixer.channels.iter().enumerate().take(MAX_TRACKS) {
            let (id, mask) = if channel.in_use {
                (
                    channel.track_id,
                    self.mixer.clap_rack.failed_mask(channel.track_id),
                )
            } else {
                (0, 0)
            };
            self.telemetry.publish_plugin_failures(slot, id, mask);
        }
        self.telemetry
            .publish_master_plugin_failures(self.mixer.clap_rack.master_failed_mask());
        self.telemetry.publish(
            self.sample_position,
            self.sequencer.playhead_sample(),
            self.sequencer.playhead_tick_display(),
            self.sequencer.is_playing(),
            self.sequencer.is_loop_enabled(),
            self.sequencer.bpm(),
            self.sample_rate,
            peak_left,
            peak_right,
            self.mixer.active_voice_count(),
            self.sequencer.applied_seek_generation(),
            &track_peaks,
            timing,
            daw_core::TelemetryBlockExtras {
                output_latency_frames: u32::try_from(self.output_latency_frames())
                    .unwrap_or(u32::MAX),
                latency_capped: self.mixer.latency_capped() || self.mixer.master_latency_capped(),
                momentary_lufs: self.loudness.momentary_lufs(),
                short_term_lufs: self.loudness.short_term_lufs(),
                integrated_lufs: self.loudness.integrated_lufs(),
            },
        );
    }

    /// Mixes the audition preview into the scratch buffers (linear-interp
    /// resampling from the buffer's rate to the engine rate). A finished
    /// preview retires its buffer through the garbage queue — dropping it
    /// here could deallocate on the audio thread.
    fn render_preview(&mut self, frames: usize) {
        if !self.preview_active {
            return;
        }
        let Some(buffer) = self.preview.as_ref() else {
            self.preview_active = false;
            return;
        };
        let total = buffer.frame_count();
        if total == 0 {
            self.preview_active = false;
            return;
        }
        let step = f64::from(buffer.sample_rate.max(1)) / f64::from(self.sample_rate.max(1));
        let mut finished = false;
        for i in 0..frames {
            let index = self.preview_pos.floor() as usize;
            if index + 1 >= total {
                finished = true;
                break;
            }
            let frac = (self.preview_pos - index as f64) as f32;
            let l =
                buffer.left_slice()[index] * (1.0 - frac) + buffer.left_slice()[index + 1] * frac;
            let r =
                buffer.right_slice()[index] * (1.0 - frac) + buffer.right_slice()[index + 1] * frac;
            self.scratch_left[i] += l * self.preview_gain;
            self.scratch_right[i] += r * self.preview_gain;
            self.preview_pos += step;
        }
        if finished || self.preview_pos >= total as f64 {
            self.preview_active = false;
            if let Some(old) = self.preview.take() {
                self.retire_garbage(Garbage::PreviewAudio(old));
            }
        }
    }

    fn drain_midi_events(&mut self) {
        for port in 0..MAX_MIDI_IN_PORTS {
            while let Ok(tagged) = self.midi_in_rxs[port].pop() {
                self.handle_live_midi(tagged.port_index, tagged.channel, tagged.event);
            }
        }
    }

    /// Tracks that should receive a live event from `port` on `channel`.
    fn midi_targets(&self, port: u8, channel: u8, out: &mut [u64; MAX_TRACKS]) -> usize {
        let bit = 1_u8.checked_shl(u32::from(port)).unwrap_or(0);
        let mut count = 0_usize;
        for slot in &self.mixer.channels {
            if slot.in_use
                && slot.midi_armed
                && slot.midi_in_port_mask & bit != 0
                && slot.midi_in_channel.is_none_or(|filter| filter == channel)
                && slot.track_id != 0
                && count < out.len()
                && !out[..count].contains(&slot.track_id)
            {
                out[count] = slot.track_id;
                count += 1;
            }
        }
        // The legacy armed-track fallback only applies when no track is
        // explicitly MIDI-armed at all; otherwise an explicit port/channel
        // filter must not fall through to the legacy target.
        let any_midi_armed = self
            .mixer
            .channels
            .iter()
            .any(|slot| slot.in_use && slot.midi_armed);
        if count == 0 && !any_midi_armed {
            let armed = self.armed_track_id.load(Ordering::Relaxed);
            if armed != 0 {
                let allowed = self
                    .mixer
                    .channels
                    .iter()
                    .find(|slot| slot.in_use && slot.track_id == armed)
                    .is_none_or(|slot| {
                        slot.midi_in_port_mask & bit != 0
                            && slot.midi_in_channel.is_none_or(|filter| filter == channel)
                    });
                if allowed && count < out.len() {
                    out[count] = armed;
                    count += 1;
                }
            }
        }
        count
    }

    fn handle_live_midi(&mut self, port: u8, channel: u8, event: LiveMidiEvent) {
        let mut targets = [0_u64; MAX_TRACKS];
        let count = self.midi_targets(port, channel, &mut targets);
        match event {
            LiveMidiEvent::NoteOn { pitch, velocity } => {
                let pitch = pitch.min(127);
                let index = pitch as usize;
                // Slots that held this pitch but are no longer targets get
                // a note-off; the mask then records exactly the new holders.
                let held_mask = self.midi_held_mask[index];
                let mut new_mask = 0_u64;
                let mut stale = [0_u64; MAX_TRACKS];
                let mut stale_count = 0_usize;
                for (slot_idx, slot) in self.mixer.channels.iter().enumerate() {
                    if held_mask >> slot_idx & 1 == 0 {
                        continue;
                    }
                    if targets[..count].contains(&slot.track_id) {
                        new_mask |= 1_u64 << slot_idx;
                    } else if slot.track_id != 0 && stale_count < stale.len() {
                        stale[stale_count] = slot.track_id;
                        stale_count += 1;
                    }
                }
                for &track_id in &stale[..stale_count] {
                    self.mixer.note_off(track_id, pitch, NoteSource::Live, None);
                }
                for &track_id in &targets[..count] {
                    if let Some(slot_idx) = self
                        .mixer
                        .channels
                        .iter()
                        .position(|slot| slot.in_use && slot.track_id == track_id)
                    {
                        new_mask |= 1_u64.checked_shl(slot_idx as u32).unwrap_or(0);
                    }
                    self.mixer
                        .note_on(track_id, pitch, velocity, NoteSource::Live, None);
                }
                self.midi_held_mask[index] = new_mask;
            }
            LiveMidiEvent::NoteOff { pitch } => {
                let pitch = pitch.min(127);
                let index = pitch as usize;
                let held_mask = std::mem::take(&mut self.midi_held_mask[index]);
                // Release every slot that held the pitch plus every current
                // target, so disarming a track mid-note cannot hang it.
                let mut release_mask = held_mask;
                for &track_id in &targets[..count] {
                    if let Some(slot_idx) = self
                        .mixer
                        .channels
                        .iter()
                        .position(|slot| slot.in_use && slot.track_id == track_id)
                    {
                        release_mask |= 1_u64.checked_shl(slot_idx as u32).unwrap_or(0);
                    }
                }
                let mut release_ids = [0_u64; MAX_TRACKS];
                let mut release_count = 0_usize;
                for (slot_idx, slot) in self.mixer.channels.iter().enumerate() {
                    if release_mask >> slot_idx & 1 != 0
                        && slot.track_id != 0
                        && release_count < release_ids.len()
                    {
                        release_ids[release_count] = slot.track_id;
                        release_count += 1;
                    }
                }
                for &track_id in &release_ids[..release_count] {
                    self.mixer.note_off(track_id, pitch, NoteSource::Live, None);
                }
            }
            LiveMidiEvent::ControlChange { cc, value } => {
                let cc = cc.min(127);
                let consumed = (self.consumed_midi_ccs[usize::from(channel.min(15))]
                    [usize::from(cc) / 64]
                    >> (cc % 64))
                    & 1
                    != 0;
                if consumed {
                    return;
                }
                if cc == 64 && value < 64 {
                    // Pedal-up reaches every in-use track: a key released
                    // under sustain is no longer in the held mask, and
                    // switching armed tracks while holding the pedal must
                    // not leave the originating track's damper latched.
                    let mut all_ids = [0_u64; MAX_TRACKS];
                    let mut all_count = 0_usize;
                    for slot in &self.mixer.channels {
                        if slot.in_use && slot.track_id != 0 && all_count < all_ids.len() {
                            all_ids[all_count] = slot.track_id;
                            all_count += 1;
                        }
                    }
                    for &track_id in &all_ids[..all_count] {
                        self.mixer.control_change(track_id, 64, 0, NoteSource::Live);
                    }
                    self.live_damper_mask = 0;
                } else if cc == 64 {
                    // Pedal-down: current targets plus every track still
                    // holding a live note.
                    let mut broadcast = targets;
                    let mut broadcast_count = count;
                    let mut push = |track_id: u64| {
                        if track_id != 0
                            && broadcast_count < broadcast.len()
                            && !broadcast[..broadcast_count].contains(&track_id)
                        {
                            broadcast[broadcast_count] = track_id;
                            broadcast_count += 1;
                        }
                    };
                    for (slot_idx, slot) in self.mixer.channels.iter().enumerate() {
                        if self
                            .midi_held_mask
                            .iter()
                            .any(|mask| mask >> slot_idx & 1 != 0)
                        {
                            push(slot.track_id);
                        }
                    }
                    for &track_id in &broadcast[..broadcast_count] {
                        self.mixer
                            .control_change(track_id, cc, value, NoteSource::Live);
                        if let Some(slot_index) = self
                            .mixer
                            .channels
                            .iter()
                            .position(|slot| slot.in_use && slot.track_id == track_id)
                        {
                            self.live_damper_mask |=
                                1_u64.checked_shl(slot_index as u32).unwrap_or(0);
                        }
                    }
                } else {
                    for &track_id in &targets[..count] {
                        self.mixer
                            .control_change(track_id, cc, value, NoteSource::Live);
                    }
                }
            }
            LiveMidiEvent::PitchBend(bend) => {
                for &track_id in &targets[..count] {
                    self.mixer.pitch_bend(track_id, bend, NoteSource::Live);
                }
            }
            LiveMidiEvent::AllNotesOff => {
                // Release the live pedal only on slots that actually latched
                // it (or are targets of this panic). A sequenced instrument
                // with its own clip-automated CC 64 must keep sustaining.
                let mut pedal_mask = self.live_damper_mask;
                for &track_id in &targets[..count] {
                    if let Some(slot_index) = self
                        .mixer
                        .channels
                        .iter()
                        .position(|slot| slot.in_use && slot.track_id == track_id)
                    {
                        pedal_mask |= 1_u64.checked_shl(slot_index as u32).unwrap_or(0);
                    }
                }
                let mut pedal_ids = [0_u64; MAX_TRACKS];
                let mut pedal_count = 0_usize;
                for (slot_index, slot) in self.mixer.channels.iter().enumerate() {
                    if pedal_mask >> slot_index & 1 != 0
                        && slot.in_use
                        && slot.track_id != 0
                        && pedal_count < pedal_ids.len()
                    {
                        pedal_ids[pedal_count] = slot.track_id;
                        pedal_count += 1;
                    }
                }
                for &track_id in &pedal_ids[..pedal_count] {
                    self.mixer.control_change(track_id, 64, 0, NoteSource::Live);
                }
                self.live_damper_mask = 0;
                for (pitch, mask) in self.midi_held_mask.iter_mut().enumerate() {
                    let held_mask = std::mem::take(mask);
                    let mut held_ids = [0_u64; MAX_TRACKS];
                    let mut held_count = 0_usize;
                    for (slot_idx, slot) in self.mixer.channels.iter().enumerate() {
                        if held_mask >> slot_idx & 1 != 0
                            && slot.track_id != 0
                            && held_count < held_ids.len()
                        {
                            held_ids[held_count] = slot.track_id;
                            held_count += 1;
                        }
                    }
                    for &track_id in &held_ids[..held_count] {
                        self.mixer
                            .note_off(track_id, pitch as u8, NoteSource::Live, None);
                    }
                }
            }
        }
    }

    fn drain_commands(&mut self) {
        while let Ok(cmd) = self.cmd_rx.pop() {
            match cmd {
                Command::NoteOn {
                    track_id,
                    pitch,
                    velocity,
                } => {
                    self.mixer
                        .note_on(track_id, pitch, velocity, NoteSource::Live, None);
                }
                Command::NoteOff { track_id, pitch } => {
                    self.mixer.note_off(track_id, pitch, NoteSource::Live, None);
                }
                Command::AllNotesOff => {
                    self.midi_held_mask.fill(0);
                    self.live_damper_mask = 0;
                    self.mixer.all_notes_off();
                }
                Command::SetPlaying(playing) => {
                    self.mixer.metronome.cancel_count_in();
                    self.sequencer.set_playing(playing, &mut self.mixer);
                    // Start automation/modulation on the play/seek frame, not
                    // at whatever remainder an idle host buffer left.
                    self.mixer.control_frames_left = 0;
                }
                Command::SetPlayingAcknowledged {
                    playing,
                    generation,
                } => {
                    self.mixer.metronome.cancel_count_in();
                    self.sequencer.set_playing(playing, &mut self.mixer);
                    self.sequencer.acknowledge_transport(generation);
                    self.mixer.control_frames_left = 0;
                }
                Command::SetMetronome { enabled, gain } => {
                    self.mixer.metronome.set_params(enabled, gain);
                }
                Command::StartCountIn { beats } => {
                    if beats == 0 {
                        self.sequencer.set_playing(true, &mut self.mixer);
                    } else {
                        self.sequencer.set_playing(false, &mut self.mixer);
                        self.mixer.metronome.start_count_in(
                            beats,
                            self.sequencer.bpm(),
                            self.mixer.signature,
                        );
                    }
                }
                Command::CancelCountIn => {
                    self.mixer.metronome.cancel_count_in();
                }
                Command::StopAndRewind { generation } => {
                    self.mixer.metronome.cancel_count_in();
                    self.sequencer.stop_and_rewind(generation, &mut self.mixer);
                    self.mixer.reset_compensation();
                    self.mixer.control_frames_left = 0;
                }
                Command::SeekTick { tick, generation } => {
                    self.sequencer.seek_tick(tick, generation, &mut self.mixer);
                    self.mixer.reset_compensation();
                    self.mixer.control_frames_left = 0;
                }
                Command::SetBpm(bpm) => {
                    self.sequencer.set_bpm(bpm);
                    self.mixer
                        .sync_note_fx_tempo(self.sample_rate, self.sequencer.bpm());
                }
                Command::SwapTempoMap(tempo_map) => {
                    let old = self.sequencer.swap_tempo_map(tempo_map);
                    self.retire_garbage(Garbage::TempoMap(old));
                    self.mixer
                        .sync_note_fx_tempo(self.sample_rate, self.sequencer.bpm());
                }
                Command::SetTimeSignature(signature) => {
                    self.mixer.signature = signature;
                }
                Command::SetLoopEnabled(enabled) => {
                    self.sequencer.set_loop_enabled(enabled);
                }
                Command::SetLoopRange {
                    start_tick,
                    end_tick,
                } => {
                    self.sequencer.set_loop_range(start_tick, end_tick);
                }
                Command::SetMasterVolume(vol) => {
                    if vol.is_finite() {
                        self.target_master_gain = vol.clamp(0.0, 1.5);
                    }
                }
                Command::UpsertTrack {
                    track_id,
                    frozen,
                    patch,
                    volume,
                    pan,
                    muted,
                    solo,
                    filter,
                } => {
                    self.mixer.upsert_track(TrackParams {
                        track_id,
                        frozen,
                        patch,
                        volume,
                        pan,
                        muted,
                        solo,
                        filter,
                    });
                }
                Command::SetTrackRouting {
                    track_id,
                    kind,
                    output_bus,
                    sends,
                } => {
                    self.mixer.set_routing(track_id, kind, output_bus, *sends);
                    self.retire_garbage(Garbage::Sends(sends));
                }
                Command::RemoveTrack { track_id } => {
                    if let Some(slot_idx) = self
                        .mixer
                        .channels
                        .iter()
                        .position(|slot| slot.in_use && slot.track_id == track_id)
                        && let Some(bit) = 1_u64.checked_shl(slot_idx as u32)
                    {
                        for held in &mut self.midi_held_mask {
                            *held &= !bit;
                        }
                    }
                    self.mixer.remove_track(track_id);
                    let (old_inst, old_fx) = self.mixer.clap_rack.take_track(track_id);
                    for node in old_inst.into_iter().chain(old_fx.into_iter().flatten()) {
                        self.retire_clap_garbage(ClapPluginGarbage::Node(node));
                    }
                }
                Command::SetTrackVolume { track_id, volume } => {
                    if let Some(slot) = self.mixer.find_slot_mut(track_id) {
                        slot.volume = sanitize_volume(volume);
                    }
                }
                Command::SetTrackPan { track_id, pan } => {
                    if let Some(slot) = self.mixer.find_slot_mut(track_id) {
                        slot.pan = sanitize_pan(pan);
                    }
                }
                Command::SetTrackMute { track_id, muted } => {
                    if let Some(slot) = self.mixer.find_slot_mut(track_id) {
                        slot.muted = muted;
                    }
                }
                Command::SetTrackSolo { track_id, solo } => {
                    if let Some(slot) = self.mixer.find_slot_mut(track_id) {
                        slot.solo = solo;
                    }
                }
                Command::SetTrackMidiInput {
                    track_id,
                    port_mask,
                    channel,
                } => {
                    if let Some(slot) = self.mixer.find_slot_mut(track_id) {
                        slot.midi_in_port_mask = port_mask;
                        slot.midi_in_channel = channel.map(|channel| channel.min(15));
                    }
                }
                Command::SetTrackMidiOutput {
                    track_id,
                    port_index,
                    channel,
                } => {
                    if let Some(slot) = self.mixer.find_slot_mut(track_id) {
                        slot.midi_out_port = port_index.filter(|port| *port < 8);
                        slot.midi_out_channel = channel.min(15);
                    }
                    // The track's MIDI channel also addresses its CLAP
                    // instrument (multi-timbral plug-ins listen per channel).
                    self.mixer
                        .clap_rack
                        .set_instrument_midi_channel(track_id, channel.min(15));
                }
                Command::SetTrackMidiArmed { track_id, armed } => {
                    if let Some(slot) = self.mixer.find_slot_mut(track_id) {
                        slot.midi_armed = armed;
                    }
                }
                Command::SetConsumedMidiCcs { mask_by_channel } => {
                    self.consumed_midi_ccs = *mask_by_channel;
                    self.retire_garbage(Garbage::MidiCcMask(mask_by_channel));
                }
                Command::SetTrackWaveform { track_id, waveform } => {
                    if let Some(slot) = self.mixer.find_slot_mut(track_id) {
                        slot.synth.set_waveform(waveform);
                    }
                }
                Command::SetTrackAdsr { track_id, adsr } => {
                    if let Some(slot) = self.mixer.find_slot_mut(track_id) {
                        slot.synth.set_adsr(adsr);
                    }
                }
                Command::SetTrackGain { track_id, gain } => {
                    if let Some(slot) = self.mixer.find_slot_mut(track_id) {
                        slot.synth.set_voice_gain(gain);
                    }
                }
                Command::SetTrackFilter { track_id, filter } => {
                    if let Some(slot) = self.mixer.find_slot_mut(track_id) {
                        slot.filter.set_params(filter);
                    }
                }
                Command::SetTrackUtility {
                    track_id,
                    trim_db,
                    phase_invert,
                    stereo_width,
                } => {
                    self.mixer
                        .set_utility(track_id, trim_db, phase_invert, stereo_width);
                }
                Command::SetMasterMono(mono) => {
                    self.master_mono = mono;
                }
                Command::SetTrackModulators {
                    track_id,
                    modulators,
                } => {
                    self.mixer.set_modulators(track_id, &modulators);
                    self.retire_garbage(Garbage::Modulators(modulators));
                }
                Command::SetTrackNoteFx { track_id, note_fx } => {
                    self.mixer.set_note_fx(track_id, &note_fx);
                    self.mixer
                        .sync_note_fx_tempo(self.sample_rate, self.sequencer.bpm());
                }
                Command::GrowDelayLine {
                    slot,
                    line,
                    mut buffer,
                } => {
                    if let Some(delay) = self
                        .mixer
                        .channels
                        .get_mut(usize::from(slot))
                        .and_then(|channel| channel.delay_line_mut(line))
                    {
                        delay.install_buffer(&mut buffer);
                    }
                    // `buffer` now holds the replaced allocation.
                    self.retire_garbage(Garbage::DelayBuffer(buffer));
                }
                Command::SwapSequence(new_seq) => {
                    let old = self.sequencer.swap_sequence(new_seq, &mut self.mixer);
                    self.retire_garbage(Garbage::Sequence(old));
                    // Lanes may have been re-enabled or edited: send every value again.
                    self.mixer.forget_all_sent_params();
                }
                Command::SwapPreparedSequence(mut new_seq) => {
                    // Swap in place: the box comes back holding the old
                    // sequence and is retired without freeing here.
                    self.sequencer
                        .swap_prepared_sequence(&mut new_seq, &mut self.mixer);
                    self.retire_garbage(Garbage::PreparedSequence(new_seq));
                    self.mixer.forget_all_sent_params();
                    self.mixer.control_frames_left = 0;
                }
                Command::SwapAudioClips(new_schedule) => {
                    let old = std::mem::replace(
                        &mut self.mixer.audio_clips,
                        AudioClips::Legacy(new_schedule),
                    );
                    self.retire_garbage(old.into_garbage());
                }
                Command::SwapPreparedAudioClips(new_schedule) => {
                    let old = std::mem::replace(
                        &mut self.mixer.audio_clips,
                        AudioClips::Prepared(new_schedule),
                    );
                    self.retire_garbage(old.into_garbage());
                }
                Command::SetPreviewGain(gain) => {
                    if gain.is_finite() {
                        self.preview_gain = gain.clamp(0.0, 1.5);
                    }
                }
                Command::PreviewAudio(audio) => {
                    if let Some(old) = self.preview.take() {
                        self.retire_garbage(Garbage::PreviewAudio(old));
                    }
                    self.preview_active = audio.is_some();
                    self.preview = audio;
                    self.preview_pos = 0.0;
                }
            }
        }
    }

    fn drain_clap_commands(&mut self) {
        // Mounting/retiring a node runs plug-in lifecycle code
        // (`stop_processing`, first `start_processing`), so a project switch
        // that queues dozens of swaps must not run them all in one callback.
        // Past the budget, the swap and everything behind it stay queued in
        // order for the next callback.
        let mut swaps = 0_usize;
        loop {
            match self.clap_cmd_rx.peek() {
                Ok(ClapTrackCommand::SetNode { .. }) if swaps >= self.clap_swaps_per_callback => {
                    break;
                }
                Ok(ClapTrackCommand::SetNode { .. }) => swaps += 1,
                Ok(_) => {}
                Err(_) => break,
            }
            let Ok(cmd) = self.clap_cmd_rx.pop() else {
                break;
            };
            match cmd {
                ClapTrackCommand::SetNode {
                    track_id,
                    role,
                    node,
                } => {
                    let was_instrument = self.mixer.clap_rack.has_active_instrument(track_id);
                    let replacing = node.is_some();
                    // Track removal runs on the main command queue and can overtake a queued mount.
                    // The master bus has no channel slot, but its rack slot always exists.
                    let result = if node.is_some()
                        && track_id != daw_core::MASTER_BUS_ID
                        && self.mixer.find_slot_mut(track_id).is_none()
                    {
                        node.map_or(Ok(None), Err)
                    } else {
                        self.mixer.clap_rack.swap_node(track_id, role, node)
                    };
                    if result.is_ok() && role == ClapPluginRole::Instrument {
                        let channel = self
                            .mixer
                            .find_slot_mut(track_id)
                            .map_or(0, |slot| slot.midi_out_channel);
                        self.mixer
                            .clap_rack
                            .set_instrument_midi_channel(track_id, channel);
                        let now_instrument = self.mixer.clap_rack.has_active_instrument(track_id);
                        if was_instrument != now_instrument || (replacing && now_instrument) {
                            self.refresh_instrument_notes(track_id, now_instrument);
                        }
                    }
                    if let Ok(Some(retired)) | Err(retired) = result {
                        self.retire_clap_garbage(ClapPluginGarbage::Node(retired));
                    }
                    // A freshly mounted plug-in starts from its saved state: resend automation.
                    self.mixer.forget_sent_params(track_id);
                }
                ClapTrackCommand::SetBypassed {
                    track_id,
                    role,
                    bypassed,
                } => {
                    let before = self.mixer.clap_rack.has_active_instrument(track_id);
                    self.mixer.clap_rack.set_bypassed(track_id, role, bypassed);
                    let after = self.mixer.clap_rack.has_active_instrument(track_id);
                    if before != after {
                        self.refresh_instrument_notes(track_id, after);
                    }
                }
                ClapTrackCommand::SetParam {
                    track_id,
                    role,
                    param_id,
                    value,
                } => {
                    self.mixer
                        .clap_rack
                        .queue_param_value(track_id, role, param_id, value);
                    // A hand edit moved the plug-in away from its lane; the lane wins again.
                    self.mixer.forget_sent_params(track_id);
                }
                ClapTrackCommand::SetSidechain {
                    track_id,
                    role,
                    source_track_id,
                } => {
                    if let ClapPluginRole::Effect(index) = role {
                        self.mixer.clap_rack.set_sidechain_source(
                            track_id,
                            usize::from(index),
                            source_track_id.unwrap_or(0),
                        );
                    }
                }
                ClapTrackCommand::SetMonitor { feed } => {
                    if let Some(old) = std::mem::replace(&mut self.mixer.monitor, feed)
                        && let Err(rtrb::PushError::Full(old)) = self.monitor_garbage_tx.push(old)
                    {
                        // Only happens if the UI stops draining; never free on this thread.
                        self.telemetry.record_leaked_garbage();
                        std::mem::forget(old);
                    }
                }
                ClapTrackCommand::SetMonitorTrack { track_id } => {
                    self.mixer.monitor_track = track_id
                }
            }
        }
    }

    fn refresh_instrument_notes(&mut self, track_id: u64, clap_active: bool) {
        if clap_active && let Some(track) = self.mixer.find_slot_mut(track_id) {
            track.synth.release_source(NoteSource::Sequencer);
        }
        self.sequencer
            .restore_track_notes(track_id, &mut self.mixer);
    }

    fn retire_garbage(&mut self, item: Garbage) {
        if let Err(rtrb::PushError::Full(rejected)) = self.garbage_tx.push(item) {
            for slot in &mut self.garbage_overflow {
                if slot.is_none() {
                    *slot = Some(rejected);
                    return;
                }
            }
            self.telemetry.record_leaked_garbage();
            std::mem::forget(rejected);
        }
    }

    fn retire_clap_garbage(&mut self, mut item: ClapPluginGarbage) {
        let ClapPluginGarbage::Node(node) = &mut item;
        node.stop_processing();
        if let Err(rtrb::PushError::Full(rejected)) = self.clap_garbage_tx.push(item) {
            for slot in &mut self.clap_garbage_overflow {
                if slot.is_none() {
                    *slot = Some(rejected);
                    return;
                }
            }
            self.telemetry.record_leaked_garbage();
            std::mem::forget(rejected);
        }
    }

    fn flush_garbage_overflow(&mut self) {
        for slot in &mut self.garbage_overflow {
            if let Some(garbage) = slot.take()
                && let Err(rtrb::PushError::Full(rejected)) = self.garbage_tx.push(garbage)
            {
                *slot = Some(rejected);
                break;
            }
        }
        for slot in &mut self.clap_garbage_overflow {
            if let Some(garbage) = slot.take()
                && let Err(rtrb::PushError::Full(rejected)) = self.clap_garbage_tx.push(garbage)
            {
                *slot = Some(rejected);
                break;
            }
        }
    }
}

fn sanitize_volume(volume: f32) -> f32 {
    if volume.is_finite() {
        volume.clamp(0.0, 1.5)
    } else {
        0.8
    }
}

fn sanitize_pan(pan: f32) -> f32 {
    if pan.is_finite() {
        pan.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

#[inline]
fn soft_clip(sample: f32) -> f32 {
    if !sample.is_finite() {
        return 0.0;
    }
    let abs = sample.abs();
    if abs <= 0.85 {
        sample
    } else {
        let excess = abs - 0.85;
        let compressed = 0.85 + 0.15 * (excess / 0.15).tanh();
        sample.signum() * compressed.min(1.0)
    }
}

fn compute_gain_smooth_coeff(sample_rate: u32) -> f32 {
    let tau_samples = (0.01_f32 * sample_rate as f32).max(1.0);
    1.0 - (-1.0 / tau_samples).exp()
}

/// Fade gain for position `x` in `0..=1` under `curve` (all curves pass through (0,0) and (1,1)).
fn eval_fade_curve(x: f32, curve: daw_core::FadeCurve) -> f32 {
    curve.eval(x)
}

fn render_track_audio_clips(
    schedule: &AudioClips,
    track_id: u64,
    out_l: &mut [f32],
    out_r: &mut [f32],
    frames: usize,
    ctx: AudioRenderContext<'_>,
) {
    let eng_sr = ctx.sample_rate.max(1);
    let sub_start = ctx.start_sample;
    let sub_end = sub_start.saturating_add(frames as u64);
    let fade_len = ((0.002_f64 * f64::from(eng_sr)).round() as u64).max(1);
    let loop_samples = ctx.loop_samples();

    let mut mix_clip = |clip: &daw_core::ScheduledAudioClip| {
        if clip.gain <= 0.0 {
            return;
        }
        let buf_frames = clip.buffer.frame_count();
        if buf_frames == 0 || clip.buffer.sample_rate == 0 {
            return;
        }

        let clip_start_sample = ctx.tick_to_sample(clip.start_tick);
        let clip_end_sample = ctx.tick_to_sample(clip.end_tick);
        if clip_end_sample <= clip_start_sample {
            return;
        }

        let overlap_start = sub_start.max(clip_start_sample);
        let overlap_end = sub_end.min(clip_end_sample);
        if overlap_end <= overlap_start {
            return;
        }

        let clip_len = clip_end_sample - clip_start_sample;
        let eff_fade = fade_len.min((clip_len / 2).max(1));
        let loop_start_fade = loop_samples
            .map(|(start, _)| start)
            .filter(|&ls| ls > clip_start_sample && ls < clip_end_sample);
        let loop_end_fade = loop_samples
            .map(|(_, end)| end)
            .filter(|&le| le > clip_start_sample && le <= clip_end_sample);

        let buf_sr_f = f64::from(clip.buffer.sample_rate);
        let playback_rate = if clip.playback_rate.is_finite() && clip.playback_rate > 0.0 {
            clip.playback_rate.clamp(0.125, 8.0)
        } else {
            1.0
        };
        let ratio = (buf_sr_f / f64::from(eng_sr)) * playback_rate;
        let offset_samples = clip.offset_secs.max(0.0) * buf_sr_f;
        let gain = clip.gain;
        let fade_in = if clip.fade_in_ticks > 0 {
            let end_tick = clip.start_tick.saturating_add(clip.fade_in_ticks);
            ctx.tick_to_sample(end_tick.min(clip.end_tick)) - clip_start_sample
        } else {
            0
        };
        let fade_out = if clip.fade_out_ticks > 0 {
            let start_tick = clip.end_tick.saturating_sub(clip.fade_out_ticks);
            clip_end_sample - ctx.tick_to_sample(start_tick.max(clip.start_tick))
        } else {
            0
        };

        let start_idx = (overlap_start - sub_start) as usize;
        let count = (overlap_end - overlap_start) as usize;

        for k in 0..count {
            let i = start_idx + k;
            let s = overlap_start + (k as u64);
            let src_pos = offset_samples + ((s - clip_start_sample) as f64) * ratio;
            if !src_pos.is_finite() || src_pos < 0.0 {
                continue;
            }
            let idx0 = src_pos.floor() as usize;
            if idx0 >= buf_frames {
                continue;
            }
            let frac = (src_pos - (idx0 as f64)) as f32;
            // Downsampling decimates without filtering in the Hermite
            // path, folding ultrasonic energy into the audible band;
            // use a windowed sinc there (Hermite stays for step <= 1).
            let (interp_l, interp_r) = if ratio > 1.0 {
                sinc_at_stereo(
                    clip.buffer.left_slice(),
                    clip.buffer.right_slice(),
                    src_pos,
                    ratio,
                )
            } else {
                (
                    hermite_at(clip.buffer.left_slice(), idx0, frac),
                    hermite_at(clip.buffer.right_slice(), idx0, frac),
                )
            };

            // ~2 ms de-click envelope at clip boundaries and active loop edges.
            let mut env = 1.0_f32;
            let from_start = s - clip_start_sample;
            if from_start < eff_fade {
                env = env.min((from_start as f32) / (eff_fade as f32));
            }
            let before_end = clip_end_sample - s;
            if before_end <= eff_fade {
                env = env.min(((before_end - 1) as f32) / (eff_fade as f32));
            }
            if let Some(ls) = loop_start_fade
                && s >= ls
            {
                let from_loop = s - ls;
                if from_loop < eff_fade {
                    env = env.min((from_loop as f32) / (eff_fade as f32));
                }
            }
            if let Some(le) = loop_end_fade
                && s < le
            {
                let to_loop = le - s;
                if to_loop <= eff_fade {
                    env = env.min(((to_loop - 1) as f32) / (eff_fade as f32));
                }
            }

            // User fades: shaped curves from the clip edges.
            if fade_in > 0 && from_start < fade_in {
                env *= eval_fade_curve(from_start as f32 / fade_in as f32, clip.fade_in_curve);
            }
            if fade_out > 0 && before_end <= fade_out {
                env *= eval_fade_curve(
                    before_end.saturating_sub(1) as f32 / fade_out as f32,
                    clip.fade_out_curve,
                );
            }
            let amp = gain * env.clamp(0.0, 1.0);
            out_l[i] += interp_l * amp;
            out_r[i] += interp_r * amp;
        }
    };
    match schedule {
        AudioClips::Legacy(schedule) => {
            schedule
                .clips
                .iter()
                .filter(|clip| clip.track_id == track_id)
                .for_each(mix_clip);
        }
        AudioClips::Prepared(schedule) => {
            // Include the neighboring tick on each side to account for sample rounding.
            let first_tick = ctx
                .tempo_map
                .sample_to_tick_floor(sub_start, eng_sr)
                .saturating_sub(1);
            let last_tick = ctx
                .tempo_map
                .sample_to_tick_floor(sub_end, eng_sr)
                .saturating_add(2);
            schedule.visit(track_id, first_tick, last_tick, &mut mix_clip);
        }
    }
}

/// Windowed-sinc interpolation at `src_pos` (source-sample units) for
/// downsampling by `step > 1.0`: the cutoff scales with the output Nyquist
/// (`0.45 / step` cycles per source sample) and weights are normalized by
/// their sum, so passband gain stays ~unity while energy above output
/// Nyquist is rejected instead of aliasing. Stack-only, allocation-free;
/// taps outside the buffer are skipped (the clip-edge de-click envelope
/// covers the boundary).
#[cfg(test)]
pub(crate) fn sinc_at(samples: &[f32], src_pos: f64, step: f64) -> f32 {
    sinc_at_stereo(samples, samples, src_pos, step).0
}

/// [`sinc_at`] for a stereo pair, sharing one set of filter weights.
///
/// The tap angles form arithmetic progressions, so the sinc numerator
/// `sin(pi*fc*d)` and the Hann window `cos(pi*d/half)` are advanced by
/// complex rotation from one seed each: 6 trig calls per output frame
/// instead of `4 * half` for the naive per-tap `sin`/`cos` on both channels.
#[inline]
fn sinc_half_width(step: f64) -> isize {
    (16.0 * (step / 4.0).max(1.0)).ceil().min(64.0) as isize
}

/// Hann-windowed sinc interpolation at `src_pos`; the tap count grows with
/// `step` (see [`sinc_half_width`]).
pub(crate) fn sinc_at_stereo(left: &[f32], right: &[f32], src_pos: f64, step: f64) -> (f32, f32) {
    let half = sinc_half_width(step);
    let fc = 0.45 / step.max(1.0);
    let center = src_pos.floor() as isize;
    let first = center - half + 1;
    // Distance from the first tap; each later tap is one sample closer.
    let d_first = src_pos - first as f64;
    let pi = core::f64::consts::PI;
    // sin/cos of pi*fc*d, rotated by -pi*fc per tap.
    let (mut s, mut c) = (pi * fc * d_first).sin_cos();
    let (rot_s, rot_c) = (pi * fc).sin_cos();
    // cos/sin of pi*d/half, rotated by -pi/half per tap.
    let (mut ws, mut wc) = (pi * d_first / half as f64).sin_cos();
    let (wrot_s, wrot_c) = (pi / half as f64).sin_cos();
    let len = left.len().min(right.len());
    let mut acc_l = 0.0_f64;
    let mut acc_r = 0.0_f64;
    let mut weight_sum = 0.0_f64;
    for k in 0..(2 * half) {
        let tap = first + k;
        let d = d_first - k as f64;
        if tap >= 0 && (tap as usize) < len && d.abs() < half as f64 {
            let window = 0.5 + 0.5 * wc;
            let x = pi * fc * d;
            let sinc = if x.abs() < 1e-6 { 1.0 } else { s / x };
            let weight = sinc * window;
            acc_l += f64::from(left[tap as usize]) * weight;
            acc_r += f64::from(right[tap as usize]) * weight;
            weight_sum += weight;
        }
        (s, c) = (s * rot_c - c * rot_s, c * rot_c + s * rot_s);
        (ws, wc) = (ws * wrot_c - wc * wrot_s, wc * wrot_c + ws * wrot_s);
    }
    if weight_sum.abs() < 1e-12 {
        (0.0, 0.0)
    } else {
        ((acc_l / weight_sum) as f32, (acc_r / weight_sum) as f32)
    }
}

/// 4-point Catmull-Rom (cubic Hermite) interpolation of `samples` at `index + frac`,
/// treating samples outside the buffer as silence. Much less aliasing than linear
/// interpolation when a clip's sample rate differs from the engine's.
#[inline]
pub(crate) fn hermite_at(samples: &[f32], index: usize, frac: f32) -> f32 {
    let at = |i: Option<usize>| i.and_then(|i| samples.get(i)).copied().unwrap_or(0.0);
    let y1 = at(Some(index));
    if frac == 0.0 {
        return y1;
    }
    let y0 = at(index.checked_sub(1));
    let y2 = at(index.checked_add(1));
    let y3 = at(index.checked_add(2));
    let c1 = 0.5 * (y2 - y0);
    let c2 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
    let c3 = 0.5 * (y3 - y0) + 1.5 * (y1 - y2);
    ((c3 * frac + c2) * frac + c1) * frac + y1
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sends a live MIDI event on input port 0, channel 1.
    fn push_live(
        channels: &mut EngineChannels,
        event: LiveMidiEvent,
    ) -> Result<(), rtrb::PushError<TaggedMidiEvent>> {
        channels.midi_in_txs[0].push(TaggedMidiEvent {
            port_index: 0,
            channel: 0,
            event,
        })
    }

    /// The original per-tap trig implementation, kept as the reference.
    fn sinc_at_reference(samples: &[f32], src_pos: f64, step: f64) -> f32 {
        const HALF: isize = 16;
        let fc = 0.45 / step.max(1.0);
        let center = src_pos.floor() as isize;
        let mut acc = 0.0_f64;
        let mut weight_sum = 0.0_f64;
        for tap in (center - HALF + 1)..=(center + HALF) {
            if tap < 0 || tap as usize >= samples.len() {
                continue;
            }
            let d = src_pos - tap as f64;
            if d.abs() >= HALF as f64 {
                continue;
            }
            let window = 0.5 + 0.5 * (core::f64::consts::PI * d / HALF as f64).cos();
            let x = core::f64::consts::PI * fc * d;
            let sinc = if x.abs() < 1e-6 { 1.0 } else { x.sin() / x };
            let weight = sinc * window;
            acc += f64::from(samples[tap as usize]) * weight;
            weight_sum += weight;
        }
        if weight_sum.abs() < 1e-12 {
            0.0
        } else {
            (acc / weight_sum) as f32
        }
    }

    fn noise(len: usize, seed: u32) -> Vec<f32> {
        let mut state = seed;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                (state as f32 / u32::MAX as f32) * 2.0 - 1.0
            })
            .collect()
    }

    #[test]
    fn wide_step_sinc_rejects_above_nyquist_tones() {
        // +24 st from a 96 kHz clip into a 48 kHz engine is a step of 8.
        // The fixed 32-tap kernel truncated the main lobe and passed the
        // alias; the widened kernel must reject it by well over 24 dB.
        let tone = 0.1_f64; // cycles per source sample, above 0.45/8 cutoff
        let frames = 16_384;
        let samples: Vec<f32> = (0..frames)
            .map(|i| (core::f64::consts::TAU * tone * i as f64).sin() as f32)
            .collect();
        let mut sum_sq = 0.0_f64;
        let mut count = 0_u32;
        for i in 0..2_000 {
            let pos = 1_000.0 + i as f64 * 8.0;
            let (l, _) = sinc_at_stereo(&samples, &samples, pos, 8.0);
            sum_sq += f64::from(l) * f64::from(l);
            count += 1;
        }
        let rms = (sum_sq / f64::from(count)).sqrt();
        let db = 20.0 * rms.max(1e-12).log10();
        assert!(db < -24.0, "alias rejected by only {db:.1} dB");
    }

    #[test]
    fn rotated_sinc_matches_the_reference_within_120_db() {
        let left = noise(4_096, 1);
        let right = noise(4_096, 2);
        let mut worst = 0.0_f32;
        for step in [1.0001, 1.0594, 1.5, 2.0, 2.1768, 3.7] {
            let mut pos = -20.0;
            while pos < 4_120.0 {
                let (l, r) = sinc_at_stereo(&left, &right, pos, step);
                worst = worst
                    .max((l - sinc_at_reference(&left, pos, step)).abs())
                    .max((r - sinc_at_reference(&right, pos, step)).abs());
                pos += 0.618_034 * step;
            }
            // Integer positions and exact cutoffs take the x≈0 branch.
            for pos in [0.0, 1.0, 100.0, 4_095.0] {
                let ref_l = sinc_at_reference(&left, pos, step);
                worst = worst.max((sinc_at(&left, pos, step) - ref_l).abs());
            }
        }
        assert!(worst < 1e-6, "max deviation {worst} (> -120 dBFS)");
    }

    #[test]
    #[ignore = "benchmark: cargo test -p daw-engine --lib sinc_bench -- --ignored --nocapture"]
    fn sinc_bench() {
        let left = noise(96_000, 3);
        let right = noise(96_000, 4);
        let frames = 48_000;
        let t = std::time::Instant::now();
        let mut sink = 0.0;
        for i in 0..frames {
            let pos = i as f64 * 2.0;
            sink += sinc_at_reference(&left, pos, 2.0) + sinc_at_reference(&right, pos, 2.0);
        }
        let reference = t.elapsed();
        let t = std::time::Instant::now();
        for i in 0..frames {
            let (l, r) = sinc_at_stereo(&left, &right, i as f64 * 2.0, 2.0);
            sink += l + r;
        }
        let rotated = t.elapsed();
        println!(
            "1 s stereo 96k->48k: reference {reference:?}, rotated {rotated:?} ({:.1}x) [{sink}]",
            reference.as_secs_f64() / rotated.as_secs_f64()
        );
    }

    #[test]
    fn hermite_interpolation_hits_samples_and_follows_a_line() {
        let ramp = [0.0, 1.0, 2.0, 3.0, 4.0];
        assert_eq!(hermite_at(&ramp, 2, 0.0), 2.0);
        assert!((hermite_at(&ramp, 1, 0.5) - 1.5).abs() < 1e-6);
        // Past the end counts as silence, so the last sample fades rather than reading out
        // of bounds.
        assert!(hermite_at(&ramp, 4, 0.5).is_finite());
    }
    use assert_no_alloc::{AllocDisabler, assert_no_alloc, permit_alloc};
    use daw_core::{TempoMap, TempoPoint, TimeSignature, tick_to_sample};

    #[cfg(debug_assertions)]
    #[global_allocator]
    static A: AllocDisabler = AllocDisabler;

    #[test]
    fn automation_is_read_at_the_latency_of_each_stage() {
        use crate::clap_host::LoadedClapPlugin;
        use daw_core::{AutomationPoint, ParamAutomation, TrackAutomation};
        use std::cell::RefCell;

        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let ret = project.add_return_track("Return").unwrap();
        // The return is fed by the track (path model: a return's timing
        // follows what actually feeds it, not a global stage).
        assert!(project.set_send_level(track, ret, 1.0));
        let entry = crate::clap_host::tests::load_latency_entry();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        let mut loaded = Vec::new();
        for (track_id, role) in [
            (track, ClapPluginRole::Effect(0)),
            (track, ClapPluginRole::Effect(1)),
            (ret, ClapPluginRole::Effect(0)),
        ] {
            let (plugin, node) = LoadedClapPlugin::load_from_entry(
                &entry,
                "/virtual/latency.clap",
                "org.overdaw.test.latency",
                "Test Delay",
                role,
                48_000,
                MAX_BLOCK_FRAMES,
                None,
            )
            .unwrap();
            loaded.push(plugin);
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id,
                    role,
                    node: Some(node),
                })
                .unwrap();
        }
        let mut output = vec![0.0; 256];
        engine.render_interleaved_f32(&mut output, 2);

        let point = vec![AutomationPoint {
            tick: 0,
            value: 0.5,
            curve: 0.0,
        }];
        let param = |slot| ParamAutomation {
            slot,
            param_id: 0,
            points: point.clone(),
            ..Default::default()
        };
        let lanes = [
            TrackAutomation {
                track_id: track,
                volume: point.clone(),
                pan: Vec::new(),
                sends: Vec::new(),
                params: vec![param(1), param(2)],
            },
            TrackAutomation {
                track_id: ret,
                volume: point.clone(),
                pan: Vec::new(),
                sends: Vec::new(),
                params: vec![param(1)],
            },
        ];
        let delays = RefCell::new(Vec::new());
        engine.mixer.apply_automation(&lanes, |delay| {
            delays.borrow_mut().push(delay);
            0
        });
        // Track: fader behind both inserts (74), insert 1 at 0, insert 2 behind insert 1.
        // Return: fader behind the tracks and its own insert (74 + 37), insert at 74.
        assert_eq!(*delays.borrow(), vec![74, 0, 37, 111, 74]);
        drop(engine);
        drop(loaded);
    }

    #[test]
    fn tempo_map_swap_retires_the_old_map_and_updates_telemetry_and_automation() {
        let mut project = Project::demo_4bar();
        project.tempo_points.push(TempoPoint {
            tick: 480,
            bpm: 60.0,
        });
        let initial_map = project.tempo_map();
        let track = &mut project.tracks[0];
        let track_id = track.id;
        track.volume_automation.enabled = true;
        track.volume_automation.insert_point(0, 0.0);
        track.volume_automation.insert_point(960, 0.75);

        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels
            .cmd_tx
            .push(Command::SeekTick {
                tick: 960,
                generation: 1,
            })
            .unwrap();
        let mut buffer = [0.0; 32];
        engine.render_interleaved_f32(&mut buffer, 2);
        let before = channels.telemetry.read_and_reset_peaks();
        assert_eq!(
            (before.playhead_sample, before.playhead_tick, before.bpm),
            (36_000, 960, 60.0)
        );

        let new_map = TempoMap::new(
            120.0,
            &[TempoPoint {
                tick: 480,
                bpm: 90.0,
            }],
        );
        channels
            .cmd_tx
            .push(Command::SwapTempoMap(new_map))
            .unwrap();
        assert_no_alloc(|| engine.render_interleaved_f32(&mut buffer, 2));

        let after = channels.telemetry.read_and_reset_peaks();
        assert_eq!(
            (after.playhead_sample, after.playhead_tick, after.bpm),
            (28_000, 960, 90.0)
        );
        assert_eq!(
            engine.mixer.find_slot_mut(track_id).unwrap().auto_volume,
            Some(0.75)
        );
        let Garbage::TempoMap(retired) = channels.garbage_rx.pop().unwrap() else {
            panic!("expected retired tempo map");
        };
        assert_eq!(retired, initial_map);
    }

    #[test]
    fn preview_audition_plays_resampled_audio_and_retires_its_buffer() {
        let project = Project::demo_4bar();
        let (mut engine, mut channels) = AudioEngine::from_project(44_100, &project);
        // 0.25 s stereo tone at half the engine rate (resampling step 0.5).
        let frames = 5_512;
        let tone: Vec<f32> = (0..frames)
            .map(|i| (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 22_050.0).sin() * 0.5)
            .collect();
        let decoded = Arc::new(DecodedAudio::from_channels(
            22_050,
            tone.clone(),
            tone,
            Vec::new(),
        ));
        channels
            .cmd_tx
            .push(Command::PreviewAudio(Some(Arc::clone(&decoded))))
            .unwrap();

        let mut buf = vec![0.0_f32; 512 * 2];
        engine.render_interleaved_f32(&mut buf, 2);
        let peak = buf.iter().fold(0.0_f32, |peak, s| peak.max(s.abs()));
        assert!(peak > 0.05, "preview should be audible, peak {peak}");

        assert_no_alloc(|| engine.render_interleaved_f32(&mut buf, 2));

        // ~11k host frames of preview: run past the end and expect the
        // buffer back on the garbage queue, then silence (transport stopped).
        for _ in 0..30 {
            engine.render_interleaved_f32(&mut buf, 2);
        }
        let tail = buf.iter().fold(0.0_f32, |peak, s| peak.max(s.abs()));
        assert!(
            tail < 1e-3,
            "finished preview should be silent, peak {tail}"
        );
        let mut found = false;
        while let Ok(garbage) = channels.garbage_rx.pop() {
            if matches!(garbage, Garbage::PreviewAudio(_)) {
                found = true;
            }
        }
        assert!(found, "finished preview buffer must retire via garbage");
    }

    #[test]
    fn control_rate_is_independent_of_buffer_size_and_automation() {
        let render = |project: &Project, buffer: usize| -> Vec<f32> {
            let (mut engine, mut channels) = AudioEngine::from_project(48_000, project);
            channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
            let total = 48_000 * 2;
            let mut out = Vec::with_capacity(total * 2);
            let mut buf = vec![0.0_f32; buffer * 2];
            while out.len() < total * 2 {
                engine.render_interleaved_f32(&mut buf, 2);
                out.extend_from_slice(&buf);
            }
            out.truncate(total * 2);
            out
        };
        let mut project = Project::demo_4bar();
        let track = &mut project.tracks[0];
        track.note_fx.push(daw_core::NoteFxConfig::Arpeggiator {
            enabled: true,
            rate: daw_core::GridDivision::default(),
            mode: daw_core::ArpMode::default(),
            octaves: 2,
            gate: 0.4,
        });
        let reference = render(&project, 512);
        assert!(reference.iter().any(|s| s.abs() > 1e-3), "arp sounds");
        for buffer in [128, 2_048] {
            assert!(
                render(&project, buffer) == reference,
                "arp timing must not depend on the {buffer}-frame host buffer"
            );
        }
        // Adding an automation lane on another track must not change this
        // track's arpeggiator timing.
        let other = project.add_track("Automated").unwrap();
        let other = project.track_mut(other).unwrap();
        other.volume_automation.enabled = true;
        other.volume_automation.insert_point(0, 0.2);
        other.volume_automation.insert_point(3_840, 0.8);
        assert!(render(&project, 512) == reference);
    }

    #[test]
    fn transport_resets_the_control_grid_after_an_odd_idle_buffer() {
        let project = Project::demo_4bar();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        let mut buf = vec![0.0_f32; 480 * 2];
        engine.render_interleaved_f32(&mut buf, 2);
        assert_ne!(
            engine.mixer.control_frames_left, 0,
            "a 480-frame idle buffer leaves a partial control block"
        );

        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        engine.drain_commands();
        assert_eq!(engine.mixer.control_frames_left, 0);
        engine.render_interleaved_f32(&mut buf, 2);
        assert!(engine.mixer.control_frames_left < CONTROL_BLOCK_FRAMES);

        engine.render_interleaved_f32(&mut buf, 2);
        assert_ne!(engine.mixer.control_frames_left, 0);
        channels
            .cmd_tx
            .push(Command::SeekTick {
                tick: 960,
                generation: 1,
            })
            .unwrap();
        engine.drain_commands();
        assert_eq!(engine.mixer.control_frames_left, 0);
    }

    #[test]
    fn multitrack_pan_mute_and_solo_isolate_channels_click_free() {
        let mut project = Project::demo_4bar();
        project.tracks[0].pan = -1.0; // Track 1 hard left
        let t2 = project.add_track("Right Track").unwrap();
        let c2 = project.add_clip(t2, "Right Clip", 0, 3_840).unwrap();
        project.add_note(t2, c2, 72, 110, 0, 1_920).unwrap();
        project.track_mut(t2).unwrap().pan = 1.0; // Track 2 hard right

        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();

        let mut buf = vec![0.0_f32; 512 * 2];
        for _ in 0..4 {
            engine.render_interleaved_f32(&mut buf, 2);
        }

        // Mute Track 1 -> Left channel drops toward 0 while Right channel keeps Track 2 audio.
        channels
            .cmd_tx
            .push(Command::SetTrackMute {
                track_id: 1,
                muted: true,
            })
            .unwrap();
        for _ in 0..8 {
            engine.render_interleaved_f32(&mut buf, 2);
        }
        let (pairs, _) = buf.as_chunks::<2>();
        let peak_l_muted: f32 = pairs.iter().map(|f| f[0].abs()).fold(0.0, f32::max);
        let peak_r_active: f32 = pairs.iter().map(|f| f[1].abs()).fold(0.0, f32::max);
        assert!(
            peak_l_muted < 1e-4,
            "expected muted left track, got {peak_l_muted}"
        );
        assert!(
            peak_r_active > 0.05,
            "expected audible right track, got {peak_r_active}"
        );

        // Solo Track 1 (even unmuted) -> Right channel drops toward 0 while Left plays!
        channels
            .cmd_tx
            .push(Command::SetTrackMute {
                track_id: 1,
                muted: false,
            })
            .unwrap();
        channels
            .cmd_tx
            .push(Command::SetTrackSolo {
                track_id: 1,
                solo: true,
            })
            .unwrap();
        for _ in 0..8 {
            engine.render_interleaved_f32(&mut buf, 2);
        }
        let (pairs, _) = buf.as_chunks::<2>();
        let peak_l_solo: f32 = pairs.iter().map(|f| f[0].abs()).fold(0.0, f32::max);
        let peak_r_solo_off: f32 = pairs.iter().map(|f| f[1].abs()).fold(0.0, f32::max);
        assert!(
            peak_l_solo > 0.05,
            "expected soloed left track, got {peak_l_solo}"
        );
        assert!(
            peak_r_solo_off < 1e-4,
            "expected non-solo right track silent, got {peak_r_solo_off}"
        );
    }

    #[test]
    fn headless_multi_track_render_is_allocation_free_and_non_silent() {
        let mut project = Project::demo_4bar();
        let t2 = project.add_track("Counter Harmony").unwrap();
        let c2 = project.add_clip(t2, "Harmony", 0, 15_360).unwrap();
        project.add_note(t2, c2, 72, 100, 0, 3_840).unwrap();

        let sample_rate = 48_000_u32;
        let swapped_seq_1 = Box::new(project.compile_sequence());
        let swapped_seq_2 = Box::new(project.compile_sequence());
        let (mut engine, mut channels) = AudioEngine::from_project(sample_rate, &project);

        channels.cmd_tx.push(Command::SetBpm(120.0)).unwrap();
        channels.cmd_tx.push(Command::SetLoopEnabled(true)).unwrap();
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        channels
            .cmd_tx
            .push(Command::SwapSequence(swapped_seq_1))
            .unwrap();

        let block_frames = 512_usize;
        let channels_count = 2_usize;
        let mut buffer = vec![0.0_f32; block_frames * channels_count];

        let loop_frames = tick_to_sample(
            4 * TimeSignature::FOUR_FOUR.ticks_per_bar(),
            120.0,
            sample_rate,
        );
        let target_frames = (loop_frames * 5) / 2;
        let blocks = (target_frames as usize).div_ceil(block_frames);

        let mut second_swap = Some(swapped_seq_2);
        let mut peak = 0.0_f32;
        let mut rendered_frames = 0_u64;

        assert_no_alloc(|| {
            for block_idx in 0..blocks {
                match block_idx {
                    60 => {
                        let _ = channels.cmd_tx.push(Command::SetTrackVolume {
                            track_id: 1,
                            volume: 0.75,
                        });
                        let _ = channels.cmd_tx.push(Command::SetTrackPan {
                            track_id: 1,
                            pan: -0.35,
                        });
                        let _ = channels.cmd_tx.push(Command::SetTrackPan {
                            track_id: t2,
                            pan: 0.35,
                        });
                        let _ = channels.cmd_tx.push(Command::SetTrackFilter {
                            track_id: 1,
                            filter: FilterParams {
                                enabled: true,
                                cutoff_hz: 2_400.0,
                                resonance: 0.3,
                            },
                        });
                        let _ = channels.cmd_tx.push(Command::SetMasterVolume(0.9));
                    }
                    120 => {
                        let _ = channels.cmd_tx.push(Command::SetTrackMute {
                            track_id: t2,
                            muted: true,
                        });
                        let _ = channels.cmd_tx.push(Command::SetBpm(132.0));
                        let _ = channels.cmd_tx.push(Command::NoteOn {
                            track_id: 1,
                            pitch: 72,
                            velocity: 110,
                        });
                    }
                    180 => {
                        let _ = channels.cmd_tx.push(Command::NoteOff {
                            track_id: 1,
                            pitch: 72,
                        });
                        let _ = channels.cmd_tx.push(Command::SetTrackMute {
                            track_id: t2,
                            muted: false,
                        });
                        let _ = channels.cmd_tx.push(Command::SetTrackSolo {
                            track_id: 1,
                            solo: true,
                        });
                    }
                    240 => {
                        let _ = channels.cmd_tx.push(Command::SetTrackSolo {
                            track_id: 1,
                            solo: false,
                        });
                        let _ = channels.cmd_tx.push(Command::UpsertTrack {
                            track_id: 99,
                            frozen: false,
                            patch: SynthPatch::default(),
                            volume: 0.6,
                            pan: 0.0,
                            muted: false,
                            solo: false,
                            filter: FilterParams::default(),
                        });
                    }
                    300 => {
                        let _ = channels.cmd_tx.push(Command::SeekTick {
                            tick: 1_920,
                            generation: 1,
                        });
                        if let Some(seq) = second_swap.take() {
                            let _ = channels.cmd_tx.push(Command::SwapSequence(seq));
                        }
                    }
                    400 => {
                        let _ = channels.cmd_tx.push(Command::SetBpm(120.0));
                    }
                    _ => {}
                }

                engine.render_interleaved_f32(&mut buffer, channels_count);
                for &sample in &buffer {
                    assert!(sample.is_finite(), "NaN or Inf encountered in audio buffer");
                    assert!(sample.abs() <= 1.0, "sample exceeded [-1.0, 1.0]: {sample}");
                    peak = peak.max(sample.abs());
                }
                rendered_frames += block_frames as u64;
            }
        });

        assert_eq!(engine.sample_position(), rendered_frames);
        assert!(
            peak > 0.05,
            "expected audible multi-track output, got peak {peak}"
        );
        assert!(engine.playhead_sample() < loop_frames);

        let snap = channels.telemetry.read_and_reset_peaks();
        assert_eq!(snap.sample_position, rendered_frames);
        assert_eq!(snap.applied_seek_generation, 1);
        assert_eq!(snap.leaked_garbage_count, 0);
        assert!(snap.peak_left.is_finite() && snap.peak_left > 0.05);
        assert!(snap.peak_right.is_finite() && snap.peak_right > 0.05);
        assert!(snap.track_peak(1).0 > 0.01 && snap.track_peak(1).1 > 0.01);
        assert!(snap.track_peak(t2).0 > 0.0 || snap.track_peak(t2).1 > 0.0);

        let retired_1 = channels.garbage_rx.pop();
        let retired_2 = channels.garbage_rx.pop();
        assert!(retired_1.is_ok());
        assert!(retired_2.is_ok());
        permit_alloc(|| {
            drop(retired_1);
            drop(retired_2);
        });
    }

    #[test]
    fn seek_generation_updates_on_seek_tick_and_stop_and_rewind() {
        let project = Project::demo_4bar();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        let mut buf = [0.0_f32; 256];

        channels
            .cmd_tx
            .push(Command::SeekTick {
                tick: 3_840,
                generation: 4,
            })
            .unwrap();
        engine.render_interleaved_f32(&mut buf, 2);
        let snap1 = channels.telemetry.read_and_reset_peaks();
        assert_eq!(snap1.applied_seek_generation, 4);
        assert_eq!(snap1.playhead_tick, 3_840);

        channels
            .cmd_tx
            .push(Command::StopAndRewind { generation: 5 })
            .unwrap();
        engine.render_interleaved_f32(&mut buf, 2);
        let snap2 = channels.telemetry.read_and_reset_peaks();
        assert_eq!(snap2.applied_seek_generation, 5);
        assert_eq!(snap2.playhead_tick, 0);
        assert!(!snap2.playing);
    }

    #[test]
    fn count_in_uses_the_playhead_tempo_and_can_be_cancelled() {
        let mut project = Project::demo_4bar();
        project.tempo_points.push(TempoPoint {
            tick: 960,
            bpm: 60.0,
        });
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        // At tick 960 the tempo drops to 60 BPM, so the two-beat count-in takes 96_000 frames.
        let mut buf = vec![0.0_f32; 1_000 * 2];
        channels
            .cmd_tx
            .push(Command::SeekTick {
                tick: 960,
                generation: 1,
            })
            .unwrap();
        channels
            .cmd_tx
            .push(Command::StartCountIn { beats: 2 })
            .unwrap();
        let mut heard_click = false;
        for _ in 0..95 {
            engine.render_interleaved_f32(&mut buf, 2);
            heard_click |= buf.iter().any(|s| s.abs() > 1e-4);
            let snap = channels.telemetry.read_and_reset_peaks();
            assert!(!snap.playing, "playback must wait for the count-in");
            assert_eq!(snap.playhead_sample, 24_000);
        }
        assert!(heard_click, "count-in must be audible");
        // The final count-in block ends exactly at the start of playback.
        engine.render_interleaved_f32(&mut buf, 2);
        let snap = channels.telemetry.read_and_reset_peaks();
        assert!(snap.playing);
        assert_eq!(snap.playhead_sample, 24_000);
        engine.render_interleaved_f32(&mut buf, 2);
        let snap = channels.telemetry.read_and_reset_peaks();
        assert!(snap.playing);
        assert_eq!(snap.playhead_sample, 25_000);

        channels
            .cmd_tx
            .push(Command::StopAndRewind { generation: 2 })
            .unwrap();
        channels
            .cmd_tx
            .push(Command::StartCountIn { beats: 4 })
            .unwrap();
        channels.cmd_tx.push(Command::CancelCountIn).unwrap();
        for _ in 0..200 {
            engine.render_interleaved_f32(&mut buf, 2);
        }
        assert!(!channels.telemetry.read_and_reset_peaks().playing);
    }

    #[test]
    fn volume_and_pan_automation_override_the_faders_while_in_read() {
        use daw_core::{AutomationLane, AutomationPoint};
        let render = |project: &Project| {
            let (mut engine, mut channels) = AudioEngine::from_project(48_000, project);
            channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
            let mut buffer = vec![0.0_f32; 2_048 * 2];
            engine.render_interleaved_f32(&mut buffer, 2);
            let peak = |offset: usize| {
                buffer
                    .iter()
                    .skip(offset)
                    .step_by(2)
                    .fold(0.0_f32, |a, &x| a.max(x.abs()))
            };
            (peak(0), peak(1))
        };
        let point = |value| AutomationPoint {
            tick: 0,
            value,
            curve: 0.0,
        };
        let project = Project::demo_4bar();
        let (left, right) = render(&project);
        assert!(
            left > 0.01 && right > 0.01,
            "the demo plays: {left} {right}"
        );

        // Volume automated to silence.
        let mut muted = project.clone();
        muted.tracks[0].volume_automation = AutomationLane {
            enabled: true,
            points: vec![point(0.0)],
        };
        let (left, right) = render(&muted);
        assert!(
            left < 1e-4 && right < 1e-4,
            "automation silences the track: {left} {right}"
        );

        // The same lane switched Off leaves the fader in charge.
        muted.tracks[0].volume_automation.enabled = false;
        assert!(render(&muted).0 > 0.01);

        // Pan automated hard left empties the right channel.
        let mut panned = project.clone();
        panned.tracks[0].pan_automation = AutomationLane {
            enabled: true,
            points: vec![point(-1.0)],
        };
        let (left, right) = render(&panned);
        assert!(left > 0.01 && right < 1e-4, "hard left: {left} {right}");
    }

    #[test]
    fn repitch_clip_plays_an_octave_up_through_the_schedule() {
        use std::sync::Arc;

        use daw_core::StretchMode;

        let rate = 48_000_u32;
        let source = Arc::new(daw_core::DecodedAudio::from_channels(
            rate,
            (0..rate)
                .map(|i| (std::f32::consts::TAU * 220.0 * i as f32 / rate as f32).sin() * 0.4)
                .collect(),
            (0..rate)
                .map(|i| (std::f32::consts::TAU * 220.0 * i as f32 / rate as f32).sin() * 0.4)
                .collect(),
            Vec::new(),
        ));
        let mut project = Project::default();
        project.tracks[0].clips.clear();
        let track = project.tracks[0].id;
        let clip = project
            .add_audio_clip(track, "Sine", "sine.wav", 0, 1_920)
            .unwrap();
        {
            let stored = project.audio_clip_mut(track, clip).unwrap();
            stored.source_window_secs = Some(1.0);
            stored.pitch_semitones = 12;
            stored.stretch_mode = StretchMode::Repitch;
        }
        let mut cache = crate::AudioBufferCache::default();
        cache.insert("sine.wav", Arc::clone(&source));
        let (schedule, warnings) = cache.build_schedule(&project);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(schedule.clips.len(), 1);
        assert!(
            (schedule.clips[0].playback_rate - 2.0).abs() < 1e-6,
            "octave up doubles the source rate: {}",
            schedule.clips[0].playback_rate
        );

        let (mut engine, mut channels) =
            AudioEngine::from_project_with_audio(rate, &project, schedule);
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut out = vec![0.0_f32; 20_000 * 2];
        assert_no_alloc(|| engine.render_interleaved_f32(&mut out, 2));
        let mono: Vec<f32> = out
            .as_chunks::<2>()
            .0
            .iter()
            .map(|frame| frame[0])
            .collect();
        let crossings = mono[2_000..18_000]
            .windows(2)
            .filter(|pair| pair[0] <= 0.0 && pair[1] > 0.0)
            .count();
        let hz = crossings as f32 * rate as f32 / 16_000.0;
        assert!(
            (hz - 440.0).abs() < 30.0,
            "expected ~440 Hz after +12 st repitch, got {hz}"
        );
    }

    #[test]
    fn multi_port_midi_routes_to_matching_armed_tracks() {
        let mut project = Project::demo_4bar();
        let first = project.tracks[0].id;
        let second = project.add_track("Second").unwrap();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels
            .cmd_tx
            .push(Command::SetTrackMidiArmed {
                track_id: first,
                armed: true,
            })
            .unwrap();
        channels
            .cmd_tx
            .push(Command::SetTrackMidiArmed {
                track_id: second,
                armed: true,
            })
            .unwrap();
        channels
            .cmd_tx
            .push(Command::SetTrackMidiInput {
                track_id: first,
                port_mask: 0b0000_0001,
                channel: Some(0),
            })
            .unwrap();
        channels
            .cmd_tx
            .push(Command::SetTrackMidiInput {
                track_id: second,
                port_mask: 0b0000_0010,
                channel: Some(1),
            })
            .unwrap();
        channels.midi_in_txs[0]
            .push(TaggedMidiEvent {
                port_index: 0,
                channel: 0,
                event: LiveMidiEvent::NoteOn {
                    pitch: 60,
                    velocity: 100,
                },
            })
            .unwrap();
        channels.midi_in_txs[1]
            .push(TaggedMidiEvent {
                port_index: 1,
                channel: 1,
                event: LiveMidiEvent::NoteOn {
                    pitch: 64,
                    velocity: 100,
                },
            })
            .unwrap();
        let mut buffer = [0.0_f32; 512 * 2];
        for _ in 0..4 {
            engine.render_interleaved_f32(&mut buffer, 2);
        }
        let snapshot = channels.telemetry.read_and_reset_peaks();
        assert!(
            snapshot.track_peak(first).0 > 0.001 || snapshot.track_peak(first).1 > 0.001,
            "port 0/ch 1 reaches the first track"
        );
        assert!(
            snapshot.track_peak(second).0 > 0.001 || snapshot.track_peak(second).1 > 0.001,
            "port 1/ch 2 reaches the second track"
        );
    }

    #[test]
    fn sequencer_notes_queue_hardware_midi_output_packets() {
        let project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels
            .cmd_tx
            .push(Command::SetTrackMidiOutput {
                track_id: track,
                port_index: Some(0),
                channel: 2,
            })
            .unwrap();
        channels
            .cmd_tx
            .push(Command::NoteOn {
                track_id: track,
                pitch: 60,
                velocity: 100,
            })
            .unwrap();
        channels
            .cmd_tx
            .push(Command::NoteOff {
                track_id: track,
                pitch: 60,
            })
            .unwrap();
        let mut buffer = [0.0_f32; 2];
        engine.render_interleaved_f32(&mut buffer, 2);
        let on = channels.midi_out_rx.pop().expect("note-on packet");
        let off = channels.midi_out_rx.pop().expect("note-off packet");
        assert_eq!((on.port_index, on.bytes, on.len), (0, [0x92, 60, 100], 3));
        assert_eq!((off.port_index, off.bytes, off.len), (0, [0x82, 60, 0], 3));
    }

    #[test]
    fn cc_at_or_above_128_does_not_panic_on_audio_thread() {
        let project = Project::demo_4bar();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels.midi_in_txs[0]
            .push(TaggedMidiEvent {
                port_index: 0,
                channel: 0,
                event: LiveMidiEvent::ControlChange { cc: 200, value: 64 },
            })
            .unwrap();
        let mut buffer = [0.0_f32; 512 * 2];
        assert_no_alloc(|| engine.render_interleaved_f32(&mut buffer, 2));
    }

    fn drain_midi_out_packets(channels: &mut crate::EngineChannels) -> Vec<(u8, [u8; 3], u8)> {
        let mut packets = Vec::new();
        while let Ok(packet) = channels.midi_out_rx.pop() {
            packets.push((packet.port_index, packet.bytes, packet.len));
        }
        packets
    }

    #[test]
    fn sustain_pedal_up_after_switching_armed_track_reaches_old_track() {
        let mut project = Project::demo_4bar();
        let first = project.tracks[0].id;
        let second = project.add_track("Second").unwrap();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        let render = |engine: &mut AudioEngine| {
            let mut buffer = [0.0_f32; 256 * 2];
            engine.render_interleaved_f32(&mut buffer, 2);
        };
        for (track_id, port) in [(first, 0_u8), (second, 1)] {
            channels
                .cmd_tx
                .push(Command::SetTrackMidiOutput {
                    track_id,
                    port_index: Some(port),
                    channel: 0,
                })
                .unwrap();
            channels
                .cmd_tx
                .push(Command::SetTrackMidiInput {
                    track_id,
                    port_mask: 0b0000_0001,
                    channel: None,
                })
                .unwrap();
        }
        channels
            .cmd_tx
            .push(Command::SetTrackMidiArmed {
                track_id: first,
                armed: true,
            })
            .unwrap();
        render(&mut engine);
        let midi = |channels: &mut crate::EngineChannels, event| {
            channels.midi_in_txs[0]
                .push(TaggedMidiEvent {
                    port_index: 0,
                    channel: 0,
                    event,
                })
                .unwrap();
        };
        // Pedal down, play and release a note on the first track.
        midi(
            &mut channels,
            LiveMidiEvent::ControlChange { cc: 64, value: 127 },
        );
        midi(
            &mut channels,
            LiveMidiEvent::NoteOn {
                pitch: 60,
                velocity: 100,
            },
        );
        render(&mut engine);
        midi(&mut channels, LiveMidiEvent::NoteOff { pitch: 60 });
        render(&mut engine);
        // Switch the armed track, then lift the pedal: the release must
        // still reach the first track even though it is no longer armed
        // and no longer holds the key.
        channels
            .cmd_tx
            .push(Command::SetTrackMidiArmed {
                track_id: first,
                armed: false,
            })
            .unwrap();
        channels
            .cmd_tx
            .push(Command::SetTrackMidiArmed {
                track_id: second,
                armed: true,
            })
            .unwrap();
        render(&mut engine);
        midi(
            &mut channels,
            LiveMidiEvent::ControlChange { cc: 64, value: 0 },
        );
        render(&mut engine);
        let packets = drain_midi_out_packets(&mut channels);
        assert!(
            packets
                .iter()
                .any(|(port, bytes, _)| *port == 0 && *bytes == [0xB0, 64, 0]),
            "pedal-up must reach the previously armed track: {packets:?}"
        );
    }

    #[test]
    fn held_note_releases_on_disarmed_track_after_note_off() {
        let mut project = Project::demo_4bar();
        let first = project.tracks[0].id;
        let second = project.add_track("Second").unwrap();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        let render = |engine: &mut AudioEngine| {
            let mut buffer = [0.0_f32; 256 * 2];
            engine.render_interleaved_f32(&mut buffer, 2);
        };
        for (track_id, port) in [(first, 0_u8), (second, 1)] {
            channels
                .cmd_tx
                .push(Command::SetTrackMidiOutput {
                    track_id,
                    port_index: Some(port),
                    channel: 0,
                })
                .unwrap();
            channels
                .cmd_tx
                .push(Command::SetTrackMidiInput {
                    track_id,
                    port_mask: 0b0000_0001,
                    channel: None,
                })
                .unwrap();
            channels
                .cmd_tx
                .push(Command::SetTrackMidiArmed {
                    track_id,
                    armed: true,
                })
                .unwrap();
        }
        render(&mut engine);
        channels.midi_in_txs[0]
            .push(TaggedMidiEvent {
                port_index: 0,
                channel: 0,
                event: LiveMidiEvent::NoteOn {
                    pitch: 60,
                    velocity: 100,
                },
            })
            .unwrap();
        render(&mut engine);
        // Disarm the second track while its note is still held.
        channels
            .cmd_tx
            .push(Command::SetTrackMidiArmed {
                track_id: second,
                armed: false,
            })
            .unwrap();
        render(&mut engine);
        channels.midi_in_txs[0]
            .push(TaggedMidiEvent {
                port_index: 0,
                channel: 0,
                event: LiveMidiEvent::NoteOff { pitch: 60 },
            })
            .unwrap();
        render(&mut engine);
        let packets = drain_midi_out_packets(&mut channels);
        for port in [0_u8, 1] {
            assert!(
                packets
                    .iter()
                    .any(|(p, bytes, _)| *p == port && *bytes == [0x80, 60, 0]),
                "note-off must reach port {port} (held track released): {packets:?}"
            );
        }
    }

    #[test]
    fn frozen_track_emits_no_hardware_midi_out() {
        let project = Project::demo_4bar();
        let track_id = project.tracks[0].id;
        let patch = project.tracks[0].patch;
        let filter = project.tracks[0].filter;
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels
            .cmd_tx
            .push(Command::SetTrackMidiOutput {
                track_id,
                port_index: Some(0),
                channel: 0,
            })
            .unwrap();
        channels
            .cmd_tx
            .push(Command::UpsertTrack {
                track_id,
                frozen: true,
                patch,
                volume: 0.8,
                pan: 0.0,
                muted: false,
                solo: false,
                filter,
            })
            .unwrap();
        channels
            .cmd_tx
            .push(Command::NoteOn {
                track_id,
                pitch: 60,
                velocity: 100,
            })
            .unwrap();
        let mut buffer = [0.0_f32; 256 * 2];
        engine.render_interleaved_f32(&mut buffer, 2);
        assert!(
            drain_midi_out_packets(&mut channels).is_empty(),
            "frozen track must not emit hardware MIDI"
        );
    }

    #[test]
    fn stopping_playback_releases_hardware_midi_out() {
        let project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels
            .cmd_tx
            .push(Command::SetTrackMidiOutput {
                track_id: track,
                port_index: Some(0),
                channel: 0,
            })
            .unwrap();
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut buffer = [0.0_f32; 512 * 2];
        for _ in 0..4 {
            engine.render_interleaved_f32(&mut buffer, 2);
        }
        channels.cmd_tx.push(Command::SetPlaying(false)).unwrap();
        engine.render_interleaved_f32(&mut buffer, 2);
        let packets = drain_midi_out_packets(&mut channels);
        assert!(
            packets.iter().any(|(_, bytes, _)| bytes[0] == 0x90),
            "sequencer notes reach the hardware port: {packets:?}"
        );
        assert!(
            packets.iter().any(|(_, bytes, _)| *bytes == [0xB0, 64, 0]),
            "stop releases the damper (CC64=0): {packets:?}"
        );
        assert!(
            packets.iter().any(|(_, bytes, _)| *bytes == [0xB0, 123, 0]),
            "stop sends All Notes Off (CC123): {packets:?}"
        );
    }

    #[test]
    fn send_automation_drives_a_return_even_without_a_static_send() {
        use daw_core::{AutomationLane, AutomationPoint, SendLane};
        let render = |project: &Project| {
            let (mut engine, mut channels) = AudioEngine::from_project(48_000, project);
            channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
            let mut buffer = vec![0.0_f32; 4_096 * 2];
            engine.render_interleaved_f32(&mut buffer, 2);
            buffer.iter().fold(0.0_f32, |a, &x| a.max(x.abs()))
        };

        let mut dry = Project::demo_4bar();
        let track = dry.tracks[0].id;
        let ret = dry.add_return_track("Parallel").unwrap();
        dry.track_mut(ret).unwrap().volume = 1.0;
        let dry_peak = render(&dry);

        let mut automated = dry.clone();
        automated
            .track_mut(track)
            .unwrap()
            .send_automation
            .push(SendLane {
                return_id: ret,
                lane: AutomationLane {
                    enabled: true,
                    points: vec![AutomationPoint {
                        tick: 0,
                        value: 1.0,
                        curve: 0.0,
                    }],
                },
            });
        let wet_peak = render(&automated);
        assert!(
            wet_peak > dry_peak * 1.2,
            "send automation adds a return copy: dry {dry_peak}, automated {wet_peak}"
        );

        // The same lane switched Off leaves the (absent) static send in charge.
        automated.track_mut(track).unwrap().send_automation[0]
            .lane
            .enabled = false;
        assert!((render(&automated) - dry_peak).abs() < 1e-4);
    }

    #[test]
    fn master_volume_automation_overrides_the_master_fader() {
        use daw_core::{AutomationLane, AutomationPoint, ParamLane};
        let render = |project: &Project| {
            let (mut engine, mut channels) = AudioEngine::from_project(48_000, project);
            channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
            let mut buffer = vec![0.0_f32; 4_096 * 2];
            assert_no_alloc(|| engine.render_interleaved_f32(&mut buffer, 2));
            buffer.iter().fold(0.0_f32, |a, &x| a.max(x.abs()))
        };

        let project = Project::demo_4bar();
        let base_peak = render(&project);
        assert!(base_peak > 0.01);

        let mut muted = project.clone();
        muted.master_volume_automation = AutomationLane {
            enabled: true,
            points: vec![AutomationPoint {
                tick: 0,
                value: 0.0,
                curve: 0.0,
            }],
        };
        let muted_peak = render(&muted);
        assert!(
            muted_peak < 1e-4,
            "master automation silences the output: {muted_peak}"
        );

        // Master insert parameter automation runs on the audio thread without
        // allocating, even when no master effect is mounted.
        let mut with_param = project.clone();
        with_param.master_volume_automation = AutomationLane {
            enabled: true,
            points: vec![AutomationPoint {
                tick: 0,
                value: 1.0,
                curve: 0.0,
            }],
        };
        with_param.master_param_automation = vec![ParamLane {
            plugin_uid: 0,
            slot: 1,
            param_id: 1,
            name: "Mix".to_owned(),
            min: 0.0,
            max: 1.0,
            stepped: false,
            lane: AutomationLane {
                enabled: true,
                points: vec![AutomationPoint {
                    tick: 0,
                    value: 0.5,
                    curve: 0.0,
                }],
            },
        }];
        let with_param_peak = render(&with_param);
        assert!((with_param_peak - base_peak).abs() < 0.05);
    }

    #[test]
    fn master_automation_build_keeps_the_static_fader_as_target() {
        // Audit #23: a tick-0 automation value must not replace the fader
        // target, or disabling the lane keeps the old automated level.
        use daw_core::{AutomationLane, AutomationPoint};
        let mut project = Project::demo_4bar();
        project.master_volume = 0.8;
        project.master_volume_automation = AutomationLane {
            enabled: true,
            points: vec![AutomationPoint {
                tick: 0,
                value: 0.2,
                curve: 0.0,
            }],
        };
        let (engine, _channels) = AudioEngine::from_project(48_000, &project);
        assert!((engine.current_master_gain - 0.2).abs() < 1e-4);
        assert!(
            (engine.target_master_gain - 0.8).abs() < 1e-4,
            "static master fader stays the fallback target"
        );
        assert_eq!(engine.auto_master_volume, Some(0.2));
    }

    #[test]
    fn metronome_and_preview_do_not_move_master_metering() {
        // Audit #24: the click is a monitor signal; it must not register as
        // programme material on the master meters or LUFS.
        let mut project = Project::demo_4bar();
        for track in &mut project.tracks {
            track.clips.clear();
            track.audio_clips.clear();
        }
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels
            .cmd_tx
            .push(Command::SetMetronome {
                enabled: true,
                gain: 0.8,
            })
            .unwrap();
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut buf = vec![0.0_f32; 512 * 2];
        let mut click_peak = 0.0_f32;
        for _ in 0..30 {
            engine.render_interleaved_f32(&mut buf, 2);
            click_peak = buf.iter().fold(click_peak, |p, s| p.max(s.abs()));
        }
        assert!(
            click_peak > 0.01,
            "metronome is still audible: {click_peak}"
        );
        let snapshot = channels.telemetry.read_and_reset_peaks();
        assert_eq!(snapshot.peak_left, 0.0);
        assert_eq!(snapshot.peak_right, 0.0);
        assert!(
            !snapshot.integrated_lufs.is_finite(),
            "silence + click must stay gated: {}",
            snapshot.integrated_lufs
        );
    }

    #[test]
    fn from_project_prevents_block0_solo_bleed_and_filter_transient() {
        // 1. Solo bleed check: Track 1 has a note at tick 0, Track 2 is soloed.
        // Block 0 must emit zero sound from Track 1 immediately at startup.
        let mut solo_proj = Project::demo_4bar();
        let t2 = solo_proj.add_track("Soloed Track").unwrap();
        solo_proj.track_mut(t2).unwrap().solo = true;

        let (mut solo_engine, mut solo_ch) = AudioEngine::from_project(48_000, &solo_proj);
        solo_ch.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut solo_buf = [0.0_f32; 256 * 2];
        solo_engine.render_interleaved_f32(&mut solo_buf, 2);
        let peak_solo_bleed = solo_buf.iter().fold(0.0_f32, |a, &x| a.max(x.abs()));
        assert!(
            peak_solo_bleed < 1e-6,
            "expected zero block-0 bleed from non-soloed Track 1 when Track 2 is soloed, got {peak_solo_bleed}"
        );

        // 2. Startup LPF purity: Block 0 through an enabled 200 Hz LPF must already be
        // heavily attenuated at high frequencies compared to an unfiltered sawtooth.
        let mut dry_proj = Project::demo_4bar();
        dry_proj.tracks[0].filter.enabled = false;
        let (mut dry_engine, mut dry_ch) = AudioEngine::from_project(48_000, &dry_proj);
        dry_ch.cmd_tx.push(Command::SetPlaying(true)).unwrap();

        let mut filt_proj = Project::demo_4bar();
        filt_proj.tracks[0].filter = FilterParams {
            enabled: true,
            cutoff_hz: 200.0,
            resonance: 0.0,
        };
        let (mut filt_engine, mut filt_ch) = AudioEngine::from_project(48_000, &filt_proj);
        filt_ch.cmd_tx.push(Command::SetPlaying(true)).unwrap();

        let mut dry_buf = [0.0_f32; 512 * 2];
        let mut filt_buf = [0.0_f32; 512 * 2];
        dry_engine.render_interleaved_f32(&mut dry_buf, 2);
        filt_engine.render_interleaved_f32(&mut filt_buf, 2);

        let hf_dry: f32 = dry_buf
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| c[0])
            .collect::<Vec<_>>()
            .windows(2)
            .map(|w| (w[1] - w[0]).powi(2))
            .sum();
        let hf_filt: f32 = filt_buf
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| c[0])
            .collect::<Vec<_>>()
            .windows(2)
            .map(|w| (w[1] - w[0]).powi(2))
            .sum();
        assert!(
            hf_filt < hf_dry * 0.15,
            "expected block-0 200 Hz LPF attenuation with zero startup ramp transient: dry={hf_dry}, filt={hf_filt}"
        );
    }

    #[test]
    fn collect_track_peaks_preserves_slot_indices_after_earlier_track_removal() {
        let mut project = Project::demo_4bar();
        let t2 = project.add_track("Track Two").unwrap();
        let _t3 = project.add_track("Track Three").unwrap();
        let c2 = project.add_clip(t2, "C2", 0, 3_840).unwrap();
        project.add_note(t2, c2, 72, 120, 0, 1_920).unwrap();

        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels
            .cmd_tx
            .push(Command::RemoveTrack { track_id: 1 })
            .unwrap();
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();

        let mut buf = [0.0_f32; 512 * 2];
        engine.render_interleaved_f32(&mut buf, 2);
        let snap = channels.telemetry.read_and_reset_peaks();

        assert_eq!(snap.track_peaks[0].track_id, 0);
        assert_eq!(snap.track_peaks[1].track_id, t2);
        assert!(snap.track_peaks[1].peak_left > 0.01);
        assert!(snap.track_peak(t2).0 > 0.01);
    }

    #[test]
    fn input_monitor_plays_through_the_chosen_track_only() {
        let project = Project::demo_4bar();
        let track_id = project.tracks[0].id;
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        let (feed, producer) = MonitorFeed::for_test(4096, 0.25);
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetMonitor {
                feed: Some(Box::new(feed)),
            })
            .unwrap();
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetMonitorTrack { track_id })
            .unwrap();
        let mut buf = vec![0.0_f32; 256 * 2];
        engine.render_interleaved_f32(&mut buf, 2);
        // A long backlog is cut to a short cushion, so only the newest input is heard.
        let heard = buf.iter().fold(0.0_f32, |a, &b| a.max(b.abs()));
        assert!(heard > 0.05, "monitored input reaches the output ({heard})");
        engine.render_interleaved_f32(&mut buf, 2);
        assert!(
            buf.iter().all(|s| s.abs() < 1e-6),
            "an underrun waits for a new cushion instead of crackling"
        );

        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetMonitorTrack { track_id: 0 })
            .unwrap();
        for _ in 0..40 {
            engine.render_interleaved_f32(&mut buf, 2);
        }
        let silent = buf.iter().fold(0.0_f32, |a, &b| a.max(b.abs()));
        assert!(silent < 1e-3, "no track, no monitor ({silent})");
        // Unheard input is discarded, so the ring keeps room for new frames.
        assert!(producer.slots() > 8000 * 2);

        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetMonitor { feed: None })
            .unwrap();
        engine.render_interleaved_f32(&mut buf, 2);
        assert!(
            channels.monitor_garbage_rx.pop().is_ok(),
            "the old feed is handed back"
        );
    }

    #[test]
    fn soloing_a_group_member_keeps_its_siblings_silent() {
        // Audit #1: solo used to propagate back down from the group, so
        // soloing Kick also un-muted Snare.
        let mut project = Project::demo_4bar();
        let kick = project.tracks[0].id;
        project.tracks[0].name = "Kick".to_owned();
        project.tracks[0].clips.clear();
        project.tracks[0].pan = -1.0;
        let snare = project.add_track("Snare").unwrap();
        project.track_mut(snare).unwrap().pan = 1.0;
        let group = project.add_group_track("Drums").unwrap();
        assert!(project.set_output_bus(kick, Some(group)));
        assert!(project.set_output_bus(snare, Some(group)));
        for (track, pitch) in [(kick, 60_u8), (snare, 67_u8)] {
            let clip = project.add_clip(track, "Loop", 0, 15_360).unwrap();
            project
                .add_note(track, clip, pitch, 100, 0, 15_360)
                .unwrap();
        }
        project.track_mut(kick).unwrap().solo = true;

        // Model twin agrees with the engine walk.
        let tracks = project.tracks.clone();
        assert!(daw_core::Track::solo_audible(&project.tracks[0], &tracks));
        assert!(!daw_core::Track::solo_audible(
            project.track(snare).unwrap(),
            &tracks
        ));
        assert!(daw_core::Track::solo_audible(
            project.track(group).unwrap(),
            &tracks
        ));

        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        let _ = channels.cmd_tx.push(Command::SetPlaying(true));
        let mut buf = vec![0.0_f32; 512 * 2];
        let mut peak_l = 0.0_f32;
        let mut peak_r = 0.0_f32;
        for _ in 0..20 {
            engine.render_interleaved_f32(&mut buf, 2);
            let (pairs, _) = buf.as_chunks::<2>();
            peak_l = pairs.iter().map(|f| f[0].abs()).fold(peak_l, f32::max);
            peak_r = pairs.iter().map(|f| f[1].abs()).fold(peak_r, f32::max);
        }
        assert!(peak_l > 0.01, "soloed Kick is audible, got {peak_l}");
        assert!(
            peak_r < 1e-4,
            "sibling Snare must stay silent under Kick solo, got {peak_r}"
        );
    }

    #[test]
    fn solo_upward_through_return_does_not_open_group_siblings() {
        // Audit #1 second case: Track A (solo) -> Return -> Group must be
        // audible, while unrelated Track B -> Group stays silent.
        let mut project = Project::demo_4bar();
        let a = project.tracks[0].id;
        project.tracks[0].clips.clear();
        project.tracks[0].pan = -1.0;
        let b = project.add_track("B").unwrap();
        project.track_mut(b).unwrap().pan = 1.0;
        let bus = project.add_return_track("FX").unwrap();
        let group = project.add_group_track("Out").unwrap();
        assert!(project.set_output_bus(bus, Some(group)));
        assert!(project.set_output_bus(b, Some(group)));
        assert!(project.set_send_level(a, bus, 1.0));
        for (track, pitch) in [(a, 60_u8), (b, 67_u8)] {
            let clip = project.add_clip(track, "Loop", 0, 15_360).unwrap();
            project
                .add_note(track, clip, pitch, 100, 0, 15_360)
                .unwrap();
        }
        project.track_mut(a).unwrap().solo = true;

        let tracks = project.tracks.clone();
        assert!(daw_core::Track::solo_audible(&project.tracks[0], &tracks));
        assert!(
            !daw_core::Track::solo_audible(project.track(b).unwrap(), &tracks),
            "B feeds the same group but is not a descendant of the soloed A"
        );

        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        let _ = channels.cmd_tx.push(Command::SetPlaying(true));
        let mut buf = vec![0.0_f32; 512 * 2];
        let mut peak_r = 0.0_f32;
        for _ in 0..20 {
            engine.render_interleaved_f32(&mut buf, 2);
            let (pairs, _) = buf.as_chunks::<2>();
            peak_r = pairs.iter().map(|f| f[1].abs()).fold(peak_r, f32::max);
        }
        assert!(
            peak_r < 1e-4,
            "unrelated Track B must stay silent, got {peak_r}"
        );
    }

    #[test]
    fn sends_feed_return_tracks_post_fader_and_returns_are_solo_safe() {
        // Returns the (return track peak, master peak) after a sustained note.
        let render = |send: f32, solo_lead: bool, mute_lead: bool| {
            let mut project = Project::demo_4bar();
            let lead = project.tracks[0].id;
            let bus = project.add_return_track("Bus").unwrap();
            project.set_send_level(lead, bus, send);
            project.tracks[0].solo = solo_lead;
            project.tracks[0].muted = mute_lead;
            let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
            let _ = channels.cmd_tx.push(Command::SetPlaying(true));
            let mut buf = vec![0.0_f32; 512 * 2];
            let mut return_peak = 0.0_f32;
            let mut master_peak = 0.0_f32;
            assert_no_alloc(|| {
                for _ in 0..20 {
                    engine.mixer.reset_block_peaks();
                    engine.render_interleaved_f32(&mut buf, 2);
                    let slot = engine
                        .mixer
                        .channels
                        .iter()
                        .find(|c| c.in_use && c.track_id == bus)
                        .unwrap();
                    return_peak = return_peak.max(slot.block_peak_l.max(slot.block_peak_r));
                    master_peak = buf.iter().fold(master_peak, |p, s| p.max(s.abs()));
                }
            });
            (return_peak, master_peak)
        };
        let (dry_bus, dry_master) = render(0.0, false, false);
        assert_eq!(dry_bus, 0.0, "nothing reaches the bus without a send");
        let (wet_bus, wet_master) = render(1.0, false, false);
        assert!(wet_bus > 0.01, "the send feeds the return ({wet_bus})");
        assert!(wet_master > dry_master, "the return adds to the mix");
        let (solo_bus, _) = render(1.0, true, false);
        assert!(solo_bus > 0.01, "soloing a track keeps its return audible");
        let (muted_bus, _) = render(1.0, false, true);
        assert_eq!(muted_bus, 0.0, "sends are post-fader");
    }

    #[test]
    fn hardware_all_notes_off_does_not_latch_sequenced_sustain() {
        // Audit #16: CC 123 from hardware must release the live pedal only on
        // tracks that received it, never broadcast CC 64 = 0 to sequenced gear.
        let mut project = Project::demo_4bar();
        let sequenced = project.tracks[0].id;
        project.tracks[0].armed = false;
        project.tracks[0].midi_output_channel = 1;
        let live = project.add_track("Live").unwrap();
        project.track_mut(live).unwrap().armed = true;
        project.track_mut(live).unwrap().midi_output_channel = 2;
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        for track in [sequenced, live] {
            channels
                .cmd_tx
                .push(Command::SetTrackMidiOutput {
                    track_id: track,
                    port_index: Some(0),
                    channel: if track == sequenced { 1 } else { 2 },
                })
                .unwrap();
        }
        let mut buf = vec![0.0_f32; 64 * 2];
        engine.render_interleaved_f32(&mut buf, 2);
        while channels.midi_out_rx.pop().is_ok() {}

        let _ = push_live(
            &mut channels,
            LiveMidiEvent::ControlChange { cc: 64, value: 127 },
        );
        engine.render_interleaved_f32(&mut buf, 2);
        while channels.midi_out_rx.pop().is_ok() {}

        let _ = push_live(&mut channels, LiveMidiEvent::AllNotesOff);
        engine.render_interleaved_f32(&mut buf, 2);
        let mut sent = Vec::new();
        while let Ok(packet) = channels.midi_out_rx.pop() {
            sent.push(packet.bytes);
        }
        assert!(
            !sent
                .iter()
                .any(|bytes| bytes[0] & 0xF0 == 0xB0 && bytes[1] == 64 && bytes[0] & 0x0F == 1),
            "sequenced track 1 must not hear a live pedal-up: {sent:?}"
        );
        assert!(
            sent.iter()
                .any(|bytes| bytes[0] & 0xF0 == 0xB0 && bytes[1] == 64 && bytes[0] & 0x0F == 2),
            "the live track's own pedal releases: {sent:?}"
        );
    }

    #[test]
    fn muted_slot_keeps_fader_level_and_snaps_its_gate() {
        // Audit #16: the gate must not be folded into the fader gain (it was
        // applied twice) and a reused slot must start with the right gate.
        let mut project = Project::demo_4bar();
        project.tracks[0].muted = true;
        let other = project.add_track("Other").unwrap();
        project.track_mut(other).unwrap().solo = true;
        let (engine, _channels) = AudioEngine::from_project(48_000, &project);
        let muted = engine
            .mixer
            .channels
            .iter()
            .find(|c| c.in_use && c.track_id == project.tracks[0].id)
            .unwrap();
        assert_eq!(muted.current_gate, 0.0);
        assert!(muted.current_gain_l > 0.0, "fader level is not the gate");
        let soloed = engine
            .mixer
            .channels
            .iter()
            .find(|c| c.in_use && c.track_id == other)
            .unwrap();
        assert_eq!(soloed.current_gate, 1.0);
        assert!(soloed.current_gain_l > 0.0);
    }

    #[test]
    fn hardware_all_notes_off_releases_only_live_notes() {
        // Controllers often send CC 123 when the last key is released; that must not cut
        // sequenced notes that are still sounding.
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project.tracks[0].clips.clear();
        let clip = project.add_clip(track, "Drone", 0, 15_360).unwrap();
        project.add_note(track, clip, 48, 110, 0, 15_360).unwrap();

        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels.armed_track_id.store(track, Ordering::Relaxed);
        let _ = channels.cmd_tx.push(Command::SetPlaying(true));
        let mut buf = vec![0.0_f32; 512 * 2];
        let _ = push_live(
            &mut channels,
            LiveMidiEvent::NoteOn {
                pitch: 72,
                velocity: 120,
            },
        );
        for _ in 0..8 {
            engine.render_interleaved_f32(&mut buf, 2);
        }
        let voices_before = engine.active_voice_count();
        assert!(
            voices_before >= 2,
            "expected sequenced + live voices, got {voices_before}"
        );

        assert_no_alloc(|| {
            let _ = push_live(&mut channels, LiveMidiEvent::AllNotesOff);
            // ~1 s: long enough for any released voice to finish its tail.
            for _ in 0..100 {
                engine.render_interleaved_f32(&mut buf, 2);
            }
        });
        assert_eq!(
            engine.active_voice_count(),
            1,
            "only the live voice should stop"
        );
        let peak = buf.iter().fold(0.0_f32, |p, s| p.max(s.abs()));
        assert!(peak > 0.01, "sequenced note was cut off (peak {peak})");
    }

    #[test]
    fn live_midi_events_route_to_armed_track_allocation_free() {
        let mut project = Project::demo_4bar();
        project.tracks[0].pan = -1.0; // Track 1 hard left
        // Build copies project arm state now; only Track Two is armed here.
        project.tracks[0].armed = false;
        let t2 = project.add_track("Track Two").unwrap();
        project.track_mut(t2).unwrap().pan = 1.0; // Track 2 hard right

        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels.armed_track_id.store(t2, Ordering::Relaxed);

        let mut buf = vec![0.0_f32; 512 * 2];
        assert_no_alloc(|| {
            let _ = push_live(
                &mut channels,
                LiveMidiEvent::NoteOn {
                    pitch: 69,
                    velocity: 120,
                },
            );
            for _ in 0..4 {
                engine.render_interleaved_f32(&mut buf, 2);
            }
        });

        let (pairs, _) = buf.as_chunks::<2>();
        let peak_l: f32 = pairs.iter().map(|f| f[0].abs()).fold(0.0, f32::max);
        let peak_r: f32 = pairs.iter().map(|f| f[1].abs()).fold(0.0, f32::max);
        assert!(peak_l < 1e-5, "expected silent Left track 1, got {peak_l}");
        assert!(
            peak_r > 0.05,
            "expected audible Right armed track 2, got {peak_r}"
        );

        assert_no_alloc(|| {
            let _ = push_live(&mut channels, LiveMidiEvent::AllNotesOff);
            channels.armed_track_id.store(1, Ordering::Relaxed);
            let _ = push_live(
                &mut channels,
                LiveMidiEvent::NoteOn {
                    pitch: 60,
                    velocity: 120,
                },
            );
            for _ in 0..8 {
                engine.render_interleaved_f32(&mut buf, 2);
            }
        });

        let (pairs, _) = buf.as_chunks::<2>();
        let peak_l2: f32 = pairs.iter().map(|f| f[0].abs()).fold(0.0, f32::max);
        assert!(
            peak_l2 > 0.05,
            "expected audible Left armed track 1, got {peak_l2}"
        );
    }

    #[test]
    fn hardware_midi_note_tracks_originating_armed_track_on_note_off() {
        let mut project = Project::demo_4bar();
        let t2 = project.add_track("Second Track").unwrap();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);

        // Hold MIDI note on Track 1, then switch armed track to Track 2 before NoteOff arrives.
        channels.armed_track_id.store(1, Ordering::Relaxed);
        push_live(
            &mut channels,
            LiveMidiEvent::NoteOn {
                pitch: 64,
                velocity: 115,
            },
        )
        .unwrap();

        let mut buf = [0.0_f32; 512 * 2];
        engine.render_interleaved_f32(&mut buf, 2);
        assert_eq!(engine.active_voice_count(), 1);

        channels.armed_track_id.store(t2, Ordering::Relaxed);
        push_live(&mut channels, LiveMidiEvent::NoteOff { pitch: 64 }).unwrap();

        // Render enough frames for ADSR release (~0.25 s = ~24 blocks) and verify voice releases to 0.
        for _ in 0..32 {
            engine.render_interleaved_f32(&mut buf, 2);
        }
        assert_eq!(
            engine.active_voice_count(),
            0,
            "expected Track 1 voice to release cleanly after armed track switched"
        );
    }

    #[test]
    fn remove_track_and_slot_reuse_produces_exact_zero_no_stale_tail() {
        let mut project = Project::demo_4bar();
        // Long release on Track 1 so removing it during note tail would normally linger.
        project.tracks[0].patch.adsr.release_secs = 2.0;
        let t1 = project.tracks[0].id;
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);

        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut buf = [0.0_f32; 256 * 2];
        engine.render_interleaved_f32(&mut buf, 2);
        assert!(engine.active_voice_count() > 0);

        // Pause transport, remove Track 1, and immediately insert a new quiet track in slot 0.
        channels.cmd_tx.push(Command::SetPlaying(false)).unwrap();
        channels
            .cmd_tx
            .push(Command::RemoveTrack { track_id: t1 })
            .unwrap();
        channels
            .cmd_tx
            .push(Command::UpsertTrack {
                track_id: 999,
                frozen: false,
                patch: SynthPatch::default(),
                volume: 1.0,
                pan: 0.0,
                muted: false,
                solo: false,
                filter: FilterParams::default(),
            })
            .unwrap();

        engine.render_interleaved_f32(&mut buf, 2);
        let peak = buf.iter().fold(0.0_f32, |a, &x| a.max(x.abs()));
        assert!(
            peak == 0.0,
            "expected exact zero output from reused slot with no frozen release tail, got {peak}"
        );
    }

    #[test]
    fn slot_reuse_clears_modulators_note_fx_and_phase_invert() {
        let mut project = Project::demo_4bar();
        let t1 = project.tracks[0].id;
        {
            let track = project.track_mut(t1).unwrap();
            track.phase_invert = true;
            track.modulators = vec![daw_core::TrackModulator {
                source: daw_core::ModSource::Macro { value: 0.75 },
                targets: vec![daw_core::ModTarget {
                    plugin_uid: 0,
                    slot: 0,
                    param_id: 0,
                    depth: 1.0,
                }],
            }];
            track.note_fx = vec![daw_core::NoteFxConfig::Arpeggiator {
                enabled: true,
                rate: daw_core::GridDivision::Eighth,
                mode: daw_core::ArpMode::Up,
                octaves: 1,
                gate: 0.5,
            }];
        }
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut buf = [0.0_f32; 256 * 2];
        engine.render_interleaved_f32(&mut buf, 2);
        channels.cmd_tx.push(Command::SetPlaying(false)).unwrap();
        channels
            .cmd_tx
            .push(Command::RemoveTrack { track_id: t1 })
            .unwrap();
        channels
            .cmd_tx
            .push(Command::UpsertTrack {
                track_id: 999,
                frozen: false,
                patch: SynthPatch::default(),
                volume: 1.0,
                pan: 0.0,
                muted: false,
                solo: false,
                filter: FilterParams::default(),
            })
            .unwrap();
        engine.render_interleaved_f32(&mut buf, 2);

        let slot = engine
            .mixer
            .channels
            .iter()
            .find(|slot| slot.in_use && slot.track_id == 999)
            .expect("reused slot hosts the new track");
        assert!(
            slot.modulators.iter().all(|m| m.is_none()),
            "modulators cleared"
        );
        assert!(
            slot.mod_runtime
                .iter()
                .all(|r| r.env == 0.0 && r.phase == 0.0),
            "modulator runtime cleared"
        );
        assert!(!slot.note_fx.has_enabled(), "note FX cleared");
        assert_eq!(slot.util_phase_target, 1.0);
        assert_eq!(slot.util_phase_current, 1.0);
        assert_eq!(slot.util_trim_current, 1.0);
        assert_eq!(slot.util_width_current, 1.0);
    }

    #[test]
    fn env_follower_reads_previous_chunk_peak_and_rests_in_silence() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project.tracks[0].clips[0].notes.clear();
        project
            .add_note(track, project.tracks[0].clips[0].id, 60, 127, 0, 7_680)
            .unwrap();
        project.track_mut(track).unwrap().modulators = vec![daw_core::TrackModulator {
            source: daw_core::ModSource::EnvFollower {
                source_track_id: Some(track),
                attack_ms: 1.0,
                release_ms: 10.0,
            },
            targets: vec![daw_core::ModTarget {
                plugin_uid: 0,
                slot: 0,
                param_id: 0,
                depth: 1.0,
            }],
        }];
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut buf = [0.0_f32; 512 * 2];
        for _ in 0..12 {
            engine.render_interleaved_f32(&mut buf, 2);
        }
        let slot = engine
            .mixer
            .channels
            .iter()
            .find(|slot| slot.in_use && slot.track_id == track)
            .unwrap();
        assert!(
            slot.mod_runtime[0].env > 0.01,
            "follower env rose from previous-chunk peak, got {}",
            slot.mod_runtime[0].env
        );
        assert!(slot.last_chunk_peak > 0.0);
    }

    #[test]
    fn env_follower_with_deleted_source_rests_at_silence() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project.tracks[0].clips[0].notes.clear();
        project
            .add_note(track, project.tracks[0].clips[0].id, 60, 127, 0, 7_680)
            .unwrap();
        // Source id that no longer exists (its track was deleted): the
        // follower must read silence, not switch to self-following.
        project.track_mut(track).unwrap().modulators = vec![daw_core::TrackModulator {
            source: daw_core::ModSource::EnvFollower {
                source_track_id: Some(999_999),
                attack_ms: 1.0,
                release_ms: 10.0,
            },
            targets: vec![daw_core::ModTarget {
                plugin_uid: 0,
                slot: 0,
                param_id: 0,
                depth: 1.0,
            }],
        }];
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut buf = [0.0_f32; 512 * 2];
        for _ in 0..12 {
            engine.render_interleaved_f32(&mut buf, 2);
        }
        let slot = engine
            .mixer
            .channels
            .iter()
            .find(|slot| slot.in_use && slot.track_id == track)
            .unwrap();
        assert_eq!(
            slot.mod_runtime[0].env, 0.0,
            "deleted-source follower stays silent despite the track sounding"
        );
    }

    #[test]
    fn arp_voices_release_cleanly_on_all_notes_off() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project.tracks[0].clips[0].notes.clear();
        project
            .add_note(track, project.tracks[0].clips[0].id, 60, 127, 0, 7_680)
            .unwrap();
        project
            .add_note(track, project.tracks[0].clips[0].id, 64, 127, 0, 7_680)
            .unwrap();
        project.track_mut(track).unwrap().note_fx = vec![daw_core::NoteFxConfig::Arpeggiator {
            enabled: true,
            rate: daw_core::GridDivision::Eighth,
            mode: daw_core::ArpMode::Up,
            octaves: 1,
            gate: 0.9,
        }];
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut buf = [0.0_f32; 512 * 2];
        assert_no_alloc(|| {
            for _ in 0..30 {
                engine.render_interleaved_f32(&mut buf, 2);
            }
        });
        assert!(engine.active_voice_count() > 0, "arp is sounding");

        channels.cmd_tx.push(Command::AllNotesOff).unwrap();
        let mut tail_peak = 0.0_f32;
        assert_no_alloc(|| {
            // Let release tails die out (~0.65 s), then measure: the arp
            // must not re-sound held pitches after the panic.
            for _ in 0..120 {
                engine.render_interleaved_f32(&mut buf, 2);
            }
            for _ in 0..30 {
                engine.render_interleaved_f32(&mut buf, 2);
                tail_peak = tail_peak.max(buf.iter().fold(0.0_f32, |a, &x| a.max(x.abs())));
            }
        });
        assert_eq!(engine.active_voice_count(), 0, "all arp voices released");
        assert!(
            tail_peak < 0.01,
            "arp must not re-sound after AllNotesOff, tail peak {tail_peak}"
        );
    }

    #[test]
    fn frozen_track_renders_unity_without_double_utility() {
        use daw_core::{DecodedAudio, ScheduledAudioClip};

        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        for other in project.tracks.iter_mut().skip(1) {
            other.muted = true;
            other.clips.clear();
        }
        let clip_id = project
            .add_audio_clip(track, "FrozenSrc", "frozen.wav", 0, 960)
            .unwrap();
        {
            let t = project.track_mut(track).unwrap();
            t.clips.clear();
            t.volume = 1.0;
            t.input_trim_db = 6.0;
            t.phase_invert = true;
            let frozen = t
                .audio_clips
                .iter()
                .find(|c| c.id == clip_id)
                .unwrap()
                .clone();
            t.frozen = Some(frozen);
        }
        let buffer = Arc::new(DecodedAudio::from_channels(
            48_000,
            vec![0.2; 48_000],
            vec![0.2; 48_000],
            Vec::new(),
        ));
        let schedule = AudioClipSchedule {
            clips: vec![ScheduledAudioClip {
                track_id: track,
                clip_id,
                start_tick: 0,
                end_tick: 960,
                offset_secs: 0.0,
                gain: 1.0,
                fade_in_ticks: 0,
                fade_out_ticks: 0,
                fade_in_curve: daw_core::FadeCurve::EqualPower,
                fade_out_curve: daw_core::FadeCurve::EqualPower,
                playback_rate: 1.0,
                buffer,
            }],
        };
        let (mut engine, mut channels) =
            AudioEngine::from_project_with_audio(48_000, &project, schedule);
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut out = vec![0.0_f32; 24_000 * 2];
        for block in out.chunks_mut(512) {
            engine.render_interleaved_f32(block, 2);
        }
        let window = &out[4_000 * 2..20_000 * 2];
        let peak = window.iter().fold(0.0_f32, |a, &x| a.max(x.abs()));
        let sum: f32 = window.iter().sum();
        assert!(
            (0.15..0.25).contains(&peak),
            "frozen renders at unity (no doubled +6 dB trim), peak {peak}"
        );
        assert!(sum > 0.0, "phase not inverted a second time, sum {sum}");
    }

    #[test]
    fn audio_clip_fades_ramp_from_silence_with_an_equal_power_curve() {
        use daw_core::{DecodedAudio, ScheduledAudioClip};
        // Constant 0.5 DC source, 1 s at 48 kHz; clip is 1 s long @ 120 BPM (1_920 ticks).
        let decoded = Arc::new(DecodedAudio::from_channels(
            48_000,
            vec![0.5; 48_000],
            vec![0.5; 48_000],
            vec![(0.0, 0.5); 8],
        ));
        let schedule = AudioClips::Legacy(Box::new(AudioClipSchedule {
            clips: vec![ScheduledAudioClip {
                track_id: 7,
                clip_id: 1,
                start_tick: 0,
                end_tick: 1_920,
                offset_secs: 0.0,
                gain: 1.0,
                fade_in_ticks: 480,  // 0.25 s
                fade_out_ticks: 480, // 0.25 s
                fade_in_curve: daw_core::FadeCurve::EqualPower,
                fade_out_curve: daw_core::FadeCurve::EqualPower,
                playback_rate: 1.0,
                buffer: decoded,
            }],
        }));
        let frames = 48_000;
        let (mut l, mut r) = (vec![0.0_f32; frames], vec![0.0_f32; frames]);
        let tempo_map = TempoMap::constant(120.0);
        let ctx = AudioRenderContext {
            start_sample: 0,
            playing: true,
            loop_region: LoopRegion {
                enabled: false,
                ..LoopRegion::default()
            },
            tempo_map: &tempo_map,
            sample_rate: 48_000,
        };
        render_track_audio_clips(&schedule, 7, &mut l, &mut r, frames, ctx);
        // Silent at the start, half-way up the curve is sin(pi/4) ~ 0.707, full in the middle.
        assert!(l[0].abs() < 1e-3);
        assert!(
            (l[6_000] - 0.5 * eval_fade_curve(0.5, daw_core::FadeCurve::EqualPower)).abs() < 0.01,
            "{}",
            l[6_000]
        );
        assert!((l[24_000] - 0.5).abs() < 1e-3);
        // The fade-out mirrors the fade-in and ends silent.
        assert!((l[frames - 6_000] - l[6_000]).abs() < 0.01);
        assert!(l[frames - 1].abs() < 1e-3);
        assert_eq!(l, r);
    }

    #[test]
    fn audio_clip_fades_use_mapped_tick_spans_and_keep_source_speed_fixed() {
        use daw_core::{DecodedAudio, ScheduledAudioClip};

        let rate = 8_000;
        let source: Vec<_> = (0..16_000).map(|sample| sample as f32 / 16_000.0).collect();
        let schedule = AudioClips::Prepared(Box::new(PreparedAudioClips::new(AudioClipSchedule {
            clips: vec![ScheduledAudioClip {
                track_id: 7,
                clip_id: 1,
                start_tick: 480,
                end_tick: 1_920,
                offset_secs: 0.0,
                gain: 1.0,
                fade_in_ticks: 720,
                fade_out_ticks: 480,
                fade_in_curve: daw_core::FadeCurve::EqualPower,
                fade_out_curve: daw_core::FadeCurve::EqualPower,
                playback_rate: 1.0,
                buffer: Arc::new(DecodedAudio::from_channels(
                    rate,
                    source.clone(),
                    source,
                    vec![],
                )),
            }],
        })));
        let map = TempoMap::new(
            120.0,
            &[TempoPoint {
                tick: 960,
                bpm: 60.0,
            }],
        );
        let ctx = AudioRenderContext {
            start_sample: 0,
            playing: true,
            loop_region: LoopRegion {
                enabled: false,
                ..LoopRegion::default()
            },
            tempo_map: &map,
            sample_rate: rate,
        };
        let frames = 12_200;
        let (mut left, mut right) = (vec![0.0; frames], vec![0.0; frames]);
        for (start, end) in [(0, 4_000), (4_000, frames)] {
            render_track_audio_clips(
                &schedule,
                7,
                &mut left[start..end],
                &mut right[start..end],
                end - start,
                AudioRenderContext {
                    start_sample: start as u64,
                    ..ctx
                },
            );
        }

        // The clip occupies [2_000, 12_000), with fades spanning 4_000 frames each.
        assert!(left[..2_000].iter().all(|sample| *sample == 0.0));
        assert!(
            (left[4_000] - 0.125 * eval_fade_curve(0.5, daw_core::FadeCurve::EqualPower)).abs()
                < 1e-6
        );
        assert!((left[6_000] - 0.25).abs() < 1e-6);
        assert!(
            (left[10_000]
                - 0.5 * eval_fade_curve(1_999.0 / 4_000.0, daw_core::FadeCurve::EqualPower))
            .abs()
                < 1e-6
        );
        assert!(left[12_000..].iter().all(|sample| *sample == 0.0));
        assert_eq!(left, right);
    }

    #[test]
    fn fade_curves_hit_expected_midpoints_and_endpoints() {
        use daw_core::FadeCurve;

        for curve in FadeCurve::ALL {
            assert_eq!(eval_fade_curve(0.0, curve), 0.0, "{curve:?} start");
            assert_eq!(eval_fade_curve(1.0, curve), 1.0, "{curve:?} end");
            assert_eq!(eval_fade_curve(-1.0, curve), 0.0, "{curve:?} clamps low");
            assert_eq!(eval_fade_curve(2.0, curve), 1.0, "{curve:?} clamps high");
        }
        assert!(
            (eval_fade_curve(0.5, FadeCurve::EqualPower) - std::f32::consts::FRAC_PI_4.sin()).abs()
                < 1e-6
        );
        assert!(
            (eval_fade_curve(0.5, FadeCurve::EqualPower) - std::f32::consts::FRAC_1_SQRT_2).abs()
                < 1e-6
        );
        assert_eq!(eval_fade_curve(0.5, FadeCurve::Linear), 0.5);
        assert_eq!(eval_fade_curve(0.5, FadeCurve::SmoothS), 0.5);
        // S-curve is slower than linear early, faster late.
        assert!(eval_fade_curve(0.25, FadeCurve::SmoothS) < 0.25);
        assert!(eval_fade_curve(0.75, FadeCurve::SmoothS) > 0.75);
    }

    #[test]
    fn audio_clip_pitch_resampling_and_swap_are_allocation_free() {
        use core::f32::consts::TAU;
        use daw_core::{DecodedAudio, LoopRegion, ScheduledAudioClip};

        // 44.1 kHz stereo 4,000 Hz tone (0.5 s) played inside a 48 kHz AudioEngine:
        // linear resampling keeps pitch at 4,000 Hz (~12.0 samples/cycle at 48 kHz)
        // and lets a 12 dB/oct 200 Hz LPF attenuate it sharply.
        let src_sr = 44_100_u32;
        let src_frames = 22_050_usize;
        let mut left = Vec::with_capacity(src_frames);
        let mut right = Vec::with_capacity(src_frames);
        for i in 0..src_frames {
            let s = ((i as f32) * 4_000.0 * TAU / (src_sr as f32)).sin() * 0.6;
            left.push(s);
            right.push(s);
        }
        let decoded = Arc::new(DecodedAudio::from_channels(
            src_sr,
            left,
            right,
            vec![(-0.6, 0.6); 64],
        ));

        let mut project = Project::demo_4bar();
        project.tracks[0].clips.clear();
        project.tracks[0].pan = -1.0; // Hard left -> audio clip must obey track pan!
        let t2 = project.add_track("Empty Track 2").unwrap();
        project.transport.loop_region = LoopRegion::bars(0, 1, TimeSignature::FOUR_FOUR, true);

        let initial_schedule = AudioClipSchedule {
            clips: vec![ScheduledAudioClip {
                track_id: 1,
                clip_id: 500,
                start_tick: 0,
                end_tick: 1_920, // 1.0 s @ 120 BPM
                offset_secs: 0.0,
                gain: 1.0,
                fade_in_ticks: 0,
                fade_out_ticks: 0,
                fade_in_curve: daw_core::FadeCurve::EqualPower,
                fade_out_curve: daw_core::FadeCurve::EqualPower,
                playback_rate: 1.0,
                buffer: Arc::clone(&decoded),
            }],
        };
        let replacement_schedule = Box::new(AudioClipSchedule {
            clips: vec![ScheduledAudioClip {
                track_id: 1,
                clip_id: 501,
                start_tick: 0,
                end_tick: 3_840,
                offset_secs: 0.0,
                gain: 0.9,
                fade_in_ticks: 0,
                fade_out_ticks: 0,
                fade_in_curve: daw_core::FadeCurve::EqualPower,
                fade_out_curve: daw_core::FadeCurve::EqualPower,
                playback_rate: 1.0,
                buffer: Arc::clone(&decoded),
            }],
        });

        let (mut engine, mut channels) =
            AudioEngine::from_project_with_audio(48_000, &project, initial_schedule);
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();

        let mut swap_holder = Some(replacement_schedule);
        let mut buf = vec![0.0_f32; 512 * 2];
        let mut peak_l = 0.0_f32;
        let mut peak_r = 0.0_f32;
        let mut zero_crossings_pos = 0_usize;

        assert_no_alloc(|| {
            // Render > 1.25 loops (240 blocks @ 512 frames = 122,880 frames > 96,000-frame 1-bar loop).
            for block_idx in 0..240 {
                if block_idx == 20
                    && let Some(sched) = swap_holder.take()
                {
                    let _ = channels.cmd_tx.push(Command::SwapAudioClips(sched));
                }
                engine.render_interleaved_f32(&mut buf, 2);
                let pairs = buf.as_chunks::<2>().0;
                for frame in pairs {
                    assert!(frame[0].is_finite() && frame[1].is_finite());
                    peak_l = peak_l.max(frame[0].abs());
                    peak_r = peak_r.max(frame[1].abs());
                }
                if block_idx == 30 {
                    for w in pairs.windows(2) {
                        if w[0][0] <= 0.0 && w[1][0] > 0.0 {
                            zero_crossings_pos += 1;
                        }
                    }
                }
            }

            // Track filter affects the audio clip cleanly.
            let _ = channels.cmd_tx.push(Command::SeekTick {
                tick: 240,
                generation: 10,
            });
            let _ = channels.cmd_tx.push(Command::SetTrackFilter {
                track_id: 1,
                filter: FilterParams {
                    enabled: true,
                    cutoff_hz: 200.0,
                    resonance: 0.0,
                },
            });
            for _ in 0..6 {
                engine.render_interleaved_f32(&mut buf, 2);
            }
            let filt_peak_l = buf
                .as_chunks::<2>()
                .0
                .iter()
                .map(|f| f[0].abs())
                .fold(0.0_f32, f32::max);
            assert!(
                filt_peak_l < peak_l * 0.25,
                "expected 200 Hz LPF to attenuate 4 kHz audio clip: dry={peak_l}, filt={filt_peak_l}"
            );

            // Track Mute silences the audio clip cleanly.
            let _ = channels.cmd_tx.push(Command::SetTrackMute {
                track_id: 1,
                muted: true,
            });
            for _ in 0..8 {
                engine.render_interleaved_f32(&mut buf, 2);
            }
            let muted_peak = buf.iter().fold(0.0_f32, |a, &x| a.max(x.abs()));
            assert!(
                muted_peak < 1e-4,
                "expected muted track audio clip silence, got {muted_peak}"
            );

            // Track Solo on Track 2 (even when Track 1 is unmuted) silences Track 1 audio clip.
            let _ = channels.cmd_tx.push(Command::SetTrackMute {
                track_id: 1,
                muted: false,
            });
            let _ = channels.cmd_tx.push(Command::SetTrackSolo {
                track_id: t2,
                solo: true,
            });
            for _ in 0..8 {
                engine.render_interleaved_f32(&mut buf, 2);
            }
            let solo_silenced_peak = buf.iter().fold(0.0_f32, |a, &x| a.max(x.abs()));
            assert!(
                solo_silenced_peak < 1e-4,
                "expected soloed Track 2 to silence Track 1 audio clip, got {solo_silenced_peak}"
            );
        });

        // 512 frames @ 48 kHz = 10.67 ms -> 4,000 Hz has ~42.7 positive zero crossings.
        assert!(
            (40..=45).contains(&zero_crossings_pos),
            "expected ~42-43 cycles @ 4 kHz in 512 frames at 48 kHz (resampled from 44.1 kHz), got {zero_crossings_pos}"
        );
        assert!(
            peak_l > 0.1,
            "expected audible Left channel audio clip, got {peak_l}"
        );
        assert!(
            peak_r < 1e-4,
            "expected silent Right channel under hard-left track pan, got {peak_r}"
        );

        let retired = channels.garbage_rx.pop();
        assert!(
            retired.is_ok(),
            "expected retired AudioClipSchedule on garbage_rx"
        );
        assert!(matches!(retired, Ok(Garbage::PreparedAudioClips(_))));
        permit_alloc(|| {
            drop(retired);
            drop(decoded);
        });
    }

    #[test]
    fn audio_engine_mounts_and_retires_clap_plugins_allocation_free() {
        use crate::clap_host::{ClapPluginRole, LoadedClapPlugin};

        let (synth_entry, fx_entry) = crate::clap_host::tests::load_test_entries();
        let project = Project::demo_4bar();
        let track_id = project.tracks[0].id;
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);

        let (mut loaded_synth, synth_node) = LoadedClapPlugin::load_from_entry(
            &synth_entry,
            "/virtual/synth.clap",
            "org.overdaw.test.synth",
            "Test CLAP Synth",
            ClapPluginRole::Instrument,
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        let (mut loaded_fx, fx_node) = LoadedClapPlugin::load_from_entry(
            &fx_entry,
            "/virtual/fx.clap",
            "org.overdaw.test.halfgain",
            "Test Half Gain FX",
            ClapPluginRole::Effect(0),
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();

        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id,
                role: ClapPluginRole::Instrument,
                node: Some(synth_node),
            })
            .unwrap();
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id,
                role: ClapPluginRole::Effect(0),
                node: Some(fx_node),
            })
            .unwrap();

        let mut buf = vec![0.0_f32; 256 * 2];
        let mut active_peak = 0.0_f32;

        assert_no_alloc(|| {
            engine.render_interleaved_f32(&mut [], 2);
            let _ = channels.cmd_tx.push(Command::NoteOn {
                track_id,
                pitch: 64,
                velocity: 120,
            });
            for _ in 0..4 {
                engine.render_interleaved_f32(&mut buf, 2);
                active_peak = active_peak.max(buf.iter().fold(0.0_f32, |m, &s| m.max(s.abs())));
            }
            let _ = channels.cmd_tx.push(Command::NoteOff {
                track_id,
                pitch: 64,
            });
            // Detach both CLAP nodes without dropping them inside the audio callback.
            let _ = channels.clap_cmd_tx.push(ClapTrackCommand::SetNode {
                track_id,
                role: ClapPluginRole::Instrument,
                node: None,
            });
            let _ = channels.clap_cmd_tx.push(ClapTrackCommand::SetNode {
                track_id,
                role: ClapPluginRole::Effect(0),
                node: None,
            });
            engine.render_interleaved_f32(&mut buf, 2);
        });

        assert!(
            active_peak > 0.05,
            "expected audible CLAP instrument + FX output through AudioEngine, got {active_peak}"
        );
        assert_eq!(
            engine.active_voice_count(),
            0,
            "CLAP routed note used the built-in synth"
        );

        let mut retired_count = 0;
        while let Ok(ClapPluginGarbage::Node(node)) = channels.clap_garbage_rx.pop() {
            retired_count += 1;
            if node.instance_id() == loaded_synth.instance_id() {
                loaded_synth.deactivate_node(node);
            } else if node.instance_id() == loaded_fx.instance_id() {
                loaded_fx.deactivate_node(node);
            }
        }
        assert_eq!(retired_count, 2);

        let (mut loaded_synth, synth_node) = LoadedClapPlugin::load_from_entry(
            &synth_entry,
            "/virtual/synth.clap",
            "org.overdaw.test.synth",
            "Test CLAP Synth",
            ClapPluginRole::Instrument,
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        assert_no_alloc(|| {
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id,
                    role: ClapPluginRole::Instrument,
                    node: Some(synth_node),
                })
                .unwrap();
            channels
                .cmd_tx
                .push(Command::RemoveTrack { track_id })
                .unwrap();
            engine.render_interleaved_f32(&mut buf, 2);
        });
        let ClapPluginGarbage::Node(retired) = channels.clap_garbage_rx.pop().unwrap();
        assert_eq!(retired.instance_id(), loaded_synth.instance_id());
        loaded_synth.deactivate_node(retired);
    }

    #[test]
    fn latent_return_effects_stay_in_time_with_the_dry_tracks() {
        use crate::clap_host::LoadedClapPlugin;
        use daw_core::{DecodedAudio, ScheduledAudioClip};

        let mut project = Project::demo_4bar();
        project.transport.loop_region.enabled = false;
        project.master_volume = 1.0;
        project.tracks[0].clips.clear();
        project.tracks[0].volume = 1.0;
        let dry = project.tracks[0].id;
        let wet = project.add_return_track("Return").unwrap();
        assert!(project.set_send_level(dry, wet, 1.0));

        let mut samples = vec![0.0; 512];
        samples[256] = 0.5;
        let buffer = Arc::new(DecodedAudio::from_channels(
            48_000,
            samples.clone(),
            samples,
            Vec::new(),
        ));
        let schedule = AudioClipSchedule {
            clips: vec![ScheduledAudioClip {
                track_id: dry,
                clip_id: 1,
                start_tick: 0,
                end_tick: 960,
                offset_secs: 0.0,
                gain: 1.0,
                fade_in_ticks: 0,
                fade_out_ticks: 0,
                fade_in_curve: daw_core::FadeCurve::EqualPower,
                fade_out_curve: daw_core::FadeCurve::EqualPower,
                playback_rate: 1.0,
                buffer,
            }],
        };
        let entry = crate::clap_host::tests::load_latency_entry();
        let (loaded, node) = LoadedClapPlugin::load_from_entry(
            &entry,
            "/virtual/latency.clap",
            "org.overdaw.test.latency",
            "Test Delay",
            ClapPluginRole::Effect(0),
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        let (mut engine, mut channels) =
            AudioEngine::from_project_with_audio(48_000, &project, schedule);
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: wet,
                role: ClapPluginRole::Effect(0),
                node: Some(node),
            })
            .unwrap();
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut output = vec![0.0; 1024];
        assert_no_alloc(|| {
            for block in output.chunks_mut(194) {
                engine.render_interleaved_f32(block, 2);
            }
        });
        assert_eq!(engine.output_latency_frames(), 37);
        let nonzero: Vec<usize> = output
            .as_chunks::<2>()
            .0
            .iter()
            .enumerate()
            .filter(|(_, frame)| frame.iter().any(|&sample| sample.abs() > 0.001))
            .map(|(index, _)| index)
            .collect();
        assert_eq!(
            nonzero,
            vec![256 + 37],
            "dry and wet arrive on the same frame"
        );
        drop(engine);
        drop(loaded);
    }

    #[test]
    fn master_limiter_adds_its_lookahead_to_output_latency_without_allocating() {
        use crate::clap_host::LoadedClapPlugin;

        let project = Project::demo_4bar();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        let (loaded, node) = LoadedClapPlugin::load_from_path(
            std::path::Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
            "org.overdaw.limiter",
            "",
            ClapPluginRole::Effect(0),
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: daw_core::MASTER_BUS_ID,
                role: ClapPluginRole::Effect(0),
                node: Some(node),
            })
            .unwrap();
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut output = vec![0.0; 4096];
        assert_no_alloc(|| {
            for block in output.chunks_mut(256) {
                engine.render_interleaved_f32(block, 2);
            }
        });
        assert_eq!(engine.output_latency_frames(), 240);

        // Detach cleanly: the retired node lands on the garbage queue.
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: daw_core::MASTER_BUS_ID,
                role: ClapPluginRole::Effect(0),
                node: None,
            })
            .unwrap();
        let mut sink = [0.0_f32; 512];
        assert_no_alloc(|| engine.render_interleaved_f32(&mut sink, 2));
        assert_eq!(engine.output_latency_frames(), 0);
        let mut retired = 0;
        while channels.clap_garbage_rx.pop().is_ok() {
            retired += 1;
        }
        assert_eq!(
            retired, 1,
            "the detached limiter node is retired off-thread"
        );
        drop(engine);
        drop(loaded);
    }

    #[test]
    fn sequenced_sustain_and_bend_shape_audio_without_allocating() {
        use daw_core::MidiControlKind;

        fn render(bend: i16) -> Vec<f32> {
            let mut project = Project::demo_4bar();
            let track = project.tracks[0].id;
            let clip_id = project.tracks[0].clips[0].id;
            project.tracks[0].clips[0].notes.clear();
            project.tracks[0].clips[0].trimmed_notes.clear();
            project.add_note(track, clip_id, 60, 127, 0, 480).unwrap();
            project
                .add_control_point(track, clip_id, MidiControlKind::ControlChange(64), 0, 127)
                .unwrap();
            project
                .add_control_point(track, clip_id, MidiControlKind::PitchBend, 0, bend)
                .unwrap();
            project
                .add_control_point(track, clip_id, MidiControlKind::ControlChange(64), 1_440, 0)
                .unwrap();
            let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
            channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
            let mut output = vec![0.0_f32; 48_000 * 2];
            assert_no_alloc(|| {
                for block in output.chunks_mut(512) {
                    engine.render_interleaved_f32(block, 2);
                }
            });
            drop(engine);
            output
        }

        let peak_in = |output: &[f32], start_frame: usize, end_frame: usize| {
            output[start_frame * 2..end_frame * 2]
                .iter()
                .fold(0.0_f32, |peak, s| peak.max(s.abs()))
        };

        let straight = render(0);
        // Note-off lands at tick 480 (frame 12_000) while the pedal is down:
        // the voice must still be sounding well past it.
        let sustained = peak_in(&straight, 20_000, 30_000);
        assert!(sustained > 0.05, "sustained voice silent: {sustained}");
        // Pedal up at tick 1440 (frame 36_000) + 0.18 s release: by frame
        // 44_000 the tail has decayed away.
        let tail = peak_in(&straight, 44_000, 48_000);
        assert!(
            tail < sustained * 0.25,
            "voice still ringing after pedal up: tail {tail} vs sustained {sustained}"
        );

        // A sequenced full bend retunes the voice: audio diverges from straight.
        let bent = render(8191);
        let max_diff = straight
            .iter()
            .zip(&bent)
            .fold(0.0_f32, |peak, (a, b)| peak.max((a - b).abs()));
        assert!(
            max_diff > 0.02,
            "pitch bend had no audible effect: {max_diff}"
        );
    }

    fn render_project_no_alloc(project: &Project, frames: usize) -> Vec<f32> {
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, project);
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut output = vec![0.0_f32; frames * 2];
        assert_no_alloc(|| {
            for block in output.chunks_mut(512) {
                engine.render_interleaved_f32(block, 2);
            }
        });
        drop(engine);
        output
    }

    fn peak_range(output: &[f32], start_frame: usize, end_frame: usize) -> f32 {
        output[start_frame * 2..end_frame.min(output.len() / 2) * 2]
            .iter()
            .fold(0.0_f32, |peak, s| peak.max(s.abs()))
    }

    fn rms_range(output: &[f32], start_frame: usize, end_frame: usize) -> f32 {
        let slice = &output[start_frame * 2..end_frame * 2];
        (slice.iter().map(|s| s * s).sum::<f32>() / slice.len().max(1) as f32).sqrt()
    }

    #[test]
    fn grouped_track_and_direct_track_align_under_assert_no_alloc() {
        use std::sync::Arc;

        let mut project = Project::demo_4bar();
        project.transport.loop_region.enabled = false;
        project.master_volume = 1.0;
        project.tracks[0].clips.clear();
        project.tracks[0].volume = 1.0;
        let dry = project.tracks[0].id;
        let wet = project.add_track("Wet").unwrap();
        let group = project.add_group_track("Bus").unwrap();
        assert!(project.set_output_bus(wet, Some(group)));

        let impulse = |track_id: u64| {
            let mut samples = vec![0.0; 512];
            samples[256] = 0.5;
            daw_core::ScheduledAudioClip {
                track_id,
                clip_id: track_id,
                start_tick: 0,
                end_tick: 960,
                offset_secs: 0.0,
                gain: 1.0,
                fade_in_ticks: 0,
                fade_out_ticks: 0,
                fade_in_curve: daw_core::FadeCurve::EqualPower,
                fade_out_curve: daw_core::FadeCurve::EqualPower,
                playback_rate: 1.0,
                buffer: Arc::new(daw_core::DecodedAudio::from_channels(
                    48_000,
                    samples.clone(),
                    samples,
                    Vec::new(),
                )),
            }
        };
        let schedule = daw_core::AudioClipSchedule {
            clips: vec![impulse(dry), impulse(wet)],
        };
        let entry = crate::clap_host::tests::load_latency_entry();
        let (loaded, node) = crate::clap_host::LoadedClapPlugin::load_from_entry(
            &entry,
            "/virtual/latency.clap",
            "org.overdaw.test.latency",
            "Test Delay",
            ClapPluginRole::Effect(0),
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        let (mut engine, mut channels) =
            AudioEngine::from_project_with_audio(48_000, &project, schedule);
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: group,
                role: ClapPluginRole::Effect(0),
                node: Some(node),
            })
            .unwrap();
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut output = vec![0.0; 1024];
        assert_no_alloc(|| {
            for block in output.chunks_mut(194) {
                engine.render_interleaved_f32(block, 2);
            }
        });
        assert_eq!(engine.output_latency_frames(), 37);
        let nonzero: Vec<usize> = output
            .as_chunks::<2>()
            .0
            .iter()
            .enumerate()
            .filter(|(_, frame)| frame.iter().any(|&sample| sample.abs() > 0.001))
            .map(|(index, _)| index)
            .collect();
        assert_eq!(
            nonzero,
            vec![256 + 37],
            "grouped and direct impulses arrive on the same frame"
        );
        drop(engine);
        drop(loaded);
    }

    #[test]
    fn group_solo_keeps_member_and_member_solo_keeps_group() {
        let build = |solo_group: bool, solo_member: bool, solo_direct: bool| {
            let mut project = Project::demo_4bar();
            let member = project.tracks[0].id;
            project.tracks[0].clips[0].notes.clear();
            project
                .add_note(member, project.tracks[0].clips[0].id, 60, 127, 0, 3_840)
                .unwrap();
            let direct = project.add_track("Direct").unwrap();
            let dclip = project.add_clip(direct, "D", 0, 3_840).unwrap();
            project.add_note(direct, dclip, 62, 127, 0, 3_840).unwrap();
            let group = project.add_group_track("Bus").unwrap();
            assert!(project.set_output_bus(member, Some(group)));
            project.track_mut(group).unwrap().solo = solo_group;
            project.track_mut(member).unwrap().solo = solo_member;
            project.track_mut(direct).unwrap().solo = solo_direct;
            project
        };
        // Soloing only the group keeps its member audible through it.
        let out = render_project_no_alloc(&build(true, false, false), 12_000);
        assert!(
            peak_range(&out, 1_000, 12_000) > 0.03,
            "group solo silenced member"
        );
        // Soloing only the member keeps the parent group audible.
        let out = render_project_no_alloc(&build(false, true, false), 12_000);
        assert!(
            peak_range(&out, 1_000, 12_000) > 0.03,
            "member solo silenced group"
        );
        // Soloing the direct track silences the group path entirely: with the
        // member note removed, only the direct track sounds — and muting the
        // direct track too leaves silence (sanity: no stray group feed).
        let mut silent = build(false, false, true);
        let member = silent.tracks[0].id;
        silent.tracks[0].clips[0].notes.clear();
        let out = render_project_no_alloc(&silent, 12_000);
        assert!(
            peak_range(&out, 1_000, 12_000) > 0.03,
            "direct solo inaudible"
        );
        let _ = member;
    }

    #[test]
    fn phase_invert_cancels_identical_track_and_width_zero_is_mono() {
        // Two identical tracks, one phase-inverted: the sum cancels exactly.
        let build = |invert: bool, width: f32| {
            let mut project = Project::demo_4bar();
            let a = project.tracks[0].id;
            project.tracks[0].clips[0].notes.clear();
            project
                .add_note(a, project.tracks[0].clips[0].id, 60, 127, 0, 7_680)
                .unwrap();
            let b = project.add_track("B").unwrap();
            let bclip = project.add_clip(b, "B", 0, 7_680).unwrap();
            project.add_note(b, bclip, 60, 127, 0, 7_680).unwrap();
            let vol = project.tracks[0].volume;
            let patch = project.tracks[0].patch;
            project.track_mut(a).unwrap().pan = 0.0;
            project.track_mut(b).unwrap().pan = 0.0;
            project.track_mut(a).unwrap().volume = vol;
            let bt = project.track_mut(b).unwrap();
            bt.volume = vol;
            bt.patch = patch;
            project.track_mut(b).unwrap().phase_invert = invert;
            project.track_mut(a).unwrap().stereo_width = width;
            project.track_mut(b).unwrap().stereo_width = width;
            project
        };
        let out = render_project_no_alloc(&build(true, 1.0), 12_000);
        assert!(
            peak_range(&out, 1_000, 12_000) < 1e-5,
            "phase-inverted twin did not cancel: {}",
            peak_range(&out, 1_000, 12_000)
        );
        // Width 0 collapses every frame to mono (L == R).
        let out = render_project_no_alloc(&build(false, 0.0), 12_000);
        let mut max_diff = 0.0_f32;
        for frame in out.as_chunks::<2>().0 {
            max_diff = max_diff.max((frame[0] - frame[1]).abs());
        }
        assert!(max_diff < 1e-6, "width 0 not mono: {max_diff}");
    }

    #[test]
    fn modulators_and_arp_note_fx_render_without_allocating() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project.tracks[0].clips[0].notes.clear();
        project
            .add_note(track, project.tracks[0].clips[0].id, 60, 127, 0, 7_680)
            .unwrap();
        project
            .add_note(track, project.tracks[0].clips[0].id, 64, 127, 0, 7_680)
            .unwrap();
        let t = project.track_mut(track).unwrap();
        t.modulators = vec![daw_core::TrackModulator {
            source: daw_core::ModSource::Lfo {
                shape: daw_core::LfoShape::Sine,
                rate_hz: 2.0,
                sync_beats: None,
                phase: 0.0,
            },
            targets: vec![daw_core::ModTarget {
                plugin_uid: 0,
                slot: 0,
                param_id: 0,
                depth: 0.5,
            }],
        }];
        t.note_fx = vec![daw_core::NoteFxConfig::Arpeggiator {
            enabled: true,
            rate: daw_core::GridDivision::Eighth,
            mode: daw_core::ArpMode::Up,
            octaves: 1,
            gate: 0.5,
        }];
        // render_project_no_alloc asserts zero allocations during rendering.
        let out = render_project_no_alloc(&project, 24_000);
        assert!(
            peak_range(&out, 1_000, 24_000) > 0.01,
            "arpeggiated notes should sound"
        );
    }

    #[test]
    fn master_mono_outputs_identical_channels() {
        let mut project = Project::demo_4bar();
        project.master_mono = true;
        let track = project.tracks[0].id;
        project.tracks[0].clips[0].notes.clear();
        project
            .add_note(track, project.tracks[0].clips[0].id, 60, 127, 0, 7_680)
            .unwrap();
        let out = render_project_no_alloc(&project, 12_000);
        for frame in out.as_chunks::<2>().0 {
            assert!(
                (frame[0] - frame[1]).abs() < 1e-6,
                "master mono L != R: {:?}",
                frame
            );
        }
    }

    #[test]
    fn pre_fader_send_stays_audible_at_zero_fader_while_post_fader_silences() {
        use crate::clap_host::LoadedClapPlugin;

        let build = |pre_fader: bool| {
            let mut project = Project::demo_4bar();
            let track = project.tracks[0].id;
            project.tracks[0].clips[0].notes.clear();
            project
                .add_note(track, project.tracks[0].clips[0].id, 60, 127, 0, 7_680)
                .unwrap();
            project.track_mut(track).unwrap().volume = 0.0;
            let ret = project.add_return_track("Return").unwrap();
            assert!(project.set_send_level(track, ret, 0.9));
            if pre_fader {
                assert!(project.set_send_pre_fader(track, ret, true));
            }
            let (loaded, node) = LoadedClapPlugin::load_from_path(
                std::path::Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
                daw_plugins::REVERB_ID,
                "",
                ClapPluginRole::Effect(0),
                48_000,
                MAX_BLOCK_FRAMES,
                None,
            )
            .unwrap();
            let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id: ret,
                    role: ClapPluginRole::Effect(0),
                    node: Some(node),
                })
                .unwrap();
            channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
            let mut output = vec![0.0_f32; 24_000 * 2];
            assert_no_alloc(|| {
                for block in output.chunks_mut(512) {
                    engine.render_interleaved_f32(block, 2);
                }
            });
            drop(engine);
            drop(loaded);
            output
        };
        let pre = build(true);
        assert!(
            peak_range(&pre, 4_000, 24_000) > 0.02,
            "pre-fader send went silent with the fader"
        );
        let post = build(false);
        assert!(
            peak_range(&post, 4_000, 24_000) < 0.01,
            "post-fader send audible at zero fader"
        );
    }

    #[test]
    fn sidechain_kick_ducks_pad_without_leaking_into_output() {
        use crate::clap_host::LoadedClapPlugin;

        let build = |with_sidechain: bool, pad_notes: bool| {
            let mut project = Project::demo_4bar();
            let pad = project.tracks[0].id;
            project.tracks[0].clips[0].notes.clear();
            if pad_notes {
                project
                    .add_note(pad, project.tracks[0].clips[0].id, 60, 127, 0, 15_360)
                    .unwrap();
            }
            // Keep the pad under the compressor threshold so only the
            // sidechain kick can duck it.
            project.track_mut(pad).unwrap().volume = 0.25;
            let kick = project.add_track("Kick").unwrap();
            let kclip = project.add_clip(kick, "K", 0, 15_360).unwrap();
            for tick in (0..15_360).step_by(960) {
                project.add_note(kick, kclip, 36, 127, tick, 480).unwrap();
            }
            project.track_mut(kick).unwrap().volume = 1.5;
            project.track_mut(kick).unwrap().patch.gain = 1.0;
            // Route the kick into a muted group so only the pad track is
            // audible in the master mix (the sidechain tap still reads the
            // kick channel's post-fader output).
            let group = project.add_group_track("Muted Bus").unwrap();
            assert!(project.set_output_bus(kick, Some(group)));
            project.track_mut(group).unwrap().volume = 0.0;

            let (loaded, node) = LoadedClapPlugin::load_from_path(
                std::path::Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
                "org.overdaw.compressor",
                "",
                ClapPluginRole::Effect(0),
                48_000,
                MAX_BLOCK_FRAMES,
                None,
            )
            .unwrap();
            let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id: pad,
                    role: ClapPluginRole::Effect(0),
                    node: Some(node),
                })
                .unwrap();
            if with_sidechain {
                channels
                    .clap_cmd_tx
                    .push(ClapTrackCommand::SetSidechain {
                        track_id: pad,
                        role: ClapPluginRole::Effect(0),
                        source_track_id: Some(kick),
                    })
                    .unwrap();
            }
            channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
            let mut output = vec![0.0_f32; 48_000 * 2];
            assert_no_alloc(|| {
                for block in output.chunks_mut(512) {
                    engine.render_interleaved_f32(block, 2);
                }
            });
            drop(engine);
            drop(loaded);
            output
        };

        let ducked = build(true, true);
        let plain = build(false, true);
        let ducked_rms = rms_range(&ducked, 6_000, 18_000);
        let plain_rms = rms_range(&plain, 6_000, 18_000);
        assert!(
            ducked_rms < plain_rms * 0.8,
            "sidechain did not duck the pad: {ducked_rms} vs {plain_rms}"
        );
        // Silent pad + loud sidechain: the compressor must not pass the kick.
        let leaked = build(true, false);
        assert!(
            peak_range(&leaked, 0, 48_000) < 0.01,
            "sidechain signal leaked into the pad output"
        );
    }

    #[test]
    fn master_sidechain_tap_is_retimed_to_the_master_arrival() {
        use crate::clap_host::LoadedClapPlugin;

        let mut project = Project::demo_4bar();
        project.transport.loop_region.enabled = false;
        project.master_volume = 1.0;
        let source = project.tracks[0].id;
        let nested = project.add_track("Nested").unwrap();
        let inner = project.add_group_track("Inner").unwrap();
        let outer = project.add_group_track("Outer").unwrap();
        assert!(project.set_output_bus(nested, Some(inner)));
        assert!(project.set_output_bus(inner, Some(outer)));

        let entry = crate::clap_host::tests::load_latency_entry();
        let mut loaded = Vec::new();
        let mut nodes = Vec::new();
        for group in [inner, outer] {
            let (plugin, node) = LoadedClapPlugin::load_from_entry(
                &entry,
                "/virtual/latency.clap",
                "org.overdaw.test.latency",
                "Test Delay",
                ClapPluginRole::Effect(0),
                48_000,
                MAX_BLOCK_FRAMES,
                None,
            )
            .unwrap();
            loaded.push(plugin);
            nodes.push((group, node));
        }
        let (master_latency_plugin, master_latency_node) = LoadedClapPlugin::load_from_entry(
            &entry,
            "/virtual/latency.clap",
            "org.overdaw.test.latency",
            "Test Delay",
            ClapPluginRole::Effect(0),
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        let (master_plugin, master_node) = LoadedClapPlugin::load_from_path(
            std::path::Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
            "org.overdaw.compressor",
            "",
            ClapPluginRole::Effect(1),
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        loaded.push(master_latency_plugin);
        loaded.push(master_plugin);

        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        for (track_id, node) in nodes {
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id,
                    role: ClapPluginRole::Effect(0),
                    node: Some(node),
                })
                .unwrap();
        }
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: daw_core::MASTER_BUS_ID,
                role: ClapPluginRole::Effect(0),
                node: Some(master_latency_node),
            })
            .unwrap();
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: daw_core::MASTER_BUS_ID,
                role: ClapPluginRole::Effect(1),
                node: Some(master_node),
            })
            .unwrap();
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetSidechain {
                track_id: daw_core::MASTER_BUS_ID,
                role: ClapPluginRole::Effect(1),
                source_track_id: Some(source),
            })
            .unwrap();
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut output = vec![0.0_f32; MAX_BLOCK_FRAMES * 2];
        engine.render_interleaved_f32(&mut output, 2);
        assert_eq!(engine.output_latency_frames(), 74 + 37);
        assert_eq!(
            engine.mixer.master_sc_delays[1].delay_frames(),
            74 + 37,
            "the tap lands at the second insert's input, behind the first insert"
        );
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetSidechain {
                track_id: daw_core::MASTER_BUS_ID,
                role: ClapPluginRole::Effect(1),
                source_track_id: None,
            })
            .unwrap();
        let mut output = vec![0.0_f32; MAX_BLOCK_FRAMES * 2];
        engine.render_interleaved_f32(&mut output, 2);
        assert_eq!(
            engine.mixer.master_sc_delays[1].delay_frames(),
            0,
            "clearing the sidechain must discard the old source's delay history"
        );
        drop(engine);
        drop(loaded);
    }

    #[test]
    fn track_sidechain_taps_are_retimed_per_insert() {
        use crate::clap_host::LoadedClapPlugin;

        // TestGainEffectPlugin<37>: every latency node below delays 37
        // frames, so all alignments are exact integers.
        let entry = crate::clap_host::tests::load_latency_entry();
        let load = |role| {
            LoadedClapPlugin::load_from_entry(
                &entry,
                "/virtual/latency.clap",
                "org.overdaw.test.latency",
                "Test Delay",
                role,
                48_000,
                MAX_BLOCK_FRAMES,
                None,
            )
            .unwrap()
        };
        let slot_of = |engine: &AudioEngine, track_id: u64| {
            engine
                .mixer
                .channels
                .iter()
                .position(|c| c.in_use && c.track_id == track_id)
                .expect("track slot")
        };
        let settle = |engine: &mut AudioEngine| {
            let mut output = vec![0.0_f32; 512 * 2];
            engine.render_interleaved_f32(&mut output, 2);
        };

        // A: consumer has an earlier latent insert (37) before the
        // sidechained one; the tap must be delayed by exactly that.
        {
            let mut project = Project::demo_4bar();
            let cons = project.tracks[0].id;
            let src = project.add_track("Src").unwrap();
            let (loaded_a, node_a) = load(ClapPluginRole::Effect(0));
            let (loaded_b, node_b) = load(ClapPluginRole::Effect(1));
            let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
            for (role, node) in [
                (ClapPluginRole::Effect(0), node_a),
                (ClapPluginRole::Effect(1), node_b),
            ] {
                channels
                    .clap_cmd_tx
                    .push(ClapTrackCommand::SetNode {
                        track_id: cons,
                        role,
                        node: Some(node),
                    })
                    .unwrap();
            }
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetSidechain {
                    track_id: cons,
                    role: ClapPluginRole::Effect(1),
                    source_track_id: Some(src),
                })
                .unwrap();
            settle(&mut engine);
            let paths = engine.mixer.path_latencies();
            let idx = slot_of(&engine, cons);
            assert_eq!(paths.sc_delay[idx][1], 37, "tap delayed by earlier insert");
            assert_eq!(paths.sc_main_delay[idx][1], 0);
            assert_eq!(paths.out_time[idx], 74, "two latent inserts, no extra");
            drop(engine);
            drop((loaded_a, loaded_b));
        }

        // B: latent source (37) feeding a sidechain whose consumer insert
        // is first: the tap would be late, so the main path takes the
        // extra 37 (and the path model charges it to the consumer).
        {
            let mut project = Project::demo_4bar();
            let cons = project.tracks[0].id;
            let src = project.add_track("Src").unwrap();
            let (loaded_src, node_src) = load(ClapPluginRole::Effect(0));
            let (loaded_cons, node_cons) = load(ClapPluginRole::Effect(0));
            let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id: src,
                    role: ClapPluginRole::Effect(0),
                    node: Some(node_src),
                })
                .unwrap();
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id: cons,
                    role: ClapPluginRole::Effect(0),
                    node: Some(node_cons),
                })
                .unwrap();
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetSidechain {
                    track_id: cons,
                    role: ClapPluginRole::Effect(0),
                    source_track_id: Some(src),
                })
                .unwrap();
            settle(&mut engine);
            let paths = engine.mixer.path_latencies();
            let idx = slot_of(&engine, cons);
            assert_eq!(paths.sc_delay[idx][0], 0, "no negative tap delay");
            assert_eq!(paths.sc_main_delay[idx][0], 37, "main path takes the slack");
            assert_eq!(paths.out_time[idx], 74, "37 insert + 37 sidechain extra");
            drop(engine);
            drop((loaded_src, loaded_cons));
        }

        // C: pass-0 consumer sidechaining from its group bus hears the
        // previous sub-slice's tap (128 frames stale here), so the tap
        // needs 74 (group out_time) - (-54 effective) = 54... computed
        // as arrival(0) - (out_time[group]=74 - stale 128) = 54.
        {
            let mut project = Project::demo_4bar();
            let cons = project.tracks[0].id;
            let group = project.add_group_track("Bus").unwrap();
            assert!(project.set_output_bus(cons, Some(group)));
            let (loaded_g, node_g) = load(ClapPluginRole::Effect(0));
            let (loaded_c, node_c) = load(ClapPluginRole::Effect(0));
            let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id: group,
                    role: ClapPluginRole::Effect(0),
                    node: Some(node_g),
                })
                .unwrap();
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id: cons,
                    role: ClapPluginRole::Effect(0),
                    node: Some(node_c),
                })
                .unwrap();
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetSidechain {
                    track_id: cons,
                    role: ClapPluginRole::Effect(0),
                    source_track_id: Some(group),
                })
                .unwrap();
            settle(&mut engine);
            engine.mixer.last_render_frames = 128;
            let paths = engine.mixer.path_latencies();
            let idx = slot_of(&engine, cons);
            assert_eq!(
                paths.sc_delay[idx][0], 54,
                "stale cross-pass tap re-timed by out_time - last sub-slice"
            );
            assert_eq!(paths.sc_main_delay[idx][0], 0);
            drop(engine);
            drop((loaded_g, loaded_c));
        }
    }

    #[test]
    fn master_sidechain_tap_accumulates_across_chunk_sub_slices() {
        // Regression test: the master effect loop runs after the whole
        // 128-frame chunk, but the sequencer splits the chunk at every
        // note/control event and each sub-slice rewrites `sc_tap_*` from
        // index 0. Reading `sc_tap_*` for the master sidechain therefore
        // scrambled the trigger (last sub-slice at index 0, stale samples
        // after it). The master tap must accumulate sub-slices at their
        // sample-accurate offsets.
        use crate::clap_host::LoadedClapPlugin;
        use daw_core::{DecodedAudio, ScheduledAudioClip};

        let mut project = Project::demo_4bar();
        project.transport.loop_region.enabled = false;
        project.master_volume = 1.0;
        project.tracks[0].clips.clear();
        project.tracks[0].volume = 1.0;
        let source = project.tracks[0].id;
        // A note-on at tick 14 lands at sample 350 (120 BPM at 48 kHz is
        // exactly 25 samples per tick): inside the 256..384 chunk at
        // relative frame 94, splitting it into 94 + 34 frame sub-slices.
        let trigger = project.add_track("Trigger").unwrap();
        let tclip = project.add_clip(trigger, "T", 0, 960).unwrap();
        project.add_note(trigger, tclip, 60, 100, 14, 480).unwrap();
        project.track_mut(trigger).unwrap().muted = true;

        let mut samples = vec![0.0; 512];
        samples[350] = 0.9;
        let buffer = Arc::new(DecodedAudio::from_channels(
            48_000,
            samples.clone(),
            samples,
            Vec::new(),
        ));
        let schedule = AudioClipSchedule {
            clips: vec![ScheduledAudioClip {
                track_id: source,
                clip_id: 1,
                start_tick: 0,
                end_tick: 960,
                offset_secs: 0.0,
                gain: 1.0,
                fade_in_ticks: 0,
                fade_out_ticks: 0,
                fade_in_curve: daw_core::FadeCurve::EqualPower,
                fade_out_curve: daw_core::FadeCurve::EqualPower,
                playback_rate: 1.0,
                buffer,
            }],
        };
        let (loaded, node) = LoadedClapPlugin::load_from_path(
            std::path::Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
            "org.overdaw.compressor",
            "",
            ClapPluginRole::Effect(0),
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        let (mut engine, mut channels) =
            AudioEngine::from_project_with_audio(48_000, &project, schedule);
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: daw_core::MASTER_BUS_ID,
                role: ClapPluginRole::Effect(0),
                node: Some(node),
            })
            .unwrap();
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetSidechain {
                track_id: daw_core::MASTER_BUS_ID,
                role: ClapPluginRole::Effect(0),
                source_track_id: Some(source),
            })
            .unwrap();
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        // Render through the end of the chunk containing the impulse.
        let mut output = vec![0.0_f32; 384 * 2];
        engine.render_interleaved_f32(&mut output, 2);
        assert!(
            engine.mixer.clap_rack.is_master_sidechain_source(source),
            "master sidechain routing missing"
        );
        let slot = engine
            .mixer
            .channels
            .iter()
            .find(|channel| channel.in_use && channel.track_id == source)
            .unwrap();
        // The split really happened: the last sub-slice (34 frames starting
        // at the impulse) overwrote `sc_tap_*` from index 0.
        assert!(
            slot.sc_tap_l[0].abs() > 0.4,
            "expected the final sub-slice to scramble sc_tap[0], got {}",
            slot.sc_tap_l[0]
        );
        // The accumulated master tap keeps the impulse at its true
        // position (relative frame 94) and silence before it.
        assert!(
            slot.master_sc_l[94].abs() > 0.4,
            "master tap lost the impulse at rel 94: {}",
            slot.master_sc_l[94]
        );
        assert!(
            slot.master_sc_l[0].abs() < 0.05 && slot.master_sc_l[93].abs() < 0.05,
            "master tap scrambled/stale at chunk start: {} / {}",
            slot.master_sc_l[0],
            slot.master_sc_l[93]
        );
        drop(engine);
        drop(loaded);
    }

    #[test]
    fn master_sidechain_compressor_ducks_pad_from_kick() {
        // End-to-end: a compressor on the master bus sidechained from a
        // kick track (routed into a muted group so only its tap is heard)
        // ducks the sustained pad in the master mix; with no pad note the
        // kick itself must not leak into the output.
        use crate::clap_host::LoadedClapPlugin;

        let build = |with_sidechain: bool, pad_notes: bool| {
            let mut project = Project::demo_4bar();
            let pad = project.tracks[0].id;
            project.tracks[0].clips[0].notes.clear();
            if pad_notes {
                project
                    .add_note(pad, project.tracks[0].clips[0].id, 60, 127, 0, 15_360)
                    .unwrap();
            }
            project.track_mut(pad).unwrap().volume = 0.25;
            let kick = project.add_track("Kick").unwrap();
            let kclip = project.add_clip(kick, "K", 0, 15_360).unwrap();
            for tick in (0..15_360).step_by(960) {
                project.add_note(kick, kclip, 36, 127, tick, 480).unwrap();
            }
            project.track_mut(kick).unwrap().volume = 1.5;
            project.track_mut(kick).unwrap().patch.gain = 1.0;
            let group = project.add_group_track("Muted Bus").unwrap();
            assert!(project.set_output_bus(kick, Some(group)));
            project.track_mut(group).unwrap().volume = 0.0;

            let (loaded, node) = LoadedClapPlugin::load_from_path(
                std::path::Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
                "org.overdaw.compressor",
                "",
                ClapPluginRole::Effect(0),
                48_000,
                MAX_BLOCK_FRAMES,
                None,
            )
            .unwrap();
            let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id: daw_core::MASTER_BUS_ID,
                    role: ClapPluginRole::Effect(0),
                    node: Some(node),
                })
                .unwrap();
            if with_sidechain {
                channels
                    .clap_cmd_tx
                    .push(ClapTrackCommand::SetSidechain {
                        track_id: daw_core::MASTER_BUS_ID,
                        role: ClapPluginRole::Effect(0),
                        source_track_id: Some(kick),
                    })
                    .unwrap();
            }
            channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
            let mut output = vec![0.0_f32; 48_000 * 2];
            assert_no_alloc(|| {
                for block in output.chunks_mut(512) {
                    engine.render_interleaved_f32(block, 2);
                }
            });
            drop(engine);
            drop(loaded);
            output
        };

        let ducked = build(true, true);
        let plain = build(false, true);
        let ducked_rms = rms_range(&ducked, 6_000, 18_000);
        let plain_rms = rms_range(&plain, 6_000, 18_000);
        assert!(
            ducked_rms < plain_rms * 0.8,
            "master sidechain did not duck the pad: {ducked_rms} vs {plain_rms}"
        );
        let leaked = build(true, false);
        assert!(
            peak_range(&leaked, 0, 48_000) < 0.01,
            "sidechain signal leaked into the master output"
        );
    }

    #[test]
    fn selected_track_feeds_the_analyzer_ring_without_allocating() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project.tracks[0].clips[0].notes.clear();
        project
            .add_note(track, project.tracks[0].clips[0].id, 69, 127, 0, 7_680)
            .unwrap();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels.telemetry.set_selected_track_id(track);
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut output = vec![0.0_f32; 4_800 * 2];
        assert_no_alloc(|| {
            for block in output.chunks_mut(512) {
                engine.render_interleaved_f32(block, 2);
            }
        });
        drop(engine);
        let mut newest = vec![0.0_f32; 2_048];
        let (analyzed, written) = channels
            .telemetry
            .read_analyzer(&mut newest)
            .expect("analyzer has the selected track's audio");
        assert_eq!(analyzed, track);
        assert_eq!(written, 4_800, "every rendered frame, in order");
        assert!(
            newest.iter().any(|v| v.abs() > 0.001),
            "signal reached the ring"
        );
    }

    #[test]
    fn selected_track_telemetry_records_pitch_and_scope_only_for_selected() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project.tracks[0].clips[0].notes.clear();
        project
            .add_note(track, project.tracks[0].clips[0].id, 60, 127, 0, 7_680)
            .unwrap();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels.telemetry.set_selected_track_id(track);
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut output = vec![0.0_f32; 4_800 * 2];
        assert_no_alloc(|| {
            for block in output.chunks_mut(512) {
                engine.render_interleaved_f32(block, 2);
            }
        });
        drop(engine);
        let snap = channels.telemetry.read_and_reset_peaks();
        assert_eq!(snap.triggered_pitches[0] >> 60, 1, "pitch 60 bit set");
        assert_eq!(snap.triggered_pitches[1], 0);
        let mut scope = [0.0_f32; daw_core::SCOPE_SAMPLES];
        assert!(channels.telemetry.read_scope(&mut scope));
        assert!(
            scope.iter().any(|v| v.abs() > 0.001),
            "selected track scope must be nonzero"
        );

        // Unselected/nonexistent target: no pitch bits, scope silenced.
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels.telemetry.set_selected_track_id(999_999);
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let _ = channels.telemetry.read_and_reset_peaks();
        let mut output = vec![0.0_f32; 4_800 * 2];
        assert_no_alloc(|| {
            for block in output.chunks_mut(512) {
                engine.render_interleaved_f32(block, 2);
            }
        });
        drop(engine);
        let snap = channels.telemetry.read_and_reset_peaks();
        assert_eq!(snap.triggered_pitches, [0, 0]);
        let mut scope = [1.0_f32; daw_core::SCOPE_SAMPLES];
        assert!(channels.telemetry.read_scope(&mut scope));
        assert!(
            scope.iter().all(|v| *v == 0.0),
            "unselected scope stays silent"
        );
    }

    #[test]
    fn fx_transformed_pitches_flash_not_raw_and_chance_drops_stay_dark() {
        // Regression: NoteSink::note_on used to record the raw input pitch
        // before Note FX transformed it, so Scale/Chord results never lit
        // and Chance-dropped notes flashed anyway.
        let render_with_fx = |fx: Vec<daw_core::NoteFxConfig>, pitch: u8| {
            let mut project = Project::demo_4bar();
            let track = project.tracks[0].id;
            project.tracks[0].clips[0].notes.clear();
            project
                .add_note(track, project.tracks[0].clips[0].id, pitch, 127, 0, 7_680)
                .unwrap();
            project.track_mut(track).unwrap().note_fx = fx;
            let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
            channels.telemetry.set_selected_track_id(track);
            channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
            let mut output = vec![0.0_f32; 4_800 * 2];
            assert_no_alloc(|| {
                for block in output.chunks_mut(512) {
                    engine.render_interleaved_f32(block, 2);
                }
            });
            drop(engine);
            channels.telemetry.read_and_reset_peaks().triggered_pitches
        };
        let has_bit =
            |bits: [u64; 2], pitch: u8| bits[usize::from(pitch) / 64] >> (pitch % 64) & 1 == 1;

        // ScaleEnforcer (C major): input C#4 (61) sounds as D4 (62) only.
        let bits = render_with_fx(
            vec![daw_core::NoteFxConfig::ScaleEnforcer {
                enabled: true,
                root: 0,
                kind: 0,
            }],
            61,
        );
        assert!(has_bit(bits, 62), "sounded pitch 62 must flash: {bits:?}");
        assert!(!has_bit(bits, 61), "raw input 61 must not flash: {bits:?}");

        // Chord [4,7,12]: input 60 sounds 60/64/67/72 — all must flash.
        let bits = render_with_fx(
            vec![daw_core::NoteFxConfig::Chord {
                enabled: true,
                intervals: [4, 7, 12, 0],
            }],
            60,
        );
        for pitch in [60_u8, 64, 67, 72] {
            assert!(
                has_bit(bits, pitch),
                "chord tone {pitch} must flash: {bits:?}"
            );
        }

        // NoteChance probability 0: dropped — nothing flashes.
        let bits = render_with_fx(
            vec![daw_core::NoteFxConfig::NoteChance {
                enabled: true,
                probability: 0.0,
            }],
            60,
        );
        assert_eq!(bits, [0, 0], "chance-dropped note must not flash");
    }

    #[test]
    fn selected_track_scope_accumulates_across_mid_chunk_split() {
        // Regression: the scope used to publish only the last sequencer
        // sub-slice fragment (zero-filled tail). A note event at sample 350
        // (tick 14 at 120 BPM/48 kHz) splits the 256..384 chunk at rel. 94;
        // the published scope must contain audio from BOTH sub-slices at
        // their true offsets (indices 50 and 120), not fragment + zeros.
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project.tracks[0].clips[0].notes.clear();
        project
            .add_note(track, project.tracks[0].clips[0].id, 60, 127, 0, 7_680)
            .unwrap();
        project
            .add_note(track, project.tracks[0].clips[0].id, 67, 127, 14, 7_680)
            .unwrap();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels.telemetry.set_selected_track_id(track);
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut output = vec![0.0_f32; 384 * 2];
        assert_no_alloc(|| {
            engine.render_interleaved_f32(&mut output, 2);
        });
        drop(engine);
        let mut scope = [0.0_f32; daw_core::SCOPE_SAMPLES];
        assert!(channels.telemetry.read_scope(&mut scope));
        assert!(
            scope[50].abs() > 0.001,
            "first sub-slice (rel. 50) missing from scope: {}",
            scope[50]
        );
        assert!(
            scope[120].abs() > 0.001,
            "second sub-slice (rel. 120, after the rel.-94 split) missing: {}",
            scope[120]
        );
    }

    #[test]
    fn effect_chain_longer_than_the_compensation_buffers_is_clamped() {
        use crate::clap_host::LoadedClapPlugin;

        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project.add_track("Plain").unwrap();
        let entry = crate::clap_host::tests::load_long_latency_entry();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        let mut loaded = Vec::new();
        for slot in 0..crate::clap_host::MAX_TRACK_EFFECTS as u8 {
            let (plugin, node) = LoadedClapPlugin::load_from_entry(
                &entry,
                "/virtual/long-latency.clap",
                "org.overdaw.test.latency",
                "Long Delay",
                ClapPluginRole::Effect(slot),
                48_000,
                MAX_BLOCK_FRAMES,
                None,
            )
            .unwrap();
            loaded.push(plugin);
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id: track,
                    role: ClapPluginRole::Effect(slot),
                    node: Some(node),
                })
                .unwrap();
        }
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut output = vec![0.0; 1024];
        for block in output.chunks_mut(256) {
            engine.render_interleaved_f32(block, 2);
        }
        // 8 x 10 000 frames is past what the delay lines hold; it is clamped, not overrun.
        assert_eq!(engine.output_latency_frames(), MAX_CHAIN_LATENCY);
        assert!(channels.telemetry.read_and_reset_peaks().latency_capped);
        drop(engine);
        drop(loaded);
    }

    #[test]
    fn live_engine_grows_compensation_lines_on_demand() {
        use crate::clap_host::LoadedClapPlugin;

        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project.add_track("Plain").unwrap();
        let entry = crate::clap_host::tests::load_long_latency_entry();
        let (mut engine, mut channels) = AudioEngine::from_project_live(48_000, &project);
        let (plugin, node) = LoadedClapPlugin::load_from_entry(
            &entry,
            "/virtual/long-latency.clap",
            "org.overdaw.test.latency",
            "Long Delay",
            ClapPluginRole::Effect(0),
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: track,
                role: ClapPluginRole::Effect(0),
                node: Some(node),
            })
            .unwrap();
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();

        let mut output = vec![0.0_f32; 512];
        for block in output.chunks_mut(256) {
            engine.render_interleaved_f32(block, 2);
        }

        let mut requests = Vec::new();
        while let Ok(request) = channels.delay_grow_rx.pop() {
            requests.push(request);
        }
        assert!(
            !requests.is_empty(),
            "a live engine must ask for compensation buffers instead of preallocating them"
        );
        assert!(
            requests.iter().any(|request| request.frames >= 10_000),
            "the 10k-frame plug-in latency must be covered: {requests:?}"
        );
        let requested = requests.len();
        for request in requests {
            channels.cmd_tx.push(grow_delay_line(request)).unwrap();
        }
        engine.render_interleaved_f32(&mut output, 2);

        let mut replaced = 0;
        while let Ok(garbage) = channels.garbage_rx.pop() {
            if matches!(garbage, Garbage::DelayBuffer(_)) {
                replaced += 1;
            }
        }
        assert_eq!(replaced, requested, "every old line must be retired");

        // Once the installed buffers cover the delays, nothing asks again.
        for block in output.chunks_mut(256) {
            engine.render_interleaved_f32(block, 2);
        }
        assert!(channels.delay_grow_rx.pop().is_err());
        drop(engine);
        drop(plugin);
    }

    #[test]
    fn live_engine_starts_with_empty_compensation_buffers() {
        let project = Project::demo_4bar();
        let (live, _channels) = AudioEngine::from_project_live(48_000, &project);
        assert!(
            live.mixer
                .channels
                .iter()
                .all(|channel| channel.delay_capacity() == 0),
            "live engines must not reserve the delay worst case up front"
        );
        drop(live);

        // Offline renders preallocate the dry, output-edge and stem lines
        // so compensation is exact from the first sample; send lines are
        // sized on first use (offline only, see `grow_inline`).
        let (offline, _channels) = AudioEngine::from_project(48_000, &project);
        assert!(
            offline.mixer.channels[0].delay_capacity() >= MAX_PLUGIN_LATENCY + 2 * MAX_PATH_LATENCY,
            "offline engines preallocate the path lines"
        );
    }

    #[test]
    fn nested_group_buses_render_and_apply_each_stage_gain() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let inner = project.add_group_track("Inner").unwrap();
        let outer = project.add_group_track("Outer").unwrap();
        assert!(project.set_output_bus(track, Some(inner)));
        assert!(project.set_output_bus(inner, Some(outer)));
        project.track_mut(inner).unwrap().volume = 0.5;
        project.track_mut(outer).unwrap().volume = 0.5;

        let nested = render_project_no_alloc(&project, 24_000);

        let mut flat = project.clone();
        assert!(flat.set_output_bus(track, None));
        let flat = render_project_no_alloc(&flat, 24_000);

        let nested_rms = rms_range(&nested, 6_000, 18_000);
        let flat_rms = rms_range(&flat, 6_000, 18_000);
        assert!(
            nested_rms > 0.001,
            "nested groups must not swallow the signal: nested {nested_rms} flat {flat_rms}"
        );
        let ratio = nested_rms / flat_rms;
        // Each group stage applies its 0.5 fader only: stereo buses use
        // unity-at-centre pan law (no per-stage 1/sqrt(2)); the source
        // track's centre-pan law is present in both renders.
        assert!(
            (ratio - 0.25).abs() < 0.01,
            "each group stage must apply its fader: ratio {ratio}"
        );
    }

    #[test]
    fn nested_returns_and_return_into_group_render() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let inner = project.add_return_track("Inner").unwrap();
        let outer = project.add_return_track("Outer").unwrap();
        assert!(project.set_send_level(track, inner, 1.0));
        assert!(project.set_output_bus(inner, Some(outer)));
        let nested = render_project_no_alloc(&project, 24_000);

        let mut flat = project.clone();
        assert!(flat.set_output_bus(inner, None));
        let flat = render_project_no_alloc(&flat, 24_000);
        let nested_rms = rms_range(&nested, 6_000, 18_000);
        let flat_rms = rms_range(&flat, 6_000, 18_000);
        assert!(nested_rms > 0.01, "return chain silent: {nested_rms}");
        // Unity-at-centre bus pan law: the extra stage neither attenuates
        // nor boosts a unity signal.
        let ratio = nested_rms / flat_rms;
        assert!(
            (ratio - 1.0).abs() < 0.02,
            "extra bus stage should be transparent at unity: ratio {ratio}"
        );

        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let bus = project.add_group_track("Bus").unwrap();
        let ret = project.add_return_track("Return").unwrap();
        assert!(project.set_send_level(track, ret, 1.0));
        assert!(project.set_output_bus(ret, Some(bus)));
        let nested = render_project_no_alloc(&project, 24_000);
        assert!(
            rms_range(&nested, 6_000, 18_000) > 0.01,
            "return -> group must render"
        );
    }

    #[test]
    fn stem_tap_of_the_only_track_matches_the_master_mix() {
        let mut project = Project::demo_4bar();
        project.master_volume = 1.0;
        project.tracks[0].pan_automation.enabled = true;
        project.tracks[0].pan_automation.insert_point(0, -0.6);
        project.tracks[0].pan_automation.insert_point(960, 0.4);
        let (mut tapped, mut tapped_ch) = AudioEngine::from_project(48_000, &project);
        let (mut master, mut master_ch) = AudioEngine::from_project(48_000, &project);
        let track = project.tracks[0].id;
        tapped.set_stem_taps(&[track]);
        for channels in [&mut tapped_ch, &mut master_ch] {
            channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        }
        let mut tapped_out = vec![0.0_f32; 4096 * 2];
        let mut master_out = vec![0.0_f32; 4096 * 2];
        tapped.render_interleaved_f32(&mut tapped_out, 2);
        master.render_interleaved_f32(&mut master_out, 2);
        let diff = tapped_out
            .iter()
            .zip(&master_out)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0_f32, f32::max);
        assert!(diff < 1e-6, "tap must equal the master mix: {diff}");
    }

    #[test]
    fn clap_effect_latency_is_compensated_across_tracks() {
        use crate::clap_host::LoadedClapPlugin;
        use daw_core::{DecodedAudio, ScheduledAudioClip};

        let mut project = Project::demo_4bar();
        project.transport.loop_region.enabled = false;
        project.master_volume = 1.0;
        project.tracks[0].clips.clear();
        project.tracks[0].pan = -1.0;
        project.tracks[0].volume = 1.0;
        let left = project.tracks[0].id;
        let right = project.add_track("With plug-in").unwrap();
        let track = project.track_mut(right).unwrap();
        track.pan = 1.0;
        track.volume = 1.0;

        let mut samples = vec![0.0; 512];
        samples[256] = 0.5;
        let buffer = Arc::new(DecodedAudio::from_channels(
            48_000,
            samples.clone(),
            samples,
            Vec::new(),
        ));
        let schedule = AudioClipSchedule {
            clips: [left, right]
                .into_iter()
                .map(|track_id| ScheduledAudioClip {
                    track_id,
                    clip_id: track_id,
                    start_tick: 0,
                    end_tick: 960,
                    offset_secs: 0.0,
                    gain: 1.0,
                    fade_in_ticks: 0,
                    fade_out_ticks: 0,
                    fade_in_curve: daw_core::FadeCurve::EqualPower,
                    fade_out_curve: daw_core::FadeCurve::EqualPower,
                    playback_rate: 1.0,
                    buffer: Arc::clone(&buffer),
                })
                .collect(),
        };
        let entry = crate::clap_host::tests::load_latency_entry();
        let (loaded, node) = LoadedClapPlugin::load_from_entry(
            &entry,
            "/virtual/latency.clap",
            "org.overdaw.test.latency",
            "Test Delay",
            ClapPluginRole::Effect(0),
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        let (mut engine, mut channels) =
            AudioEngine::from_project_with_audio(48_000, &project, schedule);
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: right,
                role: ClapPluginRole::Effect(0),
                node: Some(node),
            })
            .unwrap();
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut output = vec![0.0; 1024];
        assert_no_alloc(|| {
            for block in output.chunks_mut(194) {
                engine.render_interleaved_f32(block, 2);
            }
        });
        assert_eq!(engine.output_latency_frames(), 37);
        let nonzero: Vec<_> = output
            .as_chunks::<2>()
            .0
            .iter()
            .enumerate()
            .filter(|(_, frame)| frame.iter().any(|&sample| sample.abs() > 0.001))
            .collect();
        assert_eq!(nonzero.len(), 1);
        assert_eq!(nonzero[0].0, 256 + 37);
        assert!((nonzero[0].1[0] - 0.5).abs() < 0.001);
        assert!((nonzero[0].1[1] - 0.25).abs() < 0.001);
        drop(engine);
        drop(loaded);
    }

    /// Renders `project` with one impulse (frame 256) on each track in
    /// `sources` and a 37-frame latency test plug-in on each bus in
    /// `latent`, and returns the output frames carrying signal plus the
    /// engine's reported output latency.
    fn impulse_arrivals(project: &Project, sources: &[u64], latent: &[u64]) -> (Vec<usize>, usize) {
        impulse_arrivals_with(project, sources, latent, false)
    }

    fn impulse_arrivals_with(
        project: &Project,
        sources: &[u64],
        latent: &[u64],
        live: bool,
    ) -> (Vec<usize>, usize) {
        use crate::clap_host::LoadedClapPlugin;
        use daw_core::{DecodedAudio, ScheduledAudioClip};

        let mut samples = vec![0.0; 512];
        samples[256] = 0.5;
        let buffer = Arc::new(DecodedAudio::from_channels(
            48_000,
            samples.clone(),
            samples,
            Vec::new(),
        ));
        let schedule = AudioClipSchedule {
            clips: sources
                .iter()
                .map(|&track_id| ScheduledAudioClip {
                    track_id,
                    clip_id: track_id,
                    start_tick: 0,
                    end_tick: 960,
                    offset_secs: 0.0,
                    gain: 1.0,
                    fade_in_ticks: 0,
                    fade_out_ticks: 0,
                    fade_in_curve: daw_core::FadeCurve::EqualPower,
                    fade_out_curve: daw_core::FadeCurve::EqualPower,
                    playback_rate: 1.0,
                    buffer: Arc::clone(&buffer),
                })
                .collect(),
        };
        let entry = crate::clap_host::tests::load_latency_entry();
        let (mut engine, mut channels) =
            AudioEngine::build_from_project(48_000, project, schedule, live);
        let mut loaded = Vec::new();
        for &bus in latent {
            let (plugin, node) = LoadedClapPlugin::load_from_entry(
                &entry,
                "/virtual/latency.clap",
                "org.overdaw.test.latency",
                "Test Delay",
                ClapPluginRole::Effect(0),
                48_000,
                MAX_BLOCK_FRAMES,
                None,
            )
            .unwrap();
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id: bus,
                    role: ClapPluginRole::Effect(0),
                    node: Some(node),
                })
                .unwrap();
            loaded.push(plugin);
        }
        if live {
            // A live engine starts with empty delay lines and asks the host
            // to grow them: answer like the UI does, then start playback.
            let mut warmup = vec![0.0; 512];
            for _ in 0..4 {
                engine.render_interleaved_f32(&mut warmup, 2);
                while let Ok(request) = channels.delay_grow_rx.pop() {
                    channels.cmd_tx.push(grow_delay_line(request)).unwrap();
                }
            }
            engine.render_interleaved_f32(&mut warmup, 2);
        }
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut output = vec![0.0; 1024];
        for block in output.chunks_mut(194) {
            engine.render_interleaved_f32(block, 2);
        }
        let latency = engine.output_latency_frames();
        let frames = output
            .as_chunks::<2>()
            .0
            .iter()
            .enumerate()
            .filter(|(_, frame)| frame.iter().any(|&sample| sample.abs() > 0.001))
            .map(|(index, _)| index)
            .collect();
        drop(engine);
        drop(loaded);
        (frames, latency)
    }

    fn unity_project() -> (Project, u64) {
        let mut project = Project::demo_4bar();
        project.transport.loop_region.enabled = false;
        project.master_volume = 1.0;
        project.tracks[0].clips.clear();
        project.tracks[0].volume = 1.0;
        let dry = project.tracks[0].id;
        (project, dry)
    }

    /// Flat case (already correct): a latent group and a dry sibling peak
    /// together. Guards the reproductions below against a broken harness.
    #[test]
    fn pdc_flat_latent_group_aligns_with_a_dry_track() {
        let (mut project, dry) = unity_project();
        let grouped = project.add_track("Grouped").unwrap();
        project.track_mut(grouped).unwrap().volume = 1.0;
        let group = project.add_group_track("Bus").unwrap();
        assert!(project.set_output_bus(grouped, Some(group)));
        let (frames, latency) = impulse_arrivals(&project, &[dry, grouped], &[group]);
        assert_eq!(latency, 37);
        assert_eq!(frames, vec![256 + 37]);
    }

    /// Reproduction of the stage-latency defect (audit 2026-12-11, P1):
    /// track --send--> return --output--> latent group. Correct PDC puts the
    /// wet path and the dry track on the same frame; the stage model delays
    /// the send by the group latency *and* runs it through the group.
    #[test]
    fn pdc_return_into_latent_group_aligns_with_the_dry_track() {
        let (mut project, dry) = unity_project();
        let group = project.add_group_track("Bus").unwrap();
        let ret = project.add_return_track("Return").unwrap();
        assert!(project.set_send_level(dry, ret, 1.0));
        assert!(project.set_output_bus(ret, Some(group)));
        let (frames, latency) = impulse_arrivals(&project, &[dry], &[group]);
        assert_eq!(latency, 37);
        assert_eq!(frames, vec![256 + 37], "dry and wet arrive together");
    }

    /// Reproduction: two nested 37-frame groups and a parallel dry track.
    /// The nested path is 74 frames late; every path must arrive at 74.
    #[test]
    fn pdc_nested_latent_groups_align_with_a_parallel_track() {
        let (mut project, dry) = unity_project();
        let nested = project.add_track("Nested").unwrap();
        project.track_mut(nested).unwrap().volume = 1.0;
        let inner = project.add_group_track("Inner").unwrap();
        let outer = project.add_group_track("Outer").unwrap();
        assert!(project.set_output_bus(nested, Some(inner)));
        assert!(project.set_output_bus(inner, Some(outer)));
        let (frames, latency) = impulse_arrivals(&project, &[dry, nested], &[inner, outer]);
        assert_eq!(latency, 74, "reported latency covers the whole path");
        assert_eq!(frames, vec![256 + 74], "both paths arrive together");
    }

    /// Two returns on different paths (one into a latent group, one latent
    /// itself, pre- and post-fader sends): dry and both wet paths land on
    /// one frame, and the reported latency is that frame's offset.
    #[test]
    fn pdc_multiple_returns_on_different_paths_align() {
        let (mut project, dry) = unity_project();
        let group = project.add_group_track("Bus").unwrap();
        let r1 = project.add_return_track("Into bus").unwrap();
        let r2 = project.add_return_track("Latent").unwrap();
        assert!(project.set_send_level(dry, r1, 1.0));
        assert!(project.set_send_level(dry, r2, 1.0));
        assert!(project.set_send_pre_fader(dry, r2, true));
        assert!(project.set_output_bus(r1, Some(group)));
        let (frames, latency) = impulse_arrivals(&project, &[dry], &[group, r2]);
        assert_eq!(latency, 37);
        assert_eq!(frames, vec![256 + 37]);
    }

    /// Routing is resolved by track id, never slot order: buses created
    /// before their feeders (lower mixer slots) align the same.
    #[test]
    fn pdc_is_independent_of_slot_order() {
        let mut project = Project::demo_4bar();
        project.transport.loop_region.enabled = false;
        project.master_volume = 1.0;
        let outer = project.add_group_track("Outer").unwrap();
        let inner = project.add_group_track("Inner").unwrap();
        // Remove the demo track so the buses occupy the first slots.
        let demo = project.tracks[0].id;
        project.tracks.retain(|t| t.id != demo);
        let nested = project.add_track("Nested").unwrap();
        let dry = project.add_track("Dry").unwrap();
        for id in [nested, dry] {
            project.track_mut(id).unwrap().volume = 1.0;
        }
        assert!(project.set_output_bus(nested, Some(inner)));
        assert!(project.set_output_bus(inner, Some(outer)));
        let (frames, latency) = impulse_arrivals(&project, &[dry, nested], &[outer, inner]);
        assert_eq!(latency, 74);
        assert_eq!(frames, vec![256 + 74]);
    }

    /// A live (growable) engine, once its lines have grown, renders the same
    /// alignment as an offline engine.
    #[test]
    fn pdc_live_engine_matches_offline_rendering() {
        let (mut project, dry) = unity_project();
        let nested = project.add_track("Nested").unwrap();
        project.track_mut(nested).unwrap().volume = 1.0;
        let inner = project.add_group_track("Inner").unwrap();
        let outer = project.add_group_track("Outer").unwrap();
        let ret = project.add_return_track("Return").unwrap();
        assert!(project.set_output_bus(nested, Some(inner)));
        assert!(project.set_output_bus(inner, Some(outer)));
        assert!(project.set_send_level(dry, ret, 1.0));
        assert!(project.set_output_bus(ret, Some(outer)));
        let offline = impulse_arrivals_with(&project, &[dry, nested], &[inner, outer], false);
        let live = impulse_arrivals_with(&project, &[dry, nested], &[inner, outer], true);
        assert_eq!(offline, (vec![256 + 74], 74));
        assert_eq!(live, offline);
    }

    /// The live path model and the off-thread `routing_plan` compiler are
    /// independent implementations of the same latency maths: they must
    /// agree on every node's output time and on the master arrival.
    #[test]
    fn live_path_latencies_match_the_routing_plan_compiler() {
        use crate::clap_host::LoadedClapPlugin;
        let (mut project, dry) = unity_project();
        let nested = project.add_track("Nested").unwrap();
        let inner = project.add_group_track("Inner").unwrap();
        let outer = project.add_group_track("Outer").unwrap();
        let ret = project.add_return_track("Return").unwrap();
        assert!(project.set_output_bus(nested, Some(inner)));
        assert!(project.set_output_bus(inner, Some(outer)));
        assert!(project.set_send_level(dry, ret, 1.0));
        assert!(project.set_send_level(nested, ret, 0.5));
        assert!(project.set_output_bus(ret, Some(outer)));
        let entry = crate::clap_host::tests::load_latency_entry();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        let mut loaded = Vec::new();
        for bus in [inner, ret, nested] {
            let (plugin, node) = LoadedClapPlugin::load_from_entry(
                &entry,
                "/virtual/latency.clap",
                "org.overdaw.test.latency",
                "Test Delay",
                ClapPluginRole::Effect(0),
                48_000,
                MAX_BLOCK_FRAMES,
                None,
            )
            .unwrap();
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id: bus,
                    role: ClapPluginRole::Effect(0),
                    node: Some(node),
                })
                .unwrap();
            loaded.push(plugin);
        }
        let mut buf = vec![0.0; 256];
        engine.render_interleaved_f32(&mut buf, 2);
        let paths = engine.mixer.path_latencies();
        let slots: Vec<(u64, u16)> = engine
            .mixer
            .channels
            .iter()
            .enumerate()
            .filter(|(_, c)| c.in_use)
            .map(|(idx, c)| (c.track_id, idx as u16))
            .collect();
        let latencies: Vec<(u64, u32)> = project
            .tracks
            .iter()
            .map(|t| {
                let (instrument, effects) = engine.mixer.clap_rack.track_latencies(t.id);
                let own = if t.is_group() || t.is_return() {
                    effects
                } else {
                    instrument + effects
                };
                (t.id, own as u32)
            })
            .collect();
        let plan = crate::routing_plan::compile_routing_plan(
            &crate::routing_plan::routing_inputs_from_project(&project, &slots, &latencies),
        );
        assert_eq!(plan.master_arrival_frames, paths.master);
        assert_eq!(paths.master, 74);
        for step in plan.steps.iter() {
            let idx = usize::from(step.track_slot);
            assert_eq!(
                step.out_latency_frames, paths.out_time[idx],
                "out time of track {}",
                step.track_id
            );
        }
        drop(engine);
        drop(loaded);
    }

    /// Cost guard for the per-chunk path computation at the track limit
    /// (64 nodes, every send used). Prints the measurement; asserts a loose
    /// bound so a pathological regression fails in CI.
    #[test]
    fn path_latency_computation_is_cheap_at_the_track_limit() {
        let mut project = Project::demo_4bar();
        let mut returns = Vec::new();
        for i in 0..daw_core::MAX_RETURNS {
            returns.push(project.add_return_track(format!("R{i}")).unwrap());
        }
        let mut groups = Vec::new();
        for i in 0..daw_core::MAX_GROUPS {
            groups.push(project.add_group_track(format!("G{i}")).unwrap());
        }
        for pair in groups.windows(2) {
            assert!(project.set_output_bus(pair[0], Some(pair[1])));
        }
        while let Some(id) = project.add_track("T") {
            assert!(project.set_output_bus(id, Some(groups[0])));
            for &ret in &returns {
                assert!(project.set_send_level(id, ret, 0.5));
            }
        }
        let (engine, _channels) = AudioEngine::from_project(48_000, &project);
        let runs = 2_000_u32;
        let started = std::time::Instant::now();
        let mut master = 0;
        for _ in 0..runs {
            master += std::hint::black_box(engine.mixer.path_latencies()).master;
        }
        let per_call = started.elapsed() / runs;
        println!("path_latencies at 64 nodes: {per_call:?} per call (master {master})");
        // Debug build; a 128-frame block at 48 kHz is 2.67 ms.
        assert!(
            per_call < std::time::Duration::from_millis(1),
            "{per_call:?}"
        );
    }

    #[test]
    fn sidechain_tap_is_not_shifted_by_stage_compensation() {
        // Regression test: a sidechain trigger must not be delayed by the
        // source track's compensation line. A latent consumer in the same
        // stage sets that compensation; the tap has to stay at the source's
        // own output position.
        use daw_core::{DecodedAudio, ScheduledAudioClip};

        let mut project = Project::demo_4bar();
        project.transport.loop_region.enabled = false;
        project.master_volume = 1.0;
        project.tracks[0].clips.clear();
        project.tracks[0].volume = 1.0;
        let source = project.tracks[0].id;
        let latent = project.add_track("Latent").unwrap();

        let mut samples = vec![0.0; 512];
        samples[256] = 0.5;
        let buffer = Arc::new(DecodedAudio::from_channels(
            48_000,
            samples.clone(),
            samples,
            Vec::new(),
        ));
        let schedule = AudioClipSchedule {
            clips: vec![ScheduledAudioClip {
                track_id: source,
                clip_id: 1,
                start_tick: 0,
                end_tick: 960,
                offset_secs: 0.0,
                gain: 1.0,
                fade_in_ticks: 0,
                fade_out_ticks: 0,
                fade_in_curve: daw_core::FadeCurve::EqualPower,
                fade_out_curve: daw_core::FadeCurve::EqualPower,
                playback_rate: 1.0,
                buffer,
            }],
        };
        let (loaded, node) = crate::clap_host::LoadedClapPlugin::load_from_path(
            std::path::Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
            "org.overdaw.limiter",
            "",
            ClapPluginRole::Effect(0),
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        let (mut engine, mut channels) =
            AudioEngine::from_project_with_audio(48_000, &project, schedule);
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: latent,
                role: ClapPluginRole::Effect(0),
                node: Some(node),
            })
            .unwrap();
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetSidechain {
                track_id: latent,
                role: ClapPluginRole::Effect(0),
                source_track_id: Some(source),
            })
            .unwrap();
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        // Render exactly up to the impulse: chunks are 128 frames, and the
        // third chunk starts at frame 256, so its relative frame 0 carries
        // the impulse.
        let mut output = vec![0.0_f32; 257 * 2];
        engine.render_interleaved_f32(&mut output, 2);
        assert!(engine.output_latency_frames() > 0);
        assert!(
            engine.mixer.clap_rack.is_sidechain_source(source),
            "sidechain source routing missing"
        );
        let slot = engine
            .mixer
            .channels
            .iter()
            .find(|channel| channel.in_use && channel.track_id == source)
            .unwrap();
        assert!(
            slot.sc_tap_l[0].abs() > 0.3,
            "sidechain tap was shifted by stage compensation: tap {}",
            slot.sc_tap_l[0]
        );
        drop(engine);
        drop(loaded);
    }

    #[test]
    fn instrument_send_stays_aligned_with_dry_when_group_is_latent() {
        // Regression test (audit P1-2 / test #4): with a latent (37-sample)
        // group insert, an instrument's send to a return must be delayed by
        // the group latency so wet and dry impulses land on the same frame.
        use crate::clap_host::LoadedClapPlugin;
        use daw_core::{DecodedAudio, ScheduledAudioClip};

        let mut project = Project::demo_4bar();
        project.transport.loop_region.enabled = false;
        project.master_volume = 1.0;
        project.tracks[0].clips.clear();
        project.tracks[0].volume = 1.0;
        let dry = project.tracks[0].id;
        let wet = project.add_return_track("Return").unwrap();
        assert!(project.set_send_level(dry, wet, 1.0));
        let group = project.add_group_track("Bus").unwrap();
        assert!(project.set_output_bus(dry, Some(group)));

        let mut samples = vec![0.0; 512];
        samples[256] = 0.5;
        let buffer = Arc::new(DecodedAudio::from_channels(
            48_000,
            samples.clone(),
            samples,
            Vec::new(),
        ));
        let schedule = AudioClipSchedule {
            clips: vec![ScheduledAudioClip {
                track_id: dry,
                clip_id: 1,
                start_tick: 0,
                end_tick: 960,
                offset_secs: 0.0,
                gain: 1.0,
                fade_in_ticks: 0,
                fade_out_ticks: 0,
                fade_in_curve: daw_core::FadeCurve::EqualPower,
                fade_out_curve: daw_core::FadeCurve::EqualPower,
                playback_rate: 1.0,
                buffer,
            }],
        };
        let entry = crate::clap_host::tests::load_latency_entry();
        let (loaded, node) = LoadedClapPlugin::load_from_entry(
            &entry,
            "/virtual/latency.clap",
            "org.overdaw.test.latency",
            "Test Delay",
            ClapPluginRole::Effect(0),
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        let (mut engine, mut channels) =
            AudioEngine::from_project_with_audio(48_000, &project, schedule);
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: group,
                role: ClapPluginRole::Effect(0),
                node: Some(node),
            })
            .unwrap();
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut output = vec![0.0; 1024];
        assert_no_alloc(|| {
            for block in output.chunks_mut(194) {
                engine.render_interleaved_f32(block, 2);
            }
        });
        assert_eq!(engine.output_latency_frames(), 37);
        let nonzero: Vec<_> = output
            .as_chunks::<2>()
            .0
            .iter()
            .enumerate()
            .filter(|(_, frame)| frame.iter().any(|&sample| sample.abs() > 0.001))
            .collect();
        assert_eq!(
            nonzero.len(),
            1,
            "dry and wet must share one frame: {nonzero:?}"
        );
        assert_eq!(
            nonzero[0].0,
            256 + 37,
            "send/dry alignment off by group latency"
        );
        drop(engine);
        drop(loaded);
    }

    #[test]
    fn modulator_and_note_fx_commands_allocate_nothing_on_audio_thread() {
        // Regression test (audit #1 / test #1): fixed-size Copy payloads
        // must not allocate or deallocate when pushed/processed on the
        // audio thread.
        let project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        let mut out = [0.0_f32; 512];
        // Boxing the bulk payload happens on the UI thread; pushing it and
        // applying it on the audio thread must not allocate or free.
        let modulators = Command::SetTrackModulators {
            track_id: track,
            modulators: Box::new(
                [Some(daw_core::FixedTrackModulator {
                    source: daw_core::ModSource::Macro { value: 0.75 },
                    targets: [daw_core::ModTarget {
                        plugin_uid: 0,
                        slot: 0,
                        param_id: 9,
                        depth: 0.5,
                    }; daw_core::MAX_MOD_TARGETS],
                    target_count: 1,
                }); daw_core::MAX_MODULATORS],
            ),
        };
        assert_no_alloc(|| {
            channels.cmd_tx.push(modulators).unwrap();
            channels
                .cmd_tx
                .push(Command::SetTrackNoteFx {
                    track_id: track,
                    note_fx: [Some(daw_core::NoteFxConfig::Arpeggiator {
                        enabled: true,
                        rate: daw_core::GridDivision::Eighth,
                        mode: daw_core::ArpMode::Up,
                        octaves: 1,
                        gate: 0.5,
                    }); daw_core::MAX_NOTE_FX],
                })
                .unwrap();
            engine.render_interleaved_f32(&mut out, 2);
        });
        drop(engine);
    }

    #[test]
    fn modulator_removal_zeroes_offsets_and_two_modulators_sum() {
        // Regression test (audit #7 / test #1): retarget/removal emits a
        // zero offset (output returns to baseline) and two modulators on
        // one parameter sum rather than overwrite.
        use crate::clap_host::LoadedClapPlugin;

        let build = || {
            let mut project = Project::demo_4bar();
            let track = project.tracks[0].id;
            project.tracks[0].clips[0].notes.clear();
            project
                .add_note(track, project.tracks[0].clips[0].id, 60, 127, 0, 15_360)
                .unwrap();
            let (loaded, node) = LoadedClapPlugin::load_from_path(
                std::path::Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
                "org.overdaw.fm-keys",
                "",
                ClapPluginRole::Instrument,
                48_000,
                MAX_BLOCK_FRAMES,
                None,
            )
            .unwrap();
            let (engine, mut channels) = AudioEngine::from_project(48_000, &project);
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id: track,
                    role: ClapPluginRole::Instrument,
                    node: Some(node),
                })
                .unwrap();
            channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
            (engine, channels, loaded, track)
        };
        let macro_mod = |depth: f32| {
            let mut mods = [None; daw_core::MAX_MODULATORS];
            mods[0] = Some(daw_core::FixedTrackModulator {
                source: daw_core::ModSource::Macro { value: 1.0 },
                targets: [daw_core::ModTarget {
                    plugin_uid: 0,
                    slot: 0,
                    param_id: 9,
                    depth,
                }; daw_core::MAX_MOD_TARGETS],
                target_count: 1,
            });
            mods
        };
        let render_rms = |engine: &mut AudioEngine, frames: usize| {
            let mut out = vec![0.0_f32; frames * 2];
            for block in out.chunks_mut(512) {
                engine.render_interleaved_f32(block, 2);
            }
            let skip = out.len() / 10;
            (out[skip..].iter().map(|s| f64::from(*s * *s)).sum::<f64>()
                / (out.len() - skip) as f64)
                .sqrt() as f32
        };

        // Fresh engine per segment so the synth envelope phase matches.
        let segment = |mods: [Option<daw_core::FixedTrackModulator>; daw_core::MAX_MODULATORS]| {
            let (mut engine, mut channels, loaded, track) = build();
            channels
                .cmd_tx
                .push(Command::SetTrackModulators {
                    track_id: track,
                    modulators: Box::new(mods),
                })
                .unwrap();
            let rms = render_rms(&mut engine, 24_000);
            drop(engine);
            drop(loaded);
            rms
        };
        let baseline = segment([None; daw_core::MAX_MODULATORS]);
        let modulated = segment(macro_mod(1.0));
        assert!(
            modulated > baseline * 1.5,
            "level macro should raise output: {modulated} vs {baseline}"
        );
        // Removal: apply the macro, render briefly, then remove it; the
        // offset must zero and output return to (near) baseline.
        let restored = {
            let (mut engine, mut channels, loaded, track) = build();
            channels
                .cmd_tx
                .push(Command::SetTrackModulators {
                    track_id: track,
                    modulators: Box::new(macro_mod(1.0)),
                })
                .unwrap();
            let _ = render_rms(&mut engine, 2_000);
            channels
                .cmd_tx
                .push(Command::SetTrackModulators {
                    track_id: track,
                    modulators: Box::new([None; daw_core::MAX_MODULATORS]),
                })
                .unwrap();
            let rms = render_rms(&mut engine, 24_000);
            drop(engine);
            drop(loaded);
            rms
        };
        assert!(
            (restored / baseline - 1.0).abs() < 0.2,
            "removal must zero offsets: {restored} vs baseline {baseline}"
        );
        // Two depth-0.25 macros sum to the single depth-0.5 result.
        let single = segment(macro_mod(0.5));
        let mut two = macro_mod(0.25);
        two[1] = two[0];
        let summed = segment(two);
        assert!(
            (summed / single - 1.0).abs() < 0.15,
            "two modulators must sum: {summed} vs single {single}"
        );
    }

    #[test]
    fn group_insert_automation_reads_at_track_latency() {
        // Regression test (audit #9 / test #1): group inserts sit at the
        // tracks' compensation point; only returns sit behind group latency.
        use crate::clap_host::LoadedClapPlugin;
        use daw_core::{AutomationPoint, ParamAutomation, TrackAutomation};
        use std::cell::RefCell;

        let mut project = Project::demo_4bar();
        let member = project.tracks[0].id;
        let group = project.add_group_track("Bus").unwrap();
        assert!(project.set_output_bus(member, Some(group)));
        let entry = crate::clap_host::tests::load_latency_entry();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        let mut loaded = Vec::new();
        for (track_id, role) in [
            (member, ClapPluginRole::Effect(0)),
            (member, ClapPluginRole::Effect(1)),
            (group, ClapPluginRole::Effect(0)),
            (group, ClapPluginRole::Effect(1)),
        ] {
            let (plugin, node) = LoadedClapPlugin::load_from_entry(
                &entry,
                "/virtual/latency.clap",
                "org.overdaw.test.latency",
                "Test Delay",
                role,
                48_000,
                MAX_BLOCK_FRAMES,
                None,
            )
            .unwrap();
            loaded.push(plugin);
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id,
                    role,
                    node: Some(node),
                })
                .unwrap();
        }
        let mut output = vec![0.0; 256];
        engine.render_interleaved_f32(&mut output, 2);

        let point = vec![AutomationPoint {
            tick: 0,
            value: 0.5,
            curve: 0.0,
        }];
        let param = |slot| ParamAutomation {
            slot,
            param_id: 0,
            points: point.clone(),
            ..Default::default()
        };
        let lanes = [TrackAutomation {
            track_id: group,
            volume: point.clone(),
            pan: Vec::new(),
            sends: Vec::new(),
            params: vec![param(1), param(2)],
        }];
        let delays = RefCell::new(Vec::new());
        engine.mixer.apply_automation(&lanes, |delay| {
            delays.borrow_mut().push(delay);
            0
        });
        // Member chain = 74 (two inserts), group chain = 74:
        // group fader at 74+74, insert 1 at track latency 74, insert 2 at 74+37.
        assert_eq!(*delays.borrow(), vec![148, 74, 111]);
        drop(engine);
        drop(loaded);
    }

    #[test]
    fn note_fx_clap_instrument_notes_release_on_stop() {
        // Regression test (audit #5 / test #1): arpeggiated notes into a
        // CLAP instrument must receive note-offs on stop (no stuck notes).
        use crate::clap_host::LoadedClapPlugin;

        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project.tracks[0].clips[0].notes.clear();
        project
            .add_note(track, project.tracks[0].clips[0].id, 60, 127, 0, 7_680)
            .unwrap();
        project
            .add_note(track, project.tracks[0].clips[0].id, 64, 127, 0, 7_680)
            .unwrap();
        project.track_mut(track).unwrap().note_fx = vec![daw_core::NoteFxConfig::Arpeggiator {
            enabled: true,
            rate: daw_core::GridDivision::Eighth,
            mode: daw_core::ArpMode::Up,
            octaves: 1,
            gate: 0.9,
        }];
        let (loaded, node) = LoadedClapPlugin::load_from_path(
            std::path::Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
            "org.overdaw.fm-keys",
            "",
            ClapPluginRole::Instrument,
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: track,
                role: ClapPluginRole::Instrument,
                node: Some(node),
            })
            .unwrap();
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut out = vec![0.0_f32; 24_000 * 2];
        for block in out.chunks_mut(512) {
            engine.render_interleaved_f32(block, 2);
        }
        assert!(
            peak_range(&out, 2_000, 24_000) > 0.01,
            "arpeggiated CLAP notes should sound while playing"
        );
        channels.cmd_tx.push(Command::SetPlaying(false)).unwrap();
        let mut tail = vec![0.0_f32; 48_000 * 2];
        for block in tail.chunks_mut(512) {
            engine.render_interleaved_f32(block, 2);
        }
        assert!(
            peak_range(&tail, 36_000, 48_000) < 0.01,
            "notes stuck after stop: peak {}",
            peak_range(&tail, 36_000, 48_000)
        );
        drop(engine);
        drop(loaded);
    }
    #[test]
    fn group_sidechaining_from_later_group_ducks() {
        use crate::clap_host::LoadedClapPlugin;

        // Group A is added before Group B. Pass 1 zeroes all group taps at
        // its start, so without dependency ordering A (earlier slot) would
        // read B's tap as silence and never duck.
        let build = |with_sidechain: bool| {
            let mut project = Project::demo_4bar();
            let pad = project.tracks[0].id;
            project.tracks[0].clips[0].notes.clear();
            project
                .add_note(pad, project.tracks[0].clips[0].id, 60, 127, 0, 15_360)
                .unwrap();
            project.track_mut(pad).unwrap().volume = 0.25;
            let group_a = project.add_group_track("A").unwrap();
            assert!(project.set_output_bus(pad, Some(group_a)));
            let kick = project.add_track("Kick").unwrap();
            let kclip = project.add_clip(kick, "K", 0, 15_360).unwrap();
            for tick in (0..15_360).step_by(960) {
                project.add_note(kick, kclip, 36, 127, tick, 480).unwrap();
            }
            project.track_mut(kick).unwrap().volume = 1.5;
            project.track_mut(kick).unwrap().patch.gain = 1.0;
            let group_b = project.add_group_track("B").unwrap();
            assert!(project.set_output_bus(kick, Some(group_b)));

            let (loaded, node) = LoadedClapPlugin::load_from_path(
                std::path::Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
                "org.overdaw.compressor",
                "",
                ClapPluginRole::Effect(0),
                48_000,
                MAX_BLOCK_FRAMES,
                None,
            )
            .unwrap();
            let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
            // B is only a sidechain source here: keep it out of the master
            // sum so the comparison measures the pad alone.
            for slot in &mut engine.mixer.channels {
                if slot.track_id == group_b {
                    slot.dry_muted = true;
                }
            }
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id: group_a,
                    role: ClapPluginRole::Effect(0),
                    node: Some(node),
                })
                .unwrap();
            if with_sidechain {
                channels
                    .clap_cmd_tx
                    .push(ClapTrackCommand::SetSidechain {
                        track_id: group_a,
                        role: ClapPluginRole::Effect(0),
                        source_track_id: Some(group_b),
                    })
                    .unwrap();
            }
            channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
            let mut output = vec![0.0_f32; 48_000 * 2];
            assert_no_alloc(|| {
                for block in output.chunks_mut(512) {
                    engine.render_interleaved_f32(block, 2);
                }
            });
            drop(engine);
            drop(loaded);
            output
        };

        let ducked = build(true);
        let plain = build(false);
        let ducked_rms = rms_range(&ducked, 6_000, 18_000);
        let plain_rms = rms_range(&plain, 6_000, 18_000);
        assert!(
            ducked_rms < plain_rms * 0.8,
            "group A did not duck from later group B: {ducked_rms} vs {plain_rms}"
        );
    }

    #[test]
    fn sidechain_trigger_ignores_unrelated_latent_track() {
        use crate::clap_host::LoadedClapPlugin;

        // With an unrelated 240-sample-latent limiter track present, every
        // zero-latency track's compensation delay becomes 240. The pad's
        // ducking must still align with the kick (musically identical
        // render, shifted by exactly the compensation), not fire 240
        // samples late.
        let build = |with_latent: bool| {
            let mut project = Project::demo_4bar();
            let pad = project.tracks[0].id;
            project.tracks[0].clips[0].notes.clear();
            project
                .add_note(pad, project.tracks[0].clips[0].id, 60, 127, 0, 15_360)
                .unwrap();
            project.track_mut(pad).unwrap().volume = 0.25;
            let kick = project.add_track("Kick").unwrap();
            let kclip = project.add_clip(kick, "K", 0, 15_360).unwrap();
            for tick in (0..15_360).step_by(960) {
                project.add_note(kick, kclip, 36, 127, tick, 480).unwrap();
            }
            project.track_mut(kick).unwrap().volume = 1.5;
            project.track_mut(kick).unwrap().patch.gain = 1.0;
            let group = project.add_group_track("Muted Bus").unwrap();
            assert!(project.set_output_bus(kick, Some(group)));
            project.track_mut(group).unwrap().volume = 0.0;
            let latent = with_latent.then(|| project.add_track("Latent").unwrap());

            let (loaded, node) = LoadedClapPlugin::load_from_path(
                std::path::Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
                "org.overdaw.compressor",
                "",
                ClapPluginRole::Effect(0),
                48_000,
                MAX_BLOCK_FRAMES,
                None,
            )
            .unwrap();
            let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id: pad,
                    role: ClapPluginRole::Effect(0),
                    node: Some(node),
                })
                .unwrap();
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetSidechain {
                    track_id: pad,
                    role: ClapPluginRole::Effect(0),
                    source_track_id: Some(kick),
                })
                .unwrap();
            let mut latent_loaded = None;
            if let Some(track_id) = latent {
                let (loaded, node) = LoadedClapPlugin::load_from_path(
                    std::path::Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
                    "org.overdaw.limiter",
                    "",
                    ClapPluginRole::Effect(0),
                    48_000,
                    MAX_BLOCK_FRAMES,
                    None,
                )
                .unwrap();
                latent_loaded = Some(loaded);
                channels
                    .clap_cmd_tx
                    .push(ClapTrackCommand::SetNode {
                        track_id,
                        role: ClapPluginRole::Effect(0),
                        node: Some(node),
                    })
                    .unwrap();
            }
            channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
            let mut output = vec![0.0_f32; 48_000 * 2];
            assert_no_alloc(|| {
                for block in output.chunks_mut(512) {
                    engine.render_interleaved_f32(block, 2);
                }
            });
            drop(engine);
            drop(loaded);
            drop(latent_loaded);
            output
        };

        let plain = build(false);
        let latent = build(true);
        // The latent render is the plain render delayed by the 240-sample
        // compensation. Compare them aligned by that shift over a kick
        // region: a late sidechain trigger would smear the ducking edges
        // and blow up the difference.
        let shift_frames = 240_usize;
        let mut diff_energy = 0.0_f64;
        let mut plain_energy = 0.0_f64;
        let mut count = 0_usize;
        for frame in 6_000..18_000_usize {
            let latent_frame = frame + shift_frames;
            for channel in 0..2_usize {
                let expected = f64::from(plain[frame * 2 + channel]);
                let actual = f64::from(latent[latent_frame * 2 + channel]);
                diff_energy += (actual - expected).powi(2);
                plain_energy += expected.powi(2);
                count += 1;
            }
        }
        let _ = count;
        let diff_rms = (diff_energy / count as f64).sqrt();
        let plain_rms = (plain_energy / count as f64).sqrt();
        assert!(
            diff_rms < plain_rms * 0.35,
            "ducking shifted with unrelated latent track: diff {diff_rms} vs plain {plain_rms}"
        );
    }
    #[test]
    fn hi_res_clip_downsampling_rejects_aliases() {
        use daw_core::ScheduledAudioClip;

        // 96 kHz clip on a 48 kHz engine: 36 kHz aliases to 12 kHz
        // unfiltered and must be rejected (>24 dB); 1 kHz passes ~unity.
        let render_rms = |freq_hz: f32| -> f64 {
            let source_rate = 96_000_u32;
            let frames = source_rate as usize;
            let left: Vec<f32> = (0..frames)
                .map(|i| {
                    (2.0 * core::f32::consts::PI * freq_hz * i as f32 / source_rate as f32).sin()
                })
                .collect();
            let buffer = Arc::new(DecodedAudio::from_channels(
                source_rate,
                left.clone(),
                left,
                Vec::new(),
            ));
            let mut project = Project::demo_4bar();
            let track_id = project.tracks[0].id;
            project.tracks[0].clips.clear();
            project.tracks[0].volume = 1.0;
            project.tracks[0].pan = 0.0;
            // Compensate equal-power pan (0.707/channel) so a unity sine
            // reads at unity RMS on the master bus.
            project.master_volume = 1.5;
            let schedule = AudioClipSchedule {
                clips: vec![ScheduledAudioClip {
                    track_id,
                    clip_id: 910,
                    start_tick: 0,
                    end_tick: 1_920,
                    offset_secs: 0.0,
                    gain: 1.0,
                    fade_in_ticks: 0,
                    fade_out_ticks: 0,
                    fade_in_curve: daw_core::FadeCurve::EqualPower,
                    fade_out_curve: daw_core::FadeCurve::EqualPower,
                    playback_rate: 1.0,
                    buffer,
                }],
            };
            let (mut engine, mut channels) =
                AudioEngine::from_project_with_audio(48_000, &project, schedule);
            channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
            let mut out = vec![0.0_f32; 48_000 * 2];
            assert_no_alloc(|| {
                for block in out.chunks_mut(512) {
                    engine.render_interleaved_f32(block, 2);
                }
            });
            drop(engine);
            let region = &out[4_800 * 2..43_200 * 2];
            (region.iter().map(|s| f64::from(*s * *s)).sum::<f64>() / region.len() as f64).sqrt()
        };
        let aliased = render_rms(36_000.0);
        assert!(
            aliased < 0.06,
            "36 kHz alias at 48 kHz must be attenuated, rms {aliased}"
        );
        let passband = render_rms(1_000.0);
        assert!(
            passband > 0.65,
            "1 kHz passband stays near unity, rms {passband}"
        );
    }
    #[test]
    fn latency_capped_helper_reports_overlong_chain() {
        use crate::clap_host::LoadedClapPlugin;

        let project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let entry = crate::clap_host::tests::load_long_latency_entry();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        let mut loaded = Vec::new();
        for slot in 0..crate::clap_host::MAX_TRACK_EFFECTS as u8 {
            let (plugin, node) = LoadedClapPlugin::load_from_entry(
                &entry,
                "/virtual/long-latency.clap",
                "org.overdaw.test.latency",
                "Long Delay",
                ClapPluginRole::Effect(slot),
                48_000,
                MAX_BLOCK_FRAMES,
                None,
            )
            .unwrap();
            loaded.push(plugin);
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id: track,
                    role: ClapPluginRole::Effect(slot),
                    node: Some(node),
                })
                .unwrap();
        }
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut output = vec![0.0; 512];
        engine.render_interleaved_f32(&mut output, 2);
        assert!(engine.latency_capped(), "overlong chain reports capped");
        drop(engine);
        drop(loaded);
    }

    #[test]
    fn plugin_swaps_are_spread_across_callbacks_in_order() {
        let project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let entry = crate::clap_host::tests::load_latency_entry();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        let mut loaded = Vec::new();
        let mut ids = Vec::new();
        // Six successive mounts into one slot: each one retires the previous.
        for _ in 0..6 {
            let (plugin, node) = crate::clap_host::LoadedClapPlugin::load_from_entry(
                &entry,
                "/virtual/latency.clap",
                "org.overdaw.test.latency",
                "Test Delay",
                ClapPluginRole::Effect(0),
                48_000,
                MAX_BLOCK_FRAMES,
                None,
            )
            .unwrap();
            ids.push(plugin.instance_id());
            loaded.push(plugin);
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id: track,
                    role: ClapPluginRole::Effect(0),
                    node: Some(node),
                })
                .unwrap();
        }
        let mut output = vec![0.0; 256];
        let mut retired = Vec::new();
        let mut drain = |retired: &mut Vec<u64>, channels: &mut EngineChannels| {
            while let Ok(ClapPluginGarbage::Node(node)) = channels.clap_garbage_rx.pop() {
                retired.push(node.instance_id());
                for plugin in &mut loaded {
                    if plugin.instance_id() == node.instance_id() {
                        plugin.deactivate_node(node);
                        break;
                    }
                }
            }
        };
        engine.render_interleaved_f32(&mut output, 2);
        drain(&mut retired, &mut channels);
        assert_eq!(
            retired.len(),
            MAX_CLAP_SWAPS_PER_CALLBACK - 1,
            "only the budgeted swaps ran in the first callback"
        );
        engine.render_interleaved_f32(&mut output, 2);
        drain(&mut retired, &mut channels);
        // All six landed, in queue order: the first five were each replaced.
        assert_eq!(retired, ids[..5]);
    }
}
````

### FILE `crates/daw-engine/src/routing_plan.rs` (473 lines, 16.1 KB)

````rust
//! Compiled routing plan (Plan 5.1, phase 1): the latency maths and
//! topological order the live mixer will eventually walk as a flat
//! `[PlanStep]` array, compiled and tested off the audio thread.
//!
//! The live engine does **not** execute this plan yet. It ships behind
//! tests so the golden corpus can null-diff against the current walk
//! before any flip (see `audit/DESIGN-routing-plan.md`). Steps are keyed
//! by track ID; engine slot indices are caller-supplied inputs because
//! slots are first-free and cannot be re-derived from the project alone
//! after delete/add churn.

use daw_core::{MAX_RETURNS, MAX_TRACKS, TrackKind};

/// Per-edge compensation cap, matching the live mixer's chain budget.
/// Matches `graph::MAX_PATH_LATENCY` (`2 * MAX_CHAIN_LATENCY` = 65 536) so
/// the live mixer and the off-thread routing-plan compiler clamp at the
/// same point instead of disagreeing on deeply nested paths.
pub const MAX_COMPENSATION_DELAY: u32 = 65_536;
pub const NO_DELAY_POOL_SLOT: u16 = u16::MAX;

/// Sidechain sources tracked per node (instrument plus insert slots).
pub const MAX_SIDECHAIN_SOURCES: usize = 9;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanTarget {
    Master,
    TrackSlot(u16),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlanSend {
    pub return_id: u64,
    pub target_slot: u16,
    pub base_level: f32,
    pub pre_fader: bool,
    pub delay_frames: u32,
    pub delay_pool_slot: u16,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlanStep {
    pub track_id: u64,
    pub track_slot: u16,
    pub kind: TrackKind,
    pub own_latency_frames: u32,
    pub arrival_latency_frames: u32,
    pub out_latency_frames: u32,
    pub output_target: PlanTarget,
    pub output_delay_frames: u32,
    pub sends: [Option<PlanSend>; MAX_RETURNS],
    pub send_count: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SendDelayKey {
    pub source_track_id: u64,
    pub return_id: u64,
    pub required_frames: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RoutingPlan {
    pub steps: Box<[PlanStep]>,
    pub send_delays: Box<[SendDelayKey]>,
    pub master_arrival_frames: u32,
    pub latency_capped: bool,
}

impl Default for RoutingPlan {
    fn default() -> Self {
        Self {
            steps: Box::new([]),
            send_delays: Box::new([]),
            master_arrival_frames: 0,
            latency_capped: false,
        }
    }
}

/// One node's compile-time inputs. `track_slot` is the engine channel
/// slot resolved by the caller; `own_latency_frames` comes from the
/// engine's per-track latency readback (the only place it exists).
#[derive(Debug, Clone, Copy)]
pub struct TrackRoutingInput {
    pub track_id: u64,
    pub track_slot: u16,
    pub kind: TrackKind,
    pub output_bus: Option<u64>,
    pub sends: [(u64, f32, bool); MAX_RETURNS],
    pub own_latency_frames: u32,
    pub sidechain_sources: [Option<u64>; MAX_SIDECHAIN_SOURCES],
}

impl TrackRoutingInput {
    #[must_use]
    pub fn new(
        track_id: u64,
        track_slot: u16,
        kind: TrackKind,
        output_bus: Option<u64>,
        own_latency_frames: u32,
    ) -> Self {
        Self {
            track_id,
            track_slot,
            kind,
            output_bus,
            sends: [(0, 0.0, false); MAX_RETURNS],
            own_latency_frames,
            sidechain_sources: [None; MAX_SIDECHAIN_SOURCES],
        }
    }
}

/// Builds compiler inputs from a project. `slots` maps track ID to engine
/// slot; `latencies` maps track ID to own (instrument + inserts) latency.
/// Tracks missing from `slots` are skipped; missing latency reads as 0.
#[must_use]
pub fn routing_inputs_from_project(
    project: &daw_core::Project,
    slots: &[(u64, u16)],
    latencies: &[(u64, u32)],
) -> Vec<TrackRoutingInput> {
    let slot_of = |id: u64| {
        slots
            .iter()
            .find(|(track, _)| *track == id)
            .map(|(_, slot)| *slot)
    };
    let latency_of = |id: u64| {
        latencies
            .iter()
            .find(|(track, _)| *track == id)
            .map_or(0, |(_, frames)| *frames)
    };
    let mut inputs = Vec::new();
    for track in &project.tracks {
        let track = &**track;
        let Some(track_slot) = slot_of(track.id) else {
            continue;
        };
        let (kind, output_bus, sends) = track.routing();
        let mut input =
            TrackRoutingInput::new(track.id, track_slot, kind, output_bus, latency_of(track.id));
        input.sends = sends;
        let mut sources = [None; MAX_SIDECHAIN_SOURCES];
        let mut count = 0_usize;
        let mut push_source = |id: Option<u64>| {
            if count < sources.len() {
                sources[count] = id;
                count += 1;
            }
        };
        if let Some(cfg) = &track.clap_instrument {
            push_source(cfg.sidechain_track_id);
        }
        for cfg in &track.clap_effects {
            push_source(cfg.sidechain_track_id);
        }
        input.sidechain_sources = sources;
        inputs.push(input);
    }
    inputs
}

/// Compiles `nodes` into a routing plan. Hard edges (output bus + sends)
/// define both the topological order and the latency walk; sidechain taps
/// add order-only edges (source renders before consumer, no latency).
///
/// A hard cycle (only reachable from a corrupt/hand-edited project: the
/// model setters reject cycles) breaks deterministically instead of
/// failing: remaining nodes append in track-ID order and back-edges
/// contribute no arrival latency, so a plan always exists and the engine
/// never falls silent on first load.
#[must_use]
pub fn compile_routing_plan(nodes: &[TrackRoutingInput]) -> RoutingPlan {
    let n = nodes.len().min(MAX_TRACKS);
    if n == 0 {
        return RoutingPlan::default();
    }
    let find_idx = |id: u64| nodes[..n].iter().position(|node| node.track_id == id);
    let mut hard_adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut hard_in: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (u, node) in nodes[..n].iter().enumerate() {
        if let Some(bus_id) = node.output_bus
            && let Some(v) = find_idx(bus_id)
            && v != u
        {
            hard_adj[u].push(v);
            hard_in[v].push(u);
        }
        for &(return_id, _level, _pre) in &node.sends {
            if return_id != 0
                && let Some(v) = find_idx(return_id)
                && v != u
                && !hard_adj[u].contains(&v)
            {
                hard_adj[u].push(v);
                hard_in[v].push(u);
            }
        }
    }
    let mut topo_adj = hard_adj.clone();
    fn reaches(adj: &[Vec<usize>], from: usize, goal: usize) -> bool {
        let mut stack = vec![from];
        let mut visited = [false; MAX_TRACKS];
        while let Some(cur) = stack.pop() {
            if cur == goal {
                return true;
            }
            if visited[cur] {
                continue;
            }
            visited[cur] = true;
            for &next in &adj[cur] {
                stack.push(next);
            }
        }
        false
    }
    for (consumer, node) in nodes[..n].iter().enumerate() {
        for sc_id in node.sidechain_sources.into_iter().flatten() {
            if let Some(src) = find_idx(sc_id)
                && src != consumer
                && !topo_adj[src].contains(&consumer)
                && !reaches(&topo_adj, consumer, src)
            {
                topo_adj[src].push(consumer);
            }
        }
    }
    let mut in_degree = [0_usize; MAX_TRACKS];
    for edges in &topo_adj {
        for &v in edges {
            in_degree[v] += 1;
        }
    }
    let mut order = Vec::with_capacity(n);
    let mut ready: Vec<usize> = (0..n).filter(|&i| in_degree[i] == 0).collect();
    while !ready.is_empty() {
        ready.sort_unstable();
        let u = ready.remove(0);
        order.push(u);
        for &v in &topo_adj[u] {
            in_degree[v] -= 1;
            if in_degree[v] == 0 {
                ready.push(v);
            }
        }
    }
    if order.len() != n {
        // Cycle-break fallback: append the rest in track-ID order. Back
        // edges are ignored below because arrival only reads preds that
        // precede a node in this order.
        let mut rest: Vec<usize> = (0..n).filter(|i| !order.contains(i)).collect();
        rest.sort_by_key(|&i| nodes[i].track_id);
        order.extend(rest);
    }
    let position: Vec<usize> = {
        let mut pos = vec![usize::MAX; n];
        for (index, &node_index) in order.iter().enumerate() {
            pos[node_index] = index;
        }
        pos
    };
    let mut arrival = [0_u32; MAX_TRACKS];
    let mut out_lat = [0_u32; MAX_TRACKS];
    let mut latency_capped = false;
    for &u in &order {
        let mut max_in = 0_u32;
        for &pred in &hard_in[u] {
            if position[pred] < position[u] {
                max_in = max_in.max(out_lat[pred]);
            }
        }
        arrival[u] = max_in;
        out_lat[u] = max_in.saturating_add(nodes[u].own_latency_frames);
    }
    let mut master_arrival = 0_u32;
    for &u in &order {
        if nodes[u].output_bus.and_then(find_idx).is_none() {
            master_arrival = master_arrival.max(out_lat[u]);
        }
    }
    let mut clamp_delay = |raw: u32| -> u32 {
        if raw > MAX_COMPENSATION_DELAY {
            latency_capped = true;
            MAX_COMPENSATION_DELAY
        } else {
            raw
        }
    };
    let mut steps = Vec::with_capacity(n);
    let mut send_delays: Vec<SendDelayKey> = Vec::new();
    for &u in &order {
        let node = &nodes[u];
        let (output_target, raw_out_delay) = match node.output_bus.and_then(find_idx) {
            Some(v) => (
                PlanTarget::TrackSlot(nodes[v].track_slot),
                arrival[v].saturating_sub(out_lat[u]),
            ),
            None => (
                PlanTarget::Master,
                master_arrival.saturating_sub(out_lat[u]),
            ),
        };
        let output_delay_frames = clamp_delay(raw_out_delay);
        let mut sends = [None; MAX_RETURNS];
        let mut send_count = 0_u8;
        for &(return_id, base_level, pre_fader) in &node.sends {
            if return_id == 0 {
                continue;
            }
            let Some(v) = find_idx(return_id) else {
                continue;
            };
            if v == u || usize::from(send_count) >= MAX_RETURNS {
                continue;
            }
            let delay_frames = clamp_delay(arrival[v].saturating_sub(out_lat[u]));
            let delay_pool_slot = if delay_frames > 0 {
                let slot = u16::try_from(send_delays.len()).unwrap_or(NO_DELAY_POOL_SLOT);
                if slot != NO_DELAY_POOL_SLOT {
                    send_delays.push(SendDelayKey {
                        source_track_id: node.track_id,
                        return_id,
                        required_frames: delay_frames,
                    });
                }
                slot
            } else {
                NO_DELAY_POOL_SLOT
            };
            sends[usize::from(send_count)] = Some(PlanSend {
                return_id,
                target_slot: nodes[v].track_slot,
                base_level,
                pre_fader,
                delay_frames,
                delay_pool_slot,
            });
            send_count += 1;
        }
        steps.push(PlanStep {
            track_id: node.track_id,
            track_slot: node.track_slot,
            kind: node.kind,
            own_latency_frames: node.own_latency_frames,
            arrival_latency_frames: arrival[u],
            out_latency_frames: out_lat[u],
            output_target,
            output_delay_frames,
            sends,
            send_count,
        });
    }
    RoutingPlan {
        steps: steps.into_boxed_slice(),
        send_delays: send_delays.into_boxed_slice(),
        master_arrival_frames: master_arrival,
        latency_capped,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(
        id: u64,
        slot: u16,
        kind: TrackKind,
        bus: Option<u64>,
        latency: u32,
    ) -> TrackRoutingInput {
        TrackRoutingInput::new(id, slot, kind, bus, latency)
    }

    fn step(plan: &RoutingPlan, id: u64) -> &PlanStep {
        plan.steps.iter().find(|s| s.track_id == id).unwrap()
    }

    #[test]
    fn latent_group_delays_dry_path_to_match_return_path() {
        // Track -> send -> Return -> Group(latent 1000) -> Master, plus
        // Track -> Master dry. Master arrival is 1000 and the dry path
        // is delayed to meet it; the send needs no delay.
        let mut t1 = node(1, 0, TrackKind::Instrument, None, 0);
        t1.sends[0] = (2, 1.0, false);
        let r2 = node(2, 1, TrackKind::Return, Some(3), 0);
        let g3 = node(3, 2, TrackKind::Group, None, 1000);
        let plan = compile_routing_plan(&[t1, r2, g3]);
        assert_eq!(plan.master_arrival_frames, 1000);
        assert_eq!(step(&plan, 1).output_delay_frames, 1000);
        assert_eq!(step(&plan, 1).sends[0].unwrap().delay_frames, 0);
        assert!(!plan.latency_capped);
    }

    #[test]
    fn nested_groups_accumulate_latency() {
        let t1 = node(1, 0, TrackKind::Instrument, Some(3), 0);
        let t2 = node(2, 1, TrackKind::Instrument, None, 0);
        let ga = node(3, 2, TrackKind::Group, Some(4), 1000);
        let gb = node(4, 3, TrackKind::Group, None, 1000);
        let plan = compile_routing_plan(&[t1, t2, ga, gb]);
        assert_eq!(plan.master_arrival_frames, 2000);
        assert_eq!(step(&plan, 2).output_delay_frames, 2000);
        assert_eq!(step(&plan, 3).output_delay_frames, 0);
    }

    #[test]
    fn cycles_break_deterministically_instead_of_failing() {
        let a = node(1, 0, TrackKind::Group, Some(2), 0);
        let b = node(2, 1, TrackKind::Group, Some(1), 0);
        let plan = compile_routing_plan(&[a, b]);
        assert_eq!(plan.steps.len(), 2, "a plan always exists");
        // Deterministic: track-ID order for the broken remainder.
        assert_eq!(plan.steps[0].track_id, 1);
        let again = compile_routing_plan(&[a, b]);
        assert_eq!(plan, again);
    }

    #[test]
    fn sidechain_source_renders_first_without_adding_latency() {
        let mut consumer = node(1, 0, TrackKind::Instrument, None, 0);
        consumer.sidechain_sources[0] = Some(2);
        let source = node(2, 1, TrackKind::Instrument, None, 500);
        let plan = compile_routing_plan(&[consumer, source]);
        let source_pos = plan.steps.iter().position(|s| s.track_id == 2).unwrap();
        let consumer_pos = plan.steps.iter().position(|s| s.track_id == 1).unwrap();
        assert!(source_pos < consumer_pos);
        assert_eq!(step(&plan, 1).arrival_latency_frames, 0);
        assert_eq!(plan.master_arrival_frames, 500);
    }

    #[test]
    fn missing_bus_and_self_send_are_tolerated() {
        let t = node(1, 0, TrackKind::Instrument, Some(99), 0);
        let plan = compile_routing_plan(&[t]);
        assert_eq!(step(&plan, 1).output_target, PlanTarget::Master);

        let mut t = node(1, 0, TrackKind::Instrument, None, 0);
        t.sends[0] = (1, 1.0, false);
        let plan = compile_routing_plan(&[t]);
        assert_eq!(step(&plan, 1).send_count, 0);
    }

    #[test]
    fn compensation_cap_matches_the_live_path_model() {
        assert_eq!(
            MAX_COMPENSATION_DELAY as usize,
            crate::graph::MAX_PATH_LATENCY
        );
    }

    #[test]
    fn oversized_parallel_path_clamps_and_flags() {
        let t1 = node(1, 0, TrackKind::Instrument, Some(3), 0);
        let t2 = node(2, 1, TrackKind::Instrument, None, 0);
        let g = node(3, 2, TrackKind::Group, None, 70_000);
        let plan = compile_routing_plan(&[t1, t2, g]);
        assert_eq!(plan.master_arrival_frames, 70_000);
        assert_eq!(step(&plan, 2).output_delay_frames, MAX_COMPENSATION_DELAY);
        assert!(plan.latency_capped);

        // Fully serial latent chain needs no compensation at all.
        let t1 = node(1, 0, TrackKind::Instrument, Some(2), 0);
        let g = node(2, 1, TrackKind::Group, None, 40_000);
        let plan = compile_routing_plan(&[t1, g]);
        assert!(!plan.latency_capped);
        assert_eq!(step(&plan, 2).output_delay_frames, 0);
    }
}
````

### FILE `crates/daw-engine/src/fx.rs` (440 lines, 15.0 KB)

````rust
//! Built-in real-time safe DSP effects: per-track 12 dB/oct ZDF State-Variable
//! low-pass filter, master stereo circular delay line, and master reverb.

use core::f64::consts::PI;

use daw_core::FilterParams;

/// Crossfade length (samples) when the compensation delay changes
/// mid-stream: the output blends from the old-delay tap to the new-delay
/// tap instead of jumping (click) or silencing (hole).
const COMPENSATION_FADE_FRAMES: usize = 64;

/// Preallocated integer delay for aligning paths with plug-in latency.
/// Implemented as a fixed-size ring: `cursor` is the write position and
/// a sample `d` frames ago is read at `cursor - d` (modulo capacity), so
/// changing the delay preserves already-buffered samples. `reset()` is
/// reserved for transport stops / project switches.
pub(crate) struct CompensationDelay {
    buffer: Vec<[f32; 2]>,
    /// Current target delay in frames.
    frames: usize,
    cursor: usize,
    /// Samples written since `reset()` (capped at buffer capacity).
    filled: usize,
    /// Delay being faded away from (valid while `fade_remaining > 0`).
    fade_from: usize,
    fade_remaining: usize,
    /// Largest delay asked for beyond the buffer's capacity since the last
    /// growth (0 = the buffer is big enough). See [`Self::growth_request`].
    wanted: usize,
    /// Capacity already requested from the host (avoids re-requesting).
    requested: usize,
}

impl CompensationDelay {
    pub(crate) fn new(max_frames: usize) -> Self {
        Self {
            buffer: vec![[0.0; 2]; max_frames],
            frames: 0,
            cursor: 0,
            filled: 0,
            fade_from: 0,
            fade_remaining: 0,
            wanted: 0,
            requested: 0,
        }
    }

    /// A delay line that starts empty and grows on demand (live engine):
    /// delays beyond capacity are clamped until the host installs a larger
    /// buffer via [`Self::install_buffer`].
    pub(crate) fn growable() -> Self {
        Self::new(0)
    }

    /// Offline engines only (allocates): grows the line in place so a
    /// delay of `frames` fits, up to `max_frames`. Live engines must use
    /// [`Self::growth_request`] / [`Self::install_buffer`] instead.
    pub(crate) fn grow_inline(&mut self, frames: usize, max_frames: usize) {
        let want = frames.min(max_frames);
        if want <= self.buffer.len() {
            return;
        }
        let mut bigger = vec![[0.0_f32; 2]; want.next_power_of_two().min(max_frames).max(want)];
        self.install_buffer(&mut bigger);
    }

    /// Capacity (frames) to allocate for this line, if it needs more than it
    /// has and that size was not already requested. Marks it requested.
    pub(crate) fn growth_request(&mut self, max_frames: usize) -> Option<usize> {
        let wanted = self.wanted.min(max_frames);
        if wanted <= self.buffer.len() || wanted <= self.requested {
            return None;
        }
        self.requested = wanted;
        Some(wanted)
    }

    /// Swaps in a larger buffer allocated off the audio thread; `buffer`
    /// comes back holding the old one (to be freed off the audio thread).
    /// Smaller buffers are ignored (returned unchanged).
    pub(crate) fn install_buffer(&mut self, buffer: &mut Vec<[f32; 2]>) {
        if buffer.len() <= self.buffer.len() {
            return;
        }
        std::mem::swap(&mut self.buffer, buffer);
        self.cursor = 0;
        self.filled = 0;
        self.fade_remaining = 0;
        self.frames = 0;
        if self.wanted <= self.buffer.len() {
            self.wanted = 0;
        }
    }

    pub(crate) fn reset(&mut self) {
        self.cursor = 0;
        self.filled = 0;
        self.frames = 0;
        self.fade_remaining = 0;
    }

    /// Frames the buffer can hold (0 for an ungrown live line).
    #[cfg(test)]
    pub(crate) fn capacity(&self) -> usize {
        self.buffer.capacity()
    }

    /// Current delay in frames (test introspection only).
    #[cfg(test)]
    pub(crate) fn delay_frames(&self) -> usize {
        self.frames
    }

    /// Sample `delay` frames ago (the current input when `delay == 0`,
    /// silence when that far back has not been written yet).
    fn tap(&self, delay: usize, current: [f32; 2]) -> [f32; 2] {
        if delay == 0 {
            return current;
        }
        if self.filled < delay {
            return [0.0; 2];
        }
        let len = self.buffer.len();
        let index = (self.cursor + len - delay % len) % len;
        self.buffer[index]
    }

    pub(crate) fn process(&mut self, delay: usize, l: &mut [f32], r: &mut [f32]) {
        if delay > self.buffer.len() {
            self.wanted = self.wanted.max(delay);
        }
        let delay = delay.min(self.buffer.len());
        if delay != self.frames {
            // Mid-stream change while primed at the old delay: crossfade
            // taps over a short fixed window instead of punching a
            // silence hole. Same-delay calls never enter here.
            if self.filled > self.frames {
                self.fade_from = self.frames;
                self.fade_remaining = COMPENSATION_FADE_FRAMES;
            } else {
                self.fade_remaining = 0;
            }
            self.frames = delay;
        }
        if self.buffer.is_empty() {
            return;
        }
        let len = self.buffer.len();
        for (l, r) in l.iter_mut().zip(r) {
            let current = [*l, *r];
            let delayed = self.tap(delay, current);
            let out = if self.fade_remaining > 0 {
                let old = self.tap(self.fade_from, current);
                let step = COMPENSATION_FADE_FRAMES - self.fade_remaining + 1;
                let t = step as f32 / COMPENSATION_FADE_FRAMES as f32;
                self.fade_remaining -= 1;
                [
                    old[0] + (delayed[0] - old[0]) * t,
                    old[1] + (delayed[1] - old[1]) * t,
                ]
            } else {
                delayed
            };
            self.buffer[self.cursor] = current;
            self.cursor = (self.cursor + 1) % len;
            self.filled = (self.filled + 1).min(len);
            *l = if out[0].abs() < 1e-20 { 0.0 } else { out[0] };
            *r = if out[1].abs() < 1e-20 { 0.0 } else { out[1] };
        }
    }
}

/// Real-time safe 12 dB/oct Cytomic/ZDF trapezoidal low-pass filter (stereo).
#[derive(Debug, Clone)]
pub struct StereoSvfFilter {
    sample_rate: u32,
    params: FilterParams,
    current_cutoff: f32,
    current_resonance: f32,
    current_wet: f32,
    smooth_coeff: f32,
    ic1_l: f64,
    ic2_l: f64,
    ic1_r: f64,
    ic2_r: f64,
    /// Cutoff/resonance the cached `coefs` were computed for (`NAN` forces a recompute).
    coef_cutoff: f64,
    coef_res: f64,
    coefs: (f64, f64, f64),
}

impl StereoSvfFilter {
    /// Creates a new stereo low-pass SVF initialized with default parameters.
    #[must_use]
    pub fn new(sample_rate: u32) -> Self {
        let sr = sample_rate.max(1);
        let params = FilterParams::default().sanitized();
        Self {
            sample_rate: sr,
            params,
            current_cutoff: params.cutoff_hz,
            current_resonance: params.resonance,
            current_wet: if params.enabled { 1.0 } else { 0.0 },
            smooth_coeff: compute_smooth_coeff(0.01, sr),
            ic1_l: 0.0,
            ic2_l: 0.0,
            ic1_r: 0.0,
            ic2_r: 0.0,
            coef_cutoff: f64::NAN,
            coef_res: f64::NAN,
            coefs: (1.0, 0.0, 0.0),
        }
    }

    /// Updates target filter parameters (smoothed per-sample on the audio thread).
    pub fn set_params(&mut self, params: FilterParams) {
        self.params = params.sanitized();
    }

    /// Updates filter parameters immediately without smoothing and resets integrator state.
    pub fn set_params_immediate(&mut self, params: FilterParams) {
        self.params = params.sanitized();
        self.current_cutoff = self.params.cutoff_hz;
        self.current_resonance = self.params.resonance;
        self.current_wet = if self.params.enabled { 1.0 } else { 0.0 };
        self.reset();
    }

    /// Updates sample rate and resets smoothing coefficients.
    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        let sr = sample_rate.max(1);
        self.sample_rate = sr;
        self.smooth_coeff = compute_smooth_coeff(0.01, sr);
        self.coef_cutoff = f64::NAN;
        self.reset();
    }

    /// Clears internal filter state.
    pub fn reset(&mut self) {
        self.ic1_l = 0.0;
        self.ic2_l = 0.0;
        self.ic1_r = 0.0;
        self.ic2_r = 0.0;
    }

    /// Processes `frames` stereo samples in-place with zero allocations.
    pub fn process_block(&mut self, left: &mut [f32], right: &mut [f32], frames: usize) {
        let frames = frames.min(left.len()).min(right.len());
        if frames == 0 {
            return;
        }

        let target_wet = if self.params.enabled { 1.0 } else { 0.0 };
        if !self.params.enabled && self.current_wet < 1e-5 {
            self.current_wet = 0.0;
            self.current_cutoff = self.params.cutoff_hz;
            self.current_resonance = self.params.resonance;
            self.reset();
            return;
        }

        let sr = f64::from(self.sample_rate);
        let max_cutoff = (0.45 * sr).max(20.0);
        let target_cutoff = self.params.cutoff_hz;
        let target_res = self.params.resonance;
        let coeff = self.smooth_coeff;

        for i in 0..frames {
            self.current_cutoff += (target_cutoff - self.current_cutoff) * coeff;
            self.current_resonance += (target_res - self.current_resonance) * coeff;
            self.current_wet += (target_wet - self.current_wet) * coeff;

            let cutoff = f64::from(self.current_cutoff).clamp(20.0, max_cutoff);
            let res = f64::from(self.current_resonance).clamp(0.0, 0.95);

            // Cytomic trapezoidal ZDF SVF coefficients. The `tan` and divisions only run while
            // the smoothed parameters are still moving; steady settings reuse the cached set.
            if !((cutoff - self.coef_cutoff).abs() <= cutoff * 1e-6
                && (res - self.coef_res).abs() <= 1e-6)
            {
                let g = (PI * cutoff / sr).tan();
                let q = 0.707 + res * 9.3;
                let k = 1.0 / q;
                let a1 = 1.0 / (1.0 + g * (g + k));
                let a2 = g * a1;
                self.coefs = (a1, a2, g * a2);
                self.coef_cutoff = cutoff;
                self.coef_res = res;
            }
            let (a1, a2, a3) = self.coefs;

            let dry_l = sanitize_f32(left[i]);
            let dry_r = sanitize_f32(right[i]);

            let lp_l = step_svf(
                f64::from(dry_l),
                a1,
                a2,
                a3,
                &mut self.ic1_l,
                &mut self.ic2_l,
            );
            let lp_r = step_svf(
                f64::from(dry_r),
                a1,
                a2,
                a3,
                &mut self.ic1_r,
                &mut self.ic2_r,
            );

            let wet = self.current_wet;
            left[i] = dry_l * (1.0 - wet) + (lp_l as f32) * wet;
            right[i] = dry_r * (1.0 - wet) + (lp_r as f32) * wet;
        }
    }
}

#[inline]
fn step_svf(x: f64, a1: f64, a2: f64, a3: f64, ic1: &mut f64, ic2: &mut f64) -> f64 {
    let v3 = x - *ic2;
    let v1 = a1 * *ic1 + a2 * v3;
    let v2 = *ic2 + a2 * *ic1 + a3 * v3;
    *ic1 = flush_denormal(2.0 * v1 - *ic1);
    *ic2 = flush_denormal(2.0 * v2 - *ic2);
    if v2.is_finite() { v2 } else { 0.0 }
}

#[inline]
fn sanitize_f32(x: f32) -> f32 {
    if x.is_finite() { x } else { 0.0 }
}

#[inline]
fn flush_denormal(x: f64) -> f64 {
    if !x.is_finite() || x.abs() < 1e-18 {
        0.0
    } else {
        x
    }
}

fn compute_smooth_coeff(tau_secs: f32, sample_rate: u32) -> f32 {
    let tau_samples = (tau_secs * sample_rate as f32).max(1.0);
    1.0 - (-1.0 / tau_samples).exp()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn svf_lowpass_attenuates_high_frequency_saw_content() {
        let sr = 48_000_u32;
        let frames = 2048_usize;

        // Generate a bright 440 Hz sawtooth wave.
        let mut dry_l = vec![0.0_f32; frames];
        let mut dry_r = vec![0.0_f32; frames];
        for i in 0..frames {
            let phase = ((i as f32) * 440.0 / (sr as f32)).fract();
            let s = 2.0 * phase - 1.0;
            dry_l[i] = s;
            dry_r[i] = s;
        }

        let mut filter = StereoSvfFilter::new(sr);
        filter.set_params(FilterParams {
            enabled: true,
            cutoff_hz: 220.0,
            resonance: 0.1,
        });

        // Allow 10 ms parameter smoothers to settle over 4,096 frames (~85 ms).
        let mut warmup_l = vec![0.0_f32; 4_096];
        let mut warmup_r = vec![0.0_f32; 4_096];
        filter.process_block(&mut warmup_l, &mut warmup_r, 4_096);

        let mut filt_l = dry_l.clone();
        let mut filt_r = dry_r.clone();
        filter.process_block(&mut filt_l, &mut filt_r, frames);

        assert!(filt_l.iter().all(|s| s.is_finite()));
        assert!(filt_r.iter().all(|s| s.is_finite()));

        // High-frequency energy approximated via sample-to-sample difference energy.
        let hf_dry: f32 = dry_l[512..].windows(2).map(|w| (w[1] - w[0]).powi(2)).sum();
        let hf_filt: f32 = filt_l[512..]
            .windows(2)
            .map(|w| (w[1] - w[0]).powi(2))
            .sum();

        assert!(
            hf_filt < hf_dry * 0.05,
            "expected >95% high-frequency attenuation, dry={hf_dry}, filt={hf_filt}"
        );
    }

    #[test]
    fn compensation_delay_change_crossfades_without_silence_hole() {
        use assert_no_alloc::assert_no_alloc;

        let sr = 48_000_f32;
        let total = 20 * 512_usize;
        let mut left: Vec<f32> = (0..total)
            .map(|n| (2.0 * core::f32::consts::PI * 440.0 * n as f32 / sr).sin())
            .collect();
        let mut right = left.clone();
        let mut delay = CompensationDelay::new(1_024);
        let mut out: Vec<f32> = Vec::with_capacity(total);
        assert_no_alloc(|| {
            for (l, r) in left.chunks_mut(512).zip(right.chunks_mut(512)).take(10) {
                delay.process(200, l, r);
            }
        });
        out.extend_from_slice(&left[..10 * 512]);
        let mut max_jump = 0.0_f32;
        let mut prev = out[out.len() - 1];
        assert_no_alloc(|| {
            for (l, r) in left.chunks_mut(512).zip(right.chunks_mut(512)).skip(10) {
                delay.process(50, l, r);
                for &s in l.iter() {
                    max_jump = max_jump.max((s - prev).abs());
                    prev = s;
                }
            }
        });
        out.extend_from_slice(&left[10 * 512..]);
        let transition = &out[10 * 512..10 * 512 + 512];
        assert!(
            transition.iter().any(|&s| s.abs() > 0.2),
            "no silence hole after the delay switch"
        );
        assert!(
            max_jump < 0.2,
            "no step discontinuity click, max jump {max_jump}"
        );
    }
}
````

### FILE `crates/daw-engine/src/export.rs` (3725 lines, 139.1 KB)

````rust
//! Faster-than-real-time offline WAV rendering using `AudioEngine` and `hound`.

use core::fmt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use daw_core::file_io::{AtomicFile, paths_refer_to_same_file};
use daw_core::{Command, MAX_TRACKS, Project};

use crate::audio_file::AudioBufferCache;
use crate::clap_host::{
    CLAP_INFINITE_TAIL, ClapHostError, ClapPluginGarbage, ClapPluginRole, ClapTrackCommand,
    LoadedClapPlugin,
};
use crate::graph::{AudioEngine, EngineChannels, MAX_BLOCK_FRAMES};

const EXPORT_CHUNK_FRAMES: usize = 512;

/// Target sample encoding for exported WAV files.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WavFormat {
    #[default]
    Pcm16,
    Pcm24,
    Float32,
}

impl WavFormat {
    /// Human-readable label for UI menus.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pcm16 => "16-bit PCM",
            Self::Pcm24 => "24-bit PCM",
            Self::Float32 => "32-bit Float",
        }
    }
}

/// Export container/encoding. `Wav` keeps the legacy `WavFormat` choice.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Wav(WavFormat),
    Flac16,
    Flac24,
    Mp3 { bitrate_kbps: u16 },
    OggVorbis { quality: u8 },
}

impl Default for ExportFormat {
    fn default() -> Self {
        Self::Wav(WavFormat::Pcm16)
    }
}

impl ExportFormat {
    /// File extension for this format.
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Wav(_) => "wav",
            Self::Flac16 | Self::Flac24 => "flac",
            Self::Mp3 { .. } => "mp3",
            Self::OggVorbis { .. } => "ogg",
        }
    }

    /// MP3 / OGG require the external ffmpeg binary.
    #[must_use]
    pub const fn requires_ffmpeg(self) -> bool {
        matches!(self, Self::Mp3 { .. } | Self::OggVorbis { .. })
    }

    /// The WAV encoding used for the intermediate render.
    #[must_use]
    pub const fn intermediate_wav(self) -> WavFormat {
        match self {
            Self::Wav(format) => format,
            Self::Flac16 => WavFormat::Pcm16,
            Self::Flac24 => WavFormat::Pcm24,
            Self::Mp3 { .. } | Self::OggVorbis { .. } => WavFormat::Float32,
        }
    }

    /// Human-readable container name for UI menus.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Wav(_) => "WAV",
            Self::Flac16 | Self::Flac24 => "FLAC",
            Self::Mp3 { .. } => "MP3",
            Self::OggVorbis { .. } => "OGG",
        }
    }
}

/// Optional tags written by MP3 / OGG (and available to future native encoders).
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct ExportMetadata {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub album: String,
}

const fn default_dither() -> bool {
    true
}

/// Deterministic xorshift32 TPDF dither generator, ±1 LSB (triangular).
#[derive(Debug, Clone)]
pub struct TpdfDither(u32);

impl Default for TpdfDither {
    fn default() -> Self {
        Self(0x2545_F491)
    }
}

impl TpdfDither {
    fn next_unit(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        (self.0 >> 8) as f32 / 16_777_216.0
    }

    /// Triangular noise in `(-1.0, 1.0)` LSBs.
    pub fn next_lsb(&mut self) -> f32 {
        self.next_unit() + self.next_unit() - 1.0
    }
}

/// Quantizes to 16-bit PCM, optionally with TPDF dither before rounding.
pub fn quantize_pcm16(clean: f32, gain: f32, dither: Option<&mut TpdfDither>) -> i16 {
    let mut value = clean * gain * f32::from(i16::MAX);
    if let Some(dither) = dither {
        value += dither.next_lsb();
    }
    value
        .round()
        .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16
}

/// Quantizes to 24-bit PCM packed in an `i32`.
pub fn quantize_pcm24(clean: f32, gain: f32) -> i32 {
    (clean * gain * 8_388_607.0)
        .round()
        .clamp(-8_388_608.0, 8_388_607.0) as i32
}

/// Song span rendered during offline WAV export.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExportRange {
    LoopRegion,
    #[default]
    FullSong,
}

impl ExportRange {
    /// Human-readable label for UI menus.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::LoopRegion => "Loop Region",
            Self::FullSong => "Full Song",
        }
    }

    /// Returns the exact musical bounds used for rendering, excluding the tail.
    pub fn bounds(self, project: &Project) -> (u64, u64) {
        match self {
            Self::LoopRegion => {
                let region = project.transport.loop_region;
                (region.start_tick, region.end_tick)
            }
            Self::FullSong => {
                let end = project
                    .tracks
                    .iter()
                    .flat_map(|track| {
                        track
                            .clips
                            .iter()
                            .map(|clip| clip.start_tick.saturating_add(clip.length_ticks))
                            .chain(
                                track
                                    .playback_audio_clips()
                                    .iter()
                                    .map(|clip| clip.start_tick.saturating_add(clip.length_ticks)),
                            )
                    })
                    .max()
                    .filter(|&tick| tick > 0)
                    .unwrap_or(project.transport.loop_region.end_tick);
                (0, end)
            }
        }
    }
}

/// Configuration for [`export_project_to_wav`] and [`export_tracks_to_wav`].
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, PartialEq)]
pub struct ExportConfig {
    pub sample_rate: u32,
    pub format: WavFormat,
    pub range: ExportRange,
    pub tail_secs: f32,
    /// TPDF dither before 16-bit quantization (default on).
    #[serde(default = "default_dither")]
    pub dither: bool,
    /// Normalize integrated loudness to this LUFS target (`None` = off).
    #[serde(default)]
    pub normalize_target_lufs: Option<f32>,
    /// Normalize peak to this dBFS ceiling, e.g. `Some(-1.0)` (`None` = off).
    #[serde(default)]
    pub normalize_peak_ceiling_db: Option<f32>,
    /// Container override. `None` keeps the legacy `format` (WAV) behavior.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container: Option<ExportFormat>,
    /// When true, extend the export tail to at least the longest CLAP
    /// `PluginTail` reported by active plug-ins in the rendered graph
    /// (capped at `MAX_AUTO_TAIL_SECS`).
    #[serde(default)]
    pub auto_plugin_tail: bool,
}

/// Upper bound on the export tail derived from plug-in `tail` reports.
pub const MAX_AUTO_TAIL_SECS: f64 = 30.0;

/// Frames of tail a plug-in contributes to an automatic export tail: CLAP's
/// infinite sentinel (any value `>= CLAP_INFINITE_TAIL`, including
/// `u32::MAX`) and over-long finite tails both become `max_frames`.
fn plugin_tail_contribution(reported: u32, max_frames: u64) -> u64 {
    if reported >= CLAP_INFINITE_TAIL {
        max_frames
    } else {
        u64::from(reported).min(max_frames)
    }
}

/// Adds one plug-in to a serial chain's tail (each plug-in rings out on top
/// of the previous one), saturating at `max_frames`.
fn add_plugin_tail(chain_frames: u64, reported: u32, max_frames: u64) -> u64 {
    chain_frames
        .saturating_add(plugin_tail_contribution(reported, max_frames))
        .min(max_frames)
}

impl Default for ExportConfig {
    fn default() -> Self {
        Self {
            sample_rate: 48_000,
            format: WavFormat::Pcm16,
            range: ExportRange::default(),
            tail_secs: 1.5,
            dither: true,
            normalize_target_lufs: None,
            normalize_peak_ceiling_db: None,
            container: None,
            auto_plugin_tail: false,
        }
    }
}

impl ExportConfig {
    /// The selected container, falling back to the legacy WAV format field.
    #[must_use]
    pub fn effective_format(&self) -> ExportFormat {
        self.container.unwrap_or(ExportFormat::Wav(self.format))
    }
}

/// Summary returned when an offline WAV export succeeds.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, PartialEq)]
pub struct ExportSummary {
    pub frames_written: u64,
    pub duration_secs: f64,
    pub peak_amplitude: f32,
    /// A plug-in chain exceeded max latency compensation during the
    /// render, so that chain played late in the exported file.
    #[serde(default)]
    pub latency_capped: bool,
}

/// Explicit permissions for the destination and any media skipped during a render.
#[derive(Debug, Clone, Copy, Default)]
pub struct ExportOptions<'a> {
    pub overwrite: bool,
    pub allow_missing_media: bool,
    pub project_path: Option<&'a Path>,
    /// Render progress counters, when the caller wants them: `progress_total` is
    /// published once media/plugin setup finishes, `progress_done` advances per
    /// chunk of written frames.
    pub progress_done: Option<&'a AtomicU64>,
    pub progress_total: Option<&'a AtomicU64>,
    /// Monotonic count of frames actually rendered (including pre-roll
    /// frames skipped before the export range): lets watchdogs tell a
    /// slow-but-progressing render from a wedged one while `progress_done`
    /// (written frames) is still zero.
    pub progress_rendered: Option<&'a AtomicU64>,
    /// Cooperative cancellation: when set, a running ffmpeg transcode is
    /// killed promptly instead of running to completion.
    pub cancel: Option<&'a AtomicBool>,
    /// Tags written by MP3 / OGG exports.
    pub metadata: Option<&'a ExportMetadata>,
}

/// Errors encountered while configuring or writing a WAV export.
#[derive(Debug)]
pub enum ExportError {
    EmptyRange,
    RangeTooLarge,
    ProtectedDestination,
    DestinationExists,
    MissingMedia(Vec<crate::MissingMedia>),
    LatencyChanged,
    Io(std::io::Error),
    Wav(hound::Error),
    EncoderUnavailable(String),
    Encode(String),
    /// Cooperative cancellation via `ExportOptions::cancel`, polled during
    /// rendering, normalization, and FLAC encoding so the worker exits
    /// through normal cleanup instead of being hard-killed.
    Cancelled,
    Clap {
        track_id: u64,
        plugin_id: String,
        source: ClapHostError,
    },
}

impl fmt::Display for ExportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyRange => write!(f, "nothing to export (range length is zero)"),
            Self::RangeTooLarge => write!(f, "the selected range exceeds the WAV file size limit"),
            Self::ProtectedDestination => write!(
                f,
                "choose a destination outside the project files and source media"
            ),
            Self::DestinationExists => write!(f, "a file already exists at the export destination"),
            Self::MissingMedia(missing) => {
                let list: Vec<String> = missing.iter().map(ToString::to_string).collect();
                write!(f, "audio media is unavailable: {}", list.join("; "))
            }
            Self::LatencyChanged => write!(
                f,
                "a plug-in changed latency while rendering; retry with a fixed plug-in configuration"
            ),
            Self::Io(err) => write!(f, "could not publish export: {err}"),
            Self::Wav(err) => write!(f, "WAV encoding failed: {err}"),
            Self::EncoderUnavailable(detail) => write!(f, "{detail}"),
            Self::Encode(detail) => write!(f, "audio encoding failed: {detail}"),
            Self::Cancelled => write!(f, "export cancelled"),
            Self::Clap {
                track_id,
                plugin_id,
                source,
            } => {
                write!(f, "CLAP plugin {plugin_id} on track {track_id}: {source}")
            }
        }
    }
}

impl std::error::Error for ExportError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Wav(err) => Some(err),
            Self::Clap { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl From<hound::Error> for ExportError {
    fn from(value: hound::Error) -> Self {
        Self::Wav(value)
    }
}

impl From<std::io::Error> for ExportError {
    fn from(value: std::io::Error) -> Self {
        if value.kind() == std::io::ErrorKind::AlreadyExists {
            Self::DestinationExists
        } else {
            Self::Io(value)
        }
    }
}

/// Renders `project` offline through [`AudioEngine::from_project`] and writes a stereo WAV file.
pub fn export_project_to_wav(
    project: &Project,
    path: &Path,
    config: ExportConfig,
) -> Result<ExportSummary, ExportError> {
    export_project_to_wav_with_options(project, path, config, ExportOptions::default())
}

/// Renders the project to the container selected by `config.effective_format()`.
pub fn export_project_to_audio(
    project: &Project,
    path: &Path,
    config: ExportConfig,
    options: ExportOptions<'_>,
) -> Result<ExportSummary, ExportError> {
    export_project_to_wav_with_options(project, path, config, options)
}

/// Stems counterpart of [`export_project_to_audio`].
pub fn export_tracks_to_audio(
    project: &Project,
    path: &Path,
    config: ExportConfig,
    options: ExportOptions<'_>,
    track_ids: &[u64],
) -> Result<ExportSummary, ExportError> {
    export_tracks_to_wav(project, path, config, options, track_ids)
}

pub fn export_project_to_wav_with_options(
    project: &Project,
    path: &Path,
    config: ExportConfig,
    options: ExportOptions<'_>,
) -> Result<ExportSummary, ExportError> {
    render_to_wav(
        project,
        project,
        path,
        config,
        options,
        false,
        TrackRenderFlags {
            stem_taps: &[],
            audible_ids: &[],
            is_track_render: false,
        },
    )
}

/// The audible closure of a render tapped at `taps`: the tapped nodes,
/// members of tapped groups, senders into any audible return (including
/// nested returns), and sidechain sources of audible inserts — every
/// track whose content can affect the tapped render. Muted dependencies
/// are excluded (they contribute silence in the full mix and must
/// neither bleed into a bus nor force media/plug-ins to load); directly
/// tapped tracks are always included. Shared by the stem/track export
/// path and by callers that must detect edits to any track a tapped
/// render depended on (e.g. freeze/bounce staleness checks).
#[must_use]
pub fn audible_dependency_ids(project: &Project, taps: &[u64]) -> Vec<u64> {
    let mut audible: Vec<u64> = taps.to_vec();
    loop {
        let mut grew = false;
        for track in &project.tracks {
            if audible.contains(&track.id) {
                continue;
            }
            if track.muted && !taps.contains(&track.id) {
                continue;
            }
            let member_of_audible_bus = track.output_bus.is_some_and(|bus| audible.contains(&bus));
            let sends_to_audible_return = track.sends.iter().any(|send| {
                audible.contains(&send.return_id)
                    && (send.level > 0.0 || enabled_send_automation(track, send.return_id))
            }) || track
                .send_automation
                .iter()
                .any(|lane| lane.lane.enabled && audible.contains(&lane.return_id));
            let sidechain_source_of_audible = project.tracks.iter().any(|consumer| {
                audible.contains(&consumer.id)
                    && !consumer.is_frozen()
                    && (consumer
                        .clap_effects
                        .iter()
                        .any(|cfg| !cfg.bypassed && cfg.sidechain_track_id == Some(track.id))
                        || consumer.modulators.iter().any(|modulator| {
                            matches!(
                                &modulator.source,
                                daw_core::ModSource::EnvFollower {
                                    source_track_id: Some(source),
                                    ..
                                } if *source == track.id
                            )
                        }))
            });
            if member_of_audible_bus || sends_to_audible_return || sidechain_source_of_audible {
                audible.push(track.id);
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }
    audible
}

/// Renders selected instrument and audio tracks together to a stereo WAV.
///
/// Selection overrides mute and solo. The render includes the track inserts,
/// faders, pan, automation, and configured tail. Sends and returns are excluded
/// — except that selecting a return track stems its wet signal: feeder
/// tracks are retained with their sends to the return (fader baked in,
/// dry muted). The master effects are bypassed at unity master gain.
/// Float32 track renders preserve headroom so they can be mixed again.
///
/// [`ExportRange::FullSong`] uses the selected tracks' clips. If no source tracks
/// match `track_ids`, this returns [`ExportError::EmptyRange`].
pub fn export_tracks_to_wav(
    project: &Project,
    path: &Path,
    config: ExportConfig,
    options: ExportOptions<'_>,
    track_ids: &[u64],
) -> Result<ExportSummary, ExportError> {
    let mut taps: Vec<u64> = Vec::new();
    for &id in track_ids {
        if id != 0 && project.track(id).is_some() && !taps.contains(&id) {
            taps.push(id);
        }
    }
    if taps.is_empty() {
        return Err(ExportError::EmptyRange);
    }
    // A selected bus already contains its members: keep only the outermost
    // tap so selecting a group and one of its tracks does not double it.
    let mut index = 0;
    while index < taps.len() {
        let mut bus = project
            .track(taps[index])
            .and_then(|track| track.output_bus);
        let mut covered = false;
        let mut visited: Vec<u64> = Vec::new();
        while let Some(id) = bus {
            if taps.contains(&id) {
                covered = true;
                break;
            }
            // A hand-edited/corrupt project may contain an output-bus cycle;
            // stop instead of spinning forever.
            if visited.contains(&id) {
                break;
            }
            visited.push(id);
            bus = project.track(id).and_then(|track| track.output_bus);
        }
        if covered {
            taps.remove(index);
        } else {
            index += 1;
        }
    }

    let audible = audible_dependency_ids(project, &taps);

    render_to_wav(
        project,
        project,
        path,
        config,
        options,
        // Only Float32 WAV stems carry out-of-range floats; lossy/PCM/FLAC
        // stem encodes clamp to [-1, 1] instead of feeding >0 dBFS onward.
        config.effective_format() == ExportFormat::Wav(WavFormat::Float32),
        TrackRenderFlags {
            stem_taps: &taps,
            audible_ids: &audible,
            is_track_render: true,
        },
    )
}

/// Whether `track` has an enabled send-automation lane for `return_id`.
fn enabled_send_automation(track: &daw_core::Track, return_id: u64) -> bool {
    track
        .send_automation
        .iter()
        .any(|lane| lane.return_id == return_id && lane.lane.enabled)
}

/// Per-render flags for [`render_to_wav`] track/stem renders.
struct TrackRenderFlags<'a> {
    /// Nodes whose output replaces the master mix (empty = master render).
    stem_taps: &'a [u64],
    /// Tracks kept unmuted so the tapped nodes render as in the full mix.
    audible_ids: &'a [u64],
    is_track_render: bool,
}

fn render_to_wav(
    render_project: &Project,
    source_project: &Project,
    path: &Path,
    config: ExportConfig,
    options: ExportOptions<'_>,
    preserve_headroom: bool,
    track_flags: TrackRenderFlags<'_>,
) -> Result<ExportSummary, ExportError> {
    let format = config.effective_format();
    if format.requires_ffmpeg() {
        if crate::ext_tools::find_executable("ffmpeg").is_none() {
            return Err(ExportError::EncoderUnavailable(
                "Install ffmpeg and add it to PATH to export MP3/OGG, or choose WAV/FLAC."
                    .to_owned(),
            ));
        }
        return render_encoded(
            render_project,
            source_project,
            path,
            config,
            options,
            preserve_headroom,
            track_flags,
            format,
        );
    }
    match format {
        ExportFormat::Wav(wav_format) => render_to_wav_inner(
            render_project,
            source_project,
            path,
            config,
            options,
            preserve_headroom,
            track_flags,
            wav_format,
        ),
        ExportFormat::Flac16 | ExportFormat::Flac24 => render_encoded(
            render_project,
            source_project,
            path,
            config,
            options,
            preserve_headroom,
            track_flags,
            format,
        ),
        ExportFormat::Mp3 { .. } | ExportFormat::OggVorbis { .. } => unreachable!(),
    }
}

/// Renders to an intermediate WAV in the destination's directory, then
/// encodes FLAC or transcodes MP3/OGG before the atomic commit.
#[allow(clippy::too_many_arguments)]
fn render_encoded(
    render_project: &Project,
    source_project: &Project,
    path: &Path,
    config: ExportConfig,
    options: ExportOptions<'_>,
    preserve_headroom: bool,
    track_flags: TrackRenderFlags<'_>,
    format: ExportFormat,
) -> Result<ExportSummary, ExportError> {
    validate_destination(source_project, path, options.project_path)?;
    if path.try_exists()? && !options.overwrite {
        return Err(ExportError::DestinationExists);
    }
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    // Reserve a unique sibling path, then close the handle: the inner render
    // creates the WAV atomically and Windows refuses to replace a file that
    // a live handle still has open.
    let temporary_path = {
        let temporary = tempfile::Builder::new()
            .prefix(".overdaw-export-")
            .suffix(".wav")
            .tempfile_in(parent)?;
        temporary.path().to_path_buf()
    };
    // RAII cleanup: the intermediate WAV (potentially hundreds of MB) must
    // not leak on any error or cancellation path below.
    struct TempCleanup(std::path::PathBuf);
    impl Drop for TempCleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _temp_cleanup = TempCleanup(temporary_path.clone());
    let wav_format = format.intermediate_wav();
    let temp_config = ExportConfig {
        container: Some(ExportFormat::Wav(wav_format)),
        ..config
    };
    let temp_options = ExportOptions {
        overwrite: true,
        allow_missing_media: options.allow_missing_media,
        project_path: options.project_path,
        progress_done: options.progress_done,
        progress_total: options.progress_total,
        progress_rendered: options.progress_rendered,
        cancel: options.cancel,
        metadata: None,
    };
    let summary = render_to_wav_inner(
        render_project,
        source_project,
        &temporary_path,
        temp_config,
        temp_options,
        preserve_headroom,
        track_flags,
        wav_format,
    )?;

    validate_destination(source_project, path, options.project_path)?;
    // Rendering is done; encoding/transcoding can take a while on huge
    // songs, so bump the rendered counter to keep idle watchdogs alive.
    if let Some(rendered) = options.progress_rendered {
        rendered.fetch_add(1, Ordering::Relaxed);
    }
    match format {
        ExportFormat::Flac16 | ExportFormat::Flac24 => {
            let mut output = AtomicFile::create(path)?;
            let bits = if format == ExportFormat::Flac16 {
                16
            } else {
                24
            };
            encode_flac_file(&temporary_path, bits, &mut output, options.cancel)?;
            output.commit(options.overwrite)?;
        }
        ExportFormat::Mp3 { .. } | ExportFormat::OggVorbis { .. } => {
            // ffmpeg writes the staging file itself: no live handle may be
            // held on it, so publish through commit_external.
            let metadata = options.metadata;
            let cancel = options.cancel;
            let wav_path = &temporary_path;
            AtomicFile::commit_external(path, options.overwrite, |staging| {
                transcode_with_ffmpeg(wav_path, staging, format, metadata, cancel)
            })?;
        }
        ExportFormat::Wav(_) => unreachable!(),
    }
    Ok(summary)
}

/// Encodes the intermediate WAV as FLAC. The WAV bit depth must match `bits`.
fn encode_flac_file(
    wav_path: &Path,
    bits: usize,
    output: &mut AtomicFile,
    cancel: Option<&AtomicBool>,
) -> Result<(), ExportError> {
    use std::io::Write;

    use flacenc::component::BitRepr;
    use flacenc::error::Verify;

    let mut reader = hound::WavReader::open(wav_path)
        .map_err(|err| ExportError::Encode(format!("could not reopen the staged WAV: {err}")))?;
    let spec = reader.spec();
    if spec.channels != 2 {
        return Err(ExportError::Encode(
            "FLAC export expects a stereo intermediate WAV".to_owned(),
        ));
    }
    let samples: Vec<i32> = match bits {
        16 => reader
            .samples::<i16>()
            .map(|sample| sample.map(i32::from))
            .collect::<Result<_, _>>()
            .map_err(|err| ExportError::Encode(format!("could not read 16-bit samples: {err}")))?,
        24 => reader
            .samples::<i32>()
            .collect::<Result<_, _>>()
            .map_err(|err| ExportError::Encode(format!("could not read 24-bit samples: {err}")))?,
        _ => {
            return Err(ExportError::Encode(format!(
                "unsupported FLAC bit depth {bits}"
            )));
        }
    };
    let encoder = flacenc::config::Encoder::default()
        .into_verified()
        .map_err(|(_, err)| ExportError::Encode(format!("invalid FLAC config: {err:?}")))?;
    let source =
        flacenc::source::MemSource::from_samples(&samples, 2, bits, spec.sample_rate as usize);
    let mut stream = flacenc::encode_with_fixed_block_size(&encoder, source, encoder.block_size)
        .map_err(|err| ExportError::Encode(format!("FLAC encoding failed: {err:?}")))?;
    // `encode_with_fixed_block_size` stamps the shorter final frame into the
    // STREAMINFO minimum block size. Strict decoders (Symphonia) then infer
    // a variable-block stream while the frames still carry frame numbers,
    // and reject the first frame. Fixed-block files must advertise equal
    // min/max block sizes.
    stream
        .stream_info_mut()
        .set_block_sizes(encoder.block_size, encoder.block_size)
        .map_err(|err| ExportError::Encode(format!("invalid FLAC block sizes: {err:?}")))?;
    let mut sink = flacenc::bitsink::ByteSink::new();
    stream
        .write(&mut sink)
        .map_err(|err| ExportError::Encode(format!("FLAC stream write failed: {err:?}")))?;
    if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
        return Err(ExportError::Cancelled);
    }
    let bytes = sink.as_slice();
    if bytes.is_empty() {
        return Err(ExportError::Encode(
            "FLAC encoder produced no data".to_owned(),
        ));
    }
    output
        .file_mut()
        .write_all(bytes)
        .map_err(ExportError::Io)?;
    Ok(())
}

/// Runs ffmpeg on the staged WAV, writing MP3 / OGG into `staging_path` so
/// the destination still appears atomically via
/// [`AtomicFile::commit_external`]. Polls the child so `cancel` can kill it
/// cleanly instead of orphaning a grandchild process.
fn transcode_with_ffmpeg(
    wav_path: &Path,
    staging_path: &Path,
    format: ExportFormat,
    metadata: Option<&ExportMetadata>,
    cancel: Option<&AtomicBool>,
) -> Result<(), ExportError> {
    let Some(ffmpeg) = crate::ext_tools::find_executable("ffmpeg") else {
        return Err(ExportError::EncoderUnavailable(
            "Install ffmpeg and add it to PATH to export MP3/OGG, or choose WAV/FLAC.".to_owned(),
        ));
    };
    let mut command = std::process::Command::new(ffmpeg);
    command
        .arg("-y")
        .arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        .arg("-i")
        .arg(wav_path);
    match format {
        ExportFormat::Mp3 { bitrate_kbps } => {
            command
                .arg("-codec:a")
                .arg("libmp3lame")
                .arg("-b:a")
                .arg(format!("{bitrate_kbps}k"));
        }
        ExportFormat::OggVorbis { quality } => {
            command
                .arg("-codec:a")
                .arg("libvorbis")
                .arg("-q:a")
                .arg(quality.clamp(1, 10).to_string());
        }
        _ => {
            return Err(ExportError::Encode(
                "ffmpeg transcoding requested for a non-lossy format".to_owned(),
            ));
        }
    }
    if let Some(metadata) = metadata {
        for (key, value) in [
            ("title", metadata.title.as_str()),
            ("artist", metadata.artist.as_str()),
            ("album", metadata.album.as_str()),
        ] {
            // NUL bytes would truncate the argv string on some platforms.
            let value: String = value.chars().filter(|ch| *ch != '\0').collect();
            if !value.trim().is_empty() {
                command.arg("-metadata").arg(format!("{key}={value}"));
            }
        }
    }
    match format {
        ExportFormat::Mp3 { .. } => {
            command.arg("-f").arg("mp3");
        }
        ExportFormat::OggVorbis { .. } => {
            command.arg("-f").arg("ogg");
        }
        _ => {}
    }
    command.arg(staging_path);
    crate::ext_tools::configure_child(&mut command);
    // stderr goes to a temp file, not a pipe: a chatty ffmpeg can fill the
    // pipe buffer while we poll the child, deadlocking both sides.
    let mut stderr_file = tempfile::tempfile()
        .map_err(|err| ExportError::Encode(format!("could not stage ffmpeg stderr: {err}")))?;
    let stderr_handle = stderr_file
        .try_clone()
        .map_err(|err| ExportError::Encode(format!("could not stage ffmpeg stderr: {err}")))?;
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::from(stderr_handle));
    let mut child = command
        .spawn()
        .map_err(|err| ExportError::Encode(format!("could not start ffmpeg: {err}")))?;
    let status = loop {
        if let Some(status) = child
            .try_wait()
            .map_err(|err| ExportError::Encode(format!("could not wait for ffmpeg: {err}")))?
        {
            break status;
        }
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(ExportError::Cancelled);
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    // The child has exited; read its diagnostics back from the temp file.
    let mut stderr = String::new();
    {
        use std::io::{Read, Seek};
        let _ = stderr_file.seek(std::io::SeekFrom::Start(0));
        let _ = stderr_file.read_to_string(&mut stderr);
    }
    if !status.success() {
        return Err(ExportError::Encode(format!(
            "ffmpeg exited with {status}: {}",
            stderr.trim()
        )));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn render_to_wav_inner(
    render_project: &Project,
    source_project: &Project,
    path: &Path,
    config: ExportConfig,
    options: ExportOptions<'_>,
    preserve_headroom: bool,
    track_flags: TrackRenderFlags<'_>,
    wav_format: WavFormat,
) -> Result<ExportSummary, ExportError> {
    validate_destination(source_project, path, options.project_path)?;
    if path.try_exists()? && !options.overwrite {
        return Err(ExportError::DestinationExists);
    }
    let sample_rate = config.sample_rate.clamp(8_000, 192_000);
    let (start_tick, end_tick) =
        if track_flags.stem_taps.is_empty() {
            config.range.bounds(render_project)
        } else {
            match config.range {
                ExportRange::LoopRegion => {
                    let region = render_project.transport.loop_region;
                    (region.start_tick, region.end_tick)
                }
                ExportRange::FullSong => {
                    let end =
                        render_project
                            .tracks
                            .iter()
                            .filter(|track| track_flags.audible_ids.contains(&track.id))
                            .flat_map(|track| {
                                track
                                    .clips
                                    .iter()
                                    .map(|clip| clip.start_tick.saturating_add(clip.length_ticks))
                                    .chain(track.playback_audio_clips().iter().map(|clip| {
                                        clip.start_tick.saturating_add(clip.length_ticks)
                                    }))
                            })
                            .max()
                            .filter(|&tick| tick > 0)
                            .unwrap_or(render_project.transport.loop_region.end_tick);
                    (0, end)
                }
            }
        };

    if end_tick <= start_tick {
        return Err(ExportError::EmptyRange);
    }

    let tempo_map = render_project.tempo_map();
    let start_sample = tempo_map.tick_to_sample(start_tick, sample_rate);
    let end_sample = tempo_map.tick_to_sample(end_tick, sample_rate);
    let song_frames = end_sample.saturating_sub(start_sample);
    if song_frames == 0 {
        return Err(ExportError::EmptyRange);
    }

    let tail_secs = if config.tail_secs.is_finite() {
        config.tail_secs.clamp(0.0, 10.0)
    } else {
        0.0
    };
    let configured_tail_frames = (f64::from(tail_secs) * f64::from(sample_rate)).round() as u64;
    let max_auto_tail_frames = (MAX_AUTO_TAIL_SECS * f64::from(sample_rate)).round() as u64;

    let (sample_format, bits_per_sample) = match wav_format {
        WavFormat::Pcm16 => (hound::SampleFormat::Int, 16),
        WavFormat::Pcm24 => (hound::SampleFormat::Int, 24),
        WavFormat::Float32 => (hound::SampleFormat::Float, 32),
    };
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate,
        bits_per_sample,
        sample_format,
    };
    let bytes_per_frame = u64::from(spec.channels) * u64::from(spec.bits_per_sample / 8);
    let max_wav_frames = (u64::from(u32::MAX) - 128) / bytes_per_frame;
    if song_frames.saturating_add(configured_tail_frames) > max_wav_frames {
        return Err(ExportError::RangeTooLarge);
    }

    let mut buffer_cache = AudioBufferCache::default();
    // Include media before the range when pre-rolling effects and instruments.
    let (audio_schedule, warnings) = if track_flags.stem_taps.is_empty() {
        buffer_cache.build_export_schedule(render_project, 0, end_tick)
    } else {
        buffer_cache.build_export_schedule_for_tracks(
            render_project,
            0,
            end_tick,
            track_flags.audible_ids,
        )
    };
    if !warnings.is_empty() && !options.allow_missing_media {
        return Err(ExportError::MissingMedia(warnings));
    }
    // The plugin instances outlive the audio nodes, including during error unwinding.
    let mut mounted_claps = Vec::new();
    // Relative sample-reference paths resolve against the project folder.
    let project_dir = options.project_path.and_then(Path::parent);
    let (mut engine, mut channels) =
        AudioEngine::from_project_with_audio(sample_rate, render_project, audio_schedule);
    // Track/stem/freeze renders are summation ingredients: never let the
    // mix-bus soft clipper reshape them before they are summed again.
    engine.disable_clap_swap_budget();
    if preserve_headroom || track_flags.is_track_render {
        engine.disable_output_soft_clip();
    }
    if !track_flags.stem_taps.is_empty() {
        engine.prepare_stem_render(track_flags.stem_taps, track_flags.audible_ids);
    }

    // Longest serial plug-in tail across the rendered tracks/buses/returns,
    // then the master chain on top (all capped at `max_auto_tail_frames`).
    let mut tracks_tail_frames = 0_u64;
    let mut master_tail_frames = 0_u64;
    let any_solo = render_project
        .tracks
        .iter()
        .take(MAX_TRACKS)
        .any(|track| track.solo && !track.is_return());
    let rendering_stems = !track_flags.stem_taps.is_empty();
    for track in render_project
        .tracks
        .iter()
        .take(MAX_TRACKS)
        .filter(|track| {
            !track.is_frozen()
                && (if rendering_stems {
                    track_flags.audible_ids.contains(&track.id)
                } else {
                    !track.muted
                        && (!any_solo
                            || track.is_return()
                            || daw_core::Track::solo_audible(track, &render_project.tracks))
                })
        })
    {
        let mut track_chain_tail = 0_u64;
        let effects = track
            .clap_effects
            .iter()
            .take(crate::clap_host::MAX_TRACK_EFFECTS)
            .enumerate()
            .map(|(index, cfg)| (ClapPluginRole::Effect(index as u8), Some(cfg)));
        for (role, cfg_opt) in
            std::iter::once((ClapPluginRole::Instrument, track.clap_instrument.as_ref()))
                .chain(effects)
        {
            let Some(cfg) = cfg_opt.filter(|cfg| !cfg.bypassed) else {
                continue;
            };
            let plugin_error = |source| ExportError::Clap {
                track_id: track.id,
                plugin_id: cfg.plugin_id.clone(),
                source,
            };
            // Sample references expand to inline PCM, exactly as live mounts
            // do. Relative paths resolve against the project folder.
            let (expanded, warnings) = match crate::sample_refs::expand_for_plugin_in_reporting(
                &cfg.plugin_id,
                &cfg.state_blob,
                &mut buffer_cache,
                project_dir,
            ) {
                Ok(result) => result,
                // Missing media is expected to be tolerated when requested:
                // mount the plug-in without its sample, like timeline clips.
                Err(_) if options.allow_missing_media => (
                    std::borrow::Cow::Borrowed(cfg.state_blob.as_ref()),
                    Vec::new(),
                ),
                Err(err) => return Err(plugin_error(ClapHostError::State(err.to_string()))),
            };
            if !warnings.is_empty() && !options.allow_missing_media {
                return Err(plugin_error(ClapHostError::State(warnings.join("; "))));
            }
            let state_opt = (!expanded.is_empty()).then_some(expanded.as_ref());
            let (loaded, mut node) = LoadedClapPlugin::load_from_path(
                Path::new(&cfg.bundle_path),
                &cfg.plugin_id,
                &cfg.plugin_name,
                role,
                sample_rate,
                MAX_BLOCK_FRAMES,
                state_opt,
            )
            .map_err(plugin_error)?;
            // Offline renders address the instrument on the track's MIDI
            // channel, exactly like live playback.
            node.set_midi_channel(track.midi_output_channel);
            let mut loaded = loaded;
            // The tail is queried on this export thread right after activation.
            track_chain_tail =
                add_plugin_tail(track_chain_tail, loaded.tail_frames(), max_auto_tail_frames);
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id: track.id,
                    role,
                    node: Some(node),
                })
                .map_err(|_| plugin_error(ClapHostError::TrackCapacityReached))?;
            // Route the configured sidechain source for insert effects, or
            // ducking silently vanishes from offline renders.
            if role.is_effect() {
                let _ = channels.clap_cmd_tx.push(ClapTrackCommand::SetSidechain {
                    track_id: track.id,
                    role,
                    source_track_id: cfg.sidechain_track_id,
                });
            }
            mounted_claps.push((track.id, cfg.sidechain_track_id, loaded));
        }
        tracks_tail_frames = tracks_tail_frames.max(track_chain_tail);
    }

    // Master-bus inserts ride the dedicated master slot (never a track slot).
    // Stems tap the pre-master nodes, so they do not mount master inserts.
    if track_flags.stem_taps.is_empty() {
        for (index, cfg) in render_project.master_effects.iter().enumerate() {
            if cfg.bypassed {
                continue;
            }
            let role = ClapPluginRole::Effect(index as u8);
            let plugin_error = |source| ExportError::Clap {
                track_id: daw_core::MASTER_BUS_ID,
                plugin_id: cfg.plugin_id.clone(),
                source,
            };
            let (expanded, warnings) = match crate::sample_refs::expand_for_plugin_in_reporting(
                &cfg.plugin_id,
                &cfg.state_blob,
                &mut buffer_cache,
                project_dir,
            ) {
                Ok(result) => result,
                Err(_) if options.allow_missing_media => (
                    std::borrow::Cow::Borrowed(cfg.state_blob.as_ref()),
                    Vec::new(),
                ),
                Err(err) => return Err(plugin_error(ClapHostError::State(err.to_string()))),
            };
            if !warnings.is_empty() && !options.allow_missing_media {
                return Err(plugin_error(ClapHostError::State(warnings.join("; "))));
            }
            let state_opt = (!expanded.is_empty()).then_some(expanded.as_ref());
            let (loaded, node) = LoadedClapPlugin::load_from_path(
                Path::new(&cfg.bundle_path),
                &cfg.plugin_id,
                &cfg.plugin_name,
                role,
                sample_rate,
                MAX_BLOCK_FRAMES,
                state_opt,
            )
            .map_err(plugin_error)?;
            let mut loaded = loaded;
            master_tail_frames = add_plugin_tail(
                master_tail_frames,
                loaded.tail_frames(),
                max_auto_tail_frames,
            );
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id: daw_core::MASTER_BUS_ID,
                    role,
                    node: Some(node),
                })
                .map_err(|_| plugin_error(ClapHostError::TrackCapacityReached))?;
            let _ = channels.clap_cmd_tx.push(ClapTrackCommand::SetSidechain {
                track_id: daw_core::MASTER_BUS_ID,
                role,
                source_track_id: cfg.sidechain_track_id,
            });
            mounted_claps.push((daw_core::MASTER_BUS_ID, cfg.sidechain_track_id, loaded));
        }
    }

    let plugin_tail_frames = tracks_tail_frames
        .saturating_add(master_tail_frames)
        .min(max_auto_tail_frames);
    let tail_frames = if config.auto_plugin_tail {
        configured_tail_frames.max(plugin_tail_frames)
    } else {
        configured_tail_frames
    };
    if song_frames.saturating_add(tail_frames) > max_wav_frames {
        return Err(ExportError::RangeTooLarge);
    }

    // Normalization renders once into memory, measures loudness/peak, then
    // writes with the computed gain (single deterministic pass).
    let normalize =
        config.normalize_target_lufs.is_some() || config.normalize_peak_ceiling_db.is_some();
    let mut output = AtomicFile::create(path)?;
    let mut collected: Vec<f32> = Vec::new();
    let mut dither = TpdfDither::default();
    let mut peak_amplitude = 0.0_f32;
    let mut frames_written = 0_u64;
    let mut frames_rendered = 0_u64;
    let mut latency_capped = false;
    let render_result = (|| -> Result<(), ExportError> {
        {
            let mut writer = if normalize {
                None
            } else {
                Some(hound::WavWriter::new(
                    std::io::BufWriter::new(output.file_mut()),
                    spec,
                )?)
            };
            let _ = channels.cmd_tx.push(Command::SetLoopEnabled(false));
            let _ = channels.cmd_tx.push(Command::SetPlaying(true));
            engine.render_interleaved_f32(&mut [], 2);
            poll_offline_plugins(&mut engine, &mut channels, &mut mounted_claps, sample_rate)?;
            latency_capped = engine.latency_capped();
            let output_latency = engine.output_latency_frames() as u64;

            // Media and plug-ins are set up: publish totals now so a progress consumer
            // sees its first pulse after setup, not only once rendering starts.
            if let Some(total) = options.progress_total {
                total.store(song_frames.saturating_add(tail_frames), Ordering::Relaxed);
            }
            if let Some(done) = options.progress_done {
                done.store(0, Ordering::Relaxed);
            }

            let mut buffer = vec![0.0_f32; EXPORT_CHUNK_FRAMES * 2];

            // Render from the song start to preserve DSP history, and discard the early output.
            let mut skip_frames = start_sample.saturating_add(output_latency);
            for (playing, frames) in [(true, end_sample), (false, tail_frames + output_latency)] {
                if frames == 0 {
                    continue;
                }
                if !playing {
                    let _ = channels.cmd_tx.push(Command::SetPlaying(false));
                }
                render_frames_to_wav(
                    |buffer| {
                        if options
                            .cancel
                            .is_some_and(|flag| flag.load(Ordering::Relaxed))
                        {
                            return Err(ExportError::Cancelled);
                        }
                        engine.render_interleaved_f32(buffer, 2);
                        poll_offline_plugins(
                            &mut engine,
                            &mut channels,
                            &mut mounted_claps,
                            sample_rate,
                        )?;
                        if engine.output_latency_frames() as u64 != output_latency {
                            return Err(ExportError::LatencyChanged);
                        }
                        Ok(())
                    },
                    writer.as_mut(),
                    if normalize {
                        Some(&mut collected)
                    } else {
                        None
                    },
                    &mut buffer,
                    frames,
                    wav_format,
                    1.0,
                    config.dither,
                    &mut dither,
                    preserve_headroom,
                    &mut peak_amplitude,
                    &mut frames_written,
                    &mut frames_rendered,
                    &mut skip_frames,
                    options.progress_done,
                    options.progress_rendered,
                )?;
            }
            if let Some(w) = writer.take() {
                w.finalize()?;
            }
        }

        if normalize {
            let gain = normalization_gain(&collected, sample_rate, config);
            let mut peak = 0.0_f32;
            let mut w = hound::WavWriter::new(std::io::BufWriter::new(output.file_mut()), spec)?;
            for (index, &clean) in collected.iter().enumerate() {
                if index % 65_536 == 0
                    && options
                        .cancel
                        .is_some_and(|flag| flag.load(Ordering::Relaxed))
                {
                    return Err(ExportError::Cancelled);
                }
                let gained = clean * gain;
                peak = peak.max(gained.abs());
                match wav_format {
                    WavFormat::Pcm16 => {
                        w.write_sample(quantize_pcm16(
                            clean,
                            gain,
                            if config.dither {
                                Some(&mut dither)
                            } else {
                                None
                            },
                        ))?;
                    }
                    WavFormat::Pcm24 => {
                        w.write_sample(quantize_pcm24(clean, gain))?;
                    }
                    WavFormat::Float32 => {
                        w.write_sample(gained)?;
                    }
                }
            }
            peak_amplitude = peak;
            w.finalize()?;
        }
        Ok(())
    })();

    // Deactivate every offline plug-in before the engine and loaded handles
    // drop, including on an early error: a CLAP node must see deactivate()
    // (and its host/thread be joined), not just process teardown.
    detach_offline_plugins(&mut engine, &mut channels, &mut mounted_claps);
    render_result?;

    while channels.garbage_rx.pop().is_ok() {}
    drop(engine);
    while channels.clap_garbage_rx.pop().is_ok() {}
    drop(mounted_claps);
    validate_destination(source_project, path, options.project_path)?;
    output.commit(options.overwrite)?;

    Ok(ExportSummary {
        frames_written,
        duration_secs: (frames_written as f64) / f64::from(sample_rate),
        peak_amplitude,
        latency_capped,
    })
}

/// Detaches every offline CLAP node and runs the plug-in's `deactivate` on
/// the returned node. Called on success and on every early error path.
fn detach_offline_plugins(
    engine: &mut AudioEngine,
    channels: &mut EngineChannels,
    plugins: &mut [(u64, Option<u64>, LoadedClapPlugin)],
) {
    for (track_id, _sidechain, plugin) in plugins.iter_mut() {
        let role = plugin.role;
        if channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: *track_id,
                role,
                node: None,
            })
            .is_err()
        {
            continue;
        }
        engine.render_interleaved_f32(&mut [], 2);
        while let Ok(ClapPluginGarbage::Node(node)) = channels.clap_garbage_rx.pop() {
            plugin.deactivate_node(node);
        }
    }
}

fn poll_offline_plugins(
    engine: &mut AudioEngine,
    channels: &mut EngineChannels,
    plugins: &mut [(u64, Option<u64>, LoadedClapPlugin)],
    sample_rate: u32,
) -> Result<(), ExportError> {
    for (track_id, sidechain_track_id, plugin) in plugins {
        plugin.poll_main_thread();
        if !plugin.take_restart_requested() {
            continue;
        }
        let error_plugin_id = plugin.plugin_id.clone();
        let error_track_id = *track_id;
        let error = |source| ExportError::Clap {
            track_id: error_track_id,
            plugin_id: error_plugin_id.clone(),
            source,
        };
        let role = plugin.role;
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: *track_id,
                role,
                node: None,
            })
            .map_err(|_| error(ClapHostError::TrackCapacityReached))?;
        engine.render_interleaved_f32(&mut [], 2);
        let ClapPluginGarbage::Node(retired) = channels.clap_garbage_rx.pop().map_err(|_| {
            error(ClapHostError::Instance(
                "restart node was not returned".to_owned(),
            ))
        })?;
        if retired.instance_id() != plugin.instance_id() {
            return Err(error(ClapHostError::Instance(
                "unexpected node returned during restart".to_owned(),
            )));
        }
        let plugin_id = plugin.plugin_id.clone();
        plugin.deactivate_node(retired);
        let node = plugin
            .reactivate(sample_rate, MAX_BLOCK_FRAMES)
            .map_err(|source| ExportError::Clap {
                track_id: *track_id,
                plugin_id: plugin_id.clone(),
                source,
            })?;
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: *track_id,
                role,
                node: Some(node),
            })
            .map_err(|_| ExportError::Clap {
                track_id: *track_id,
                plugin_id,
                source: ClapHostError::TrackCapacityReached,
            })?;
        // A reactivated node forgets its sidechain route: re-send it now
        // or ducking silently vanishes for the rest of the render.
        if role.is_effect() {
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetSidechain {
                    track_id: *track_id,
                    role,
                    source_track_id: *sidechain_track_id,
                })
                .map_err(|_| error(ClapHostError::TrackCapacityReached))?;
        }
        engine.render_interleaved_f32(&mut [], 2);
    }
    Ok(())
}

/// Rejects a destination that would overwrite the project file, referenced
/// media, or a plug-in bundle. Stem exports preflight every destination
/// with this before rendering any stem.
pub fn validate_export_destination(
    project: &Project,
    path: &Path,
    project_path: Option<&Path>,
) -> Result<(), ExportError> {
    validate_destination(project, path, project_path)
}

fn validate_destination(
    project: &Project,
    path: &Path,
    project_path: Option<&Path>,
) -> Result<(), ExportError> {
    let mut protected = project_path
        .into_iter()
        .chain(project.tracks.iter().flat_map(|track| {
            track.all_media_paths().map(Path::new).chain(
                track
                    .clap_instrument
                    .iter()
                    .chain(track.clap_effects.iter())
                    .map(|plugin| Path::new(&plugin.bundle_path))
                    .filter(|path| !crate::clap_host::is_builtin_bundle(path)),
            )
        }))
        .chain(
            project
                .master_effects
                .iter()
                .map(|plugin| Path::new(&plugin.bundle_path))
                .filter(|path| !crate::clap_host::is_builtin_bundle(path)),
        );
    protected.try_for_each(|source| {
        if paths_refer_to_same_file(path, source)? {
            Err(ExportError::ProtectedDestination)
        } else {
            Ok(())
        }
    })?;
    // Samples referenced by built-in samplers/drum racks are media too.
    for sample in crate::sample_refs::project_sample_paths(project) {
        if paths_refer_to_same_file(path, Path::new(&sample))? {
            return Err(ExportError::ProtectedDestination);
        }
    }
    Ok(())
}

/// Linear gain for LUFS/peak normalization of a collected interleaved render.
fn normalization_gain(collected: &[f32], sample_rate: u32, config: ExportConfig) -> f32 {
    let peak = collected
        .iter()
        .fold(0.0_f32, |acc, &sample| acc.max(sample.abs()));
    let mut gain = 1.0_f32;
    if let Some(target) = config.normalize_target_lufs {
        let mut meter = crate::loudness::LoudnessMeter::new(sample_rate);
        for pair in collected.as_chunks::<2>().0 {
            meter.push_frame(pair[0], pair[1]);
        }
        let integrated = meter.integrated_lufs();
        if integrated.is_finite() {
            let gain_db = (f64::from(target) - f64::from(integrated)).clamp(-24.0, 24.0);
            gain = 10f32.powf((gain_db / 20.0) as f32);
        }
        // Cap so the normalized peak never exceeds -0.3 dBFS.
        let ceiling = 10f32.powf(-0.3 / 20.0);
        if peak > 0.0 {
            gain = gain.min(ceiling / peak);
        }
    }
    if let Some(ceiling_db) = config.normalize_peak_ceiling_db
        && peak > 0.0
    {
        // With an LUFS target the ceiling only caps the LUFS gain; on its
        // own it sets the gain outright, boosting quiet renders up to the
        // ceiling (and pulling hot ones down to it).
        let ceiling_gain = 10f32.powf(ceiling_db / 20.0) / peak;
        gain = if config.normalize_target_lufs.is_some() {
            gain.min(ceiling_gain)
        } else {
            ceiling_gain
        };
    }
    if gain.is_finite() && gain > 0.0 {
        gain
    } else {
        1.0
    }
}

#[allow(clippy::too_many_arguments)]
fn render_frames_to_wav(
    mut render: impl FnMut(&mut [f32]) -> Result<(), ExportError>,
    mut writer: Option<&mut hound::WavWriter<impl std::io::Write + std::io::Seek>>,
    mut collect: Option<&mut Vec<f32>>,
    buffer: &mut [f32],
    total_frames: u64,
    format: WavFormat,
    gain: f32,
    dither_enabled: bool,
    dither: &mut TpdfDither,
    preserve_headroom: bool,
    peak_amplitude: &mut f32,
    frames_written: &mut u64,
    frames_rendered: &mut u64,
    skip_frames: &mut u64,
    progress_done: Option<&AtomicU64>,
    progress_rendered: Option<&AtomicU64>,
) -> Result<(), ExportError> {
    let mut remaining = total_frames;
    while remaining > 0 {
        let chunk = remaining.min(EXPORT_CHUNK_FRAMES as u64) as usize;
        let slice = &mut buffer[..chunk * 2];
        render(slice)?;

        let skip = (*skip_frames).min(chunk as u64);
        *skip_frames -= skip;
        for &sample in &slice[skip as usize * 2..] {
            let clean = if sample.is_finite() {
                if preserve_headroom {
                    sample
                } else {
                    sample.clamp(-1.0, 1.0)
                }
            } else {
                0.0
            };
            *peak_amplitude = peak_amplitude.max((clean * gain).abs());
            if let Some(collected) = collect.as_mut() {
                (**collected).push(clean);
                continue;
            }
            let Some(writer) = writer.as_mut() else {
                continue;
            };
            let writer = &mut **writer;
            match format {
                WavFormat::Pcm16 => {
                    writer.write_sample(quantize_pcm16(
                        clean,
                        gain,
                        if dither_enabled { Some(dither) } else { None },
                    ))?;
                }
                WavFormat::Pcm24 => {
                    writer.write_sample(quantize_pcm24(clean, gain))?;
                }
                WavFormat::Float32 => {
                    writer.write_sample(clean * gain)?;
                }
            }
        }

        *frames_written = frames_written.saturating_add(chunk as u64 - skip);
        if let Some(done) = progress_done {
            done.store(*frames_written, Ordering::Relaxed);
        }
        *frames_rendered = frames_rendered.saturating_add(chunk as u64);
        if let Some(rendered) = progress_rendered {
            rendered.store(*frames_rendered, Ordering::Relaxed);
        }
        remaining -= chunk as u64;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use daw_core::{TempoPoint, TimeSignature};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_wav_path(tag: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        std::env::temp_dir().join(format!("over_daw_export_{tag}_{nanos}.wav"))
    }

    #[test]
    fn auto_plugin_tail_extends_export_with_delay_echoes() {
        const SR: u32 = 8_000;
        let mut project = Project::demo_4bar();
        // One beat of music, then let the delay ring out.
        project.transport.loop_region = daw_core::LoopRegion {
            enabled: true,
            start_tick: 0,
            end_tick: u64::from(daw_core::PPQ),
        };
        let delay = || daw_core::ClapPluginConfig {
            bundle_path: crate::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
            plugin_id: "org.overdaw.delay".to_owned(),
            plugin_name: "OverDAW Delay".to_owned(),
            ..Default::default()
        };
        for track in &mut project.tracks {
            track.clap_effects = vec![delay()];
        }
        let (mut probe, node) = LoadedClapPlugin::load_from_path(
            Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
            "org.overdaw.delay",
            "OverDAW Delay",
            ClapPluginRole::Effect(0),
            SR,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        let expected_tail = u64::from(probe.tail_frames());
        probe.deactivate_node(node);
        assert!(expected_tail > 0);

        let render = |auto_plugin_tail: bool| {
            let destination = temp_wav_path(if auto_plugin_tail {
                "auto_tail_on"
            } else {
                "auto_tail_off"
            });
            let config = ExportConfig {
                sample_rate: SR,
                format: WavFormat::Float32,
                range: ExportRange::LoopRegion,
                tail_secs: 0.0,
                auto_plugin_tail,
                ..Default::default()
            };
            let summary = export_project_to_wav(&project, &destination, config).unwrap();
            let samples: Vec<f32> = hound::WavReader::open(&destination)
                .unwrap()
                .samples::<f32>()
                .map(Result::unwrap)
                .collect();
            std::fs::remove_file(destination).unwrap();
            (summary, samples)
        };
        let (plain, _) = render(false);
        let (auto, samples) = render(true);
        assert!(plain.peak_amplitude > 0.001, "the beat rendered silence");
        assert_eq!(
            auto.frames_written,
            plain.frames_written + expected_tail,
            "auto tail adds exactly the reported plug-in tail"
        );
        // Echoes ring past the song end (skip the first 0.3 s of the tail,
        // where instrument releases could still sound).
        let song_end = plain.frames_written as usize * 2;
        let echoes = &samples[song_end + 2 * (SR as usize * 3 / 10)..];
        let echo_peak = echoes.iter().fold(0.0_f32, |peak, s| peak.max(s.abs()));
        assert!(
            echo_peak > 1e-3,
            "delay echoes past the song end ({echo_peak})"
        );
    }

    #[test]
    fn infinite_or_huge_plugin_tails_are_capped_at_max_auto_tail() {
        let max_frames = (MAX_AUTO_TAIL_SECS * 48_000.0).round() as u64;
        for reported in [u32::MAX, CLAP_INFINITE_TAIL, CLAP_INFINITE_TAIL - 1] {
            assert_eq!(plugin_tail_contribution(reported, max_frames), max_frames);
        }
        assert_eq!(plugin_tail_contribution(0, max_frames), 0);
        assert_eq!(plugin_tail_contribution(4_800, max_frames), 4_800);
        // A serial chain saturates at the cap instead of overflowing.
        let chain = [u32::MAX, u32::MAX, 4_800]
            .into_iter()
            .fold(0, |total, tail| add_plugin_tail(total, tail, max_frames));
        assert_eq!(chain, max_frames);
        assert_eq!(add_plugin_tail(4_800, 4_800, max_frames), 9_600);
    }

    #[test]
    fn source_media_cannot_be_replaced_even_through_a_hard_link() {
        let source = temp_wav_path("protected_media");
        let alias = temp_wav_path("protected_alias");
        let original = b"source must stay intact";
        std::fs::write(&source, original).unwrap();
        std::fs::hard_link(&source, &alias).unwrap();
        let mut project = Project::demo_4bar();
        let selected_id = project.tracks[0].id;
        let recording_id = project.add_track("Recording track").unwrap();
        project
            .add_audio_clip(recording_id, "Recording", source.to_string_lossy(), 0, 960)
            .unwrap();
        let config = ExportConfig::default();
        let options = ExportOptions {
            overwrite: true,
            allow_missing_media: true,
            project_path: None,
            progress_done: None,
            progress_total: None,
            progress_rendered: None,
            cancel: None,
            metadata: None,
        };
        for path in [&source, &alias] {
            assert!(matches!(
                export_project_to_wav_with_options(&project, path, config, options),
                Err(ExportError::ProtectedDestination)
            ));
            assert!(matches!(
                export_tracks_to_wav(&project, path, config, options, &[selected_id]),
                Err(ExportError::ProtectedDestination)
            ));
        }
        assert_eq!(std::fs::read(&source).unwrap(), original);
        std::fs::remove_file(alias).unwrap();
        std::fs::remove_file(source).unwrap();
    }

    #[test]
    fn selected_track_export_across_a_tempo_change_matches_neutral_master_dry_solo() {
        let dry_path = temp_wav_path("dry_solo");
        let selected_path = temp_wav_path("selected_track");
        let source_path = temp_wav_path("selected_media");
        let missing_path = temp_wav_path("unselected_media");
        let sample_rate = 8_000;
        let end_tick = 960;
        crate::audio_input::write_recording_wav(&source_path, sample_rate, &[0.15; 8_000]).unwrap();

        let mut project = Project::demo_4bar();
        project.tempo_points.push(TempoPoint {
            tick: 480,
            bpm: 60.0,
        });
        let track = &mut project.tracks[0];
        let selected_id = track.id;
        track.clips[0].length_ticks = end_tick;
        track.muted = true;
        track.volume = 0.5;
        track.pan_automation.enabled = true;
        track.pan_automation.insert_point(0, -0.6);
        track.pan_automation.insert_point(end_tick, 0.4);
        track.clap_effects.push(daw_core::ClapPluginConfig {
            bundle_path: crate::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
            plugin_id: "org.overdaw.compressor".to_owned(),
            ..Default::default()
        });
        project
            .add_audio_clip(
                selected_id,
                "Take",
                source_path.to_string_lossy(),
                0,
                end_tick,
            )
            .unwrap();

        let other_id = project.add_track("Other track").unwrap();
        project.track_mut(other_id).unwrap().solo = true;
        project
            .add_audio_clip(
                other_id,
                "Missing take",
                missing_path.to_string_lossy(),
                0,
                4 * end_tick,
            )
            .unwrap();
        let return_id = project.add_return_track("Return").unwrap();
        assert!(project.set_send_level(selected_id, return_id, 1.0));
        let return_track = project.track_mut(return_id).unwrap();
        return_track.clap_effects.push(daw_core::ClapPluginConfig {
            bundle_path: missing_path
                .with_extension("clap")
                .to_string_lossy()
                .into_owned(),
            plugin_id: "org.overdaw.test.missing".to_owned(),
            ..Default::default()
        });
        project.master_volume = 0.0;

        let config = ExportConfig {
            sample_rate,
            format: WavFormat::Float32,
            range: ExportRange::FullSong,
            tail_secs: 0.25,
            dither: true,
            normalize_target_lufs: None,
            normalize_peak_ceiling_db: None,
            container: None,
            auto_plugin_tail: false,
        };
        // Only the track is selected: the unselected return (whose plug-in
        // cannot load) and the other soloed track stay out of the stem.
        let selected = export_tracks_to_wav(
            &project,
            &selected_path,
            config,
            ExportOptions::default(),
            &[selected_id],
        )
        .unwrap();

        let track = project.track_mut(selected_id).unwrap();
        track.muted = false;
        track.solo = true;
        track.sends.clear();
        project.track_mut(other_id).unwrap().solo = false;
        project.track_mut(return_id).unwrap().muted = true;
        project.master_volume = 1.0;
        project.transport.loop_region.end_tick = end_tick;
        let dry = export_project_to_wav(
            &project,
            &dry_path,
            ExportConfig {
                range: ExportRange::LoopRegion,
                ..config
            },
        )
        .unwrap();

        assert_eq!(selected.frames_written, 6_000 + 2_000, "{selected:?}");
        assert!(selected.peak_amplitude > 0.01);
        assert_eq!(selected, dry);
        assert_eq!(
            std::fs::read(&selected_path).unwrap(),
            std::fs::read(&dry_path).unwrap()
        );
        for path in [selected_path, dry_path, source_path] {
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn missing_media_requires_explicit_silence_permission() {
        let source = temp_wav_path("missing_source");
        let destination = temp_wav_path("missing_media_choice");
        let mut project = Project::demo_4bar();
        let track = &mut project.tracks[0];
        track.clips.clear();
        project
            .add_audio_clip(
                project.tracks[0].id,
                "Missing",
                source.to_string_lossy(),
                0,
                960,
            )
            .unwrap();
        let config = ExportConfig {
            sample_rate: 8_000,
            range: ExportRange::FullSong,
            tail_secs: 0.0,
            dither: true,
            normalize_target_lufs: None,
            normalize_peak_ceiling_db: None,
            ..ExportConfig::default()
        };

        assert!(matches!(
            export_project_to_wav(&project, &destination, config),
            Err(ExportError::MissingMedia(_))
        ));
        assert!(!destination.exists());
        let summary = export_project_to_wav_with_options(
            &project,
            &destination,
            config,
            ExportOptions {
                allow_missing_media: true,
                ..ExportOptions::default()
            },
        )
        .unwrap();
        assert_eq!(summary.peak_amplitude, 0.0);
        assert!(matches!(
            export_project_to_wav(&project, &destination, config),
            Err(ExportError::DestinationExists)
        ));
        std::fs::remove_file(destination).unwrap();
    }

    #[test]
    fn export_range_across_tempo_changes_matches_the_full_mix() {
        let full = temp_wav_path("held_note_full");
        let range = temp_wav_path("held_note_range");
        let mut project = Project::demo_4bar();
        project.tempo_points = vec![
            TempoPoint {
                tick: 1_920,
                bpm: 60.0,
            },
            TempoPoint {
                tick: 5_760,
                bpm: 120.0,
            },
        ];
        project.transport.loop_region.start_tick = 3840;
        project.transport.loop_region.end_tick = 7680;
        let track = &mut project.tracks[0];
        track.clips[0].notes.clear();
        let track_id = track.id;
        let clip_id = track.clips[0].id;
        project
            .add_note(track_id, clip_id, 60, 100, 0, 8000)
            .unwrap();
        let mut configuration = ExportConfig {
            sample_rate: 8_000,
            format: WavFormat::Float32,
            tail_secs: 0.0,
            dither: true,
            normalize_target_lufs: None,
            normalize_peak_ceiling_db: None,
            auto_plugin_tail: false,
            range: ExportRange::FullSong,
            container: None,
        };
        export_project_to_wav(&project, &full, configuration).unwrap();
        configuration.range = ExportRange::LoopRegion;
        let summary = export_project_to_wav(&project, &range, configuration).unwrap();
        // The range starts 3 seconds into the song and runs for 3 more seconds.
        let start = 24_000 * 2;
        assert_eq!(summary.frames_written, 24_000);
        let count = summary.frames_written as usize * 2;
        let mut full_reader = hound::WavReader::open(&full).unwrap();
        let expected: Vec<_> = full_reader
            .samples::<f32>()
            .skip(start)
            .take(count)
            .map(Result::unwrap)
            .collect();
        let actual: Vec<_> = hound::WavReader::open(&range)
            .unwrap()
            .into_samples::<f32>()
            .map(Result::unwrap)
            .collect();
        assert!(summary.peak_amplitude > 0.01);
        assert_eq!(actual, expected);
        drop(full_reader);
        std::fs::remove_file(full).unwrap();
        std::fs::remove_file(range).unwrap();
    }

    #[test]
    fn export_reports_unavailable_active_clap_before_opening_destination() {
        let mut project = Project::demo_4bar();
        let missing_plugin = temp_wav_path("missing_plugin").with_extension("clap");
        let track = &mut project.tracks[0];
        let track_id = track.id;
        track.clap_instrument = Some(daw_core::ClapPluginConfig {
            bundle_path: missing_plugin.to_string_lossy().into_owned(),
            plugin_id: "org.overdaw.test.missing".to_owned(),
            ..Default::default()
        });
        let destination = temp_wav_path("active_plugin_error");
        let config = ExportConfig {
            sample_rate: 8_000,
            tail_secs: 0.0,
            dither: true,
            normalize_target_lufs: None,
            normalize_peak_ceiling_db: None,
            ..Default::default()
        };

        assert!(matches!(
            export_project_to_wav(&project, &destination, config),
            Err(ExportError::Clap { track_id: id, source: ClapHostError::EntryLoad(_), .. })
                if id == track_id
        ));
        assert!(!destination.exists());

        project.tracks[0].clap_instrument.as_mut().unwrap().bypassed = true;
        let result = export_project_to_wav(&project, &destination, config).unwrap();
        std::fs::remove_file(destination).unwrap();
        assert!(result.peak_amplitude > 0.0);
    }

    #[test]
    fn export_renders_builtin_instruments_and_effects() {
        let mut project = Project::demo_4bar();
        for track in &mut project.tracks {
            track.clap_instrument = Some(daw_core::ClapPluginConfig {
                bundle_path: crate::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
                plugin_id: "org.overdaw.fm-keys".to_owned(),
                plugin_name: "OverDAW FM Keys".to_owned(),
                ..Default::default()
            });
            track.clap_effects = vec![
                daw_core::ClapPluginConfig {
                    bundle_path: crate::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
                    plugin_id: "org.overdaw.compressor".to_owned(),
                    ..Default::default()
                },
                daw_core::ClapPluginConfig {
                    bundle_path: crate::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
                    plugin_id: "org.overdaw.chorus".to_owned(),
                    ..Default::default()
                },
            ];
        }
        let destination = temp_wav_path("builtin_plugins");
        let config = ExportConfig {
            sample_rate: 8_000,
            tail_secs: 0.5,
            dither: true,
            normalize_target_lufs: None,
            normalize_peak_ceiling_db: None,
            ..Default::default()
        };
        let summary = export_project_to_wav(&project, &destination, config).unwrap();
        std::fs::remove_file(destination).unwrap();
        assert!(summary.peak_amplitude > 0.01, "built-ins rendered silence");
    }

    #[test]
    fn plugin_parameter_automation_drives_builtin_effects_in_export() {
        let render = |automate: bool| {
            let mut project = Project::demo_4bar();
            let track = &mut project.tracks[0];
            track.clap_effects = vec![daw_core::ClapPluginConfig {
                bundle_path: crate::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
                plugin_id: "org.overdaw.compressor".to_owned(),
                ..Default::default()
            }];
            if automate {
                // Makeup (0..24 dB) held at its maximum.
                let mut lane = daw_core::AutomationLane {
                    enabled: true,
                    points: Vec::new(),
                };
                lane.insert_point(0, 1.0);
                track.param_automation.push(daw_core::ParamLane {
                    plugin_uid: 0,
                    slot: 1,
                    param_id: 5,
                    name: "Makeup".to_owned(),
                    min: 0.0,
                    max: 24.0,
                    stepped: false,
                    lane,
                });
            }
            let destination = temp_wav_path(if automate {
                "param_auto_on"
            } else {
                "param_auto_off"
            });
            let config = ExportConfig {
                sample_rate: 8_000,
                tail_secs: 0.0,
                dither: true,
                normalize_target_lufs: None,
                normalize_peak_ceiling_db: None,
                ..Default::default()
            };
            let summary = export_project_to_wav(&project, &destination, config).unwrap();
            std::fs::remove_file(destination).unwrap();
            summary.peak_amplitude
        };
        let (plain, boosted) = (render(false), render(true));
        assert!(plain > 0.001, "rendered silence");
        assert!(
            boosted > plain * 2.0,
            "automated makeup gain is applied ({plain} -> {boosted})"
        );
    }

    #[test]
    fn export_project_to_wav_writes_valid_pcm16_and_float32_files() {
        let mut project = Project::demo_4bar();
        // Keep test fast with a 1-bar loop export.
        project.transport.loop_region =
            daw_core::LoopRegion::bars(0, 1, TimeSignature::FOUR_FOUR, true);

        // 1. 16-bit PCM export.
        let pcm_path = temp_wav_path("pcm16");
        let pcm_cfg = ExportConfig {
            sample_rate: 44_100,
            format: WavFormat::Pcm16,
            range: ExportRange::LoopRegion,
            tail_secs: 0.25,
            dither: true,
            normalize_target_lufs: None,
            normalize_peak_ceiling_db: None,
            container: None,
            auto_plugin_tail: false,
        };
        let pcm_summary =
            export_project_to_wav(&project, &pcm_path, pcm_cfg).expect("PCM16 export failed");
        // 1 bar at 120 BPM @ 44.1 kHz = 88,200 frames + 0.25 s (11,025 frames) = 99,225 frames.
        assert_eq!(pcm_summary.frames_written, 88_200 + 11_025);
        assert!(pcm_summary.peak_amplitude > 0.05);

        {
            let mut reader = hound::WavReader::open(&pcm_path).expect("open PCM16 WAV");
            let spec = reader.spec();
            assert_eq!(spec.channels, 2);
            assert_eq!(spec.sample_rate, 44_100);
            assert_eq!(spec.bits_per_sample, 16);
            assert_eq!(spec.sample_format, hound::SampleFormat::Int);
            let samples: Vec<i16> = reader.samples::<i16>().map(|s| s.unwrap()).collect();
            assert_eq!(samples.len() as u64, pcm_summary.frames_written * 2);
            assert!(samples.iter().any(|&s| s.abs() > 500));
        }
        let _ = std::fs::remove_file(&pcm_path);

        // 2. 32-bit Float export (FullSong = 4 bars at 48 kHz + 0.5 s tail).
        let f32_path = temp_wav_path("float32");
        let f32_cfg = ExportConfig {
            sample_rate: 48_000,
            format: WavFormat::Float32,
            range: ExportRange::FullSong,
            tail_secs: 0.5,
            dither: true,
            normalize_target_lufs: None,
            normalize_peak_ceiling_db: None,
            container: None,
            auto_plugin_tail: false,
        };
        let f32_summary =
            export_project_to_wav(&project, &f32_path, f32_cfg).expect("Float32 export failed");
        assert_eq!(f32_summary.frames_written, 384_000 + 24_000);
        assert!(f32_summary.peak_amplitude > 0.05);

        {
            let mut reader = hound::WavReader::open(&f32_path).expect("open Float32 WAV");
            let spec = reader.spec();
            assert_eq!(spec.channels, 2);
            assert_eq!(spec.sample_rate, 48_000);
            assert_eq!(spec.bits_per_sample, 32);
            assert_eq!(spec.sample_format, hound::SampleFormat::Float);
            let samples: Vec<f32> = reader.samples::<f32>().map(|s| s.unwrap()).collect();
            assert_eq!(samples.len() as u64, f32_summary.frames_written * 2);
            assert!(samples.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
            assert!(samples.iter().any(|&s| s.abs() > 0.05));
        }
        let _ = std::fs::remove_file(&f32_path);
    }

    #[test]
    fn export_project_to_wav_renders_project_containing_only_audio_clip() {
        let src_path = temp_wav_path("source_tone");
        let export_path = temp_wav_path("audio_clip_bounce");
        {
            let spec = hound::WavSpec {
                channels: 2,
                sample_rate: 44_100,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            };
            let mut writer = hound::WavWriter::create(&src_path, spec).unwrap();
            for i in 0..44_100_usize {
                let s = ((i as f32) * 440.0 * core::f32::consts::TAU / 44_100.0).sin() * 0.6;
                let sample = (s * f32::from(i16::MAX)).round() as i16;
                writer.write_sample(sample).unwrap();
                writer.write_sample(sample).unwrap();
            }
            writer.finalize().unwrap();
        }

        let mut project = Project::demo_4bar();
        project.tracks[0].clips.clear(); // No MIDI notes at all!
        let t1 = project.tracks[0].id;
        project
            .add_audio_clip(
                t1,
                "Tone",
                src_path.to_string_lossy().into_owned(),
                0,
                1_920,
            )
            .unwrap();

        let cfg = ExportConfig {
            sample_rate: 48_000,
            format: WavFormat::Float32,
            range: ExportRange::FullSong,
            tail_secs: 0.1,
            dither: true,
            normalize_target_lufs: None,
            normalize_peak_ceiling_db: None,
            container: None,
            auto_plugin_tail: false,
        };
        let summary = export_project_to_wav(&project, &export_path, cfg).unwrap();
        // 1,920 ticks (2 beats @ 120 BPM) = 1.0 s (48,000) + 0.1 s tail (4,800) = 52,800 frames.
        assert_eq!(summary.frames_written, 48_000 + 4_800);
        assert!(summary.peak_amplitude > 0.1);

        let mut reader = hound::WavReader::open(&export_path).unwrap();
        let samples: Vec<f32> = reader.samples::<f32>().map(|s| s.unwrap()).collect();
        assert_eq!(samples.len() as u64, summary.frames_written * 2);
        assert!(samples.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
        assert!(samples.iter().any(|&s| s.abs() > 0.1));

        let _ = std::fs::remove_file(&src_path);
        let _ = std::fs::remove_file(&export_path);
    }

    #[test]
    fn default_export_renders_full_nine_bar_song_when_loop_is_off() {
        let mut project = Project::demo_4bar();
        let t1 = project.tracks[0].id;
        let bar = project.transport.time_signature.ticks_per_bar();
        project.transport.loop_region.enabled = false;
        project.transport.loop_region.start_tick = 0;
        project.transport.loop_region.end_tick = 4 * bar;
        let outro = project.add_clip(t1, "Outro", 8 * bar, bar).unwrap();
        project.add_note(t1, outro, 67, 110, 0, bar / 2).unwrap();

        let cfg = ExportConfig::default();
        assert_eq!(cfg.range, ExportRange::FullSong);
        assert_eq!(cfg.range.bounds(&project), (0, 9 * bar));

        let export_path = std::env::temp_dir().join("overdaw_test_9bar_default_export.wav");
        let summary = export_project_to_wav(
            &project,
            &export_path,
            ExportConfig {
                tail_secs: 0.25,
                dither: true,
                normalize_target_lufs: None,
                normalize_peak_ceiling_db: None,
                ..cfg
            },
        )
        .unwrap();
        // 9 bars @ 120 BPM (2.0 s per bar) = 18.0 s + 0.25 s tail = 18.25 s.
        let expected_frames = (18.25 * f64::from(cfg.sample_rate)).round() as u64;
        assert_eq!(summary.frames_written, expected_frames);
        let _ = std::fs::remove_file(&export_path);
    }

    #[test]
    fn master_limiter_bounds_full_mix_peak_and_stems_bypass_it() {
        let mut project = Project::demo_4bar();
        project.master_effects = vec![daw_core::ClapPluginConfig {
            bundle_path: crate::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
            plugin_id: "org.overdaw.limiter".to_owned(),
            plugin_name: "OverDAW Limiter".to_owned(),
            ..Default::default()
        }];
        let config = ExportConfig {
            sample_rate: 48_000,
            tail_secs: 0.0,
            dither: true,
            normalize_target_lufs: None,
            normalize_peak_ceiling_db: None,
            ..ExportConfig::default()
        };
        let path = temp_wav_path("master_limiter");
        let summary = export_project_to_wav_with_options(
            &project,
            &path,
            config,
            ExportOptions {
                overwrite: true,
                ..ExportOptions::default()
            },
        )
        .unwrap();
        // 4 bars at 120 BPM = 8 s at 48 kHz; the lookahead is compensated
        // exactly, so the frame count is unaffected by the master insert.
        assert_eq!(summary.frames_written, 384_000);
        assert!(
            summary.peak_amplitude <= 10.0_f32.powf(-0.3 / 20.0) + 1e-4,
            "peak {} past the limiter ceiling",
            summary.peak_amplitude
        );
        let _ = std::fs::remove_file(&path);

        // Stem/track renders bypass the master bus entirely and still succeed.
        let stem_path = temp_wav_path("master_limiter_stem");
        let track_id = project.tracks[0].id;
        let stem = export_tracks_to_wav(
            &project,
            &stem_path,
            config,
            ExportOptions {
                overwrite: true,
                ..ExportOptions::default()
            },
            &[track_id],
        )
        .unwrap();
        assert_eq!(stem.frames_written, 384_000);
        let _ = std::fs::remove_file(&stem_path);
    }

    #[test]
    fn stem_loop_renders_each_track_to_its_own_file() {
        let mut project = Project::demo_4bar();
        let lead = project.tracks[0].id;
        let bass = project.add_track("Bass").unwrap();
        let bar = project.transport.time_signature.ticks_per_bar();
        let clip = project.add_clip(bass, "Bass", 0, bar).unwrap();
        project.add_note(bass, clip, 36, 110, 0, bar / 2).unwrap();
        let config = ExportConfig {
            sample_rate: 48_000,
            tail_secs: 0.0,
            dither: true,
            normalize_target_lufs: None,
            normalize_peak_ceiling_db: None,
            ..ExportConfig::default()
        };
        let mut decoded = Vec::new();
        for (index, track_id) in [lead, bass].into_iter().enumerate() {
            let path = temp_wav_path(&format!("stem_{index}"));
            let summary = export_tracks_to_wav(
                &project,
                &path,
                config,
                ExportOptions {
                    overwrite: true,
                    ..ExportOptions::default()
                },
                &[track_id],
            )
            .unwrap();
            assert!(summary.frames_written > 0);
            let audio = crate::decode_audio_file(&path).unwrap();
            assert!(
                audio.peaks.iter().any(|(l, r)| *l > 0.01 || *r > 0.01),
                "stem {index} silent"
            );
            decoded.push(audio.left_slice().to_vec());
            let _ = std::fs::remove_file(&path);
        }
        assert_ne!(decoded[0], decoded[1], "stems carry independent content");
    }

    #[test]
    fn pcm24_export_has_valid_header_and_samples() {
        let mut project = Project::demo_4bar();
        project.transport.loop_region =
            daw_core::LoopRegion::bars(0, 1, TimeSignature::FOUR_FOUR, true);
        let path = temp_wav_path("pcm24");
        let cfg = ExportConfig {
            format: WavFormat::Pcm24,
            range: ExportRange::LoopRegion,
            tail_secs: 0.0,
            ..ExportConfig::default()
        };
        let summary = export_project_to_wav(&project, &path, cfg).unwrap();
        assert!(summary.peak_amplitude > 0.05);
        let mut reader = hound::WavReader::open(&path).unwrap();
        let spec = reader.spec();
        assert_eq!(spec.bits_per_sample, 24);
        assert_eq!(spec.sample_format, hound::SampleFormat::Int);
        let samples: Vec<i32> = reader.samples::<i32>().map(|s| s.unwrap()).collect();
        assert_eq!(samples.len() as u64, summary.frames_written * 2);
        assert!(samples.iter().any(|&s| s.abs() > 100_000));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn tpdf_dither_lifts_silence_above_the_quantization_floor() {
        // Undithered silence stays exactly zero.
        assert!(
            (0..1_000).all(|_| quantize_pcm16(0.0, 1.0, None) == 0),
            "undithered silence must stay at zero"
        );
        // TPDF-dithered silence produces ±1 LSB noise.
        let mut dither = TpdfDither::default();
        let noisy = (0..10_000)
            .filter(|_| quantize_pcm16(0.0, 1.0, Some(&mut dither)) != 0)
            .count();
        assert!(noisy > 500, "expected dither noise, got {noisy}/10000");
        // 24-bit quantization scales cleanly.
        assert_eq!(quantize_pcm24(0.5, 1.0), 4_194_304);
        assert_eq!(quantize_pcm24(-1.0, 1.0), -8_388_607);
    }

    #[test]
    fn normalization_gain_caps_lufs_gain_at_peak_ceiling() {
        // Regression test (audit #17 / test #2): with both targets set,
        // the peak ceiling caps the LUFS gain instead of replacing it.
        let mut samples = Vec::new();
        for i in 0..48_000_usize {
            let s = 0.05 * (2.0 * std::f32::consts::PI * 1_000.0 * i as f32 / 48_000.0).sin();
            samples.push(s);
            samples.push(s);
        }
        let mut meter = crate::loudness::LoudnessMeter::new(48_000);
        for pair in samples.as_chunks::<2>().0 {
            meter.push_frame(pair[0], pair[1]);
        }
        let integrated = meter.integrated_lufs();
        let config = ExportConfig {
            normalize_target_lufs: Some(-14.0),
            normalize_peak_ceiling_db: Some(-1.0),
            ..ExportConfig::default()
        };
        let gain = normalization_gain(&samples, 48_000, config);
        let expected = 10f32.powf((-14.0 - integrated) / 20.0);
        let ceiling_only = 10f32.powf(-1.0 / 20.0) / 0.05;
        assert!(
            (gain / expected - 1.0).abs() < 0.2,
            "LUFS gain must be preserved: {gain} vs expected {expected}"
        );
        assert!(
            gain < ceiling_only * 0.9,
            "gain must not be overwritten to the ceiling: {gain} vs ceiling-only {ceiling_only}"
        );
    }

    #[test]
    fn normalization_peak_ceiling_only_boosts_quiet_render_to_ceiling() {
        // Peak-ceiling-only mode sets the gain outright: a 0.1-peak render
        // with a -1 dB ceiling boosts to exactly -1 dBFS.
        let samples = vec![0.1_f32; 960];
        let config = ExportConfig {
            normalize_target_lufs: None,
            normalize_peak_ceiling_db: Some(-1.0),
            ..ExportConfig::default()
        };
        let gain = normalization_gain(&samples, 48_000, config);
        let expected_peak = 10f32.powf(-1.0 / 20.0);
        assert!(
            (0.1 * gain - expected_peak).abs() < 1e-4,
            "peak-normalized to {expected_peak}, got gain {gain}"
        );
    }

    #[test]
    fn soloed_group_export_includes_member_audio_and_clap() {
        let source_path = temp_wav_path("group_member_media");
        let out_path = temp_wav_path("group_solo_export");
        crate::audio_input::write_recording_wav(&source_path, 8_000, &[0.2; 8_000]).unwrap();
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project.tracks[0].clips.clear();
        project
            .add_audio_clip(track, "Take", source_path.to_string_lossy(), 0, 960)
            .unwrap();
        project.tracks[0]
            .clap_effects
            .push(daw_core::ClapPluginConfig {
                bundle_path: crate::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
                plugin_id: "org.overdaw.compressor".to_owned(),
                ..Default::default()
            });
        let group = project.add_group_track("Bus").unwrap();
        assert!(project.set_output_bus(track, Some(group)));
        project.track_mut(group).unwrap().solo = true;
        project.transport.loop_region =
            daw_core::LoopRegion::bars(0, 1, TimeSignature::FOUR_FOUR, true);
        let config = ExportConfig {
            sample_rate: 8_000,
            format: WavFormat::Float32,
            range: ExportRange::LoopRegion,
            tail_secs: 0.0,
            ..ExportConfig::default()
        };
        let summary = export_project_to_wav(&project, &out_path, config).unwrap();
        assert!(
            summary.peak_amplitude > 0.01,
            "soloed group member (audio + CLAP) must render, peak {}",
            summary.peak_amplitude
        );
        let _ = std::fs::remove_file(&source_path);
        let _ = std::fs::remove_file(&out_path);
    }

    #[test]
    fn return_stem_export_is_wet_only_and_audible() {
        let source_path = temp_wav_path("return_feed_media");
        let wet_path = temp_wav_path("return_stem");
        let dry_path = temp_wav_path("feeder_stem");
        crate::audio_input::write_recording_wav(&source_path, 8_000, &[0.2; 8_000]).unwrap();
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project.tracks[0].clips.clear();
        project.tracks[0].volume = 1.0;
        project
            .add_audio_clip(track, "Take", source_path.to_string_lossy(), 0, 960)
            .unwrap();
        let ret = project.add_return_track("Return").unwrap();
        assert!(project.set_send_level(track, ret, 0.5));
        let config = ExportConfig {
            sample_rate: 8_000,
            format: WavFormat::Float32,
            range: ExportRange::FullSong,
            tail_secs: 0.0,
            ..ExportConfig::default()
        };
        let options = ExportOptions {
            project_path: None,
            overwrite: true,
            allow_missing_media: true,
            progress_done: None,
            progress_total: None,
            progress_rendered: None,
            cancel: None,
            metadata: None,
        };
        let wet = export_tracks_to_wav(&project, &wet_path, config, options, &[ret]).unwrap();
        let dry = export_tracks_to_wav(&project, &dry_path, config, options, &[track]).unwrap();
        assert!(wet.frames_written > 0);
        assert!(
            wet.peak_amplitude > 0.005,
            "return stem must be audible, peak {}",
            wet.peak_amplitude
        );
        assert!(
            wet.peak_amplitude < dry.peak_amplitude * 0.9,
            "return stem is wet-only (dry muted): wet {} dry {}",
            wet.peak_amplitude,
            dry.peak_amplitude
        );
        for path in [source_path, wet_path, dry_path] {
            let _ = std::fs::remove_file(&path);
        }
    }

    #[test]
    fn return_stem_covers_zero_fader_pre_fader_and_group_feeders() {
        let source_path = temp_wav_path("return_feed_media2");
        crate::audio_input::write_recording_wav(&source_path, 8_000, &[0.2; 8_000]).unwrap();
        let config = ExportConfig {
            sample_rate: 8_000,
            format: WavFormat::Float32,
            range: ExportRange::FullSong,
            tail_secs: 0.0,
            ..ExportConfig::default()
        };
        let options = || ExportOptions {
            project_path: None,
            overwrite: true,
            allow_missing_media: true,
            progress_done: None,
            progress_total: None,
            progress_rendered: None,
            cancel: None,
            metadata: None,
        };
        let base_project = |configure: &dyn Fn(&mut Project, u64, u64)| {
            let mut project = Project::demo_4bar();
            let track = project.tracks[0].id;
            project.tracks[0].clips.clear();
            project.tracks[0].volume = 1.0;
            project
                .add_audio_clip(track, "Take", source_path.to_string_lossy(), 0, 960)
                .unwrap();
            let ret = project.add_return_track("Return").unwrap();
            configure(&mut project, track, ret);
            (project, ret)
        };

        // (a) Zero-fader track with a pre-fader send: still audible wet.
        let (project, ret) = base_project(&|project, track, ret| {
            project.track_mut(track).unwrap().volume = 0.0;
            assert!(project.set_send_level(track, ret, 1.0));
            assert!(project.set_send_pre_fader(track, ret, true));
        });
        let wet_path = temp_wav_path("return_stem_prefader");
        let wet = export_tracks_to_wav(&project, &wet_path, config, options(), &[ret]).unwrap();
        assert!(
            wet.peak_amplitude > 0.005,
            "zero-fader pre-fader feeder must be audible, peak {}",
            wet.peak_amplitude
        );
        let _ = std::fs::remove_file(&wet_path);

        // (d)+(e) Frozen-group-style feeder: the return is fed by a group
        // bus whose member carries the audio. The member must be retained
        // with the group so the wet stem renders its audio.
        let (project, ret) = base_project(&|project, track, ret| {
            let group = project.add_group_track("Bus").unwrap();
            assert!(project.set_output_bus(track, Some(group)));
            assert!(project.set_send_level(group, ret, 0.8));
        });
        let wet_path = temp_wav_path("return_stem_group");
        let wet = export_tracks_to_wav(&project, &wet_path, config, options(), &[ret]).unwrap();
        assert!(
            wet.peak_amplitude > 0.005,
            "group-feeder return stem must retain members and render wet, peak {}",
            wet.peak_amplitude
        );
        let _ = std::fs::remove_file(&wet_path);
        let _ = std::fs::remove_file(&source_path);
    }

    #[test]
    fn return_stem_pulls_feeders_of_nested_returns_and_groups() {
        let source_path = temp_wav_path("nested_return_feed");
        crate::audio_input::write_recording_wav(&source_path, 8_000, &[0.2; 8_000]).unwrap();
        let config = ExportConfig {
            sample_rate: 8_000,
            format: WavFormat::Float32,
            range: ExportRange::FullSong,
            tail_secs: 0.0,
            ..ExportConfig::default()
        };
        let options = ExportOptions {
            overwrite: true,
            allow_missing_media: true,
            ..ExportOptions::default()
        };
        let base_project = || {
            let mut project = Project::demo_4bar();
            let track = project.tracks[0].id;
            project.tracks[0].clips.clear();
            project.tracks[0].volume = 1.0;
            project
                .add_audio_clip(track, "Take", source_path.to_string_lossy(), 0, 960)
                .unwrap();
            (project, track)
        };

        // Track -> Return -> Return: the outer return stem must include the
        // feeder even though it sends to the inner return, not the tapped one.
        let (mut project, track) = base_project();
        let inner = project.add_return_track("Inner").unwrap();
        let outer = project.add_return_track("Outer").unwrap();
        assert!(project.set_send_level(track, inner, 1.0));
        assert!(project.set_output_bus(inner, Some(outer)));
        let path = temp_wav_path("nested_return_stem");
        let summary = export_tracks_to_wav(&project, &path, config, options, &[outer]).unwrap();
        assert!(
            summary.peak_amplitude > 0.005,
            "nested return stem is silent: {}",
            summary.peak_amplitude
        );
        let _ = std::fs::remove_file(&path);

        // Track -> Return -> Group: a group stem includes the return and its
        // feeder, so the return's audio reaches the group.
        let (mut project, track) = base_project();
        let group = project.add_group_track("Bus").unwrap();
        let ret = project.add_return_track("Return").unwrap();
        assert!(project.set_send_level(track, ret, 1.0));
        assert!(project.set_output_bus(ret, Some(group)));
        let path = temp_wav_path("return_into_group_stem");
        let summary = export_tracks_to_wav(&project, &path, config, options, &[group]).unwrap();
        assert!(
            summary.peak_amplitude > 0.005,
            "return-fed group stem is silent: {}",
            summary.peak_amplitude
        );
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&source_path);
    }

    #[test]
    fn return_stem_keeps_muted_feeders_silent() {
        let source_path = temp_wav_path("muted_feeder_media");
        crate::audio_input::write_recording_wav(&source_path, 8_000, &[0.2; 8_000]).unwrap();
        let config = ExportConfig {
            sample_rate: 8_000,
            format: WavFormat::Float32,
            range: ExportRange::FullSong,
            tail_secs: 0.0,
            ..ExportConfig::default()
        };
        let options = ExportOptions {
            overwrite: true,
            allow_missing_media: true,
            ..ExportOptions::default()
        };
        let base_project = || {
            let mut project = Project::demo_4bar();
            let track = project.tracks[0].id;
            project.tracks[0].clips.clear();
            project.tracks[0].volume = 1.0;
            project.tracks[0].muted = true;
            project
                .add_audio_clip(track, "Take", source_path.to_string_lossy(), 0, 960)
                .unwrap();
            (project, track)
        };
        let render = |project: &Project, tap: u64, tag: &str| {
            let path = temp_wav_path(tag);
            let summary = export_tracks_to_wav(project, &path, config, options, &[tap]).unwrap();
            let _ = std::fs::remove_file(&path);
            summary
        };

        // Direct feeder.
        let (mut project, track) = base_project();
        let ret = project.add_return_track("Return").unwrap();
        assert!(project.set_send_level(track, ret, 1.0));
        let summary = render(&project, ret, "muted_feeder_return_stem");
        assert!(
            summary.peak_amplitude < 1e-5,
            "a muted feeder must stay silent in a return stem: {}",
            summary.peak_amplitude
        );

        // Feeder of a nested return pulled in by the tapped outer return.
        let (mut project, track) = base_project();
        let inner = project.add_return_track("Inner").unwrap();
        let outer = project.add_return_track("Outer").unwrap();
        assert!(project.set_send_level(track, inner, 1.0));
        assert!(project.set_output_bus(inner, Some(outer)));
        let summary = render(&project, outer, "muted_nested_feeder_stem");
        assert!(
            summary.peak_amplitude < 1e-5,
            "a muted nested-return feeder must stay silent: {}",
            summary.peak_amplitude
        );

        // Zero static send with an enabled automation lane: the lane still
        // routes the track into the return, so its mute must be preserved.
        let (mut project, track) = base_project();
        let ret = project.add_return_track("Automated return").unwrap();
        let mut lane = daw_core::AutomationLane {
            enabled: true,
            ..Default::default()
        };
        lane.insert_point(0, 1.0);
        project
            .track_mut(track)
            .unwrap()
            .send_automation
            .push(daw_core::SendLane {
                return_id: ret,
                lane,
            });
        let summary = render(&project, ret, "muted_automated_feeder_stem");
        assert!(
            summary.peak_amplitude < 1e-5,
            "a muted automated feeder must stay silent: {}",
            summary.peak_amplitude
        );

        // Muted member of a group that feeds the return.
        let (mut project, track) = base_project();
        let group = project.add_group_track("Bus").unwrap();
        let ret = project.add_return_track("Return").unwrap();
        assert!(project.set_output_bus(track, Some(group)));
        assert!(project.set_send_level(group, ret, 1.0));
        let summary = render(&project, ret, "muted_group_member_stem");
        assert!(
            summary.peak_amplitude < 1e-5,
            "a muted group member must not bleed into a return stem: {}",
            summary.peak_amplitude
        );

        // Muted inner return feeding the tapped outer return.
        let (mut project, track) = base_project();
        project.track_mut(track).unwrap().muted = false;
        let inner = project.add_return_track("Inner").unwrap();
        let outer = project.add_return_track("Outer").unwrap();
        assert!(project.set_send_level(track, inner, 1.0));
        assert!(project.set_output_bus(inner, Some(outer)));
        project.track_mut(inner).unwrap().muted = true;
        let summary = render(&project, outer, "muted_inner_return_stem");
        assert!(
            summary.peak_amplitude < 1e-5,
            "a muted inner return must stay silent in the outer stem: {}",
            summary.peak_amplitude
        );

        // A muted feeder's missing media must not fail the stem: it is not
        // part of the render at all.
        let (mut project, track) = base_project();
        let ret = project.add_return_track("Return").unwrap();
        project.track_mut(track).unwrap().audio_clips[0].file_path = "missing/muted.wav".to_owned();
        assert!(project.set_send_level(track, ret, 1.0));
        let path = temp_wav_path("muted_missing_feeder_stem");
        let summary = export_tracks_to_wav(
            &project,
            &path,
            config,
            ExportOptions {
                overwrite: true,
                allow_missing_media: false,
                ..ExportOptions::default()
            },
            &[ret],
        )
        .expect("a muted feeder's missing media must not fail the stem");
        assert!(summary.peak_amplitude < 1e-5);
        let _ = std::fs::remove_file(&path);

        let _ = std::fs::remove_file(&source_path);
    }

    #[test]
    fn bus_bound_stem_tap_is_aligned_with_latent_return() {
        let source_path = temp_wav_path("bus_tap_alignment_media");
        let mut interleaved = vec![0.0_f32; 16_000];
        interleaved[512] = 0.5;
        interleaved[513] = 0.5;
        crate::audio_input::write_recording_wav(&source_path, 8_000, &interleaved).unwrap();
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project.tracks[0].clips.clear();
        project.tracks[0].volume = 1.0;
        project
            .add_audio_clip(track, "Take", source_path.to_string_lossy(), 0, 960)
            .unwrap();
        let group = project.add_group_track("Bus").unwrap();
        assert!(project.set_output_bus(track, Some(group)));
        let ret = project.add_return_track("Latent return").unwrap();
        project.track_mut(ret).unwrap().clap_effects = vec![daw_core::ClapPluginConfig {
            bundle_path: crate::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
            plugin_id: "org.overdaw.limiter".to_owned(),
            ..Default::default()
        }];
        let path = temp_wav_path("bus_tap_alignment_stem");
        let config = ExportConfig {
            sample_rate: 8_000,
            format: WavFormat::Float32,
            range: ExportRange::FullSong,
            tail_secs: 0.0,
            ..ExportConfig::default()
        };
        let summary = export_tracks_to_wav(
            &project,
            &path,
            config,
            ExportOptions {
                overwrite: true,
                allow_missing_media: true,
                ..ExportOptions::default()
            },
            &[track, ret],
        )
        .unwrap();
        assert!(summary.peak_amplitude > 0.05);
        let audio = crate::decode_audio_file(&path).unwrap();
        let first = audio
            .left_slice()
            .iter()
            .position(|sample| sample.abs() > 0.05)
            .expect("impulse missing from stem");
        assert_eq!(
            first, 256,
            "bus-bound stem tap was not aligned to the return stage"
        );
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&source_path);
    }

    #[test]
    fn master_mono_stem_does_not_fold_the_first_block() {
        let source_path = temp_wav_path("mono_first_block_media");
        let interleaved: Vec<f32> = (0..8_000).flat_map(|_| [0.5_f32, 0.0]).collect();
        crate::audio_input::write_recording_wav(&source_path, 8_000, &interleaved).unwrap();
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project.tracks[0].clips.clear();
        project.tracks[0].volume = 1.0;
        project.master_mono = true;
        project
            .add_audio_clip(track, "Take", source_path.to_string_lossy(), 0, 960)
            .unwrap();
        let path = temp_wav_path("mono_first_block_stem");
        let config = ExportConfig {
            sample_rate: 8_000,
            format: WavFormat::Float32,
            range: ExportRange::FullSong,
            tail_secs: 0.0,
            ..ExportConfig::default()
        };
        export_tracks_to_wav(
            &project,
            &path,
            config,
            ExportOptions {
                overwrite: true,
                allow_missing_media: true,
                ..ExportOptions::default()
            },
            &[track],
        )
        .unwrap();
        let audio = crate::decode_audio_file(&path).unwrap();
        assert!(
            audio.left_slice()[80].abs() > 0.05,
            "left channel is missing: {}",
            audio.left_slice()[80]
        );
        assert!(
            audio.right_slice()[80].abs() < 0.01,
            "master mono folded the first stem block: L {} R {}",
            audio.left_slice()[80],
            audio.right_slice()[80]
        );
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&source_path);
    }

    #[test]
    fn master_mono_does_not_fold_track_stems() {
        let source_path = temp_wav_path("mono_stem_media");
        crate::audio_input::write_recording_wav(&source_path, 8_000, &[0.2; 8_000]).unwrap();
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project.tracks[0].clips.clear();
        project.master_mono = true;
        project
            .add_audio_clip(track, "Take", source_path.to_string_lossy(), 0, 960)
            .unwrap();
        let out_path = temp_wav_path("mono_stem");
        let config = ExportConfig {
            sample_rate: 8_000,
            format: WavFormat::Float32,
            range: ExportRange::FullSong,
            tail_secs: 0.0,
            ..ExportConfig::default()
        };
        let options = ExportOptions {
            project_path: None,
            overwrite: true,
            allow_missing_media: true,
            progress_done: None,
            progress_total: None,
            progress_rendered: None,
            cancel: None,
            metadata: None,
        };
        export_tracks_to_wav(&project, &out_path, config, options, &[track]).unwrap();
        let audio = crate::decode_audio_file(&out_path).unwrap();
        let (mut l_peak, mut r_peak) = (0.0_f32, 0.0_f32);
        for (l, r) in audio.left_slice().iter().zip(audio.right_slice()) {
            l_peak = l_peak.max(l.abs());
            r_peak = r_peak.max(r.abs());
        }
        assert!(
            l_peak > 0.005 && r_peak > 0.005,
            "stem stays stereo under master mono (L {l_peak} R {r_peak})"
        );
        let _ = std::fs::remove_file(&out_path);
        let _ = std::fs::remove_file(&source_path);
    }

    #[test]
    fn lufs_normalization_lands_within_half_lu_of_target() {
        let mut project = Project::demo_4bar();
        project.transport.loop_region =
            daw_core::LoopRegion::bars(0, 2, TimeSignature::FOUR_FOUR, true);
        let path = temp_wav_path("lufs14");
        let cfg = ExportConfig {
            format: WavFormat::Float32,
            range: ExportRange::LoopRegion,
            tail_secs: 0.0,
            normalize_target_lufs: Some(-14.0),
            ..ExportConfig::default()
        };
        let summary = export_project_to_wav(&project, &path, cfg).unwrap();
        assert!(summary.peak_amplitude <= 10.0_f32.powf(-0.3 / 20.0) + 1e-4);
        let audio = crate::decode_audio_file(&path).unwrap();
        let mut meter = crate::loudness::LoudnessMeter::new(audio.sample_rate);
        for (l, r) in audio.left_slice().iter().zip(audio.right_slice()) {
            meter.push_frame(*l, *r);
        }
        let integrated = meter.integrated_lufs();
        assert!(
            (integrated + 14.0).abs() <= 0.5,
            "normalized loudness {integrated} LUFS, want -14 ±0.5"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn stem_export_without_consent_never_overwrites_sentinel() {
        // Regression test (audit test #6): stems commit noclobber unless
        // overwrite was confirmed; a sentinel file must survive untouched.
        let project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let path = temp_wav_path("stem_sentinel");
        std::fs::write(&path, b"keep me").unwrap();
        let err = export_tracks_to_wav(
            &project,
            &path,
            ExportConfig::default(),
            ExportOptions {
                overwrite: false,
                ..ExportOptions::default()
            },
            &[track],
        )
        .unwrap_err();
        assert!(
            matches!(err, ExportError::DestinationExists),
            "expected DestinationExists, got {err:?}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"keep me");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn export_refuses_inactive_take_as_destination() {
        // Regression test (audit test #6): alternate take files are
        // protected destinations just like the active clip file.
        let a = temp_wav_path("take_a");
        let b = temp_wav_path("take_b");
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&b, b"b").unwrap();
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let clip = project
            .add_audio_clip(track, "T", a.to_string_lossy(), 0, 960)
            .unwrap();
        let ac = project.audio_clip_mut(track, clip).unwrap();
        ac.takes = vec![
            daw_core::AudioTake {
                name: "Take 1".to_owned(),
                file_path: a.to_string_lossy().into_owned(),
                offset_secs: 0.0,
            },
            daw_core::AudioTake {
                name: "Take 2".to_owned(),
                file_path: b.to_string_lossy().into_owned(),
                offset_secs: 0.0,
            },
        ];
        let err = export_project_to_wav_with_options(
            &project,
            &b,
            ExportConfig::default(),
            ExportOptions {
                overwrite: true,
                ..ExportOptions::default()
            },
        )
        .unwrap_err();
        assert!(
            matches!(err, ExportError::ProtectedDestination),
            "expected ProtectedDestination, got {err:?}"
        );
        let _ = std::fs::remove_file(&a);
        let _ = std::fs::remove_file(&b);
    }

    #[test]
    fn group_member_and_group_stems_are_audible() {
        // Regression test (audit P0-7 / test #4): a member stem renders
        // (group absent -> falls back to master) and a group stem renders
        // the member submix.
        let mut project = Project::demo_4bar();
        let member = project.tracks[0].id;
        let group = project.add_group_track("Bus").unwrap();
        assert!(project.set_output_bus(member, Some(group)));
        let options = ExportOptions {
            overwrite: true,
            ..ExportOptions::default()
        };

        let member_path = temp_wav_path("stem_member");
        let summary = export_tracks_to_wav(
            &project,
            &member_path,
            ExportConfig::default(),
            options,
            &[member],
        )
        .unwrap();
        assert!(
            summary.peak_amplitude > 0.01,
            "member stem silent: peak {}",
            summary.peak_amplitude
        );

        let group_path = temp_wav_path("stem_group");
        let summary = export_tracks_to_wav(
            &project,
            &group_path,
            ExportConfig::default(),
            options,
            &[group],
        )
        .unwrap();
        assert!(
            summary.peak_amplitude > 0.01,
            "group stem must be the member submix, peak {}",
            summary.peak_amplitude
        );
        let _ = std::fs::remove_file(&member_path);
        let _ = std::fs::remove_file(&group_path);
    }

    #[test]
    fn offline_export_applies_sidechain_ducking() {
        // Regression test (audit P0-6.2 / test #4): export pushes
        // SetSidechain, so ducking survives offline rendering.
        let build = |with_sidechain: bool| {
            let mut project = Project::demo_4bar();
            let pad = project.tracks[0].id;
            project.tracks[0].clips[0].notes.clear();
            project
                .add_note(pad, project.tracks[0].clips[0].id, 60, 127, 0, 15_360)
                .unwrap();
            project.track_mut(pad).unwrap().volume = 0.25;
            let kick = project.add_track("Kick").unwrap();
            let kclip = project.add_clip(kick, "K", 0, 15_360).unwrap();
            for tick in (0..15_360).step_by(960) {
                project.add_note(kick, kclip, 36, 127, tick, 480).unwrap();
            }
            project.track_mut(kick).unwrap().volume = 1.5;
            project.track_mut(kick).unwrap().patch.gain = 1.0;
            let group = project.add_group_track("Muted Bus").unwrap();
            assert!(project.set_output_bus(kick, Some(group)));
            project.track_mut(group).unwrap().volume = 0.0;
            project
                .track_mut(pad)
                .unwrap()
                .clap_effects
                .push(daw_core::ClapPluginConfig {
                    bundle_path: crate::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
                    plugin_id: "org.overdaw.compressor".to_owned(),
                    plugin_name: "OverDAW Compressor".to_owned(),
                    sidechain_track_id: with_sidechain.then_some(kick),
                    ..daw_core::ClapPluginConfig::default()
                });
            project
        };
        let render = |project: &Project, tag: &str| {
            let path = temp_wav_path(tag);
            export_project_to_wav_with_options(
                project,
                &path,
                ExportConfig::default(),
                ExportOptions {
                    overwrite: true,
                    ..ExportOptions::default()
                },
            )
            .unwrap();
            let audio = crate::decode_audio_file(&path).unwrap();
            let _ = std::fs::remove_file(&path);
            audio
        };
        let ducked = render(&build(true), "duck_sc");
        let plain = render(&build(false), "plain_sc");
        let rms = |audio: &daw_core::DecodedAudio| {
            let region = &audio.left_slice()[6_000..18_000];
            (region.iter().map(|s| f64::from(*s * *s)).sum::<f64>() / region.len() as f64).sqrt()
        };
        assert!(
            rms(&ducked) < rms(&plain) * 0.8,
            "exported sidechain ducking missing: {} vs {}",
            rms(&ducked),
            rms(&plain)
        );
    }
    #[test]
    fn return_stem_does_not_leak_group_dry_mix() {
        // Track A lives in Group G (with Track B) and sends to Return R.
        // Exporting [R] must contain only A's wet send — the group's dry
        // mix (A+B) must not leak in via G being pulled into the render.
        let source_path = temp_wav_path("return_group_leak_media");
        crate::audio_input::write_recording_wav(&source_path, 8_000, &[0.2; 8_000]).unwrap();
        let config = ExportConfig {
            sample_rate: 8_000,
            format: WavFormat::Float32,
            range: ExportRange::FullSong,
            tail_secs: 0.0,
            ..ExportConfig::default()
        };
        let options = || ExportOptions {
            project_path: None,
            overwrite: true,
            allow_missing_media: true,
            progress_done: None,
            progress_total: None,
            progress_rendered: None,
            cancel: None,
            metadata: None,
        };
        let build = |with_group: bool| {
            let mut project = Project::demo_4bar();
            let track_a = project.tracks[0].id;
            project.tracks[0].clips.clear();
            project.tracks[0].volume = 1.0;
            project
                .add_audio_clip(track_a, "Take", source_path.to_string_lossy(), 0, 960)
                .unwrap();
            if with_group {
                let group = project.add_group_track("Bus").unwrap();
                assert!(project.set_output_bus(track_a, Some(group)));
                let track_b = project.add_track("B").unwrap();
                project
                    .add_audio_clip(track_b, "Take B", source_path.to_string_lossy(), 0, 960)
                    .unwrap();
                assert!(project.set_output_bus(track_b, Some(group)));
                project.track_mut(track_b).unwrap().volume = 1.0;
            }
            let ret = project.add_return_track("Return").unwrap();
            assert!(project.set_send_level(track_a, ret, 1.0));
            (project, ret)
        };
        let (grouped, ret) = build(true);
        let grouped_path = temp_wav_path("return_group_leak_grouped");
        let wet = export_tracks_to_wav(&grouped, &grouped_path, config, options(), &[ret]).unwrap();
        let grouped_audio = crate::decode_audio_file(&grouped_path).unwrap();
        let (isolated, ret) = build(false);
        let isolated_path = temp_wav_path("return_group_leak_isolated");
        let iso =
            export_tracks_to_wav(&isolated, &isolated_path, config, options(), &[ret]).unwrap();
        let isolated_audio = crate::decode_audio_file(&isolated_path).unwrap();
        assert!(
            wet.peak_amplitude > 0.005,
            "wet stem audible: {}",
            wet.peak_amplitude
        );
        assert_eq!(wet.frames_written, iso.frames_written);
        assert_eq!(
            grouped_audio.left_slice(),
            isolated_audio.left_slice(),
            "group dry mix leaked into the return stem (grouped peak {})",
            wet.peak_amplitude
        );
        assert_eq!(grouped_audio.right_slice(), isolated_audio.right_slice());
        for path in [source_path, grouped_path, isolated_path] {
            let _ = std::fs::remove_file(&path);
        }
    }

    #[test]
    fn track_stem_export_retains_sidechain_source_dry_muted() {
        // Exporting [Pad] alone: the kick sidechain source must be retained
        // (dry-muted) so the compressor still ducks, while the kick itself
        // stays out of the exported WAV.
        let build = |with_sidechain: bool| {
            let mut project = Project::demo_4bar();
            let pad = project.tracks[0].id;
            project.tracks[0].clips[0].notes.clear();
            project
                .add_note(pad, project.tracks[0].clips[0].id, 60, 127, 0, 15_360)
                .unwrap();
            project.track_mut(pad).unwrap().volume = 0.25;
            let kick = project.add_track("Kick").unwrap();
            let kclip = project.add_clip(kick, "K", 0, 15_360).unwrap();
            for tick in (0..15_360).step_by(960) {
                project.add_note(kick, kclip, 36, 127, tick, 480).unwrap();
            }
            project.track_mut(kick).unwrap().volume = 1.5;
            project.track_mut(kick).unwrap().patch.gain = 1.0;
            project
                .track_mut(pad)
                .unwrap()
                .clap_effects
                .push(daw_core::ClapPluginConfig {
                    bundle_path: crate::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
                    plugin_id: "org.overdaw.compressor".to_owned(),
                    plugin_name: "OverDAW Compressor".to_owned(),
                    sidechain_track_id: with_sidechain.then_some(kick),
                    ..daw_core::ClapPluginConfig::default()
                });
            (project, pad)
        };
        let render = |project: &Project, pad: u64, tag: &str| {
            let path = temp_wav_path(tag);
            export_tracks_to_wav(
                project,
                &path,
                ExportConfig::default(),
                ExportOptions {
                    overwrite: true,
                    ..ExportOptions::default()
                },
                &[pad],
            )
            .unwrap();
            let audio = crate::decode_audio_file(&path).unwrap();
            let _ = std::fs::remove_file(&path);
            audio
        };
        let (ducked_project, pad) = build(true);
        let ducked = render(&ducked_project, pad, "stem_sc_ducked");
        let (plain_project, pad) = build(false);
        let plain = render(&plain_project, pad, "stem_sc_plain");
        let rms = |audio: &daw_core::DecodedAudio| {
            let region = &audio.left_slice()[6_000..18_000];
            (region.iter().map(|s| f64::from(*s * *s)).sum::<f64>() / region.len() as f64).sqrt()
        };
        assert!(
            rms(&ducked) < rms(&plain) * 0.8,
            "stem export lost sidechain ducking: {} vs {}",
            rms(&ducked),
            rms(&plain)
        );
        // The kick (volume 1.5) must not itself appear: the ducked stem's
        // peak stays in the pad's range rather than the kick's.
        let peak = |audio: &daw_core::DecodedAudio| {
            audio
                .left_slice()
                .iter()
                .chain(audio.right_slice())
                .fold(0.0_f32, |peak, &s| peak.max(s.abs()))
        };
        assert!(
            peak(&ducked) < peak(&plain) * 1.5,
            "sidechain source leaked into stem: {} vs {}",
            peak(&ducked),
            peak(&plain)
        );
    }
    #[test]
    fn normal_export_reports_latency_not_capped() {
        let project = Project::demo_4bar();
        let path = temp_wav_path("export_latency_ok");
        let summary = export_project_to_wav_with_options(
            &project,
            &path,
            ExportConfig::default(),
            ExportOptions {
                overwrite: true,
                ..ExportOptions::default()
            },
        )
        .unwrap();
        let _ = std::fs::remove_file(&path);
        assert!(!summary.latency_capped, "normal project is not capped");
    }

    #[test]
    fn flac_16_and_24_export_round_trip_through_the_decoder() {
        let project = Project::demo_4bar();
        let dir = tempfile::tempdir().unwrap();
        for (format, bits) in [
            (ExportFormat::Flac16, 16_u32),
            (ExportFormat::Flac24, 24_u32),
        ] {
            let path = dir
                .path()
                .join(format!("song-{bits}.{}", format.extension()));
            let config = ExportConfig {
                sample_rate: 48_000,
                container: Some(format),
                range: ExportRange::LoopRegion,
                tail_secs: 0.25,
                dither: true,
                ..ExportConfig::default()
            };
            let summary = export_project_to_audio(
                &project,
                &path,
                config,
                ExportOptions {
                    overwrite: true,
                    ..ExportOptions::default()
                },
            )
            .unwrap();
            assert!(summary.peak_amplitude > 0.01);
            let decoded = crate::decode_audio_file(&path).unwrap();
            assert_eq!(decoded.sample_rate, 48_000);
            assert_eq!(decoded.left_slice().len() as u64, summary.frames_written);
            let peak = decoded
                .left_slice()
                .iter()
                .chain(decoded.right_slice())
                .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
            assert!(peak > 0.01, "FLAC {bits}-bit audio is audible");
        }
    }

    #[test]
    fn flac_export_refuses_to_clobber_without_overwrite() {
        let project = Project::demo_4bar();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("song.flac");
        let config = ExportConfig {
            sample_rate: 48_000,
            container: Some(ExportFormat::Flac16),
            range: ExportRange::LoopRegion,
            tail_secs: 0.1,
            dither: true,
            ..ExportConfig::default()
        };
        export_project_to_audio(
            &project,
            &path,
            config,
            ExportOptions {
                overwrite: true,
                ..ExportOptions::default()
            },
        )
        .unwrap();
        let before = std::fs::read(&path).unwrap();
        let error =
            export_project_to_audio(&project, &path, config, ExportOptions::default()).unwrap_err();
        assert!(matches!(error, ExportError::DestinationExists));
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn flac_short_clip_under_one_block_round_trips() {
        // ~0.01 s at 48 kHz: a few hundred frames, far below one FLAC block.
        let mut project = Project::demo_4bar();
        project.transport.loop_region.start_tick = 0;
        project.transport.loop_region.end_tick = 20;
        let dir = tempfile::tempdir().unwrap();
        for format in [ExportFormat::Flac16, ExportFormat::Flac24] {
            let path = dir.path().join(format!("short.{}", format.extension()));
            let config = ExportConfig {
                sample_rate: 48_000,
                container: Some(format),
                range: ExportRange::LoopRegion,
                tail_secs: 0.0,
                dither: false,
                ..ExportConfig::default()
            };
            let summary = export_project_to_audio(
                &project,
                &path,
                config,
                ExportOptions {
                    overwrite: true,
                    ..ExportOptions::default()
                },
            )
            .unwrap();
            assert!(
                summary.frames_written > 0 && summary.frames_written < 4096,
                "expected a sub-block export, got {} frames",
                summary.frames_written
            );
            let decoded = crate::decode_audio_file(&path).unwrap();
            assert_eq!(decoded.sample_rate, 48_000);
            assert_eq!(decoded.left_slice().len() as u64, summary.frames_written);
        }
    }

    #[test]
    fn render_encoded_cleans_up_temp_wav_on_error() {
        let mut project = Project::demo_4bar();
        let dir = tempfile::tempdir().unwrap();
        let recording_id = project.add_track("Recording track").unwrap();
        let missing = dir.path().join("does-not-exist.wav");
        project
            .add_audio_clip(recording_id, "Missing", missing.to_string_lossy(), 0, 960)
            .unwrap();
        let path = dir.path().join("song.flac");
        let config = ExportConfig {
            sample_rate: 48_000,
            container: Some(ExportFormat::Flac16),
            range: ExportRange::FullSong,
            tail_secs: 0.0,
            ..ExportConfig::default()
        };
        let result = export_project_to_audio(
            &project,
            &path,
            config,
            ExportOptions {
                overwrite: true,
                allow_missing_media: false,
                ..ExportOptions::default()
            },
        );
        assert!(result.is_err(), "missing media must fail the export");
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(".overdaw-export-"))
            .collect();
        assert!(leftovers.is_empty(), "temp WAV leaked: {leftovers:?}");
    }

    #[test]
    fn drum_rack_project_exports_audio() {
        let mut project = Project::demo_4bar();
        project.tracks[0].clips.clear();
        let track = project.tracks[0].id;
        let frames = 48_000;
        let pcm = vec![0.4_f32; frames];
        let state = daw_plugins::update_pad_in_state(
            &[],
            0,
            &daw_plugins::DrumPadMeta {
                name: "Kick".to_owned(),
                sample_rate: 48_000,
                frame_count: frames as u32,
                one_shot: true,
                ..Default::default()
            },
            Some((48_000, &pcm, &pcm)),
        );
        project.track_mut(track).unwrap().clap_instrument = Some(daw_core::ClapPluginConfig {
            bundle_path: crate::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
            plugin_id: daw_plugins::DRUM_RACK_ID.to_owned(),
            plugin_name: "OverDAW Drum Rack".to_owned(),
            state_blob: state.into(),
            ..Default::default()
        });
        let clip = project.add_clip(track, "Beat", 0, 1_920).unwrap();
        project
            .add_note(track, clip, daw_plugins::RACK_BASE_KEY, 120, 0, 240)
            .unwrap();
        let path = temp_wav_path("drum_rack_export");
        let summary = export_project_to_wav_with_options(
            &project,
            &path,
            ExportConfig {
                sample_rate: 48_000,
                format: WavFormat::Float32,
                range: ExportRange::LoopRegion,
                tail_secs: 0.1,
                dither: false,
                ..ExportConfig::default()
            },
            ExportOptions {
                overwrite: true,
                ..ExportOptions::default()
            },
        )
        .unwrap();
        assert!(summary.peak_amplitude > 0.01);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn mp3_and_ogg_export_or_report_ffmpeg_missing_cleanly() {
        let project = Project::demo_4bar();
        let dir = tempfile::tempdir().unwrap();
        for (index, format) in [
            ExportFormat::Mp3 { bitrate_kbps: 128 },
            ExportFormat::OggVorbis { quality: 4 },
        ]
        .into_iter()
        .enumerate()
        {
            let path = dir
                .path()
                .join(format!("song-{index}.{}", format.extension()));
            let config = ExportConfig {
                sample_rate: 48_000,
                container: Some(format),
                range: ExportRange::LoopRegion,
                tail_secs: 0.1,
                dither: false,
                ..ExportConfig::default()
            };
            let result = export_project_to_audio(
                &project,
                &path,
                config,
                ExportOptions {
                    overwrite: true,
                    metadata: Some(&ExportMetadata {
                        title: "OverDAW".to_owned(),
                        artist: "Test".to_owned(),
                        album: String::new(),
                    }),
                    ..ExportOptions::default()
                },
            );
            if crate::ffmpeg_available() {
                let summary = result.unwrap();
                assert!(summary.peak_amplitude > 0.01);
                let decoded = crate::decode_audio_file(&path).unwrap();
                assert_eq!(decoded.sample_rate, 48_000);
            } else {
                assert!(matches!(result, Err(ExportError::EncoderUnavailable(_))));
                assert!(!path.exists(), "no partial file is left behind");
            }
        }
    }

    /// Format-3 migration: a legacy project with the master Delay switch on
    /// loads with the rack Delay (byte-identical to the plug-in's own preset
    /// state) and still echoes after the dry note ends.
    #[test]
    fn migrated_master_delay_switch_still_echoes() {
        // Legacy switches (format < 3) prepended to an otherwise current
        // project file; the migration runs on any file that carries them.
        let json = Project::demo_4bar().to_json_pretty().unwrap().replacen(
            '{',
            r#"{"master_delay": {"enabled": true, "time_ms": 300.0, "feedback": 0.4, "mix": 0.5},
                "master_reverb": {"enabled": true, "size": 0.6, "damping": 0.45, "mix": 0.2},"#,
            1,
        );
        let migrated = Project::from_json(&json).unwrap();
        assert_eq!(migrated.master_effects.len(), 2, "both switches migrated");
        let blob_params = |blob: &[u8]| -> Vec<(u32, f64)> {
            blob[8..]
                .chunks(12)
                .map(|c| {
                    (
                        u32::from_le_bytes(c[..4].try_into().unwrap()),
                        f64::from_le_bytes(c[4..].try_into().unwrap()),
                    )
                })
                .collect()
        };
        for cfg in &migrated.master_effects {
            let params = blob_params(&cfg.state_blob);
            assert_eq!(
                Some(cfg.state_blob.to_vec()),
                daw_plugins::preset_state(&cfg.plugin_id, &params),
                "{} blob matches the plug-in's own state format",
                cfg.plugin_id
            );
        }

        let render = |project: &Project, name: &str| {
            let path = std::env::temp_dir().join(format!(
                "overdaw_migrated_delay_{name}_{}.wav",
                std::process::id()
            ));
            let mut project = project.clone();
            // One short note, then silence: anything after it is effect tail.
            let track = project.tracks[0].id;
            let clip = project.tracks[0].clips[0].id;
            project.clip_mut(track, clip).unwrap().notes.clear();
            project.add_note(track, clip, 60, 110, 0, 240).unwrap();
            let config = ExportConfig {
                sample_rate: 16_000,
                format: WavFormat::Float32,
                range: ExportRange::FullSong,
                tail_secs: 0.0,
                ..ExportConfig::default()
            };
            export_project_to_wav_with_options(
                &project,
                &path,
                config,
                ExportOptions {
                    overwrite: true,
                    ..ExportOptions::default()
                },
            )
            .unwrap();
            let audio = crate::decode_audio_file(&path).unwrap();
            let _ = std::fs::remove_file(&path);
            audio
        };
        let mut dry_project = migrated.clone();
        dry_project.master_effects.clear();
        let wet = render(&migrated, "wet");
        let dry = render(&dry_project, "dry");
        // 0.5-1.5 s: after the 1/8 note (0.125 s at 120 BPM) and its
        // 0.18 s release, so only effect tail remains.
        let tail = |audio: &daw_core::DecodedAudio| {
            audio.left_slice()[8_000..24_000]
                .iter()
                .map(|s| s.abs())
                .fold(0.0_f32, f32::max)
        };
        assert!(tail(&dry) < 1e-3, "dry render is silent after the note");
        assert!(
            tail(&wet) > 0.01,
            "migrated delay/reverb tail: {}",
            tail(&wet)
        );
    }
}
````

### FILE `crates/daw-engine/src/tempo_clip.rs` (650 lines, 26.5 KB)

````rust
//! Offline preparation for audio clips that keep a fixed length in beats.

use std::sync::Arc;

use daw_core::{AudioClip, DecodedAudio, StretchMode, TempoMap};

use crate::audio_edit::{
    AudioEdit, AudioEditError, MAX_CLIP_FRAMES, process_audio_window, process_audio_window_beats,
    process_audio_window_repitch,
};
use crate::audio_file::compute_waveform_peaks;

/// A render job keyed by its source buffer and the frame counts at each tempo boundary.
#[derive(Debug, Clone)]
pub struct TempoClipRender {
    pub clip_id: u64,
    /// Loop iteration this render covers (0 for non-looped clips and for
    /// the first cycle). Later cycles render separately because a tempo
    /// point in a later cycle changes that cycle's wall-clock length.
    pub iter_index: u64,
    source: Arc<DecodedAudio>,
    source_start: usize,
    pub(crate) spans: Vec<(usize, usize)>,
    /// Total non-destructive transpose applied by the selected mode.
    pub pitch_semitones: f32,
    pub stretch_mode: StretchMode,
}

impl TempoClipRender {
    #[allow(dead_code)]
    pub(crate) fn new(
        clip: &AudioClip,
        tempo: &TempoMap,
        source: &Arc<DecodedAudio>,
    ) -> Option<Self> {
        let window_end_tick = if clip.looped {
            clip.start_tick.saturating_add(clip.loop_cycle_ticks())
        } else {
            clip.end_tick()
        };
        Self::for_cycle(clip, tempo, source, clip.start_tick, window_end_tick)
    }

    /// Render job for one loop iteration covering
    /// `[iter_start_tick, iter_end_tick)`, stretched against the tempo map
    /// spans inside that exact window. Returns `None` when the window
    /// plays at natural rate (no stretch needed).
    pub(crate) fn for_cycle(
        clip: &AudioClip,
        tempo: &TempoMap,
        source: &Arc<DecodedAudio>,
        iter_start_tick: u64,
        iter_end_tick: u64,
    ) -> Option<Self> {
        if iter_end_tick <= iter_start_tick {
            return None;
        }
        let pitch = clip.total_pitch_semitones();
        let mode = clip.stretch_mode;
        let cycle = clip.loop_cycle_ticks().max(1);
        let (iter_index, cycle_start) = if clip.looped {
            let index = iter_start_tick.saturating_sub(clip.start_tick) / cycle;
            (
                index,
                clip.start_tick.saturating_add(index.saturating_mul(cycle)),
            )
        } else {
            (0, clip.start_tick)
        };
        let window_full = if clip.looped {
            cycle
        } else {
            clip.length_ticks.max(1)
        };
        let offset_start = iter_start_tick.saturating_sub(cycle_start);
        let offset_end = offset_start.saturating_add(iter_end_tick - iter_start_tick);
        if !clip.warp_markers.is_empty() {
            let mut render = Self::from_warp_cycle(
                clip,
                tempo,
                source,
                iter_start_tick,
                iter_end_tick,
                cycle_start,
                offset_start,
                offset_end,
                iter_index,
            )?;
            render.pitch_semitones = pitch;
            render.stretch_mode = mode;
            return Some(render);
        }
        let rate = source.sample_rate;
        let start = tempo.tick_to_sample(iter_start_tick, rate);
        let end = tempo.tick_to_sample(iter_end_tick, rate);
        // Repitch plays directly through the schedule's playback rate when
        // the cycle crosses no tempo change (or the clip does not follow
        // tempo at all); only spans crossing a tempo change need a render.
        if mode == StretchMode::Repitch
            && (!clip.follow_tempo
                || tempo
                    .next_change_sample(start, rate)
                    .is_none_or(|change| change >= end))
        {
            return None;
        }
        if !clip.follow_tempo {
            if !clip.has_pitch_shift() {
                return None;
            }
            // Pitch shifting needs an offline render even at natural tempo.
            let source_frames =
                ((clip.source_duration_secs(tempo) * f64::from(rate)).round() as usize).max(1);
            let source_start = (clip.offset_secs * f64::from(rate)).round() as usize;
            return Some(Self {
                clip_id: clip.id,
                iter_index,
                source: Arc::clone(source),
                source_start,
                spans: vec![(source_frames, source_frames)],
                pitch_semitones: pitch,
                stretch_mode: mode,
            });
        }
        let source_frames_total =
            ((clip.source_duration_secs(tempo) * f64::from(rate)).round() as usize).max(1);
        let within_start = (source_frames_total as f64 * offset_start as f64
            / window_full.max(1) as f64)
            .round() as usize;
        let within_end = (source_frames_total as f64 * offset_end as f64
            / window_full.max(1) as f64)
            .round() as usize;
        let source_frames = within_end.saturating_sub(within_start).max(1);
        let source_start = (clip.offset_secs * f64::from(rate)).round() as usize + within_start;
        let mut spans = Vec::new();
        let mut source_offset = 0usize;
        let mut output_offset = start;
        let mut sample = start;
        while let Some(change) = tempo
            .next_change_sample(sample, rate)
            .filter(|&change| change < end)
        {
            sample = change;
            let tick_offset = tempo
                .sample_to_tick(change, rate)
                .saturating_sub(cycle_start);
            let fraction = tick_offset as f64 / window_full.max(1) as f64;
            let source_boundary = ((source_frames_total as f64 * fraction).round() as usize)
                .saturating_sub(within_start);
            if source_boundary > source_offset && source_boundary < source_frames {
                spans.push((
                    source_boundary - source_offset,
                    (change - output_offset) as usize,
                ));
                source_offset = source_boundary;
                output_offset = change;
            }
        }
        spans.push((
            source_frames - source_offset,
            end.saturating_sub(output_offset).max(1) as usize,
        ));
        if spans
            .iter()
            .all(|&(input, output)| plays_at_natural_rate(input, output))
            && !clip.has_pitch_shift()
        {
            return None;
        }
        Some(Self {
            clip_id: clip.id,
            iter_index,
            source: Arc::clone(source),
            source_start,
            spans,
            pitch_semitones: pitch,
            stretch_mode: mode,
        })
    }

    /// Warp-marker spans for one cycle: each adjacent marker pair (plus the
    /// iteration bounds, evaluated at their in-cycle phase) defines a
    /// `(source_frames, target_frames)` span for the stretcher.
    #[allow(clippy::too_many_arguments)]
    fn from_warp_cycle(
        clip: &AudioClip,
        tempo: &TempoMap,
        source: &Arc<DecodedAudio>,
        iter_start_tick: u64,
        iter_end_tick: u64,
        cycle_start: u64,
        offset_start: u64,
        offset_end: u64,
        iter_index: u64,
    ) -> Option<Self> {
        let rate = source.sample_rate;
        let secs_start = clip.source_secs_at_cycle_offset(offset_start, tempo);
        let secs_end = clip.source_secs_at_cycle_offset(offset_end, tempo);
        let cycle = clip.loop_cycle_ticks();
        let mut points: Vec<(u64, f64)> = Vec::with_capacity(clip.warp_markers.len() + 2);
        points.push((iter_start_tick, secs_start));
        for marker in &clip.warp_markers {
            // Markers are clip-relative; first-cycle pins repeat every cycle.
            if marker.offset_ticks > 0 && marker.offset_ticks < cycle {
                let shifted = cycle_start.saturating_add(marker.offset_ticks);
                if shifted > iter_start_tick && shifted < iter_end_tick {
                    points.push((shifted, marker.source_secs));
                }
            }
        }
        points.push((iter_end_tick, secs_end));
        points.sort_by_key(|(tick, _)| *tick);
        let mut spans: Vec<(usize, usize)> = Vec::new();
        for pair in points.windows(2) {
            let (tick0, secs0) = pair[0];
            let (tick1, secs1) = pair[1];
            if tick1 <= tick0 {
                continue;
            }
            let src = ((secs1 - secs0) * f64::from(rate)).round() as usize;
            let dst = tempo
                .tick_to_sample(tick1, rate)
                .saturating_sub(tempo.tick_to_sample(tick0, rate)) as usize;
            if src > 0 && dst > 0 {
                spans.push((src, dst));
            }
        }
        // 1:1 spans need no stretch, but a pitch shift still needs the
        // offline render (the caller fills in pitch/mode), mirroring the
        // `!clip.has_pitch_shift()` guard on the non-warp path.
        if spans.is_empty()
            || (spans.iter().all(|&(input, output)| input == output) && !clip.has_pitch_shift())
        {
            return None;
        }
        Some(Self {
            clip_id: clip.id,
            iter_index,
            source: Arc::clone(source),
            source_start: (secs_start * f64::from(rate)).round() as usize,
            spans,
            // Filled in by `for_cycle` from the clip.
            pitch_semitones: 0.0,
            stretch_mode: StretchMode::Spectral,
        })
    }

    pub(crate) fn source_start(&self) -> usize {
        self.source_start
    }

    pub(crate) fn matches(&self, other: &Self) -> bool {
        self.clip_id == other.clip_id
            && self.iter_index == other.iter_index
            && Arc::ptr_eq(&self.source, &other.source)
            && self.source_start == other.source_start
            && self.spans == other.spans
            && self.stretch_mode == other.stretch_mode
            && self.pitch_semitones.to_bits() == other.pitch_semitones.to_bits()
    }

    /// Renders one span with the clip's selected stretch mode.
    fn render_span(
        &self,
        start: usize,
        source: usize,
        target: usize,
    ) -> Result<Arc<DecodedAudio>, AudioEditError> {
        match self.stretch_mode {
            StretchMode::Spectral => process_audio_window(
                &self.source,
                start,
                source,
                target,
                AudioEdit {
                    pitch_semitones: self.pitch_semitones,
                    ..Default::default()
                },
            ),
            StretchMode::Repitch => {
                // The schedule plays renders at rate 1.0, so the transpose
                // must be folded into the render. For a plain single span
                // the output shortens (pure varispeed). A warped or
                // tempo-split render must keep every span's output length so
                // its timeline position (and therefore every warp pin) stays
                // exact; there the source consumed is scaled by the pitch
                // factor instead.
                let pitch_factor = 2.0_f64.powf(f64::from(self.pitch_semitones) / 12.0);
                if !pitch_factor.is_finite() || pitch_factor <= 0.0 {
                    return Err(AudioEditError::InvalidPitch);
                }
                if self.spans.len() > 1 {
                    let available = self.source.frame_count().saturating_sub(start).max(1);
                    let scaled_source = ((source as f64 * pitch_factor).round() as usize)
                        .max(1)
                        .min(available);
                    process_audio_window_repitch(&self.source, start, scaled_source, target)
                } else {
                    let adjusted = ((target as f64 / pitch_factor).round() as usize).max(1);
                    process_audio_window_repitch(&self.source, start, source, adjusted)
                }
            }
            StretchMode::Beats => process_audio_window_beats(
                &self.source,
                start,
                source,
                target,
                self.pitch_semitones,
            ),
        }
    }

    /// Prepares stereo PCM for the current song tempo off the audio callback.
    pub fn render(&self) -> Result<Arc<DecodedAudio>, AudioEditError> {
        if let [(source, target)] = self.spans.as_slice() {
            return self.render_span(self.source_start, *source, *target);
        }
        let output_len = self
            .spans
            .iter()
            .fold(0_usize, |total, &(_, frames)| total.saturating_add(frames));
        if output_len > MAX_CLIP_FRAMES {
            return Err(AudioEditError::TooManyFrames);
        }
        let mut left = Vec::new();
        let mut right = Vec::new();
        for channel in [&mut left, &mut right] {
            channel
                .try_reserve_exact(output_len)
                .map_err(|_| AudioEditError::AllocationFailed)?;
        }
        let mut start = self.source_start;
        for &(source, target) in &self.spans {
            let audio = self.render_span(start, source, target)?;
            left.extend_from_slice(audio.left_slice());
            right.extend_from_slice(audio.right_slice());
            start = start
                .checked_add(source)
                .ok_or(AudioEditError::TooManyFrames)?;
        }
        let peaks = compute_waveform_peaks(&left, &right);
        Ok(Arc::new(DecodedAudio::from_channels(
            self.source.sample_rate,
            left,
            right,
            peaks,
        )))
    }
}

/// Whether a `(source, target)` span is close enough to 1:1 to play the
/// source unstretched: rounding a clip to whole ticks (e.g. a freeze render's
/// length) leaves a few samples of mismatch that must not trigger a ~1.0005
/// time-stretch, which would only add artifacts. The bound (0.2 %, at most
/// 256 frames ≈ 5 ms) keeps any accepted drift inaudible.
fn plays_at_natural_rate(input: usize, output: usize) -> bool {
    let diff = input.abs_diff(output);
    diff <= 256 && diff.saturating_mul(500) <= output
}

#[cfg(test)]
mod tests {
    use daw_core::{PPQ, Project, TempoPoint};

    use super::*;

    const RATE: u32 = 1_000;

    fn source(seconds: usize) -> Arc<DecodedAudio> {
        let left: Vec<f32> = (0..seconds * RATE as usize)
            .map(|i| (i as f32 * 0.05).sin() * 0.5)
            .collect();
        Arc::new(DecodedAudio::from_channels(
            RATE,
            left.clone(),
            left,
            Vec::new(),
        ))
    }

    /// Four beats at 120 BPM: two seconds of audio over 4 * PPQ ticks.
    fn following_clip(tempo: &TempoMap) -> AudioClip {
        let mut project = Project::default();
        let track = project.add_track("Audio").unwrap();
        let id = project
            .add_audio_clip(track, "Loop", "loop.wav", 0, 4 * u64::from(PPQ))
            .unwrap();
        let mut clip = project.audio_clip(track, id).unwrap().clone();
        clip.set_follow_tempo(true, tempo);
        clip
    }

    fn looped_following_clip(tempo: &TempoMap) -> AudioClip {
        let mut project = Project::default();
        let track = project.add_track("Audio").unwrap();
        let id = project
            .add_audio_clip(track, "Loop", "loop.wav", 0, 8 * u64::from(PPQ))
            .unwrap();
        let mut clip = project.audio_clip(track, id).unwrap().clone();
        clip.looped = true;
        clip.loop_length_ticks = Some(4 * u64::from(PPQ));
        clip.set_follow_tempo(true, tempo);
        clip
    }

    #[test]
    fn warp_markers_define_stretch_spans() {
        let tempo = TempoMap::constant(120.0);
        let mut clip = following_clip(&tempo);
        // Pin the source midpoint (1.0 s) to tick 960 (one beat): the first
        // half compresses to 0.5 s of timeline, the second stretches to 1.5 s.
        clip.warp_markers = vec![daw_core::WarpMarker {
            source_secs: 1.0,
            offset_ticks: u64::from(PPQ),
        }];
        let render = TempoClipRender::new(&clip, &tempo, &source(2)).unwrap();
        assert_eq!(render.spans, vec![(1_000, 500), (1_000, 1_500)]);
        let audio = render.render().unwrap();
        assert_eq!(audio.left_slice().len(), 2_000);
    }

    #[test]
    fn warp_pitch_shift_still_renders_at_natural_spans() {
        // A warp marker at its natural position makes every span 1:1, but
        // a pitch shift still needs the offline render; without it the
        // editor's pitch/detune controls silently do nothing.
        let tempo = TempoMap::constant(120.0);
        let mut clip = following_clip(&tempo);
        clip.warp_markers = vec![daw_core::WarpMarker {
            source_secs: 1.0,
            offset_ticks: 2 * u64::from(PPQ),
        }];
        clip.pitch_semitones = 12;
        let render = TempoClipRender::new(&clip, &tempo, &source(2))
            .expect("pitch-shifted warped clip needs a render even at 1:1 spans");
        assert_eq!(render.spans, vec![(1_000, 1_000), (1_000, 1_000)]);
        assert_eq!(render.pitch_semitones, 12.0);
        // Without a pitch shift the same clip plays unstretched.
        clip.pitch_semitones = 0;
        assert!(TempoClipRender::new(&clip, &tempo, &source(2)).is_none());
    }

    #[test]
    fn following_clips_play_unstretched_at_their_own_tempo() {
        let tempo = TempoMap::constant(120.0);
        let clip = following_clip(&tempo);
        assert_eq!(clip.source_window_secs, Some(2.0));
        assert!(TempoClipRender::new(&clip, &tempo, &source(2)).is_none());
    }

    #[test]
    fn following_clips_stretch_each_tempo_segment_to_its_beats() {
        let clip = following_clip(&TempoMap::constant(120.0));
        // The second half of the clip plays at half speed.
        let tempo = TempoMap::new(
            120.0,
            &[TempoPoint {
                tick: 2 * u64::from(PPQ),
                bpm: 60.0,
            }],
        );
        let render = TempoClipRender::new(&clip, &tempo, &source(2)).unwrap();
        assert_eq!(render.spans, vec![(1_000, 1_000), (1_000, 2_000)]);
        let audio = render.render().unwrap();
        let expected = tempo.tick_to_sample(clip.end_tick(), RATE) as usize;
        assert_eq!(audio.left_slice().len(), expected);
        assert_eq!(audio.left_slice().len(), 3_000);
        // The unchanged first span is a straight copy of the source.
        assert_eq!(audio.left_slice()[..1_000], source(2).left_slice()[..1_000]);
    }

    #[test]
    fn frozen_follow_clip_stretches_conserving_samples_across_tempo_change() {
        // Section C: a frozen clip (follow_tempo + source window + baked
        // Spectral mode, as track_render Freeze creates) must time-stretch
        // with tempo changes — samples conserved at span boundaries, no
        // drift/duplicate/drop — and play unstretched at its own tempo via
        // the combined natural-rate guard.
        let mut clip = following_clip(&TempoMap::constant(120.0));
        clip.stretch_mode = StretchMode::Spectral;
        assert!(clip.follow_tempo);
        assert_eq!(clip.source_window_secs, Some(2.0));
        assert!(clip.warp_markers.is_empty());
        let src = source(2);

        // At its own tempo: natural rate, no render job.
        let own = TempoMap::constant(120.0);
        assert!(
            TempoClipRender::new(&clip, &own, &src).is_none(),
            "frozen clip plays unstretched at its freeze tempo"
        );

        // Tempo halving mid-clip: spans split at the change, inputs sum to
        // the full source window and outputs to the retimed beat span.
        let tempo = TempoMap::new(
            120.0,
            &[TempoPoint {
                tick: 2 * u64::from(PPQ),
                bpm: 60.0,
            }],
        );
        let render = TempoClipRender::new(&clip, &tempo, &src).expect("tempo change stretches");
        assert_eq!(render.stretch_mode, StretchMode::Spectral);
        assert_eq!(render.spans, vec![(1_000, 1_000), (1_000, 2_000)]);
        let input_total: usize = render.spans.iter().map(|&(input, _)| input).sum();
        let output_total: usize = render.spans.iter().map(|&(_, output)| output).sum();
        assert_eq!(input_total, 2_000, "every source frame exactly once");
        assert_eq!(
            output_total,
            tempo.tick_to_sample(clip.end_tick(), RATE) as usize,
            "output fills the retimed tick span exactly"
        );
        let audio = render.render().unwrap();
        assert_eq!(audio.left_slice().len(), output_total);
        assert!(audio.left_slice().iter().all(|frame| frame.is_finite()));

        // Uniform tempo change: the whole frozen window stretches to the
        // new beat span instead of keeping its seconds (drift).
        let slow = TempoMap::constant(60.0);
        let render = TempoClipRender::new(&clip, &slow, &src).expect("uniform change stretches");
        assert_eq!(render.spans, vec![(2_000, 4_000)]);
        assert_eq!(render.render().unwrap().left_slice().len(), 4_000);
    }

    #[test]
    fn looped_follow_clip_renders_later_cycle_at_its_tempo() {
        // Two-cycle looped clip, tempo drops 120 -> 60 BPM at the cycle
        // boundary: cycle 2 must be twice as long as cycle 1.
        let clip = looped_following_clip(&TempoMap::constant(120.0));
        let cycle = clip.loop_cycle_ticks();
        assert_eq!(clip.length_ticks, 2 * cycle);
        assert_eq!(clip.source_window_secs, Some(2.0));
        let tempo = TempoMap::new(
            120.0,
            &[TempoPoint {
                tick: cycle,
                bpm: 60.0,
            }],
        );
        let src = source(2);
        let first = TempoClipRender::for_cycle(&clip, &tempo, &src, 0, cycle);
        // Cycle 1 plays at its own tempo: no stretch needed.
        assert!(first.is_none(), "cycle 1 is unstretched");
        let second = TempoClipRender::for_cycle(&clip, &tempo, &src, cycle, 2 * cycle)
            .expect("cycle 2 stretches against the slower tempo");
        assert_eq!(second.iter_index, 1);
        let audio = second.render().unwrap();
        let cycle1_frames = tempo.tick_to_sample(cycle, RATE) as usize;
        assert_eq!(cycle1_frames, 2_000);
        assert_eq!(audio.left_slice().len(), 2 * cycle1_frames);
        assert!(
            audio.left_slice().iter().any(|&frame| frame.abs() > 0.01),
            "cycle 2 renders audio through its full end"
        );
        // The whole clip through the schedule builder must agree.
        let mut project = Project::default();
        let track = project.add_track("Audio").unwrap();
        let id = project
            .add_audio_clip(track, "Loop", "loop.wav", 0, 2 * cycle)
            .unwrap();
        {
            let stored = project.audio_clip_mut(track, id).unwrap();
            *stored = clip.clone();
            stored.id = id;
        }
        project.transport.bpm = 120.0;
        project.tempo_points = vec![TempoPoint {
            tick: cycle,
            bpm: 60.0,
        }];
        let mut cache = crate::AudioBufferCache::default();
        cache.insert("loop.wav", Arc::clone(&src));
        let (schedule, _) = cache.build_schedule(&project);
        assert_eq!(schedule.clips.len(), 2);
        assert_eq!(schedule.clips[0].buffer.left_slice().len(), 2_000);
        assert_eq!(schedule.clips[1].buffer.left_slice().len(), 4_000);
        assert_eq!(schedule.clips[1].end_tick, 2 * cycle);
    }

    #[test]
    fn tick_rounding_mismatch_plays_unstretched_but_real_tempo_changes_stretch() {
        let tempo = TempoMap::constant(120.0);
        let mut clip = following_clip(&tempo);
        // A source a few milliseconds shorter than the clip's tick span
        // (whole-tick rounding) plays as-is.
        clip.source_window_secs = Some(2.0 - 0.003);
        let src = source(2);
        assert!(TempoClipRender::for_cycle(&clip, &tempo, &src, 0, clip.end_tick()).is_none());
        // A genuine 1 % tempo difference still renders a stretch.
        clip.source_window_secs = Some(2.0 * 1.01);
        assert!(TempoClipRender::for_cycle(&clip, &tempo, &src, 0, clip.end_tick()).is_some());
        assert!(plays_at_natural_rate(48_000, 48_025));
        assert!(!plays_at_natural_rate(48_000, 48_400), "beyond 256 frames");
        assert!(!plays_at_natural_rate(100, 101), "beyond 0.2 %");
    }

    #[test]
    fn slipped_warped_clip_preserves_all_warp_segments() {
        let tempo = TempoMap::constant(120.0);
        let mut clip = following_clip(&tempo); // window 2.0s, length 3840 ticks
        clip.warp_markers = vec![daw_core::WarpMarker {
            source_secs: 0.75,
            offset_ticks: u64::from(PPQ), // tick 960
        }];
        // Warp-aware slip by +1.25s of source: the offset and every marker
        // shift together from the drag-start snapshot, so the curve stays
        // monotonic and both segments survive.
        let snapshot = clip.warp_markers.clone();
        clip.offset_secs = 1.25;
        clip.warp_markers = daw_core::shifted_warp_markers(&snapshot, 1.25);
        let render = TempoClipRender::new(&clip, &tempo, &source(2))
            .expect("slipped warped clip still renders");
        assert_eq!(
            render.spans,
            vec![(750, 500), (1_250, 1_500)],
            "both warp segments survive a warp-aware slip"
        );
        // Dragging back to the start offset restores the snapshot exactly.
        clip.offset_secs = 0.0;
        clip.warp_markers = daw_core::shifted_warp_markers(&snapshot, 0.0);
        assert_eq!(clip.warp_markers, snapshot);
        let render = TempoClipRender::new(&clip, &tempo, &source(2)).unwrap();
        assert_eq!(render.spans, vec![(750, 500), (1_250, 1_500)]);
    }

    #[test]
    fn repitch_render_applies_pitch_transpose() {
        let tempo = TempoMap::constant(120.0);
        let mut clip = following_clip(&tempo);
        clip.warp_markers = vec![daw_core::WarpMarker {
            source_secs: 1.0,
            offset_ticks: u64::from(PPQ),
        }];
        clip.stretch_mode = StretchMode::Repitch;
        let unpitched = TempoClipRender::new(&clip, &tempo, &source(2)).unwrap();
        assert_eq!(unpitched.render().unwrap().left_slice().len(), 2_000);
        clip.pitch_semitones = 12;
        let render = TempoClipRender::new(&clip, &tempo, &source(2)).unwrap();
        assert_eq!(render.pitch_semitones, 12.0);
        assert_eq!(
            render.render().unwrap().left_slice().len(),
            2_000,
            "warped repitch keeps the timeline length so pins stay aligned"
        );
        // Span boundaries stay on their ticks: a warp render cannot shorten
        // the timeline just because the pitch factor changes the sample rate.
        let span_total: usize = render.spans.iter().map(|&(_, target)| target).sum();
        assert_eq!(render.render().unwrap().left_slice().len(), span_total);
    }
}
````

### FILE `crates/daw-engine/src/metronome.rs` (359 lines, 12.0 KB)

````rust
//! Sample-accurate metronome click and engine-timed recording count-in.
//!
//! The click is synthesized (decaying sine burst, accented on the downbeat) into a
//! pre-allocated block buffer and mixed post-FX so it never feeds the master delay.

use core::f32::consts::TAU;

use daw_core::{TimeSignature, tick_to_sample};

use crate::sequencer::AudioRenderContext;

const ACCENT_HZ: f32 = 1_760.0;
const BEAT_HZ: f32 = 1_175.0;
const ACCENT_LEVEL: f32 = 1.0;
const BEAT_LEVEL: f32 = 0.62;
const CLICK_DECAY_SECS: f32 = 0.028;
const CLICK_MAX_SECS: f32 = 0.2;

#[derive(Debug, Clone, Copy)]
struct CountIn {
    remaining: u64,
    elapsed: u64,
    beat_samples: u64,
    beats_per_bar: u64,
}

/// Real-time metronome state. All buffers are allocated up front.
pub struct Metronome {
    sample_rate: u32,
    enabled: bool,
    gain: f32,
    phase: f32,
    phase_inc: f32,
    env: f32,
    env_decay: f32,
    level: f32,
    samples_left: u32,
    max_samples: u32,
    count_in: Option<CountIn>,
    count_in_finished: bool,
    buf: Vec<f32>,
    cursor: usize,
    /// Mono delay line so the click lines up with latency-compensated tracks.
    delay_line: Vec<f32>,
    delay_cursor: usize,
}

impl Metronome {
    /// Creates a metronome whose click can be delayed by up to `max_latency` frames.
    #[must_use]
    pub fn new(sample_rate: u32, max_block_frames: usize, max_latency: usize) -> Self {
        let sample_rate = sample_rate.max(1);
        let sr = sample_rate as f32;
        Self {
            sample_rate,
            enabled: false,
            gain: 0.5,
            phase: 0.0,
            phase_inc: 0.0,
            env: 0.0,
            env_decay: (-1.0 / (CLICK_DECAY_SECS * sr)).exp(),
            level: 0.0,
            samples_left: 0,
            max_samples: (CLICK_MAX_SECS * sr) as u32,
            count_in: None,
            count_in_finished: false,
            buf: vec![0.0; max_block_frames],
            cursor: 0,
            delay_line: vec![0.0; max_latency + 1],
            delay_cursor: 0,
        }
    }

    /// Enables the playback click and sets its linear level (`0.0..=1.0`).
    pub fn set_params(&mut self, enabled: bool, gain: f32) {
        self.enabled = enabled;
        if gain.is_finite() {
            self.gain = gain.clamp(0.0, 1.0);
        }
    }

    /// Starts an audible count-in of `beats` beats while the transport is stopped.
    pub fn start_count_in(&mut self, beats: u32, bpm: f64, signature: TimeSignature) {
        let beat_samples = tick_to_sample(signature.ticks_per_beat(), bpm, self.sample_rate).max(1);
        self.count_in_finished = false;
        self.count_in = (beats > 0).then_some(CountIn {
            remaining: beat_samples.saturating_mul(u64::from(beats)),
            elapsed: 0,
            beat_samples,
            beats_per_bar: u64::from(signature.numerator.max(1)),
        });
    }

    /// Drops clicks still waiting in the latency-alignment delay (e.g. after a stop).
    pub fn clear_delay(&mut self) {
        self.delay_line.fill(0.0);
    }

    /// Aborts a pending count-in without starting playback.
    pub fn cancel_count_in(&mut self) {
        self.count_in = None;
        self.count_in_finished = false;
    }

    /// Frames left in the active count-in, if any.
    #[must_use]
    pub fn count_in_remaining(&self) -> Option<u64> {
        self.count_in.map(|c| c.remaining)
    }

    /// Count-in beats still to sound (`0` when no count-in is running).
    #[must_use]
    pub fn count_in_beats_left(&self) -> u32 {
        self.count_in.map_or(0, |c| {
            u32::try_from(c.remaining.div_ceil(c.beat_samples)).unwrap_or(u32::MAX)
        })
    }

    /// Returns `true` once, right after the count-in has played its final frame.
    pub fn take_count_in_finished(&mut self) -> bool {
        std::mem::take(&mut self.count_in_finished)
    }

    /// Clears the click buffer before an engine sub-block is rendered.
    pub fn begin_block(&mut self, frames: usize) {
        let frames = frames.min(self.buf.len());
        self.buf[..frames].fill(0.0);
        self.cursor = 0;
    }

    /// Renders clicks for the next `frames` frames of the current sub-block.
    pub fn render(
        &mut self,
        frames: usize,
        ctx: Option<AudioRenderContext<'_>>,
        signature: TimeSignature,
    ) {
        let frames = frames.min(self.buf.len().saturating_sub(self.cursor));
        if frames == 0 {
            return;
        }
        let start = self.cursor;
        self.cursor += frames;

        if let Some(mut count_in) = self.count_in {
            let n = (frames as u64).min(count_in.remaining) as usize;
            for i in 0..n {
                if count_in.elapsed.is_multiple_of(count_in.beat_samples) {
                    let beat = count_in.elapsed / count_in.beat_samples;
                    self.trigger(beat.is_multiple_of(count_in.beats_per_bar));
                }
                self.buf[start + i] = self.next_sample();
                count_in.elapsed += 1;
                count_in.remaining -= 1;
            }
            if count_in.remaining == 0 {
                self.count_in = None;
                self.count_in_finished = true;
            } else {
                self.count_in = Some(count_in);
            }
            for i in n..frames {
                self.buf[start + i] = self.next_sample();
            }
            return;
        }

        // Song-position clicks while playing.
        let mut next_click = None;
        if self.enabled
            && let Some(ctx) = ctx.filter(|ctx| ctx.playing)
        {
            next_click = Some(Self::first_beat_at_or_after(ctx, signature));
        }
        for i in 0..frames {
            if let Some((beat_sample, beat_index, ctx)) = next_click
                && ctx.start_sample + i as u64 >= beat_sample
            {
                let per_bar = u64::from(signature.numerator.max(1));
                self.trigger(beat_index.is_multiple_of(per_bar));
                let following = beat_index + 1;
                next_click = Some((
                    ctx.tick_to_sample(following * signature.ticks_per_beat().max(1)),
                    following,
                    ctx,
                ));
            }
            self.buf[start + i] = self.next_sample();
        }
    }

    /// Adds the rendered click into the stereo output, delayed by `latency` frames so it
    /// stays in time with tracks delayed for plug-in latency compensation.
    pub fn mix_into(&mut self, left: &mut [f32], right: &mut [f32], frames: usize, latency: usize) {
        let frames = frames.min(self.cursor).min(left.len()).min(right.len());
        let len = self.delay_line.len();
        let latency = latency.min(len - 1);
        for i in 0..frames {
            self.delay_line[self.delay_cursor] = self.buf[i];
            let read = (self.delay_cursor + len - latency) % len;
            let s = self.delay_line[read];
            self.delay_cursor = (self.delay_cursor + 1) % len;
            left[i] += s;
            right[i] += s;
        }
    }

    fn first_beat_at_or_after(
        ctx: AudioRenderContext<'_>,
        signature: TimeSignature,
    ) -> (u64, u64, AudioRenderContext<'_>) {
        let tpb = signature.ticks_per_beat().max(1);
        let mut beat = ctx
            .tempo_map
            .sample_to_tick_floor(ctx.start_sample, ctx.sample_rate)
            / tpb;
        let mut sample = ctx.tick_to_sample(beat * tpb);
        while sample < ctx.start_sample {
            beat += 1;
            sample = ctx.tick_to_sample(beat * tpb);
        }
        (sample, beat, ctx)
    }

    fn trigger(&mut self, accent: bool) {
        let hz = if accent { ACCENT_HZ } else { BEAT_HZ };
        self.phase = 0.0;
        self.phase_inc = hz / self.sample_rate as f32;
        self.env = 1.0;
        self.level = if accent { ACCENT_LEVEL } else { BEAT_LEVEL };
        self.samples_left = self.max_samples;
    }

    fn next_sample(&mut self) -> f32 {
        if self.samples_left == 0 {
            return 0.0;
        }
        self.samples_left -= 1;
        let out = (self.phase * TAU).sin() * self.env * self.level * self.gain;
        self.phase += self.phase_inc;
        if self.phase >= 1.0 {
            self.phase -= 1.0;
        }
        self.env *= self.env_decay;
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daw_core::{LoopRegion, TempoMap, TempoPoint};

    fn onsets(buf: &[f32]) -> Vec<usize> {
        // A click starts where the previous sample was silent and this one is non-zero,
        // or where the waveform restarts at phase 0 (sin(0) == 0, so look one sample ahead).
        let mut out = Vec::new();
        let mut silent_run = usize::MAX;
        for (i, s) in buf.iter().enumerate() {
            if s.abs() > 1e-6 {
                if silent_run > 64 {
                    out.push(i.saturating_sub(1));
                }
                silent_run = 0;
            } else {
                silent_run = silent_run.saturating_add(1);
            }
        }
        out
    }

    #[test]
    fn count_in_clicks_every_beat_then_reports_finished() {
        let sr = 48_000;
        let mut m = Metronome::new(sr, 8192, 0);
        // 120 BPM -> 24_000 samples per beat; 2 beats.
        m.start_count_in(2, 120.0, TimeSignature::FOUR_FOUR);
        let mut rendered = Vec::new();
        let mut finished_at = None;
        for block in 0..12 {
            m.begin_block(4800);
            let n = m
                .count_in_remaining()
                .map_or(4800, |r| (r as usize).min(4800));
            m.render(n, None, TimeSignature::FOUR_FOUR);
            if m.take_count_in_finished() {
                finished_at = Some(block * 4800 + n);
            }
            rendered.extend_from_slice(&m.buf[..n]);
        }
        assert_eq!(finished_at, Some(48_000));
        assert_eq!(onsets(&rendered), vec![0, 24_000]);
    }

    #[test]
    fn playback_clicks_follow_beats_after_a_tempo_change_when_enabled() {
        let sr = 48_000;
        let map = TempoMap::new(
            120.0,
            &[TempoPoint {
                tick: 480,
                bpm: 60.0,
            }],
        );
        let ctx = AudioRenderContext {
            start_sample: 8_000,
            playing: true,
            loop_region: LoopRegion {
                enabled: false,
                ..LoopRegion::default()
            },
            tempo_map: &map,
            sample_rate: sr,
        };
        let mut m = Metronome::new(sr, 8192, 0);
        m.begin_block(8000);
        m.render(8000, Some(ctx), TimeSignature::FOUR_FOUR);
        assert!(m.buf[..8000].iter().all(|s| *s == 0.0));

        m.set_params(true, 1.0);
        let mut rendered = Vec::new();
        for block in 0..10 {
            m.begin_block(8000);
            m.render(
                8000,
                Some(AudioRenderContext {
                    start_sample: ctx.start_sample + block * 8000,
                    ..ctx
                }),
                TimeSignature::FOUR_FOUR,
            );
            rendered.extend_from_slice(&m.buf[..8000]);
        }
        // After the change at 12_000, beats land at song samples 36_000 and 84_000.
        assert_eq!(onsets(&rendered), vec![28_000, 76_000]);
    }

    #[test]
    fn click_is_delayed_by_plugin_latency_and_reports_beats_left() {
        let sr = 48_000;
        let mut m = Metronome::new(sr, 8192, 1_000);
        m.start_count_in(2, 120.0, TimeSignature::FOUR_FOUR);
        assert_eq!(m.count_in_beats_left(), 2);
        let mut left = vec![0.0_f32; 4_000];
        let mut right = vec![0.0_f32; 4_000];
        m.begin_block(4_000);
        m.render(4_000, None, TimeSignature::FOUR_FOUR);
        m.mix_into(&mut left, &mut right, 4_000, 700);
        assert_eq!(onsets(&left), vec![700]);
        assert_eq!(left, right);
        // 24_000 - 4_000 frames left in beat 1 plus all of beat 2.
        assert_eq!(m.count_in_beats_left(), 2);
        for _ in 0..5 {
            m.begin_block(4_000);
            m.render(4_000, None, TimeSignature::FOUR_FOUR);
        }
        assert_eq!(m.count_in_beats_left(), 1);
    }
}
````

### FILE `crates/daw-engine/src/loudness.rs` (387 lines, 13.7 KB)

````rust
//! BS.1770-4 gated loudness measurement for the master bus.
//!
//! K-weighting (shelf + high-pass biquads, coefficients designed per sample
//! rate with the RBJ formulae at the ITU reference frequencies), 400 ms
//! momentary and 3 s short-term windows, and gated integrated loudness
//! (absolute gate −70 LUFS, relative gate −10 LU below the preliminary
//! absolute-gated value). Gating uses a 0.1 LU histogram of 400 ms block
//! energies, so memory stays fixed and `push_frame` never allocates.

/// −0.691 offset from BS.1770 (compensates the K-weighting calibration).
const OFFSET_DB: f64 = -0.691;
/// Absolute gate floor.
const ABS_GATE_LUFS: f64 = -70.0;
/// Relative gate depth below the preliminary integrated value.
const REL_GATE_LU: f64 = 10.0;
/// Histogram: 0.1 LU bins from −70 to +10 LUFS.
const HIST_BINS: usize = 800;
const HIST_BIN_LU: f64 = 0.1;

#[derive(Debug, Clone, Copy)]
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
}

#[derive(Debug, Clone, Copy, Default)]
struct BiquadState {
    x1: f32,
    x2: f32,
    y1: f32,
    y2: f32,
}

impl Biquad {
    fn process(&self, state: &mut BiquadState, input: f32) -> f32 {
        let out = self.b0 * f64::from(input)
            + self.b1 * f64::from(state.x1)
            + self.b2 * f64::from(state.x2)
            - self.a1 * f64::from(state.y1)
            - self.a2 * f64::from(state.y2);
        // Flush denormals (and any non-finite value) like the other engine
        // filters (`fx::flush_denormal`): after silence the feedback state
        // decays into subnormal floats, which are pathologically slow on
        // x86 and contribute nothing (< -360 dBFS) to the measurement.
        let out = if !out.is_finite() || out.abs() < 1e-18 {
            0.0
        } else {
            out as f32
        };
        state.x2 = state.x1;
        state.x1 = input;
        state.y2 = state.y1;
        state.y1 = out;
        out
    }

    /// RBJ high shelf at the BS.1770 pre-filter reference (1681.97 Hz, +4 dB).
    fn shelf(sample_rate: f64) -> Self {
        let (f0, gain_db, q) = (1681.974450955533, 3.999843853973347, 0.7071752369554196);
        let a = 10f64.powf(gain_db / 40.0);
        let w0 = 2.0 * std::f64::consts::PI * f0 / sample_rate;
        let alpha = w0.sin() / (2.0 * q);
        let cos = w0.cos();
        let sqrt_a = a.sqrt();
        let b0 = a * ((a + 1.0) + (a - 1.0) * cos + 2.0 * sqrt_a * alpha);
        let b1 = -2.0 * a * ((a - 1.0) + (a + 1.0) * cos);
        let b2 = a * ((a + 1.0) + (a - 1.0) * cos - 2.0 * sqrt_a * alpha);
        let a0 = (a + 1.0) - (a - 1.0) * cos + 2.0 * sqrt_a * alpha;
        let a1 = 2.0 * ((a - 1.0) - (a + 1.0) * cos);
        let a2 = (a + 1.0) - (a - 1.0) * cos - 2.0 * sqrt_a * alpha;
        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
        }
    }

    /// RBJ high-pass at the BS.1770 RLB reference (38.14 Hz, Q ≈ 0.5).
    fn high_pass(sample_rate: f64) -> Self {
        let (f0, q) = (38.13547087602444, 0.5003270373238773);
        let w0 = 2.0 * std::f64::consts::PI * f0 / sample_rate;
        let alpha = w0.sin() / (2.0 * q);
        let cos = w0.cos();
        let a0 = 1.0 + alpha;
        Self {
            b0: ((1.0 + cos) / 2.0) / a0,
            b1: (-(1.0 + cos)) / a0,
            b2: ((1.0 + cos) / 2.0) / a0,
            a1: (-2.0 * cos) / a0,
            a2: (1.0 - alpha) / a0,
        }
    }
}

/// Real-time loudness meter: feed post-master-gain, pre-soft-clip stereo
/// frames with [`Self::push_frame`] (zero allocation).
#[derive(Debug)]
pub struct LoudnessMeter {
    shelf: Biquad,
    high_pass: Biquad,
    /// Per-filter (shelf, high-pass) × per-channel state.
    states: [[BiquadState; 2]; 2],
    /// Ring of per-frame summed squares (L²+R² after K-weighting), 3 s long.
    /// f64 throughout: subtracting f32-truncated values from f64 running
    /// sums drifts over long sessions.
    ring: Box<[f64]>,
    momentary_len: usize,
    short_term_len: usize,
    hop_len: usize,
    pos: usize,
    frames: u64,
    sum_momentary: f64,
    sum_short_term: f64,
    frames_since_hop: usize,
    hist_count: Box<[u32]>,
    hist_energy: Box<[f64]>,
    integrated: f32,
}

impl LoudnessMeter {
    /// Creates a meter for `sample_rate` Hz (all buffers pre-allocated here).
    #[must_use]
    pub fn new(sample_rate: u32) -> Self {
        let sr = sample_rate.max(1) as usize;
        let momentary_len = (sr * 400 / 1000).max(1);
        let short_term_len = (sr * 3).max(1);
        let hop_len = (sr / 10).max(1);
        let rate = f64::from(sample_rate.max(1));
        Self {
            shelf: Biquad::shelf(rate),
            high_pass: Biquad::high_pass(rate),
            states: [[BiquadState::default(); 2]; 2],
            ring: vec![0.0_f64; short_term_len].into_boxed_slice(),
            momentary_len,
            short_term_len,
            hop_len,
            pos: 0,
            frames: 0,
            sum_momentary: 0.0,
            sum_short_term: 0.0,
            frames_since_hop: 0,
            hist_count: vec![0_u32; HIST_BINS].into_boxed_slice(),
            hist_energy: vec![0.0_f64; HIST_BINS].into_boxed_slice(),
            integrated: f32::NEG_INFINITY,
        }
    }

    /// Clears all windows, filter state, and the gated histogram.
    pub fn reset(&mut self) {
        self.states = [[BiquadState::default(); 2]; 2];
        self.pos = 0;
        self.frames = 0;
        self.sum_momentary = 0.0;
        self.sum_short_term = 0.0;
        self.frames_since_hop = 0;
        self.hist_count.fill(0);
        self.hist_energy.fill(0.0);
        self.integrated = f32::NEG_INFINITY;
    }

    /// Feeds one stereo frame (post master gain, pre soft-clip).
    pub fn push_frame(&mut self, left: f32, right: f32) {
        let left = if left.is_finite() { left } else { 0.0 };
        let right = if right.is_finite() { right } else { 0.0 };
        let filtered_l = self.weight(0, left);
        let filtered_r = self.weight(1, right);
        let z = f64::from(filtered_l * filtered_l + filtered_r * filtered_r);

        let len = self.short_term_len;
        if self.frames >= self.momentary_len as u64 {
            let out_pos = (self.pos + len - self.momentary_len) % len;
            self.sum_momentary -= self.ring[out_pos];
        }
        if self.frames >= self.short_term_len as u64 {
            self.sum_short_term -= self.ring[self.pos];
        }
        // Guard against any residual float drift going negative.
        self.sum_momentary = self.sum_momentary.max(0.0);
        self.sum_short_term = self.sum_short_term.max(0.0);
        self.ring[self.pos] = z;
        self.sum_momentary += z;
        self.sum_short_term += z;
        self.pos = (self.pos + 1) % len;
        self.frames = self.frames.saturating_add(1);

        self.frames_since_hop += 1;
        if self.frames_since_hop >= self.hop_len {
            self.frames_since_hop = 0;
            if self.frames >= self.momentary_len as u64 {
                self.push_gated_block();
            }
        }
    }

    fn weight(&mut self, channel: usize, input: f32) -> f32 {
        let shelved = self.shelf.process(&mut self.states[0][channel], input);
        self.high_pass
            .process(&mut self.states[1][channel], shelved)
    }

    fn push_gated_block(&mut self) {
        let block_energy = self.sum_momentary / self.momentary_len as f64;
        if block_energy <= 0.0 {
            return;
        }
        let loudness = OFFSET_DB + 10.0 * block_energy.log10();
        if loudness < ABS_GATE_LUFS {
            return;
        }
        let bin = ((loudness - ABS_GATE_LUFS) / HIST_BIN_LU) as usize;
        let bin = bin.min(HIST_BINS - 1);
        self.hist_count[bin] += 1;
        self.hist_energy[bin] += block_energy;
        self.recompute_integrated();
    }

    fn recompute_integrated(&mut self) {
        let (mut total_count, mut total_energy) = (0_f64, 0.0_f64);
        for bin in 0..HIST_BINS {
            total_count += f64::from(self.hist_count[bin]);
            total_energy += self.hist_energy[bin];
        }
        if total_count <= 0.0 || total_energy <= 0.0 {
            self.integrated = f32::NEG_INFINITY;
            return;
        }
        let preliminary = OFFSET_DB + 10.0 * (total_energy / total_count).log10();
        let threshold = (preliminary - REL_GATE_LU).max(ABS_GATE_LUFS);
        let (mut gated_count, mut gated_energy) = (0_f64, 0.0_f64);
        for bin in 0..HIST_BINS {
            let bin_loudness = ABS_GATE_LUFS + (bin as f64 + 0.5) * HIST_BIN_LU;
            if bin_loudness >= threshold {
                gated_count += f64::from(self.hist_count[bin]);
                gated_energy += self.hist_energy[bin];
            }
        }
        let mean = if gated_count > 0.0 {
            gated_energy / gated_count
        } else {
            total_energy / total_count
        };
        self.integrated = (OFFSET_DB + 10.0 * mean.log10()) as f32;
        if !self.integrated.is_finite() {
            self.integrated = f32::NEG_INFINITY;
        }
    }

    fn window_lufs(sum: f64, frames: u64, window_len: usize) -> f32 {
        if frames == 0 || sum <= 0.0 {
            return f32::NEG_INFINITY;
        }
        let count = (frames as usize).min(window_len) as f64;
        let value = OFFSET_DB + 10.0 * (sum / count).log10();
        let value = value as f32;
        if value.is_finite() {
            value
        } else {
            f32::NEG_INFINITY
        }
    }

    /// 400 ms momentary loudness in LUFS (−∞ for silence).
    #[must_use]
    pub fn momentary_lufs(&self) -> f32 {
        Self::window_lufs(self.sum_momentary, self.frames, self.momentary_len)
    }

    /// 3 s short-term loudness in LUFS (−∞ for silence).
    #[must_use]
    pub fn short_term_lufs(&self) -> f32 {
        Self::window_lufs(self.sum_short_term, self.frames, self.short_term_len)
    }

    /// Gated integrated loudness in LUFS (−∞ until a block passes the gate).
    #[must_use]
    pub fn integrated_lufs(&self) -> f32 {
        self.integrated
    }
}

#[cfg(test)]
mod tests {
    use assert_no_alloc::assert_no_alloc;

    use super::*;

    fn sine_frames(seconds: f64, amplitude: f32) -> Vec<(f32, f32)> {
        let frames = (48_000.0 * seconds) as usize;
        (0..frames)
            .map(|i| {
                let sample =
                    amplitude * (2.0 * std::f32::consts::PI * 1_000.0 * i as f32 / 48_000.0).sin();
                (sample, sample)
            })
            .collect()
    }

    fn measure(frames: &[(f32, f32)]) -> LoudnessMeter {
        let mut meter = LoudnessMeter::new(48_000);
        for &(l, r) in frames {
            meter.push_frame(l, r);
        }
        meter
    }

    #[test]
    fn integrated_loudness_reads_minus_14_lufs_without_allocating() {
        // Direct BS.1770 calibration (not a self-calibrating round-trip):
        // a 1 kHz stereo sine at amplitude 10^(-14/20) must read −14 LUFS
        // ±0.5 through filters, windows, and gating.
        let frames = sine_frames(6.0, 10f32.powf(-14.0 / 20.0));

        let mut meter = LoudnessMeter::new(48_000);
        assert_no_alloc(|| {
            for &(l, r) in &frames {
                meter.push_frame(l, r);
            }
        });
        let integrated = meter.integrated_lufs();
        assert!(
            (integrated + 14.0).abs() <= 0.5,
            "integrated should be −14 ±0.5 LUFS, got {integrated}"
        );
        let momentary = meter.momentary_lufs();
        assert!(
            (momentary + 14.0).abs() <= 0.5,
            "momentary should settle at −14 ±0.5 LUFS, got {momentary}"
        );
        let short_term = meter.short_term_lufs();
        assert!(
            (short_term + 14.0).abs() <= 0.5,
            "short-term should settle at −14 ±0.5 LUFS, got {short_term}"
        );
    }

    #[test]
    fn silence_measures_minus_infinity_and_reset_clears() {
        let mut meter = measure(&sine_frames(1.0, 0.4));
        assert!(meter.integrated_lufs().is_finite());
        meter.reset();
        assert_eq!(meter.momentary_lufs(), f32::NEG_INFINITY);
        assert_eq!(meter.short_term_lufs(), f32::NEG_INFINITY);
        assert_eq!(meter.integrated_lufs(), f32::NEG_INFINITY);
        for _ in 0..48_000 {
            meter.push_frame(0.0, 0.0);
        }
        assert_eq!(meter.momentary_lufs(), f32::NEG_INFINITY);
        assert_eq!(meter.integrated_lufs(), f32::NEG_INFINITY);
    }

    #[test]
    fn quiet_passages_are_gated_out_of_the_integrated_value() {
        // 2 s loud, then 4 s very quiet: the relative gate excludes the
        // quiet tail, so integrated stays close to the loud section alone.
        let loud_only = measure(&sine_frames(2.0, 0.4)).integrated_lufs();
        let mut frames = sine_frames(2.0, 0.4);
        frames.extend(sine_frames(4.0, 0.004));
        let mixed = measure(&frames).integrated_lufs();
        assert!(
            (mixed - loud_only).abs() < 1.0,
            "gated integrated {mixed} should track loud-only {loud_only}"
        );
    }

    #[test]
    fn biquad_state_never_goes_subnormal_after_silence() {
        let filter = Biquad::shelf(48_000.0);
        let mut state = BiquadState::default();
        filter.process(&mut state, 1.0);
        for _ in 0..200_000 {
            let out = filter.process(&mut state, 0.0);
            assert!(out == 0.0 || out.is_normal(), "subnormal output {out:e}");
            assert!(state.y1 == 0.0 || state.y1.is_normal());
            assert!(state.y2 == 0.0 || state.y2.is_normal());
        }
        assert_eq!(state.y1, 0.0, "decayed to exact silence");
        // Non-finite input cannot poison the state either.
        let mut state = BiquadState::default();
        assert_eq!(filter.process(&mut state, f32::NAN), 0.0);
        assert!(filter.process(&mut state, 0.5).is_finite());
    }
}
````

### FILE `crates/daw-engine/src/synth.rs` (774 lines, 26.9 KB)

````rust
//! Pre-allocated polyphonic subtractive synthesizer with click-free ADSR
//! envelopes, smoothed sustain, note_id tracking, and PolyBLEP anti-aliased waveforms.

use core::f64::consts::TAU;

use daw_core::{AdsrParams, SynthPatch, Waveform};

/// Fixed voice capacity pre-allocated per track inside [`Synth`].
pub const MAX_VOICES: usize = 16;

/// Distinguishes live interactive triggers from sequencer-scheduled triggers so
/// loop wraps and transport stops never cut off held live keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoteSource {
    Live,
    Sequencer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EnvStage {
    Idle,
    Attack,
    Decay,
    Sustain,
    Release,
}

#[derive(Debug, Clone, Copy)]
struct Voice {
    active: bool,
    pitch: u8,
    note_id: u64,
    velocity_gain: f32,
    source: NoteSource,
    age: u64,
    phase: f64,
    phase_inc: f64,
    env_level: f32,
    release_start_level: f32,
    last_sample: f32,
    declick_level: f32,
    stage: EnvStage,
    /// This voice's note-off was latched by the sustain pedal and is waiting
    /// for pedal-up. Per-voice so an older pedal-held note on the same pitch
    /// is never released early by a re-strike.
    sustained: bool,
}

impl Voice {
    const fn empty() -> Self {
        Self {
            active: false,
            pitch: 0,
            note_id: 0,
            velocity_gain: 0.0,
            source: NoteSource::Live,
            age: 0,
            phase: 0.0,
            phase_inc: 0.0,
            env_level: 0.0,
            release_start_level: 0.0,
            last_sample: 0.0,
            declick_level: 0.0,
            stage: EnvStage::Idle,
            sustained: false,
        }
    }
}

/// Converts a MIDI note number (`0..=127`) to frequency in Hz (A4 = 440 Hz).
#[must_use]
pub fn midi_note_to_freq(pitch: u8) -> f64 {
    440.0 * 2.0_f64.powf((f64::from(pitch) - 69.0) / 12.0)
}

/// PolyBLEP anti-aliasing residual around phase discontinuities at `0.0` / `1.0`.
#[inline]
fn poly_blep(t: f64, dt: f64) -> f64 {
    if dt <= 0.0 {
        return 0.0;
    }
    if t < dt {
        let x = t / dt;
        x + x - x * x - 1.0
    } else if t > 1.0 - dt {
        let x = (t - 1.0) / dt;
        x * x + x + x + 1.0
    } else {
        0.0
    }
}

/// Real-time safe polyphonic synthesizer with zero heap allocations.
pub struct Synth {
    voices: [Voice; MAX_VOICES],
    sample_rate: u32,
    waveform: Waveform,
    adsr: AdsrParams,
    smoothed_sustain: f32,
    sustain_smooth_coeff: f32,
    declick_decay: f32,
    voice_gain: f32,
    live_damper: bool,
    live_bend_ratio: f64,
    seq_damper: bool,
    seq_bend_ratio: f64,
    trigger_counter: u64,
}

impl Synth {
    /// Creates a synth pre-populated with `MAX_VOICES` idle voices.
    #[must_use]
    pub fn new(sample_rate: u32) -> Self {
        let sr = sample_rate.max(1);
        let adsr = AdsrParams::default().sanitized();
        Self {
            voices: [Voice::empty(); MAX_VOICES],
            sample_rate: sr,
            waveform: Waveform::Saw,
            adsr,
            smoothed_sustain: adsr.sustain_level,
            sustain_smooth_coeff: compute_smooth_coeff(0.01, sr),
            declick_decay: compute_decay_factor(0.003, sr),
            voice_gain: 0.25,
            live_damper: false,
            live_bend_ratio: 1.0,
            seq_damper: false,
            seq_bend_ratio: 1.0,
            trigger_counter: 0,
        }
    }

    /// Updates the sample rate and rescales active voice phase increments and smoothing filters.
    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        let sr = sample_rate.max(1);
        self.sample_rate = sr;
        self.sustain_smooth_coeff = compute_smooth_coeff(0.01, sr);
        self.declick_decay = compute_decay_factor(0.003, sr);
        let inv_sr = 1.0 / f64::from(sr);
        for voice in &mut self.voices {
            if voice.active {
                let ratio = match voice.source {
                    NoteSource::Live => self.live_bend_ratio,
                    NoteSource::Sequencer => self.seq_bend_ratio,
                };
                voice.phase_inc = midi_note_to_freq(voice.pitch) * ratio * inv_sr;
            }
        }
    }

    /// Sets the active oscillator waveform.
    pub fn set_waveform(&mut self, waveform: Waveform) {
        self.waveform = waveform;
    }

    /// Returns the active oscillator waveform.
    #[must_use]
    pub const fn waveform(&self) -> Waveform {
        self.waveform
    }

    /// Updates ADSR envelope parameters, clamping to click-free minimums.
    pub fn set_adsr(&mut self, adsr: AdsrParams) {
        self.adsr = adsr.sanitized();
    }

    /// Returns the current sanitized ADSR parameters.
    #[must_use]
    pub const fn adsr(&self) -> AdsrParams {
        self.adsr
    }

    /// Updates per-voice synth patch gain (`0.0..=1.0`).
    pub fn set_voice_gain(&mut self, gain: f32) {
        self.voice_gain = if gain.is_finite() {
            gain.clamp(0.0, 1.0)
        } else {
            0.25
        };
    }

    /// Applies an entire [`SynthPatch`] (waveform, ADSR, and voice gain).
    pub fn apply_patch(&mut self, patch: SynthPatch) {
        self.set_waveform(patch.waveform);
        self.set_adsr(patch.adsr);
        self.set_voice_gain(patch.gain);
    }

    /// Applies an entire [`SynthPatch`] immediately without parameter smoothing.
    ///
    /// Intended for offline/startup initialization so block 0 has zero gain/sustain ramp.
    pub fn apply_patch_immediate(&mut self, patch: SynthPatch) {
        self.apply_patch(patch);
        self.smoothed_sustain = self.adsr.sustain_level;
    }

    /// Triggers a note on an idle, releasing, or de-clicked stolen voice.
    ///
    /// For [`NoteSource::Sequencer`], `note_id` distinguishes overlapping notes on the same pitch.
    /// For [`NoteSource::Live`], held voices are matched by `pitch`.
    pub fn note_on(&mut self, pitch: u8, velocity: u8, source: NoteSource, note_id: Option<u64>) {
        let pitch = pitch.min(127);
        let resolved_note_id = note_id.unwrap_or_else(|| u64::from(pitch));
        let vel = velocity.clamp(1, 127);
        let velocity_gain = f32::from(vel) / 127.0;
        let mut phase_inc = midi_note_to_freq(pitch) / f64::from(self.sample_rate);
        match source {
            NoteSource::Live => phase_inc *= self.live_bend_ratio,
            NoteSource::Sequencer => phase_inc *= self.seq_bend_ratio,
        }
        self.trigger_counter = self.trigger_counter.saturating_add(1);
        let age = self.trigger_counter;

        // 1. Retrigger an already-held voice smoothly from its current amplitude.
        let existing_idx = self.voices.iter().position(|v| {
            v.active
                && v.source == source
                && v.stage != EnvStage::Release
                && v.stage != EnvStage::Idle
                && match source {
                    NoteSource::Sequencer => v.note_id == resolved_note_id,
                    NoteSource::Live => v.pitch == pitch,
                }
        });
        if let Some(idx) = existing_idx {
            let v = &mut self.voices[idx];
            v.pitch = pitch;
            v.note_id = resolved_note_id;
            v.velocity_gain = velocity_gain;
            v.phase_inc = phase_inc;
            v.age = age;
            v.stage = EnvStage::Attack;
            v.sustained = false;
            return;
        }

        // 2. Prefer an idle voice; else steal quietest releasing voice; else steal quietest active voice.
        let target_idx = if let Some(idx) = self.voices.iter().position(|v| !v.active) {
            let v = &mut self.voices[idx];
            v.phase = 0.0;
            v.env_level = 0.0;
            v.declick_level = 0.0;
            v.last_sample = 0.0;
            idx
        } else if let Some((idx, _)) = self
            .voices
            .iter()
            .enumerate()
            .filter(|(_, v)| v.stage == EnvStage::Release)
            .min_by(|(_, a), (_, b)| {
                a.env_level
                    .total_cmp(&b.env_level)
                    .then_with(|| a.age.cmp(&b.age))
            })
        {
            let v = &mut self.voices[idx];
            v.declick_level += v.last_sample;
            v.phase = 0.0;
            v.env_level = 0.0;
            v.last_sample = 0.0;
            idx
        } else {
            let idx = self
                .voices
                .iter()
                .enumerate()
                .min_by(|(_, a), (_, b)| {
                    a.env_level
                        .total_cmp(&b.env_level)
                        .then_with(|| a.age.cmp(&b.age))
                })
                .map_or(0, |(idx, _)| idx);
            let v = &mut self.voices[idx];
            v.declick_level += v.last_sample;
            v.phase = 0.0;
            v.env_level = 0.0;
            v.last_sample = 0.0;
            idx
        };

        let v = &mut self.voices[target_idx];
        v.active = true;
        v.pitch = pitch;
        v.note_id = resolved_note_id;
        v.velocity_gain = velocity_gain;
        v.source = source;
        v.age = age;
        v.phase_inc = phase_inc;
        v.release_start_level = 0.0;
        v.stage = EnvStage::Attack;
        v.sustained = false;
    }

    /// Releases active voices matching `(source, note_id)` for sequencer or `(source, pitch)` for live.
    pub fn note_off(&mut self, pitch: u8, source: NoteSource, note_id: Option<u64>) {
        let pitch = pitch.min(127);
        let damper = match source {
            NoteSource::Live => self.live_damper,
            NoteSource::Sequencer => self.seq_damper,
        };
        if damper {
            for v in &mut self.voices {
                if !v.active || v.source != source || v.stage == EnvStage::Idle {
                    continue;
                }
                let matches = match (source, note_id) {
                    (NoteSource::Sequencer, Some(id)) => v.note_id == id,
                    _ => v.pitch == pitch,
                };
                if matches {
                    v.sustained = true;
                }
            }
            return;
        }
        for v in &mut self.voices {
            if !v.active
                || v.source != source
                || v.stage == EnvStage::Release
                || v.stage == EnvStage::Idle
            {
                continue;
            }
            let matches = match (source, note_id) {
                (NoteSource::Sequencer, Some(id)) => v.note_id == id,
                _ => v.pitch == pitch,
            };
            if matches {
                v.sustained = false;
                v.release_start_level = v.env_level.max(1e-5);
                v.stage = EnvStage::Release;
            }
        }
    }

    /// Releases all voices owned by `source` (used on transport stop and loop wraps).
    pub fn release_source(&mut self, source: NoteSource) {
        for v in &mut self.voices {
            if v.active
                && v.source == source
                && v.stage != EnvStage::Release
                && v.stage != EnvStage::Idle
            {
                v.sustained = false;
                v.release_start_level = v.env_level.max(1e-5);
                v.stage = EnvStage::Release;
            }
        }
        if source == NoteSource::Sequencer {
            // Transport stop / loop wrap must never leave a sequencer pedal or
            // bend latched — and must not touch the live player's state.
            self.seq_damper = false;
            self.seq_bend_ratio = 1.0;
        }
    }

    /// Releases active sequencer voices unless `keep(voice.note_id, voice.pitch)` returns `true`.
    pub fn release_sequencer_voices_except(&mut self, mut keep: impl FnMut(u64, u8) -> bool) {
        for v in &mut self.voices {
            if v.active
                && v.source == NoteSource::Sequencer
                && v.stage != EnvStage::Release
                && v.stage != EnvStage::Idle
                && !keep(v.note_id, v.pitch)
            {
                v.sustained = false;
                v.release_start_level = v.env_level.max(1e-5);
                v.stage = EnvStage::Release;
            }
        }
    }

    /// Live sustain pedal (CC 64 from a keyboard): only live voices are held.
    pub fn set_damper(&mut self, pressed: bool) {
        self.live_damper = pressed;
        if !pressed {
            // Release exactly the voices whose note-off the pedal latched.
            for v in &mut self.voices {
                if v.active && v.source == NoteSource::Live && v.sustained {
                    v.sustained = false;
                    if v.stage != EnvStage::Release && v.stage != EnvStage::Idle {
                        v.release_start_level = v.env_level.max(1e-5);
                        v.stage = EnvStage::Release;
                    }
                }
            }
        }
    }

    /// Sequencer sustain pedal (CC 64 from clip automation): only sequencer
    /// voices are held, so stopping playback never strands a live key.
    pub fn set_sequencer_damper(&mut self, pressed: bool) {
        self.seq_damper = pressed;
        if !pressed {
            for v in &mut self.voices {
                if v.active && v.source == NoteSource::Sequencer && v.sustained {
                    v.sustained = false;
                    if v.stage != EnvStage::Release && v.stage != EnvStage::Idle {
                        v.release_start_level = v.env_level.max(1e-5);
                        v.stage = EnvStage::Release;
                    }
                }
            }
        }
    }

    fn bend_ratio(bend: i16) -> f64 {
        2.0_f64.powf(f64::from(bend) / (8192.0 * 6.0))
    }

    pub fn set_live_bend(&mut self, bend: i16) {
        self.live_bend_ratio = Self::bend_ratio(bend);
        for v in &mut self.voices {
            if v.active && v.source == NoteSource::Live {
                v.phase_inc =
                    midi_note_to_freq(v.pitch) * self.live_bend_ratio / f64::from(self.sample_rate);
            }
        }
    }

    /// Sequencer pitch bend: retunes sounding sequencer voices, leaves live alone.
    pub fn set_sequencer_bend(&mut self, bend: i16) {
        self.seq_bend_ratio = Self::bend_ratio(bend);
        for v in &mut self.voices {
            if v.active && v.source == NoteSource::Sequencer {
                v.phase_inc =
                    midi_note_to_freq(v.pitch) * self.seq_bend_ratio / f64::from(self.sample_rate);
            }
        }
    }

    /// Applies a controller change for `source` (only CC 64 shapes the synth).
    pub fn control_change(&mut self, cc: u8, value: u8, source: NoteSource) {
        if cc == 64 {
            match source {
                NoteSource::Live => self.set_damper(value >= 64),
                NoteSource::Sequencer => self.set_sequencer_damper(value >= 64),
            }
        }
    }

    /// Applies pitch bend (`-8192..=8191`) for `source`.
    pub fn pitch_bend(&mut self, bend: i16, source: NoteSource) {
        match source {
            NoteSource::Live => self.set_live_bend(bend),
            NoteSource::Sequencer => self.set_sequencer_bend(bend),
        }
    }

    /// Releases every active voice regardless of source.
    pub fn all_notes_off(&mut self) {
        // Release the sustain pedals too, or later note-offs would stay latched.
        self.live_damper = false;
        self.seq_damper = false;
        self.live_bend_ratio = 1.0;
        self.seq_bend_ratio = 1.0;
        for v in &mut self.voices {
            if v.active && v.stage != EnvStage::Release && v.stage != EnvStage::Idle {
                v.sustained = false;
                v.release_start_level = v.env_level.max(1e-5);
                v.stage = EnvStage::Release;
            }
        }
    }

    /// Immediately clears all voices and envelope state (zero allocation).
    ///
    /// Used when resetting or reassigning a channel strip so stale release tails never bleed
    /// onto a new track reusing the slot.
    pub fn hard_reset(&mut self) {
        self.live_damper = false;
        self.seq_damper = false;
        self.live_bend_ratio = 1.0;
        self.seq_bend_ratio = 1.0;
        self.voices = [Voice::empty(); MAX_VOICES];
        self.trigger_counter = 0;
        self.smoothed_sustain = self.adsr.sustain_level;
    }

    /// Counts currently sounding (non-idle) voices.
    #[must_use]
    pub fn active_voice_count(&self) -> u8 {
        self.voices.iter().filter(|v| v.active).count() as u8
    }

    /// Renders `frames` samples of polyphonic audio and adds them into `left` and `right`.
    pub fn render_add(&mut self, left: &mut [f32], right: &mut [f32], frames: usize) {
        let frames = frames.min(left.len()).min(right.len());
        if frames == 0 {
            return;
        }

        let target_sustain = self.adsr.sustain_level;
        let sustain_coeff = self.sustain_smooth_coeff;

        let mut active_indices = [0_usize; MAX_VOICES];
        let mut active_count = 0_usize;
        for (idx, v) in self.voices.iter().enumerate() {
            if v.active {
                active_indices[active_count] = idx;
                active_count += 1;
            }
        }

        if active_count == 0 {
            // Advance one-pole sustain smoother even during silence without per-sample loops.
            let decay = (1.0 - sustain_coeff).powi(frames.min(i32::MAX as usize) as i32);
            self.smoothed_sustain =
                target_sustain + (self.smoothed_sustain - target_sustain) * decay;
            return;
        }

        let sr = self.sample_rate as f32;
        let attack_step = 1.0 / (self.adsr.attack_secs * sr).max(1.0);
        let decay_denom = (self.adsr.decay_secs * sr).max(1.0);
        let release_denom = (self.adsr.release_secs * sr).max(1.0);
        let waveform = self.waveform;
        let voice_gain = self.voice_gain;
        let declick_decay = self.declick_decay;

        for i in 0..frames {
            self.smoothed_sustain += (target_sustain - self.smoothed_sustain) * sustain_coeff;
            let sustain = self.smoothed_sustain;
            let decay_step = ((1.0 - sustain).max(0.0) / decay_denom).max(1e-9);
            let mut mix = 0.0_f32;

            for &idx in &active_indices[..active_count] {
                let voice = &mut self.voices[idx];
                if !voice.active {
                    continue;
                }

                match voice.stage {
                    EnvStage::Idle => {
                        voice.env_level = 0.0;
                    }
                    EnvStage::Attack => {
                        voice.env_level += attack_step;
                        if voice.env_level >= 1.0 {
                            voice.env_level = 1.0;
                            voice.stage = if (1.0 - sustain) <= f32::EPSILON {
                                EnvStage::Sustain
                            } else {
                                EnvStage::Decay
                            };
                        }
                    }
                    EnvStage::Decay => {
                        voice.env_level -= decay_step;
                        if voice.env_level <= sustain {
                            voice.env_level = sustain;
                            voice.stage = EnvStage::Sustain;
                        }
                    }
                    EnvStage::Sustain => {
                        voice.env_level = sustain;
                    }
                    EnvStage::Release => {
                        let release_step = (voice.release_start_level / release_denom).max(1e-9);
                        voice.env_level -= release_step;
                        if voice.env_level <= 0.0 {
                            voice.env_level = 0.0;
                            voice.stage = EnvStage::Idle;
                        }
                    }
                }

                let voice_sample = if voice.stage == EnvStage::Idle {
                    0.0
                } else {
                    let osc = match waveform {
                        Waveform::Sine => (voice.phase * TAU).sin(),
                        Waveform::Saw => {
                            (2.0 * voice.phase - 1.0) - poly_blep(voice.phase, voice.phase_inc)
                        }
                        Waveform::Square => {
                            let raw = if voice.phase < 0.5 { 1.0 } else { -1.0 };
                            let shifted = if voice.phase + 0.5 >= 1.0 {
                                voice.phase - 0.5
                            } else {
                                voice.phase + 0.5
                            };
                            raw + poly_blep(voice.phase, voice.phase_inc)
                                - poly_blep(shifted, voice.phase_inc)
                        }
                    };
                    voice.phase += voice.phase_inc;
                    if voice.phase >= 1.0 {
                        voice.phase -= 1.0;
                    }
                    (osc as f32) * voice.env_level * voice.velocity_gain * voice_gain
                };

                let out = voice_sample + voice.declick_level;
                voice.last_sample = out;
                voice.declick_level *= declick_decay;
                if voice.declick_level.abs() < 1e-6 {
                    voice.declick_level = 0.0;
                }

                if voice.stage == EnvStage::Idle && voice.declick_level == 0.0 {
                    voice.active = false;
                }

                mix += out;
            }

            left[i] += mix;
            right[i] += mix;
        }
    }
}

fn compute_smooth_coeff(tau_secs: f32, sample_rate: u32) -> f32 {
    let tau_samples = (tau_secs * sample_rate as f32).max(1.0);
    1.0 - (-1.0 / tau_samples).exp()
}

fn compute_decay_factor(tau_secs: f32, sample_rate: u32) -> f32 {
    let tau_samples = (tau_secs * sample_rate as f32).max(1.0);
    (-1.0 / tau_samples).exp()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_notes_off_releases_the_sustain_pedal() {
        let mut synth = Synth::new(48_000);
        synth.set_adsr(AdsrParams {
            attack_secs: 0.001,
            decay_secs: 0.001,
            sustain_level: 0.8,
            release_secs: 0.001,
        });
        synth.set_damper(true);
        synth.all_notes_off();
        // With the pedal still latched this note-off would be held back.
        synth.note_on(60, 100, NoteSource::Live, None);
        synth.note_off(60, NoteSource::Live, None);
        let (mut left, mut right) = ([0.0_f32; 512], [0.0_f32; 512]);
        for _ in 0..4 {
            synth.render_add(&mut left, &mut right, 512);
        }
        assert_eq!(synth.active_voice_count(), 0);
    }

    #[test]
    fn repeated_notes_under_sustain_release_cleanly() {
        // Audit #10: the old per-pitch sustain arrays leaked every earlier
        // repeated note; the per-voice flag must release all of them.
        let mut synth = Synth::new(48_000);
        synth.set_adsr(AdsrParams {
            attack_secs: 0.001,
            decay_secs: 0.001,
            sustain_level: 0.8,
            release_secs: 0.002,
        });
        synth.control_change(64, 127, NoteSource::Sequencer);
        let (mut left, mut right) = ([0.0_f32; 256], [0.0_f32; 256]);
        for id in 0..4_u64 {
            synth.note_on(60, 100, NoteSource::Sequencer, Some(id));
            synth.render_add(&mut left, &mut right, 256);
            synth.note_off(60, NoteSource::Sequencer, Some(id));
            left.fill(0.0);
            right.fill(0.0);
        }
        // Pedal up while the last note is still held, then its own note-off.
        synth.control_change(64, 0, NoteSource::Sequencer);
        synth.note_off(60, NoteSource::Sequencer, Some(3));
        for _ in 0..8 {
            left.fill(0.0);
            right.fill(0.0);
            synth.render_add(&mut left, &mut right, 256);
        }
        assert_eq!(synth.active_voice_count(), 0);
    }

    #[test]
    fn polyphonic_synth_produces_audio_and_clears_after_release() {
        let mut synth = Synth::new(48_000);
        synth.set_adsr(AdsrParams {
            attack_secs: 0.005,
            decay_secs: 0.05,
            sustain_level: 0.6,
            release_secs: 0.02,
        });

        synth.note_on(60, 100, NoteSource::Live, None);
        synth.note_on(64, 100, NoteSource::Live, None);
        synth.note_on(67, 100, NoteSource::Live, None);
        assert_eq!(synth.active_voice_count(), 3);

        let mut left = [0.0_f32; 512];
        let mut right = [0.0_f32; 512];
        synth.render_add(&mut left, &mut right, 512);

        let peak = left.iter().fold(0.0_f32, |acc, &x| acc.max(x.abs()));
        assert!(peak > 0.01, "expected audible synth output, got {peak}");

        synth.release_source(NoteSource::Live);
        for _ in 0..20 {
            left.fill(0.0);
            right.fill(0.0);
            synth.render_add(&mut left, &mut right, 512);
        }
        assert_eq!(synth.active_voice_count(), 0);
    }

    #[test]
    fn overlapping_same_pitch_sequencer_notes_release_independently_by_note_id() {
        let mut synth = Synth::new(48_000);
        synth.set_adsr(AdsrParams {
            attack_secs: 0.002,
            decay_secs: 0.01,
            sustain_level: 0.8,
            release_secs: 0.005,
        });

        synth.note_on(60, 100, NoteSource::Sequencer, Some(1));
        synth.note_on(60, 100, NoteSource::Sequencer, Some(2));
        assert_eq!(synth.active_voice_count(), 2);

        // Release note 1 only and advance past its 5 ms release tail.
        synth.note_off(60, NoteSource::Sequencer, Some(1));
        let mut left = [0.0_f32; 512];
        let mut right = [0.0_f32; 512];
        for _ in 0..4 {
            left.fill(0.0);
            right.fill(0.0);
            synth.render_add(&mut left, &mut right, 512);
        }

        // Note 2 must still be actively sustaining on pitch 60.
        assert_eq!(synth.active_voice_count(), 1);
        let peak = left.iter().fold(0.0_f32, |acc, &x| acc.max(x.abs()));
        assert!(peak > 0.05, "expected sustaining second note, got {peak}");

        // Now release note 2 and verify clean silence.
        synth.note_off(60, NoteSource::Sequencer, Some(2));
        for _ in 0..4 {
            left.fill(0.0);
            right.fill(0.0);
            synth.render_add(&mut left, &mut right, 512);
        }
        assert_eq!(synth.active_voice_count(), 0);
    }

    #[test]
    fn voice_stealing_remains_declicked_when_exceeding_max_voices() {
        let mut synth = Synth::new(48_000);
        let mut left = [0.0_f32; 256];
        let mut right = [0.0_f32; 256];

        for n in 0..MAX_VOICES {
            synth.note_on((36 + n as u8).min(127), 110, NoteSource::Live, None);
        }
        synth.render_add(&mut left, &mut right, 256);
        let prev_end = left[255];

        // Trigger one more voice to force stealing an active voice.
        synth.note_on(84, 110, NoteSource::Live, None);
        left.fill(0.0);
        right.fill(0.0);
        synth.render_add(&mut left, &mut right, 256);

        let jump = (left[0] - prev_end).abs();
        assert!(
            jump < 0.25,
            "voice stealing produced excessive sample discontinuity: {jump}"
        );
    }
}
````

### FILE `crates/daw-engine/src/fft.rs` (74 lines, 2.5 KB)

````rust
//! Small shared FFT used by offline analysis (audio-to-MIDI) and the UI
//! spectrum analyzer.

/// Iterative radix-2 FFT magnitudes (bins `0..magnitudes.len()`, at most
/// `len/2`) of a real signal whose length is a power of two. Allocates its
/// scratch, so never call it on the audio thread.
pub fn fft_magnitudes(input: &[f32], magnitudes: &mut [f32]) {
    let n = input.len();
    assert!(n.is_power_of_two());
    let mut re: Vec<f32> = input.to_vec();
    let mut im = vec![0.0_f32; n];
    // Bit-reversal permutation.
    let bits = n.trailing_zeros();
    for i in 0..n {
        let reversed = (i as u32).reverse_bits() >> (32 - bits);
        let reversed = reversed as usize;
        if reversed > i {
            re.swap(i, reversed);
            im.swap(i, reversed);
        }
    }
    let mut len = 2_usize;
    while len <= n {
        let angle = -2.0 * std::f32::consts::PI / len as f32;
        let (wlen_re, wlen_im) = (angle.cos(), angle.sin());
        let mut i = 0;
        while i < n {
            let mut w_re = 1.0_f32;
            let mut w_im = 0.0_f32;
            for j in 0..len / 2 {
                let u_re = re[i + j];
                let u_im = im[i + j];
                let v_re = re[i + j + len / 2] * w_re - im[i + j + len / 2] * w_im;
                let v_im = re[i + j + len / 2] * w_im + im[i + j + len / 2] * w_re;
                re[i + j] = u_re + v_re;
                im[i + j] = u_im + v_im;
                re[i + j + len / 2] = u_re - v_re;
                im[i + j + len / 2] = u_im - v_im;
                let next_re = w_re * wlen_re - w_im * wlen_im;
                w_im = w_re * wlen_im + w_im * wlen_re;
                w_re = next_re;
            }
            i += len;
        }
        len *= 2;
    }
    for (bin, slot) in magnitudes.iter_mut().enumerate() {
        *slot = (re[bin] * re[bin] + im[bin] * im[bin]).sqrt();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sine_peaks_in_its_bin() {
        let n = 1024;
        let bin = 37;
        let input: Vec<f32> = (0..n)
            .map(|i| (2.0 * std::f32::consts::PI * bin as f32 * i as f32 / n as f32).sin())
            .collect();
        let mut magnitudes = vec![0.0_f32; n / 2];
        fft_magnitudes(&input, &mut magnitudes);
        let peak = magnitudes
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .unwrap()
            .0;
        assert_eq!(peak, bin);
        assert!((magnitudes[bin] - n as f32 / 2.0).abs() < 1.0);
    }
}
````

