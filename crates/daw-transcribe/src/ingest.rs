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
use std::time::{Duration, Instant};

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

/// Wall-clock bound for the metadata probe. yt-dlp's `--socket-timeout`
/// only bounds single socket operations; retries, redirects and extractor
/// work can still run far longer, and the probe must never stall an
/// import indefinitely.
pub(crate) const PROBE_TIMEOUT: Duration = Duration::from_secs(30);

/// Fetches a URL's duration from yt-dlp metadata without downloading any
/// media. Best-effort: an unknown duration, a tool error or the
/// [`PROBE_TIMEOUT`] returns `Ok(None)` and the caller proceeds, bounded by
/// the ffmpeg `-t` backstop. Cancellation kills the probe at once and is
/// reported as `Err(Cancelled)`.
fn probe_youtube_duration(yt_dlp: &Path, url: &str, cancel: &AtomicBool) -> Result<Option<f64>> {
    let mut cmd = Command::new(yt_dlp);
    cmd.args([
        "--skip-download",
        "--no-playlist",
        "--ignore-config",
        "--no-warnings",
        "--socket-timeout",
        "15",
        "--print",
        "%(duration)s",
    ])
    .arg("--")
    .arg(url);
    Ok(
        run_probe(&mut cmd, cancel, PROBE_TIMEOUT)?
            .and_then(|stdout| parse_duration_probe(&stdout)),
    )
}

/// Runs a short metadata command, polling for cancellation and a wall-clock
/// `timeout`. Returns its standard output on success, `Ok(None)` when it
/// failed, could not start, or timed out (killed), and `Err(Cancelled)`
/// when `cancel` was raised (killed too). Output goes to a temporary file
/// rather than a pipe, so a chatty tool can never block on a full pipe
/// while being polled.
pub(crate) fn run_probe(
    cmd: &mut Command,
    cancel: &AtomicBool,
    timeout: Duration,
) -> Result<Option<String>> {
    let Ok(mut stdout) = tempfile::tempfile() else {
        return Ok(None);
    };
    let Ok(handle) = stdout.try_clone() else {
        return Ok(None);
    };
    configure_child(cmd);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::from(handle))
        .stderr(Stdio::null());
    let Ok(mut child) = cmd.spawn() else {
        return Ok(None);
    };
    let started = std::time::Instant::now();
    loop {
        if check_cancelled(cancel).is_err() {
            stop_import_child(&mut child);
            return Err(AudioToMidiError::Cancelled);
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return Ok(None);
                }
                use std::io::Seek;
                let mut text = String::new();
                let _ = stdout.seek(std::io::SeekFrom::Start(0));
                let _ = stdout.read_to_string(&mut text);
                return Ok(Some(text));
            }
            Ok(None) if started.elapsed() >= timeout => {
                stop_import_child(&mut child);
                return Ok(None);
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => {
                stop_import_child(&mut child);
                return Ok(None);
            }
        }
    }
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
/// decoder ([`daw_engine::decode_audio_file`]) into an [`AudioBuffer`].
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
    let decoded = daw_engine::decode_audio_file(path)
        .map_err(|err| msg(format!("could not decode {}: {err}", path.display())))?;
    let frames = decoded.frame_count();
    Ok(AudioBuffer::new(
        decoded.sample_rate,
        vec![
            decoded.left_slice()[..frames].to_vec(),
            decoded.right_slice()[..frames].to_vec(),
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
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let _ = cmd;
}

fn stop_import_child(child: &mut Child) {
    // yt-dlp can have its own ffmpeg child writing in the job's temp dir.
    // Terminate that child too before the caller drops the temp directory.
    #[cfg(unix)]
    {
        let _ = Command::new("/bin/kill")
            .args(["-KILL", "--", &format!("-{}", child.id())])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(windows)]
    {
        let mut tree = Command::new("taskkill");
        configure_child(&mut tree);
        let _ = tree
            .args(["/PID", &child.id().to_string(), "/T", "/F"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

const IMPORT_IDLE_LIMIT: Duration = Duration::from_secs(5 * 60);

/// Count media output in the private per-job directory, including partial
/// downloads and the extracted audio. Log lines and network retries are not
/// evidence of forward progress. No maximum total runtime for a healthy job.
fn media_bytes(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().extension().is_none_or(|ext| ext != "log"))
        .filter_map(|entry| entry.metadata().ok().filter(|m| m.is_file()))
        .fold(0, |n, meta| n.saturating_add(meta.len()))
}

struct ImportWatchdog {
    last: Instant,
    bytes: u64,
}

impl ImportWatchdog {
    fn stalled(&mut self, now: Instant, bytes: u64, limit: Duration) -> bool {
        // A postprocessor can remove its input when switching formats;
        // allow a new output to start smaller than the last stage.
        if bytes != self.bytes {
            self.bytes = bytes;
            self.last = now;
        }
        now.saturating_duration_since(self.last) >= limit
    }
}

/// Runs `cmd`, polling so cooperative cancellation can kill it. Standard
/// error is captured to `stderr_path` and folded into the error message on
/// failure. Errors name the tool so missing installs are obvious.
pub(crate) fn run_checked(
    cmd: &mut Command,
    tool: &str,
    install_hint: &str,
    stderr_path: &Path,
    cancel: &AtomicBool,
) -> Result<()> {
    run_checked_with_idle(
        cmd,
        tool,
        install_hint,
        stderr_path,
        cancel,
        IMPORT_IDLE_LIMIT,
    )
}

fn run_checked_with_idle(
    cmd: &mut Command,
    tool: &str,
    install_hint: &str,
    stderr_path: &Path,
    cancel: &AtomicBool,
    idle_limit: Duration,
) -> Result<()> {
    let work = stderr_path
        .parent()
        .ok_or_else(|| msg("missing import work folder"))?;
    let started = Instant::now();
    let mut watch = ImportWatchdog {
        last: started,
        bytes: media_bytes(work),
    };
    let mut last_poll = started;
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
            stop_import_child(&mut child);
            AudioToMidiError::Cancelled
        })?;
        match child
            .try_wait()
            .inspect_err(|_| stop_import_child(&mut child))?
        {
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
            None => {
                let now = Instant::now();
                if now.duration_since(last_poll) >= Duration::from_secs(1).min(idle_limit) {
                    last_poll = now;
                    if watch.stalled(now, media_bytes(work), idle_limit) {
                        stop_import_child(&mut child);
                        return Err(msg(format!(
                            "{tool} stopped making progress for {} seconds; the import was stopped. Check the connection or try a local audio file.",
                            idle_limit.as_secs()
                        )));
                    }
                }
                std::thread::sleep(Duration::from_millis(50));
            }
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

/// The file yt-dlp produced: anything except its log and the host's later
/// `audio.wav`/`ffmpeg.log` outputs. A WAV download is valid.
fn select_downloaded_source(dir: &Path) -> Result<PathBuf> {
    std::fs::read_dir(dir)?
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            path.is_file()
                && path.file_name().is_some_and(|name| {
                    name != "yt-dlp.log" && name != "ffmpeg.log" && name != "audio.wav"
                })
        })
        .ok_or_else(|| msg("yt-dlp finished but produced no audio file"))
}

/// Trims and checks a pasted download URL: one `http(s)://` token.
pub(crate) fn validate_download_url(url: &str) -> Result<&str> {
    let url = url.trim();
    if url.is_empty() || url.chars().any(char::is_whitespace) {
        return Err(msg("enter a YouTube URL to download"));
    }
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err(msg(format!(
            "not a URL: {url} (expected an https:// YouTube link)"
        )));
    }
    Ok(url)
}

/// Resolves `yt-dlp` and `ffmpeg` on `PATH`, with install hints when missing.
pub(crate) fn find_download_tools() -> Result<(PathBuf, PathBuf)> {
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
    Ok((yt_dlp, ffmpeg))
}

/// Downloads a YouTube URL's best audio with `yt-dlp`, then extracts a
/// 44.1 kHz stereo WAV with `ffmpeg`. Returns actionable errors when either
/// tool is missing. The temp dir is deleted when the result drops.
pub fn download_youtube(
    url: &str,
    cancel: &AtomicBool,
    progress: &dyn Fn(f32),
) -> Result<DownloadedAudio> {
    let url = validate_download_url(url)?;
    let (yt_dlp, ffmpeg) = find_download_tools()?;
    check_cancelled(cancel)?;

    // Reject overlong videos from yt-dlp metadata before downloading any
    // media (a multi-hour video would otherwise write gigabytes to the
    // temp directory before the post-decode duration check could fire).
    let probed_duration = probe_youtube_duration(&yt_dlp, url, cancel)?;
    if let Some(duration_secs) = probed_duration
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
        "--ignore-config",
        "--no-warnings",
        "--retries",
        "10",
        "--fragment-retries",
        "10",
        "--extractor-retries",
        "5",
        "--socket-timeout",
        "15",
        "--max-filesize",
        "300M",
        "-f",
        "bestaudio[abr>=128]/bestaudio[ext=m4a]/bestaudio/best[height<=720]",
        "-o",
    ])
    .arg(&template)
    .arg("--")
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

    let raw = select_downloaded_source(dir.path())?;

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
            "-map",
            "0:a:0",
            "-ac",
            "2",
            "-ar",
            SEPARATION_SAMPLE_RATE.to_string().as_str(),
            "-c:a",
            "pcm_s16le",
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
    // Never silently truncate: when the duration probe failed and ffmpeg's
    // `-t` cap produced an exactly-at-limit file, the source was almost
    // certainly longer than the cap — report it instead of importing a
    // plausible-looking 15-minute prefix.
    if probed_duration.is_none() {
        let wav_bytes = std::fs::metadata(&wav).map_or(0, |m| m.len());
        let est_frames = wav_bytes.saturating_sub(44) / 4;
        let cap_frames = (MAX_PIPELINE_DURATION_SECS as usize).saturating_sub(2)
            * SEPARATION_SAMPLE_RATE as usize;
        if est_frames >= cap_frames as u64 {
            return Err(msg(format!(
                "audio exceeded the {:.0}-minute pipeline limit and was \
                 truncated (its duration could not be probed) — choose a \
                 shorter source",
                MAX_PIPELINE_DURATION_SECS / 60.0
            )));
        }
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
    if buffer.sample_rate == target_rate {
        return Ok(AudioBuffer::new(
            target_rate,
            remix_channels(&buffer.channels, target_channels),
        ));
    }
    let owned;
    let remixed = if buffer.channels.len() == target_channels {
        &buffer.channels
    } else {
        owned = remix_channels(&buffer.channels, target_channels);
        &owned
    };
    let out_frames = ((buffer.frames() as f64) * f64::from(target_rate)
        / f64::from(buffer.sample_rate))
    .round() as usize;
    let mut out = Vec::with_capacity(remixed.len());
    for channel in remixed {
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
    let (sin_step, cos_step) = (std::f64::consts::PI * bandwidth).sin_cos();
    let (win_step_sin, win_step_cos) = (std::f64::consts::PI / half_width as f64).sin_cos();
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
        // Trig recurrence: tap distances step by exactly 1.0, so both the
        // sinc sine and the Hann cosine rotate by a constant angle per
        // tap instead of calling libm `sin`/`cos` for every one of the
        // ~145 taps per output sample. Phases renormalize every 32 taps
        // to bound drift over the widest kernel.
        let first_distance = start as f64 - center;
        // `sin_cos` returns (sin, cos).
        let (mut sinc_sin, mut sinc_cos) =
            (std::f64::consts::PI * bandwidth * first_distance).sin_cos();
        let (mut win_sin, mut win_cos) =
            (std::f64::consts::PI * first_distance / half_width as f64).sin_cos();
        for (offset, &sample) in input[start..=end.min(input.len() - 1)].iter().enumerate() {
            let distance = first_distance + offset as f64;
            // Hann-windowed sinc: sinc(π·B·d) · hann(d / half_width),
            // B = bandwidth above. Normalized by the weight sum below.
            let window = 0.5 + 0.5 * win_cos;
            let sinc_phase = std::f64::consts::PI * bandwidth * distance;
            let sinc = if sinc_phase.abs() < 1e-9 {
                1.0
            } else {
                sinc_sin / sinc_phase
            };
            let weight = sinc * window * bandwidth;
            sum += f64::from(sample) * weight;
            weight_sum += weight;
            // Rotate both phases one tap forward.
            let next_sinc_sin = sinc_sin * cos_step + sinc_cos * sin_step;
            let next_sinc_cos = sinc_cos * cos_step - sinc_sin * sin_step;
            sinc_sin = next_sinc_sin;
            sinc_cos = next_sinc_cos;
            let next_win_sin = win_sin * win_step_cos + win_cos * win_step_sin;
            let next_win_cos = win_cos * win_step_cos - win_sin * win_step_sin;
            win_sin = next_win_sin;
            win_cos = next_win_cos;
            if offset % 32 == 31 {
                let sinc_len = (sinc_sin * sinc_sin + sinc_cos * sinc_cos).sqrt();
                if sinc_len > 0.0 {
                    sinc_sin /= sinc_len;
                    sinc_cos /= sinc_len;
                }
                let win_len = (win_sin * win_sin + win_cos * win_cos).sqrt();
                if win_len > 0.0 {
                    win_sin /= win_len;
                    win_cos /= win_len;
                }
            }
        }
        if weight_sum.abs() > 1e-12 {
            *out_sample = (sum / weight_sum) as f32;
        }
    }
    Ok(output)
}

/// Applies one static, linked gain stage to `buffer` (same gain on every
/// channel, so the stereo image and relative stem balance are preserved):
/// boosts quiet sources toward `target_lufs` (capped at `max_boost_db`) but
/// never past `ceiling` peak. A constant gain — never per-stem, never
/// time-varying — so downstream models see the levels they were trained on
/// regardless of the uploader's mastering (quiet acoustic upload vs
/// brickwall pop). Silence passes through untouched.
fn gain_stage(
    mut buffer: AudioBuffer,
    target_lufs: Option<f32>,
    max_boost_db: f32,
    ceiling: f32,
) -> AudioBuffer {
    let peak = buffer
        .channels
        .iter()
        .flat_map(|ch| ch.iter())
        .fold(0.0_f32, |acc, &s| acc.max(s.abs()));
    if !peak.is_finite() || peak < 1e-4 {
        return buffer;
    }
    let ceiling_gain_db = (ceiling / peak).log10() * 20.0;
    // Without a loudness target this stage is ceiling-only: never boost.
    let mut gain_db = if target_lufs.is_some() {
        ceiling_gain_db
    } else {
        ceiling_gain_db.min(0.0)
    };
    if let Some(target) = target_lufs {
        let mut meter = daw_engine::loudness::LoudnessMeter::new(buffer.sample_rate);
        let left = &buffer.channels[0];
        let right = buffer.channels.get(1).unwrap_or(left);
        for (&l, &r) in left.iter().zip(right.iter()) {
            meter.push_frame(l, r);
        }
        let lufs = meter.integrated_lufs();
        if lufs.is_finite() {
            gain_db = (target - lufs).min(max_boost_db).min(ceiling_gain_db);
        }
    }
    let gain = 10.0_f32.powf(gain_db / 20.0);
    if (gain - 1.0).abs() < 1e-6 {
        return buffer;
    }
    for sample in buffer.channels.iter_mut().flatten() {
        *sample *= gain;
    }
    buffer
}

/// Prepares audio for stem separation: 44.1 kHz stereo, loudness-staged to
/// ≈−14 LUFS (boost capped at +18 dB, peak ceiling −1 dBFS) so HTDemucs
/// sees mastered-mix levels even from quiet uploads.
pub fn prepare_for_separation(buffer: &AudioBuffer) -> Result<AudioBuffer> {
    let resampled = resample(buffer, SEPARATION_SAMPLE_RATE, 2)?;
    Ok(gain_stage(resampled, Some(-14.0), 18.0, 0.89))
}

/// [`prepare_for_separation`] with cooperative cancellation.
pub fn prepare_for_separation_with_cancel(
    buffer: &AudioBuffer,
    cancel: &AtomicBool,
) -> Result<AudioBuffer> {
    let resampled = resample_with_cancel(buffer, SEPARATION_SAMPLE_RATE, 2, Some(cancel))?;
    Ok(gain_stage(resampled, Some(-14.0), 18.0, 0.89))
}

/// [`prepare_for_transcription`] with cooperative cancellation. The
/// transcription stage only ceilings (never boosts): stems are already
/// gain-staged at separation, and boosting per-stem would inflate bleed in
/// absent stems.
pub fn prepare_for_transcription_with_cancel(
    buffer: &AudioBuffer,
    cancel: &AtomicBool,
) -> Result<AudioBuffer> {
    let resampled = resample_with_cancel(buffer, TRANSCRIPTION_SAMPLE_RATE, 1, Some(cancel))?;
    Ok(gain_stage(resampled, None, 0.0, 0.89))
}

/// Prepares a stem for Basic Pitch / spectral transcription: 22.05 kHz mono.
pub fn prepare_for_transcription(buffer: &AudioBuffer) -> Result<AudioBuffer> {
    let resampled = resample(buffer, TRANSCRIPTION_SAMPLE_RATE, 1)?;
    Ok(gain_stage(resampled, None, 0.0, 0.89))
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
    fn resample_channel_recurrence_matches_direct_trig() {
        // Independent oracle: the same Hann-windowed sinc computed with a
        // libm sin/cos call per tap must agree with the recurrence path.
        let input: Vec<f32> = (0..4410)
            .map(|i| {
                (TAU * 440.0 * i as f32 / 44_100.0).sin() * 0.6
                    + (TAU * 123.0 * i as f32 / 44_100.0).sin() * 0.3
            })
            .collect();
        let got = resample_channel(&input, 44_100, 22_050, 2205, None).unwrap();
        let ratio = 2.0_f64;
        let bandwidth = 0.9 / ratio;
        let half_width = (32.0 / bandwidth).ceil() as i64;
        for (out_index, &sample) in got.iter().enumerate() {
            let center = out_index as f64 * ratio;
            let start = (center - half_width as f64).ceil().max(0.0) as usize;
            let end =
                ((center + half_width as f64).floor() as usize).min(input.len().saturating_sub(1));
            let (mut sum, mut weight_sum) = (0.0_f64, 0.0_f64);
            for (offset, &value) in input[start..=end].iter().enumerate() {
                let distance = (start + offset) as f64 - center;
                let window =
                    0.5 + 0.5 * (std::f64::consts::PI * distance / half_width as f64).cos();
                let phase = std::f64::consts::PI * bandwidth * distance;
                let sinc = if phase.abs() < 1e-9 {
                    1.0
                } else {
                    phase.sin() / phase
                };
                let weight = sinc * window * bandwidth;
                sum += f64::from(value) * weight;
                weight_sum += weight;
            }
            let expected = (sum / weight_sum) as f32;
            assert!(
                (sample - expected).abs() < 1e-4,
                "output {out_index}: recurrence {sample} vs direct {expected}"
            );
        }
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
    fn youtube_download_selection_accepts_a_wav_source() {
        // Audit #29c: every `.wav` was skipped as if it were our own ffmpeg
        // output, so a WAV download looked like "no audio file".
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("yt-dlp.log"), b"log").unwrap();
        std::fs::write(dir.path().join("source.wav"), b"RIFF").unwrap();
        let selected = super::select_downloaded_source(dir.path()).unwrap();
        assert_eq!(selected.file_name().unwrap(), "source.wav");
        // The host's own outputs are still skipped.
        std::fs::write(dir.path().join("audio.wav"), b"RIFF").unwrap();
        std::fs::write(dir.path().join("ffmpeg.log"), b"log").unwrap();
        let selected = super::select_downloaded_source(dir.path()).unwrap();
        assert_eq!(selected.file_name().unwrap(), "source.wav");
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
    fn separation_prep_boosts_quiet_audio_and_ceilings_loud_audio() {
        let peak_of = |buf: &AudioBuffer| {
            buf.channels
                .iter()
                .flat_map(|ch| ch.iter())
                .fold(0.0_f32, |acc, &s| acc.max(s.abs()))
        };
        // Quiet (0.01 peak) stereo sine: boosted toward -14 LUFS, ceilinged.
        let quiet = sine(44_100, 44_100 * 2, 440.0, 0.01);
        let quiet_prep = prepare_for_separation(&quiet).unwrap();
        let quiet_peak = peak_of(&quiet_prep);
        assert!(
            quiet_peak > 0.05 && quiet_peak <= 0.89,
            "quiet boosted into a sane range, got {quiet_peak}"
        );
        // Hot float sine (2.0 peak): ceilinged to <= 0.89.
        let hot = sine(44_100, 44_100, 440.0, 2.0);
        let hot_prep = prepare_for_separation(&hot).unwrap();
        assert!(
            peak_of(&hot_prep) <= 0.89 + 1e-4,
            "hot ceilinged, got {}",
            peak_of(&hot_prep)
        );
        // Transcription prep never boosts: quiet stays quiet, hot ceilings.
        let quiet_mono = prepare_for_transcription(&quiet).unwrap();
        assert!(
            peak_of(&quiet_mono) < 0.02,
            "no boost in transcription prep"
        );
        let hot_mono = prepare_for_transcription(&hot).unwrap();
        assert!(peak_of(&hot_mono) <= 0.89 + 1e-4, "transcription ceilinged");
        // Silence passes through without NaN/gain explosion.
        let silent = sine(44_100, 4_410, 440.0, 0.0);
        let silent_prep = prepare_for_separation(&silent).unwrap();
        assert_eq!(peak_of(&silent_prep), 0.0);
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

    /// A command that runs for ~20 s on every platform.
    fn long_running() -> Command {
        #[cfg(windows)]
        {
            let mut cmd = Command::new("ping");
            cmd.args(["-n", "21", "127.0.0.1"]);
            cmd
        }
        #[cfg(not(windows))]
        {
            let mut cmd = Command::new("sleep");
            cmd.arg("20");
            cmd
        }
    }

    #[test]
    fn media_watch_ignores_log_chatter_and_allows_long_active_jobs() {
        let dir = tempfile::tempdir().unwrap();
        let media = dir.path().join("source.opus.part");
        let log = dir.path().join("yt-dlp.log");
        let start = Instant::now();
        let limit = Duration::from_secs(300);
        let mut watch = ImportWatchdog {
            last: start,
            bytes: 0,
        };
        for n in 1..=4 {
            std::fs::write(&media, vec![1; n as usize]).unwrap();
            assert!(!watch.stalled(
                start + Duration::from_secs(n * 200),
                media_bytes(dir.path()),
                limit
            ));
        }
        std::fs::write(&log, b"still retrying").unwrap();
        assert!(watch.stalled(
            start + Duration::from_secs(1100),
            media_bytes(dir.path()),
            limit
        ));
    }

    #[test]
    fn stalled_import_child_returns_an_actionable_error_without_cancellation() {
        let dir = tempfile::tempdir().unwrap();
        let now = Instant::now();
        let err = run_checked_with_idle(
            &mut long_running(),
            "test encoder",
            "",
            &dir.path().join("ffmpeg.log"),
            &AtomicBool::new(false),
            Duration::from_millis(200),
        )
        .unwrap_err();
        assert!(err.to_string().contains("stopped making progress"), "{err}");
        assert!(now.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn metadata_probe_is_bounded_by_a_wall_clock_timeout() {
        let cancel = AtomicBool::new(false);
        let started = std::time::Instant::now();
        let out = run_probe(&mut long_running(), &cancel, Duration::from_millis(300)).unwrap();
        assert_eq!(out, None, "timed-out probe is treated as unknown");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "killed, not waited out"
        );
    }

    #[test]
    fn metadata_probe_stops_immediately_when_cancelled() {
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let flag = std::sync::Arc::clone(&cancel);
        let canceller = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            flag.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        let started = std::time::Instant::now();
        let out = run_probe(&mut long_running(), &cancel, Duration::from_secs(60));
        canceller.join().unwrap();
        assert!(matches!(out, Err(AudioToMidiError::Cancelled)));
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn metadata_probe_returns_stdout_and_ignores_missing_tools() {
        let cancel = AtomicBool::new(false);
        #[cfg(windows)]
        let mut cmd = {
            let mut cmd = Command::new("cmd");
            cmd.args(["/C", "echo 212.5"]);
            cmd
        };
        #[cfg(not(windows))]
        let mut cmd = {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", "echo 212.5"]);
            cmd
        };
        let out = run_probe(&mut cmd, &cancel, Duration::from_secs(10)).unwrap();
        assert_eq!(out.as_deref().and_then(parse_duration_probe), Some(212.5));
        let mut missing = Command::new("definitely-not-a-real-tool-overdaw");
        assert_eq!(
            run_probe(&mut missing, &cancel, Duration::from_secs(1)).unwrap(),
            None
        );
    }
}
