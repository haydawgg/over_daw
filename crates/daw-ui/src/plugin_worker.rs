use daw_core::Project;
use daw_engine::{
    ClapHostError, DiscoveredClapPlugin, ExportConfig, ExportError, ExportMetadata, ExportOptions,
    ExportSummary,
};
use daw_mcp::analysis::outside::{OutsideRenderer, Tap, render_in_process as render_check};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Deserialize, Serialize)]
struct Render {
    project: Project,
    path: PathBuf,
    origin: Option<PathBuf>,
    config: ExportConfig,
    overwrite: bool,
    allow_missing_media: bool,
    #[serde(default)]
    track_id: Option<u64>,
    /// Stem mode: render each `(track_id, destination)` to its own file.
    #[serde(default)]
    stems: Option<Vec<(u64, PathBuf)>>,
    /// Only these stems existed when the user approved replacement. Never
    /// treat the master-mix overwrite flag as permission for an entire batch.
    #[serde(default)]
    approved_stems: BTreeSet<PathBuf>,
    #[serde(default)]
    metadata: ExportMetadata,
    /// File whose appearance requests cooperative cancellation inside the
    /// worker (so a running ffmpeg grandchild is killed, not orphaned).
    #[serde(default)]
    cancel_path: Option<PathBuf>,
    /// A render for Check song: measured, never kept, and always second to
    /// live playback. It replaces `track_id` and `stems`.
    #[serde(default)]
    check: Option<Tap>,
}

#[derive(Deserialize, Serialize)]
enum RenderResult {
    Finished(ExportSummary),
    Missing(Vec<daw_engine::MissingMedia>),
    MissingPluginMedia {
        track_id: u64,
        plugin_id: String,
        reason: String,
    },
    Failed(String),
    /// Cooperative cancellation: the worker exited through the normal
    /// cancel path, which the parent must show as a cancellation (not a
    /// red failure toast).
    Cancelled,
    /// Check renders only: the plug-in that ended the render, and whether it
    /// had started.
    PluginFailed {
        track_id: u64,
        plugin_id: String,
        started: bool,
        reason: String,
    },
    /// Check renders only.
    LatencyChanged,
}

/// How long a plug-in bundle may take to be scanned before it counts as hung.
const SCAN_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a render may go without reporting progress before it counts as hung.
/// The clock starts at launch, so a hang during startup/setup times out too.
const EXPORT_IDLE_TIMEOUT: Duration = Duration::from_secs(120);

/// How long an isolated plug-in may work on one block (at most 1024 frames)
/// of a check before it counts as hung. Live, it has about 20 ms.
const CHECK_BLOCK_LIMIT: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 20 });

/// Tracks the last observed render progress and reports when it has stalled.
/// Progress only counts when it *advances*: repeating the same value does not
/// reset the idle clock, so a wedged render still times out.
struct IdleWatchdog {
    idle: Duration,
    last_advance: Instant,
    /// (written, total, rendered) — `rendered` advances through pre-roll
    /// phases where written is still zero, so slow renders don't time out.
    last_seen: Option<(u64, u64, u64)>,
}

impl IdleWatchdog {
    fn new(idle: Duration) -> Self {
        Self {
            idle,
            last_advance: Instant::now(),
            last_seen: None,
        }
    }

    /// Records what the heartbeat currently says; returns `true` when the
    /// render has been idle for at least the configured duration.
    fn observe(&mut self, now: Instant, seen: Option<(u64, u64, u64)>) -> bool {
        if seen.is_some() && seen != self.last_seen {
            self.last_seen = seen;
            self.last_advance = now;
        }
        now.duration_since(self.last_advance) >= self.idle
    }
}

fn parse_progress(text: &str) -> Option<(u64, u64, u64)> {
    let mut parts = text.trim().split('/');
    let done: u64 = parts.next()?.trim().parse().ok()?;
    let total: u64 = parts.next()?.trim().parse().ok()?;
    // Older workers wrote only done/total; rendered then defaults to done.
    let rendered: u64 = parts
        .next()
        .and_then(|part| part.trim().parse().ok())
        .unwrap_or(done);
    Some((done, total, rendered))
}

#[cfg(unix)]
fn configure_worker_group(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    command.process_group(0);
}

#[cfg(not(unix))]
fn configure_worker_group(_command: &mut Command) {}

/// `kill` for the process group led by `leader`.
///
/// The `--` is what makes this safe. Without it, procps `kill` (Debian and
/// Ubuntu) reads `-1234` as an option and keeps only its first digit, so the
/// signal goes to `-1`: every process the user owns.
#[cfg(unix)]
fn signal_group(signal: &str, leader: u32) -> Command {
    let mut command = Command::new("kill");
    command
        .args([&format!("-{signal}"), "--", &format!("-{leader}")])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    command
}

/// Kills a worker and every child it spawned (e.g. ffmpeg). On Unix the
/// worker is started in its own process group; on Windows taskkill /T walks
/// the tree. Falls back to killing the worker process itself.
fn kill_worker_tree(process: &mut std::process::Child) {
    #[cfg(unix)]
    {
        let _ = signal_group("KILL", process.id()).status();
    }
    #[cfg(windows)]
    {
        let pid = process.id().to_string();
        let _ = Command::new("taskkill")
            .args(["/PID", &pid, "/T", "/F"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    let _ = process.kill();
    let _ = process.wait();
}

#[allow(clippy::too_many_arguments)]
fn child(
    mode: &str,
    input: &Path,
    output: &Path,
    progress: Option<&Path>,
    timeout: Option<Duration>,
    idle_timeout: Option<Duration>,
    progress_out: Option<(&std::sync::atomic::AtomicU64, &std::sync::atomic::AtomicU64)>,
    cancel: Option<&AtomicBool>,
    cancel_file: Option<&Path>,
) -> io::Result<()> {
    let mut command = Command::new(std::env::current_exe()?);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    command.arg(mode).arg(input).arg(output);
    if let Some(progress) = progress {
        command.arg(progress);
    }
    supervise_worker(
        command,
        progress,
        timeout,
        idle_timeout,
        progress_out,
        &|| cancel.is_some_and(|cancel| cancel.load(Ordering::Relaxed)),
        cancel_file,
    )
}

fn supervise_worker(
    mut command: Command,
    progress: Option<&Path>,
    timeout: Option<Duration>,
    idle_timeout: Option<Duration>,
    progress_out: Option<(&AtomicU64, &AtomicU64)>,
    cancelled: &dyn Fn() -> bool,
    cancel_file: Option<&Path>,
) -> io::Result<()> {
    configure_worker_group(&mut command);
    let mut process = command.spawn()?;
    let deadline = timeout.map(|timeout| Instant::now() + timeout);
    let mut watchdog = idle_timeout.map(IdleWatchdog::new);
    let mut last_read = Instant::now() - Duration::from_secs(1);
    // With a cancel file, first ask the worker to stop cooperatively (it
    // kills its own ffmpeg child and cleans up); only force-kill if it
    // does not exit within the grace period.
    let mut cancel_requested_at: Option<Instant> = None;
    let status = loop {
        if let Some(status) = process.try_wait()? {
            break status;
        }
        if cancelled() {
            let force_kill = match (cancel_file, cancel_requested_at) {
                (Some(path), None) => {
                    let _ = fs::write(path, b"cancel");
                    cancel_requested_at = Some(Instant::now());
                    false
                }
                (Some(_), Some(requested)) => requested.elapsed() >= Duration::from_secs(3),
                (None, _) => true,
            };
            if force_kill {
                kill_worker_tree(&mut process);
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "Export cancelled",
                ));
            }
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            kill_worker_tree(&mut process);
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Plugin worker did not finish in time",
            ));
        }
        if let (Some(watchdog), Some(progress_path)) = (&mut watchdog, progress)
            && last_read.elapsed() >= Duration::from_millis(100)
        {
            last_read = Instant::now();
            // Transient read errors (atomic replace on Windows) are ignored:
            // the next poll sees the new contents then.
            let seen = fs::read_to_string(progress_path)
                .ok()
                .and_then(|text| parse_progress(&text));
            if let (Some((done, total, _rendered)), Some((out_done, out_total))) =
                (seen, progress_out)
            {
                out_done.store(done, Ordering::Relaxed);
                out_total.store(total, Ordering::Relaxed);
            }
            if watchdog.observe(Instant::now(), seen) {
                kill_worker_tree(&mut process);
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!(
                        "Export stalled: no progress for {} seconds",
                        watchdog.idle.as_secs()
                    ),
                ));
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "Plugin worker exited with {status}"
        )))
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct McpBounce {
    pub project: Project,
    pub origin: Option<PathBuf>,
    pub args: serde_json::Map<String, serde_json::Value>,
}

// Supervise the entire job (including every stem). A native plug-in can hang
// in setup or processing before the render loop can observe cancellation.
const MCP_WORKER_TIMEOUT: Duration = Duration::from_secs(55);
// Protected comparisons allow excerpts up to 120 s (MAX_COMPARISON_SECS).
const COMPARE_WORKER_TIMEOUT: Duration = Duration::from_secs(150);

fn worker_timeout_for(mode: &str) -> Duration {
    if mode == "--mcp-compare" {
        COMPARE_WORKER_TIMEOUT
    } else {
        MCP_WORKER_TIMEOUT
    }
}

pub(crate) fn mcp_bounce(job: McpBounce) -> Result<serde_json::Value, String> {
    mcp_bounce_controlled(job, None)
}

pub(crate) fn mcp_bounce_controlled(
    job: McpBounce,
    cancel: Option<&AtomicBool>,
) -> Result<serde_json::Value, String> {
    supervised_bounce(job, cancel, "--mcp-bounce")
}

// Only the desktop audition worker can request the private two-output render.
pub(crate) fn comparison_bounce(
    job: McpBounce,
    cancel: &AtomicBool,
) -> Result<serde_json::Value, String> {
    supervised_bounce(job, Some(cancel), "--mcp-compare")
}

fn supervised_bounce(
    job: McpBounce,
    cancel: Option<&AtomicBool>,
    mode: &str,
) -> Result<serde_json::Value, String> {
    let workspace =
        daw_mcp::analysis::bounce_workspace(&job.project, job.origin.as_deref(), &job.args)?;
    fn run(
        job: McpBounce,
        workspace: &Path,
        mode: &str,
        cancel: Option<&AtomicBool>,
    ) -> io::Result<Result<serde_json::Value, String>> {
        let dir = tempfile::tempdir()?;
        let input = dir.path().join("bounce.json");
        let output = dir.path().join("result.json");
        serde_json::to_writer(fs::File::create(&input)?, &job)?;
        drop(job);
        child(
            mode,
            &input,
            &output,
            Some(workspace),
            Some(worker_timeout_for(mode)),
            None,
            None,
            cancel,
            None,
        )?;
        Ok(serde_json::from_reader(fs::File::open(output)?)?)
    }
    run(job, workspace.path(), mode, cancel)
        .map_err(|err| format!("Offline bounce worker failed: {err}"))?
}

// No second plug-in instance for listening. Capture only the requested frames
// at float precision while the normal full-song exporter writes the guard WAV.
fn render_comparison_job(job: McpBounce) -> Result<serde_json::Value, String> {
    let frames: [u64; 2] =
        serde_json::from_value(job.args["capture_frames"].clone()).map_err(|e| e.to_string())?;
    let path = Path::new(
        job.args["output_path"]
            .as_str()
            .ok_or("Missing comparison output")?,
    );
    let (summary, samples) =
        daw_engine::export::export_comparison(&job.project, path, job.origin.as_deref(), frames)
            .map_err(|e| format!("Comparison render failed: {e}"))?;
    if !summary.omissions.is_empty()
        || summary.latency_capped
        || samples.len() as u64 != (frames[1] - frames[0]) * 2
    {
        return Err(
            "Incomplete comparison render. Check media, selection and plug-in latency.".into(),
        );
    }
    let file =
        fs::File::create_new(path.with_extension("preview.wav")).map_err(|e| e.to_string())?;
    let mut writer = hound::WavWriter::new(
        io::BufWriter::new(file),
        hound::WavSpec {
            channels: 2,
            sample_rate: 48000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        },
    )
    .map_err(|e| e.to_string())?;
    for &s in &samples {
        writer.write_sample(s).map_err(|e| e.to_string())?;
    }
    writer.finalize().map_err(|e| e.to_string())?;
    let (left, right) = samples
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&[l, r]| (l, r))
        .unzip();
    let audio = daw_core::DecodedAudio::from_channels(48000, left, right, Vec::new());
    let mix = daw_mcp::analysis::analyze_decoded_audio(&audio, None);
    Ok(
        serde_json::json!({"partial":false,"latency_capped":false,"captured":true,"mix":mix,"frames":summary.frames_written}),
    )
}

pub fn run_requested() -> Option<io::Result<()>> {
    run_worker(std::env::args_os().skip(1))
}

fn run_worker(mut args: impl Iterator<Item = std::ffi::OsString>) -> Option<io::Result<()>> {
    let mode = args.next()?;
    if mode != "--scan-clap"
        && mode != "--render-wav"
        && mode != "--probe-clap"
        && mode != "--mcp-bounce"
        && mode != "--mcp-compare"
    {
        return None;
    }
    Some((|| {
        let input = PathBuf::from(
            args.next()
                .ok_or_else(|| io::Error::other("Missing worker input"))?,
        );
        let output = args
            .next()
            .ok_or_else(|| io::Error::other("Missing worker output"))?;
        let progress_path = args.next().map(PathBuf::from);
        let bytes = if mode == "--scan-clap" {
            let plugins = daw_engine::clap_host::scan_clap_plugins_in_checked(&[input])
                .map_err(|err| io::Error::other(err.to_string()))?;
            serde_json::to_vec(&plugins)?
        } else if mode == "--mcp-bounce" || mode == "--mcp-compare" {
            // The worker must also stop if the desktop exits during a hung plug-in call.
            let timeout = worker_timeout_for(&mode.to_string_lossy());
            std::thread::spawn(move || {
                std::thread::sleep(timeout + Duration::from_secs(5));
                std::process::exit(3);
            });
            let job: McpBounce = serde_json::from_reader(fs::File::open(input)?)?;
            let workspace =
                progress_path.ok_or_else(|| io::Error::other("Missing bounce directory"))?;
            if mode == "--mcp-compare" {
                serde_json::to_vec(&render_comparison_job(job))?
            } else {
                serde_json::to_vec(&daw_mcp::analysis::bounce_in_worker(
                    &job.project,
                    job.origin.as_deref(),
                    &job.args,
                    &workspace,
                ))?
            }
        } else if mode == "--probe-clap" {
            // Hard stop: a hung plug-in must never outlive the check, even
            // when the app that started it has already quit (the parent's
            // own timeout only runs while the parent does). A thread can end
            // the process while the main thread is stuck inside the plug-in.
            std::thread::spawn(|| {
                std::thread::sleep(PROBE_TIMEOUT + Duration::from_secs(5));
                std::process::exit(3);
            });
            let job: ProbeJob = serde_json::from_reader(fs::File::open(input)?)?;
            let result = run_probe(&job);
            serde_json::to_vec(&ProbeReport {
                error: result.err(),
            })?
        } else {
            let job: Render = serde_json::from_reader(fs::File::open(&input)?)?;
            if job.check.is_some() {
                // Before the first thread starts, so that all of them follow.
                daw_engine::background::lower_priority();
                daw_engine::child_host::limit_offline_blocks(CHECK_BLOCK_LIMIT);
                end_with_parent(input.parent().map(Path::to_owned))?;
            }
            // A heartbeat thread republishes the render counters to the
            // progress file (atomically) whenever they change, so the parent
            // can tell a slow render from a wedged one.
            let progress_done = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
            let progress_total = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
            let progress_rendered = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
            let finished = std::sync::Arc::new(AtomicBool::new(false));
            let heartbeat = progress_path.as_ref().map(|path| {
                let path = path.clone();
                let done = std::sync::Arc::clone(&progress_done);
                let total = std::sync::Arc::clone(&progress_total);
                let rendered = std::sync::Arc::clone(&progress_rendered);
                let finished = std::sync::Arc::clone(&finished);
                std::thread::spawn(move || {
                    let mut last_written: Option<(u64, u64, u64)> = None;
                    loop {
                        let stopping = finished.load(Ordering::Acquire);
                        let total_now = total.load(Ordering::Relaxed);
                        let seen = (
                            done.load(Ordering::Relaxed),
                            total_now,
                            rendered.load(Ordering::Relaxed),
                        );
                        if (total_now > 0 || seen.2 > 0) && Some(seen) != last_written {
                            let text = format!("{}/{}/{}", seen.0, seen.1, seen.2);
                            if daw_core::file_io::write_atomically(&path, text.as_bytes(), true)
                                .is_ok()
                            {
                                last_written = Some(seen);
                            }
                        }
                        if stopping {
                            break;
                        }
                        std::thread::park_timeout(Duration::from_millis(100));
                    }
                })
            });
            // Cooperative cancellation from the parent: a watcher thread
            // turns the cancel file into the flag ExportOptions polls, so
            // a running ffmpeg is killed inside this worker instead of
            // being orphaned when the parent kills us.
            let job_cancel = std::sync::Arc::new(AtomicBool::new(false));
            if let Some(cancel_path) = &job.cancel_path {
                let flag = std::sync::Arc::clone(&job_cancel);
                let path = cancel_path.clone();
                std::thread::spawn(move || {
                    while !flag.load(Ordering::Relaxed) {
                        if path.exists() {
                            flag.store(true, Ordering::Relaxed);
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(25));
                    }
                });
            }
            let options = ExportOptions {
                overwrite: job.overwrite,
                allow_missing_media: job.allow_missing_media,
                project_path: job.origin.as_deref(),
                progress_done: Some(&progress_done),
                progress_total: Some(&progress_total),
                progress_rendered: Some(&progress_rendered),
                cancel: Some(&job_cancel),
                metadata: Some(&job.metadata),
            };
            let rendered = if let Some(stems) = job.stems.clone() {
                // Stems: render each track to its own file, publishing
                // cumulative progress across the whole set.
                let rate = job.config.sample_rate.clamp(8_000, 192_000);
                let tempo = job.project.tempo_map();
                let tail_secs = if job.config.tail_secs.is_finite() {
                    job.config.tail_secs.clamp(0.0, 10.0)
                } else {
                    0.0
                };
                let tail_frames = (f64::from(tail_secs) * f64::from(rate)).round() as u64;
                // Total from each stem's own bounds (a group stem includes
                // its members), not the full project's — otherwise the
                // percentage stalls below 100% for subset stem exports.
                let total_frames: u64 = stems
                    .iter()
                    .map(|(track_id, _)| {
                        let mut single = job.project.clone();
                        let group_selected = single
                            .tracks
                            .iter()
                            .find(|track| track.id == *track_id)
                            .is_some_and(|track| track.is_group());
                        single.tracks.retain(|track| {
                            track.id == *track_id
                                || (group_selected && track.output_bus == Some(*track_id))
                        });
                        let (start_tick, end_tick) = job.config.range.bounds(&single);
                        tempo
                            .tick_to_sample(end_tick, rate)
                            .saturating_sub(tempo.tick_to_sample(start_tick, rate))
                            .saturating_add(tail_frames)
                    })
                    .sum();
                progress_total.store(total_frames, Ordering::Relaxed);
                let mut completed = 0_u64;
                let mut completed_rendered = 0_u64;
                let mut aggregate = ExportSummary {
                    frames_written: 0,
                    duration_secs: 0.0,
                    peak_amplitude: 0.0,
                    latency_capped: false,
                    omissions: vec![],
                };
                // Pre-flight collision check: without overwrite consent, fail
                // before rendering any stem rather than clobbering (or
                // half-writing) the set.
                let mut failure: Option<ExportError> = stems
                    .iter()
                    .any(|(_, path)| !job.approved_stems.contains(path) && path.exists())
                    .then_some(ExportError::DestinationExists);
                // Preflight EVERY destination (protected media/project/
                // bundles) before rendering stem 1, so a late protected
                // destination cannot leave earlier stems committed.
                if failure.is_none() {
                    for (_, path) in &stems {
                        if let Err(err) = daw_engine::export::validate_export_destination(
                            &job.project,
                            path,
                            job.origin.as_deref(),
                        ) {
                            failure = Some(err);
                            break;
                        }
                    }
                }
                // Staged renders: stems land in temp files beside their
                // destinations and are committed together only after every
                // stem succeeds. A failure/cancel leaves zero destinations.
                let staged_paths: Vec<PathBuf> = stems
                    .iter()
                    .enumerate()
                    .map(|(index, (_, path))| {
                        let mut staged = path.clone();
                        let file_name = path
                            .file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "stem".to_owned());
                        staged.set_file_name(format!(
                            ".{file_name}.stemstage-{}-{index}.tmp.{}",
                            std::process::id(),
                            job.config.effective_format().extension()
                        ));
                        staged
                    })
                    .collect();
                let cleanup_staged = |paths: &[PathBuf]| {
                    for staged in paths {
                        let _ = fs::remove_file(staged);
                    }
                };
                // Per-stem normalization would destroy stem-sum balance, so
                // stems render unnormalized (the dialog says so).
                let stem_config = ExportConfig {
                    normalize_target_lufs: None,
                    normalize_peak_ceiling_db: None,
                    ..job.config
                };
                for ((track_id, stem_path), staged_path) in stems.iter().zip(&staged_paths) {
                    let _ = stem_path;
                    if failure.is_some() {
                        break;
                    }
                    let stem_done = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
                    let stem_total = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
                    let stem_rendered = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
                    let stem_finished = std::sync::Arc::new(AtomicBool::new(false));
                    let forwarder = {
                        let done = std::sync::Arc::clone(&progress_done);
                        let stem_done = std::sync::Arc::clone(&stem_done);
                        let rendered = std::sync::Arc::clone(&progress_rendered);
                        let stem_rendered = std::sync::Arc::clone(&stem_rendered);
                        let stop = std::sync::Arc::clone(&stem_finished);
                        let base = completed;
                        let base_rendered = completed_rendered;
                        std::thread::spawn(move || {
                            while !stop.load(Ordering::Acquire) {
                                done.store(
                                    base + stem_done.load(Ordering::Relaxed),
                                    Ordering::Relaxed,
                                );
                                rendered.store(
                                    base_rendered + stem_rendered.load(Ordering::Relaxed),
                                    Ordering::Relaxed,
                                );
                                std::thread::park_timeout(Duration::from_millis(50));
                            }
                        })
                    };
                    let stem_options = ExportOptions {
                        // Staged temp file: always writable; the real
                        // destination's overwrite consent was preflighted.
                        overwrite: true,
                        allow_missing_media: job.allow_missing_media,
                        project_path: job.origin.as_deref(),
                        progress_done: Some(&stem_done),
                        progress_total: Some(&stem_total),
                        progress_rendered: Some(&stem_rendered),
                        cancel: Some(&job_cancel),
                        metadata: Some(&job.metadata),
                    };
                    let result = daw_engine::export_tracks_to_audio(
                        &job.project,
                        staged_path,
                        stem_config,
                        stem_options,
                        &[*track_id],
                    );
                    // Don't make each short stem wait for the remainder of
                    // the progress poll interval before the next can start.
                    stem_finished.store(true, Ordering::Release);
                    forwarder.thread().unpark();
                    let _ = forwarder.join();
                    match result {
                        Ok(summary) => {
                            completed += summary.frames_written;
                            progress_done.store(completed, Ordering::Relaxed);
                            completed_rendered = completed_rendered
                                .saturating_add(stem_rendered.load(Ordering::Relaxed));
                            progress_rendered.store(completed_rendered, Ordering::Relaxed);
                            aggregate.frames_written += summary.frames_written;
                            aggregate.duration_secs += summary.duration_secs;
                            aggregate.peak_amplitude =
                                aggregate.peak_amplitude.max(summary.peak_amplitude);
                            aggregate.latency_capped |= summary.latency_capped;
                            aggregate.omissions.extend(summary.omissions);
                        }
                        Err(err) => {
                            failure = Some(err);
                            break;
                        }
                    }
                }
                // Commit staged stems together (two-phase, with rollback),
                // or clean them all up.
                if failure.is_none() {
                    failure = commit_staged_stems(&staged_paths, &stems, &job.approved_stems).err();
                }
                if failure.is_some() {
                    cleanup_staged(&staged_paths);
                }
                match failure {
                    Some(err) => Err(err),
                    None => Ok(aggregate),
                }
            } else if let Some(tap) = job.check {
                render_check(&job.project, &job.path, job.config, options, tap)
            } else {
                match job.track_id {
                    Some(id) => daw_engine::export_tracks_to_audio(
                        &job.project,
                        &job.path,
                        job.config,
                        options,
                        &[id],
                    ),
                    None => daw_engine::export_project_to_audio(
                        &job.project,
                        &job.path,
                        job.config,
                        options,
                    ),
                }
            };
            finished.store(true, Ordering::Release);
            if let Some(heartbeat) = heartbeat {
                // Publish the final counters without another polling delay.
                heartbeat.thread().unpark();
                let _ = heartbeat.join();
            }
            let result = match rendered {
                Ok(summary) => RenderResult::Finished(summary),
                Err(ExportError::Cancelled) => RenderResult::Cancelled,
                Err(ExportError::MissingMedia(paths)) => RenderResult::Missing(paths),
                Err(ExportError::MissingPluginMedia {
                    track_id,
                    plugin_id,
                    reason,
                }) => RenderResult::MissingPluginMedia {
                    track_id,
                    plugin_id,
                    reason,
                },
                Err(ExportError::LatencyChanged) if job.check.is_some() => {
                    RenderResult::LatencyChanged
                }
                Err(ExportError::Clap {
                    track_id,
                    plugin_id,
                    source,
                }) if job.check.is_some() => RenderResult::PluginFailed {
                    track_id,
                    plugin_id,
                    started: matches!(source, ClapHostError::ProcessingFailed(_)),
                    // The app wraps it in the same error again.
                    reason: match source {
                        ClapHostError::ProcessingFailed(reason)
                        | ClapHostError::ActivationFailed(reason) => reason,
                        other => other.to_string(),
                    },
                },
                Err(error) => RenderResult::Failed(error.to_string()),
            };
            serde_json::to_vec(&result)?
        };
        fs::write(output, bytes)
    })())
}

#[allow(clippy::too_many_arguments)]
pub fn export(
    project: Project,
    path: PathBuf,
    origin: Option<PathBuf>,
    config: ExportConfig,
    overwrite: bool,
    allow_missing_media: bool,
    metadata: ExportMetadata,
    cancel: &AtomicBool,
    progress: Option<(&AtomicU64, &AtomicU64)>,
) -> Result<ExportSummary, ExportError> {
    run_render(
        Render {
            project,
            path,
            origin,
            config,
            overwrite,
            allow_missing_media,
            track_id: None,
            stems: None,
            approved_stems: BTreeSet::new(),
            metadata,
            cancel_path: None,
            check: None,
        },
        Some(cancel),
        progress,
    )
}

pub fn render_track(
    project: Project,
    path: PathBuf,
    origin: Option<PathBuf>,
    config: ExportConfig,
    track_id: u64,
) -> Result<ExportSummary, ExportError> {
    run_render(
        Render {
            project,
            path,
            origin,
            config,
            // The caller reserved this unique path before starting the worker.
            overwrite: true,
            allow_missing_media: false,
            track_id: Some(track_id),
            stems: None,
            approved_stems: BTreeSet::new(),
            metadata: ExportMetadata::default(),
            cancel_path: None,
            check: None,
        },
        None,
        None,
    )
}

/// Move aside only the approved collisions, then publish every stem with
/// no-replace semantics. An unapproved file may arrive at any point in a
/// long render, even when *other* stems in this job may be overwritten.
fn commit_staged_stems(
    staged_paths: &[PathBuf],
    stems: &[(u64, PathBuf)],
    approved_stems: &BTreeSet<PathBuf>,
) -> Result<(), ExportError> {
    let mut backups: Vec<(PathBuf, PathBuf)> = Vec::new();
    for (index, (_, destination)) in stems.iter().enumerate() {
        if !approved_stems.contains(destination) || !destination.exists() {
            continue;
        }
        if destination.is_dir() {
            restore_stem_backups(&backups);
            cleanup_staged_files(staged_paths);
            return Err(ExportError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("stem destination is a directory: {}", destination.display()),
            )));
        }
        let bak = unique_backup_path(destination, index);
        match fs::rename(destination, &bak) {
            Ok(()) => backups.push((destination.clone(), bak)),
            Err(err) => {
                restore_stem_backups(&backups);
                cleanup_staged_files(staged_paths);
                return Err(ExportError::Io(err));
            }
        }
    }
    let mut placed = Vec::new();
    for (staged, (_, destination)) in staged_paths.iter().zip(stems) {
        let publish = || -> io::Result<same_file::Handle> {
            let identity = same_file::Handle::from_path(staged)?;
            tempfile::TempPath::try_from_path(staged)?
                .persist_noclobber(destination)
                .map_err(|err| err.error)?;
            Ok(identity)
        };
        match publish() {
            Ok(identity) => placed.push((destination, identity)),
            Err(err) => {
                for (path, identity) in placed {
                    if same_file::Handle::from_path(path).is_ok_and(|current| current == identity) {
                        let _ = fs::remove_file(path);
                    }
                }
                restore_stem_backups(&backups);
                cleanup_staged_files(staged_paths);
                return Err(if err.kind() == io::ErrorKind::AlreadyExists {
                    ExportError::DestinationExists
                } else {
                    ExportError::Io(err)
                });
            }
        }
    }
    for (_, bak) in &backups {
        let _ = fs::remove_file(bak);
    }
    Ok(())
}

fn restore_stem_backups(backups: &[(PathBuf, PathBuf)]) {
    for (destination, bak) in backups {
        // If another writer filled the slot, preserve both its file and
        // the original backup rather than replacing either during rollback.
        if let Ok(mut backup) = tempfile::TempPath::try_from_path(bak) {
            backup.disable_cleanup(true);
            let _ = backup.persist_noclobber(destination);
        }
    }
}

fn cleanup_staged_files(paths: &[PathBuf]) {
    for path in paths {
        let _ = fs::remove_file(path);
    }
}

/// A `.<name>.stembak-<pid>-<index>.tmp` sibling path that does not exist.
fn unique_backup_path(destination: &Path, index: usize) -> PathBuf {
    let file_name = destination
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "stem".to_owned());
    let mut n = 0_u32;
    loop {
        let suffix = if n == 0 {
            String::new()
        } else {
            format!("-{n}")
        };
        let mut bak = destination.to_path_buf();
        bak.set_file_name(format!(
            ".{file_name}.stembak-{}-{index}{suffix}.tmp",
            std::process::id()
        ));
        if !bak.try_exists().unwrap_or(false) {
            return bak;
        }
        n += 1;
    }
}

/// Renders each `(track_id, destination)` stem to its own WAV in a worker.
#[allow(clippy::too_many_arguments)]
pub fn export_stems(
    project: Project,
    stems: Vec<(u64, PathBuf)>,
    origin: Option<PathBuf>,
    config: ExportConfig,
    approved_stems: BTreeSet<PathBuf>,
    allow_missing_media: bool,
    metadata: ExportMetadata,
    cancel: &AtomicBool,
    progress: Option<(&AtomicU64, &AtomicU64)>,
) -> Result<ExportSummary, ExportError> {
    let first_path = stems
        .first()
        .map(|(_, path)| path.clone())
        .unwrap_or_default();
    run_render(
        Render {
            project,
            path: first_path,
            origin,
            config,
            overwrite: false,
            approved_stems,
            allow_missing_media,
            track_id: None,
            stems: Some(stems),
            metadata,
            cancel_path: None,
            check: None,
        },
        Some(cancel),
        progress,
    )
}

fn export_artifact_dirs(job: &Render) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut push = |path: &Path| {
        let dir = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    };
    if !job.path.as_os_str().is_empty() {
        push(&job.path);
    }
    if let Some(stems) = &job.stems {
        for (_, path) in stems {
            push(path);
        }
    }
    dirs
}

/// Restores an old destination parked behind a `.<name>.stembak-*.tmp`
/// backup, or drops the backup when the new destination was already placed.
fn recover_stem_backup(backup: &Path) {
    let Some(dir) = backup.parent() else {
        return;
    };
    let Some(name) = backup.file_name().and_then(|name| name.to_str()) else {
        return;
    };
    let Some(rest) = name.strip_prefix('.') else {
        return;
    };
    let Some(marker) = rest.find(".stembak-") else {
        return;
    };
    let original = &rest[..marker];
    if original.is_empty() {
        let _ = fs::remove_file(backup);
        return;
    }
    let destination = dir.join(original);
    if destination.try_exists().unwrap_or(false) {
        let _ = fs::remove_file(backup);
    } else {
        // Keep the backup if restoring fails: it is the only copy.
        let _ = fs::rename(backup, &destination);
        if destination.try_exists().unwrap_or(false) {
            daw_core::file_io::sync_parent_dir(&destination);
        }
    }
}

/// Cleans temporary export artifacts (intermediate WAV/normalize stages,
/// staged stems) and recovers `.stembak` backups left by a worker that was
/// killed between the two phases of a stem commit.
fn cleanup_export_artifacts(dirs: &[PathBuf]) {
    for dir in dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        let mut backups = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if name.starts_with(".overdaw-export-")
                || name.starts_with(".overdaw-normalize-")
                || name.contains(".stemstage-")
            {
                let _ = fs::remove_file(&path);
            } else if name.starts_with('.') && name.contains(".stembak-") {
                backups.push(path);
            }
        }
        for backup in backups {
            recover_stem_backup(&backup);
        }
    }
}

fn run_render(
    mut job: Render,
    cancel: Option<&AtomicBool>,
    progress: Option<(&AtomicU64, &AtomicU64)>,
) -> Result<ExportSummary, ExportError> {
    let dir = tempfile::tempdir()?;
    let input = dir.path().join("render.json");
    let output = dir.path().join("result.json");
    let progress_path = dir.path().join("progress.txt");
    let cancel_file = dir.path().join("cancel.flag");
    if cancel.is_some() {
        job.cancel_path = Some(cancel_file.clone());
    }
    let artifact_dirs = export_artifact_dirs(&job);
    // Clean leftovers from a previously killed export before starting.
    cleanup_export_artifacts(&artifact_dirs);
    serde_json::to_writer(fs::File::create(&input)?, &job).map_err(io::Error::other)?;
    let child_result = child(
        "--render-wav",
        &input,
        &output,
        Some(&progress_path),
        None,
        Some(EXPORT_IDLE_TIMEOUT),
        progress,
        cancel,
        job.cancel_path.as_deref(),
    );
    if child_result.is_err() {
        // A timed-out/cancelled worker may have been force-killed before its
        // destructors ran: remove its temp output and restore stem backups.
        cleanup_export_artifacts(&artifact_dirs);
    }
    child_result?;
    render_outcome(serde_json::from_reader(fs::File::open(output)?).map_err(io::Error::other)?)
}

/// Maps a worker's [`RenderResult`] back to the export result. A
/// cooperative cancellation becomes an `Interrupted` I/O error so the
/// UI's export polling shows "Export cancelled" instead of a failure.
fn render_outcome(result: RenderResult) -> Result<ExportSummary, ExportError> {
    match result {
        RenderResult::Finished(summary) => Ok(summary),
        RenderResult::Missing(paths) => Err(ExportError::MissingMedia(paths)),
        RenderResult::MissingPluginMedia {
            track_id,
            plugin_id,
            reason,
        } => Err(ExportError::MissingPluginMedia {
            track_id,
            plugin_id,
            reason,
        }),
        RenderResult::LatencyChanged => Err(ExportError::LatencyChanged),
        RenderResult::PluginFailed {
            track_id,
            plugin_id,
            started,
            reason,
        } => Err(ExportError::Clap {
            track_id,
            plugin_id,
            source: if started {
                ClapHostError::ProcessingFailed(reason)
            } else {
                ClapHostError::ActivationFailed(reason)
            },
        }),
        RenderResult::Cancelled => Err(ExportError::Io(io::Error::new(
            io::ErrorKind::Interrupted,
            "export cancelled",
        ))),
        RenderResult::Failed(message) => Err(ExportError::Io(io::Error::other(message))),
    }
}

/// Ends this worker, and the plug-in helpers below it, as soon as the app
/// that started it is gone. The app holds the other end of standard input
/// and never writes to it. `folder` is the worker's own: with no app left to
/// remove it, its copy of the song would stay behind.
fn end_with_parent(folder: Option<PathBuf>) -> io::Result<()> {
    std::thread::Builder::new()
        .name("parent-watch".into())
        .spawn(move || {
            let _ = io::copy(&mut io::stdin().lock(), &mut io::sink());
            if let Some(folder) = folder {
                // The render goes on until the exit below and may add a file
                // meanwhile, so one try can find the folder filled again.
                for _ in 0..5 {
                    if fs::remove_dir_all(&folder).is_ok() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                // The check's folder around it, once nothing else uses it.
                if let Some(check) = folder.parent().filter(|check| {
                    let name = check.file_name().unwrap_or_default().to_string_lossy();
                    name.starts_with("overdaw-bounce-")
                }) {
                    let _ = fs::remove_dir_all(check);
                }
            }
            // A hung helper would not notice that its worker is gone.
            #[cfg(unix)]
            let _ = signal_group("KILL", std::process::id()).status();
            std::process::exit(3);
        })
        .map(|_| ())
}

fn check_command(input: &Path, output: &Path, progress: &Path) -> io::Result<Command> {
    let mut command = Command::new(std::env::current_exe()?);
    // Unit tests have no app to start, so they start themselves as the worker.
    #[cfg(test)]
    command
        .args([
            "--exact",
            "plugin_worker::tests::check_worker",
            "--nocapture",
        ])
        .env("OVERDAW_TEST_CHECK_INPUT", input)
        .env("OVERDAW_TEST_CHECK_OUTPUT", output)
        .env("OVERDAW_TEST_CHECK_PROGRESS", progress)
        .stdout(std::process::Stdio::null());
    #[cfg(not(test))]
    command.arg("--render-wav").args([input, output, progress]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000 | daw_engine::background::WINDOWS_PRIORITY);
    }
    command.stdin(std::process::Stdio::piped());
    Ok(command)
}

fn check_job(project: &Project, path: &Path, config: ExportConfig, tap: Tap) -> Render {
    Render {
        project: project.clone(),
        path: path.to_owned(),
        origin: None,
        config,
        // The check owns this path and its folder.
        overwrite: true,
        allow_missing_media: false,
        track_id: None,
        stems: None,
        approved_stems: BTreeSet::new(),
        metadata: ExportMetadata::default(),
        cancel_path: None,
        check: Some(tap),
    }
}

/// Renders for Check song when other companies' plug-ins take part. Each
/// render gets a low-priority process of its own, so a plug-in that crashes
/// or hangs ends that one render and never reaches the app.
pub(crate) struct CheckRenderer {
    /// Set while the user records. Renders stop at once and start over
    /// afterwards: the computer belongs to the take.
    pub recording: Arc<AtomicBool>,
}

impl CheckRenderer {
    fn attempt(&self, job: &Render, cancel: &AtomicBool) -> Result<ExportSummary, ExportError> {
        let parent = job.path.parent().unwrap_or(Path::new("."));
        loop {
            while self.recording.load(Ordering::Relaxed) {
                if cancel.load(Ordering::Relaxed) {
                    return Err(ExportError::Cancelled);
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            // A folder per render: several can run side by side, and a killed
            // one leaves its unfinished files here, for the check to remove.
            let dir = tempfile::tempdir_in(parent)?;
            let (input, output) = (dir.path().join("job.json"), dir.path().join("result.json"));
            let progress = dir.path().join("progress.txt");
            serde_json::to_writer(fs::File::create(&input)?, job).map_err(io::Error::other)?;
            let command = check_command(&input, &output, &progress)?;
            let stopped =
                || cancel.load(Ordering::Relaxed) || self.recording.load(Ordering::Relaxed);
            match supervise_worker(
                command,
                Some(&progress),
                None,
                Some(EXPORT_IDLE_TIMEOUT),
                None,
                &stopped,
                None,
            ) {
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {
                    if cancel.load(Ordering::Relaxed) {
                        return Err(ExportError::Cancelled);
                    }
                    let _ = fs::remove_file(&job.path);
                    continue;
                }
                result => result?,
            }
            return render_outcome(
                serde_json::from_reader(fs::File::open(output)?).map_err(io::Error::other)?,
            );
        }
    }
}

impl OutsideRenderer for CheckRenderer {
    fn render(
        &self,
        project: &Project,
        path: &Path,
        config: ExportConfig,
        options: ExportOptions<'_>,
        tap: Tap,
    ) -> Result<ExportSummary, ExportError> {
        let never = AtomicBool::new(false);
        let cancel = options.cancel.unwrap_or(&never);
        let mut job = check_job(project, path, config, tap);
        job.origin = options.project_path.map(Path::to_owned);
        job.allow_missing_media = options.allow_missing_media;
        let first = self.attempt(&job, cancel);
        // The worker itself died or hung, which a plug-in running inside it
        // can cause without leaving its name. Give each plug-in a process of
        // its own: the one at fault then fails by name, or behaves.
        if matches!(first, Err(ExportError::Io(_))) && isolate_outside(&mut job.project) {
            return self.attempt(&job, cancel);
        }
        first
    }
}

/// Moves every plug-in of another company into a helper process. `false`
/// when all of them already have one.
fn isolate_outside(project: &mut Project) -> bool {
    let shared = |cfg: &daw_core::ClapPluginConfig| {
        !cfg.isolated
            && !cfg.bypassed
            && !daw_engine::clap_host::is_builtin_bundle(Path::new(&cfg.bundle_path))
    };
    let mut changed = false;
    for index in 0..project.tracks.len() {
        let track = &project.tracks[index];
        if !track
            .clap_instrument
            .iter()
            .chain(&track.clap_effects)
            .any(shared)
        {
            continue;
        }
        let track = &mut *project.tracks[index];
        let chain = track
            .clap_instrument
            .iter_mut()
            .chain(&mut track.clap_effects);
        for cfg in chain.filter(|cfg| shared(cfg)) {
            cfg.isolated = true;
            changed = true;
        }
    }
    for cfg in project.master_effects.iter_mut().filter(|cfg| shared(cfg)) {
        cfg.isolated = true;
        changed = true;
    }
    changed
}

/// A pre-mount safety check of one plug-in (Plan 7.4 phase A).
#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct ProbeJob {
    #[serde(default)]
    pub isolated: bool,
    pub bundle_path: String,
    pub plugin_id: String,
    pub plugin_name: String,
    pub instrument: bool,
    pub sample_rate: u32,
}

#[derive(Deserialize, Serialize)]
struct ProbeReport {
    error: Option<String>,
}

/// How a probe ended.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) enum ProbeOutcome {
    Ok,
    /// The worker died (crash, abort) without reporting.
    Crashed(String),
    /// The worker did not finish within [`PROBE_TIMEOUT`].
    Hung,
    /// The plug-in reported an error (load/activate/state failure).
    Failed(String),
}

/// Longest a probe may take before the plug-in counts as hung.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Runs inside the worker: load, activate, process silence, noise and (for
/// instruments) a note, save and reload state, then tear down.
fn run_probe(job: &ProbeJob) -> Result<(), String> {
    #[cfg(debug_assertions)]
    match std::env::var("OVERDAW_PROBE_TEST").as_deref() {
        Ok("crash") => std::process::abort(),
        Ok("hang") => loop {
            std::thread::sleep(Duration::from_secs(60));
        },
        _ => {}
    }
    use daw_engine::clap_host::{ClapPluginRole, LoadedClapPlugin};
    let role = if job.instrument {
        ClapPluginRole::Instrument
    } else {
        ClapPluginRole::Effect(0)
    };
    let cfg = daw_core::ClapPluginConfig {
        isolated: job.isolated,
        plugin_id: job.plugin_id.clone(),
        plugin_name: job.plugin_name.clone(),
        bundle_path: job.bundle_path.clone(),
        ..Default::default()
    };
    let (mut loaded, mut node) = LoadedClapPlugin::load_configured(
        &cfg,
        role,
        job.sample_rate.max(8_000),
        daw_engine::MAX_BLOCK_FRAMES,
        None,
        None,
    )
    .map_err(|err| err.to_string())?;
    let frames = daw_engine::MAX_BLOCK_FRAMES.min(512);
    let mut noise_state = 0x1234_5678_u32;
    let mut in_l = vec![0.0_f32; frames];
    let mut in_r = vec![0.0_f32; frames];
    let mut out_l = vec![0.0_f32; frames];
    let mut out_r = vec![0.0_f32; frames];
    for block in 0..16 {
        if block >= 8 {
            for (l, r) in in_l.iter_mut().zip(&mut in_r) {
                noise_state = noise_state
                    .wrapping_mul(1_664_525)
                    .wrapping_add(1_013_904_223);
                let sample = (noise_state >> 8) as f32 / (1 << 24) as f32 * 0.5 - 0.25;
                (*l, *r) = (sample, -sample);
            }
        }
        if job.instrument {
            match block {
                2 => node.queue_note_on(0, 60, 100, None, None),
                6 => node.queue_note_off(0, 60, None, None),
                _ => {}
            }
        }
        node.process_block(&in_l, &in_r, &mut out_l, &mut out_r, frames, None);
    }
    // A plug-in whose `start_processing` failed passes audio through (or
    // stays silent) without ever processing: the blocks above "succeeded"
    // only in the sense that nothing crashed. That must not pass the
    // safety check — the live mount would run a dead node.
    if node.processing_failed() {
        return Err("plug-in failed to start processing during the safety check".to_owned());
    }
    let state = loaded.save_state().map_err(|err| err.to_string())?;
    loaded.deactivate_node(node);
    drop(loaded);
    // Reload a fresh instance, as a project reopen does. Parameter-only
    // CLAP snapshots can only be applied before activation.
    if !state.is_empty() {
        let (mut restored, node) = LoadedClapPlugin::load_configured(
            &cfg,
            role,
            job.sample_rate.max(8_000),
            daw_engine::MAX_BLOCK_FRAMES,
            Some(&state),
            None,
        )
        .map_err(|err| err.to_string())?;
        restored.deactivate_node(node);
    }
    Ok(())
}

/// Probes `job` in a worker process. Never panics; any way the worker can
/// end maps to an outcome.
pub(crate) fn probe(job: &ProbeJob) -> ProbeOutcome {
    let Ok(dir) = tempfile::tempdir() else {
        return ProbeOutcome::Failed("could not create a temporary folder".to_owned());
    };
    let input = dir.path().join("probe.json");
    let output = dir.path().join("report.json");
    if let Err(err) = serde_json::to_vec(job)
        .map_err(io::Error::other)
        .and_then(|bytes| fs::write(&input, bytes))
    {
        return ProbeOutcome::Failed(err.to_string());
    }
    let result = child(
        "--probe-clap",
        &input,
        &output,
        None,
        Some(PROBE_TIMEOUT),
        None,
        None,
        None,
        None,
    );
    let report = fs::File::open(&output)
        .ok()
        .and_then(|file| serde_json::from_reader::<_, ProbeReport>(file).ok());
    classify_probe(result, report.map(|report| report.error))
}

/// Maps a finished worker run onto a [`ProbeOutcome`]. `report` is the
/// worker's own result, when it got as far as writing one.
fn classify_probe(result: io::Result<()>, report: Option<Option<String>>) -> ProbeOutcome {
    match (result, report) {
        (Err(err), _) if err.kind() == io::ErrorKind::TimedOut => ProbeOutcome::Hung,
        (_, Some(Some(error))) => ProbeOutcome::Failed(error),
        (Ok(()), Some(None)) => ProbeOutcome::Ok,
        (Ok(()), None) => ProbeOutcome::Crashed("the check exited without a report".to_owned()),
        (Err(err), None) => ProbeOutcome::Crashed(err.to_string()),
        (Err(err), Some(None)) => ProbeOutcome::Crashed(err.to_string()),
    }
}

pub fn scan() -> Vec<DiscoveredClapPlugin> {
    // Built-ins are our own code, so they are listed in-process instead of in a scan worker.
    let mut plugins = daw_engine::clap_host::builtin_clap_plugins();
    let builtin_count = plugins.len();
    let Ok(dir) = tempfile::tempdir() else {
        return plugins;
    };
    let output = dir.path().join("plugins.json");
    let blacklist = crate::app_settings::data_dir().map(|dir| dir.join("clap-scan-failures.json"));
    let mut failed: BTreeMap<PathBuf, String> = blacklist
        .as_ref()
        .and_then(|p| fs::File::open(p).ok())
        .and_then(|f| serde_json::from_reader(f).ok())
        .unwrap_or_default();
    for path in daw_engine::clap_host::clap_bundle_paths(&daw_engine::default_clap_search_paths()) {
        let Some(fingerprint) = crate::plugin_probe::bundle_fingerprint(&path) else {
            continue;
        };
        if failed.get(&path) == Some(&fingerprint) {
            continue;
        }
        // A plug-in that exits early without writing must not leave the previous
        // bundle's results behind to be read again.
        let _ = fs::remove_file(&output);
        if child(
            "--scan-clap",
            &path,
            &output,
            None,
            Some(SCAN_TIMEOUT),
            None,
            None,
            None,
            None,
        )
        .is_err()
        {
            failed.insert(path, fingerprint);
        } else if let Ok(entries) = fs::File::open(&output).and_then(|f| {
            serde_json::from_reader::<_, Vec<DiscoveredClapPlugin>>(f).map_err(io::Error::other)
        }) {
            failed.remove(&path);
            plugins.extend(entries);
        }
    }
    // Built-ins first, then everything found on disk by name (not by folder).
    plugins[builtin_count..].sort_by_cached_key(|p| (p.name.to_lowercase(), p.id.clone()));
    if let Some(path) = blacklist
        && let Some(dir) = path.parent()
        && fs::create_dir_all(dir).is_ok()
        && let Ok(bytes) = serde_json::to_vec(&failed)
    {
        let _ = daw_core::file_io::write_atomically(&path, &bytes, true);
    }
    plugins
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fails before any real signal is sent if the group's number could be
    /// read as `-1`, "every process I own". Signal 0 only asks whether the
    /// target exists and delivers nothing, so this is harmless even when the
    /// command is wrong: no group can have this number (it is above every
    /// system's limit), while "everything" always exists.
    #[cfg(unix)]
    fn assert_group_number_is_read_whole() {
        let command = signal_group("0", 1_999_999_999);
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(args, ["-0", "--", "-1999999999"]);
        let mut command = command;
        assert!(
            !command.status().unwrap().success(),
            "kill found a group that cannot exist, so it reached other processes"
        );
    }

    #[cfg(unix)]
    #[test]
    fn stopping_a_worker_ends_its_helpers_and_nothing_else() {
        use std::io::{BufRead, BufReader};

        // Nothing below runs unless the command is known to stay in its group.
        assert_group_number_is_read_whole();
        let exists = |pid: u32| {
            Command::new("kill")
                .args(["-0", "--", &pid.to_string()])
                .stderr(std::process::Stdio::null())
                .status()
                .unwrap()
                .success()
        };
        // Another program of the user's, in a group of its own.
        let mut bystander = Command::new("sleep");
        bystander.arg("60");
        configure_worker_group(&mut bystander);
        let mut bystander = bystander.spawn().unwrap();
        // A worker with a helper process, as an export has ffmpeg.
        let mut worker = Command::new("sh");
        worker
            .args(["-c", "sleep 60 & echo $!; wait"])
            .stdout(std::process::Stdio::piped());
        configure_worker_group(&mut worker);
        let mut worker = worker.spawn().unwrap();
        let mut line = String::new();
        BufReader::new(worker.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let helper: u32 = line.trim().parse().unwrap();
        assert!(exists(helper));

        kill_worker_tree(&mut worker);

        // The helper is reparented and reaped by the system, not by this test.
        let deadline = Instant::now() + Duration::from_secs(10);
        while exists(helper) && !is_zombie(helper) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let helper_ended = !exists(helper) || is_zombie(helper);
        let bystander_lives = bystander.try_wait().unwrap().is_none();
        let _ = bystander.kill();
        let _ = bystander.wait();
        assert!(helper_ended, "the worker's helper was left running");
        assert!(bystander_lives, "an unrelated program was stopped");
    }

    /// Ended, but not yet collected by its new parent (containers without an
    /// init process never collect it).
    #[cfg(unix)]
    fn is_zombie(pid: u32) -> bool {
        Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .is_ok_and(|out| out.stdout.trim_ascii_start().starts_with(b"Z"))
    }

    /// Not a test by itself: what [`check_command`] starts from a unit test.
    #[test]
    fn check_worker() {
        let Some(input) = std::env::var_os("OVERDAW_TEST_CHECK_INPUT") else {
            return;
        };
        let path = |name| std::env::var_os(name).unwrap();
        let args = [
            "--render-wav".into(),
            input,
            path("OVERDAW_TEST_CHECK_OUTPUT"),
            path("OVERDAW_TEST_CHECK_PROGRESS"),
        ];
        run_worker(args.into_iter()).unwrap().unwrap();
    }

    /// Quitting during a check leaves neither the worker nor its copy of the
    /// song behind.
    #[test]
    fn a_check_worker_ends_with_the_app_and_cleans_up() {
        let root = tempfile::tempdir().unwrap();
        let check = root.path().join("overdaw-bounce-test");
        let folder = check.join("job");
        fs::create_dir_all(&folder).unwrap();
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        // Hours long, so that the render can't finish first.
        project.add_clip(track, "End", 1920 * 9_000, 1920).unwrap();
        let wav = check.join("mix.wav");
        let job = check_job(&project, &wav, ExportConfig::default(), Tap::Master);
        let input = folder.join("job.json");
        fs::write(&input, serde_json::to_vec(&job).unwrap()).unwrap();
        let progress = folder.join("progress.txt");
        let mut worker = check_command(&input, &folder.join("result.json"), &progress)
            .unwrap()
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !progress.exists() {
            assert!(std::time::Instant::now() < deadline, "never started");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(worker.try_wait().unwrap().is_none(), "still rendering");
        // What the system does when the app is gone.
        drop(worker.stdin.take());
        while worker.try_wait().unwrap().is_none() {
            if std::time::Instant::now() > deadline {
                let _ = worker.kill();
                panic!("outlived the app");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!folder.exists(), "the copy of the song");
        // Windows can't remove the WAV while the ending worker has it open.
        if cfg!(unix) {
            assert!(!check.exists());
        }
    }

    #[test]
    fn mcp_worker_exit_and_stall_are_contained() {
        // Run the fixture only in a spawned copy of this test executable.
        const FIXTURE: &str = "OVERDAW_TEST_MCP_WORKER";
        match std::env::var(FIXTURE).as_deref() {
            Ok("exit") => std::process::exit(17),
            Ok("stall") => std::thread::sleep(Duration::from_secs(30)),
            _ => {}
        }
        #[cfg(unix)]
        assert_group_number_is_read_whole();
        for (mode, timeout, kind) in [
            ("exit", Duration::from_secs(10), io::ErrorKind::Other),
            ("stall", Duration::from_millis(250), io::ErrorKind::TimedOut),
        ] {
            let mut command = Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "plugin_worker::tests::mcp_worker_exit_and_stall_are_contained",
                ])
                .env(FIXTURE, mode)
                .stdout(std::process::Stdio::null());
            let err = supervise_worker(command, None, Some(timeout), None, None, &|| false, None)
                .unwrap_err();
            assert_eq!(err.kind(), kind, "{err}");
        }
    }

    #[test]
    fn watchdog_times_out_when_no_heartbeat_ever_arrives() {
        // The idle clock starts at launch: a hang during startup/setup is
        // caught even though no progress was ever published.
        let mut watchdog = IdleWatchdog::new(Duration::from_secs(120));
        let start = Instant::now();
        assert!(!watchdog.observe(start + Duration::from_secs(119), None));
        assert!(watchdog.observe(start + Duration::from_secs(120), None));
    }

    #[test]
    fn watchdog_resets_only_when_progress_advances() {
        let mut watchdog = IdleWatchdog::new(Duration::from_secs(120));
        let start = Instant::now();
        // First pulse after setup resets the clock.
        assert!(!watchdog.observe(start + Duration::from_secs(60), Some((0, 48000, 0))));
        // Repeating the same value does not reset it.
        assert!(!watchdog.observe(start + Duration::from_secs(179), Some((0, 48000, 0))));
        assert!(watchdog.observe(start + Duration::from_secs(180), Some((0, 48000, 0))));
        // Advancing progress (even after the deadline passed for the old value)
        // resets the clock again.
        assert!(!watchdog.observe(start + Duration::from_secs(180), Some((512, 48000, 512))));
        assert!(!watchdog.observe(start + Duration::from_secs(299), Some((512, 48000, 512))));
        assert!(watchdog.observe(start + Duration::from_secs(300), Some((512, 48000, 512))));
    }

    #[test]
    fn progress_text_parses_done_over_total() {
        assert_eq!(parse_progress("512/48000"), Some((512, 48000, 512)));
        assert_eq!(parse_progress(" 0 / 48000\n"), Some((0, 48000, 0)));
        assert_eq!(parse_progress("0/48000/96000"), Some((0, 48000, 96000)));
        assert_eq!(parse_progress(""), None);
        assert_eq!(parse_progress("512"), None);
        assert_eq!(parse_progress("a/b"), None);
    }

    #[test]
    fn stem_commit_rolls_back_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let dest_a = dir.path().join("stemA.wav");
        std::fs::write(&dest_a, b"OLD1").unwrap();
        // Stem B's destination sits in a missing directory: its phase-2
        // rename fails after stem A was moved aside and placed.
        let dest_b = dir.path().join("missing").join("stemB.wav");
        let staged_a = dir.path().join("stagedA.tmp");
        let staged_b = dir.path().join("stagedB.tmp");
        std::fs::write(&staged_a, b"NEW-A").unwrap();
        std::fs::write(&staged_b, b"NEW-B").unwrap();
        let stems = vec![(1, dest_a.clone()), (2, dest_b.clone())];
        let staged = vec![staged_a.clone(), staged_b.clone()];

        assert!(
            commit_staged_stems(
                &staged,
                &stems,
                &BTreeSet::from([dest_a.clone(), dest_b.clone()])
            )
            .is_err(),
            "stem B cannot be placed"
        );
        assert_eq!(
            std::fs::read(&dest_a).unwrap(),
            b"OLD1",
            "stem A restored from its .bak, untouched by the failed batch"
        );
        assert!(!dest_b.exists());
        assert!(
            !staged_a.exists() && !staged_b.exists(),
            "staged cleaned up"
        );
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains("stembak") || name.contains("staged"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "no .bak/staged leftovers: {leftovers:?}"
        );
    }

    #[test]
    fn stem_commit_rejects_directory_destination() {
        let dir = tempfile::tempdir().unwrap();
        let dest_a = dir.path().join("stemA.wav");
        std::fs::write(&dest_a, b"OLD1").unwrap();
        let dest_b = dir.path().join("stemB.wav");
        std::fs::create_dir(&dest_b).unwrap();
        let staged_a = dir.path().join("stagedA.tmp");
        let staged_b = dir.path().join("stagedB.tmp");
        std::fs::write(&staged_a, b"NEW-A").unwrap();
        std::fs::write(&staged_b, b"NEW-B").unwrap();
        let stems = vec![(1, dest_a.clone()), (2, dest_b.clone())];
        let staged = vec![staged_a.clone(), staged_b.clone()];

        assert!(
            commit_staged_stems(
                &staged,
                &stems,
                &BTreeSet::from([dest_a.clone(), dest_b.clone()])
            )
            .is_err()
        );
        assert_eq!(std::fs::read(&dest_a).unwrap(), b"OLD1");
        assert!(dest_b.is_dir(), "directory destination untouched");
        assert!(!staged_a.exists() && !staged_b.exists());
    }

    #[test]
    fn stem_commit_without_overwrite_never_clobbers_late_arrivals() {
        // Regression: the no-overwrite collision check runs before the
        // long render, but a file created at a destination *during*
        // rendering must not be backed up, replaced, and deleted by the
        // commit just because the commit itself has no consent flag.
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("stemA.wav");
        std::fs::write(&dest, b"ARRIVED-DURING-RENDER").unwrap();
        let staged = dir.path().join("stagedA.tmp");
        std::fs::write(&staged, b"NEW-A").unwrap();
        let stems = vec![(1, dest.clone())];

        let result = commit_staged_stems(std::slice::from_ref(&staged), &stems, &BTreeSet::new());
        assert!(
            matches!(result, Err(ExportError::DestinationExists)),
            "no-overwrite commit must refuse a destination that appeared during rendering, got: {result:?}"
        );
        assert_eq!(
            std::fs::read(&dest).unwrap(),
            b"ARRIVED-DURING-RENDER",
            "late-arriving destination preserved byte-for-byte"
        );
        assert!(!staged.exists(), "staged file cleaned up on refusal");
    }

    #[test]
    fn mixed_stem_approval_preserves_late_arrivals_and_restores_approved_files() {
        let dir = tempfile::tempdir().unwrap();
        let stems = [(1, dir.path().join("a.wav")), (2, dir.path().join("b.wav"))];
        let staged = [dir.path().join("a.tmp"), dir.path().join("b.tmp")];
        fs::write(&stems[0].1, b"original").unwrap();
        let approved = BTreeSet::from([stems[0].1.clone()]);
        for path in &staged {
            fs::write(path, b"render").unwrap();
        }
        // A was approved, B arrived while the batch was rendering.
        fs::write(&stems[1].1, b"late arrival").unwrap();
        assert!(matches!(
            commit_staged_stems(&staged, &stems, &approved),
            Err(ExportError::DestinationExists)
        ));
        assert_eq!(fs::read(&stems[0].1).unwrap(), b"original");
        assert_eq!(fs::read(&stems[1].1).unwrap(), b"late arrival");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);

        // A mixed job with no new collision must still publish both files.
        fs::remove_file(&stems[1].1).unwrap();
        for path in &staged {
            fs::write(path, b"render").unwrap();
        }
        commit_staged_stems(&staged, &stems, &approved).unwrap();
        for (_, path) in &stems {
            assert_eq!(fs::read(path).unwrap(), b"render");
        }
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn stem_rollback_does_not_clobber_a_competing_writer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.wav");
        let backup = dir.path().join("a.bak");
        fs::write(&backup, b"original").unwrap();
        fs::write(&path, b"other").unwrap();
        restore_stem_backups(&[(path.clone(), backup.clone())]);
        assert_eq!(fs::read(&path).unwrap(), b"other");
        assert_eq!(fs::read(&backup).unwrap(), b"original");
    }

    #[test]
    fn no_replace_collision_rolls_back_only_this_jobs_stems() {
        let dir = tempfile::tempdir().unwrap();
        let stems = [(1, dir.path().join("a.wav")), (2, dir.path().join("b.wav"))];
        let staged = [dir.path().join("a.tmp"), dir.path().join("b.tmp")];
        for file in &staged {
            fs::write(file, b"ours").unwrap();
        }
        fs::write(&stems[1].1, b"theirs").unwrap();
        assert!(matches!(
            commit_staged_stems(&staged, &stems, &BTreeSet::new()),
            Err(ExportError::DestinationExists)
        ));
        assert!(!stems[0].1.exists());
        assert_eq!(fs::read(&stems[1].1).unwrap(), b"theirs");
        assert!(staged.iter().all(|file| !file.exists()));
    }

    #[test]
    fn competing_stem_exports_have_one_winner() {
        let dir = tempfile::tempdir().unwrap();
        let stems = [(1, dir.path().join("a.wav")), (2, dir.path().join("b.wav"))];
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let run = |tag: u8| {
                let staged = stems
                    .each_ref()
                    .map(|(id, _)| dir.path().join(format!("{tag}-{id}.tmp")));
                for file in &staged {
                    fs::write(file, [tag]).unwrap();
                }
                start.wait();
                match commit_staged_stems(&staged, &stems, &BTreeSet::new()) {
                    Ok(()) => Some(tag),
                    Err(ExportError::DestinationExists) => None,
                    Err(err) => panic!("{err}"),
                }
            };
            let left = scope.spawn(move || run(1));
            let right = run(2);
            let winner = left.join().unwrap().xor(right).expect("exactly one winner");
            for (_, path) in &stems {
                assert_eq!(fs::read(path).unwrap(), [winner]);
            }
        });
    }

    #[test]
    fn stem_commit_success_replaces_all_and_cleans_backups() {
        let dir = tempfile::tempdir().unwrap();
        let dest_a = dir.path().join("stemA.wav");
        let dest_b = dir.path().join("stemB.wav");
        std::fs::write(&dest_a, b"OLD1").unwrap();
        std::fs::write(&dest_b, b"OLD2").unwrap();
        let staged_a = dir.path().join("stagedA.tmp");
        let staged_b = dir.path().join("stagedB.tmp");
        std::fs::write(&staged_a, b"NEW-A").unwrap();
        std::fs::write(&staged_b, b"NEW-B").unwrap();
        let stems = vec![(1, dest_a.clone()), (2, dest_b.clone())];
        let staged = vec![staged_a.clone(), staged_b.clone()];

        commit_staged_stems(
            &staged,
            &stems,
            &BTreeSet::from([dest_a.clone(), dest_b.clone()]),
        )
        .expect("both stems commit");
        assert_eq!(std::fs::read(&dest_a).unwrap(), b"NEW-A");
        assert_eq!(std::fs::read(&dest_b).unwrap(), b"NEW-B");
        assert!(!staged_a.exists() && !staged_b.exists());
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            names
                .iter()
                .all(|name| name == "stemA.wav" || name == "stemB.wav"),
            ".bak files deleted after success, dir holds {names:?}"
        );
    }

    #[test]
    fn cancelled_render_maps_back_to_interrupted() {
        // A cooperative cancel in the worker must come back as an
        // Interrupted I/O error so the UI shows "Export cancelled"
        // instead of a red failure toast with the worker's message.
        let err = render_outcome(RenderResult::Cancelled).unwrap_err();
        match err {
            ExportError::Io(io_err) => {
                assert_eq!(io_err.kind(), io::ErrorKind::Interrupted);
                assert!(io_err.to_string().contains("export cancelled"));
            }
            other => panic!("expected Interrupted Io error, got {other:?}"),
        }
        // And the variant survives the worker's JSON round-trip.
        let wire = serde_json::to_vec(&RenderResult::Cancelled).unwrap();
        assert!(matches!(
            serde_json::from_slice::<RenderResult>(&wire).unwrap(),
            RenderResult::Cancelled
        ));
    }

    #[test]
    fn probe_outcomes_classify_every_way_a_worker_ends() {
        let timed_out = || Err(io::Error::new(io::ErrorKind::TimedOut, "slow"));
        let exited = || {
            Err(io::Error::other(
                "Plugin worker exited with exit code: 0xc0000409",
            ))
        };
        assert_eq!(classify_probe(Ok(()), Some(None)), ProbeOutcome::Ok);
        assert_eq!(classify_probe(timed_out(), None), ProbeOutcome::Hung);
        assert_eq!(classify_probe(timed_out(), Some(None)), ProbeOutcome::Hung);
        assert!(matches!(
            classify_probe(exited(), None),
            ProbeOutcome::Crashed(_)
        ));
        assert!(matches!(
            classify_probe(Ok(()), None),
            ProbeOutcome::Crashed(_)
        ));
        assert_eq!(
            classify_probe(exited(), Some(Some("activate failed".to_owned()))),
            ProbeOutcome::Failed("activate failed".to_owned())
        );
    }

    #[test]
    fn probe_runs_a_builtin_plugin_cleanly_in_process() {
        for (plugin_id, instrument) in [("org.overdaw.eq", false), ("org.overdaw.drums", true)] {
            let job = ProbeJob {
                isolated: false,
                bundle_path: daw_engine::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
                plugin_id: plugin_id.to_owned(),
                plugin_name: plugin_id.to_owned(),
                instrument,
                sample_rate: 48_000,
            };
            assert_eq!(run_probe(&job), Ok(()), "{plugin_id}");
        }
        let missing = ProbeJob {
            isolated: false,
            bundle_path: "C:/nowhere/missing.clap".to_owned(),
            plugin_id: "com.example.missing".to_owned(),
            plugin_name: "Missing".to_owned(),
            instrument: false,
            sample_rate: 48_000,
        };
        assert!(run_probe(&missing).is_err());
    }
}
