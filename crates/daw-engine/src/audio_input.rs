//! Audio input capture for recording: a `cpal` input stream feeding a lock-free ring
//! buffer that the UI thread drains into a take, then writes as a WAV file.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, HostId, SampleFormat, SizedSample, StreamConfig};
use daw_core::DecodedAudio;
use rtrb::{Consumer, Producer, RingBuffer};

use crate::host::{AudioHostError, resolve_host};

/// Seconds of audio the ring buffer holds between UI drains.
const BUFFER_SECONDS: usize = 4;
/// Hardware input channels captured raw for multi-track recording.
pub const MAX_CAPTURE_CHANNELS: usize = 16;

/// Which of the input device's channels feed the stereo take.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum InputChannelMap {
    /// A stereo pair starting at the given 0-based channel (duplicating the
    /// left channel when the pair's right side is out of range).
    StereoPair(u16),
    /// One 0-based channel, duplicated equally to L and R.
    Mono(u16),
}

impl Default for InputChannelMap {
    fn default() -> Self {
        Self::StereoPair(0)
    }
}

impl InputChannelMap {
    /// A mono device can also supply the default stereo pair by duplication.
    pub fn available_on(self, channels: usize) -> bool {
        match self {
            Self::Mono(ch) => usize::from(ch) < channels,
            Self::StereoPair(ch) => usize::from(ch) + 1 < channels || (ch == 0 && channels == 1),
        }
    }

    fn indices(self, channels: usize) -> (usize, usize) {
        let (Self::Mono(first) | Self::StereoPair(first)) = self;
        let l = usize::from(first).min(channels - 1);
        let r = if matches!(self, Self::StereoPair(_)) {
            (l + 1).min(channels - 1)
        } else {
            l
        };
        (l, r)
    }

    /// Atomic encoding for live switching from the UI thread: the top bit
    /// marks a stereo pair, the low bits carry the channel index.
    fn encode(self) -> u32 {
        match self {
            Self::Mono(channel) => u32::from(channel),
            Self::StereoPair(channel) => u32::from(channel) | 0x8000_0000,
        }
    }

    fn decode(value: u32) -> Self {
        if value & 0x8000_0000 != 0 {
            Self::StereoPair((value & 0x7fff_ffff) as u16)
        } else {
            Self::Mono(value as u16)
        }
    }

    /// Human label for pickers, e.g. `Input 2 (Mono)` or `Inputs 1–2 (Stereo)`.
    #[must_use]
    pub fn label(self) -> String {
        match self {
            Self::Mono(channel) => format!("Input {} (Mono)", channel + 1),
            Self::StereoPair(channel) => {
                format!("Inputs {}–{} (Stereo)", channel + 1, channel + 2)
            }
        }
    }
}

/// Callbacks only publish flags. The UI checks elapsed time, including on
/// backends that stop calling us without first reporting an error.
#[derive(Default)]
struct InputHealth {
    errors: AtomicU64,
    failed: AtomicBool,
    received: AtomicBool,
}

impl InputHealth {
    fn report(&self, kind: cpal::ErrorKind) {
        use cpal::ErrorKind::*;
        self.errors.fetch_add(1, Ordering::Relaxed);
        if matches!(
            kind,
            DeviceNotAvailable | HostUnavailable | StreamInvalidated | PermissionDenied
        ) {
            self.failed.store(true, Ordering::Relaxed);
        }
    }

    fn lost(&self, last_data: &mut Instant, now: Instant) -> bool {
        if self.received.swap(false, Ordering::Relaxed) {
            *last_data = now;
        }
        self.failed.load(Ordering::Relaxed)
            || now.duration_since(*last_data) >= Duration::from_secs(2)
    }
}

/// A running input stream. Dropping it stops capture.
pub struct AudioInput {
    _stream: cpal::Stream,
    pub sample_rate: u32,
    pub channels: u16,
    pub device_name: String,
    consumer: Consumer<f32>,
    /// Interleaved hardware channels captured raw.
    capture_channels: usize,
    /// Scratch used to re-frame ring-buffer chunks split at the wrap point.
    raw_scratch: Vec<f32>,
    /// Frames lost because the UI did not drain in time.
    dropped: Arc<AtomicU64>,
    /// Peak level since the last [`AudioInput::take_peak`], as `f32` bits.
    peak: Arc<AtomicU32>,
    /// Peak per hardware input channel, lock-free.
    channel_peaks: Arc<[AtomicU32; MAX_CAPTURE_CHANNELS]>,
    health: Arc<InputHealth>,
    last_data: Instant,
    /// The low-latency copy of the input for monitoring, until handed to the engine.
    monitor_feed: Option<MonitorFeed>,
    /// Live channel map, shared with the capture callback.
    channel_map: Arc<AtomicU32>,
}

impl AudioInput {
    /// Opens `device_name` (or the default input) on `host_id` (the output's backend).
    pub fn start(
        host_id: Option<HostId>,
        device_name: Option<&str>,
        channel_map: InputChannelMap,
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

        let capture_channels = usize::from(channels.max(1)).min(MAX_CAPTURE_CHANNELS);
        let (producer, consumer) =
            RingBuffer::new(sample_rate as usize * capture_channels * BUFFER_SECONDS);
        let dropped = Arc::new(AtomicU64::new(0));
        let peak = Arc::new(AtomicU32::new(0));
        let channel_peaks: Arc<[AtomicU32; MAX_CAPTURE_CHANNELS]> =
            Arc::new(std::array::from_fn(|_| AtomicU32::new(0)));
        let health = Arc::new(InputHealth::default());
        let channel_map = Arc::new(AtomicU32::new(channel_map.encode()));
        let (monitor_producer, monitor_consumer) =
            RingBuffer::new(MONITOR_CAPACITY_FRAMES * capture_channels);
        let monitor_feed =
            MonitorFeed::with_channels(monitor_consumer, sample_rate, capture_channels);
        let shared = Capture {
            producer,
            monitor: monitor_producer,
            monitor_burst: Arc::clone(&monitor_feed.burst_frames),
            channels: usize::from(channels.max(1)),
            capture_channels,
            dropped: Arc::clone(&dropped),
            peak: Arc::clone(&peak),
            channel_peaks: Arc::clone(&channel_peaks),
            channel_map: Arc::clone(&channel_map),
        };
        let stream = match sample_format {
            SampleFormat::F32 => build::<f32>(&device, config, shared, Arc::clone(&health))?,
            SampleFormat::I16 => build::<i16>(&device, config, shared, Arc::clone(&health))?,
            SampleFormat::U16 => build::<u16>(&device, config, shared, Arc::clone(&health))?,
            SampleFormat::I32 => build::<i32>(&device, config, shared, Arc::clone(&health))?,
            SampleFormat::U32 => build::<u32>(&device, config, shared, Arc::clone(&health))?,
            SampleFormat::F64 => build::<f64>(&device, config, shared, Arc::clone(&health))?,
            SampleFormat::I24 => build::<cpal::I24>(&device, config, shared, Arc::clone(&health))?,
            SampleFormat::U24 => build::<cpal::U24>(&device, config, shared, Arc::clone(&health))?,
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
            capture_channels,
            raw_scratch: Vec::new(),
            dropped,
            peak,
            channel_peaks,
            health,
            last_data: Instant::now(),
            monitor_feed: Some(monitor_feed),
            channel_map,
        })
    }

    /// Switches which device channels feed the stereo take, live and without
    /// reopening the stream.
    pub fn set_channel_map(&self, map: InputChannelMap) {
        self.channel_map.store(map.encode(), Ordering::Relaxed);
    }

    /// The channel map currently feeding the take.
    #[must_use]
    pub fn channel_map(&self) -> InputChannelMap {
        InputChannelMap::decode(self.channel_map.load(Ordering::Relaxed))
    }

    /// The input's monitoring feed, for [`crate::clap_host::ClapTrackCommand::SetMonitor`]
    /// (available once per stream).
    pub fn take_monitor_feed(&mut self) -> Option<MonitorFeed> {
        self.monitor_feed.take()
    }

    /// Appends every captured frame folded through `channel_map` to stereo.
    pub fn drain_into(&mut self, out: &mut Vec<f32>) {
        let map = self.channel_map();
        let mut raw = std::mem::take(&mut self.raw_scratch);
        raw.clear();
        self.drain_raw_into(&mut raw);
        demux_interleaved(&raw, self.capture_channels, map, out);
        self.raw_scratch = raw;
    }

    /// Appends every captured hardware sample, interleaved across
    /// [`Self::capture_channels`], and returns that channel count.
    pub fn drain_raw_into(&mut self, out: &mut Vec<f32>) -> usize {
        let channels = self.capture_channels.max(1);
        let available = self.consumer.slots();
        let aligned = available - available % channels;
        if aligned > 0
            && let Ok(chunk) = self.consumer.read_chunk(aligned)
        {
            let (a, b) = chunk.as_slices();
            let start = out.len();
            out.reserve(a.len() + b.len());
            out.extend_from_slice(a);
            out.extend_from_slice(b);
            debug_assert_eq!(out.len() - start, aligned);
            chunk.commit_all();
        }
        channels
    }

    /// Throws away everything captured so far (e.g. during a count-in).
    pub fn discard(&mut self) {
        let channels = self.capture_channels.max(1);
        let available = self.consumer.slots();
        let aligned = available - available % channels;
        if aligned > 0
            && let Ok(chunk) = self.consumer.read_chunk(aligned)
        {
            chunk.commit_all();
        }
    }

    /// Per-hardware-channel peaks since the last call.
    #[must_use]
    pub fn take_channel_peaks(&self) -> [f32; MAX_CAPTURE_CHANNELS] {
        std::array::from_fn(|index| {
            f32::from_bits(self.channel_peaks[index].swap(0, Ordering::Relaxed))
        })
    }

    /// Number of hardware channels captured raw.
    #[must_use]
    pub fn capture_channels(&self) -> usize {
        self.capture_channels
    }

    /// Frames lost to a full buffer since the stream started.
    #[must_use]
    pub fn dropped_frames(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Stream errors reported by the backend since the stream started.
    #[must_use]
    pub fn error_count(&self) -> u64 {
        self.health.errors.load(Ordering::Relaxed)
    }

    /// Poll on the UI thread. Silent buffers count as a working input.
    pub fn input_lost(&mut self) -> bool {
        self.health.lost(&mut self.last_data, Instant::now())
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
    monitor_burst: Arc<AtomicUsize>,
    channels: usize,
    capture_channels: usize,
    dropped: Arc<AtomicU64>,
    peak: Arc<AtomicU32>,
    channel_peaks: Arc<[AtomicU32; MAX_CAPTURE_CHANNELS]>,
    channel_map: Arc<AtomicU32>,
}

impl Capture {
    /// Both rings carry complete hardware frames. The map selects the input meter.
    fn push<T>(&mut self, data: &[T])
    where
        T: SizedSample,
        f32: FromSample<T>,
    {
        // Publish before the ring writes: a single fresh callback is not stale
        // audio, even when the engine consumes it in much smaller slices.
        self.monitor_burst
            .store(data.len() / self.channels, Ordering::Relaxed);
        let map = InputChannelMap::decode(self.channel_map.load(Ordering::Relaxed));
        let sample_at = |frame: &[T], index: usize| {
            sanitize(<f32 as FromSample<T>>::from_sample_(frame[index]))
        };
        let mut peak = 0.0_f32;
        let mut channel_peaks = [0.0_f32; MAX_CAPTURE_CHANNELS];
        for frame in data.chunks_exact(self.channels) {
            let (l, r) = map.indices(self.capture_channels);
            peak = peak
                .max(sample_at(frame, l).abs())
                .max(sample_at(frame, r).abs());
            let monitor = self.monitor.slots() >= self.capture_channels;
            let record = self.producer.slots() >= self.capture_channels;
            if !record {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
            for (channel, peak) in channel_peaks
                .iter_mut()
                .enumerate()
                .take(self.capture_channels)
            {
                let sample = sample_at(frame, channel.min(self.channels - 1));
                *peak = peak.max(sample.abs());
                if monitor {
                    let _ = self.monitor.push(sample);
                }
                if record {
                    let _ = self.producer.push(sample);
                }
            }
        }
        let previous = f32::from_bits(self.peak.load(Ordering::Relaxed));
        if peak > previous {
            self.peak.store(peak.to_bits(), Ordering::Relaxed);
        }
        for (index, peak) in channel_peaks.iter().enumerate() {
            let previous = f32::from_bits(self.channel_peaks[index].load(Ordering::Relaxed));
            if *peak > previous {
                self.channel_peaks[index].store(peak.to_bits(), Ordering::Relaxed);
            }
        }
    }
}

/// Extracts `Mono(ch)` or `StereoPair(ch)` from an interleaved multi-channel
/// stream into interleaved stereo samples.
pub fn demux_interleaved(
    raw: &[f32],
    raw_channels: usize,
    map: InputChannelMap,
    dst_stereo: &mut Vec<f32>,
) {
    let channels = raw_channels.max(1);
    let frames = raw.len() / channels;
    dst_stereo.reserve(frames * 2);
    let (l, r) = map.indices(channels);
    for frame in raw.chunks_exact(channels) {
        dst_stereo.extend_from_slice(&[frame[l], frame[r]]);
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
    health: Arc<InputHealth>,
) -> Result<cpal::Stream, AudioHostError>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let data_health = Arc::clone(&health);
    device
        .build_input_stream(
            config,
            move |data: &[T], _info: &cpal::InputCallbackInfo| {
                if !data.is_empty() {
                    data_health.received.store(true, Ordering::Relaxed);
                }
                capture.push(data);
            },
            move |err| health.report(err.kind()),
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

/// Largest speed-up or slow-down used to keep the monitor backlog at its cushion when the
/// input and output clocks drift apart (0.1 %, under two cents).
const MONITOR_DRIFT_CORRECTION: f64 = 0.001;

type InputFrame = [f32; MAX_CAPTURE_CHANNELS];

/// The audio thread's end of the input monitor: adds live input to a track's signal.
///
/// Input is resampled to the output rate, so monitoring works when the two devices run
/// at different rates, and the read speed is nudged to follow clock drift instead of
/// dropping or repeating frames.
pub struct MonitorFeed {
    channels: usize,
    // One resampled block shared by all tracks. Sized off the audio thread.
    block: Vec<f32>,
    ready: Option<usize>,
    consumer: Consumer<f32>,
    primed: bool,
    /// Most recent hardware input callback length, in input frames.
    burst_frames: Arc<AtomicUsize>,
    /// Input frames needed by the entire output callback, before render slicing.
    output_demand: usize,
    input_rate: u32,
    /// Input frames per output frame.
    step: f64,
    /// Position between `current` and `next`, `0.0..1.0`.
    phase: f64,
    current: InputFrame,
    next: InputFrame,
    /// Cascaded 4th-order Butterworth anti-aliasing biquads (two sections
    /// per channel), active only when downsampling (`step > 1.0`).
    /// Coefficients are precomputed in `set_output_rate`; state is
    /// fixed-size and allocation-free.
    aa_active: bool,
    aa_coeffs: [[f32; 5]; 2],
    /// `[channel][section] = [x1, x2, y1, y2]`.
    aa_state: [[[f32; 4]; 2]; MAX_CAPTURE_CHANNELS],
}

impl MonitorFeed {
    #[cfg(test)]
    pub(crate) fn new(consumer: Consumer<f32>, input_rate: u32) -> Self {
        Self::with_channels(consumer, input_rate, 2)
    }

    pub(crate) fn with_channels(consumer: Consumer<f32>, input_rate: u32, channels: usize) -> Self {
        Self {
            channels,
            block: vec![0.0; crate::graph::MAX_BLOCK_FRAMES * channels],
            ready: None,
            consumer,
            primed: false,
            burst_frames: Arc::new(AtomicUsize::new(0)),
            output_demand: 0,
            input_rate: input_rate.max(1),
            step: 1.0,
            phase: 0.0,
            current: [0.0; MAX_CAPTURE_CHANNELS],
            next: [0.0; MAX_CAPTURE_CHANNELS],
            aa_active: false,
            aa_coeffs: [[1.0, 0.0, 0.0, 0.0, 0.0]; 2],
            aa_state: [[[0.0; 4]; 2]; MAX_CAPTURE_CHANNELS],
        }
    }

    /// Sets the engine's output rate (call before handing the feed to the engine).
    pub fn set_output_rate(&mut self, output_rate: u32) {
        self.step = f64::from(self.input_rate) / f64::from(output_rate.max(1));
        self.aa_state = [[[0.0; 4]; 2]; MAX_CAPTURE_CHANNELS];
        self.aa_active = self.step > 1.0;
        if self.aa_active {
            // 4th-order Butterworth as two biquad sections (Q values for
            // an exact Butterworth response), cutoff at 0.45 x output
            // rate expressed in the input domain.
            let fs_in = f64::from(self.input_rate.max(1));
            let w0 = 2.0 * core::f64::consts::PI * 0.45 * f64::from(output_rate.max(1)) / fs_in;
            let (sin_w0, cos_w0) = w0.sin_cos();
            for (section, q) in [0.541_196_100_146_197, 1.306_562_964_876_376]
                .iter()
                .enumerate()
            {
                let alpha = sin_w0 / (2.0 * q);
                let a0 = 1.0 + alpha;
                self.aa_coeffs[section] = [
                    ((1.0 - cos_w0) / 2.0 / a0) as f32,
                    ((1.0 - cos_w0) / a0) as f32,
                    ((1.0 - cos_w0) / 2.0 / a0) as f32,
                    ((-2.0 * cos_w0) / a0) as f32,
                    ((1.0 - alpha) / a0) as f32,
                ];
            }
        }
    }

    /// Runs one input frame through the anti-aliasing cascade (no-op
    /// unless downsampling). Denormals are flushed to zero.
    fn aa_process(&mut self, frame: InputFrame) -> InputFrame {
        if !self.aa_active {
            return frame;
        }
        let mut out = [0.0_f32; MAX_CAPTURE_CHANNELS];
        for channel in 0..self.channels {
            let mut x = frame[channel];
            for section in 0..2 {
                let [b0, b1, b2, a1, a2] = self.aa_coeffs[section];
                let state = &mut self.aa_state[channel][section];
                let mut y = b0 * x + b1 * state[0] + b2 * state[1] - a1 * state[2] - a2 * state[3];
                if y.abs() < 1e-20 {
                    y = 0.0;
                }
                state[1] = state[0];
                state[0] = x;
                state[3] = state[2];
                state[2] = y;
                x = y;
            }
            out[channel] = x;
        }
        out
    }

    /// Input and output devices choose their callback sizes independently.
    /// Several input bursts may be fresh when one output callback begins.
    pub(crate) fn begin_output_callback(&mut self, frames: usize) {
        self.output_demand = (frames as f64 * self.step).ceil() as usize;
    }

    /// Cushion and backlog limits in input frames, scaled for faster inputs.
    fn limits(&self) -> (usize, usize) {
        let scale = self.step.max(1.0);
        // Allow a callback plus a cushion for clock drift and scheduling
        // jitter. Use both callback sizes, not queue depth: a stalled
        // listener must still discard old input when it resumes.
        let burst = self
            .burst_frames
            .load(Ordering::Relaxed)
            .max(self.output_demand)
            .min(MONITOR_CAPACITY_FRAMES);
        let prime = ((MONITOR_PRIME_FRAMES as f64 * scale) as usize).max(burst);
        let max_backlog = ((MONITOR_MAX_BACKLOG_FRAMES as f64 * scale) as usize)
            .max(2 * burst)
            .min(MONITOR_CAPACITY_FRAMES - 1)
            .max(prime);
        (prime, max_backlog)
    }

    fn pop_frame(&mut self) -> Option<InputFrame> {
        if self.consumer.slots() < self.channels {
            return None;
        }
        let mut frame = [0.0; MAX_CAPTURE_CHANNELS];
        for sample in &mut frame[..self.channels] {
            *sample = self.consumer.pop().ok()?;
        }
        Some(self.aa_process(frame))
    }

    /// Start a new render slice. Only its first listener advances the input clock.
    pub(crate) fn begin_chunk(&mut self) {
        self.ready = None;
    }

    pub fn add_into(&mut self, left: &mut [f32], right: &mut [f32], frames: usize) {
        self.begin_output_callback(
            frames
                .min(left.len())
                .min(right.len())
                .min(crate::graph::MAX_BLOCK_FRAMES),
        );
        self.begin_chunk();
        self.mix_route(InputChannelMap::default(), left, right, frames);
    }

    pub(crate) fn mix_route(
        &mut self,
        map: InputChannelMap,
        left: &mut [f32],
        right: &mut [f32],
        frames: usize,
    ) {
        let frames = frames
            .min(left.len())
            .min(right.len())
            .min(crate::graph::MAX_BLOCK_FRAMES);
        if self.ready.is_none() {
            self.ready = Some(0);
            self.prepare(frames);
        }
        let (l, r) = map.indices(self.channels);
        for (i, frame) in self
            .block
            .chunks_exact(self.channels)
            .take(self.ready.unwrap_or(0).min(frames))
            .enumerate()
        {
            left[i] += frame[l];
            right[i] += frame[r];
        }
    }

    fn prepare(&mut self, frames: usize) {
        let mut available = self.consumer.slots() / self.channels;
        let (prime, max_backlog) = self.limits();
        if available > max_backlog {
            let skip = available - prime;
            if let Ok(chunk) = self.consumer.read_chunk(skip * self.channels) {
                chunk.commit_all();
            }
            // Interpolation must not replay the two frames from before the skip.
            self.primed = false;
            available = prime;
        }
        if !self.primed {
            if available < prime.max(2) {
                return;
            }
            let (Some(current), Some(next)) = (self.pop_frame(), self.pop_frame()) else {
                return;
            };
            (self.current, self.next, self.phase) = (current, next, 0.0);
            self.primed = true;
            available -= 2;
        }
        // Read a little faster when the backlog grows, slower when it shrinks.
        let error = (available as f64 - prime as f64) / prime.max(1) as f64;
        let step = self.step
            * (1.0
                + (error * MONITOR_DRIFT_CORRECTION)
                    .clamp(-MONITOR_DRIFT_CORRECTION, MONITOR_DRIFT_CORRECTION));
        for i in 0..frames {
            let t = self.phase as f32;
            for ch in 0..self.channels {
                self.block[i * self.channels + ch] =
                    self.current[ch] + (self.next[ch] - self.current[ch]) * t;
            }
            self.ready = Some(i + 1);
            self.phase += step;
            while self.phase >= 1.0 {
                let Some(frame) = self.pop_frame() else {
                    // Underrun: wait for a fresh cushion rather than crackling every block.
                    self.primed = false;
                    return;
                };
                self.current = self.next;
                self.next = frame;
                self.phase -= 1.0;
            }
        }
    }

    /// Drops queued input (while no track is listening).
    pub fn discard(&mut self) {
        let available = self.consumer.slots() / self.channels * self.channels;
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
        (Self::new(consumer, 48_000), producer)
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
    Arc::new(DecodedAudio::from_channels(sample_rate, left, right, peaks))
}

/// Writes a take as a 32-bit float stereo WAV, replacing any existing file.
pub fn write_recording_wav(
    path: &Path,
    sample_rate: u32,
    interleaved: &[f32],
) -> Result<(), hound::Error> {
    write_stereo_wav_with_overwrite(path, sample_rate, interleaved.iter().copied(), true)
}

/// Writes a take as a 32-bit float stereo WAV through an atomic staged file:
/// the destination is only replaced (or, with `overwrite == false`, created)
/// once the whole take has been encoded, so a failed write leaves any
/// existing file at `path` intact.
pub fn write_recording_wav_with_overwrite(
    path: &Path,
    sample_rate: u32,
    interleaved: &[f32],
    overwrite: bool,
) -> Result<(), hound::Error> {
    write_stereo_wav_with_overwrite(path, sample_rate, interleaved.iter().copied(), overwrite)
}

/// Writes processed stereo PCM as a floating-point WAV.
pub fn write_audio_buffer_wav(
    path: &Path,
    audio: &daw_core::DecodedAudio,
) -> Result<(), hound::Error> {
    let samples = audio
        .left_slice()
        .iter()
        .zip(audio.right_slice())
        .flat_map(|(&left, &right)| [left, right]);
    write_stereo_wav(path, audio.sample_rate, samples)
}

fn write_stereo_wav(
    path: &Path,
    sample_rate: u32,
    samples: impl Iterator<Item = f32>,
) -> Result<(), hound::Error> {
    write_stereo_wav_with_overwrite(path, sample_rate, samples, true)
}

fn write_stereo_wav_with_overwrite(
    path: &Path,
    sample_rate: u32,
    samples: impl Iterator<Item = f32>,
    overwrite: bool,
) -> Result<(), hound::Error> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut output = daw_core::file_io::AtomicFile::create(path).map_err(hound::Error::IoError)?;
    {
        let mut writer = hound::WavWriter::new(std::io::BufWriter::new(output.file_mut()), spec)?;
        for sample in samples {
            writer.write_sample(sample)?;
        }
        writer.finalize()?;
    }
    output.commit(overwrite).map_err(hound::Error::IoError)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lost_input_distinguishes_disconnects_and_stalls_from_recoverable_events() {
        let health = InputHealth::default();
        let start = Instant::now();
        let mut last = start;
        health.report(cpal::ErrorKind::Xrun);
        health.report(cpal::ErrorKind::DeviceChanged);
        health.received.store(true, Ordering::Relaxed);
        assert!(!health.lost(&mut last, start + Duration::from_secs(3)));
        assert!(!health.lost(&mut last, start + Duration::from_secs(4)));
        assert!(health.lost(&mut last, start + Duration::from_secs(5)));
        health.received.store(true, Ordering::Relaxed);
        health.report(cpal::ErrorKind::DeviceNotAvailable);
        assert!(health.lost(&mut last, start + Duration::from_secs(6)));
    }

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
            (decoded.left_slice()[100] + decoded.right_slice()[100]).abs() < 1e-6,
            "channels stay separate"
        );

        let direct = recording_to_decoded(rate, &take);
        assert_eq!(direct.left_slice(), decoded.left_slice());
        assert!(!direct.peaks.is_empty());
    }

    #[test]
    fn no_clobber_take_write_preserves_the_existing_file() {
        let dir = std::env::temp_dir().join(format!("overdaw_atomic_{}", std::process::id()));
        let path = dir.join("nested").join("take.wav");
        write_recording_wav_with_overwrite(&path, 44_100, &[0.25, -0.25], false).unwrap();
        let before = std::fs::read(&path).unwrap();
        // A second take aimed at the same path must fail without touching it,
        // and must not leave the staged replacement behind.
        assert!(write_recording_wav_with_overwrite(&path, 44_100, &[0.9, -0.9], false).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        // With overwrite allowed, the staged write replaces it atomically.
        write_recording_wav_with_overwrite(&path, 44_100, &[0.9, -0.9], true).unwrap();
        let decoded = crate::decode_audio_file(&path).unwrap();
        assert!((decoded.left_slice()[0] - 0.9).abs() < 1e-6);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn capture_folds_selected_channels_to_stereo() {
        fn capture_with(map: InputChannelMap) -> (Capture, Consumer<f32>) {
            let (producer, consumer) = RingBuffer::new(16);
            let (monitor, _sink) = RingBuffer::new(16);
            (
                Capture {
                    producer,
                    monitor,
                    monitor_burst: Arc::new(AtomicUsize::new(0)),
                    channels: 4,
                    capture_channels: 4,
                    dropped: Arc::new(AtomicU64::new(0)),
                    peak: Arc::new(AtomicU32::new(0)),
                    channel_peaks: Arc::new(std::array::from_fn(|_| AtomicU32::new(0))),
                    channel_map: Arc::new(AtomicU32::new(map.encode())),
                },
                consumer,
            )
        }
        let frame = [0.5_f32, 0.0, -0.25, 0.75];
        let drain = |consumer: &mut Consumer<f32>| {
            let mut out = Vec::new();
            while let Ok(sample) = consumer.pop() {
                out.push(sample);
            }
            out
        };
        for (map, expected) in [
            (InputChannelMap::Mono(0), vec![0.5, 0.5]),
            (InputChannelMap::Mono(2), vec![-0.25, -0.25]),
            (InputChannelMap::StereoPair(0), vec![0.5, 0.0]),
            (InputChannelMap::StereoPair(2), vec![-0.25, 0.75]),
            // Out-of-range indices clamp instead of panicking.
            (InputChannelMap::Mono(9), vec![0.75, 0.75]),
            (InputChannelMap::StereoPair(9), vec![0.75, 0.75]),
        ] {
            let (mut capture, mut consumer) = capture_with(map);
            capture.push::<f32>(&frame);
            let raw = drain(&mut consumer);
            let mut stereo = Vec::new();
            demux_interleaved(&raw, 4, map, &mut stereo);
            assert_eq!(stereo, expected, "{map:?}");
        }
        assert_eq!(InputChannelMap::Mono(1).label(), "Input 2 (Mono)");
        assert_eq!(
            InputChannelMap::StereoPair(2).label(),
            "Inputs 3–4 (Stereo)"
        );
    }

    #[test]
    fn demux_extracts_mono_and_stereo_pairs_without_crosstalk() {
        // Two frames of four channels: ch0, ch1, ch2, ch3.
        let raw = [0.1_f32, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8];
        let mut out = Vec::new();
        demux_interleaved(&raw, 4, InputChannelMap::Mono(0), &mut out);
        assert_eq!(out, vec![0.1, 0.1, 0.5, 0.5]);
        out.clear();
        demux_interleaved(&raw, 4, InputChannelMap::Mono(1), &mut out);
        assert_eq!(out, vec![0.2, 0.2, 0.6, 0.6]);
        out.clear();
        demux_interleaved(&raw, 4, InputChannelMap::StereoPair(0), &mut out);
        assert_eq!(out, vec![0.1, 0.2, 0.5, 0.6]);
        out.clear();
        demux_interleaved(&raw, 4, InputChannelMap::StereoPair(2), &mut out);
        assert_eq!(out, vec![0.3, 0.4, 0.7, 0.8]);
    }

    #[test]
    fn steady_monitor_blocks_do_not_drop_the_last_input_frame() {
        for rate in [44_100, 48_000] {
            for frames in [64, 128, 256] {
                let (mut producer, consumer) = RingBuffer::new(MONITOR_CAPACITY_FRAMES * 2);
                let mut feed = MonitorFeed::new(consumer, rate);
                feed.set_output_rate(rate);
                let mut left = [0.0; 256];
                let mut right = [0.0; 256];
                for block in 1..=100 {
                    for _ in 0..frames {
                        producer.push(0.25).unwrap();
                        producer.push(-0.25).unwrap();
                    }
                    left.fill(0.0);
                    right.fill(0.0);
                    assert_no_alloc::assert_no_alloc(|| {
                        feed.add_into(&mut left, &mut right, frames)
                    });
                    let expected = if block * frames >= MONITOR_PRIME_FRAMES {
                        0.25
                    } else {
                        0.0
                    };
                    for i in 0..frames {
                        assert_eq!(
                            (left[i], right[i]),
                            (expected, -expected),
                            "{rate} Hz, {frames} frames, block {block}, frame {i}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn monitor_keeps_large_input_callbacks_but_skips_stale_audio() {
        use crate::graph::CONTROL_BLOCK_FRAMES;

        for burst in [512, 1_024, 2_048] {
            let (monitor, consumer) = RingBuffer::new(MONITOR_CAPACITY_FRAMES * 2);
            let (producer, _recording) = RingBuffer::new(32 * burst * 2);
            let mut feed = MonitorFeed::new(consumer, 48_000);
            let mut capture = Capture {
                producer,
                monitor,
                monitor_burst: Arc::clone(&feed.burst_frames),
                channels: 2,
                capture_channels: 2,
                dropped: Arc::new(AtomicU64::new(0)),
                peak: Arc::new(AtomicU32::new(0)),
                channel_peaks: Arc::new(std::array::from_fn(|_| AtomicU32::new(0))),
                channel_map: Arc::new(AtomicU32::new(InputChannelMap::default().encode())),
            };
            let mut left = [0.0; CONTROL_BLOCK_FRAMES];
            let mut right = [0.0; CONTROL_BLOCK_FRAMES];
            let input = [0.25_f32, -0.25].repeat(burst);
            for _ in 0..16 {
                assert_no_alloc::assert_no_alloc(|| capture.push(&input));
                for _ in 0..burst / CONTROL_BLOCK_FRAMES {
                    left.fill(0.0);
                    right.fill(0.0);
                    assert_no_alloc::assert_no_alloc(|| {
                        feed.add_into(&mut left, &mut right, CONTROL_BLOCK_FRAMES)
                    });
                    assert_eq!(left, [0.25; CONTROL_BLOCK_FRAMES]);
                    assert_eq!(right, [-0.25; CONTROL_BLOCK_FRAMES]);
                }
            }
            // Simulate a stopped listener. Only the newest callback should
            // be heard, not an old backlog or a cached interpolation sample.
            capture.push(&input);
            capture.push(&input);
            capture.push(&vec![0.75_f32; burst * 2]);
            left.fill(0.0);
            right.fill(0.0);
            feed.add_into(&mut left, &mut right, CONTROL_BLOCK_FRAMES);
            assert_eq!(left, [0.75; CONTROL_BLOCK_FRAMES]);
            assert_eq!(right, [0.75; CONTROL_BLOCK_FRAMES]);
        }
    }

    #[test]
    fn monitor_keeps_small_input_bursts_for_the_whole_output_callback() {
        use crate::clap_host::ClapTrackCommand;
        use crate::graph::CONTROL_BLOCK_FRAMES;

        // The device's 2,048-frame callback is split into 128-frame slices.
        // Eight smaller input callbacks may all be fresh when rendering starts.
        const OUTPUT: usize = 2_048;
        const INPUT: usize = 256;
        let project = daw_core::Project::default();
        let (mut engine, mut io) = crate::AudioEngine::from_project(48_000, &project);
        let (feed, mut writer) = MonitorFeed::for_test(0, 0.0);
        feed.burst_frames.store(INPUT, Ordering::Relaxed);
        io.clap_cmd_tx
            .push(ClapTrackCommand::SetMonitor {
                feed: Some(Box::new(feed)),
            })
            .unwrap();
        io.clap_cmd_tx
            .push(ClapTrackCommand::SetMonitorTrack {
                track_id: project.tracks[0].id,
            })
            .unwrap();

        let mut out = [0.0_f32; OUTPUT * 2];
        for block in 0..4 {
            if block == 2 {
                // A stalled listener left two full output buffers of stale
                // input. Skip them, but keep the fresh buffer that follows.
                for _ in 0..2 * OUTPUT * 2 {
                    writer.push(-0.25).unwrap();
                }
            }
            for _ in 0..OUTPUT / INPUT {
                for _ in 0..INPUT * 2 {
                    writer.push(0.25).unwrap();
                }
            }
            assert_no_alloc::assert_no_alloc(|| engine.render_interleaved_f32(&mut out, 2));
            for (index, slice) in out
                .as_chunks::<{ CONTROL_BLOCK_FRAMES * 2 }>()
                .0
                .iter()
                .enumerate()
            {
                assert!(
                    slice.iter().all(|&sample| sample > 0.01),
                    "missing or stale input at output callback {block}, slice {index}"
                );
            }
        }
    }

    #[test]
    fn monitor_callback_demand_uses_input_clock_and_adapts_to_buffer_changes() {
        let (mut feed, _writer) = MonitorFeed::for_test(0, 0.0);
        feed.set_output_rate(24_000);
        feed.begin_output_callback(2_048);
        assert_eq!(feed.limits().0, 4_096);
        feed.set_output_rate(96_000);
        feed.begin_output_callback(2_049);
        assert_eq!(feed.limits().0, 1_025);
        feed.begin_output_callback(128);
        assert_eq!(
            feed.limits(),
            (MONITOR_PRIME_FRAMES, MONITOR_MAX_BACKLOG_FRAMES)
        );
    }

    #[test]
    fn monitor_resamples_a_slower_input_to_the_output_rate() {
        let (mut producer, consumer) = RingBuffer::new(MONITOR_CAPACITY_FRAMES * 2);
        // A 24 kHz ramp heard through a 48 kHz output: every input frame lasts two frames.
        for i in 0..1_000 {
            let v = i as f32 / 1_000.0;
            producer.push(v).unwrap();
            producer.push(-v).unwrap();
        }
        let mut feed = MonitorFeed::new(consumer, 24_000);
        feed.set_output_rate(48_000);
        let (mut left, mut right) = (vec![0.0; 512], vec![0.0; 512]);
        feed.add_into(&mut left, &mut right, 512);
        let used = 1_000 - feed.consumer.slots() / 2;
        assert!(
            (255..=259).contains(&used),
            "about 256 input frames, used {used}"
        );
        // Interpolated halfway between neighbours, channels kept apart.
        assert!((left[1] - 0.0005).abs() < 1e-5, "{}", left[1]);
        assert!((left[100] + right[100]).abs() < 1e-6);
        assert!(left.windows(2).all(|w| w[1] >= w[0]), "smooth ramp");
    }

    /// Needs a real input device: `cargo test -p daw-engine -- --ignored live_input`.
    #[test]
    #[ignore = "opens the default audio input device"]
    fn live_input_captures_frames() {
        let mut input =
            AudioInput::start(None, None, InputChannelMap::default()).expect("an input device");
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
    #[test]
    fn monitor_downsampling_rejects_aliases() {
        // 96 kHz input monitored at 48 kHz: 36 kHz must be filtered out
        // before decimation; 1 kHz passes at ~unity.
        let render_rms = |freq_hz: f32| -> f64 {
            let (mut producer, consumer) = RingBuffer::new(MONITOR_CAPACITY_FRAMES * 2);
            let mut feed = MonitorFeed::new(consumer, 96_000);
            feed.set_output_rate(48_000);
            let mut out: Vec<f32> = Vec::with_capacity(8 * 1_024);
            let mut phase = 0_u64;
            let (mut l, mut r) = (vec![0.0_f32; 512], vec![0.0_f32; 512]);
            assert_no_alloc::assert_no_alloc(|| {
                for _ in 0..8 {
                    for _ in 0..1_024 {
                        let s =
                            (2.0 * core::f32::consts::PI * freq_hz * phase as f32 / 96_000.0).sin();
                        phase += 1;
                        let _ = producer.push(s);
                        let _ = producer.push(s);
                    }
                    l.fill(0.0);
                    r.fill(0.0);
                    feed.add_into(&mut l, &mut r, 512);
                    out.extend_from_slice(&l);
                    out.extend_from_slice(&r);
                }
            });
            drop(producer);
            let region = &out[1_024..];
            (region.iter().map(|s| f64::from(*s * *s)).sum::<f64>() / region.len() as f64).sqrt()
        };
        let aliased = render_rms(36_000.0);
        assert!(
            aliased < 0.06,
            "36 kHz alias must be rejected, rms {aliased}"
        );
        let passband = render_rms(1_000.0);
        assert!(passband > 0.65, "1 kHz passband near unity, rms {passband}");
    }
}
