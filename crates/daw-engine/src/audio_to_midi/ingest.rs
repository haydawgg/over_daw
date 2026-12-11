//! Audio ingestion: local files through the engine's existing `symphonia`
//! decoder, YouTube URLs through `yt-dlp` + `ffmpeg` subprocesses, plus the
//! channel-remix / resampling helpers that prepare buffers for each model
//! (44.1 kHz stereo for stem separation, 22.05 kHz mono for Basic Pitch).
//!
//! Cross-platform rules: executables are resolved on `PATH` (with `.exe`
//! handling on Windows), child processes get `CREATE_NO_WINDOW` on Windows,
//! all paths are `PathBuf`s, and temporary downloads live in a `TempDir`
//! that cleans up on drop — success, error, or cancellation alike.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use super::worker::MAX_PIPELINE_DURATION_SECS;
use super::{AudioBuffer, AudioToMidiError, Result, check_cancelled, msg};

/// Where the pipeline's audio comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioSource {
    /// A local `.wav` / `.mp3` / `.flac` / `.ogg` file.
    File(PathBuf),
    /// A YouTube (or other yt-dlp-supported) page URL.
    YouTube(String),
}

impl AudioSource {
    /// Short display title for the import result / clip names.
    #[must_use]
    pub fn title(&self) -> String {
        match self {
            Self::File(path) => path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("Audio Import")
                .to_owned(),
            Self::YouTube(_) => "YouTube Import".to_owned(),
        }
    }
}

/// A downloaded YouTube track: decoded-ready WAV inside a temp dir that is
/// removed when this value drops.
#[derive(Debug)]
pub struct DownloadedAudio {
    _dir: tempfile::TempDir,
    /// Path of the extracted WAV.
    pub path: PathBuf,
}

/// Sample rate HTDemucs expects.
pub const SEPARATION_SAMPLE_RATE: u32 = 44_100;
/// Sample rate Basic Pitch expects.
pub const TRANSCRIPTION_SAMPLE_RATE: u32 = 22_050;
/// Hard frame cap, matching the decoder's 512 MiB stereo limit.
const MAX_FRAMES: usize = 64 * 1024 * 1024;

/// The error reported when a source exceeds the pipeline duration limit,
/// whether caught by header/metadata probing or after decoding.
fn duration_limit_error(duration_secs: f64) -> AudioToMidiError {
    msg(format!(
        "audio is {:.1} minutes long; the in-memory pipeline supports at most \
         {:.0} minutes (split the file or choose a shorter source and import again)",
        duration_secs / 60.0,
        MAX_PIPELINE_DURATION_SECS / 60.0
    ))
}

/// Reads a local file's duration from its container header (frame count /
/// sample rate of the first audio track) without decoding any audio.
/// Returns `None` when the container does not declare a frame count;
/// callers then fall back to decoding and checking the decoded length.
fn probe_local_duration_secs(path: &Path) -> Option<f64> {
    use symphonia::core::codecs::CODEC_TYPE_NULL;
    use symphonia::core::io::{MediaSourceStream, MediaSourceStreamOptions};
    use symphonia::core::probe::Hint;

    let file = std::fs::File::open(path).ok()?;
    let mss = MediaSourceStream::new(Box::new(file), MediaSourceStreamOptions::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|ext| ext.to_str()) {
        hint.with_extension(ext);
    }
    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &symphonia::core::formats::FormatOptions::default(),
            &symphonia::core::meta::MetadataOptions::default(),
        )
        .ok()?;
    let track = probed
        .format
        .tracks()
        .iter()
        .find(|track| track.codec_params.codec != CODEC_TYPE_NULL)?;
    let (frames, rate) = (
        track.codec_params.n_frames?,
        track.codec_params.sample_rate?,
    );
    if rate == 0 {
        return None;
    }
    Some(frames as f64 / f64::from(rate))
}

/// Parses `yt-dlp --print "%(duration)s"` output (seconds, or `NA` when
/// unknown) into a duration.
fn parse_duration_probe(output: &str) -> Option<f64> {
    let duration: f64 = output.trim().parse().ok()?;
    duration
        .is_finite()
        .then_some(duration)
        .filter(|d| *d >= 0.0)
}

/// Fetches a URL's duration from yt-dlp metadata without downloading any
/// media. Best-effort: any failure (unknown duration, tool error) returns
/// `None` and the caller proceeds, bounded by the ffmpeg `-t` backstop.
fn probe_youtube_duration(yt_dlp: &Path, url: &str) -> Option<f64> {
    let mut cmd = Command::new(yt_dlp);
    cmd.args([
        "--skip-download",
        "--no-warnings",
        "--print",
        "%(duration)s",
    ])
    .arg(url);
    configure_child(&mut cmd);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let output = cmd.output().ok()?;
    if !output.status.success() {
        return None;
    }
    parse_duration_probe(&String::from_utf8_lossy(&output.stdout))
}

/// Loads and decodes the source into normalized stereo `f32` PCM at its
/// native sample rate. `progress` receives `0.0..=1.0` download progress for
/// YouTube sources (local files report a single `1.0` when decoding starts).
pub fn load_audio(
    source: &AudioSource,
    cancel: &AtomicBool,
    progress: &dyn Fn(f32),
) -> Result<AudioBuffer> {
    check_cancelled(cancel)?;
    match source {
        AudioSource::File(path) => {
            // Reject overlong files from container metadata before
            // decoding them in full (the pipeline duration check after
            // decode remains as a backstop for unprobeable containers).
            if let Some(duration_secs) = probe_local_duration_secs(path)
                && duration_secs > MAX_PIPELINE_DURATION_SECS
            {
                return Err(duration_limit_error(duration_secs));
            }
            progress(0.5);
            let buffer = decode_local_file(path)?;
            check_cancelled(cancel)?;
            progress(1.0);
            Ok(buffer)
        }
        AudioSource::YouTube(url) => {
            let downloaded = download_youtube(url, cancel, progress)?;
            let buffer = decode_local_file(&downloaded.path)?;
            check_cancelled(cancel)?;
            progress(1.0);
            Ok(buffer)
        }
    }
}

/// Decodes a local audio file with the project's existing `symphonia`
/// decoder ([`crate::decode_audio_file`]) into an [`AudioBuffer`].
pub fn decode_local_file(path: &Path) -> Result<AudioBuffer> {
    const EXTENSIONS: [&str; 4] = ["wav", "mp3", "flac", "ogg"];
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase);
    if !extension
        .as_deref()
        .is_some_and(|ext| EXTENSIONS.contains(&ext))
    {
        return Err(msg(format!(
            "unsupported audio file {} (expected .wav, .mp3, .flac, or .ogg)",
            path.display()
        )));
    }
    let decoded = crate::decode_audio_file(path)
        .map_err(|err| msg(format!("could not decode {}: {err}", path.display())))?;
    let frames = decoded.frame_count();
    Ok(AudioBuffer::new(
        decoded.sample_rate,
        vec![
            decoded.left[..frames].to_vec(),
            decoded.right[..frames].to_vec(),
        ],
    ))
}

/// Resolves `name` on `PATH` (a `which`-style lookup). On Windows, bare
/// names also try each `PATHEXT` extension (`.exe`, `.cmd`, …). A name that
/// already contains a path separator is checked directly.
#[must_use]
pub fn find_executable(name: &str) -> Option<PathBuf> {
    if name.contains('/') || name.contains('\\') {
        let candidate = PathBuf::from(name);
        return candidate.is_file().then_some(candidate);
    }
    let path_var = std::env::var_os("PATH")?;
    let extensions: Vec<String> = if cfg!(target_os = "windows") {
        let mut exts = vec![String::new()];
        if let Some(pathext) = std::env::var_os("PATHEXT") {
            exts.extend(
                pathext
                    .to_string_lossy()
                    .split(';')
                    .map(|ext| ext.trim().to_ascii_lowercase())
                    .filter(|ext| !ext.is_empty()),
            );
        }
        if !exts.iter().any(|ext| ext.eq_ignore_ascii_case(".exe")) {
            exts.push(".exe".to_owned());
        }
        exts
    } else {
        vec![String::new()]
    };
    for dir in std::env::split_paths(&path_var) {
        for ext in &extensions {
            let candidate = dir.join(format!("{name}{ext}"));
            if candidate.is_file() && is_executable(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

/// On Unix, a matching non-executable file earlier on `PATH` must not shadow
/// the real tool; check the execute bit. Windows has no such bit.
fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .is_ok_and(|meta| meta.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        true
    }
}

/// Suppresses the console window for child processes on Windows.
fn configure_child(cmd: &mut Command) {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: yt-dlp/ffmpeg must never flash a console over the DAW.
        cmd.creation_flags(0x0800_0000);
    }
    let _ = cmd;
}

/// Runs `cmd`, polling so cooperative cancellation can kill it. Standard
/// error is captured to `stderr_path` and folded into the error message on
/// failure. Errors name the tool so missing installs are obvious.
fn run_checked(
    cmd: &mut Command,
    tool: &str,
    install_hint: &str,
    stderr_path: &Path,
    cancel: &AtomicBool,
) -> Result<()> {
    let stderr_file = std::fs::File::create(stderr_path)?;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(stderr_file));
    configure_child(cmd);
    let mut child: Child = cmd.spawn().map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            msg(format!("{tool} not found: {install_hint}"))
        } else {
            msg(format!("could not start {tool}: {err}"))
        }
    })?;
    loop {
        check_cancelled(cancel).map_err(|_| {
            let _ = child.kill();
            let _ = child.wait();
            AudioToMidiError::Cancelled
        })?;
        match child.try_wait()? {
            Some(status) => {
                if status.success() {
                    // Reap cancelled-after-success races: success still wins
                    // here, but a set flag means the caller stopped waiting.
                    return Ok(());
                }
                let detail = read_tail(stderr_path, 400);
                return Err(msg(format!(
                    "{tool} failed ({status}){}",
                    if detail.is_empty() {
                        String::new()
                    } else {
                        format!(": {detail}")
                    }
                )));
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

fn read_tail(path: &Path, max_chars: usize) -> String {
    // Read at most the last 64 KiB: tool logs can be large, and only the
    // tail matters for an error message.
    const MAX_BYTES: u64 = 64 * 1024;
    let Ok(mut file) = std::fs::File::open(path) else {
        return String::new();
    };
    let length = file.metadata().map_or(0, |meta| meta.len());
    if length > MAX_BYTES {
        use std::io::Seek;
        let _ = file.seek(std::io::SeekFrom::End(-(MAX_BYTES as i64)));
    }
    let mut bytes = Vec::new();
    let _ = file.read_to_end(&mut bytes);
    // Tool output is not guaranteed UTF-8 (localized messages, raw paths);
    // never slice bytes of a `String`.
    let text = String::from_utf8_lossy(&bytes);
    let text = text.trim();
    if text.chars().count() > max_chars {
        let tail: String = text
            .chars()
            .rev()
            .take(max_chars)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        tail.trim().to_owned()
    } else {
        text.to_owned()
    }
}

/// Downloads a YouTube URL's best audio with `yt-dlp`, then extracts a
/// 44.1 kHz stereo WAV with `ffmpeg`. Returns actionable errors when either
/// tool is missing. The temp dir is deleted when the result drops.
pub fn download_youtube(
    url: &str,
    cancel: &AtomicBool,
    progress: &dyn Fn(f32),
) -> Result<DownloadedAudio> {
    let url = url.trim();
    if url.is_empty() || url.chars().any(char::is_whitespace) {
        return Err(msg("enter a YouTube URL to download"));
    }
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err(msg(format!(
            "not a URL: {url} (expected an https:// YouTube link)"
        )));
    }
    let yt_dlp = find_executable("yt-dlp").ok_or_else(|| {
        msg("yt-dlp not found: install it (pip install yt-dlp, or see \
             https://github.com/yt-dlp/yt-dlp#installation), then try again")
    })?;
    let ffmpeg = find_executable("ffmpeg").ok_or_else(|| {
        msg(
            "ffmpeg not found: install ffmpeg (https://ffmpeg.org/download.html) \
             and make sure it is on PATH, then try again",
        )
    })?;
    check_cancelled(cancel)?;

    // Reject overlong videos from yt-dlp metadata before downloading any
    // media (a multi-hour video would otherwise write gigabytes to the
    // temp directory before the post-decode duration check could fire).
    if let Some(duration_secs) = probe_youtube_duration(&yt_dlp, url)
        && duration_secs > MAX_PIPELINE_DURATION_SECS
    {
        return Err(duration_limit_error(duration_secs));
    }
    check_cancelled(cancel)?;

    let dir =
        tempfile::tempdir().map_err(|err| msg(format!("could not create temp dir: {err}")))?;
    let template = dir.path().join("source.%(ext)s");
    let stderr_path = dir.path().join("yt-dlp.log");

    progress(0.02);
    let mut cmd = Command::new(&yt_dlp);
    cmd.args([
        "--no-playlist",
        "--no-warnings",
        "-f",
        "bestaudio/best",
        "-o",
    ])
    .arg(&template)
    .arg(url);
    run_checked(
        &mut cmd,
        "yt-dlp",
        "install yt-dlp and make sure it is on PATH",
        &stderr_path,
        cancel,
    )?;
    check_cancelled(cancel)?;
    progress(0.6);

    // The downloaded media file: the first non-WAV, non-log file in the dir.
    let raw = std::fs::read_dir(dir.path())?
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            path.is_file()
                && path.file_name().is_some_and(|name| name != "yt-dlp.log")
                && !path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
        })
        .ok_or_else(|| msg("yt-dlp finished but produced no audio file"))?;

    let wav = dir.path().join("audio.wav");
    let ffmpeg_log = dir.path().join("ffmpeg.log");
    let mut cmd = Command::new(&ffmpeg);
    // `-t` backstop: cap the extracted WAV at the pipeline duration limit
    // even when metadata probing could not determine the duration.
    cmd.args(["-y", "-i"])
        .arg(&raw)
        .args(["-t", format!("{MAX_PIPELINE_DURATION_SECS:.0}").as_str()])
        .args([
            "-vn",
            "-ac",
            "2",
            "-ar",
            SEPARATION_SAMPLE_RATE.to_string().as_str(),
            "-f",
            "wav",
        ])
        .arg(&wav);
    run_checked(
        &mut cmd,
        "ffmpeg",
        "install ffmpeg and make sure it is on PATH",
        &ffmpeg_log,
        cancel,
    )?;
    check_cancelled(cancel)?;
    progress(0.9);

    if !wav.is_file() || std::fs::metadata(&wav).map_or(0, |m| m.len()) == 0 {
        return Err(msg("ffmpeg produced no WAV output"));
    }
    Ok(DownloadedAudio {
        _dir: dir,
        path: wav,
    })
}

/// Remixes channel-major audio to `target_channels`:
/// - down to mono: average of every source channel;
/// - otherwise: keep the first channels, duplicating the last one to fill
///   (so mono becomes dual-mono stereo).
#[must_use]
pub fn remix_channels(channels: &[Vec<f32>], target_channels: usize) -> Vec<Vec<f32>> {
    if channels.is_empty() || target_channels == 0 {
        return Vec::new();
    }
    let frames = channels.iter().map(Vec::len).min().unwrap_or(0);
    if target_channels == 1 {
        if channels.len() == 1 {
            return vec![channels[0][..frames].to_vec()];
        }
        let mut mono = vec![0.0_f32; frames];
        for channel in channels {
            for (index, sample) in channel[..frames].iter().enumerate() {
                mono[index] += sample;
            }
        }
        let scale = 1.0 / channels.len() as f32;
        for sample in &mut mono {
            *sample *= scale;
        }
        return vec![mono];
    }
    (0..target_channels)
        .map(|index| {
            let source = &channels[index.min(channels.len() - 1)];
            source[..frames].to_vec()
        })
        .collect()
}

/// Resamples with a Hann-windowed sinc kernel and remixes channels. This is
/// the pipeline's offline resampler (a `rubato`-style quality bar without
/// the extra adapter dependency): 32 zero-crossings per side, cutoff scaled
/// on downsampling so aliasing stays out of band.
pub fn resample(
    buffer: &AudioBuffer,
    target_rate: u32,
    target_channels: usize,
) -> Result<AudioBuffer> {
    resample_with_cancel(buffer, target_rate, target_channels, None)
}

/// [`resample`] with cooperative cancellation checked as the output fills,
/// so resampling a long stem can be stopped promptly from the worker.
pub fn resample_with_cancel(
    buffer: &AudioBuffer,
    target_rate: u32,
    target_channels: usize,
    cancel: Option<&AtomicBool>,
) -> Result<AudioBuffer> {
    if buffer.sample_rate == 0 || target_rate == 0 {
        return Err(msg("cannot resample audio with a zero sample rate"));
    }
    if target_channels == 0 || buffer.channels.is_empty() {
        return Err(msg("cannot resample audio with no channels"));
    }
    if buffer.frames() > MAX_FRAMES {
        return Err(msg("audio exceeds the 512 MiB pipeline limit"));
    }
    let remixed = remix_channels(&buffer.channels, target_channels);
    if buffer.sample_rate == target_rate {
        return Ok(AudioBuffer::new(target_rate, remixed));
    }
    let out_frames = ((buffer.frames() as f64) * f64::from(target_rate)
        / f64::from(buffer.sample_rate))
    .round() as usize;
    let mut out = Vec::with_capacity(remixed.len());
    for channel in &remixed {
        out.push(resample_channel(
            channel,
            buffer.sample_rate,
            target_rate,
            out_frames,
            cancel,
        )?);
    }
    Ok(AudioBuffer::new(target_rate, out))
}

fn resample_channel(
    input: &[f32],
    in_rate: u32,
    out_rate: u32,
    out_frames: usize,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<f32>> {
    if out_frames == 0 {
        return Ok(Vec::new());
    }
    let ratio = f64::from(in_rate) / f64::from(out_rate); // input frames per output frame
    // Kernel bandwidth in cycles/input-sample: full Nyquist when upsampling,
    // narrowed by the ratio when downsampling so aliasing stays out of band.
    // The 0.9 margin puts the transition below output Nyquist.
    let bandwidth = if ratio > 1.0 { 0.9 / ratio } else { 1.0 };
    let half_width = (32.0 / bandwidth).ceil() as i64; // input-frame radius
    let mut output = vec![0.0_f32; out_frames];
    for (out_index, out_sample) in output.iter_mut().enumerate() {
        if out_index % 4_096 == 0
            && let Some(cancel) = cancel
        {
            check_cancelled(cancel)?;
        }
        let center = out_index as f64 * ratio;
        let start = (center - half_width as f64).ceil().max(0.0) as usize;
        let end =
            ((center + half_width as f64).floor() as usize).min(input.len().saturating_sub(1));
        if start > end || input.is_empty() {
            continue;
        }
        let mut sum = 0.0_f64;
        let mut weight_sum = 0.0_f64;
        for (offset, &sample) in input[start..=end.min(input.len() - 1)].iter().enumerate() {
            let distance = (start + offset) as f64 - center;
            // Hann-windowed sinc: sinc(π·B·d) · hann(d / half_width),
            // B = bandwidth above. Normalized by the weight sum below.
            let window_phase = distance / half_width as f64;
            let window = 0.5 + 0.5 * (std::f64::consts::PI * window_phase).cos();
            let sinc_phase = std::f64::consts::PI * bandwidth * distance;
            let sinc = if sinc_phase.abs() < 1e-9 {
                1.0
            } else {
                sinc_phase.sin() / sinc_phase
            };
            let weight = sinc * window * bandwidth;
            sum += f64::from(sample) * weight;
            weight_sum += weight;
        }
        if weight_sum.abs() > 1e-12 {
            *out_sample = (sum / weight_sum) as f32;
        }
    }
    Ok(output)
}

/// Prepares audio for stem separation: 44.1 kHz stereo.
pub fn prepare_for_separation(buffer: &AudioBuffer) -> Result<AudioBuffer> {
    resample(buffer, SEPARATION_SAMPLE_RATE, 2)
}

/// [`prepare_for_separation`] with cooperative cancellation.
pub fn prepare_for_separation_with_cancel(
    buffer: &AudioBuffer,
    cancel: &AtomicBool,
) -> Result<AudioBuffer> {
    resample_with_cancel(buffer, SEPARATION_SAMPLE_RATE, 2, Some(cancel))
}

/// [`prepare_for_transcription`] with cooperative cancellation.
pub fn prepare_for_transcription_with_cancel(
    buffer: &AudioBuffer,
    cancel: &AtomicBool,
) -> Result<AudioBuffer> {
    resample_with_cancel(buffer, TRANSCRIPTION_SAMPLE_RATE, 1, Some(cancel))
}

/// Prepares a stem for Basic Pitch / spectral transcription: 22.05 kHz mono.
pub fn prepare_for_transcription(buffer: &AudioBuffer) -> Result<AudioBuffer> {
    resample(buffer, TRANSCRIPTION_SAMPLE_RATE, 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    fn sine(rate: u32, frames: usize, hz: f32, amp: f32) -> AudioBuffer {
        let mono: Vec<f32> = (0..frames)
            .map(|i| amp * (TAU * hz * i as f32 / rate as f32).sin())
            .collect();
        AudioBuffer::new(rate, vec![mono.clone(), mono])
    }

    fn rms(samples: &[f32]) -> f32 {
        (samples.iter().map(|s| s * s).sum::<f32>() / samples.len().max(1) as f32).sqrt()
    }

    #[test]
    fn remix_downmixes_to_mono_and_duplicates_to_stereo() {
        let stereo = vec![vec![1.0, 0.5, -0.5], vec![-1.0, 0.5, 0.5]];
        let mono = remix_channels(&stereo, 1);
        assert_eq!(mono, vec![vec![0.0, 0.5, 0.0]]);

        let dual = remix_channels(&mono, 2);
        assert_eq!(dual, vec![vec![0.0, 0.5, 0.0], vec![0.0, 0.5, 0.0]]);

        // Three channels down to stereo keeps the first two; up to 4 pads.
        let three = vec![vec![1.0], vec![2.0], vec![3.0]];
        assert_eq!(remix_channels(&three, 2), vec![vec![1.0], vec![2.0]]);
        assert_eq!(
            remix_channels(&three, 4),
            vec![vec![1.0], vec![2.0], vec![3.0], vec![3.0]]
        );
        assert!(remix_channels(&[], 2).is_empty());
        assert!(remix_channels(&three, 0).is_empty());
    }

    #[test]
    fn resample_preserves_length_ratio_and_tone() {
        let source = sine(48_000, 48_000, 440.0, 0.5);
        let out = resample(&source, 44_100, 2).unwrap();
        assert_eq!(out.sample_rate, 44_100);
        assert_eq!(out.frames(), 44_100);
        assert_eq!(out.channel_count(), 2);
        // 440 Hz sine at 0.5 amplitude ⇒ RMS ≈ 0.354 after resampling.
        let level = rms(&out.channels[0]);
        assert!((level - 0.354).abs() < 0.03, "rms {level}");

        let mono22 = prepare_for_transcription(&source).unwrap();
        assert_eq!(mono22.sample_rate, TRANSCRIPTION_SAMPLE_RATE);
        assert_eq!(mono22.channel_count(), 1);
        assert_eq!(mono22.frames(), 22_050);
    }

    #[test]
    fn resample_rejects_out_of_band_content() {
        // A 12 kHz tone at 44.1 kHz falls above the 11.025 kHz output
        // Nyquist; without an anti-alias rolloff it would fold back near
        // 10 kHz. The kernel's 0.9 margin must suppress it.
        let source = sine(44_100, 44_100, 12_000.0, 0.5);
        let out = resample(&source, 22_050, 1).unwrap();
        let level = rms(&out.channels[0][2_000..20_000]);
        assert!(level < 0.05, "aliased energy {level} (want < 0.05)");
    }

    #[test]
    fn resample_identity_and_error_cases() {
        let source = sine(44_100, 441, 220.0, 0.4);
        let same = resample(&source, 44_100, 2).unwrap();
        assert_eq!(same.channels, source.channels);

        let bad = AudioBuffer::new(0, vec![vec![0.0; 8]]);
        assert!(resample(&bad, 44_100, 1).is_err());
        assert!(resample(&source, 0, 1).is_err());
        assert!(resample(&source, 44_100, 0).is_err());
    }

    #[test]
    fn decode_local_file_round_trips_a_wav() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tone.wav");
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 44_100,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer =
            hound::WavWriter::new(std::fs::File::create(&path).unwrap(), spec).unwrap();
        for i in 0..4_410 {
            let s = (TAU * 440.0 * i as f32 / 44_100.0).sin() * 0.25;
            writer
                .write_sample((s * f32::from(i16::MAX)) as i16)
                .unwrap();
            writer
                .write_sample((-s * f32::from(i16::MAX)) as i16)
                .unwrap();
        }
        writer.finalize().unwrap();

        let decoded = decode_local_file(&path).unwrap();
        assert_eq!(decoded.sample_rate, 44_100);
        assert_eq!(decoded.frames(), 4_410);
        assert!(rms(&decoded.channels[0]) > 0.05);

        let wrong = dir.path().join("notes.txt");
        std::fs::write(&wrong, b"hello").unwrap();
        let err = decode_local_file(&wrong).unwrap_err().to_string();
        assert!(err.contains("unsupported audio file"), "{err}");
    }

    #[test]
    fn read_tail_is_unicode_safe_and_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("stderr.log");
        // A multibyte character exactly at the byte boundary must not panic.
        let text = format!("{}é{}", "a".repeat(399), "b".repeat(399));
        std::fs::write(&path, text.as_bytes()).unwrap();
        let tail = read_tail(&path, 400);
        assert!(!tail.is_empty());
        assert!(
            tail.chars().count() <= 400,
            "{} chars",
            tail.chars().count()
        );
        assert!(tail.ends_with('b'));

        // Invalid UTF-8 is lossy-decoded rather than rejected.
        std::fs::write(&path, [0xff, 0xfe, b'o', b'k']).unwrap();
        let tail = read_tail(&path, 400);
        assert!(tail.contains("ok"), "{tail:?}");
    }

    #[cfg(unix)]
    #[test]
    fn unix_executable_bit_is_required() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let plain = dir.path().join("plain");
        std::fs::write(&plain, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&plain, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!is_executable(&plain));
        std::fs::set_permissions(&plain, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(is_executable(&plain));
    }

    #[test]
    fn overlong_local_file_is_rejected_by_duration_before_decode() {
        // A WAV header claiming 20 minutes at 8 kHz (with almost no audio
        // data behind it): the pipeline limit must reject it from the
        // header alone, instead of fully decoding it first and only then
        // reporting the duration (or a misleading decode error).
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("long.wav");
        let sample_rate: u32 = 8_000;
        let frames: u64 = 20 * 60 * u64::from(sample_rate);
        let data_bytes = frames * 2; // mono 16-bit
        let mut bytes: Vec<u8> = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&((36 + data_bytes) as u32).to_le_bytes());
        bytes.extend_from_slice(b"WAVE");
        bytes.extend_from_slice(b"fmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes()); // PCM
        bytes.extend_from_slice(&1u16.to_le_bytes()); // mono
        bytes.extend_from_slice(&sample_rate.to_le_bytes());
        bytes.extend_from_slice(&(sample_rate * 2).to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&(data_bytes as u32).to_le_bytes());
        bytes.extend_from_slice(&[0u8; 64]); // header claims far more than this
        std::fs::write(&path, &bytes).unwrap();

        let cancel = AtomicBool::new(false);
        let err = load_audio(&AudioSource::File(path), &cancel, &|_| {})
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("minutes long"),
            "overlong file rejected by duration before decode, got: {err}"
        );
    }

    #[test]
    fn duration_probe_output_parses_numbers_only() {
        assert_eq!(parse_duration_probe("754\n"), Some(754.0));
        assert_eq!(parse_duration_probe(" 754.5 "), Some(754.5));
        assert_eq!(parse_duration_probe("NA"), None);
        assert_eq!(parse_duration_probe(""), None);
        assert_eq!(parse_duration_probe("-3"), None);
        assert_eq!(parse_duration_probe("1e999"), None);
    }

    #[test]
    fn missing_executable_lookup_and_youtube_tool_errors_are_actionable() {
        assert!(find_executable("overdaw-definitely-not-a-real-tool-xyz").is_none());
        let cancel = AtomicBool::new(false);
        let err = download_youtube("not a url", &cancel, &|_| {})
            .unwrap_err()
            .to_string();
        assert!(err.contains("YouTube URL"), "{err}");
        let err = download_youtube("ftp://example.com/x", &cancel, &|_| {})
            .unwrap_err()
            .to_string();
        assert!(err.contains("not a URL"), "{err}");
        if find_executable("yt-dlp").is_none() {
            let err = download_youtube("https://www.youtube.com/watch?v=abc", &cancel, &|_| {})
                .unwrap_err()
                .to_string();
            assert!(err.contains("yt-dlp not found"), "{err}");
            assert!(err.contains("install"), "{err}");
        }
    }
}
