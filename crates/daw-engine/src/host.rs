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
}

impl AudioHost {
    /// Opens and starts an output stream on `host_id` / `device_name` seeded from `project`.
    pub fn start(
        host_id: Option<HostId>,
        device_name: Option<&str>,
        project: &Project,
    ) -> Result<(Self, EngineChannels), AudioHostError> {
        let host = resolve_host(host_id)?;
        let resolved_host_id = host.id();

        let device = match device_name {
            Some(target) => {
                let mut found = None;
                let devices = host
                    .output_devices()
                    .map_err(|e| AudioHostError::DeviceName(e.to_string()))?;
                for dev in devices {
                    if let Ok(desc) = dev.description()
                        && desc.name() == target
                    {
                        found = Some(dev);
                        break;
                    }
                }
                found.ok_or_else(|| AudioHostError::DeviceNotFound(target.to_owned()))?
            }
            None => host
                .default_output_device()
                .ok_or(AudioHostError::NoOutputDevice)?,
        };

        let resolved_name = device
            .description()
            .map(|d| d.name().to_owned())
            .unwrap_or_else(|_| "Default Output".to_owned());

        let supported = device
            .default_output_config()
            .map_err(|e| AudioHostError::Config(e.to_string()))?;

        let supported = match supported.sample_format() {
            SampleFormat::F32
            | SampleFormat::I16
            | SampleFormat::U16
            | SampleFormat::I32
            | SampleFormat::I24
            | SampleFormat::U24
            | SampleFormat::U32
            | SampleFormat::F64 => supported,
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
                .ok_or(AudioHostError::UnsupportedSampleFormat(unsupported))?,
        };
        let sample_format = supported.sample_format();
        let config: StreamConfig = supported.into();
        let sample_rate = config.sample_rate;
        let channels = config.channels;

        let (engine, engine_channels) = AudioEngine::from_project(sample_rate, project);
        let error_count = Arc::new(AtomicU64::new(0));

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

        Ok((
            Self {
                _stream: stream,
                host_id: resolved_host_id,
                sample_rate,
                channels,
                device_name: resolved_name,
                error_count,
            },
            engine_channels,
        ))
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
