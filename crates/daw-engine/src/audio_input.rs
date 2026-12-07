//! Audio input capture for recording: a `cpal` input stream feeding a lock-free ring
//! buffer that the UI thread drains into a take, then writes as a WAV file.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, HostId, SampleFormat, SizedSample, StreamConfig};
use daw_core::DecodedAudio;
use rtrb::{Consumer, Producer, RingBuffer};

use crate::host::{AudioHostError, resolve_host};

/// Seconds of stereo audio the ring buffer holds between UI drains.
const BUFFER_SECONDS: usize = 4;

/// A running input stream. Dropping it stops capture.
pub struct AudioInput {
    _stream: cpal::Stream,
    pub sample_rate: u32,
    pub channels: u16,
    pub device_name: String,
    consumer: Consumer<f32>,
    /// Frames lost because the UI did not drain in time.
    dropped: Arc<AtomicU64>,
    /// Peak level since the last [`AudioInput::take_peak`], as `f32` bits.
    peak: Arc<AtomicU32>,
    errors: Arc<AtomicU64>,
    /// The low-latency copy of the input for monitoring, until handed to the engine.
    monitor_feed: Option<MonitorFeed>,
}

impl AudioInput {
    /// Opens `device_name` (or the default input) on `host_id` (the output's backend).
    pub fn start(
        host_id: Option<HostId>,
        device_name: Option<&str>,
    ) -> Result<Self, AudioHostError> {
        let host = resolve_host(host_id)?;
        let device = match device_name {
            Some(target) => host
                .input_devices()
                .map_err(|e| AudioHostError::DeviceName(e.to_string()))?
                .find(|dev| dev.description().is_ok_and(|d| d.name() == target))
                .ok_or_else(|| AudioHostError::DeviceNotFound(target.to_owned()))?,
            None => host
                .default_input_device()
                .ok_or(AudioHostError::NoInputDevice)?,
        };
        let device_name = device
            .description()
            .map(|d| d.name().to_owned())
            .unwrap_or_else(|_| "Default Input".to_owned());
        let supported = device
            .default_input_config()
            .map_err(|e| AudioHostError::Config(e.to_string()))?;
        let sample_format = supported.sample_format();
        let config: StreamConfig = supported.into();
        let sample_rate = config.sample_rate;
        let channels = config.channels;

        let (producer, consumer) = RingBuffer::new(sample_rate as usize * 2 * BUFFER_SECONDS);
        let dropped = Arc::new(AtomicU64::new(0));
        let peak = Arc::new(AtomicU32::new(0));
        let errors = Arc::new(AtomicU64::new(0));
        let (monitor_producer, monitor_consumer) = RingBuffer::new(MONITOR_CAPACITY_FRAMES * 2);
        let shared = Capture {
            producer,
            monitor: monitor_producer,
            channels: usize::from(channels.max(1)),
            dropped: Arc::clone(&dropped),
            peak: Arc::clone(&peak),
        };
        let stream = match sample_format {
            SampleFormat::F32 => build::<f32>(&device, config, shared, Arc::clone(&errors))?,
            SampleFormat::I16 => build::<i16>(&device, config, shared, Arc::clone(&errors))?,
            SampleFormat::U16 => build::<u16>(&device, config, shared, Arc::clone(&errors))?,
            SampleFormat::I32 => build::<i32>(&device, config, shared, Arc::clone(&errors))?,
            SampleFormat::U32 => build::<u32>(&device, config, shared, Arc::clone(&errors))?,
            SampleFormat::F64 => build::<f64>(&device, config, shared, Arc::clone(&errors))?,
            SampleFormat::I24 => build::<cpal::I24>(&device, config, shared, Arc::clone(&errors))?,
            SampleFormat::U24 => build::<cpal::U24>(&device, config, shared, Arc::clone(&errors))?,
            other => return Err(AudioHostError::UnsupportedSampleFormat(other)),
        };
        stream
            .play()
            .map_err(|e| AudioHostError::PlayStream(e.to_string()))?;
        Ok(Self {
            _stream: stream,
            sample_rate,
            channels,
            device_name,
            consumer,
            dropped,
            peak,
            errors,
            monitor_feed: Some(MonitorFeed::new(monitor_consumer)),
        })
    }

    /// The input's monitoring feed, for [`crate::clap_host::ClapTrackCommand::SetMonitor`]
    /// (available once per stream).
    pub fn take_monitor_feed(&mut self) -> Option<MonitorFeed> {
        self.monitor_feed.take()
    }

    /// Appends every captured stereo frame (interleaved L, R) to `out`.
    pub fn drain_into(&mut self, out: &mut Vec<f32>) {
        let available = self.consumer.slots() & !1;
        if let Ok(chunk) = self.consumer.read_chunk(available) {
            let (a, b) = chunk.as_slices();
            out.extend_from_slice(a);
            out.extend_from_slice(b);
            chunk.commit_all();
        }
    }

    /// Throws away everything captured so far (e.g. during a count-in).
    pub fn discard(&mut self) {
        // Whole frames only: the writer may have pushed a left sample without its right yet.
        let available = self.consumer.slots() & !1;
        if let Ok(chunk) = self.consumer.read_chunk(available) {
            chunk.commit_all();
        }
    }

    /// Frames lost to a full buffer since the stream started.
    #[must_use]
    pub fn dropped_frames(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Stream errors reported by the backend since the stream started.
    #[must_use]
    pub fn error_count(&self) -> u64 {
        self.errors.load(Ordering::Relaxed)
    }

    /// Peak input level since the last call (for an input meter).
    pub fn take_peak(&self) -> f32 {
        f32::from_bits(self.peak.swap(0, Ordering::Relaxed))
    }
}

struct Capture {
    producer: Producer<f32>,
    /// Monitoring copy; when full (nobody listening) frames are simply not copied.
    monitor: Producer<f32>,
    channels: usize,
    dropped: Arc<AtomicU64>,
    peak: Arc<AtomicU32>,
}

impl Capture {
    /// Folds the device's channels to stereo (mono doubles; extra channels are ignored).
    fn push<T>(&mut self, data: &[T])
    where
        T: SizedSample,
        f32: FromSample<T>,
    {
        let mut peak = 0.0_f32;
        for frame in data.chunks_exact(self.channels) {
            let left = <f32 as FromSample<T>>::from_sample_(frame[0]);
            let right = frame
                .get(1)
                .map_or(left, |&s| <f32 as FromSample<T>>::from_sample_(s));
            let (left, right) = (sanitize(left), sanitize(right));
            peak = peak.max(left.abs()).max(right.abs());
            if self.monitor.slots() >= 2 {
                let _ = self.monitor.push(left);
                let _ = self.monitor.push(right);
            }
            if self.producer.slots() < 2 {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            let _ = self.producer.push(left);
            let _ = self.producer.push(right);
        }
        let previous = f32::from_bits(self.peak.load(Ordering::Relaxed));
        if peak > previous {
            self.peak.store(peak.to_bits(), Ordering::Relaxed);
        }
    }
}

#[inline]
fn sanitize(sample: f32) -> f32 {
    if sample.is_finite() {
        sample.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

fn build<T>(
    device: &cpal::Device,
    config: StreamConfig,
    mut capture: Capture,
    errors: Arc<AtomicU64>,
) -> Result<cpal::Stream, AudioHostError>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    device
        .build_input_stream(
            config,
            move |data: &[T], _info: &cpal::InputCallbackInfo| capture.push(data),
            move |_err| {
                errors.fetch_add(1, Ordering::Relaxed);
            },
            None,
        )
        .map_err(|e| AudioHostError::BuildStream(e.to_string()))
}

/// Monitor ring size; the engine keeps far less than this queued.
const MONITOR_CAPACITY_FRAMES: usize = 8192;
/// Frames buffered before monitoring starts (and after an underrun), to ride out jitter
/// between the input and output callbacks.
const MONITOR_PRIME_FRAMES: usize = 256;
/// Backlog beyond which old frames are skipped so monitoring latency can't grow.
const MONITOR_MAX_BACKLOG_FRAMES: usize = 1024;

/// The audio thread's end of the input monitor: adds live input to a track's signal.
pub struct MonitorFeed {
    consumer: Consumer<f32>,
    primed: bool,
}

impl MonitorFeed {
    pub(crate) fn new(consumer: Consumer<f32>) -> Self {
        Self {
            consumer,
            primed: false,
        }
    }

    /// Adds up to `frames` frames of live input to `left` / `right` (allocation-free).
    pub fn add_into(&mut self, left: &mut [f32], right: &mut [f32], frames: usize) {
        let frames = frames.min(left.len()).min(right.len());
        let mut available = self.consumer.slots() / 2;
        if available > MONITOR_MAX_BACKLOG_FRAMES {
            let skip = available - MONITOR_PRIME_FRAMES;
            if let Ok(chunk) = self.consumer.read_chunk(skip * 2) {
                chunk.commit_all();
            }
            available = MONITOR_PRIME_FRAMES;
        }
        if !self.primed {
            if available < MONITOR_PRIME_FRAMES {
                return;
            }
            self.primed = true;
        }
        let count = available.min(frames);
        if let Ok(chunk) = self.consumer.read_chunk(count * 2) {
            let (a, b) = chunk.as_slices();
            let mut samples = a.iter().chain(b);
            for i in 0..count {
                if let (Some(l), Some(r)) = (samples.next(), samples.next()) {
                    left[i] += l;
                    right[i] += r;
                }
            }
            chunk.commit_all();
        }
        if count < frames {
            // Underrun: wait for a fresh cushion rather than crackling every block.
            self.primed = false;
        }
    }

    /// Drops queued input (while no track is listening).
    pub fn discard(&mut self) {
        let available = self.consumer.slots() & !1;
        if let Ok(chunk) = self.consumer.read_chunk(available) {
            chunk.commit_all();
        }
        self.primed = false;
    }

    #[cfg(test)]
    pub(crate) fn for_test(frames: usize, value: f32) -> (Self, Producer<f32>) {
        let (mut producer, consumer) = RingBuffer::new(MONITOR_CAPACITY_FRAMES * 2);
        for _ in 0..frames * 2 {
            let _ = producer.push(value);
        }
        (Self::new(consumer), producer)
    }
}

/// A recorded take (interleaved stereo) as a playable buffer with waveform peaks.
#[must_use]
pub fn recording_to_decoded(sample_rate: u32, interleaved: &[f32]) -> Arc<DecodedAudio> {
    let (left, right): (Vec<f32>, Vec<f32>) = interleaved
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&[l, r]| (l, r))
        .unzip();
    let peaks = crate::audio_file::compute_waveform_peaks(&left, &right);
    Arc::new(DecodedAudio {
        sample_rate,
        left,
        right,
        peaks,
    })
}

/// Writes a take as a 32-bit float stereo WAV.
pub fn write_recording_wav(
    path: &Path,
    sample_rate: u32,
    interleaved: &[f32],
) -> Result<(), hound::Error> {
    write_stereo_wav(path, sample_rate, interleaved.iter().copied())
}

/// Writes processed stereo PCM as a floating-point WAV.
pub fn write_audio_buffer_wav(
    path: &Path,
    audio: &daw_core::DecodedAudio,
) -> Result<(), hound::Error> {
    let samples = audio
        .left
        .iter()
        .zip(&audio.right)
        .flat_map(|(&left, &right)| [left, right]);
    write_stereo_wav(path, audio.sample_rate, samples)
}

fn write_stereo_wav(
    path: &Path,
    sample_rate: u32,
    samples: impl Iterator<Item = f32>,
) -> Result<(), hound::Error> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::create(path, spec)?;
    for sample in samples {
        writer.write_sample(sample)?;
    }
    writer.finalize()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recorded_takes_round_trip_through_wav() {
        let rate = 44_100;
        let take: Vec<f32> = (0..rate as usize)
            .flat_map(|i| {
                let s = (i as f32 * 440.0 * std::f32::consts::TAU / rate as f32).sin() * 0.5;
                [s, -s]
            })
            .collect();
        let dir = std::env::temp_dir().join(format!("overdaw_take_{}", std::process::id()));
        let path = dir.join("take.wav");
        write_recording_wav(&path, rate, &take).unwrap();
        let decoded = crate::decode_audio_file(&path).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(decoded.sample_rate, rate);
        assert_eq!(decoded.frame_count(), rate as usize);
        assert!(
            (decoded.left[100] + decoded.right[100]).abs() < 1e-6,
            "channels stay separate"
        );

        let direct = recording_to_decoded(rate, &take);
        assert_eq!(direct.left, decoded.left);
        assert!(!direct.peaks.is_empty());
    }

    /// Needs a real input device: `cargo test -p daw-engine -- --ignored live_input`.
    #[test]
    #[ignore = "opens the default audio input device"]
    fn live_input_captures_frames() {
        let mut input = AudioInput::start(None, None).expect("an input device");
        std::thread::sleep(std::time::Duration::from_millis(500));
        let mut take = Vec::new();
        input.drain_into(&mut take);
        eprintln!(
            "{}: {} Hz, {} ch, {} frames",
            input.device_name,
            input.sample_rate,
            input.channels,
            take.len() / 2
        );
        assert!(
            take.len() / 2 > input.sample_rate as usize / 4,
            "captured about half a second"
        );
    }
}
