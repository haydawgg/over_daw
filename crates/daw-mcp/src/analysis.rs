//! Offline audio rendering, BS.1770-4 loudness measurement, FFT spectral
//! balance, and per-track sanity diagnostics for `bounce_and_analyze`.

pub mod comparison;
mod diagnostics;
pub mod jobs;
pub mod listening;
pub mod outside;
mod review;
mod stems;
pub mod view;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use daw_core::{DecodedAudio, Project};
use daw_engine::export::validate_export_destination;
use daw_engine::loudness::LoudnessMeter;
use daw_engine::{
    ExportConfig, ExportError, ExportOptions, ExportRange, ExportSummary, WavFormat,
    decode_audio_file, export_project_to_wav_with_options, export_tracks_to_wav,
};
use outside::Tap;
use rustfft::{FftPlanner, num_complex::Complex32};
use serde::Serialize;
use serde_json::{Map, Value, json};

const FFT_SIZE: usize = 4096;
const FFT_HOP: usize = 2048;
/// Most windows a listening review keeps per stem (about 180 bytes each).
/// They cover 23 minutes at 48 kHz without a gap.
const MAX_REVIEW_WINDOWS: usize = 16_384;
const MAX_STEM_ANALYSIS_TRACKS: usize = 16;
const BOUNCE_TIMEOUT_SECS: u64 = 45;
/// The offline exporter renders at most this much tail.
const MAX_TAIL_SECS: f32 = 10.0;

/// The watchdog cancelled the render; say so rather than a bare "cancelled".
fn timed_out(range: ExportRange, analyze_tracks: bool) -> String {
    let range_hint = match range {
        ExportRange::FullSong => "Set a shorter loop in the song, then bounce range \"loop\".",
        ExportRange::LoopRegion => "Shorten the current loop before retrying.",
    };
    let stems_hint = if analyze_tracks {
        " If you only need the master, you can also turn off track analysis (analyze_tracks: false)."
    } else {
        ""
    };
    format!(
        "bounce cancelled: it ran past the {BOUNCE_TIMEOUT_SECS} s limit; no new WAV was published. {range_hint}{stems_hint}"
    )
}
const SILENCE_PEAK_THRESHOLD: f32 = 1e-5;

/// Six-band spectral energy breakdown over an offline bounce.
#[derive(Debug, Clone, Serialize)]
pub struct SpectralBalanceDto {
    pub sub_20_60_hz_pct: f32,
    pub bass_60_250_hz_pct: f32,
    pub low_mid_250_500_hz_pct: f32,
    pub mid_500_2k_hz_pct: f32,
    pub presence_2k_6k_hz_pct: f32,
    pub air_6k_20k_hz_pct: f32,
}

/// Loudness, peak headroom, clipping, and spectral metrics of a rendered mix.
#[derive(Debug, Clone, Serialize)]
pub struct MixAnalysisDto {
    pub sample_rate: u32,
    pub frames: usize,
    pub duration_secs: f64,
    pub peak_amplitude: f32,
    /// Estimated inter-sample peak. None means unsupported/empty input, never a safe zero.
    pub true_peak_dbtp: Option<f32>,
    pub true_peak_over: Option<bool>,
    pub peak_dbfs: f32,
    pub rms_dbfs: f32,
    pub crest_factor_db: f32,
    pub stereo_correlation: Option<f32>,
    pub mono_loss_db: Option<f32>,
    pub clipped: bool,
    pub integrated_lufs: Option<f32>,
    pub short_term_max_lufs: Option<f32>,
    pub momentary_max_lufs: Option<f32>,
    pub spectral_balance: SpectralBalanceDto,
}

/// Per-track bounce analysis to catch silent, muted, or over-hot tracks.
#[derive(Debug, Clone, Serialize)]
pub struct TrackAnalysisDto {
    pub track_id: u64,
    pub name: String,
    pub muted: bool,
    pub audible_in_mix: bool,
    pub wet_only: bool,
    pub has_content: bool,
    /// An unmuted playback clip overlaps the musical range, excluding the tail.
    pub has_content_in_range: bool,
    pub peak_dbfs: f32,
    pub rms_dbfs: f32,
    pub silent_warning: bool,
    pub spectral_balance: SpectralBalanceDto,
}

/// Headless sessions can open a portable .overdaw project directly, unlike
/// the desktop's already-resolved load path. Resolve local relative timeline
/// media against the song folder without rewriting persisted project paths.
/// Keep the common already-absolute project borrowed (no COW track copies).
fn resolve_timeline_media<'a>(
    project: &'a Project,
    project_path: Option<&Path>,
) -> std::borrow::Cow<'a, Project> {
    if let Some(path) = project_path
        && project.tracks.iter().any(|track| {
            track.all_media_paths().any(|reference| {
                !reference.is_empty()
                    && Path::new(reference).is_relative()
                    && !daw_save::paths::is_foreign_absolute(reference)
            })
        })
    {
        let mut resolved = project.clone();
        daw_save::resolve_paths(&mut resolved, path);
        std::borrow::Cow::Owned(resolved)
    } else {
        std::borrow::Cow::Borrowed(project)
    }
}

fn custom_wav_path(
    project: &Project,
    project_path: Option<&Path>,
    args: &Map<String, Value>,
) -> Result<Option<PathBuf>, String> {
    if args.get("overwrite").is_some_and(|value| value != false) {
        return Err("bounce does not support overwrite; choose a new .wav path".into());
    }
    let Some(value) = args.get("output_path") else {
        return Ok(None);
    };
    let path = value
        .as_str()
        .map(PathBuf::from)
        .filter(|path| {
            path.extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
        })
        .ok_or("output_path must be a new .wav file")?;
    let resolved = resolve_timeline_media(project, project_path);
    validate_export_destination(&resolved, &path, project_path)
        .map_err(|err| format!("invalid bounce destination: {err}"))?;
    if path
        .try_exists()
        .map_err(|err| format!("cannot check bounce destination: {err}"))?
    {
        return Err(ExportError::DestinationExists.to_string());
    }
    Ok(Some(path))
}

/// The supervising process owns this directory until its child exits, so
/// a failed plug-in or a forced timeout cannot leave render staging behind.
pub fn bounce_workspace(
    project: &Project,
    origin: Option<&Path>,
    args: &Map<String, Value>,
) -> Result<tempfile::TempDir, String> {
    make_workspace(custom_wav_path(project, origin, args)?.as_deref())
}

fn make_workspace(custom_output: Option<&Path>) -> Result<tempfile::TempDir, String> {
    // Stage beside the destination for no-clobber publication on the same
    // filesystem. Only this job's private directory is cleaned up on error.
    let mut scratch = tempfile::Builder::new();
    scratch.prefix("overdaw-bounce-").rand_bytes(20);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        scratch.permissions(std::fs::Permissions::from_mode(0o700));
    }
    match custom_output.and_then(Path::parent) {
        Some(parent) => scratch.tempdir_in(parent),
        None => scratch.tempdir(),
    }
    .map_err(|err| format!("failed to create bounce directory: {err}"))
}

/// Renders `project` offline and returns loudness, headroom, spectral balance,
/// per-track diagnostics, and the rendered WAV path. Successful default WAVs
/// remain in the system temp directory until the client or OS removes them.
/// Only measured tracks appear in `tracks`. See `stem_failures` for the rest
/// of the attempted stems.
pub fn bounce_and_analyze_project(
    project: &Project,
    project_path: Option<&Path>,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    bounce_with_stem_renderers(
        project,
        project_path,
        args,
        None,
        None,
        export_tracks_to_wav,
        daw_engine::export_diagnostic_tracks_to_wav,
    )
}

/// Render in a fresh directory reserved by the supervising desktop process.
pub fn bounce_in_worker(
    project: &Project,
    project_path: Option<&Path>,
    args: &Map<String, Value>,
    workspace: &Path,
) -> Result<Value, String> {
    bounce_with_stem_renderers(
        project,
        project_path,
        args,
        Some(workspace),
        None,
        export_tracks_to_wav,
        daw_engine::export_diagnostic_tracks_to_wav,
    )
}

#[cfg(test)]
fn bounce_with_stem_renderer(
    project: &Project,
    project_path: Option<&Path>,
    args: &Map<String, Value>,
    workspace: Option<&Path>,
    render_stem: impl Fn(
        &Project,
        &Path,
        ExportConfig,
        ExportOptions<'_>,
        &[u64],
    ) -> Result<ExportSummary, ExportError>,
) -> Result<Value, String> {
    bounce_with_stem_renderers(
        project,
        project_path,
        args,
        workspace,
        None,
        &render_stem,
        &render_stem,
    )
}

fn bounce_with_stem_renderers(
    project: &Project,
    project_path: Option<&Path>,
    args: &Map<String, Value>,
    workspace: Option<&Path>,
    job: Option<&jobs::Worker>,
    render_stem: impl Fn(
        &Project,
        &Path,
        ExportConfig,
        ExportOptions<'_>,
        &[u64],
    ) -> Result<ExportSummary, ExportError>,
    render_bus: impl Fn(
        &Project,
        &Path,
        ExportConfig,
        ExportOptions<'_>,
        &[u64],
    ) -> Result<ExportSummary, ExportError>,
) -> Result<Value, String> {
    let resolved = resolve_timeline_media(project, project_path);
    let project = resolved.as_ref();
    project
        .validate_loop_budgets()
        .map_err(|err| format!("project cannot be rendered: {err}"))?;

    if let Some(id) = args.get("groove_reference_track").and_then(Value::as_u64)
        && project.track(id).is_none()
    {
        return Err("Unknown groove reference track".into());
    }
    let ceiling = args
        .get("true_peak_ceiling_dbtp")
        .map(|v| {
            v.as_f64()
                .filter(|x| x.is_finite() && (-24.0..=0.0).contains(x))
                .ok_or("true_peak_ceiling_dbtp must be between -24 and 0 dBTP")
        })
        .transpose()?
        .unwrap_or(0.) as f32;
    let range = match args.get("range").and_then(Value::as_str) {
        Some(r) if r.eq_ignore_ascii_case("song") || r.eq_ignore_ascii_case("full") => {
            ExportRange::FullSong
        }
        Some(r) if r.eq_ignore_ascii_case("loop") => ExportRange::LoopRegion,
        Some(other) => {
            return Err(format!(
                "unknown bounce range {other:?}; use \"loop\" or \"song\""
            ));
        }
        None => {
            let lr = project.transport.loop_region;
            if lr.enabled && lr.end_tick > lr.start_tick {
                ExportRange::LoopRegion
            } else {
                ExportRange::FullSong
            }
        }
    };

    // An unsupported rate or tail used to fall back silently, so the report
    // described a render other than the one asked for.
    let sample_rate = match args.get("sample_rate") {
        None => 48_000,
        Some(value) => value
            .as_u64()
            .and_then(|r| u32::try_from(r).ok())
            .filter(|r| daw_engine::STANDARD_SAMPLE_RATES.contains(r))
            .ok_or_else(|| {
                format!(
                    "unsupported sample_rate {value}; use one of {:?}",
                    daw_engine::STANDARD_SAMPLE_RATES
                )
            })?,
    };
    let requested_tail = match args.get("tail_secs") {
        None => 0.5,
        Some(value) => value
            .as_f64()
            .map(|v| v as f32)
            .filter(|v| v.is_finite() && *v >= 0.0)
            .ok_or("tail_secs must be a non-negative number")?,
    };
    // Match the offline exporter's effective tail limit; the report says so.
    let tail_secs = requested_tail.min(MAX_TAIL_SECS);
    let analyze_tracks = args
        .get("analyze_tracks")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let mut stem_settings = stems::Settings::parse(project, args, analyze_tracks)?;
    if job.is_some() {
        // One Master and one aggregate across all pages, including cross-page pairs.
        stem_settings.limit = daw_core::MAX_TRACKS;
    }
    let custom_output = custom_wav_path(project, project_path, args)?;
    let format = match args.get("format").and_then(Value::as_str) {
        Some(f) if f.eq_ignore_ascii_case("pcm16") => WavFormat::Pcm16,
        Some(f) if f.eq_ignore_ascii_case("pcm24") => WavFormat::Pcm24,
        Some(f) if f.eq_ignore_ascii_case("float32") => WavFormat::Float32,
        Some(other) => {
            return Err(format!(
                "unknown WAV format {other:?}; use \"float32\", \"pcm24\", or \"pcm16\""
            ));
        }
        None => {
            if custom_output.is_some() {
                WavFormat::Pcm24
            } else {
                WavFormat::Float32
            }
        }
    };

    let owned;
    let scratch = match workspace {
        Some(path) => path,
        None => {
            owned = make_workspace(custom_output.as_deref())?;
            owned.path()
        }
    };
    let wav_path = custom_output.unwrap_or_else(|| scratch.with_extension("wav"));
    let wav_path = wav_path.to_str().ok_or("bounce path is not valid UTF-8")?;
    let staged_mix = scratch.join("mix.wav");
    let config = ExportConfig {
        sample_rate,
        format,
        range,
        tail_secs,
        dither: false,
        normalize_target_lufs: None,
        normalize_peak_ceiling_db: None,
        container: None,
        auto_plugin_tail: args
            .get("auto_plugin_tail")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    };

    let cancel = job.map(|j| j.cancel.clone()).unwrap_or_default();
    let cancel_watchdog = Arc::clone(&cancel);
    // Every exit drops the sender and wakes the watchdog, including errors.
    let (_done, timeout) = mpsc::channel::<()>();
    if job.is_none() {
        std::thread::spawn(move || {
            if matches!(
                timeout.recv_timeout(Duration::from_secs(BOUNCE_TIMEOUT_SECS)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ) {
                cancel_watchdog.store(true, Ordering::Release);
            }
        });
    }
    let check_cancelled = || {
        if cancel.load(Ordering::Acquire) {
            Err(timed_out(range, analyze_tracks))
        } else {
            Ok(())
        }
    };

    let options = ExportOptions {
        overwrite: false,
        allow_missing_media: args
            .get("allow_missing_media")
            .map(|v| v.as_bool().ok_or("allow_missing_media must be a boolean"))
            .transpose()?
            .unwrap_or(false),
        project_path,
        cancel: Some(&cancel),
        ..Default::default()
    };
    let mut gaps = job.map(|j| j.gaps()).unwrap_or_default();
    let (summary, mix, sections) = if let Some(saved) = job.and_then(|j| j.master()) {
        saved
    } else {
        let summary = match job.and_then(|j| j.outside(project, Tap::Master)) {
            Some(renderer) => gaps.render_master(renderer, project, &staged_mix, config, options),
            None => export_project_to_wav_with_options(project, &staged_mix, config, options),
        }
        .map_err(|err| {
            if cancel.load(Ordering::Acquire) {
                timed_out(range, analyze_tracks)
            } else {
                format!("bounce failed: {err}")
            }
        })?;
        check_cancelled()?;
        let decoded = decode_audio_file(&staged_mix)
            .map_err(|err| format!("failed to decode bounced WAV: {err}"))?;
        let mix = analyze_decoded_audio(&decoded, Some(summary.peak_amplitude));
        let sections = if args.get("musical_review") == Some(&Value::Bool(true)) {
            diagnostics::sections(project, range.bounds(project), &decoded)
        } else {
            Value::Null
        };
        if let Some(j) = job
            && args.get("performance_excerpt") == Some(&Value::Bool(true))
        {
            j.capture(None, &decoded)?;
        }
        if let Some(j) = job
            && args.get("view") == Some(&Value::Bool(true))
        {
            j.keep_view(None, &decoded)?;
        }
        drop(decoded);
        if let Some(j) = job {
            j.save_gaps(&gaps);
            j.save_master(summary.clone(), mix.clone(), sections.clone());
        }
        (summary, mix, sections)
    };

    let (start_tick, end_tick) = range.bounds(project);
    let tempo = project.tempo_map();
    let overlaps = |start: u64, length: u64| {
        length > 0 && start < end_tick && start.saturating_add(length) > start_tick
    };
    let in_range = |track: &daw_core::Track| {
        (!track.is_frozen()
            && track
                .clips
                .iter()
                .any(|clip| !clip.muted && overlaps(clip.start_tick, clip.length_ticks)))
            || track
                .playback_audio_clips()
                .iter()
                .any(|clip| !clip.muted && overlaps(clip.start_tick, clip.length_ticks))
    };
    // A clip may span several bars of intentional rest. Its rectangle is
    // still useful metadata, but is not evidence that an instrument should
    // sound now. Keep the existing missing-notes diagnostic for empty MIDI
    // clips and missing/silent-media diagnostic for audio clips.
    let expects_signal = |track: &daw_core::Track| {
        track
            .playback_audio_clips()
            .iter()
            .any(|clip| !clip.muted && overlaps(clip.start_tick, clip.length_ticks))
            || (!track.is_frozen()
                && track.clips.iter().any(|clip| {
                    if clip.muted || !overlaps(clip.start_tick, clip.length_ticks) {
                        return false;
                    }
                    if clip.notes.is_empty()
                    // A damper-down can keep an earlier note sounding after
                    // the visible gate. Do not infer rests from note lengths
                    // alone in a pedal-dependent phrase.
                    || clip.control_events.iter().any(|p| {
                        p.kind == daw_core::MidiControlKind::ControlChange(64)
                            && p.value >= 64
                            && p.tick < end_tick.saturating_sub(clip.start_tick)
                            && p.tick < clip.editable_midi_ticks()
                    }) {
                        return true;
                    }
                    let from = start_tick.saturating_sub(clip.start_tick);
                    let mut to = end_tick
                        .saturating_sub(clip.start_tick)
                        .min(clip.length_ticks);
                    if clip.looped {
                        // Every full source cycle repeats the same gates. Never
                        // walk all repeats of a long clip to disprove activity.
                        to = to.min(from.saturating_add(clip.loop_cycle_ticks()));
                    }
                    clip.note_occurrences_in(from, to).next().is_some()
                }))
    };
    // Dry stems omit downstream gain gates. Only compare a measured window
    // when both have a possible open Master path throughout it. Do not
    // guess how a downstream processor's stored signal, latency or tail
    // behaves across a closed fader: retain the previous conservative
    // whole-window evidence for those mixes or a bounded route-scan fallback.
    let (cue_routes, route_filter_mode) = if analyze_tracks {
        cue_sample_routes(project, start_tick, end_tick, sample_rate)
    } else {
        (None, "disabled")
    };
    let review_frames = tempo
        .tick_to_sample(end_tick, sample_rate)
        .saturating_sub(tempo.tick_to_sample(start_tick, sample_rate));
    let has_render_tail = mix.frames as u64 > review_frames;
    let any_solo = project.tracks.iter().any(|t| t.solo && !t.is_return());
    let audible = |track: &daw_core::Track| {
        let path = |during| {
            crate::tools::master_path_during(project, track, during)
                && (!any_solo || daw_core::Track::solo_audible(track, &project.tracks))
        };
        if let Some(routes) = &cue_routes {
            // The track status covers the whole bounce, including a held
            // endpoint during a rendered tail. Listening/FFT cues below
            // still cover only the musical interval.
            routes.get(&track.id).is_some_and(|spans| !spans.is_empty())
                || (has_render_tail && path([end_tick, end_tick]))
        } else {
            path([start_tick, end_tick])
        }
    };
    let mut eligible: Vec<&daw_core::Track> = project
        .tracks
        .iter()
        .map(|t| &**t)
        .filter(|t| !t.is_group() && !t.is_return() && !t.is_vca())
        .collect();
    // The stem limit keeps the tracks that sound in this range, not the
    // first ones in project order.
    if analyze_tracks {
        eligible.sort_by_cached_key(|t| (!(audible(t) && expects_signal(t)), !in_range(t)));
    }
    let eligible_source_tracks = eligible.len();
    let (stem_scope, planned) = if analyze_tracks {
        stem_settings.plan(project, &eligible)
    } else {
        ("tracks", eligible.clone())
    };
    let eligible_count = planned.len();
    let selected: Vec<_> = if analyze_tracks {
        planned
            .iter()
            .copied()
            .skip(stem_settings.offset)
            .take(stem_settings.limit)
            .collect()
    } else {
        Vec::new()
    };
    let mut inaudible_skipped = Vec::new();
    let musical_review = args
        .get("musical_review")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut review_stems = Vec::new();
    let mut track_reports = Vec::new();
    let mut bus_reports = Vec::new();
    let mut stem_budget_exhausted = false;
    let mut reduced_graph_renders = 0;
    let mut attempted_ids = Vec::new();
    let mut local_spectra = std::collections::HashMap::new();
    let mut stem_failures = Vec::new();
    if analyze_tracks {
        // Render every stem over the exact same tick bounds as the mix bounce
        // so FullSong stems never shrink to an individual track's last clip
        // and skew RMS/FFT hop/listen_cues.
        let mut stem_project = project.clone();
        stem_project.transport.loop_region.start_tick = start_tick;
        stem_project.transport.loop_region.end_tick = end_tick;
        let stem_cfg = ExportConfig {
            range: ExportRange::LoopRegion,
            format: WavFormat::Float32,
            ..config
        };
        if let Some(j) = job {
            j.plan(selected.iter().map(|t| t.id).collect());
        }
        // Limit parallelism and temporary disk usage. Each worker gets its own
        // engine instance and file, with identical bounds and DSP history.
        let parallel = job.is_some()
            && mix.frames <= 10_000_000
            && project.tracks.len() <= 32
            && (stem_settings.full_graph || project.tracks.len() <= MAX_STEM_ANALYSIS_TRACKS)
            && std::thread::available_parallelism().is_ok_and(|n| n.get() >= 6);
        let mut prepared = std::collections::BTreeMap::new();
        for (index, &track) in selected.iter().enumerate() {
            if cancel.load(Ordering::Acquire) {
                stem_budget_exhausted = true;
                break;
            }
            let is_bus = track.is_group() || track.is_return();
            if let Some(j) = job {
                j.begin(track.id);
                if let Some(saved) = j.stem(track.id) {
                    attempted_ids.push(track.id);
                    if let Some(stem) = saved.review {
                        review_stems.push(stem);
                    }
                    if let Some(w) = saved.windows {
                        local_spectra.insert(track.id, w);
                    }
                    if !is_bus && musical_review && !saved.row.audible_in_mix {
                        inaudible_skipped.push(track.id);
                    }
                    if is_bus {
                        bus_reports.push(saved.row);
                    } else {
                        track_reports.push(saved.row);
                    }
                    continue;
                }
            }
            let stem_path = scratch.join(format!("track-{}.wav", track.id));
            let failure = |stage: &str, error: String| {
                json!({
                    "track_id": track.id, "name": track.name, "stage": stage, "error": error
                })
            };
            if let Some(reason) = gaps.blocks(project, track) {
                // Its batch may have rendered it before the cause was known.
                prepared.remove(&track.id);
                let _ = std::fs::remove_file(scratch.join(format!("track-{}.wav", track.id)));
                attempted_ids.push(track.id);
                stem_failures.push(failure("plugin", reason));
                continue;
            }
            let tap = Tap::of(track);
            let render_project = stems::render_project(
                &stem_project,
                track.id,
                stem_settings.full_graph,
                config.auto_plugin_tail,
            );
            if matches!(render_project, std::borrow::Cow::Owned(_)) {
                reduced_graph_renders += 1;
            }
            let stem_opts = ExportOptions {
                allow_missing_media: false,
                ..options
            };
            let stem_result = if parallel {
                if prepared.is_empty() {
                    let next: Vec<_> = selected[index..]
                        .iter()
                        .copied()
                        .filter(|track| !gaps.touch(project, track))
                        .collect();
                    prepared = jobs::render_batch(
                        &stem_project,
                        scratch,
                        stem_cfg,
                        stem_opts,
                        &next,
                        job.unwrap(),
                    );
                }
                prepared
                    .remove(&track.id)
                    .ok_or("Missing parallel stem result")?
            } else if let Some(renderer) = job.and_then(|j| j.outside(project, tap)) {
                renderer.render(
                    render_project.as_ref(),
                    &stem_path,
                    stem_cfg,
                    stem_opts,
                    tap,
                )
            } else if is_bus {
                render_bus(
                    render_project.as_ref(),
                    &stem_path,
                    stem_cfg,
                    stem_opts,
                    &[track.id],
                )
            } else {
                render_stem(
                    render_project.as_ref(),
                    &stem_path,
                    stem_cfg,
                    stem_opts,
                    &[track.id],
                )
            };
            gaps.learn(project, tap, &stem_result);
            let stem_summary = match stem_result {
                Ok(summary) => summary,
                Err(ExportError::Cancelled) if cancel.load(Ordering::Acquire) => {
                    stem_budget_exhausted = true;
                    break;
                }
                Err(ExportError::Cancelled) => return Err(ExportError::Cancelled.to_string()),
                // A different render failure racing the hard deadline is
                // not evidence that ordinary optional cancellation completed
                // safely. Preserve the existing conservative abort rule.
                Err(_) if cancel.load(Ordering::Acquire) => {
                    return Err(timed_out(range, analyze_tracks));
                }
                Err(err) => {
                    attempted_ids.push(track.id);
                    stem_failures.push(match gaps.blocks(project, track) {
                        Some(reason) => failure("plugin", reason),
                        None => failure("render", err.to_string()),
                    });
                    continue;
                }
            };
            // A verified Master survives deadline exhaustion in optional
            // stem analysis. A timed-out stem is not a measured or silent stem.
            attempted_ids.push(track.id);
            // The decoder owns the samples. Free the stem's disk space before
            // rendering the next track, even when this one cannot be decoded.
            let decoded = decode_audio_file(&stem_path);
            let _ = std::fs::remove_file(&stem_path);
            let stem_audio = match decoded {
                Ok(audio) => audio,
                Err(err) => {
                    stem_failures.push(failure("decode", err.to_string()));
                    continue;
                }
            };
            if let Some(j) = job
                && args.get("performance_excerpt") == Some(&Value::Bool(true))
                && args
                    .get("stem_track_ids")
                    .and_then(Value::as_array)
                    .is_some_and(|ids| ids.len() == 1 && ids[0] == track.id)
            {
                j.capture(Some(track.id), &stem_audio)?;
            }
            if let Some(j) = job
                && args.get("view") == Some(&Value::Bool(true))
            {
                j.keep_view(Some(track.id), &stem_audio)?;
            }
            let has =
                |t: &daw_core::Track| !t.clips.is_empty() || !t.playback_audio_clips().is_empty();
            let (has_content, has_content_in_range) = if is_bus {
                let deps = daw_engine::export::audible_dependency_ids(project, &[track.id]);
                let members = || deps.iter().filter_map(|id| project.track(*id));
                (members().any(has), members().any(in_range))
            } else {
                (has(track), in_range(track))
            };
            let is_audible = if is_bus {
                crate::tools::master_path_during(project, track, [start_tick, end_tick])
                    && (!any_solo
                        || track.is_return()
                        || daw_core::Track::solo_audible(track, &project.tracks))
            } else {
                audible(track)
            };
            let (peak_amp, rms_amp) = peak_and_rms(&stem_audio);
            let peak = stem_summary.peak_amplitude.max(peak_amp);
            let dry_silent = peak < SILENCE_PEAK_THRESHOLD;
            if dry_silent
                && !is_bus
                && is_audible
                && expects_signal(track)
                && crate::tools::fader_may_open_during(project, track, [start_tick, end_tick])
                && !outside::silent_without_outside_inserts(
                    render_project.as_ref(),
                    track.id,
                    |dry| {
                        let path = scratch.join(format!("before-inserts-{}.wav", track.id));
                        // A remaining sidechain can itself need a file plug-in.
                        // Don't load it into the app just to check for a rest.
                        let summary = if outside::needed(dry, tap) {
                            job.and_then(|j| j.outside(dry, tap))
                                .and_then(|r| r.render(dry, &path, stem_cfg, stem_opts, tap).ok())
                        } else {
                            render_stem(dry, &path, stem_cfg, stem_opts, &[track.id]).ok()
                        };
                        let _ = std::fs::remove_file(path);
                        summary
                    },
                )
                && let Some(reason) = gaps.silent(project, track)
            {
                stem_failures.push(failure("plugin", reason));
                continue;
            }
            if !is_bus && musical_review && !is_audible {
                inaudible_skipped.push(track.id);
            } else if !is_bus && musical_review {
                let mut stem = review::Stem::measure(
                    track.id,
                    &stem_audio,
                    usize::try_from(review_frames).unwrap_or(usize::MAX),
                );
                if let Some(routes) = &cue_routes {
                    stem.restrict_to_routes(
                        routes.get(&track.id).map(Vec::as_slice).unwrap_or_default(),
                    );
                }
                review_stems.push(stem);
            }
            let wet_only = is_audible
                && has_content_in_range
                && dry_silent
                && !crate::tools::fader_may_open_during(project, track, [start_tick, end_tick])
                && crate::tools::pre_fader_master_path_during(
                    project,
                    track,
                    [start_tick, end_tick],
                );
            // Preserve whole-stem balance (including any tail) but compare
            // local spectra only over aligned, musical-range FFT windows.
            // Reuse the existing spectrum pass for the normal no-tail case.
            let local_frames = (review_frames as usize).min(stem_audio.frame_count());
            // A return or insert can still be sounding in a gap between
            // clips. Inspect its rendered samples inside the musical range,
            // excluding the optional export tail below.
            let compare =
                is_audible && !dry_silent && (musical_review || (!is_bus && has_content_in_range));
            let count = if musical_review {
                review_windows(local_frames)
            } else {
                96
            };
            let reuse = compare && local_frames == stem_audio.frame_count();
            let (spectral_balance, windows) = measure_spectrum(
                stem_audio.sample_rate,
                stem_audio.left_slice(),
                stem_audio.right_slice(),
                Some(if reuse { count } else { 96 }),
                reuse,
            );
            if compare {
                let mut windows = if reuse {
                    windows
                } else {
                    measure_spectrum(
                        stem_audio.sample_rate,
                        &stem_audio.left_slice()[..local_frames],
                        &stem_audio.right_slice()[..local_frames],
                        Some(count),
                        true,
                    )
                    .1
                };
                if !is_bus && let Some(routes) = &cue_routes {
                    let spans = routes.get(&track.id).map(Vec::as_slice).unwrap_or_default();
                    for window in &mut windows {
                        if !window_inside_route(spans, window.start, window.len) {
                            // Preserve alignment of all sampled FFT windows.
                            window.activity = 0;
                        }
                    }
                }
                local_spectra.insert(track.id, windows);
            }
            let report = TrackAnalysisDto {
                track_id: track.id,
                name: track.name.clone(),
                muted: track.muted,
                audible_in_mix: is_audible,
                wet_only,
                has_content,
                has_content_in_range,
                peak_dbfs: amp_to_db(peak),
                rms_dbfs: amp_to_db(rms_amp),
                spectral_balance,
                silent_warning: !is_bus
                    && is_audible
                    && dry_silent
                    && !wet_only
                    && expects_signal(track),
            };
            if let Some(j) = job {
                j.save_stem(jobs::Measured {
                    row: report.clone(),
                    review: if !is_bus && musical_review && is_audible {
                        review_stems.last().cloned()
                    } else {
                        None
                    },
                    windows: local_spectra.get(&track.id).cloned(),
                });
            }
            if is_bus {
                bus_reports.push(report);
            } else {
                track_reports.push(report);
            }
        }
    }

    if let Some(j) = job {
        j.save_gaps(&gaps);
    }
    let mut omissions = summary.omissions.clone();
    omissions.extend(gaps.omissions());
    // Levels without a failed plug-in say nothing about the finished mix.
    let incomplete_mix = gaps.incomplete_mix();
    stem_budget_exhausted |=
        analyze_tracks && attempted_ids.len() < selected.len() && cancel.load(Ordering::Acquire);
    let mut diagnostics = Vec::new();
    let measured_ids: Vec<_> = track_reports
        .iter()
        .chain(&bus_reports)
        .map(|t| t.track_id)
        .collect();
    let planned_ids: Vec<_> = planned.iter().map(|t| t.id).collect();
    let pending_ids: Vec<_> = planned_ids
        .iter()
        .skip(stem_settings.offset)
        .filter(|id| !attempted_ids.contains(id))
        .copied()
        .collect();
    let measured_count = measured_ids.len();
    let source_ids: Vec<_> = eligible.iter().map(|t| t.id).collect();
    let bus_routes: Vec<_> = bus_reports.iter().filter_map(|row| {
        let bus=project.track(row.track_id)?;
        let deps=daw_engine::export::audible_dependency_ids(project,&[bus.id]);
        Some(json!({"track_id":bus.id, "kind":if bus.is_return() {"return"} else {"group"},
            "direct_source_ids": eligible.iter().filter(|t| t.output_bus==Some(bus.id)).map(|t| t.id).collect::<Vec<_>>(),
            "dependency_source_ids": deps.iter().filter(|id| source_ids.contains(id)).copied().collect::<Vec<_>>(),
            "interpretation":"native isolated tap dependencies (may include detector-only or indirect sources); use these IDs for a smaller targeted page"}))
    }).collect();
    let uncovered_direct_source_ids: Vec<u64> = if stem_scope == "buses" && analyze_tracks {
        eligible
            .iter()
            .filter(|t| !stems::plays_through_bus(project, t))
            .map(|t| t.id)
            .collect()
    } else {
        Vec::new()
    };
    let next_offset = if analyze_tracks {
        pending_ids
            .first()
            .and_then(|id| planned_ids.iter().position(|other| other == id))
    } else {
        None
    };
    if stem_budget_exhausted {
        let master_note = if omissions.is_empty() {
            "Master is complete."
        } else {
            "Incomplete Master (media omitted) was published."
        };
        diagnostics.push(format!("{master_note} The optional stem page reached its time budget; unmeasured {} are not silent. Request pending_ids in a smaller page.", if stem_scope == "buses" { "buses" } else { "tracks" }));
    } else if analyze_tracks && !pending_ids.is_empty() {
        diagnostics.push("Stem coverage is a bounded page. Request pending_ids or next_offset for the next diagnostics; missing measurements are not a pass.".into());
    }
    if stem_scope == "buses" && analyze_tracks {
        diagnostics.push("Bus-first evidence: group/return stems include their own processing but omit the processed Master. Compare a targeted source page before changing an individual track; bus contributions are not additive measurements of the final mix.".into());
        if !uncovered_direct_source_ids.is_empty() {
            diagnostics.push(format!(
                "{} source track(s) bypass the measured buses (e.g. direct-to-Master). Request uncovered_direct_source_ids via stem_track_ids or stem_scope:\"tracks\" to inspect them.",
                uncovered_direct_source_ids.len()
            ));
        }
    }
    for gap in &gaps.0 {
        diagnostics.push(gap.message.clone());
    }
    if incomplete_mix {
        diagnostics.push("The mix levels leave out what failed above. Don't judge loudness, headroom or clipping from them.".into());
    }
    if !incomplete_mix && mix.mono_loss_db.is_some_and(|loss| loss > 6.) {
        diagnostics.push(
            "The mix loses more than 6 dB in mono. Check polarity and stereo widening.".into(),
        );
    }
    if !summary.omissions.is_empty() {
        diagnostics.push(format!("Incomplete bounce: {} media source(s) omitted. See omissions; level and spectrum describe only the audio that rendered.",summary.omissions.len()));
    }
    if mix.clipped && !incomplete_mix {
        diagnostics.push(format!(
            "Master clipped (peak {:.2} dBFS). Lower track levels or mount a Limiter on master.",
            mix.peak_dbfs
        ));
    }
    let headroom = mix
        .true_peak_dbtp
        .filter(|_| !incomplete_mix)
        .map(|v| if v > ceiling { "over" } else { "within" })
        .unwrap_or("unmeasured");
    if headroom == "over"
        && let Some(tp) = mix.true_peak_dbtp
    {
        diagnostics.push(format!("Master exceeds {ceiling} dBTP (estimated {tp:.2} dBTP). Lower the output and re-bounce; sample peak alone misses inter-sample overs."));
    }
    let mut loudness = loudness_verdict(
        mix.integrated_lufs.filter(|_| !incomplete_mix),
        mix.peak_amplitude,
    );
    if headroom == "over" && loudness["verdict"] == "quiet" {
        loudness["fix"] = json!(
            "Lower the output true peak first. Do not raise input drive on this master until a fresh bounce confirms headroom."
        );
    }
    if let Some(note) = loudness.get("fix").and_then(Value::as_str) {
        diagnostics.push(note.to_owned());
    }
    let mut beat_report = crate::tools::beat_report_for_bounce(project);
    // Legacy MIDI lints have whole-project scope even when audio is loop-only.
    // Never present an unrendered bar as a problem heard in this comparison.
    if matches!(range, ExportRange::LoopRegion) {
        beat_report["scope"] = json!("whole_project_not_loop");
        if musical_review {
            beat_report["verdict"] = json!(
                "Whole-project MIDI observations, not loop-audio findings. Use musical_review for this exact render range."
            );
        }
    }
    if (beat_report["partial"] == true || beat_report["warnings"].as_u64().is_some_and(|n| n > 0))
        && let Some(v) = beat_report["verdict"].as_str()
    {
        diagnostics.push(v.to_owned());
    }
    if mix.peak_amplitude < SILENCE_PEAK_THRESHOLD && !incomplete_mix {
        diagnostics.push(
            "Master output is silent. Verify clips fall inside the rendered range and instruments are producing audio."
                .to_owned(),
        );
    }
    for tr in &track_reports {
        if tr.silent_warning {
            diagnostics.push(format!(
                "Track {:?} (id {}) has clips and is unmuted, but rendered silent (check instrument/SoundFont/notes).",
                tr.name, tr.track_id
            ));
        } else if tr.wet_only {
            diagnostics.push(format!(
                "Track {:?} (id {}) has a possible wet-only path (effective fader closed with active pre-fader send to a return); its isolated dry stem is silent.",
                tr.name, tr.track_id
            ));
        }
    }

    // Broad-band overlap is only a listening cue. Require matching energy
    // in the same measured window, not just similar whole-song histograms.
    let mut overlap = Vec::new();
    for (i, left) in track_reports.iter().enumerate() {
        if !left.audible_in_mix
            || !left.has_content_in_range
            || left.silent_warning
            || left.wet_only
        {
            continue;
        }
        if left.rms_dbfs < mix.rms_dbfs - 30. {
            diagnostics.push(format!(
                "{} (#{}): RMS is over 30 dB below the mix. Check that its level is intentional.",
                left.name, left.track_id
            ));
        }
        for right in &track_reports[..i] {
            if !right.audible_in_mix
                || !right.has_content_in_range
                || right.silent_warning
                || right.wet_only
            {
                continue;
            }
            let (Some(a), Some(b)) = (
                local_spectra.get(&left.track_id),
                local_spectra.get(&right.track_id),
            ) else {
                continue;
            };
            if let Some((idx, share, window)) = strongest_overlap(a, b) {
                let band = [
                    "20–60 Hz",
                    "60–250 Hz",
                    "250–500 Hz",
                    "500 Hz–2 kHz",
                    "2–6 kHz",
                    "6–20 kHz",
                ][idx];
                let start_sample = tempo.tick_to_sample(start_tick, sample_rate);
                let ticks = [
                    tempo
                        .sample_to_tick(start_sample + window.start as u64, sample_rate)
                        .clamp(start_tick, end_tick),
                    tempo
                        .sample_to_tick(
                            start_sample + (window.start + window.len) as u64,
                            sample_rate,
                        )
                        .clamp(start_tick, end_tick),
                ];
                let seconds = [
                    tempo.tick_to_seconds(start_tick)
                        + window.start as f64 / f64::from(sample_rate),
                    (tempo.tick_to_seconds(start_tick)
                        + (window.start + window.len) as f64 / f64::from(sample_rate))
                    .min(tempo.tick_to_seconds(end_tick)),
                ];
                overlap.push(json!({"tracks":[left.track_id,right.track_id],"band":band,"shared_min_pct":round1(share as f32),"range_ticks":ticks,"song_seconds":seconds,"measurement":"sampled aligned isolated dry-stem FFT window; possible overlap, not a masking verdict"}));
                if overlap.len() <= 4 {
                    diagnostics.push(format!("{} (#{}), {} (#{}): both concentrate energy at {band} near {:.2}s. Listen together for possible masking before adjusting EQ.",left.name,left.track_id,right.name,right.track_id,seconds[0]));
                }
            }
        }
    }
    let review = musical_review.then(|| {
        let mut report = review::report(
            project,
            (start_tick, end_tick),
            &review_stems,
            eligible_source_tracks,
            !omissions.is_empty(),
            args,
        );
        report["musicianship"]["vocal_readiness"]["master_peak_headroom_db"] =
            json!(mix.true_peak_dbtp.filter(|_| !incomplete_mix).map(|v| -v));
        report["musicianship"]["vocal_readiness"]["headroom_scope"] =
            json!("Rendered output only. Check recording input gain separately.");
        report["sections"] = sections;
        report["production"] =
            diagnostics::inspect(project, (start_tick, end_tick), sample_rate, &local_spectra);
        report["audio_coverage"]["inaudible_tracks_skipped"] = json!(inaudible_skipped);
        report["audio_coverage"]["route_filter_mode"] = json!(route_filter_mode);
        let missing = source_ids
            .iter()
            .filter(|id| !measured_ids.contains(id))
            .count();
        let coverage = &mut report["audio_coverage"];
        coverage["unmeasured_count"] = json!(missing);
        // A muted or bypassed track has no cues to give. Only a part that
        // went unmeasured limits what this check can say.
        coverage["limited"] = json!(
            missing > 0
                || !stem_failures.is_empty()
                || stem_budget_exhausted
                || coverage["truncated"] == true
                || coverage["incomplete_mix"] == true
        );
        report
    });
    // The Master was fully rendered and decoded before any diagnostic
    // stems. Keep it on optional-analysis budget exhaustion. Other cases
    // retain the original hard-deadline and no-clobber publication rule.
    if !analyze_tracks || selected.is_empty() {
        check_cancelled()?;
    }
    if job.is_none() {
        tempfile::TempPath::try_from_path(staged_mix)
            .and_then(|path| path.persist_noclobber(wav_path).map_err(|err| err.error))
            .map_err(|err| format!("failed to publish bounce: {err}"))?;
        daw_core::file_io::sync_parent_dir(Path::new(wav_path));
    }

    let mut out = json!({
        "wav_path": wav_path,
        "partial": !omissions.is_empty() || !gaps.0.is_empty(), "omissions": omissions,
        "not_measured": gaps.report(),
        "range": range.label(),
        "render": {
            "range": range.label(),
            "start_tick": start_tick, "end_tick": end_tick,
            "start_sample": tempo.tick_to_sample(start_tick, sample_rate),
            "end_sample": tempo.tick_to_sample(end_tick, sample_rate),
            "sample_rate": mix.sample_rate, "frames": mix.frames,
            "format": match format {
                WavFormat::Pcm16 => "pcm16",
                WavFormat::Pcm24 => "pcm24",
                WavFormat::Float32 => "float32",
            },
            "tail_secs": tail_secs, "auto_plugin_tail": config.auto_plugin_tail,
            "tail_secs_requested": (requested_tail != tail_secs).then_some(requested_tail),
        },
        "latency_capped": summary.latency_capped,
        "stem_coverage": {
            "enabled": analyze_tracks, "limit": stem_settings.limit,
            "scope": stem_scope, "offset": stem_settings.offset, "eligible_source_tracks": eligible_source_tracks,
            "eligible_source_ids": source_ids,
            "unmeasured_source_ids": source_ids.iter().filter(|id| !measured_ids.contains(id)).copied().collect::<Vec<_>>(),
            "uncovered_direct_source_ids": uncovered_direct_source_ids,
            "eligible_ids": planned_ids, "selected_ids": selected.iter().map(|t| t.id).collect::<Vec<_>>(),
            "measured_ids": measured_ids, "pending_ids": if analyze_tracks { pending_ids } else { Vec::new() },
            "failed_ids": stem_failures.iter().filter_map(|f| f["track_id"].as_u64()).collect::<Vec<_>>(),
            "next_offset": next_offset, "attempted": attempted_ids.len(),
            "unmeasured_ids": planned_ids.iter().filter(|id| !measured_ids.contains(id)).copied().collect::<Vec<_>>(),
            "status": if !analyze_tracks {"disabled"} else if stem_budget_exhausted {"budget_exhausted"}
                else if !stem_failures.is_empty() {"page_with_failures"}
                else if measured_count == eligible_count {"complete"} else {"page_complete"},
            "reduced_graph_renders": reduced_graph_renders,
            "route_filter_mode": route_filter_mode,
            "measurements": "isolated dry stems; Master route filtering applies to cue windows, not peak or RMS",
            "bus_measurements": "isolated group/return tap including its own processing; not additive processed Master contributions",
            "eligible": eligible_count, "measured": measured_count,
            "failed": stem_failures.len(),
            "skipped": eligible_count - measured_count - stem_failures.len(),
        },
        "mix": mix,
        "loudness": loudness,
        "headroom":{"status":headroom,"ceiling_dbtp":ceiling,"measured_dbtp":mix.true_peak_dbtp},
        "beat_report": beat_report,
        "tracks": track_reports,
        "buses": bus_reports,
        "bus_routes": bus_routes,
        "stem_failures": stem_failures,
        "diagnostics": diagnostics,"spectral_overlap":overlap,
    });
    if job.is_some() {
        out.as_object_mut().unwrap().remove("wav_path");
    }
    if let Some(review) = review {
        out["musical_review"] = review;
    }
    Ok(out)
}

/// Integrated loudness a finished beat draft should land in, in LUFS.
pub const DRAFT_LUFS: (f32, f32) = (-14.0, -9.0);
/// Quieter than this, or louder than [`LOUD_LUFS`], gets a fix in the report.
const QUIET_LUFS: f32 = -16.0;
const LOUD_LUFS: f32 = -7.0;

/// Whether the bounce is too quiet or too loud for a beat draft, and how to
/// fix it. Silent bounces get no verdict: the silence diagnostic covers them.
fn loudness_verdict(integrated_lufs: Option<f32>, peak_amplitude: f32) -> Value {
    let Some(lufs) = integrated_lufs.filter(|_| peak_amplitude >= SILENCE_PEAK_THRESHOLD) else {
        return json!({"verdict": "unmeasured", "target_lufs": [DRAFT_LUFS.0, DRAFT_LUFS.1]});
    };
    let (verdict, fix) = if lufs < QUIET_LUFS {
        (
            "quiet",
            Some(format!(
                "Mix is quiet: {lufs:.1} LUFS integrated, where a finished beat draft sits around {:.0} to {:.0} LUFS. \
                 Mount a Limiter on the master (mount_plugin plugin \"limiter\", track \"master\", slot \"effect\"), \
                 keep its Ceiling at -1 dB and raise its Input Drive by about {:.0} dB, or raise the track volumes; \
                 then bounce again to confirm.",
                DRAFT_LUFS.0,
                DRAFT_LUFS.1,
                (-12.0 - lufs).clamp(1.0, 24.0),
            )),
        )
    } else if lufs > LOUD_LUFS {
        (
            "loud",
            Some(format!(
                "Mix is very loud: {lufs:.1} LUFS integrated. Heavy limiting flattens the drums; lower the master \
                 Limiter's Input Drive or the track volumes toward {:.0} to {:.0} LUFS, then bounce again.",
                DRAFT_LUFS.0, DRAFT_LUFS.1,
            )),
        )
    } else {
        ("ok", None)
    };
    let mut v = json!({
        "integrated_lufs": (f64::from(lufs) * 10.).round() / 10.,
        "target_lufs": [DRAFT_LUFS.0, DRAFT_LUFS.1],
        "verdict": verdict,
    });
    if let Some(fix) = fix {
        v["fix"] = json!(fix);
    }
    v
}

mod true_peak;

/// Computes loudness, dynamics, and spectral balance from a stereo [`DecodedAudio`].
#[must_use]
pub fn analyze_decoded_audio(audio: &DecodedAudio, summary_peak: Option<f32>) -> MixAnalysisDto {
    let left = audio.left_slice();
    let right = audio.right_slice();
    let frames = left.len().min(right.len());

    let mut meter = LoudnessMeter::new(audio.sample_rate);
    let mut momentary_max = f32::NEG_INFINITY;
    let mut short_term_max = f32::NEG_INFINITY;
    let mut peak = summary_peak.unwrap_or(0.0_f32);
    let mut sum_sq = 0.0_f64;
    let (mut ll, mut rr, mut lr) = (0_f64, 0_f64, 0_f64);

    for i in 0..frames {
        let l = left[i];
        let r = right[i];
        peak = peak.max(l.abs()).max(r.abs());
        ll += f64::from(l).powi(2);
        rr += f64::from(r).powi(2);
        lr += f64::from(l) * f64::from(r);
        sum_sq = ll + rr;
        meter.push_frame(l, r);
        let (momentary, short_term) = meter.complete_window_lufs();
        if let Some(m) = momentary {
            momentary_max = momentary_max.max(m);
        }
        if let Some(st) = short_term {
            short_term_max = short_term_max.max(st);
        }
    }

    let rms = if frames > 0 {
        (sum_sq / (frames as f64 * 2.0)).sqrt() as f32
    } else {
        0.0
    };
    let tp = true_peak::stereo(audio);
    let peak_dbfs = amp_to_db(peak);
    let rms_dbfs = amp_to_db(rms);
    let crest_factor_db = (peak_dbfs - rms_dbfs).max(0.0);

    let to_opt = |v: f32| (v.is_finite() && v > -90.0).then_some((v * 10.0).round() / 10.0);

    MixAnalysisDto {
        sample_rate: audio.sample_rate,
        frames,
        duration_secs: audio.duration_secs(),
        peak_amplitude: peak,
        true_peak_dbtp: tp.map(|v| 20. * v.max(1e-6).log10()),
        true_peak_over: tp.map(|v| v > 1.),
        peak_dbfs: round1(peak_dbfs),
        rms_dbfs: round1(rms_dbfs),
        crest_factor_db: round1(crest_factor_db),
        stereo_correlation: (ll * rr > 0.).then(|| (lr / (ll * rr).sqrt()).clamp(-1., 1.) as f32),
        mono_loss_db: (sum_sq > 0.)
            .then(|| round1((-10. * (0.5 + lr / sum_sq).clamp(1e-12, 1.).log10()) as f32)),
        clipped: peak >= 1.0,
        integrated_lufs: to_opt(meter.integrated_lufs()),
        short_term_max_lufs: to_opt(short_term_max),
        momentary_max_lufs: to_opt(momentary_max),
        spectral_balance: compute_spectral_balance(
            audio.sample_rate,
            &left[..frames],
            &right[..frames],
            None,
        ),
    }
}

/// Use the shared bounded route partition in sample rather than tick
/// coordinates, matching the exact bounce origin. An isolated dry-stem
/// cue is credible only if the complete measurement window fits an open
/// route; omitting a gate-crossing window is not a verdict of no masking.
/// Active bus/master devices can store or delay signal, so retain
/// conservative coverage instead of treating their gain gates as a
/// sample-accurate reconstruction of downstream audio.
fn cue_sample_routes(
    project: &Project,
    start: u64,
    end: u64,
    rate: u32,
) -> (Option<crate::tools::RouteSpans>, &'static str) {
    let has_downstream_processing = if project.master_effects.iter().any(|cfg| !cfg.bypassed) {
        true
    } else {
        let reachable = daw_engine::export::master_render_dependency_ids(project);
        project.tracks.iter().any(|t| {
            (t.is_group() || t.is_return())
                && reachable.contains(&t.id)
                && t.clap_effects.iter().any(|cfg| !cfg.bypassed)
        })
    };
    if has_downstream_processing {
        return (None, "conservative_downstream_processing");
    }
    let (mut routes, partial) = crate::tools::master_route_spans(project, start, end);
    if partial {
        return (None, "conservative_route_budget");
    }
    let tempo = project.tempo_map();
    let origin = tempo.tick_to_sample(start, rate);
    for spans in routes.values_mut() {
        for (a, b) in &mut *spans {
            *a = tempo.tick_to_sample(*a, rate).saturating_sub(origin);
            *b = tempo.tick_to_sample(*b, rate).saturating_sub(origin);
        }
        spans.retain(|(a, b)| a < b);
    }
    (Some(routes), "time_local_gain_routes")
}

/// Half-open sample window fully covered by one of the sorted route spans.
fn window_inside_route(spans: &[(u64, u64)], start: usize, len: usize) -> bool {
    let start = start as u64;
    let end = start.saturating_add(len as u64);
    let i = spans.partition_point(|&(_, to)| to <= start);
    len > 0
        && spans
            .get(i)
            .is_some_and(|&(from, to)| from <= start && end <= to)
}

/// One sampled FFT window. Small, bounded and aligned across stems, without
/// holding decoded stems in memory. Activity uses ~20ms peak blocks; a
/// shared active block and similar local energy are necessary for a cue.
#[derive(Clone)]
struct SpectrumWindow {
    start: usize,
    len: usize,
    bands: [f64; 6],
    power: f64,
    activity: u64,
    narrow: [f32; diagnostics::N],
    peak: f32,
    mid_ratio: f32,
    attack: Option<(usize, u64)>,
}

fn strongest_overlap<'a>(
    left: &'a [SpectrumWindow],
    right: &[SpectrumWindow],
) -> Option<(usize, f64, &'a SpectrumWindow)> {
    let mut best = None::<(usize, f64, &SpectrumWindow, f64)>;
    for (a, b) in left.iter().zip(right) {
        if a.start != b.start
            || a.len != b.len
            || a.activity & b.activity == 0
            || a.power.min(b.power) < 3.1623e-6
            || a.power.max(b.power) > a.power.min(b.power) * 10_f64.powf(1.2)
        {
            continue;
        }
        let Some((idx, share)) = a
            .bands
            .iter()
            .zip(&b.bands)
            .enumerate()
            .map(|(idx, (&x, &y))| (idx, x.min(y)))
            .max_by(|a, b| a.1.total_cmp(&b.1))
        else {
            continue;
        };
        let strength = a.power.min(b.power);
        if share >= 40.
            && best
                .as_ref()
                .is_none_or(|old| strength > old.3 || (strength == old.3 && share > old.1))
        {
            best = Some((idx, share, a, strength));
        }
    }
    best.map(|(idx, share, window, _)| (idx, share, window))
}

pub(crate) fn compute_spectral_balance(
    sample_rate: u32,
    left: &[f32],
    right: &[f32],
    max_windows: Option<usize>,
) -> SpectralBalanceDto {
    measure_spectrum(sample_rate, left, right, max_windows, false).0
}

/// Windows for a listening review of `frames`. A sustained overlap is a run
/// of adjoining windows, so a long song needs more of them, not wider gaps.
fn review_windows(frames: usize) -> usize {
    frames.div_ceil(FFT_SIZE).clamp(4096, MAX_REVIEW_WINDOWS)
}

fn measure_spectrum(
    sample_rate: u32,
    left: &[f32],
    right: &[f32],
    max_windows: Option<usize>,
    capture_windows: bool,
) -> (SpectralBalanceDto, Vec<SpectrumWindow>) {
    let mut captured = Vec::new();
    if left.is_empty() || sample_rate == 0 {
        return (
            SpectralBalanceDto {
                sub_20_60_hz_pct: 0.0,
                bass_60_250_hz_pct: 0.0,
                low_mid_250_500_hz_pct: 0.0,
                mid_500_2k_hz_pct: 0.0,
                presence_2k_6k_hz_pct: 0.0,
                air_6k_20k_hz_pct: 0.0,
            },
            captured,
        );
    }

    let hann: Vec<f32> = (0..FFT_SIZE)
        .map(|i| {
            let phase = 2.0 * std::f32::consts::PI * i as f32 / FFT_SIZE as f32;
            0.5 * (1.0 - phase.cos())
        })
        .collect();
    let fft = FftPlanner::<f32>::new().plan_fft_forward(FFT_SIZE);
    let mut window = vec![Complex32::default(); FFT_SIZE];
    let mut scratch = vec![Complex32::default(); fft.get_inplace_scratch_len()];
    let mut bands = [0.0_f64; 6];
    let bin_hz = f64::from(sample_rate) / FFT_SIZE as f64;

    let mut pos = 0_usize;
    loop {
        if pos >= left.len() && pos > 0 {
            break;
        }
        let mut local = [0.0_f64; 6];
        let mut narrow = [0f64; diagnostics::N];
        // Sum the independent channel powers, never a phase-sensitive mono fold-down.
        for channel in [left, right] {
            for i in 0..FFT_SIZE {
                window[i] =
                    Complex32::new(channel.get(pos + i).copied().unwrap_or(0.0) * hann[i], 0.);
            }
            fft.process_with_scratch(&mut window, &mut scratch);
            for (bin, mag) in window[..FFT_SIZE / 2].iter().enumerate().skip(1) {
                let hz = bin as f64 * bin_hz;
                let energy = f64::from(mag.norm_sqr());
                let band_idx = if (20.0..60.0).contains(&hz) {
                    Some(0)
                } else if (60.0..250.0).contains(&hz) {
                    Some(1)
                } else if (250.0..500.0).contains(&hz) {
                    Some(2)
                } else if (500.0..2000.0).contains(&hz) {
                    Some(3)
                } else if (2000.0..6000.0).contains(&hz) {
                    Some(4)
                } else if (6000.0..=20000.0).contains(&hz) {
                    Some(5)
                } else {
                    None
                };
                if let Some(idx) = band_idx {
                    bands[idx] += energy;
                    if capture_windows {
                        local[idx] += energy;
                        let k = diagnostics::EDGES.partition_point(|&f| f as f64 <= hz);
                        narrow[k.saturating_sub(1).min(diagnostics::N - 1)] += energy;
                    }
                }
            }
        }
        if capture_windows {
            let len = FFT_SIZE.min(left.len().min(right.len()).saturating_sub(pos));
            if len > 0 {
                let total = local.iter().sum::<f64>();
                if total > 0. {
                    local.iter_mut().for_each(|x| *x = *x * 100. / total);
                }
                let block = (sample_rate as usize / 50).max(FFT_SIZE.div_ceil(64));
                let mut activity = 0_u64;
                let mut peak = 0f32;
                let mut mid = 0f64;
                let mut sum = 0.0;
                for (i, (l, r)) in left[pos..pos + len]
                    .chunks(block)
                    .zip(right[pos..pos + len].chunks(block))
                    .enumerate()
                {
                    for (&x, &y) in l.iter().zip(r) {
                        if x.is_finite() && y.is_finite() {
                            sum += (f64::from(x).powi(2) + f64::from(y).powi(2)) * 0.5;
                            peak = peak.max(x.abs()).max(y.abs());
                            mid += f64::from((x + y) * 0.5).powi(2);
                            if x.abs().max(y.abs()) > 0.00178 {
                                activity |= 1 << i;
                            }
                        }
                    }
                }
                // Compare exact 5 ms stereo segments from high-crest peaks.
                // Keep only a fingerprint, and deduplicate overlapping windows later.
                let attack = if peak > 0.01 && f64::from(peak).powi(2) * len as f64 > sum * 6.3 {
                    use std::hash::{DefaultHasher, Hasher};
                    let at = (pos..pos + len).find(|&i| left[i].abs().max(right[i].abs()) == peak);
                    at.and_then(|i| {
                        let end = i + (sample_rate as usize / 200).max(1);
                        if end > left.len().min(right.len()) {
                            return None;
                        }
                        let mut h = DefaultHasher::new();
                        for (&x, &y) in left[i..end].iter().zip(&right[i..end]) {
                            h.write_u32(x.to_bits());
                            h.write_u32(y.to_bits());
                        }
                        Some((i, h.finish()))
                    })
                } else {
                    None
                };
                captured.push(SpectrumWindow {
                    attack,
                    start: pos,
                    len,
                    bands: local,
                    power: sum / len as f64,
                    activity,
                    narrow: narrow.map(|v| (v / total.max(1e-30)) as f32),
                    peak,
                    mid_ratio: (mid / sum.max(1e-30)) as f32,
                });
            }
        }
        if pos + FFT_SIZE >= left.len() {
            break;
        }
        pos += max_windows.map_or(FFT_HOP, |count| {
            FFT_HOP.max(left.len().div_ceil(count.max(1)))
        });
    }

    let total: f64 = bands.iter().sum();
    let pct = |energy: f64| -> f32 {
        if total > 0.0 {
            round1((energy / total * 100.0) as f32)
        } else {
            0.0
        }
    };

    (
        SpectralBalanceDto {
            sub_20_60_hz_pct: pct(bands[0]),
            bass_60_250_hz_pct: pct(bands[1]),
            low_mid_250_500_hz_pct: pct(bands[2]),
            mid_500_2k_hz_pct: pct(bands[3]),
            presence_2k_6k_hz_pct: pct(bands[4]),
            air_6k_20k_hz_pct: pct(bands[5]),
        },
        captured,
    )
}

fn peak_and_rms(audio: &DecodedAudio) -> (f32, f32) {
    let left = audio.left_slice();
    let right = audio.right_slice();
    let frames = left.len().min(right.len());
    let mut peak = 0.0_f32;
    let mut sum_sq = 0.0_f64;
    for i in 0..frames {
        let l = left[i];
        let r = right[i];
        peak = peak.max(l.abs()).max(r.abs());
        sum_sq += f64::from(l) * f64::from(l) + f64::from(r) * f64::from(r);
    }
    let rms = if frames > 0 {
        (sum_sq / (frames as f64 * 2.0)).sqrt() as f32
    } else {
        0.0
    };
    (peak, rms)
}

fn amp_to_db(amp: f32) -> f32 {
    if amp <= 1e-6 {
        -120.0
    } else {
        round1(20.0 * amp.log10())
    }
}

fn round1(v: f32) -> f32 {
    (v * 10.0).round() / 10.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::call_tool_with_discovery;
    use crate::tools::tests::TestHost;
    use std::fs;

    #[test]
    fn timeout_next_steps_respect_the_actual_range_and_disabled_stems() {
        for range in [ExportRange::FullSong, ExportRange::LoopRegion] {
            for analyze_tracks in [false, true] {
                let msg = timed_out(range, analyze_tracks);
                assert!(msg.contains("45 s limit") && msg.contains("no new WAV"));
                assert_eq!(msg.contains("analyze_tracks: false"), analyze_tracks);
                assert_eq!(
                    msg.contains("Shorten the current loop"),
                    range == ExportRange::LoopRegion
                );
                assert_eq!(
                    msg.contains("Set a shorter loop"),
                    range == ExportRange::FullSong
                );
            }
        }
    }

    fn short_loop() -> Project {
        let mut project = Project::demo_4bar();
        project.transport.loop_region.enabled = true;
        project.transport.loop_region.end_tick = 480;
        project
    }

    #[test]
    fn large_session_stem_pages_target_late_sources_and_buses() {
        let mut p = short_loop();
        let first = p.tracks[0].id;
        let bus = p.add_group_track("Drums").unwrap();
        assert!(p.set_output_bus(first, Some(bus)));
        for i in 0..19 {
            let id = p.add_track(format!("Layer {i}")).unwrap();
            assert!(p.set_output_bus(id, Some(bus)));
        }
        let late = p.tracks.last().unwrap().id;
        let dir = tempfile::tempdir().unwrap();
        let run = |name: &str, args: Value| {
            let mut args = args.as_object().unwrap().clone();
            args.insert("output_path".into(), json!(dir.path().join(name)));
            args.insert("tail_secs".into(), json!(0));
            bounce_and_analyze_project(&p, None, &args).unwrap()
        };
        let explicit = run("explicit.wav", json!({"stem_track_ids":[late]}));
        assert_eq!(explicit["tracks"].as_array().unwrap().len(), 1);
        assert_eq!(explicit["tracks"][0]["track_id"], late);
        let page = run(
            "page.wav",
            json!({"stem_scope":"tracks","stem_offset":16,"stem_limit":2}),
        );
        assert_eq!(page["tracks"].as_array().unwrap().len(), 2);
        assert_eq!(page["stem_coverage"]["next_offset"], 18);
        let overview = run("buses.wav", json!({}));
        assert_eq!(overview["stem_coverage"]["scope"], "buses");
        assert_eq!(overview["buses"][0]["track_id"], bus);
        assert!(overview["tracks"].as_array().unwrap().is_empty());
        assert_eq!(overview["stem_coverage"]["eligible_source_tracks"], 20);
        assert_eq!(
            overview["bus_routes"][0]["dependency_source_ids"]
                .as_array()
                .unwrap()
                .len(),
            20
        );
        assert_eq!(
            overview["stem_coverage"]["unmeasured_source_ids"]
                .as_array()
                .unwrap()
                .len(),
            20
        );
    }

    #[test]
    fn diagnostic_selection_rejects_unknown_duplicate_or_incompatible_ids() {
        let mut p = short_loop();
        let source = p.tracks[0].id;
        let group = p.add_group_track("Bus").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("must-not-publish.wav");
        for args in [
            json!({"stem_track_ids":[source,source]}),
            json!({"stem_track_ids":[group],"stem_scope":"tracks"}),
            json!({"stem_track_ids":[0]}),
            json!({"stem_track_ids":[u64::MAX]}),
            json!({"stem_limit":0}),
            json!({"stem_limit":17}),
            json!({"stem_offset":128}),
            json!({"stem_offset":1,"stem_scope":"tracks"}),
            json!({"stem_offset":1,"stem_scope":"buses"}),
            json!({"analyze_tracks":false,"stem_track_ids":[source]}),
        ] {
            let mut args = args.as_object().unwrap().clone();
            args.insert("output_path".into(), json!(path));
            assert!(
                bounce_and_analyze_project(&p, None, &args).is_err(),
                "{args:?}"
            );
            assert!(!path.exists());
        }
    }

    #[test]
    fn auto_scope_falls_back_to_tracks_when_buses_cover_no_sources() {
        let mut p = short_loop();
        for i in 0..17 {
            p.add_track(format!("Direct {i}")).unwrap();
        }
        let _unused = p.add_return_track("Unused Return").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let args = json!({"output_path": dir.path().join("auto.wav"), "tail_secs": 0});
        let report = bounce_and_analyze_project(&p, None, args.as_object().unwrap()).unwrap();
        assert_eq!(report["stem_coverage"]["scope"], "tracks");
        assert_eq!(report["tracks"].as_array().unwrap().len(), 16);
    }

    #[test]
    fn auto_scope_measures_tracks_unless_buses_carry_every_source() {
        let mut p = short_loop();
        let grouped = p.tracks[0].id;
        let bus = p.add_group_track("Group").unwrap();
        assert!(p.set_output_bus(grouped, Some(bus)));
        let reverb = p.add_return_track("Reverb").unwrap();
        let direct: Vec<u64> = (0..17)
            .map(|i| p.add_track(format!("Direct {i}")).unwrap())
            .collect();
        // A reverb send does not put a track's own sound on a bus.
        assert!(p.set_send_level(direct[0], reverb, 0.3));
        let dir = tempfile::tempdir().unwrap();
        let run = |p: &Project, name: &str, scope: &str| {
            let args =
                json!({"output_path": dir.path().join(name), "tail_secs": 0, "stem_scope": scope});
            bounce_and_analyze_project(p, None, args.as_object().unwrap()).unwrap()
        };
        let partial = run(&p, "partial.wav", "auto");
        assert_eq!(partial["stem_coverage"]["scope"], "tracks");
        assert_ne!(partial["stem_coverage"]["status"], "complete");
        assert_eq!(partial["stem_coverage"]["next_offset"], 16);
        let buses = run(&p, "buses.wav", "buses");
        assert_eq!(
            buses["stem_coverage"]["uncovered_direct_source_ids"]
                .as_array()
                .unwrap()
                .len(),
            17
        );
        for id in &direct {
            assert!(p.set_output_bus(*id, Some(bus)));
        }
        let covered = run(&p, "covered.wav", "auto");
        assert_eq!(covered["stem_coverage"]["scope"], "buses");
    }

    #[test]
    fn diagnostic_bus_tap_respects_solo_gates() {
        let mut p = short_loop();
        let quiet = p.tracks[0].id;
        let loud = p.add_track("Loud").unwrap();
        let bus = p.add_group_track("Bus").unwrap();
        assert!(p.set_output_bus(quiet, Some(bus)));
        assert!(p.set_output_bus(loud, Some(bus)));
        p.track_mut(quiet).unwrap().volume = 0.05;
        p.track_mut(quiet).unwrap().solo = true;
        p.track_mut(loud).unwrap().volume = 0.9;
        let clip = p.add_clip(loud, "Loud notes", 0, 1920).unwrap();
        p.add_note(loud, clip, 60, 120, 0, 960).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let solo_args = json!({
            "output_path": dir.path().join("solo.wav"),
            "stem_track_ids": [bus],
            "tail_secs": 0
        });
        let solo_report =
            bounce_and_analyze_project(&p, None, solo_args.as_object().unwrap()).unwrap();
        let solo_rms = solo_report["buses"][0]["rms_dbfs"].as_f64().unwrap();
        p.track_mut(loud).unwrap().muted = true;
        let muted_args = json!({
            "output_path": dir.path().join("muted.wav"),
            "stem_track_ids": [bus],
            "tail_secs": 0
        });
        let muted_report =
            bounce_and_analyze_project(&p, None, muted_args.as_object().unwrap()).unwrap();
        let muted_rms = muted_report["buses"][0]["rms_dbfs"].as_f64().unwrap();
        assert!(
            (solo_rms - muted_rms).abs() < 0.1,
            "solo bus tap leaked excluded sibling: solo={solo_rms} vs muted={muted_rms}"
        );
    }

    #[test]
    fn muted_disconnected_return_effect_does_not_disable_route_filtering() {
        let mut p = short_loop();
        let ret = p.add_return_track("MutedFX").unwrap();
        let (fx, _) = crate::plugins::resolve_plugin_mount("reverb", &[], Some(false)).unwrap();
        p.track_mut(ret).unwrap().clap_effects.push(fx);
        p.track_mut(ret).unwrap().muted = true;
        let (_, mode) = cue_sample_routes(&p, 0, 1920, 48_000);
        assert_eq!(mode, "time_local_gain_routes");
    }

    #[test]
    fn stem_watchdog_keeps_completed_master_and_reports_unattempted_tracks() {
        let mut p = short_loop();
        let first = p.tracks[0].id;
        let other = p.add_track("Other").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let wav = dir.path().join("master.wav");
        let args = json!({"output_path": wav, "tail_secs":0});
        let out = bounce_with_stem_renderer(
            &p,
            None,
            args.as_object().unwrap(),
            None,
            |project, path, config, options, ids| {
                if ids == [other] {
                    options.cancel.unwrap().store(true, Ordering::Release);
                    Err(ExportError::Cancelled)
                } else {
                    export_tracks_to_wav(project, path, config, options, ids)
                }
            },
        )
        .unwrap();
        assert!(wav.exists());
        assert_eq!(out["partial"], false);
        assert_eq!(out["stem_coverage"]["status"], "budget_exhausted");
        assert_eq!(out["stem_coverage"]["measured_ids"], json!([first]));
        assert_eq!(out["stem_coverage"]["pending_ids"], json!([other]));
    }

    #[test]
    fn spectral_overlap_requires_matching_frequency_at_the_same_time() {
        let mut p = Project::demo_4bar();
        p.tracks[0].clips.clear();
        p.transport.bpm = 120.;
        let left = p.tracks[0].id;
        let right = p.add_track("Reply").unwrap();
        for id in [left, right] {
            let t = p.track_mut(id).unwrap();
            t.patch.waveform = daw_core::Waveform::Sine;
            t.patch.adsr.release_secs = 0.025;
            t.patch.gain = 0.45;
            t.volume = 0.6;
        }
        let a = p.add_clip(left, "Call", 0, 15_360).unwrap();
        let b = p.add_clip(right, "Reply", 0, 15_360).unwrap();
        p.add_note(left, a, 45, 90, 0, 6_800).unwrap();
        let high = p.add_note(left, a, 84, 90, 8_100, 1_900).unwrap();
        p.add_note(right, b, 48, 90, 7_680, 6_800).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let report = |p: &Project, name: &str| {
            let args = json!({"output_path":dir.path().join(name), "range":"song", "tail_secs":0., "analyze_tracks":true});
            bounce_and_analyze_project(p, None, args.as_object().unwrap()).unwrap()
        };
        let separated = report(&p, "separated.wav");
        assert!(
            separated["spectral_overlap"].as_array().unwrap().is_empty(),
            "{}",
            separated["spectral_overlap"]
        );
        // Keep the same timings and make the overlapping notes genuinely low.
        p.track_mut(left).unwrap().clips[0]
            .notes
            .iter_mut()
            .find(|n| n.id == high)
            .unwrap()
            .pitch = 43;
        let together = report(&p, "together.wav");
        assert!(
            together["spectral_overlap"]
                .as_array()
                .unwrap()
                .iter()
                .any(|cue| cue["band"] == "60–250 Hz"),
            "{}",
            together["spectral_overlap"]
        );
    }

    // The mixer alternation is encoded only in the downstream group gates.
    // Isolated dry stems still contain both written basses in both bars.
    fn gate_case() -> (Project, u64, u64, u64, u64) {
        let mut p = Project::demo_4bar();
        p.tracks.clear();
        p.transport.bpm = 120.;
        let left = p.add_track("Copper").unwrap();
        let right = p.add_track("Indigo").unwrap();
        let a = p.add_group_track("A").unwrap();
        let b = p.add_group_track("B").unwrap();
        assert!(p.set_output_bus(left, Some(a)));
        assert!(p.set_output_bus(right, Some(b)));
        for id in [left, right] {
            let t = p.track_mut(id).unwrap();
            t.patch.waveform = daw_core::Waveform::Sine;
            t.patch.adsr.release_secs = 0.025;
            t.patch.gain = 0.45;
            t.volume = 0.6;
            for bar in 0..2 {
                let clip = p
                    .add_clip(id, format!("Bar {bar}"), bar * 3840, 3840)
                    .unwrap();
                p.add_note(id, clip, if id == left { 40 } else { 43 }, 88, 120, 1440)
                    .unwrap();
                p.add_note(id, clip, if id == left { 47 } else { 48 }, 83, 1900, 1440)
                    .unwrap();
            }
        }
        (p, left, right, a, b)
    }

    fn gate_lane(points: &[(u64, f32)]) -> daw_core::AutomationLane {
        let mut lane = daw_core::AutomationLane {
            enabled: true,
            ..Default::default()
        };
        for &(tick, value) in points {
            lane.insert_point(tick, value);
        }
        lane
    }

    fn gate_review(p: &Project, file: &Path) -> Value {
        let args = json!({"output_path":file,"range":"song","tail_secs":0.,"format":"pcm16","analyze_tracks":true,"musical_review":true});
        bounce_and_analyze_project(p, None, args.as_object().unwrap()).unwrap()
    }

    fn has_low_masking(report: &Value) -> bool {
        report["musical_review"]["cues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|cue| cue["code"] == "possible_low_masking")
    }

    #[test]
    fn alternate_group_gates_do_not_report_simultaneous_bass_overlap() {
        let (mut p, left, right, a, b) = gate_case();
        p.track_mut(a).unwrap().volume_automation =
            gate_lane(&[(0, 0.75), (3500, 0.75), (3550, 0.), (7680, 0.)]);
        p.track_mut(b).unwrap().volume_automation =
            gate_lane(&[(0, 0.), (3840, 0.), (3880, 0.75), (7680, 0.75)]);
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("base.wav");
        let report = gate_review(&p, &old);
        let mut control = p.clone();
        control.track_mut(left).unwrap().clips[1].muted = true;
        control.track_mut(right).unwrap().clips[0].muted = true;
        let expected = dir.path().join("control.wav");
        let ref_report = gate_review(&control, &expected);
        assert_eq!(fs::read(&old).unwrap(), fs::read(expected).unwrap());
        assert!(
            ref_report["spectral_overlap"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert!(!has_low_masking(&ref_report));
        assert!(
            report["spectral_overlap"].as_array().unwrap().is_empty(),
            "{}",
            report["spectral_overlap"]
        );
        assert!(!has_low_masking(&report));
        assert_eq!(
            report["tracks"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|t| t["audible_in_mix"] == true)
                .count(),
            2
        );
        p.track_mut(a).unwrap().volume_automation.enabled = false;
        p.track_mut(b).unwrap().volume_automation.enabled = false;
        let open = dir.path().join("open.wav");
        let positive = gate_review(&p, &open);
        assert_ne!(fs::read(old).unwrap(), fs::read(open).unwrap());
        assert!(!positive["spectral_overlap"].as_array().unwrap().is_empty());
        assert!(has_low_masking(&positive));
    }

    #[test]
    fn disjoint_source_and_group_gates_do_not_report_audible_bass_or_masking() {
        let (mut p, left, right, a, b) = gate_case();
        p.track_mut(left).unwrap().volume_automation =
            gate_lane(&[(0, 0.6), (3500, 0.6), (3550, 0.), (7680, 0.)]);
        p.track_mut(a).unwrap().volume_automation =
            gate_lane(&[(0, 0.), (3840, 0.), (3880, 0.8), (7680, 0.8)]);
        p.track_mut(b).unwrap().volume = 0.8;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("disjoint.wav");
        let report = gate_review(&p, &file);
        let mut control = p.clone();
        control.track_mut(left).unwrap().muted = true;
        let expected = dir.path().join("muted.wav");
        let other = gate_review(&control, &expected);
        assert_eq!(fs::read(&file).unwrap(), fs::read(expected).unwrap());
        let track = report["tracks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["track_id"] == left)
            .unwrap();
        assert_eq!(track["audible_in_mix"], false, "{track}");
        assert!(track["rms_dbfs"].as_f64().unwrap() > -60.); // raw isolated stem unchanged
        assert!(report["spectral_overlap"].as_array().unwrap().is_empty());
        assert!(!has_low_masking(&report));
        assert!(!has_low_masking(&other));
        p.track_mut(a).unwrap().volume_automation.enabled = false;
        let positive = gate_review(&p, &dir.path().join("open.wav"));
        assert!(
            positive["tracks"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["track_id"] == left && t["audible_in_mix"] == true)
        );
        assert!(
            positive["tracks"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["track_id"] == right && t["audible_in_mix"] == true)
        );
        assert!(!positive["spectral_overlap"].as_array().unwrap().is_empty());
        assert!(has_low_masking(&positive));
    }

    #[test]
    fn cue_route_filter_keeps_half_open_bounds_and_conservative_processing_fallbacks() {
        assert!(window_inside_route(&[(10, 30), (40, 80)], 10, 20));
        assert!(!window_inside_route(&[(10, 30), (40, 80)], 29, 2));
        assert!(!window_inside_route(&[(10, 30), (40, 80)], 30, 10));
        assert!(window_inside_route(&[(10, 30), (40, 80)], 40, 40));
        let (mut p, left, right, a, _) = gate_case();
        assert!(p.set_output_bus(left, None));
        p.track_mut(left).unwrap().hardware_output = Some(1);
        let (routes, mode) = cue_sample_routes(&p, 3840, 7680, 48000);
        assert_eq!(mode, "time_local_gain_routes");
        let routes = routes.unwrap();
        assert!(!routes.contains_key(&left)); // not a Master input
        assert_eq!(routes[&right], vec![(0, 96000)]);
        let (mut cfg, _) =
            crate::plugins::resolve_plugin_mount("reverb", &[], Some(false)).unwrap();
        p.track_mut(a).unwrap().clap_effects.push(cfg.clone());
        let (routes, mode) = cue_sample_routes(&p, 0, 7680, 48000);
        assert!(routes.is_none()); // a bus insert can retain signal
        assert_eq!(mode, "conservative_downstream_processing");
        p.track_mut(a).unwrap().clap_effects.clear();
        p.master_effects.push(cfg.clone());
        assert_eq!(
            cue_sample_routes(&p, 0, 7680, 48000).1,
            "conservative_downstream_processing"
        );
        cfg.bypassed = true;
        p.master_effects[0] = cfg;
        assert_eq!(
            cue_sample_routes(&p, 0, 7680, 48000).1,
            "time_local_gain_routes"
        );
        p.track_mut(right).unwrap().volume_automation = gate_lane(
            &(0..600)
                .map(|i| (i * 10, (i % 2) as f32))
                .collect::<Vec<_>>(),
        );
        let (routes, mode) = cue_sample_routes(&p, 0, 7680, 48000);
        assert!(routes.is_none());
        assert_eq!(mode, "conservative_route_budget");
    }

    #[test]
    fn gain_route_endpoint_can_still_reach_the_rendered_tail_without_musical_cues() {
        let (mut p, left, right, a, _) = gate_case();
        p.track_mut(right).unwrap().muted = true;
        let t = p.track_mut(left).unwrap();
        t.patch.adsr.release_secs = 0.3;
        t.clips[1].notes[1].duration_ticks = 3840 - 1900;
        p.track_mut(a).unwrap().volume_automation = gate_lane(&[(0, 0.), (7679, 0.), (7680, 0.8)]);
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("tail.wav");
        let args = json!({"output_path":file,"range":"song","tail_secs":0.5,"format":"pcm16","analyze_tracks":true,"musical_review":true});
        let report = bounce_and_analyze_project(&p, None, args.as_object().unwrap()).unwrap();
        let track = report["tracks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["track_id"] == left)
            .unwrap();
        assert_eq!(track["audible_in_mix"], true);
        assert!(report["spectral_overlap"].as_array().unwrap().is_empty());
        assert!(!has_low_masking(&report));
        let decoded = decode_audio_file(&file).unwrap();
        assert!(decoded.frame_count() > 192000);
        assert!(
            decoded.left_slice()[192000..]
                .iter()
                .any(|v| v.abs() > 1e-4),
            "expected actual held-endpoint tail"
        );
    }

    #[test]
    fn offline_lufs_maxima_require_complete_windows() {
        // 25 ms attack, then a quiet tone. FFmpeg ebur128 on the same stereo
        // fixture: max M −14.0 LUFS, max S −22.6 LUFS, integrated −14.0 LUFS.
        let channel: Vec<f32> = (0..168_000)
            .map(|i| {
                let tone = (std::f64::consts::TAU * (i % 48) as f64 / 48.0).sin() as f32;
                tone * if i < 1_200 { 0.8 } else { 0.01 }
            })
            .collect();
        let report = |frames: usize| {
            let x = channel[..frames].to_vec();
            analyze_decoded_audio(
                &DecodedAudio::from_channels(48_000, x.clone(), x, Vec::new()),
                None,
            )
        };
        let full = report(channel.len());
        for (value, expected) in [
            (full.momentary_max_lufs, -14.0),
            (full.short_term_max_lufs, -22.6),
            (full.integrated_lufs, -14.0),
        ] {
            assert!(
                (value.unwrap() - expected).abs() <= 0.4,
                "{value:?} vs {expected}"
            );
        }
        for (frames, has_m, has_s) in [
            (0, false, false),
            (19_199, false, false),
            (19_200, true, false),
            (143_999, true, false),
            (144_000, true, true),
        ] {
            let r = report(frames);
            assert_eq!(
                (
                    r.momentary_max_lufs.is_some(),
                    r.short_term_max_lufs.is_some()
                ),
                (has_m, has_s),
                "{frames} frames"
            );
        }
        let silence = vec![0.; 144_000];
        let silent = analyze_decoded_audio(
            &DecodedAudio::from_channels(48_000, silence.clone(), silence, Vec::new()),
            None,
        );
        assert_eq!(
            (silent.momentary_max_lufs, silent.short_term_max_lufs),
            (None, None)
        );
    }

    #[test]
    fn rejects_overwrite_non_wav_and_protected_destinations() {
        let project = short_loop();
        let dir = tempfile::tempdir().unwrap();
        let existing = dir.path().join("existing.wav");
        let protected = dir.path().join("protected.wav");
        let other = dir.path().join("notes.txt");
        fs::write(&existing, b"KEEP").unwrap();
        for args in [
            json!({"output_path": existing, "overwrite": true}),
            json!({"output_path": existing}),
            json!({"output_path": other}),
            json!({"output_path": protected}),
            json!({"output_path": ""}),
            json!({"output_path": 42}),
        ] {
            bounce_and_analyze_project(&project, Some(&protected), args.as_object().unwrap())
                .unwrap_err();
        }
        assert_eq!(fs::read(existing).unwrap(), b"KEEP");
        assert_eq!(dir.path().read_dir().unwrap().count(), 1);
    }

    #[test]
    fn project_relative_audio_bounces_against_song_folder_without_rewriting_project() {
        let dir = tempfile::tempdir().unwrap();
        let song = dir.path().join("relocated.overdaw.json");
        let media = dir.path().join("Media");
        fs::create_dir(&media).unwrap();
        let source = media.join("Portable tone.wav");
        let wave: Vec<f32> = (0..24_000)
            .map(|i| (i as f32 * std::f32::consts::TAU * 220.0 / 48_000.0).sin() * 0.2)
            .collect();
        crate::test_support::write_test_stereo_wav(&source, 48_000, &wave, &wave);
        let mut relative = short_loop();
        let t = relative.tracks[0].id;
        relative.track_mut(t).unwrap().clips.clear();
        let c = relative
            .add_audio_clip(t, "Portable", "Media/Portable tone.wav", 0, 960)
            .unwrap();
        let mut absolute = relative.clone();
        absolute.audio_clip_mut(t, c).unwrap().file_path = source.to_string_lossy().into_owned();
        let original = relative.to_json_pretty().unwrap();
        let bounce = |p: &Project, name: &str| {
            let output = dir.path().join(name);
            let args = json!({"output_path":output,"range":"song","format":"pcm16","tail_secs":0});
            let report =
                bounce_and_analyze_project(p, Some(&song), args.as_object().unwrap()).unwrap();
            assert_eq!(report["stem_failures"], json!([]));
            assert!(report["mix"]["peak_amplitude"].as_f64().unwrap() > 0.001);
            fs::read(output).unwrap()
        };
        assert_eq!(
            bounce(&relative, "relative.wav"),
            bounce(&absolute, "absolute.wav")
        );
        assert_eq!(relative.to_json_pretty().unwrap(), original);
        let missing = media.join("Missing.wav");
        relative.audio_clip_mut(t, c).unwrap().file_path = "Media/Missing.wav".into();
        let args = json!({"output_path":missing});
        assert!(bounce_workspace(&relative, Some(&song), args.as_object().unwrap()).is_err());
        assert!(!missing.exists());
    }

    #[test]
    fn publication_preserves_a_destination_claimed_during_analysis() {
        let dir = tempfile::tempdir().unwrap();
        let wav = dir.path().join("mix.WAV");
        let args = json!({"output_path": wav, "tail_secs": 0});
        let result = bounce_with_stem_renderer(
            &short_loop(),
            None,
            args.as_object().unwrap(),
            None,
            |project, path, config, options, ids| {
                assert!(!options.overwrite);
                assert!(!wav.exists());
                fs::write(&wav, b"KEEP").unwrap();
                export_tracks_to_wav(project, path, config, options, ids)
            },
        );
        assert!(result.unwrap_err().contains("publish"));
        assert_eq!(fs::read(wav).unwrap(), b"KEEP");
        assert_eq!(dir.path().read_dir().unwrap().count(), 1);
    }

    #[test]
    fn concurrent_default_bounces_retain_their_own_audio_and_reports() {
        let render = |muted| {
            let mut project = short_loop();
            project.tracks[0].muted = muted;
            let args = json!({"tail_secs": 0, "analyze_tracks": false});
            let report =
                bounce_and_analyze_project(&project, None, args.as_object().unwrap()).unwrap();
            let wav =
                tempfile::TempPath::try_from_path(report["wav_path"].as_str().unwrap()).unwrap();
            (wav, report)
        };
        let audible = std::thread::spawn(move || render(false));
        let silent = render(true);
        let audible = audible.join().unwrap();
        assert_ne!(audible.0.as_os_str(), silent.0.as_os_str());
        for (muted, (path, report)) in [(false, audible), (true, silent)] {
            assert_eq!(path.extension().unwrap(), "wav");
            let audio = decode_audio_file(&path).unwrap();
            let (peak, _) = peak_and_rms(&audio);
            assert_eq!(peak < SILENCE_PEAK_THRESHOLD, muted);
            assert_eq!(
                peak,
                report["mix"]["peak_amplitude"].as_f64().unwrap() as f32
            );
        }
    }

    #[test]
    fn failed_stems_are_distinct_from_silence_and_successful_measurements() {
        let mut project = short_loop();
        let failed_id = project.tracks[0].id;
        let corrupt_id = project.add_track("Corrupt").unwrap();
        let measured_id = project.add_track("Measured").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let args = json!({"output_path": dir.path().join("mix.wav"), "tail_secs": 0});
        let report = bounce_with_stem_renderer(
            &project,
            None,
            args.as_object().unwrap(),
            None,
            |project, path, config, options, ids| {
                if ids == [failed_id] {
                    return Err(ExportError::LatencyChanged);
                }
                let summary = export_tracks_to_wav(project, path, config, options, ids)?;
                if ids == [corrupt_id] {
                    fs::write(path, b"invalid audio")?;
                }
                Ok(summary)
            },
        )
        .unwrap();
        assert!(report["mix"]["peak_amplitude"].as_f64().unwrap() > 0.0);
        assert_eq!(report["tracks"].as_array().unwrap().len(), 1);
        assert_eq!(report["tracks"][0]["track_id"], measured_id);
        let expected = json!({
            "enabled": true, "limit": 16, "eligible": 3,
            "measured": 1, "failed": 2, "skipped": 0,
            "route_filter_mode": "time_local_gain_routes",
            "measurements": "isolated dry stems; Master route filtering applies to cue windows, not peak or RMS",
        });
        for (k, v) in expected.as_object().unwrap() {
            assert_eq!(&report["stem_coverage"][k], v, "{k}");
        }
        let failures = report["stem_failures"].as_array().unwrap();
        assert_eq!(failures.len(), 2);
        for (failure, (id, stage)) in failures
            .iter()
            .zip([(failed_id, "render"), (corrupt_id, "decode")])
        {
            assert_eq!(failure["track_id"], id);
            assert_eq!(failure["stage"], stage);
            assert!(!failure["error"].as_str().unwrap().is_empty());
            assert!(failure.get("peak_dbfs").is_none());
            assert!(failure.get("silent_warning").is_none());
        }
        assert!(
            !report["diagnostics"]
                .to_string()
                .contains("rendered silent")
        );
        assert_eq!(dir.path().read_dir().unwrap().count(), 1);
    }

    #[test]
    fn render_metadata_resolves_defaults_and_distinguishes_equal_length_loops() {
        let mut project = short_loop();
        let dir = tempfile::tempdir().unwrap();
        let render = |project: &Project, name: &str, mut args: Value| {
            args["output_path"] = json!(dir.path().join(name));
            let report =
                bounce_and_analyze_project(project, None, args.as_object().unwrap()).unwrap();
            report["render"].clone()
        };
        let defaults = render(&project, "defaults.wav", json!({"analyze_tracks": false}));
        let explicit = render(
            &project,
            "explicit.wav",
            json!({
                "range": "loop", "format": "pcm24", "sample_rate": 48000,
                "tail_secs": 0.5, "auto_plugin_tail": false,
            }),
        );
        assert_eq!(defaults, explicit);
        project.transport.loop_region.start_tick = 480;
        project.transport.loop_region.end_tick = 960;
        let shifted = render(&project, "shifted.wav", json!({"analyze_tracks": false}));
        assert_eq!(shifted["frames"], defaults["frames"]);
        assert_ne!(shifted["start_sample"], defaults["start_sample"]);
        assert_ne!(shifted["end_tick"], defaults["end_tick"]);
    }

    #[test]
    fn silence_requires_a_playback_clip_overlapping_the_half_open_loop() {
        let mut project = short_loop();
        let dir = tempfile::tempdir().unwrap();
        let silent = dir.path().join("available-silence.wav");
        let zero = vec![0.; 48000];
        crate::test_support::write_test_stereo_wav(&silent, 48000, &zero, &zero);
        project.transport.loop_region.start_tick = 240;
        let outside = project.tracks[0].id;
        project.tracks[0].clips.clear();
        project.add_clip(outside, "Before", 0, 240).unwrap();
        project
            .add_audio_clip(outside, "After", silent.to_string_lossy(), 480, 120)
            .unwrap();
        let crossing = project.add_track("Crossing").unwrap();
        project
            .add_audio_clip(
                crossing,
                "Crosses start",
                silent.to_string_lossy(),
                120,
                121,
            )
            .unwrap();
        let inside = project.add_track("Inside").unwrap();
        project.add_clip(inside, "Inside", 300, 120).unwrap();
        let muted = project.add_track("Muted clip").unwrap();
        project.add_clip(muted, "Muted", 300, 120).unwrap();
        project.track_mut(muted).unwrap().clips[0].muted = true;

        let args = json!({"output_path": dir.path().join("mix.wav"), "tail_secs": 0.1});
        let report = bounce_and_analyze_project(&project, None, args.as_object().unwrap()).unwrap();
        assert_eq!(report["render"]["start_tick"], 240);
        assert_eq!(report["render"]["end_tick"], 480);
        assert_eq!(report["render"]["format"], "pcm24");
        assert_eq!(report["render"]["frames"], report["mix"]["frames"]);
        for (id, expected) in [
            (outside, false),
            (crossing, true),
            (inside, true),
            (muted, false),
        ] {
            let tr = report["tracks"]
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["track_id"] == id)
                .unwrap();
            assert_eq!(tr["has_content"], true);
            assert_eq!(tr["has_content_in_range"], expected, "{tr}");
            assert_eq!(tr["silent_warning"], expected, "{tr}");
        }
    }

    #[test]
    fn scored_rest_in_midi_phrase_is_not_a_broken_instrument() {
        let mut p = short_loop();
        p.tracks.clear();
        p.transport.loop_region.start_tick = 240;
        p.transport.loop_region.end_tick = 480;
        let rest = p.add_track("Intentional rest").unwrap();
        let c = p.add_clip(rest, "Repeated answer", 0, 1920).unwrap();
        p.add_note(rest, c, 70, 90, 0, 40).unwrap();
        p.track_mut(rest).unwrap().patch.adsr.release_secs = 0.005;
        let clip = p.clip_mut(rest, c).unwrap();
        clip.looped = true;
        clip.loop_length_ticks = Some(480);
        let broken = p.add_track("Zero-gain patch").unwrap();
        let c = p
            .add_clip(broken, "Held across loop start", 0, 960)
            .unwrap();
        p.add_note(broken, c, 45, 98, 120, 300).unwrap();
        p.track_mut(broken).unwrap().patch.gain = 0.;
        let dir = tempfile::tempdir().unwrap();
        let run = |name, limit| {
            let args = json!({"output_path":dir.path().join(name), "range":"loop",
                "tail_secs":0, "auto_plugin_tail":false, "stem_limit":limit});
            bounce_and_analyze_project(&p, None, args.as_object().unwrap()).unwrap()
        };
        let report = run("stems.wav", 2);
        let tracks = report["tracks"].as_array().unwrap();
        let resting = tracks.iter().find(|t| t["track_id"] == rest).unwrap();
        assert_eq!(resting["has_content_in_range"], true); // the clip still overlaps
        assert_eq!(resting["silent_warning"], false, "{resting}");
        let unvoiced = tracks.iter().find(|t| t["track_id"] == broken).unwrap();
        assert_eq!(unvoiced["silent_warning"], true, "{unvoiced}");
        // When only one stem is measured, investigate the held note, not the rest.
        assert_eq!(run("limited.wav", 1)["tracks"][0]["track_id"], broken);
    }

    #[test]
    fn stem_coverage_counts_only_sources_even_when_capped_or_disabled() {
        let mut project = short_loop();
        project.add_group_track("Group").unwrap();
        project.add_return_track("Return").unwrap();
        project.add_vca_track("VCA").unwrap();
        for _ in 0..16 {
            project.add_track("Source").unwrap();
        }
        let dir = tempfile::tempdir().unwrap();
        for (enabled, measured, skipped) in [(true, 16, 1), (false, 0, 17)] {
            let args = json!({
                "output_path": dir.path().join(format!("{enabled}.wav")),
                "analyze_tracks": enabled, "tail_secs": 0,
            });
            let mut args = args.as_object().unwrap().clone();
            if enabled {
                args.insert("stem_scope".into(), json!("tracks"));
            }
            let report = bounce_and_analyze_project(&project, None, &args).unwrap();
            let expected = json!({
                "enabled": enabled, "limit": 16, "eligible": 17,
                "measured": measured, "failed": 0, "skipped": skipped,
                "route_filter_mode": if enabled { "time_local_gain_routes" } else { "disabled" },
                "measurements": "isolated dry stems; Master route filtering applies to cue windows, not peak or RMS",
            });
            // Disabled analysis must retain source counts rather than adopting bus-first scope.
            for (k, v) in expected.as_object().unwrap() {
                assert_eq!(&report["stem_coverage"][k], v, "{k}");
            }
            assert_eq!(report["tracks"].as_array().unwrap().len(), measured);
            assert_eq!(report["stem_failures"], json!([]));
        }
    }

    #[test]
    fn musical_review_measures_only_audible_tracks_that_play_in_range() {
        let mut host = TestHost::default();
        let batch = json!({"actions": [
            { "tool": "set_tempo_meter_loop", "args": { "bpm": 120.0, "loop_bars": 1, "loop_enabled": true } },
            { "tool": "create_track", "args": { "name": "Kit A", "plugin": "drums" } },
            { "tool": "upsert_drum_pattern", "args": { "track": "Kit A", "lanes": { "kick": "x...x...x...x..." } } },
            { "tool": "create_track", "args": { "name": "Kit B", "plugin": "drums" } },
            { "tool": "upsert_drum_pattern", "args": { "track": "Kit B", "lanes": { "kick": "x...x...x...x..." } } }
        ]});
        call_tool_with_discovery(&mut host, "batch", &batch).unwrap();
        let mut project = host.project;
        let sounding: Vec<u64> = project
            .tracks
            .iter()
            .filter(|t| t.name.starts_with("Kit "))
            .map(|t| t.id)
            .collect();
        assert_eq!(sounding.len(), 2);
        let muted = sounding[0];
        project.track_mut(muted).unwrap().muted = true;
        // Sixteen empty tracks ahead of the music used to fill the stem limit.
        for _ in 0..16 {
            project.add_track("Empty").unwrap();
        }
        project.tracks.rotate_right(16);
        let dir = tempfile::tempdir().unwrap();
        let args = json!({
            "output_path": dir.path().join("mix.wav"), "range": "loop",
            "tail_secs": 0, "musical_review": true,
        });
        let report = bounce_and_analyze_project(&project, None, args.as_object().unwrap()).unwrap();
        let measured: Vec<u64> = report["tracks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["track_id"].as_u64().unwrap())
            .collect();
        for id in &sounding {
            assert!(measured.contains(id), "track {id} plays in range");
        }
        let coverage = &report["musical_review"]["audio_coverage"];
        assert_eq!(coverage["inaudible_tracks_skipped"], json!([muted]));
        assert_eq!(
            coverage["measured_stems"].as_u64().unwrap() as usize,
            measured.len() - 1
        );
        for cue in report["musical_review"]["cues"].as_array().unwrap() {
            assert!(!cue.to_string().contains(&format!("\"track_ids\":[{muted}")));
        }
    }

    #[test]
    fn stem_cancellation_aborts_and_cleans_up_the_unpublished_mix() {
        let dir = tempfile::tempdir().unwrap();
        let args = json!({"output_path": dir.path().join("mix.wav"), "tail_secs": 0});
        for watchdog in [false, true] {
            let result = bounce_with_stem_renderer(
                &short_loop(),
                None,
                args.as_object().unwrap(),
                None,
                |_, path, _, options, _| {
                    assert!(path.with_file_name("mix.wav").is_file());
                    if watchdog {
                        options.cancel.unwrap().store(true, Ordering::Release);
                        Err(ExportError::LatencyChanged)
                    } else {
                        Err(ExportError::Cancelled)
                    }
                },
            );
            assert!(result.unwrap_err().contains("cancelled"));
            assert_eq!(dir.path().read_dir().unwrap().count(), 0);
        }
    }

    #[test]
    fn bounce_and_analyze_renders_beat_and_reports_lufs_and_spectrum() {
        let mut host = TestHost::default();
        let batch = json!({
            "actions": [
                { "tool": "set_tempo_meter_loop", "args": { "bpm": 100.0, "loop_bars": 2, "loop_enabled": true } },
                { "tool": "create_track", "args": { "name": "Kick Kit", "plugin": "drums", "preset": "Punchy 808" } },
                { "tool": "upsert_drum_pattern", "args": { "track": "Kick Kit", "lanes": { "kick": "x...x...x...x...", "snare": "....x.......x..." } } }
            ]
        });
        call_tool_with_discovery(&mut host, "batch", &batch).unwrap();

        let out_dir = tempfile::tempdir().unwrap();
        let wav = out_dir.path().join("beat.wav");
        let args = json!({
            "range": "loop",
            "tail_secs": 0.2,
            "output_path": wav.display().to_string(),
            "analyze_tracks": true
        });
        let report =
            bounce_and_analyze_project(&host.project, None, args.as_object().unwrap()).unwrap();
        assert!(wav.exists());
        let peak = report["mix"]["peak_amplitude"].as_f64().unwrap();
        assert!(peak > 0.05, "expected audible drum bounce, got peak {peak}");

        let tracks = report["tracks"].as_array().unwrap();
        let kit = tracks.iter().find(|t| t["name"] == "Kick Kit").unwrap();
        assert_eq!(kit["silent_warning"], false);
        assert!(kit["peak_dbfs"].as_f64().unwrap() > -30.0);

        let sub = report["mix"]["spectral_balance"]["sub_20_60_hz_pct"]
            .as_f64()
            .unwrap();
        let bass = report["mix"]["spectral_balance"]["bass_60_250_hz_pct"]
            .as_f64()
            .unwrap();
        assert!(sub + bass > 10.0, "808 kick should register low-end energy");
        assert!(
            report["loudness"]["integrated_lufs"].is_number(),
            "{report:#}"
        );
        assert_eq!(report["loudness"]["target_lufs"], json!([-14.0, -9.0]));

        // The bounce carries the beat_report of the version it rendered.
        let br = &report["beat_report"];
        assert_eq!(br["warnings"], 0, "{br:#}");
        assert_eq!(
            br["verdict"],
            "No beat_report warnings on the bounced version."
        );
        assert!(br.get("parts").is_none(), "per-part stats are left out");
    }

    #[test]
    fn quiet_and_loud_mixes_get_a_loudness_fix() {
        let render = |volume: f64, drive: Option<f64>| {
            let mut host = TestHost::default();
            let mut actions = vec![
                json!({"tool":"set_tempo_meter_loop","args":{"bpm":100.0,"loop_bars":2,"loop_enabled":true}}),
                json!({"tool":"create_track","args":{"name":"Kit","plugin":"drums","preset":"Punchy 808","volume":volume}}),
                json!({"tool":"upsert_drum_pattern","args":{"track":"Kit","lanes":{"kick":"x.x.x.x.x.x.x.x.","snare":"....x.......x...","closed_hat":"xxxxxxxxxxxxxxxx"}}}),
            ];
            if let Some(d) = drive {
                actions.push(json!({"tool":"mount_plugin","args":{"plugin":"limiter","track":"master","slot":"effect"}}));
                actions.push(json!({"tool":"set_plugin_params","args":{"track":"master","slot":"effect:0","params":{"Input Drive":d,"Ceiling":-0.3}}}));
            }
            call_tool_with_discovery(&mut host, "batch", &json!({"actions":actions})).unwrap();
            let dir = tempfile::tempdir().unwrap();
            let args = json!({"range":"loop","tail_secs":0,"analyze_tracks":false,
                "output_path":dir.path().join("mix.wav").display().to_string()});
            bounce_and_analyze_project(&host.project, None, args.as_object().unwrap()).unwrap()
        };
        let quiet = render(0.05, None);
        // Flat 16th hats at one velocity: the carried beat_report warns, and
        // its verdict, also in the diagnostics, says to fix and bounce again.
        let br = &quiet["beat_report"];
        let n = br["warnings"].as_u64().unwrap();
        assert!(n > 0, "{br:#}");
        let findings = br["findings"].as_array().unwrap();
        assert_eq!(
            findings.iter().filter(|f| f["severity"] == "warn").count() as u64,
            n
        );
        let verdict = br["verdict"].as_str().unwrap();
        assert!(
            verdict.contains("bounced version") && verdict.contains("bounce again"),
            "{verdict}"
        );
        assert!(
            quiet["diagnostics"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d == verdict)
        );
        assert_eq!(
            quiet["loudness"]["verdict"], "quiet",
            "{:#}",
            quiet["loudness"]
        );
        let fix = quiet["loudness"]["fix"].as_str().unwrap();
        assert!(
            fix.contains("Limiter") && fix.contains("Input Drive"),
            "{fix}"
        );
        assert!(
            quiet["diagnostics"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d == fix),
            "{quiet:#}"
        );
        // A limiter pushed hard lands in range rather than past it.
        let driven = render(1.0, Some(24.0));
        assert_ne!(
            driven["loudness"]["verdict"], "quiet",
            "{:#}",
            driven["loudness"]
        );

        let loud = loudness_verdict(Some(-5.0), 0.9);
        assert_eq!(loud["verdict"], "loud");
        assert!(loud["fix"].as_str().unwrap().contains("very loud"));
        assert_eq!(
            loudness_verdict(Some(-11.5), 0.9),
            json!({"integrated_lufs":-11.5,"target_lufs":[-14.0,-9.0],"verdict":"ok"})
        );
        assert_eq!(loudness_verdict(Some(-40.0), 0.0)["verdict"], "unmeasured");
    }

    #[test]
    fn true_peak_ceiling_warns_without_changing_the_render() {
        let dir = tempfile::tempdir().unwrap();
        let project = short_loop();
        let render = |ceiling, name: &str| {
            let path = dir.path().join(name);
            let args = json!({"output_path":path,"range":"loop","analyze_tracks":false,
                "format":"float32","tail_secs":0,"true_peak_ceiling_dbtp":ceiling});
            bounce_and_analyze_project(&project, None, args.as_object().unwrap())
        };
        let strict = render(-24., "strict.wav").unwrap();
        let normal = render(0., "normal.wav").unwrap();
        assert_eq!(strict["headroom"]["status"], "over");
        assert_eq!(normal["headroom"]["status"], "within");
        assert_eq!(
            strict["headroom"]["measured_dbtp"],
            strict["mix"]["true_peak_dbtp"]
        );
        assert_eq!(
            fs::read(dir.path().join("strict.wav")).unwrap(),
            fs::read(dir.path().join("normal.wav")).unwrap()
        );
        assert!(render(1., "invalid.wav").unwrap_err().contains("ceiling"));
        assert!(!dir.path().join("invalid.wav").exists());
    }

    #[test]
    fn automated_dry_and_send_levels_do_not_mislabel_wet_only_stems() {
        let dir = tempfile::tempdir().unwrap();
        let mut project = short_loop();
        let wet = project.add_track("Automated reflection").unwrap();
        let clip = project.add_clip(wet, "Wet note", 0, 480).unwrap();
        project.add_note(wet, clip, 64, 95, 120, 240).unwrap();
        let ret = project.add_return_track("Room").unwrap();
        let zero = daw_core::AutomationLane {
            enabled: true,
            points: vec![
                daw_core::AutomationPoint {
                    tick: 0,
                    value: 0.0,
                    curve: 0.0,
                },
                daw_core::AutomationPoint {
                    tick: 480,
                    value: 0.0,
                    curve: 0.0,
                },
            ],
        };
        project.track_mut(wet).unwrap().volume = 0.0;
        project.track_mut(wet).unwrap().volume_automation = zero.clone();
        assert!(project.set_send_level_and_tap(wet, ret, 0.8, Some(true)));
        let render = |p: &Project, file: &str| {
            let path = dir.path().join(file);
            let args = json!({"output_path":path,"range":"loop","tail_secs":0.0,"format":"pcm16"});
            let report = bounce_and_analyze_project(p, None, args.as_object().unwrap()).unwrap();
            let bell = report["tracks"]
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["track_id"] == wet)
                .unwrap()
                .clone();
            (bell, fs::read(path).unwrap())
        };
        let (reflected, mix) = render(&project, "wet.wav");
        assert_eq!(reflected["wet_only"], true, "{reflected}");
        assert_eq!(reflected["silent_warning"], false, "{reflected}");
        project.track_mut(wet).unwrap().volume_automation.enabled = false;
        project
            .track_mut(wet)
            .unwrap()
            .send_automation
            .push(daw_core::SendLane {
                return_id: ret,
                lane: zero,
            });
        let (closed, closed_mix) = render(&project, "closed.wav");
        assert_eq!(closed["wet_only"], false, "{closed}");
        assert_eq!(closed["audible_in_mix"], false, "{closed}");
        project.track_mut(wet).unwrap().muted = true;
        let (_, muted_mix) = render(&project, "muted.wav");
        assert_eq!(closed_mix, muted_mix);
        assert_ne!(mix, muted_mix);
    }

    #[test]
    fn solo_masked_wet_only_and_song_vs_loop_stem_parity() {
        let dir = tempfile::tempdir().unwrap();
        let mut project = short_loop();
        // Keep only the first track with notes inside [0, 480) so song and loop share exact bounds.
        let keep = project.tracks[0].id;
        project.tracks.truncate(1);
        project.tracks[0].clips.truncate(1);
        project.tracks[0].clips[0].start_tick = 0;
        project.tracks[0].clips[0].length_ticks = 480;
        project.transport.loop_region.start_tick = 0;
        project.transport.loop_region.end_tick = 480;

        let masked = project.add_track("Masked").unwrap();
        project.add_clip(masked, "Muted by solo", 0, 480).unwrap();
        let wet = project.add_track("WetOnly").unwrap();
        project.add_clip(wet, "Send only", 0, 480).unwrap();
        let ret = project.add_return_track("Verb").unwrap();
        project.track_mut(wet).unwrap().volume = 0.0;
        assert!(project.set_send_level_and_tap(wet, ret, 0.8, Some(true)));
        project.track_mut(keep).unwrap().solo = true;

        let args_loop = json!({
            "output_path": dir.path().join("loop.wav"),
            "range": "loop",
            "tail_secs": 0.0,
        });
        let args_song = json!({
            "output_path": dir.path().join("song.wav"),
            "range": "song",
            "tail_secs": 0.0,
        });
        let loop_rep =
            bounce_and_analyze_project(&project, None, args_loop.as_object().unwrap()).unwrap();
        let song_rep =
            bounce_and_analyze_project(&project, None, args_song.as_object().unwrap()).unwrap();

        let find = |rep: &Value, id: u64| {
            rep["tracks"]
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["track_id"] == id)
                .unwrap()
                .clone()
        };
        let loop_keep = find(&loop_rep, keep);
        let song_keep = find(&song_rep, keep);
        assert!(
            (loop_keep["rms_dbfs"].as_f64().unwrap() - song_keep["rms_dbfs"].as_f64().unwrap())
                .abs()
                < 0.05,
            "loop={loop_keep} song={song_keep}"
        );
        let masked_tr = find(&loop_rep, masked);
        assert_eq!(masked_tr["audible_in_mix"], false);
        assert_eq!(masked_tr["silent_warning"], false);

        // Now clear solo so the wet-only track is audible in the mix via its pre-fader send.
        project.track_mut(keep).unwrap().solo = false;
        let args_wet = json!({
            "output_path": dir.path().join("wet.wav"),
            "range": "loop",
            "tail_secs": 0.0,
        });
        let wet_rep =
            bounce_and_analyze_project(&project, None, args_wet.as_object().unwrap()).unwrap();
        let wet_tr = find(&wet_rep, wet);
        assert_eq!(wet_tr["audible_in_mix"], true);
        assert_eq!(wet_tr["wet_only"], true, "{wet_tr}");
        assert_eq!(wet_tr["silent_warning"], false, "{wet_tr}");
    }
}

#[cfg(test)]
mod peak_regression {
    use super::*;
    #[test]
    fn mono_fold_down_reports_opposite_polarity() {
        let audio = DecodedAudio::from_channels(48000, vec![0.2; 4800], vec![-0.2; 4800], vec![]);
        let mix = analyze_decoded_audio(&audio, None);
        assert_eq!(mix.stereo_correlation, Some(-1.));
        assert!(mix.mono_loss_db.unwrap() > 90.);
    }
    #[test]
    fn true_peak_detects_unclipped_inter_sample_overs_on_either_channel() {
        for rate in [44_100, 48_000, 96_000] {
            let half = rate as usize / 2;
            let signal: Vec<_> = (0..half)
                .map(|i| {
                    1.10 * if i % 4 < 2 {
                        std::f32::consts::FRAC_1_SQRT_2
                    } else {
                        -std::f32::consts::FRAC_1_SQRT_2
                    }
                })
                .collect();
            let audio = DecodedAudio::from_channels(rate, vec![0.; half], signal.clone(), vec![]);
            let result = analyze_decoded_audio(&audio, None);
            assert!(!result.clipped);
            assert!(result.peak_dbfs < -2.);
            assert_eq!(result.true_peak_over, Some(true), "{rate}: {result:?}");
            assert!(result.true_peak_dbtp.unwrap() > 0.2);
            let quiet: Vec<_> = signal.iter().map(|v| v * 0.5).collect();
            let quiet = analyze_decoded_audio(
                &DecodedAudio::from_channels(rate, quiet, vec![0.; half], vec![]),
                None,
            );
            assert_eq!(quiet.true_peak_over, Some(false));
            assert!(
                (result.true_peak_dbtp.unwrap() - quiet.true_peak_dbtp.unwrap() - 6.02).abs()
                    < 0.03
            );
        }
    }
}
