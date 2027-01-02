//! Pure-Rust audio sample/clip decoding via `symphonia`, waveform peak extraction,
//! and project-level [`AudioBufferCache`] management.

use core::fmt;
use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use daw_core::{
    AudioClipSchedule, DecodedAudio, MAX_TRACKS, MappedChannels, Project, ScheduledAudioClip,
};
use symphonia::core::audio::{Channels, SampleBuffer};
use symphonia::core::codecs::{CODEC_TYPE_NULL, DecoderOptions};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::{MediaSource, MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

/// Frames per finest waveform peak bin: fine enough that a zoomed-in clip keeps
/// its detail (coarser levels for zoomed-out views live in `DecodedAudio`).
const WAVEFORM_FRAMES_PER_PEAK: usize = 256;
const MAX_WAVEFORM_PEAKS: usize = 1 << 20;
const MIN_WAVEFORM_PEAKS: usize = 64;

/// Errors raised while probing or decoding an audio sample file.
#[derive(Debug)]
pub enum AudioDecodeError {
    Io(std::io::Error),
    Probe(String),
    NoAudioTrack,
    UnsupportedSampleRate,
    Decode(String),
    EmptyAudio,
}

impl fmt::Display for AudioDecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "audio file I/O error: {err}"),
            Self::Probe(msg) => write!(f, "unsupported or unrecognized audio format: {msg}"),
            Self::NoAudioTrack => write!(f, "no decodable audio track found in file"),
            Self::UnsupportedSampleRate => write!(f, "audio track reports invalid sample rate"),
            Self::Decode(msg) => write!(f, "audio decode failed: {msg}"),
            Self::EmptyAudio => write!(f, "decoded audio contains zero sample frames"),
        }
    }
}

impl std::error::Error for AudioDecodeError {}

impl From<std::io::Error> for AudioDecodeError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

/// Decodes a WAV, FLAC, MP3, or OGG Vorbis file on disk into an immutable stereo buffer.
pub fn decode_audio_file(path: &Path) -> Result<Arc<DecodedAudio>, AudioDecodeError> {
    decode_audio_file_limited(path, usize::MAX)
}

/// Enforce a caller's decoded frame budget even for streams with a missing or
/// inaccurate frame count. Used for bounded sample imports; ordinary desktop timeline imports may be longer.
pub fn decode_audio_file_limited(
    path: &Path,
    max_frames: usize,
) -> Result<Arc<DecodedAudio>, AudioDecodeError> {
    let file = std::fs::File::open(path)?;
    let mss = MediaSourceStream::new(Box::new(file), MediaSourceStreamOptions::default());
    let ext = path.extension().and_then(|s| s.to_str());
    decode_media_source(mss, ext, max_frames)
}

/// The sample rate a file declares, read from its header without decoding.
pub fn audio_file_sample_rate(path: &Path) -> Result<u32, AudioDecodeError> {
    let file = std::fs::File::open(path)?;
    let mss = MediaSourceStream::new(Box::new(file), MediaSourceStreamOptions::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|s| s.to_str()) {
        hint.with_extension(ext);
    }
    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|err| AudioDecodeError::Probe(err.to_string()))?;
    probed
        .format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        .ok_or(AudioDecodeError::NoAudioTrack)?
        .codec_params
        .sample_rate
        .ok_or(AudioDecodeError::UnsupportedSampleRate)
}

/// Decode only `frames` frames starting at `start_frame`, however long the
/// file is. Frames before the window are decoded and dropped, never kept, and
/// reading stops once the window is full. The result is shorter than
/// `frames` (possibly empty) when the file ends first.
pub fn decode_audio_file_window(
    path: &Path,
    start_frame: u64,
    frames: usize,
) -> Result<Arc<DecodedAudio>, AudioDecodeError> {
    let file = std::fs::File::open(path)?;
    let mss = MediaSourceStream::new(Box::new(file), MediaSourceStreamOptions::default());
    let ext = path.extension().and_then(|s| s.to_str());
    decode_media_source_in(mss, ext, frames, Some(start_frame))
}

/// Decodes raw audio bytes in memory (WAV, FLAC, MP3, OGG Vorbis) into an immutable stereo buffer.
pub fn decode_audio_bytes(
    bytes: Vec<u8>,
    extension_hint: Option<&str>,
) -> Result<Arc<DecodedAudio>, AudioDecodeError> {
    let cursor = Cursor::new(bytes);
    let source: Box<dyn MediaSource> = Box::new(cursor);
    let mss = MediaSourceStream::new(source, MediaSourceStreamOptions::default());
    decode_media_source(mss, extension_hint, usize::MAX)
}

/// How far short of the container's declared frame count an EOF may fall
/// and still count as a clean end (codec priming/padding tolerance).
const EOF_FRAME_TOLERANCE: u64 = 4096;

/// Whether an `UnexpectedEof` after `decoded_frames` frames means the file
/// was truncated mid-stream: nothing decoded at all, or materially short
/// of the declared `n_frames` (beyond normal priming/padding tolerance).
fn eof_is_truncated(decoded_frames: usize, expected_frames: Option<u64>) -> bool {
    if decoded_frames == 0 {
        return true;
    }
    match expected_frames {
        Some(expected) => (decoded_frames as u64).saturating_add(EOF_FRAME_TOLERANCE) < expected,
        None => false,
    }
}

fn truncation_error(decoded_frames: usize, expected_frames: Option<u64>) -> AudioDecodeError {
    AudioDecodeError::Decode(format!(
        "audio file is truncated: decoded {decoded_frames} of {} frames",
        expected_frames.map_or_else(|| "?".to_owned(), |expected| expected.to_string())
    ))
}

/// Whether a decoded frame's `(sample_rate, channel_count)` no longer
/// matches the stream's first frame (e.g. an incompatible chained stream
/// after `ResetRequired`).
fn stream_spec_changed(first: Option<(u32, usize)>, sample_rate: u32, channels: usize) -> bool {
    first.is_some_and(|(rate, count)| rate != sample_rate || count != channels)
}

/// Frames above which decoded audio is memory-mapped from temp files
/// instead of retained in heap buffers (8M stereo f32 frames = 64 MiB).
const MAPPED_DECODE_THRESHOLD_FRAMES: u64 = 8_000_000;
/// Hard cap for heap-retained decoded audio (64M frames = 512 MiB stereo).
const MEMORY_DECODE_MAX_FRAMES: usize = 64 * 1024 * 1024;

/// Stereo channels memory-mapped from the temp files a mapped decode
/// wrote. Dropping the last handle unmaps and removes the files.
struct MappedFileChannels {
    // The mappings go first: Windows keeps a mapped file from being deleted.
    left_map: memmap2::Mmap,
    right_map: memmap2::Mmap,
    frames: usize,
    // Closing these frees the disk space (see `mapped_temp_files`).
    _left_file: std::fs::File,
    _right_file: std::fs::File,
}

impl MappedFileChannels {
    fn open(
        left_file: std::fs::File,
        right_file: std::fs::File,
        frames: usize,
    ) -> Result<Self, AudioDecodeError> {
        let expected = frames
            .checked_mul(4)
            .ok_or_else(|| AudioDecodeError::Decode("decoded size overflow".into()))?;
        let open_map = |file: &std::fs::File| -> Result<memmap2::Mmap, AudioDecodeError> {
            // SAFETY: the mapping is only read through `&self` channel
            // slices for exactly `frames` f32s; the constructor checked
            // the file length is exactly `frames * 4`, page-aligned
            // pointer, so the f32 slice view is sound. The temp file has no
            // name, so nothing else can open, truncate or replace it.
            let map = unsafe { memmap2::Mmap::map(file) }?;
            if map.len() != expected {
                return Err(AudioDecodeError::Decode(format!(
                    "mapped decode temp file has {} bytes, expected {expected}",
                    map.len()
                )));
            }
            // Ask the kernel to read the whole mapping ahead now, on this
            // decode thread, rather than fault it in from the audio thread.
            #[cfg(unix)]
            let _ = map.advise(memmap2::Advice::WillNeed);
            Ok(map)
        };
        Ok(Self {
            left_map: open_map(&left_file)?,
            right_map: open_map(&right_file)?,
            frames,
            _left_file: left_file,
            _right_file: right_file,
        })
    }
}

impl daw_core::MappedChannels for MappedFileChannels {
    fn left(&self) -> &[f32] {
        // SAFETY: see `open` — length and alignment validated there.
        unsafe { std::slice::from_raw_parts(self.left_map.as_ptr().cast(), self.frames) }
    }

    fn right(&self) -> &[f32] {
        // SAFETY: see `open` — length and alignment validated there.
        unsafe { std::slice::from_raw_parts(self.right_map.as_ptr().cast(), self.frames) }
    }

    fn frames(&self) -> usize {
        self.frames
    }
}

/// Keeps memory-mapped decodes resident while they are alive.
///
/// The audio thread reads mapped clips directly (`DecodedAudio::left_slice`).
/// A page the OS has evicted would then be read from disk inside the
/// output callback, which is an audible dropout. A background thread
/// touches one byte in every page of every live mapping each
/// [`WARM_INTERVAL`], so the pages stay recently used and the audio thread
/// rarely faults. Under real memory pressure the OS can still evict; this
/// narrows the window, it does not pin memory.
mod residency {
    use super::MappedFileChannels;
    use daw_core::MappedChannels as _;
    use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
    use std::time::Duration;

    pub(super) const WARM_INTERVAL: Duration = Duration::from_millis(500);
    /// f32 samples per 4 KiB page: the smallest page size in use, so every
    /// page is touched on 16 KiB-page systems too.
    const PAGE_STRIDE: usize = 4096 / std::mem::size_of::<f32>();

    fn registry() -> &'static Mutex<Vec<Weak<MappedFileChannels>>> {
        static REGISTRY: OnceLock<Mutex<Vec<Weak<MappedFileChannels>>>> = OnceLock::new();
        REGISTRY.get_or_init(|| {
            // Best effort: without the thread mapped audio simply behaves
            // as before (faulted in on demand).
            let _ = std::thread::Builder::new()
                .name("overdaw-mmap-warm".into())
                .spawn(|| {
                    loop {
                        std::thread::sleep(WARM_INTERVAL);
                        warm_once();
                    }
                });
            Mutex::new(Vec::new())
        })
    }

    /// Starts keeping `channels` resident until its last handle drops.
    pub(super) fn register(channels: &Arc<MappedFileChannels>) {
        registry()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Arc::downgrade(channels));
    }

    /// Touches every page of every live mapping once and forgets dropped
    /// ones. Returns how many mappings are still alive.
    pub(super) fn warm_once() -> usize {
        // Production has exactly one sweeping thread. Tests also invoke
        // sweeps directly; join any in-flight background sweep before taking
        // another snapshot, so the caller can observe its temporary Arcs drop.
        #[cfg(test)]
        let _sweep = {
            static SWEEP: Mutex<()> = Mutex::new(());
            SWEEP.lock().unwrap_or_else(PoisonError::into_inner)
        };
        // Take strong handles under the lock and touch outside it, so a
        // decode finishing elsewhere never waits for a warm pass.
        let live: Vec<Arc<MappedFileChannels>> = {
            let mut entries = registry().lock().unwrap_or_else(PoisonError::into_inner);
            entries.retain(|weak| weak.strong_count() > 0);
            entries.iter().filter_map(Weak::upgrade).collect()
        };
        for channels in &live {
            touch(channels.left());
            touch(channels.right());
        }
        // Any last handle dropped here unmaps and deletes its temp files on
        // this background thread, never on the audio thread.
        live.len()
    }

    // Capture allocation identity while the caller still owns the mapping.
    // A virtual address captured before drop can later belong to another test.
    #[cfg(test)]
    pub(super) fn registered_mapping(left: &[f32]) -> Option<Weak<MappedFileChannels>> {
        registry()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|weak| {
                weak.upgrade()
                    .is_some_and(|channels| std::ptr::eq(channels.left(), left))
            })
            .cloned()
    }

    #[cfg(test)]
    pub(super) fn has_registration(mapping: &Weak<MappedFileChannels>) -> bool {
        registry()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .any(|weak| Weak::ptr_eq(weak, mapping))
    }

    fn touch(samples: &[f32]) {
        for index in (0..samples.len()).step_by(PAGE_STRIDE) {
            std::hint::black_box(samples[index]);
        }
        if let Some(&last) = samples.last() {
            std::hint::black_box(last);
        }
    }
}

/// Temp files for a mapped decode, owned by this one decode.
///
/// They have no name a second decode, another program or another user could
/// share: two handles decoding the same long clip (UI cache + offline export,
/// say) must never use one file, or the second would truncate it while the
/// first still has it mapped (corrupt audio or SIGBUS). The system deletes
/// them when their last handle closes, so a crash leaves nothing behind. The
/// cost is re-decoding instead of reusing a previous decode's temp files.
fn mapped_temp_files() -> Result<(std::fs::File, std::fs::File), AudioDecodeError> {
    Ok((tempfile::tempfile()?, tempfile::tempfile()?))
}

/// Where versions up to 1.1.2 kept named temp files for long clips. A crash
/// left them there: about 1.4 GB for each hour of audio.
const OLD_DECODE_FOLDER: &str = "overdaw-decoded-cache";

/// Deletes the decoded audio an older version left in the temp folder when
/// it crashed. Call it once at launch, off the UI thread.
pub fn remove_leftover_decodes() {
    let folder = std::env::temp_dir().join(OLD_DECODE_FOLDER);
    // An older version may be running. It has long mapped any file of this
    // age, and a mapped file survives its deletion, or on Windows refuses it.
    remove_old_decodes_in(&folder, std::time::Duration::from_hours(1));
}

fn remove_old_decodes_in(folder: &Path, min_age: std::time::Duration) {
    if !std::fs::symlink_metadata(folder).is_ok_and(|meta| meta.is_dir()) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let ours = name
            .to_str()
            .is_some_and(|name| name.starts_with("overdaw-") && name.ends_with(".raw"));
        let old = entry.metadata().is_ok_and(|meta| {
            meta.is_file()
                && meta
                    .modified()
                    .is_ok_and(|at| at.elapsed().is_ok_and(|age| age >= min_age))
        });
        if ours && old {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    // Only goes when nothing is left in it.
    let _ = std::fs::remove_dir(folder);
}

/// Destination for decoded frames: heap vectors (bounded by
/// [`MEMORY_DECODE_MAX_FRAMES`]) or temp files later memory-mapped.
enum DecodeSink {
    Memory {
        left: Vec<f32>,
        right: Vec<f32>,
    },
    Mapped {
        left_writer: std::io::BufWriter<std::fs::File>,
        right_writer: std::io::BufWriter<std::fs::File>,
        frames: usize,
    },
}

impl DecodeSink {
    fn frames(&self) -> usize {
        match self {
            Self::Memory { left, .. } => left.len(),
            Self::Mapped { frames, .. } => *frames,
        }
    }

    /// Bound the *synthesized gap*, not valid decoded audio on long clips.
    /// Never allocate packet-sized silence, including for a disk-backed clip.
    fn push_gap(
        &mut self,
        gap: u64,
        concealed: &mut usize,
        declared_frames: Option<u64>,
    ) -> Result<(), AudioDecodeError> {
        let counts = usize::try_from(gap).ok().and_then(|gap| {
            Some((
                gap,
                self.frames().checked_add(gap)?,
                concealed.checked_add(gap)?,
            ))
        });
        let Some((gap, end, total)) = counts.filter(|&(_, end, total)| {
            total <= MEMORY_DECODE_MAX_FRAMES
                && (!matches!(self, Self::Memory { .. }) || end <= MEMORY_DECODE_MAX_FRAMES)
                && declared_frames.is_none_or(|declared| {
                    end as u64 <= declared.saturating_add(EOF_FRAME_TOLERANCE)
                })
        }) else {
            return Err(AudioDecodeError::Decode(
                "Damaged audio packet exceeds the clip's recovery bounds".into(),
            ));
        };
        const ZERO: [f32; 4096] = [0.0; 4096];
        let mut remaining = gap;
        while remaining > 0 {
            let chunk = remaining.min(ZERO.len());
            self.push_batch(&ZERO[..chunk], &ZERO[..chunk])?;
            remaining -= chunk;
        }
        debug_assert_eq!(self.frames(), end);
        *concealed = total;
        Ok(())
    }

    fn push_batch(&mut self, left: &[f32], right: &[f32]) -> Result<(), AudioDecodeError> {
        match self {
            Self::Memory {
                left: acc_l,
                right: acc_r,
            } => {
                acc_l.extend_from_slice(left);
                acc_r.extend_from_slice(right);
                Ok(())
            }
            Self::Mapped {
                left_writer,
                right_writer,
                frames,
                ..
            } => {
                use std::io::Write as _;
                let mut bytes = Vec::with_capacity(left.len() * 4);
                for sample in left {
                    bytes.extend_from_slice(&sample.to_le_bytes());
                }
                left_writer.write_all(&bytes)?;
                bytes.clear();
                for sample in right {
                    bytes.extend_from_slice(&sample.to_le_bytes());
                }
                right_writer.write_all(&bytes)?;
                *frames += left.len();
                Ok(())
            }
        }
    }
}

fn decode_media_source(
    mss: MediaSourceStream,
    extension_hint: Option<&str>,
    max_frames: usize,
) -> Result<Arc<DecodedAudio>, AudioDecodeError> {
    decode_media_source_in(mss, extension_hint, max_frames, None)
}

/// With `window_start`, keep at most `max_frames` frames from that source
/// frame on, and do not hold the file's length against the limit.
fn decode_media_source_in(
    mss: MediaSourceStream,
    extension_hint: Option<&str>,
    max_frames: usize,
    window_start: Option<u64>,
) -> Result<Arc<DecodedAudio>, AudioDecodeError> {
    let mut hint = Hint::new();
    if let Some(ext) = extension_hint {
        hint.with_extension(ext);
    }

    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|err| AudioDecodeError::Probe(err.to_string()))?;

    let mut format = probed.format;
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        .ok_or(AudioDecodeError::NoAudioTrack)?;

    let track_id = track.id;
    let mut sample_rate = track.codec_params.sample_rate.unwrap_or(0);
    let codec_params = track.codec_params.clone();

    // Long clips decode onto disk and are memory-mapped: no 512 MiB heap
    // cap, and playback pages in only what it touches.
    let expected_frames = codec_params.n_frames.unwrap_or(0);
    let check_frames = |total: u64| {
        if total > max_frames as u64 {
            return Err(AudioDecodeError::Decode(format!(
                "sample exceeds the {max_frames} frame limit"
            )));
        }
        Ok(())
    };
    // Source frames read so far, kept or not (window decodes only).
    let mut position = 0_u64;
    let windowed = window_start.is_some();
    if !windowed {
        check_frames(expected_frames)?;
    }
    let use_mapped = !windowed && expected_frames > MAPPED_DECODE_THRESHOLD_FRAMES;
    let mapped_files = if use_mapped {
        Some(mapped_temp_files()?)
    } else {
        None
    };
    let mut sink = match mapped_files {
        Some((left, right)) => DecodeSink::Mapped {
            left_writer: std::io::BufWriter::new(left),
            right_writer: std::io::BufWriter::new(right),
            frames: 0,
        },
        None => DecodeSink::Memory {
            left: Vec::new(),
            right: Vec::new(),
        },
    };
    let is_mapped = matches!(sink, DecodeSink::Mapped { .. });

    let mut decoder = symphonia::default::get_codecs()
        .make(&codec_params, &DecoderOptions::default())
        .map_err(|err| AudioDecodeError::Decode(err.to_string()))?;

    let mut concealed = 0_usize;
    let mut sample_buf: Option<SampleBuffer<f32>> = None;
    // (sample_rate, channel_count) of the first decoded frame; chained
    // streams (ResetRequired) must keep compatible parameters.
    let mut stream_params: Option<(u32, usize)> = None;
    let mut batch_l: Vec<f32> = Vec::new();
    let mut batch_r: Vec<f32> = Vec::new();

    loop {
        let packet = match format.next_packet() {
            Ok(packet) => packet,
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                if !windowed && eof_is_truncated(sink.frames(), codec_params.n_frames) {
                    return Err(truncation_error(sink.frames(), codec_params.n_frames));
                }
                break;
            }
            Err(SymphoniaError::IoError(err)) => return Err(AudioDecodeError::Io(err)),
            Err(SymphoniaError::ResetRequired) => {
                decoder.reset();
                continue;
            }
            Err(err) => return Err(AudioDecodeError::Decode(err.to_string())),
        };

        if packet.track_id() != track_id {
            continue;
        }

        let decoded = match decoder.decode(&packet) {
            Ok(decoded) => decoded,
            Err(SymphoniaError::DecodeError(ref err)) => {
                // Preserve the timeline: substitute silence for the lost
                // packet instead of concatenating the survivors (which
                // would shift all later audio earlier). Only possible once
                // the stream parameters are known; before that the file's
                // shape is unknown, so fail loudly.
                let frames = packet.dur();
                if frames == 0 || stream_params.is_none() {
                    return Err(AudioDecodeError::Decode(err.to_string()));
                }
                if let Some(start) = window_start {
                    let keep = window_slice(start, position, frames, max_frames - sink.frames());
                    let silence = vec![0.0; keep.len()];
                    sink.push_batch(&silence, &silence)?;
                    position = position.saturating_add(frames);
                    if sink.frames() >= max_frames {
                        break;
                    }
                    continue;
                }
                check_frames((sink.frames() as u64).saturating_add(frames))?;
                sink.push_gap(frames, &mut concealed, codec_params.n_frames)?;
                continue;
            }
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                if !windowed && eof_is_truncated(sink.frames(), codec_params.n_frames) {
                    return Err(truncation_error(sink.frames(), codec_params.n_frames));
                }
                break;
            }
            Err(SymphoniaError::IoError(err)) => return Err(AudioDecodeError::Io(err)),
            Err(SymphoniaError::ResetRequired) => {
                decoder.reset();
                continue;
            }
            Err(err) => return Err(AudioDecodeError::Decode(err.to_string())),
        };

        let spec = *decoded.spec();
        if stream_spec_changed(stream_params, spec.rate, spec.channels.count()) {
            return Err(AudioDecodeError::Decode(
                "audio stream sample rate/channel count changed mid-file".into(),
            ));
        }
        if stream_params.is_none() {
            stream_params = Some((spec.rate, spec.channels.count()));
        }
        if sample_rate == 0 {
            sample_rate = spec.rate;
        }
        let n_channels = spec.channels.count();
        let n_frames = decoded.frames();
        if n_channels == 0 || n_frames == 0 {
            continue;
        }

        if !windowed {
            check_frames(sink.frames().saturating_add(n_frames) as u64)?;
        }
        if !is_mapped && n_frames > MEMORY_DECODE_MAX_FRAMES.saturating_sub(sink.frames()) {
            return Err(AudioDecodeError::Decode(
                "Clip exceeds the 512 MiB decoded audio limit".into(),
            ));
        }
        let needed_samples = n_frames * n_channels;
        let recreate = sample_buf
            .as_ref()
            .is_none_or(|b| b.capacity() < needed_samples);
        if recreate {
            sample_buf = Some(SampleBuffer::<f32>::new(decoded.capacity() as u64, spec));
        }

        let buf = sample_buf.as_mut().expect("sample buffer initialized");
        buf.copy_interleaved_ref(decoded);
        let interleaved = buf.samples();

        batch_l.clear();
        batch_r.clear();
        match n_channels {
            1 => {
                for &s in interleaved.iter().take(n_frames) {
                    let clean = sanitize_sample(s);
                    batch_l.push(clean);
                    batch_r.push(clean);
                }
            }
            2 => {
                for frame in interleaved.as_chunks::<2>().0.iter().take(n_frames) {
                    batch_l.push(sanitize_sample(frame[0]));
                    batch_r.push(sanitize_sample(frame[1]));
                }
            }
            _ => {
                for frame in interleaved.chunks_exact(n_channels).take(n_frames) {
                    let (mut l, mut r) = (0.0, 0.0);
                    for (channel, &value) in spec.channels.iter().zip(frame) {
                        let s = sanitize_sample(value);
                        match channel {
                            Channels::FRONT_LEFT => l += s,
                            Channels::FRONT_RIGHT => r += s,
                            Channels::REAR_LEFT | Channels::SIDE_LEFT => l += s * 0.707,
                            Channels::REAR_RIGHT | Channels::SIDE_RIGHT => r += s * 0.707,
                            Channels::LFE1 | Channels::LFE2 => {}
                            _ => {
                                l += s * 0.707;
                                r += s * 0.707;
                            }
                        }
                    }
                    batch_l.push(l);
                    batch_r.push(r);
                }
            }
        }
        if let Some(start) = window_start {
            let keep = window_slice(start, position, n_frames as u64, max_frames - sink.frames());
            sink.push_batch(&batch_l[keep.clone()], &batch_r[keep])?;
            position = position.saturating_add(n_frames as u64);
            if sink.frames() >= max_frames {
                break;
            }
            continue;
        }
        sink.push_batch(&batch_l, &batch_r)?;
    }

    if sample_rate == 0 {
        return Err(AudioDecodeError::UnsupportedSampleRate);
    }
    if sink.frames() == 0 && !windowed {
        return Err(AudioDecodeError::EmptyAudio);
    }

    match sink {
        DecodeSink::Memory { left, right } => {
            let peaks = compute_waveform_peaks(&left, &right);
            Ok(Arc::new(DecodedAudio::from_channels(
                sample_rate,
                left,
                right,
                peaks,
            )))
        }
        DecodeSink::Mapped {
            left_writer,
            right_writer,
            frames,
        } => {
            let written = |writer: std::io::BufWriter<std::fs::File>| {
                writer
                    .into_inner()
                    .map_err(|err| AudioDecodeError::Io(err.into_error()))
            };
            let channels = Arc::new(MappedFileChannels::open(
                written(left_writer)?,
                written(right_writer)?,
                frames,
            )?);
            let peaks = compute_waveform_peaks(channels.left(), channels.right());
            residency::register(&channels);
            Ok(Arc::new(DecodedAudio::from_mapped(
                sample_rate,
                peaks,
                channels,
            )))
        }
    }
}

/// Which frames of a decoded block at `position` (with `len` frames) fall in
/// a window starting at `start`, keeping at most `room` more frames.
fn window_slice(start: u64, position: u64, len: u64, room: usize) -> std::ops::Range<usize> {
    let skip = start.saturating_sub(position).min(len);
    let take = (len - skip).min(room as u64);
    let skip = skip as usize;
    skip..skip + take as usize
}

#[inline]
fn sanitize_sample(sample: f32) -> f32 {
    if sample.is_finite() {
        sample.clamp(-16.0, 16.0)
    } else {
        0.0
    }
}

/// Min/max peak bins over both channels (`WAVEFORM_FRAMES_PER_PEAK` frames each),
/// so out-of-phase stereo material still shows its real level.
pub fn compute_waveform_peaks(left: &[f32], right: &[f32]) -> Vec<(f32, f32)> {
    let total_frames = left.len().min(right.len());
    if total_frames == 0 {
        return Vec::new();
    }

    let target_bins = (total_frames / WAVEFORM_FRAMES_PER_PEAK)
        .clamp(MIN_WAVEFORM_PEAKS, MAX_WAVEFORM_PEAKS)
        .min(total_frames);
    let mut peaks = Vec::with_capacity(target_bins);

    for bin in 0..target_bins {
        let start = (bin * total_frames) / target_bins;
        let end = (((bin + 1) * total_frames) / target_bins)
            .max(start + 1)
            .min(total_frames);
        let mut lo = f32::INFINITY;
        let mut hi = f32::NEG_INFINITY;
        for (&l, &r) in left[start..end].iter().zip(&right[start..end]) {
            lo = lo.min(l.min(r));
            hi = hi.max(l.max(r));
        }
        peaks.push((lo, hi));
    }
    peaks
}

#[derive(Debug)]
struct CachedTempoAudio {
    request: crate::TempoClipRender,
    result: Result<Arc<DecodedAudio>, String>,
    /// LRU stamp from [`AudioBufferCache::clock`].
    last_used: AtomicU64,
}

/// A decoded source file plus its LRU stamp.
#[derive(Debug)]
struct CachedAudio {
    buffer: Arc<DecodedAudio>,
    /// LRU stamp from [`AudioBufferCache::clock`].
    last_used: AtomicU64,
}

/// Default global byte budget for [`AudioBufferCache`] (512 MiB).
pub const DEFAULT_CACHE_MAX_BYTES: usize = 512 * 1024 * 1024;

/// One eviction candidate: a decoded source or a tempo render.
#[derive(Clone, Copy)]
enum CacheSlot<'a> {
    Entry(&'a Path),
    Tempo((u64, u64)),
}

fn tempo_bytes(entry: &CachedTempoAudio) -> usize {
    entry
        .result
        .as_ref()
        .map_or(0, |buffer| buffer.approx_bytes())
}

/// Canonical cache iteration for each cycle's stretch: cycles whose
/// `(source_start, spans)` are identical share the first such cycle's
/// `iter_index`. Used identically by `pending_tempo_renders` (which jobs
/// to queue) and `build_schedule_for` (which cache entry to read), so a
/// queued job's cache key always matches the key later cycles look up —
/// even when cycle 0 is unstretched and the first stretch is cycle 1.
fn canonical_tempo_iters(requests: &[Option<crate::TempoClipRender>]) -> Vec<u64> {
    canonical_iters_by_key(requests.iter().map(|request| {
        request.as_ref().map(|request| {
            (
                request.source_start(),
                request.spans.as_slice(),
                request.stretch_mode,
                request.pitch_semitones.to_bits(),
            )
        })
    }))
}

/// For each iteration, the index of the first iteration with an equal key
/// (itself when it is the first, or when it has no key). One hash lookup
/// per iteration: a looped clip under a changing tempo can have thousands
/// of distinct cycles, and the former scan over every earlier cycle made
/// each schedule rebuild quadratic in the loop count.
fn canonical_iters_by_key<K: std::hash::Hash + Eq>(
    keys: impl Iterator<Item = Option<K>>,
) -> Vec<u64> {
    let mut first_seen: HashMap<K, u64> = HashMap::new();
    keys.enumerate()
        .map(|(iter, key)| match key {
            None => iter as u64,
            Some(key) => *first_seen.entry(key).or_insert(iter as u64),
        })
        .collect()
}

/// A clip's source file that could not be loaded.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MissingMedia {
    /// The clip's file path exactly as the project stores it (for relinking).
    pub path: String,
    /// Why it could not be loaded.
    pub reason: String,
    /// Only clips actually omitted from the selected render/schedule.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clips: Vec<MissingClip>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MissingClip {
    pub track_id: u64,
    pub clip_id: u64,
    pub name: String,
}

impl MissingMedia {
    fn record(
        warnings: &mut Vec<Self>,
        track: &daw_core::Track,
        clip: &daw_core::AudioClip,
        reason: String,
        identify_clips: bool,
    ) {
        let reference = identify_clips.then(|| MissingClip {
            track_id: track.id,
            clip_id: clip.id,
            name: clip.name.clone(),
        });
        if let Some(warning) = warnings.iter_mut().find(|w| w.path == clip.file_path) {
            warning.clips.extend(reference);
        } else {
            warnings.push(Self {
                path: clip.file_path.clone(),
                reason,
                clips: reference.into_iter().collect(),
            });
        }
    }
}

impl std::fmt::Display for MissingMedia {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.path, self.reason)?;
        for clip in &self.clips {
            write!(
                f,
                " [track {}, clip {}: {}]",
                clip.track_id, clip.clip_id, clip.name
            )?;
        }
        Ok(())
    }
}

/// UI/export cache mapping file paths on disk to shared immutable [`DecodedAudio`] buffers,
/// and caching failed paths so `build_schedule` never probes missing files repeatedly at 60 fps.
///
/// Resident PCM (decoded sources plus tempo renders) is kept under a global
/// byte budget by least-recently-used eviction. Eviction never drops a
/// buffer someone else still holds (`Arc::strong_count > 1`, e.g. an active
/// schedule), nor media/tempo renders of the project last passed to
/// [`Self::retain_project_media`]: evicting those would only make the UI
/// decode them again in a loop.
#[derive(Debug)]
pub struct AudioBufferCache {
    entries: HashMap<PathBuf, CachedAudio>,
    failed: HashMap<PathBuf, String>,
    tempo_audio: HashMap<(u64, u64), CachedTempoAudio>,
    max_bytes: usize,
    clock: AtomicU64,
    /// Media paths of the project last passed to `retain_project_media`.
    project_paths: HashSet<PathBuf>,
    /// Tempo-following clip ids of that project.
    project_tempo_clips: HashSet<u64>,
}

impl Default for AudioBufferCache {
    fn default() -> Self {
        Self::with_max_bytes(DEFAULT_CACHE_MAX_BYTES)
    }
}

impl AudioBufferCache {
    /// An empty cache with a resident-byte budget of `max_bytes`.
    #[must_use]
    pub fn with_max_bytes(max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            failed: HashMap::new(),
            tempo_audio: HashMap::new(),
            max_bytes,
            clock: AtomicU64::new(0),
            project_paths: HashSet::new(),
            project_tempo_clips: HashSet::new(),
        }
    }

    /// The resident-byte budget.
    #[must_use]
    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    /// Changes the budget and immediately evicts down to it.
    pub fn set_max_bytes(&mut self, max_bytes: usize) {
        self.max_bytes = max_bytes;
        self.evict_to_budget();
    }

    /// Bytes held by decoded sources plus successful tempo renders.
    #[must_use]
    pub fn resident_bytes(&self) -> usize {
        let entries: usize = self
            .entries
            .values()
            .map(|entry| entry.buffer.approx_bytes())
            .sum();
        let tempo: usize = self.tempo_audio.values().map(tempo_bytes).sum();
        entries + tempo
    }

    /// Marks an item as just used (relaxed atomics keep `&self` readers cheap).
    fn touch(&self, stamp: &AtomicU64) {
        stamp.store(
            self.clock.fetch_add(1, Ordering::Relaxed) + 1,
            Ordering::Relaxed,
        );
    }

    fn stamp(&self) -> AtomicU64 {
        let stamp = AtomicU64::new(0);
        self.touch(&stamp);
        stamp
    }

    /// Evicts least-recently-used, unreferenced buffers until the cache fits
    /// its budget (or nothing evictable remains).
    pub fn evict_to_budget(&mut self) {
        self.evict_inner(None, None);
    }

    /// Like [`Self::evict_to_budget`], but never evicts a path in `keep_paths`.
    pub fn evict_to_budget_preserving(&mut self, keep_paths: &HashSet<PathBuf>) {
        self.evict_inner(Some(keep_paths), None);
    }

    /// LRU eviction loop. `just_added` is the slot whose insertion triggered
    /// it: never evicted here, so a single item larger than the budget stays
    /// usable instead of being dropped (and re-decoded) straight away.
    fn evict_inner(
        &mut self,
        keep_paths: Option<&HashSet<PathBuf>>,
        just_added: Option<CacheSlot<'_>>,
    ) {
        let mut resident = self.resident_bytes();
        while resident > self.max_bytes {
            let entry_candidates = self
                .entries
                .iter()
                .filter(|(path, entry)| {
                    // Memory-mapped entries stay evictable even when the
                    // project pins them: unmapping is cheap and re-mapping
                    // reuses the temp files, unlike a heap re-decode.
                    Arc::strong_count(&entry.buffer) == 1
                        && (!self.project_paths.contains(*path) || entry.buffer.is_mapped())
                        && keep_paths.is_none_or(|keep| !keep.contains(*path))
                        && !matches!(just_added, Some(CacheSlot::Entry(added)) if added == path.as_path())
                })
                .map(|(path, entry)| {
                    (
                        entry.last_used.load(Ordering::Relaxed),
                        CacheSlot::Entry(path.as_path()),
                    )
                });
            // Dropping a tempo render also drops its `request.source` clone,
            // which can make that source evictable on the next pass.
            let tempo_candidates = self
                .tempo_audio
                .iter()
                .filter(|(key, entry)| {
                    let unreferenced = match &entry.result {
                        Ok(buffer) => Arc::strong_count(buffer) == 1,
                        Err(_) => true,
                    };
                    unreferenced
                        && !self.project_tempo_clips.contains(&key.0)
                        && !matches!(just_added, Some(CacheSlot::Tempo(added)) if added == **key)
                })
                .map(|(key, entry)| {
                    (
                        entry.last_used.load(Ordering::Relaxed),
                        CacheSlot::Tempo(*key),
                    )
                });
            let Some((_, victim)) = entry_candidates
                .chain(tempo_candidates)
                .min_by_key(|(stamp, _)| *stamp)
            else {
                // Everything left is pinned or protected.
                break;
            };
            let freed = match victim {
                CacheSlot::Entry(path) => {
                    let path = path.to_path_buf();
                    self.entries
                        .remove(&path)
                        .map_or(0, |entry| entry.buffer.approx_bytes())
                }
                CacheSlot::Tempo(key) => self
                    .tempo_audio
                    .remove(&key)
                    .map_or(0, |entry| tempo_bytes(&entry)),
            };
            resident = resident.saturating_sub(freed);
        }
    }

    /// Returns the current render job if the cache has no matching result.
    pub fn pending_tempo_render(
        &self,
        clip: &daw_core::AudioClip,
        tempo: &daw_core::TempoMap,
    ) -> Option<crate::TempoClipRender> {
        self.pending_tempo_renders(clip, tempo).into_iter().next()
    }

    /// All render jobs (one per distinct loop-cycle stretch) the cache has
    /// no matching result for. Cycles sharing identical spans reuse the
    /// first cycle's render, so constant-tempo loops stay one job.
    pub fn pending_tempo_renders(
        &self,
        clip: &daw_core::AudioClip,
        tempo: &daw_core::TempoMap,
    ) -> Vec<crate::TempoClipRender> {
        let Some(source) = self.entries.get(Path::new(&clip.file_path)) else {
            return Vec::new();
        };
        self.touch(&source.last_used);
        let source = &source.buffer;
        // An unlooped clip may still carry a stale loop cycle from when it
        // was looped; its one scheduled window is the full length.
        let cycle = if clip.looped {
            clip.loop_cycle_ticks().max(1)
        } else {
            clip.length_ticks.max(1)
        };
        let iterations = if clip.looped {
            clip.length_ticks
                .div_ceil(cycle)
                .clamp(1, daw_core::MAX_LOOP_ITERATIONS_PER_CLIP)
        } else {
            1
        };
        let mut requests: Vec<Option<crate::TempoClipRender>> = Vec::new();
        for iter in 0..iterations {
            let iter_start = clip.start_tick.saturating_add(iter.saturating_mul(cycle));
            let iter_end = iter_start.saturating_add(cycle).min(clip.end_tick());
            if iter_end <= iter_start {
                break;
            }
            requests.push(crate::TempoClipRender::for_cycle(
                clip, tempo, source, iter_start, iter_end,
            ));
        }
        let canonical = canonical_tempo_iters(&requests);
        let mut pending = Vec::new();
        for (iter, request) in requests.into_iter().enumerate() {
            let Some(request) = request else { continue };
            // Only the canonical (first) cycle of each distinct stretch
            // needs a render; later identical cycles reuse its cache entry.
            if request.iter_index != canonical[iter] {
                continue;
            }
            if self.cached_tempo_audio(&request).is_none() {
                pending.push(request);
            }
        }
        pending
    }

    fn cached_tempo_audio(
        &self,
        request: &crate::TempoClipRender,
    ) -> Option<&Result<Arc<DecodedAudio>, String>> {
        let entry = self
            .tempo_audio
            .get(&(request.clip_id, request.iter_index))
            .filter(|entry| entry.request.matches(request))?;
        self.touch(&entry.last_used);
        Some(&entry.result)
    }

    /// Any cached result for a clip (the stale-stretch fallback while a
    /// new render is in flight), preferring the requested iteration.
    /// The cross-iteration fallback must come from the *same* decoded
    /// source buffer as the request: if the clip's media was replaced
    /// or re-decoded since iteration 0 rendered, its stretch is stale
    /// audio from the old take and must not be played.
    fn any_cached_tempo_audio(
        &self,
        request: &crate::TempoClipRender,
    ) -> Option<&Result<Arc<DecodedAudio>, String>> {
        self.cached_tempo_audio(request).or_else(|| {
            let entry = self
                .tempo_audio
                .get(&(request.clip_id, 0))
                .filter(|entry| entry.request.shares_source_with(request))?;
            self.touch(&entry.last_used);
            Some(&entry.result)
        })
    }

    pub fn cache_tempo_audio(
        &mut self,
        request: crate::TempoClipRender,
        result: Result<Arc<DecodedAudio>, String>,
    ) {
        let key = (request.clip_id, request.iter_index);
        let last_used = self.stamp();
        self.tempo_audio.insert(
            key,
            CachedTempoAudio {
                request,
                result,
                last_used,
            },
        );
        self.evict_inner(None, Some(CacheSlot::Tempo(key)));
    }

    /// Returns a cached buffer if already loaded (never performs disk I/O).
    #[must_use]
    pub fn get_cached(&self, path: &Path) -> Option<&Arc<DecodedAudio>> {
        let entry = self.entries.get(path)?;
        self.touch(&entry.last_used);
        Some(&entry.buffer)
    }

    /// Returns the cached failure reason for `path` if a prior load failed.
    #[must_use]
    pub fn cached_failure(&self, path: &Path) -> Option<&str> {
        self.failed.get(path).map(String::as_str)
    }

    /// Forget a file whose *contents* changed at the same path. Replacing the
    /// source Arc also makes all tempo-render requests for it obsolete.
    pub fn invalidate_source(&mut self, path: &Path) {
        self.entries.remove(path);
        self.failed.remove(path);
    }

    /// Inserts an already-decoded buffer under `path`, clearing any prior cached failure.
    pub fn insert(&mut self, path: impl Into<PathBuf>, buffer: Arc<DecodedAudio>) {
        let path = path.into();
        self.failed.remove(&path);
        let last_used = self.stamp();
        self.entries
            .insert(path.clone(), CachedAudio { buffer, last_used });
        self.evict_inner(None, Some(CacheSlot::Entry(&path)));
    }

    pub fn record_failure(&mut self, path: PathBuf, error: String) {
        self.failed.insert(path, error);
    }

    /// Returns a cached [`DecodedAudio`] handle or decodes the file from `path`.
    ///
    /// Records decode/I/O errors in `failed` and clears `failed` on success.
    pub fn load_or_get(&mut self, path: &Path) -> Result<Arc<DecodedAudio>, AudioDecodeError> {
        if let Some(existing) = self.entries.get(path) {
            self.touch(&existing.last_used);
            return Ok(Arc::clone(&existing.buffer));
        }
        match decode_audio_file(path) {
            Ok(decoded) => {
                self.failed.remove(path);
                let last_used = self.stamp();
                self.entries.insert(
                    path.to_path_buf(),
                    CachedAudio {
                        buffer: Arc::clone(&decoded),
                        last_used,
                    },
                );
                self.evict_inner(None, Some(CacheSlot::Entry(path)));
                Ok(decoded)
            }
            Err(err) => {
                self.failed.insert(path.to_path_buf(), err.to_string());
                Err(err)
            }
        }
    }

    /// Clears any cached failure for `path` and retries loading from disk.
    pub fn retry_path(&mut self, path: &Path) -> Result<Arc<DecodedAudio>, AudioDecodeError> {
        self.entries.remove(path);
        self.failed.remove(path);
        self.load_or_get(path)
    }

    /// Retains only media referenced by the current project.
    pub fn retain_project_media(&mut self, project: &Project) {
        self.retain_project_media_in(project, None);
    }

    /// [`Self::retain_project_media`] with the project directory, so a
    /// project-relative sample reference (`"Media/kick.wav"`) keeps the
    /// absolute cache entry the loader actually decoded.
    pub fn retain_project_media_in(&mut self, project: &Project, base: Option<&Path>) {
        // Sampler/drum rack sample files stay cached too: the mount
        // expands them and the device chain draws their waveforms.
        let sample_paths = crate::sample_refs::project_sample_paths(project);
        let mut paths: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
        for path in project
            .tracks
            .iter()
            .flat_map(|t| t.all_media_paths())
            .chain(sample_paths.iter().map(String::as_str))
        {
            let path = Path::new(path);
            paths.insert(path.to_path_buf());
            if path.is_relative()
                && let Some(base) = base
            {
                paths.insert(base.join(path));
            }
        }
        self.entries
            .retain(|path, _| paths.contains(path.as_path()));
        self.failed.retain(|path, _| paths.contains(path.as_path()));
        let follows = project
            .tracks
            .iter()
            .flat_map(|t| t.media_clips())
            // Warped clips render through the tempo cache too: evicting
            // their entries here loops sync -> re-stretch -> silence.
            .filter(|clip| {
                clip.follow_tempo || !clip.warp_markers.is_empty() || clip.has_pitch_shift()
            })
            .map(|clip| clip.id)
            .collect::<std::collections::HashSet<_>>();
        self.tempo_audio.retain(|(id, _), _| follows.contains(id));
        // Everything this project references is protected from budget
        // eviction: the UI would immediately re-decode/re-render it.
        self.project_paths = paths;
        self.project_tempo_clips = follows;
    }

    /// Number of project paths with a known decode or load failure.
    pub fn project_failure_count(&self) -> usize {
        self.failed
            .keys()
            .filter(|path| self.project_paths.contains(*path))
            .count()
    }

    /// Clears all cached missing/failed path entries (e.g., when opening a project).
    pub fn clear_failures(&mut self) {
        self.failed.clear();
    }

    /// Resolves every track `AudioClip` in `project` into an [`AudioClipSchedule`] snapshot,
    /// returning `(schedule, warnings)` for any missing or unreadable files.
    ///
    /// Paths that already failed previously are served from `failed` without re-opening disk files.
    pub fn build_schedule(&mut self, project: &Project) -> (AudioClipSchedule, Vec<MissingMedia>) {
        self.build_schedule_for(project, |_, _| true, true, false)
    }

    pub fn build_export_schedule(
        &mut self,
        project: &Project,
        start_tick: u64,
        end_tick: u64,
    ) -> (AudioClipSchedule, Vec<MissingMedia>) {
        let master_ids = crate::export::master_render_dependency_ids(project);
        self.build_schedule_for(
            project,
            |track, clip| {
                master_ids.contains(&track.id)
                    && clip.gain > 0.0
                    && clip.start_tick < end_tick
                    && clip.start_tick.saturating_add(clip.length_ticks) > start_tick
            },
            true,
            true,
        )
    }

    /// Stem renders: resolve only the audible closure's clips, so an
    /// unselected track's missing media cannot fail the range.
    pub(crate) fn build_export_schedule_for_tracks(
        &mut self,
        project: &Project,
        start_tick: u64,
        end_tick: u64,
        tracks: &[u64],
    ) -> (AudioClipSchedule, Vec<MissingMedia>) {
        self.build_schedule_for(
            project,
            |track, clip| {
                tracks.contains(&track.id)
                    && clip.gain > 0.0
                    && clip.start_tick < end_tick
                    && clip.start_tick.saturating_add(clip.length_ticks) > start_tick
            },
            true,
            true,
        )
    }

    /// Builds a schedule using only media already resolved by the loader.
    pub fn build_cached_schedule(
        &mut self,
        project: &Project,
    ) -> (AudioClipSchedule, Vec<MissingMedia>) {
        self.build_schedule_for(project, |_, _| true, false, false)
    }

    fn build_schedule_for(
        &mut self,
        project: &Project,
        include: impl Fn(&daw_core::Track, &daw_core::AudioClip) -> bool,
        decode: bool,
        identify_clips: bool,
    ) -> (AudioClipSchedule, Vec<MissingMedia>) {
        let mut clips = Vec::new();
        let mut warnings = Vec::new();
        let tempo = project.tempo_map();

        for track in project.tracks.iter().take(MAX_TRACKS) {
            if clips.len() >= daw_core::MAX_SCHEDULED_AUDIO_CLIPS {
                break;
            }
            for clip in track.playback_audio_clips() {
                if clip.muted || !include(track, clip) {
                    continue;
                }
                // Do not build a per-clip request list larger than the
                // remaining global schedule budget: an oversized (recovered)
                // project must fail soft, never allocate an unbounded Vec.
                let remaining = daw_core::MAX_SCHEDULED_AUDIO_CLIPS.saturating_sub(clips.len());
                if remaining == 0 {
                    break;
                }
                let path = Path::new(&clip.file_path);
                let source = if let Some(source) = self.entries.get(path) {
                    self.touch(&source.last_used);
                    Ok(Arc::clone(&source.buffer))
                } else if let Some(error) = self.failed.get(path) {
                    Err(error.clone())
                } else if decode {
                    self.load_or_get(path).map_err(|error| error.to_string())
                } else {
                    continue;
                };
                match source {
                    Ok(source) => {
                        // Looped clips expand into one scheduled entry per
                        // cycle; each cycle renders against its own tempo
                        // window (a tempo point in a later cycle changes
                        // that cycle's length). Cycles whose stretch spans
                        // match the first cycle reuse its cached render.
                        // User fades are clip-wide envelopes and may span iterations.
                        // An unlooped clip may still carry a stale loop
                        // cycle from when it was looped; its one scheduled
                        // window is the full length, not that cycle.
                        let cycle = if clip.looped {
                            clip.loop_cycle_ticks().max(1)
                        } else {
                            clip.length_ticks.max(1)
                        };
                        let iterations = if clip.looped {
                            clip.length_ticks
                                .div_ceil(cycle)
                                .clamp(1, daw_core::MAX_LOOP_ITERATIONS_PER_CLIP)
                                .min(remaining as u64)
                        } else {
                            1
                        };
                        let mut requests: Vec<Option<crate::TempoClipRender>> = Vec::new();
                        for iter in 0..iterations {
                            let iter_start =
                                clip.start_tick.saturating_add(iter.saturating_mul(cycle));
                            let iter_end = iter_start.saturating_add(cycle).min(clip.end_tick());
                            if iter_end <= iter_start {
                                break;
                            }
                            requests.push(crate::TempoClipRender::for_cycle(
                                clip, &tempo, &source, iter_start, iter_end,
                            ));
                        }
                        let canonical_iters = canonical_tempo_iters(&requests);
                        let mut first_error: Option<String> = None;
                        for (iter, request) in requests.into_iter().enumerate() {
                            if clips.len() >= daw_core::MAX_SCHEDULED_AUDIO_CLIPS {
                                break;
                            }
                            let start_tick = clip
                                .start_tick
                                .saturating_add((iter as u64).saturating_mul(cycle));
                            let end_tick = start_tick.saturating_add(cycle).min(clip.end_tick());
                            if end_tick <= start_tick {
                                break;
                            }
                            let (buffer, offset_secs, playback_rate) = match request {
                                None => {
                                    let offset = if clip.looped {
                                        let phase = start_tick - clip.start_tick;
                                        let in_cycle = phase % cycle;
                                        clip.source_secs_at_cycle_offset(in_cycle, &tempo)
                                    } else {
                                        clip.offset_secs
                                    };
                                    let rate = crate::tempo_clip::direct_rate(
                                        clip, &tempo, start_tick, end_tick, cycle,
                                    );
                                    (Arc::clone(&source), offset, rate)
                                }
                                Some(request) => {
                                    let effective_iter = canonical_iters[iter];
                                    let mut cache_request = request.clone();
                                    cache_request.iter_index = effective_iter;
                                    let rendered = if let Some(cached) =
                                        self.cached_tempo_audio(&cache_request)
                                    {
                                        cached.clone()
                                    } else if decode {
                                        let result =
                                            request.render().map_err(|error| error.to_string());
                                        self.cache_tempo_audio(cache_request, result.clone());
                                        result
                                    } else if let Some(Ok(stale)) =
                                        self.any_cached_tempo_audio(&cache_request).cloned()
                                    {
                                        // The stretch for the new tempo is still rendering
                                        // (e.g. while the tempo is dragged): keep playing
                                        // the previous stretch rather than dropping the
                                        // clip to silence.
                                        Ok(Arc::clone(&stale))
                                    } else {
                                        continue;
                                    };
                                    match rendered {
                                        Ok(buffer) => (buffer, 0.0, 1.0),
                                        Err(error) => {
                                            first_error.get_or_insert(error);
                                            continue;
                                        }
                                    }
                                }
                            };
                            let in_off = clip
                                .fade_in_offset_ticks
                                .saturating_add(start_tick.saturating_sub(clip.start_tick));
                            let out_off = clip
                                .fade_out_offset_ticks
                                .saturating_add(clip.end_tick().saturating_sub(end_tick));
                            clips.push(ScheduledAudioClip {
                                joins_previous: false,
                                joins_next: false,
                                track_id: track.id,
                                clip_id: clip.id,
                                start_tick,
                                end_tick,
                                offset_secs,
                                gain: clip.gain,
                                fade_in_offset_ticks: in_off,
                                fade_out_offset_ticks: out_off,
                                fade_in_ticks: if in_off < clip.fade_in_ticks {
                                    if clip.fade_in_offset_ticks > 0 || clip.fade_in_sliced {
                                        clip.fade_in_ticks
                                    } else {
                                        clip.fade_in_ticks.min(clip.length_ticks)
                                    }
                                } else {
                                    0
                                },
                                fade_out_ticks: if out_off < clip.fade_out_ticks {
                                    if clip.fade_out_offset_ticks > 0 || clip.fade_out_sliced {
                                        clip.fade_out_ticks
                                    } else {
                                        clip.fade_out_ticks.min(clip.length_ticks)
                                    }
                                } else {
                                    0
                                },
                                fade_in_curve: clip.fade_in_curve,
                                fade_out_curve: clip.fade_out_curve,
                                playback_rate,
                                buffer,
                            });
                        }
                        // Surface a failed cycle even when other cycles
                        // scheduled fine: silently dropping one loop
                        // repetition would corrupt the arrangement with
                        // no trace in the warnings.
                        if let Some(error) = first_error {
                            MissingMedia::record(&mut warnings, track, clip, error, identify_clips);
                        }
                    }
                    Err(error) => MissingMedia::record(
                        &mut warnings,
                        track,
                        clip,
                        error.to_string(),
                        identify_clips,
                    ),
                }
            }
        }

        // Automatic equal-power crossfades: overlapping neighbors on a track
        // fade across their whole overlap (computed here, off the audio
        // thread, so playback itself does no extra work). A longer explicit
        // fade keeps its own curve; an auto-extended fade uses EqualPower.
        clips.sort_by_key(|clip| (clip.track_id, clip.start_tick, clip.clip_id));
        // Back-to-back cycles of one looped clip play as one continuous
        // region: their shared edge gets no de-click dip to silence.
        for index in 1..clips.len() {
            let (before, after) = clips.split_at_mut(index);
            let (a, b) = (&mut before[index - 1], &mut after[0]);
            if a.track_id == b.track_id && a.clip_id == b.clip_id && a.end_tick == b.start_tick {
                a.joins_next = true;
                b.joins_previous = true;
            }
        }
        for track in clips.chunk_by_mut(|a, b| a.track_id == b.track_id) {
            let pairs: Vec<_> =
                daw_core::audio_crossfade_pairs(track.iter().map(|c| (c.start_tick, c.end_tick)))
                    .collect();
            for (i, j) in pairs {
                let (before, rest) = track.split_at_mut(j);
                let (a, b) = (&mut before[i], &mut rest[0]);
                let overlap = a.end_tick - b.start_tick;
                if overlap > a.fade_out_ticks {
                    a.fade_out_offset_ticks = 0;
                    a.fade_out_ticks = overlap;
                    a.fade_out_curve = daw_core::FadeCurve::EqualPower;
                }
                if overlap > b.fade_in_ticks {
                    b.fade_in_offset_ticks = 0;
                    b.fade_in_ticks = overlap;
                    b.fade_in_curve = daw_core::FadeCurve::EqualPower;
                }
            }
        }

        (AudioClipSchedule { clips }, warnings)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_window_decode_returns_exactly_the_frames_asked_for() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ramp.wav");
        let mut w = hound::WavWriter::create(
            &path,
            hound::WavSpec {
                channels: 2,
                sample_rate: 44100,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        for i in 0..20_000_i32 {
            let v = (i % 30_000) as i16;
            w.write_sample(v).unwrap();
            w.write_sample(-v).unwrap();
        }
        w.finalize().unwrap();
        let full = decode_audio_file(&path).unwrap();
        assert_eq!(audio_file_sample_rate(&path).unwrap(), 44100);
        for (start, frames) in [
            (0_u64, 10_usize),
            (12_345, 4_000),
            (19_990, 50),
            (25_000, 10),
        ] {
            let part = decode_audio_file_window(&path, start, frames).unwrap();
            let from = (start as usize).min(full.frame_count());
            let to = (from + frames).min(full.frame_count());
            assert_eq!(part.frame_count(), to - from, "{start}+{frames}");
            assert_eq!(part.left_slice(), &full.left_slice()[from..to]);
            assert_eq!(part.right_slice(), &full.right_slice()[from..to]);
            assert_eq!(part.sample_rate, 44100);
        }
    }

    use core::f32::consts::TAU;

    use super::*;

    #[test]
    fn missing_packet_concealment_preserves_the_position_of_following_audio() {
        let mut sink = DecodeSink::Memory {
            left: vec![0.5],
            right: vec![-0.5],
        };
        let mut concealed = 0;
        sink.push_gap(5_001, &mut concealed, Some(5_003)).unwrap();
        sink.push_batch(&[0.25], &[-0.25]).unwrap();
        assert_eq!(concealed, 5_001);
        assert_eq!(sink.frames(), 5_003);
        let DecodeSink::Memory { left, right } = sink else {
            unreachable!()
        };
        assert!(
            left[1..5_002]
                .iter()
                .chain(&right[1..5_002])
                .all(|&v| v == 0.)
        );
        assert_eq!((left[5_002], right[5_002]), (0.25, -0.25));
    }

    #[test]
    fn missing_packet_concealment_keeps_mapped_audio_in_sync() {
        use std::io::{Read as _, Seek as _};
        let (left, right) = mapped_temp_files().unwrap();
        let mut sink = DecodeSink::Mapped {
            left_writer: std::io::BufWriter::new(left),
            right_writer: std::io::BufWriter::new(right),
            frames: 0,
        };
        let mut concealed = 0;
        sink.push_batch(&[0.25], &[-0.25]).unwrap();
        sink.push_gap(4_099, &mut concealed, Some(4_101)).unwrap();
        sink.push_batch(&[0.5], &[-0.5]).unwrap();
        assert_eq!((sink.frames(), concealed), (4_101, 4_099));
        let DecodeSink::Mapped {
            left_writer,
            right_writer,
            ..
        } = sink
        else {
            unreachable!()
        };
        for (writer, sign) in [(left_writer, 1.0_f32), (right_writer, -1.0_f32)] {
            let mut file = writer.into_inner().unwrap();
            file.rewind().unwrap();
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes).unwrap();
            assert_eq!(bytes.len(), 4_101 * 4);
            assert_eq!(&bytes[..4], &(0.25 * sign).to_le_bytes());
            assert!(bytes[4..4_100 * 4].iter().all(|&b| b == 0));
            assert_eq!(&bytes[4_100 * 4..], &(0.5 * sign).to_le_bytes());
        }
    }

    #[test]
    fn missing_packet_budget_cannot_partially_extend_a_recording() {
        let mut sink = DecodeSink::Memory {
            left: vec![0.5],
            right: vec![-0.5],
        };
        let mut concealed = MEMORY_DECODE_MAX_FRAMES - 1;
        assert!(sink.push_gap(2, &mut concealed, None).is_err());
        assert_eq!(sink.frames(), 1);
        assert_eq!(concealed, MEMORY_DECODE_MAX_FRAMES - 1);
    }

    fn make_test_wav_bytes(sr: u32, frames: usize) -> Vec<u8> {
        let mut wav_bytes = Vec::new();
        let cursor = Cursor::new(&mut wav_bytes);
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: sr,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::new(cursor, spec).unwrap();
        for i in 0..frames {
            let phase = (i as f32) * 440.0 / (sr as f32);
            let s = (phase * TAU).sin() * 0.5;
            let sample = (s * f32::from(i16::MAX)).round() as i16;
            writer.write_sample(sample).unwrap();
            writer.write_sample(-sample).unwrap();
        }
        writer.finalize().unwrap();
        wav_bytes
    }

    #[test]
    fn tempo_following_clip_keeps_playing_while_its_new_stretch_renders() {
        let path =
            std::env::temp_dir().join(format!("overdaw_follow_tempo_{}.wav", std::process::id()));
        std::fs::write(&path, make_test_wav_bytes(8_000, 8_000)).unwrap();
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let clip = project
            .add_audio_clip(track, "clip", path.to_string_lossy(), 0, 1_920)
            .unwrap();
        let tempo = project.tempo_map();
        project
            .audio_clip_mut(track, clip)
            .unwrap()
            .set_follow_tempo(true, &tempo);
        project.transport.bpm += 10.0;
        let mut cache = AudioBufferCache::default();
        let (first, _) = cache.build_schedule(&project);
        project.transport.bpm += 20.0;
        let (during_drag, _) = cache.build_cached_schedule(&project);
        let _ = std::fs::remove_file(&path);
        assert_eq!(first.clips.len(), 1);
        assert_eq!(
            during_drag.clips.len(),
            1,
            "not silenced while re-stretching"
        );
    }

    #[test]
    fn partial_loop_cycle_stretch_failure_surfaces_a_warning() {
        // Cycle 1 renders fine, cycle 2's stretch fails (seeded cache
        // error): the schedule must keep cycle 1 *and* warn, instead of
        // silently dropping the failed repetition.
        let path =
            std::env::temp_dir().join(format!("overdaw_partial_cycle_{}.wav", std::process::id()));
        std::fs::write(&path, make_test_wav_bytes(8_000, 8_000)).unwrap();
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let clip = project
            .add_audio_clip(track, "clip", path.to_string_lossy(), 0, 3_840)
            .unwrap();
        {
            let tempo = project.tempo_map();
            let ac = project.audio_clip_mut(track, clip).unwrap();
            ac.set_follow_tempo(true, &tempo);
            ac.looped = true;
            ac.loop_length_ticks = Some(1_920);
        }
        // A tempo change at the second cycle gives it its own render job.
        project.tempo_points = vec![daw_core::TempoPoint {
            tick: 1_920,
            bpm: 150.0,
        }];
        let mut cache = AudioBufferCache::default();
        let source = cache.load_or_get(&path).unwrap();
        let tempo = project.tempo_map();
        let clip_ref = project.audio_clip(track, clip).unwrap().clone();
        let request2 = crate::TempoClipRender::for_cycle(&clip_ref, &tempo, &source, 1_920, 3_840)
            .expect("second cycle needs its own stretch render");
        assert_eq!(request2.iter_index, 1);
        cache.cache_tempo_audio(request2, Err("simulated stretch failure".to_owned()));

        let (schedule, warnings) = cache.build_schedule(&project);
        let _ = std::fs::remove_file(&path);
        assert_eq!(
            schedule.clips.len(),
            1,
            "the healthy cycle still schedules: {:?}",
            schedule.clips
        );
        assert!(
            warnings.iter().any(|w| w.path == path.to_string_lossy()
                && w.reason.contains("simulated stretch failure")),
            "partial failure must surface as a warning: {warnings:?}"
        );
    }

    #[test]
    fn stale_stretch_from_a_replaced_source_is_not_played() {
        // The (clip_id, 0) fallback must verify the cached stretch came
        // from the clip's *current* decoded source: after the media is
        // replaced/re-decoded (a new buffer Arc at the same path), the
        // old stretch is stale take audio and must not be scheduled.
        let path =
            std::env::temp_dir().join(format!("overdaw_stale_src_{}.wav", std::process::id()));
        std::fs::write(&path, make_test_wav_bytes(8_000, 8_000)).unwrap();
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let clip = project
            .add_audio_clip(track, "clip", path.to_string_lossy(), 0, 1_920)
            .unwrap();
        let tempo = project.tempo_map();
        project
            .audio_clip_mut(track, clip)
            .unwrap()
            .set_follow_tempo(true, &tempo);
        project.transport.bpm += 10.0;
        let mut cache = AudioBufferCache::default();
        let (first, _) = cache.build_schedule(&project);
        assert_eq!(first.clips.len(), 1, "initial stretch renders");
        // Replace the cached source with a fresh decode (new Arc, same
        // content — as after media replacement) and change tempo so the
        // request no longer matches the cached iteration-0 entry.
        let redecode = decode_audio_file(&path).unwrap();
        cache.insert(&path, redecode);
        project.transport.bpm += 20.0;
        let (during, _) = cache.build_cached_schedule(&project);
        let _ = std::fs::remove_file(&path);
        assert_eq!(
            during.clips.len(),
            0,
            "stale stretch from the previous source must not be scheduled"
        );
    }

    #[test]
    fn warped_clip_without_follow_tempo_keeps_its_tempo_cache_entry() {
        // Regression test (audit #2 / test #2): warped clips render through
        // the tempo cache even with follow_tempo off, so retain must not
        // evict them (that looped re-stretch -> silence on every sync).
        let path = std::env::temp_dir().join(format!("overdaw_warped_{}.wav", std::process::id()));
        std::fs::write(&path, make_test_wav_bytes(8_000, 8_000)).unwrap();
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let clip = project
            .add_audio_clip(track, "clip", path.to_string_lossy(), 0, 1_920)
            .unwrap();
        let ac = project.audio_clip_mut(track, clip).unwrap();
        assert!(!ac.follow_tempo);
        ac.warp_markers = vec![
            daw_core::WarpMarker {
                source_secs: 0.0,
                offset_ticks: 0,
            },
            daw_core::WarpMarker {
                source_secs: 0.5,
                offset_ticks: 960,
            },
        ];
        let mut cache = AudioBufferCache::default();
        let (first, _) = cache.build_schedule(&project);
        assert_eq!(first.clips.len(), 1, "warped clip should render initially");
        cache.retain_project_media(&project);
        let (cached, _) = cache.build_cached_schedule(&project);
        let _ = std::fs::remove_file(&path);
        assert_eq!(
            cached.clips.len(),
            1,
            "warped clip evicted from tempo cache"
        );
    }

    #[test]
    fn overlapping_audio_clips_receive_matching_crossfade_spans() {
        let path =
            std::env::temp_dir().join(format!("overdaw_auto_crossfade_{}.wav", std::process::id()));
        std::fs::write(&path, make_test_wav_bytes(8_000, 8_000)).unwrap();
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let a = project
            .add_audio_clip(track, "A", path.to_string_lossy(), 0, 1_920)
            .unwrap();
        let b = project
            .add_audio_clip(track, "B", path.to_string_lossy(), 1_440, 1_920)
            .unwrap();
        let c = project
            .add_audio_clip(track, "C", path.to_string_lossy(), 3_360, 960)
            .unwrap();
        // B asks for a Linear fade-in of 0: the auto crossfade overrides both.
        project.audio_clip_mut(track, b).unwrap().fade_in_curve = daw_core::FadeCurve::Linear;

        let (schedule, warnings) = AudioBufferCache::default().build_schedule(&project);
        assert!(warnings.is_empty(), "{warnings:?}");
        let by_id = |id: u64| {
            schedule
                .clips
                .iter()
                .find(|clip| clip.clip_id == id)
                .expect("clip scheduled")
        };
        // Overlap is [1440, 1920) = 480 ticks on both sides, equal power.
        assert_eq!(by_id(a).fade_out_ticks, 480);
        assert_eq!(by_id(a).fade_out_curve, daw_core::FadeCurve::EqualPower);
        assert_eq!(by_id(b).fade_in_ticks, 480);
        assert_eq!(by_id(b).fade_in_curve, daw_core::FadeCurve::EqualPower);
        // Contiguous (touching, not overlapping) clips get no auto fade.
        assert_eq!(by_id(c).fade_in_ticks, 0);
        assert_eq!(by_id(b).fade_out_ticks, 0);

        // A longer explicit fade keeps its length and curve.
        let clip_a = project.audio_clip_mut(track, a).unwrap();
        clip_a.fade_out_ticks = 960;
        clip_a.fade_out_curve = daw_core::FadeCurve::SmoothS;
        let (schedule, _) = AudioBufferCache::default().build_schedule(&project);
        let a_sched = schedule
            .clips
            .iter()
            .find(|clip| clip.clip_id == a)
            .unwrap();
        assert_eq!(a_sched.fade_out_ticks, 960);
        assert_eq!(a_sched.fade_out_curve, daw_core::FadeCurve::SmoothS);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn completed_accents_do_not_remove_a_later_crossfade() {
        let path = std::env::temp_dir().join(format!(
            "overdaw_accent_crossfade_{}.wav",
            std::process::id()
        ));
        std::fs::write(&path, make_test_wav_bytes(8_000, 8_000)).unwrap();
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let mut add = |name, start, len| {
            project
                .add_audio_clip(track, name, path.to_string_lossy(), start, len)
                .unwrap()
        };
        let first = add("Outgoing swell", 0, 9_600);
        let accent = add("Early accent", 1_920, 480);
        let accent2 = add("Another early accent", 3_840, 240);
        let last = add("Incoming swell", 7_680, 7_680);
        let mut cache = AudioBufferCache::default();
        let (full, warnings) = cache.build_schedule(&project);
        assert!(warnings.is_empty());
        let fades = |schedule: &AudioClipSchedule, id| {
            let c = schedule.clips.iter().find(|c| c.clip_id == id).unwrap();
            (c.fade_in_ticks, c.fade_out_ticks)
        };
        // Neither short accent reaches the seam [7680,9600). Whether the
        // scheduler includes them must not change the later audio.
        let (range, warnings) =
            cache.build_export_schedule_for_tracks(&project, 7_680, 9_600, &[track]);
        assert!(warnings.is_empty());
        assert_eq!(fades(&range, first), (0, 1_920));
        assert_eq!(fades(&range, last), (1_920, 0));
        assert_eq!(fades(&full, first), fades(&range, first));
        assert_eq!(fades(&full, last), fades(&range, last));
        assert_eq!(fades(&full, accent), (0, 0));
        assert_eq!(fades(&full, accent2), (0, 0));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn looped_audio_clip_expands_to_one_scheduled_entry_per_cycle() {
        let path = std::env::temp_dir().join(format!("overdaw_looped_{}.wav", std::process::id()));
        std::fs::write(&path, make_test_wav_bytes(8_000, 8_000)).unwrap();
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let clip = project
            .add_audio_clip(track, "Loop", path.to_string_lossy(), 0, 1_920)
            .unwrap();
        let ac = project.audio_clip_mut(track, clip).unwrap();
        ac.fade_in_ticks = 240;
        ac.fade_out_ticks = 240;
        assert!(project.set_audio_clip_looped(track, clip, true));
        project
            .audio_clip_mut(track, clip)
            .unwrap()
            .loop_length_ticks = Some(960);

        let (schedule, warnings) = AudioBufferCache::default().build_schedule(&project);
        let _ = std::fs::remove_file(&path);
        assert!(warnings.is_empty(), "{warnings:?}");
        let entries: Vec<_> = schedule
            .clips
            .iter()
            .filter(|c| c.clip_id == clip)
            .collect();
        assert_eq!(entries.len(), 2);
        assert_eq!((entries[0].start_tick, entries[0].end_tick), (0, 960));
        assert_eq!((entries[1].start_tick, entries[1].end_tick), (960, 1_920));
        // Edge fades only on the outer iterations.
        assert_eq!(
            (entries[0].fade_in_ticks, entries[0].fade_out_ticks),
            (240, 0)
        );
        assert_eq!(
            (entries[1].fade_in_ticks, entries[1].fade_out_ticks),
            (0, 240)
        );
        // The seam between cycles is continuous, not a pair of clip edges.
        assert_eq!(
            (entries[0].joins_previous, entries[0].joins_next),
            (false, true)
        );
        assert_eq!(
            (entries[1].joins_previous, entries[1].joins_next),
            (true, false)
        );
    }

    #[test]
    fn rendered_fades_continue_across_loop_seams_and_partial_final_cycle() {
        let rate = 8000;
        let mut p = Project::demo_4bar();
        p.transport.bpm = 120.0;
        let track = p.tracks[0].id;
        let id = p
            .add_audio_clip(track, "Loop", "constant.wav", 480, 4320)
            .unwrap();
        let clip = p.audio_clip_mut(track, id).unwrap();
        clip.looped = true;
        clip.loop_length_ticks = Some(960);
        clip.fade_in_ticks = 1920;
        clip.fade_out_ticks = 1920;
        let mut cache = AudioBufferCache::default();
        cache.insert(
            "constant.wav",
            crate::recording_to_decoded(rate, &vec![1.0; 16000]),
        );
        let tempo = p.tempo_map();
        for curve in daw_core::FadeCurve::ALL {
            let clip = p.audio_clip_mut(track, id).unwrap();
            clip.fade_in_curve = curve;
            clip.fade_out_curve = curve;
            let (schedule, warnings) = cache.build_schedule(&p);
            assert!(warnings.is_empty());
            let rendered =
                crate::graph::render_clip_window(schedule, track, &tempo, 480..4800, rate).unwrap();
            let audio = rendered.left_slice();
            // Each cycle is 4000 frames; both 8000-frame fades cross a
            // seam, with the fade out ending halfway through the last cycle.
            for idx in [2000, 4000, 6000, 9000, 12000, 14000, 16000, 17000] {
                let phase = if idx < 8000 {
                    idx as f32 / 8000.0
                } else if idx >= 10000 {
                    (17999 - idx) as f32 / 8000.0
                } else {
                    1.0
                };
                assert!(
                    (audio[idx] - curve.eval(phase)).abs() < 1e-5,
                    "{curve:?} at frame {idx}: {} vs {}",
                    audio[idx],
                    curve.eval(phase)
                );
            }
        }
    }

    #[test]
    fn soloing_a_return_track_keeps_audio_clips_in_the_export() {
        let path =
            std::env::temp_dir().join(format!("overdaw_return_solo_{}.wav", std::process::id()));
        std::fs::write(&path, make_test_wav_bytes(8_000, 800)).unwrap();
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project
            .add_audio_clip(track, "clip", path.to_string_lossy(), 0, 480)
            .unwrap();
        let ret = project.add_return_track("Return").unwrap();
        project.track_mut(ret).unwrap().solo = true;
        let (schedule, warnings) =
            AudioBufferCache::default().build_export_schedule(&project, 0, 3_840);
        let _ = std::fs::remove_file(&path);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(
            schedule.clips.len(),
            1,
            "a soloed return does not mute the tracks"
        );
    }

    #[test]
    fn decode_audio_bytes_and_file_extract_stereo_samples_and_peaks() {
        let sr = 44_100_u32;
        let frames = 8_820_usize; // 0.2 seconds
        let wav_bytes = make_test_wav_bytes(sr, frames);

        let decoded = decode_audio_bytes(wav_bytes.clone(), Some("wav")).unwrap();
        assert_eq!(decoded.sample_rate, sr);
        assert_eq!(decoded.frame_count(), frames);
        assert!(decoded.left_slice().iter().all(|s| s.is_finite()));
        assert!(decoded.right_slice().iter().all(|s| s.is_finite()));
        assert!(!decoded.peaks.is_empty());
        assert!((decoded.duration_secs() - 0.2).abs() < 1e-6);

        // Verify disk round-trip + cache reuse as well.
        let tmp_path =
            std::env::temp_dir().join(format!("overdaw_decode_test_{}.wav", std::process::id()));
        std::fs::write(&tmp_path, &wav_bytes).unwrap();
        assert!(decode_audio_file_limited(&tmp_path, frames - 1).is_err());
        assert_eq!(
            decode_audio_file_limited(&tmp_path, frames)
                .unwrap()
                .frame_count(),
            frames
        );
        let file_decoded = decode_audio_file(&tmp_path).unwrap();
        assert_eq!(file_decoded.frame_count(), frames);

        let mut cache = AudioBufferCache::default();
        let cached_1 = cache.load_or_get(&tmp_path).unwrap();
        let cached_2 = cache.load_or_get(&tmp_path).unwrap();
        assert!(Arc::ptr_eq(&cached_1, &cached_2));

        let _ = std::fs::remove_file(&tmp_path);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_crash_while_long_audio_is_open_leaves_no_temp_files() {
        let folder = tempfile::tempdir().unwrap();
        let wav = folder.path().join("long.wav");
        std::fs::write(&wav, make_test_wav_bytes(8_000, 8_100_000)).unwrap();
        let temp = folder.path().join("temp");
        std::fs::create_dir(&temp).unwrap();
        // Another user of the same computer ran an older version first: its
        // folder is there, and nobody else can write to it.
        // A plain file in its place refuses this test the same way, even as root.
        let taken = temp.join(OLD_DECODE_FOLDER);
        std::fs::write(&taken, "").unwrap();

        // TMPDIR belongs to the whole process, so a child does the decode.
        const CHILD: &str = "OVERDAW_TEST_CRASH_DECODING";
        if let Some(wav) = std::env::var_os(CHILD) {
            let decoded = decode_audio_file(Path::new(&wav)).unwrap();
            assert!(decoded.is_mapped());
            assert_eq!(decoded.frame_count(), 8_100_000);
            // A crash: nothing is dropped.
            std::process::abort();
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("a_crash_while_long_audio_is_open_leaves_no_temp_files")
            .env(CHILD, &wav)
            .env("TMPDIR", &temp)
            .output()
            .unwrap();
        use std::os::unix::process::ExitStatusExt as _;
        assert_eq!(
            output.status.signal(),
            Some(6),
            "the decode failed before the crash: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let left: Vec<_> = std::fs::read_dir(&temp)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| *path != taken && !path.is_dir())
            .collect();
        assert!(left.is_empty(), "left behind: {left:?}");
    }

    #[test]
    fn launch_clears_the_decodes_an_older_version_left() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join(OLD_DECODE_FOLDER);
        std::fs::create_dir(&folder).unwrap();
        let hour = std::time::Duration::from_hours(1);
        let file = |name: &str, hours_old: u32| {
            let path = folder.join(name);
            let file = std::fs::File::create(&path).unwrap();
            file.set_modified(std::time::SystemTime::now() - hour * hours_old)
                .unwrap();
            path
        };
        let crashed = file("overdaw-123-0-l-abcdef.raw", 5);
        let in_use = file("overdaw-124-0-l-abcdef.raw", 0);
        let not_ours = file("notes.txt", 5);
        remove_old_decodes_in(&folder, hour);
        assert!(!crashed.exists());
        assert!(in_use.exists() && not_ours.exists());

        std::fs::remove_file(&not_ours).unwrap();
        remove_old_decodes_in(&folder, std::time::Duration::ZERO);
        assert!(!folder.exists(), "an empty folder goes too");
        remove_old_decodes_in(&folder, hour);
    }

    #[test]
    fn long_file_decodes_memory_mapped_and_small_file_stays_heap() {
        let sr = 8_000_u32;
        let frames = 9_000_000_usize; // > mapped threshold, ~72 MiB decoded
        let path =
            std::env::temp_dir().join(format!("overdaw_mapped_decode_{}.wav", std::process::id()));
        std::fs::write(&path, make_test_wav_bytes(sr, frames)).unwrap();

        let decoded = decode_audio_file(&path).unwrap();
        assert!(decoded.is_mapped(), "long clip must be memory-mapped");
        assert_eq!(decoded.frame_count(), frames);
        assert_eq!(decoded.sample_rate, sr);
        for &i in &[0_usize, 12_345, frames - 1] {
            let expected = ((i as f32) * 440.0 / (sr as f32) * TAU).sin() * 0.5;
            let got = decoded.left_slice()[i];
            assert!(
                (got - expected).abs() < 0.01,
                "frame {i}: got {got}, expected ~{expected}"
            );
            let right = decoded.right_slice()[i];
            assert!(
                (right + got).abs() < 0.01,
                "frame {i} right is negated left"
            );
        }
        assert!(!decoded.peaks.is_empty());
        assert!(
            residency::warm_once() >= 1,
            "a live mapped decode is kept resident"
        );

        // A second handle decoding the same long file gets its own temp
        // files: dropping the first must not unlink or truncate the
        // second handle's mapping.
        let again = decode_audio_file(&path).unwrap();
        assert!(again.is_mapped());
        assert_eq!(again.frame_count(), frames);
        drop(decoded);
        let last = frames - 1;
        let expected = ((last as f32) * 440.0 / (sr as f32) * TAU).sin() * 0.5;
        let got = again.left_slice()[last];
        assert!(
            (got - expected).abs() < 0.01,
            "surviving handle corrupted after the other dropped: got {got}, expected ~{expected}"
        );
        let mapped = residency::registered_mapping(again.left_slice())
            .expect("this live decode must be registered with the warmer");
        drop(again);
        let _ = std::fs::remove_file(&path);
        // After a complete sweep, this exact mapping must have no live
        // owners and even its weak registration must have been pruned.
        residency::warm_once();
        assert_eq!(
            mapped.strong_count(),
            0,
            "a dropped decode is no longer kept resident"
        );
        assert!(
            !residency::has_registration(&mapped),
            "the expired registration must be removed"
        );

        // Small files stay heap-owned.
        let small = decode_audio_bytes(make_test_wav_bytes(sr, 8_000), Some("wav")).unwrap();
        assert!(!small.is_mapped());
        assert_eq!(small.frame_count(), 8_000);
    }

    #[test]
    fn audio_buffer_cache_caches_missing_paths_and_recovers_on_retry_or_clear() {
        let pid = std::process::id();
        let missing_path_1 = std::env::temp_dir().join(format!("overdaw_missing_1_{pid}.wav"));
        let missing_path_2 = std::env::temp_dir().join(format!("overdaw_missing_2_{pid}.wav"));
        let _ = std::fs::remove_file(&missing_path_1);
        let _ = std::fs::remove_file(&missing_path_2);

        let mut project = Project::demo_4bar();
        let t1 = project.tracks[0].id;
        project
            .add_audio_clip(
                t1,
                "Missing 1",
                missing_path_1.to_string_lossy().into_owned(),
                0,
                1_920,
            )
            .unwrap();
        project
            .add_audio_clip(
                t1,
                "Missing 2",
                missing_path_2.to_string_lossy().into_owned(),
                1_920,
                1_920,
            )
            .unwrap();

        let mut cache = AudioBufferCache::default();

        // 1. First build_schedule records both missing files in `failed`.
        let (sched1, warnings1) = cache.build_schedule(&project);
        assert!(sched1.clips.is_empty());
        assert_eq!(warnings1.len(), 2);
        assert!(cache.cached_failure(&missing_path_1).is_some());
        assert!(cache.cached_failure(&missing_path_2).is_some());

        // 2. Write both files onto disk; a subsequent build_schedule must still skip disk I/O
        //    because both paths are cached as failed.
        let wav_bytes = make_test_wav_bytes(44_100, 4_410);
        std::fs::write(&missing_path_1, &wav_bytes).unwrap();
        std::fs::write(&missing_path_2, &wav_bytes).unwrap();

        let (sched2, warnings2) = cache.build_schedule(&project);
        assert!(sched2.clips.is_empty());
        assert_eq!(warnings2.len(), 2);

        // 3. `retry_path` recovers path 1 specifically while path 2 remains cached-failed.
        let recovered_1 = cache.retry_path(&missing_path_1).unwrap();
        assert_eq!(recovered_1.frame_count(), 4_410);
        assert!(cache.cached_failure(&missing_path_1).is_none());
        assert!(cache.cached_failure(&missing_path_2).is_some());

        let (sched3, warnings3) = cache.build_schedule(&project);
        assert_eq!(sched3.clips.len(), 1);
        assert_eq!(warnings3.len(), 1);

        // 4. `clear_failures` allows `build_schedule` to probe and load path 2 cleanly.
        cache.clear_failures();
        assert!(cache.cached_failure(&missing_path_2).is_none());
        let (sched4, warnings4) = cache.build_schedule(&project);
        assert_eq!(sched4.clips.len(), 2);
        assert!(warnings4.is_empty());

        let _ = std::fs::remove_file(&missing_path_1);
        let _ = std::fs::remove_file(&missing_path_2);
    }
    #[test]
    fn pending_tempo_renders_cover_later_identical_cycles() {
        // 3-cycle looped follow clip: cycle 0 at 120 BPM (unstretched),
        // cycles 1+2 at 60 BPM. Rendering ONLY the pending jobs must be
        // enough for build_cached_schedule (decode=false) to schedule all
        // 3 cycles, with cycles 1+2 sharing the 60 BPM stretch.
        let mut project = Project::demo_4bar();
        project.transport.bpm = 120.0;
        project.tempo_points = vec![daw_core::TempoPoint {
            tick: 1_920,
            bpm: 60.0,
        }];
        let track = project.tracks[0].id;
        let clip_id = project
            .add_audio_clip(track, "Loop", "loop.wav", 0, 5_760)
            .unwrap();
        {
            let clip = project.audio_clip_mut(track, clip_id).unwrap();
            clip.looped = true;
            clip.loop_length_ticks = Some(1_920);
            clip.set_follow_tempo(true, &daw_core::TempoMap::constant(120.0));
        }
        assert_eq!(
            project
                .audio_clip(track, clip_id)
                .unwrap()
                .source_window_secs,
            Some(1.0)
        );
        let left: Vec<f32> = (0..1_000).map(|i| (i as f32 * 0.01).sin() * 0.5).collect();
        let source = Arc::new(DecodedAudio::from_channels(
            1_000,
            left.clone(),
            left,
            Vec::new(),
        ));
        let mut cache = AudioBufferCache::default();
        cache.insert("loop.wav", Arc::clone(&source));
        let clip = project.audio_clip(track, clip_id).unwrap().clone();
        let pending = cache.pending_tempo_renders(&clip, &project.tempo_map());
        assert_eq!(
            pending.len(),
            1,
            "one distinct stretch to render: {pending:?}"
        );
        assert_eq!(pending[0].iter_index, 1);
        for job in pending {
            let result = job.render().map_err(|error| error.to_string());
            cache.cache_tempo_audio(job, result);
        }
        let (schedule, warnings) = cache.build_cached_schedule(&project);
        assert!(warnings.is_empty(), "{warnings:?}");
        let entries: Vec<_> = schedule
            .clips
            .iter()
            .filter(|c| c.clip_id == clip_id)
            .collect();
        assert_eq!(entries.len(), 3, "all cycles scheduled from cache");
        assert_eq!(
            entries[0].buffer.left_slice().len(),
            1_000,
            "cycle 0 at 120 BPM"
        );
        assert_eq!(
            entries[1].buffer.left_slice().len(),
            2_000,
            "cycle 1 at 60 BPM"
        );
        assert_eq!(
            entries[2].buffer.left_slice().len(),
            2_000,
            "cycle 2 at 60 BPM"
        );
        assert!(
            Arc::ptr_eq(&entries[1].buffer, &entries[2].buffer),
            "identical cycles share the canonical cached buffer"
        );
    }
    #[test]
    fn unlooped_clip_with_stale_loop_cycle_schedules_full_length() {
        // A clip that was looped (cycle 1,920), extended, then unlooped
        // still carries loop_length_ticks=Some(1_920) with length 3,840.
        // Scheduling must cover the full arranged length, not one cycle.
        let mut project = Project::demo_4bar();
        project.transport.bpm = 120.0;
        let track = project.tracks[0].id;
        let clip_id = project
            .add_audio_clip(track, "Unlooped", "unlooped.wav", 0, 3_840)
            .unwrap();
        {
            let clip = project.audio_clip_mut(track, clip_id).unwrap();
            clip.looped = false;
            clip.loop_length_ticks = Some(1_920);
        }
        let mut cache = AudioBufferCache::default();
        cache.insert("unlooped.wav", stereo_buffer(2_000));
        let (schedule, warnings) = cache.build_cached_schedule(&project);
        assert!(warnings.is_empty(), "{warnings:?}");
        let entries: Vec<_> = schedule
            .clips
            .iter()
            .filter(|c| c.clip_id == clip_id)
            .collect();
        assert_eq!(entries.len(), 1, "unlooped clip schedules once");
        assert_eq!(entries[0].start_tick, 0);
        assert_eq!(
            entries[0].end_tick, 3_840,
            "unlooped clip must schedule to its full length, not the stale cycle"
        );
    }

    #[test]
    fn truncated_wav_is_rejected_and_complete_wav_decodes_exactly() {
        let path = std::env::temp_dir().join(format!("overdaw_trunc_{}.wav", std::process::id()));
        std::fs::write(&path, make_test_wav_bytes(8_000, 16_000)).unwrap();
        let complete = decode_audio_file(&path).expect("complete WAV decodes");
        assert_eq!(complete.frame_count(), 16_000, "exact frame count");

        let bytes = std::fs::read(&path).unwrap();
        std::fs::write(&path, &bytes[..bytes.len() / 2]).unwrap();
        let err = decode_audio_file(&path).unwrap_err();
        assert!(
            err.to_string().contains("truncated") || matches!(err, AudioDecodeError::Io(_)),
            "mid-stream truncation must error, got: {err}"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn eof_and_stream_spec_classification() {
        // EOF short of the declared count (past priming tolerance) is
        // truncation; within tolerance (or unknown length) is clean.
        assert!(eof_is_truncated(0, Some(16_000)));
        assert!(eof_is_truncated(8_000, Some(16_000)));
        assert!(!eof_is_truncated(13_000, Some(16_000)));
        assert!(!eof_is_truncated(16_000, Some(16_000)));
        assert!(!eof_is_truncated(100, None));
        // Chained-stream compatibility: same rate/channels pass, any
        // change after the first frame is flagged.
        assert!(!stream_spec_changed(None, 48_000, 2));
        assert!(!stream_spec_changed(Some((48_000, 2)), 48_000, 2));
        assert!(stream_spec_changed(Some((48_000, 2)), 44_100, 2));
        assert!(stream_spec_changed(Some((48_000, 2)), 48_000, 1));
    }

    #[test]
    fn canonical_iterations_map_each_repeat_to_its_first_occurrence() {
        let keys = [
            Some(1),
            Some(2),
            None,
            Some(1),
            Some(3),
            Some(2),
            None,
            Some(1),
        ];
        assert_eq!(
            canonical_iters_by_key(keys.into_iter()),
            vec![0, 1, 2, 0, 4, 1, 6, 0]
        );
        // Linear even for thousands of distinct cycles (a tempo ramp).
        let many = canonical_iters_by_key((0..100_000_u64).map(Some));
        assert!(many.iter().enumerate().all(|(i, &c)| c == i as u64));
    }

    fn stereo_buffer(frames: usize) -> Arc<DecodedAudio> {
        Arc::new(DecodedAudio::from_channels(
            1_000,
            vec![0.25; frames],
            vec![-0.25; frames],
            Vec::new(),
        ))
    }

    #[test]
    fn lru_budget_evicts_the_least_recently_used_buffer() {
        let unit = stereo_buffer(1_000).approx_bytes();
        let mut cache = AudioBufferCache::with_max_bytes(2 * unit);
        cache.insert("A", stereo_buffer(1_000));
        cache.insert("B", stereo_buffer(1_000));
        assert!(cache.get_cached(Path::new("A")).is_some());
        cache.insert("C", stereo_buffer(1_000));
        assert!(cache.resident_bytes() <= cache.max_bytes());
        assert!(cache.get_cached(Path::new("B")).is_none(), "B was LRU");
        assert!(cache.get_cached(Path::new("A")).is_some());
        assert!(cache.get_cached(Path::new("C")).is_some());
    }

    #[test]
    fn lru_budget_never_evicts_pinned_buffers() {
        let unit = stereo_buffer(1_000).approx_bytes();
        let mut cache = AudioBufferCache::with_max_bytes(unit);
        let pinned = stereo_buffer(1_000);
        cache.insert("A", Arc::clone(&pinned));
        cache.insert("B", stereo_buffer(1_000));
        cache.insert("C", stereo_buffer(1_000));
        assert!(
            cache.get_cached(Path::new("B")).is_none(),
            "B evicted first"
        );
        assert!(cache.get_cached(Path::new("A")).is_some(), "A is pinned");
        assert!(cache.get_cached(Path::new("C")).is_some());
        assert!(
            cache.resident_bytes() > cache.max_bytes(),
            "pinned overshoot"
        );

        drop(pinned);
        // Make C the most recently used so A is the LRU candidate.
        assert!(cache.get_cached(Path::new("C")).is_some());
        cache.evict_to_budget();
        assert!(cache.get_cached(Path::new("A")).is_none(), "A unpinned");
        assert!(cache.get_cached(Path::new("C")).is_some());
        assert!(cache.resident_bytes() <= cache.max_bytes());
    }

    #[test]
    fn evicting_a_tempo_render_releases_its_source() {
        let mut project = Project::demo_4bar();
        project.transport.bpm = 120.0;
        let track = project.tracks[0].id;
        let clip_id = project
            .add_audio_clip(track, "S", "s.wav", 0, 1_920)
            .unwrap();
        project
            .audio_clip_mut(track, clip_id)
            .unwrap()
            .set_follow_tempo(true, &daw_core::TempoMap::constant(120.0));
        project.transport.bpm = 60.0;
        let clip = project.audio_clip(track, clip_id).unwrap().clone();

        let mut cache = AudioBufferCache::default();
        let source_bytes = stereo_buffer(1_000).approx_bytes();
        cache.insert("s.wav", stereo_buffer(1_000));
        let mut pending = cache.pending_tempo_renders(&clip, &project.tempo_map());
        assert_eq!(pending.len(), 1, "a stretch is needed at 60 BPM");
        let job = pending.remove(0);
        let rendered = job.render().unwrap();
        let render_bytes = rendered.approx_bytes();
        cache.cache_tempo_audio(job, Ok(rendered));
        assert_eq!(cache.resident_bytes(), source_bytes + render_bytes);
        // The source is newer than the render, yet pinned by the render's request.
        assert!(cache.get_cached(Path::new("s.wav")).is_some());

        cache.set_max_bytes(source_bytes + render_bytes - 1);
        assert!(cache.tempo_audio.is_empty(), "the render goes first");
        assert!(cache.get_cached(Path::new("s.wav")).is_some());

        cache.set_max_bytes(source_bytes - 1);
        assert!(
            cache.get_cached(Path::new("s.wav")).is_none(),
            "source freed"
        );
        assert_eq!(cache.resident_bytes(), 0);

        // Both in one pass: the render is evicted, then its released source.
        let mut cache = AudioBufferCache::default();
        cache.insert("s.wav", stereo_buffer(1_000));
        let job = cache
            .pending_tempo_renders(&clip, &project.tempo_map())
            .remove(0);
        let rendered = job.render().unwrap();
        cache.cache_tempo_audio(job, Ok(rendered));
        cache.set_max_bytes(source_bytes - 1);
        assert_eq!(cache.resident_bytes(), 0);
    }

    #[test]
    fn over_budget_pinned_cache_stops_evicting() {
        let mut cache = AudioBufferCache::with_max_bytes(1);
        let pinned = stereo_buffer(1_000);
        cache.insert("A", Arc::clone(&pinned));
        cache.evict_to_budget();
        assert!(cache.get_cached(Path::new("A")).is_some());
        assert!(cache.resident_bytes() > cache.max_bytes());
    }

    #[test]
    fn relative_sample_refs_survive_project_media_retention() {
        // Audit #27: the cache holds the resolved absolute path, while the
        // project stores a relative reference; retention dropped it.
        let dir = tempfile::tempdir().unwrap();
        let absolute = dir.path().join("Media").join("kick.wav");
        std::fs::create_dir_all(absolute.parent().unwrap()).unwrap();
        std::fs::write(&absolute, make_test_wav_bytes(8_000, 100)).unwrap();
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let state = crate::sample_refs::pack_sampler_ref_state(
            &[],
            &crate::sample_refs::SampleRef::whole("Media/kick.wav"),
            None,
        );
        project.track_mut(track).unwrap().clap_instrument = Some(daw_core::ClapPluginConfig {
            bundle_path: "builtin.clap".to_owned(),
            plugin_id: daw_plugins::SAMPLER_ID.to_owned(),
            plugin_name: "Sampler".to_owned(),
            state_blob: state.into(),
            ..Default::default()
        });
        let mut cache = AudioBufferCache::default();
        cache.insert(&absolute, stereo_buffer(100));
        cache.retain_project_media_in(&project, Some(dir.path()));
        assert!(
            cache.get_cached(&absolute).is_some(),
            "resolved sampler sample is retained"
        );
    }

    #[test]
    fn project_media_is_never_budget_evicted() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project
            .add_audio_clip(track, "P", "project.wav", 0, 960)
            .unwrap();
        let mut cache = AudioBufferCache::with_max_bytes(1);
        cache.retain_project_media(&project);
        cache.insert("project.wav", stereo_buffer(1_000));
        cache.insert("other.wav", stereo_buffer(1_000));
        cache.insert("third.wav", stereo_buffer(1_000));
        assert!(cache.get_cached(Path::new("project.wav")).is_some());
        assert!(cache.get_cached(Path::new("other.wav")).is_none());
    }
}
