//! Faster-than-real-time offline WAV rendering using `AudioEngine` and `hound`.

mod tags;

use core::fmt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use daw_core::file_io::{AtomicFile, paths_refer_to_same_file};
use daw_core::{Command, MAX_TRACKS, Project};

use crate::audio_file::AudioBufferCache;
use crate::clap_host::{
    CLAP_INFINITE_TAIL, ClapAudioNode, ClapHostError, ClapPluginGarbage, ClapPluginRole,
    ClapTrackCommand, LoadedClapPlugin,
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

/// Optional title, artist, and album tags written by all export containers.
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

/// The longest plug-in tail along any signal path. A group or return is in
/// series with the tracks that feed it: a delay into a reverb return rings
/// for the delay's tail plus the reverb's, not the longer of the two.
fn serial_tail_frames(
    tracks: &[daw_core::Shared<daw_core::Track>],
    own: &std::collections::HashMap<u64, u64>,
    max_frames: u64,
) -> u64 {
    fn path(
        id: u64,
        tracks: &[daw_core::Shared<daw_core::Track>],
        own: &std::collections::HashMap<u64, u64>,
        memo: &mut std::collections::HashMap<u64, u64>,
        depth: usize,
    ) -> u64 {
        if let Some(&total) = memo.get(&id) {
            return total;
        }
        // Routing is acyclic; the depth bound only guards a corrupt project.
        let downstream = if depth > tracks.len() {
            0
        } else {
            tracks
                .iter()
                .find(|track| track.id == id)
                .map_or(0, |track| {
                    // Playback includes automation-only sends even when
                    // the static fader is zero and no TrackSend exists.
                    let (_, output_bus, _, sends) = track.routing();
                    let returns = sends.into_iter().filter_map(|(id, level, _)| {
                        let automated = !track.is_frozen()
                            && track
                                .send_automation
                                .iter()
                                .any(|send| send.return_id == id && send.lane.is_active());
                        (id != 0 && (level > 0.0 || automated)).then_some(id)
                    });
                    output_bus
                        .into_iter()
                        .chain(returns)
                        .map(|next| path(next, tracks, own, memo, depth + 1))
                        .max()
                        .unwrap_or(0)
                })
        };
        let total = own
            .get(&id)
            .copied()
            .unwrap_or(0)
            .saturating_add(downstream);
        memo.insert(id, total);
        total
    }
    let mut memo = std::collections::HashMap::new();
    own.keys()
        .map(|&id| path(id, tracks, own, &mut memo, 0))
        .max()
        .unwrap_or(0)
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
    /// Blank tags are omitted; nonblank tags are embedded in the selected container.
    pub metadata: Option<&'a ExportMetadata>,
}

/// Errors encountered while configuring or writing a WAV export.
#[derive(Debug)]
pub enum ExportError {
    EmptyRange,
    RangeTooLarge,
    /// The project expands past the loop budgets (safe-mode projects):
    /// rendering it would truncate loops silently, so export refuses.
    LoopBudgetExceeded(String),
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
            Self::LoopBudgetExceeded(msg) => {
                write!(f, "project too large to export ({msg})")
            }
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
            // A VCA scales its audible members even while muted (a muted
            // VCA silences them), so it always joins the render.
            if track.is_vca()
                && project
                    .tracks
                    .iter()
                    .any(|member| member.vca == Some(track.id) && audible.contains(&member.id))
            {
                audible.push(track.id);
                grew = true;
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
    // Safe-mode (over loop-budget) projects must never render: sequence
    // and schedule preparation would silently truncate loops. Fail with
    // the budget reason instead of writing corrupted audio.
    render_project
        .validate_loop_budgets()
        .map_err(ExportError::LoopBudgetExceeded)?;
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
            encode_flac_file(
                &temporary_path,
                bits,
                &mut output,
                options.cancel,
                options.metadata,
            )?;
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

/// FLAC encoder input that reads a staged 16/24-bit stereo WAV one block at
/// a time (bounded memory, unlike `flacenc::source::MemSource`).
struct WavFlacSource<'a, R: std::io::Read> {
    reader: &'a mut hound::WavReader<R>,
    bits: usize,
    sample_rate: usize,
    /// Reused interleaved block buffer.
    block: Vec<i32>,
    /// The first WAV read error (flacenc's error type cannot carry it).
    read_error: Option<hound::Error>,
    cancel: Option<&'a AtomicBool>,
}

impl<R: std::io::Read> flacenc::source::Source for WavFlacSource<'_, R> {
    fn channels(&self) -> usize {
        2
    }

    fn bits_per_sample(&self) -> usize {
        self.bits
    }

    fn sample_rate(&self) -> usize {
        self.sample_rate
    }

    fn read_samples<F: flacenc::source::Fill>(
        &mut self,
        block_size: usize,
        dest: &mut F,
    ) -> Result<usize, flacenc::error::SourceError> {
        if self.cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            return Err(flacenc::error::SourceError::from_unknown());
        }
        self.block.clear();
        let wanted = block_size * 2;
        let result = if self.bits == 16 {
            self.reader
                .samples::<i16>()
                .take(wanted)
                .try_for_each(|sample| sample.map(|s| self.block.push(i32::from(s))))
        } else {
            self.reader
                .samples::<i32>()
                .take(wanted)
                .try_for_each(|sample| sample.map(|s| self.block.push(s)))
        };
        if let Err(err) = result {
            self.read_error = Some(err);
            return Err(flacenc::error::SourceError::from_unknown());
        }
        if !self.block.len().is_multiple_of(2) {
            self.read_error = Some(hound::Error::FormatError("truncated stereo frame"));
            return Err(flacenc::error::SourceError::from_unknown());
        }
        dest.fill_interleaved(&self.block)?;
        Ok(self.block.len() / 2)
    }

    fn len_hint(&self) -> Option<usize> {
        Some(self.reader.duration() as usize)
    }
}

/// Encodes the intermediate WAV as FLAC. The WAV bit depth must match `bits`.
fn encode_flac_file(
    wav_path: &Path,
    bits: usize,
    output: &mut AtomicFile,
    cancel: Option<&AtomicBool>,
    metadata: Option<&ExportMetadata>,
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
    if !matches!(bits, 16 | 24) || usize::from(spec.bits_per_sample) != bits {
        return Err(ExportError::Encode(format!(
            "unsupported FLAC bit depth {bits}"
        )));
    }
    let encoder = flacenc::config::Encoder::default()
        .into_verified()
        .map_err(|(_, err)| ExportError::Encode(format!("invalid FLAC config: {err:?}")))?;
    // Stream the staged WAV block by block instead of loading the whole
    // song's samples (the uncompressed source was the largest allocation).
    let mut source = WavFlacSource {
        reader: &mut reader,
        bits,
        sample_rate: spec.sample_rate as usize,
        block: Vec::new(),
        read_error: None,
        cancel,
    };
    // Frames are encoded one block at a time and written straight to the
    // destination; STREAMINFO (which needs the MD5 and frame-size stats of
    // the whole stream) is written as a placeholder and patched at the end.
    // Memory stays bounded by one block, not the song's compressed size.
    use flacenc::source::Source as _;
    use std::io::Seek;
    let block_size = encoder.block_size;
    let flac_err =
        |what: &str, err: &dyn fmt::Debug| ExportError::Encode(format!("{what}: {err:?}"));
    let mut info = flacenc::component::StreamInfo::new(spec.sample_rate as usize, 2, bits)
        .map_err(|err| flac_err("invalid FLAC stream", &err))?;
    let mut framebuf = (
        flacenc::source::FrameBuf::with_size(2, block_size)
            .map_err(|err| flac_err("invalid FLAC block", &err))?,
        flacenc::source::Context::new(bits, 2),
    );
    let file = output.file_mut();
    let stream_start = file.stream_position().map_err(ExportError::Io)?;
    let mut out = std::io::BufWriter::with_capacity(1 << 16, file);
    tags::write_flac_header(&mut out, metadata)?;
    let mut frame_sink = flacenc::bitsink::ByteSink::new();
    let encode_result = (|| -> Result<(), ExportError> {
        loop {
            let read = source
                .read_samples(block_size, &mut framebuf)
                .map_err(|err| flac_err("FLAC encoding failed", &err))?;
            if read == 0 {
                return Ok(());
            }
            let frame_number = framebuf.1.current_frame_number().unwrap_or(0);
            let frame =
                flacenc::encode_fixed_size_frame(&encoder, &framebuf.0, frame_number, &info)
                    .map_err(|err| flac_err("FLAC encoding failed", &err))?;
            info.update_frame_info(&frame);
            frame_sink.clear();
            frame
                .write(&mut frame_sink)
                .map_err(|err| flac_err("FLAC frame write failed", &err))?;
            out.write_all(frame_sink.as_slice())
                .map_err(ExportError::Io)?;
        }
    })();
    if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
        return Err(ExportError::Cancelled);
    }
    if let Some(err) = source.read_error.take() {
        return Err(ExportError::Encode(format!(
            "could not read {bits}-bit samples: {err}"
        )));
    }
    encode_result?;
    let total_frames = source
        .len_hint()
        .unwrap_or_else(|| framebuf.1.total_samples());
    info.set_md5_digest(&framebuf.1.md5_digest());
    info.set_total_samples(total_frames);
    // A shorter final frame would otherwise lower the advertised minimum
    // block size. Strict decoders (Symphonia) then infer a variable-block
    // stream while the frames still carry frame numbers, and reject the
    // first frame. Fixed-block files must advertise equal min/max sizes.
    info.set_block_sizes(block_size, block_size)
        .map_err(|err| flac_err("invalid FLAC block sizes", &err))?;
    let mut header = flacenc::bitsink::ByteSink::new();
    info.write(&mut header)
        .map_err(|err| flac_err("FLAC header write failed", &err))?;
    if header.as_slice().len() != 34 {
        return Err(ExportError::Encode(format!(
            "unexpected FLAC STREAMINFO size {}",
            header.as_slice().len()
        )));
    }
    let file = out
        .into_inner()
        .map_err(|err| ExportError::Io(err.into_error()))?;
    file.seek(std::io::SeekFrom::Start(stream_start + 8))
        .and_then(|_| file.write_all(header.as_slice()))
        .and_then(|()| file.seek(std::io::SeekFrom::End(0)).map(|_| ()))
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
    for tag in tags::fields(metadata) {
        command
            .arg("-metadata")
            .arg(format!("{}={}", tag.name, tag.value));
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

    let mut offline = OfflineMounts {
        engine: &mut engine,
        channels: &mut channels,
        plugins: &mut mounted_claps,
    };

    // Each rendered track's, bus's and return's own plug-in tail; the
    // longest serial path through them, then the master chain on top (all
    // capped at `max_auto_tail_frames`).
    let mut chain_tails = std::collections::HashMap::new();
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
            let (loaded, mut node) = LoadedClapPlugin::load_configured(
                cfg,
                role,
                sample_rate,
                MAX_BLOCK_FRAMES,
                state_opt,
                None,
            )
            .map_err(plugin_error)?;
            // Offline renders address the instrument on the track's MIDI
            // channel, exactly like live playback.
            node.set_midi_channel(track.midi_output_channel);
            let mut loaded = loaded;
            // The tail is queried on this export thread right after activation.
            track_chain_tail =
                add_plugin_tail(track_chain_tail, loaded.tail_frames(), max_auto_tail_frames);
            offline.mount(track.id, cfg.sidechain_track_id, loaded, node)?;
        }
        chain_tails.insert(track.id, track_chain_tail);
    }
    let tracks_tail_frames =
        serial_tail_frames(&render_project.tracks, &chain_tails, max_auto_tail_frames);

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
            let (loaded, node) = LoadedClapPlugin::load_configured(
                cfg,
                role,
                sample_rate,
                MAX_BLOCK_FRAMES,
                state_opt,
                None,
            )
            .map_err(plugin_error)?;
            let mut loaded = loaded;
            master_tail_frames = add_plugin_tail(
                master_tail_frames,
                loaded.tail_frames(),
                max_auto_tail_frames,
            );
            offline.mount(
                daw_core::MASTER_BUS_ID,
                cfg.sidechain_track_id,
                loaded,
                node,
            )?;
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

    // Normalization renders once into a temporary Float32 stage next to the
    // destination while measuring loudness/peak, then streams the stage
    // through the computed gain (single deterministic render; RAM stays
    // bounded however long the song is).
    let normalize =
        config.normalize_target_lufs.is_some() || config.normalize_peak_ceiling_db.is_some();
    let mut output = AtomicFile::create(path)?;
    let mut stage = if normalize {
        Some(NormalizeStage::create(path, sample_rate, config)?)
    } else {
        None
    };
    let mut dither = TpdfDither::default();
    let mut peak_amplitude = 0.0_f32;
    let mut frames_written = 0_u64;
    let mut frames_rendered = 0_u64;
    let mut latency_capped = false;
    let render_result = (|| -> Result<(), ExportError> {
        let engine = &mut *offline.engine;
        let channels = &mut *offline.channels;
        let mounted_claps = &mut *offline.plugins;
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
            poll_offline_plugins(engine, channels, mounted_claps, sample_rate)?;
            latency_capped = engine.latency_capped();
            let output_latency = engine.output_latency_frames() as u64;
            // Partition-independent plug-in latency for the mid-render
            // change check below (see `AudioEngine::stable_plugin_latency`).
            let stable_latency = engine.stable_plugin_latency();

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
                        poll_offline_plugins(engine, channels, mounted_claps, sample_rate)?;
                        // A plug-in that failed to start or errored from
                        // `process` passes audio through (or silence)
                        // without failing the render itself: fail the
                        // export instead of writing that corrupted result.
                        if let Some((track_id, plugin_id)) = engine.failed_plugin() {
                            return Err(ExportError::Clap {
                                track_id,
                                plugin_id,
                                source: ClapHostError::ProcessingFailed(
                                    "plug-in failed while rendering the export".to_owned(),
                                ),
                            });
                        }
                        // Compare the partition-independent measure:
                        // cross-pass sidechain re-timing legitimately
                        // varies the reported path latency with
                        // sub-slice lengths, which is not a plug-in
                        // changing latency mid-render.
                        if engine.stable_plugin_latency() != stable_latency {
                            return Err(ExportError::LatencyChanged);
                        }
                        Ok(())
                    },
                    writer.as_mut(),
                    stage.as_mut(),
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

        if let Some(stage) = stage.take() {
            let (gain, mut samples) = stage.finish(config)?;
            let mut peak = 0.0_f32;
            let mut w = hound::WavWriter::new(std::io::BufWriter::new(output.file_mut()), spec)?;
            let mut index = 0_usize;
            while let Some(clean) = samples.next_sample()? {
                if index.is_multiple_of(65_536)
                    && options
                        .cancel
                        .is_some_and(|flag| flag.load(Ordering::Relaxed))
                {
                    return Err(ExportError::Cancelled);
                }
                index += 1;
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
    drop(offline);
    render_result?;

    while channels.garbage_rx.pop().is_ok() {}
    drop(engine);
    while channels.clap_garbage_rx.pop().is_ok() {}
    drop(mounted_claps);
    tags::write_wave(output.file_mut(), options.metadata)?;
    validate_destination(source_project, path, options.project_path)?;
    output.commit(options.overwrite)?;

    Ok(ExportSummary {
        frames_written,
        duration_secs: (frames_written as f64) / f64::from(sample_rate),
        peak_amplitude,
        latency_capped,
    })
}

/// Arm teardown before the first mount, not just when rendering starts:
/// later plug-in loading, media expansion and staging can all fail.
struct OfflineMounts<'a> {
    engine: &'a mut AudioEngine,
    channels: &'a mut EngineChannels,
    plugins: &'a mut Vec<(u64, Option<u64>, LoadedClapPlugin)>,
}

impl OfflineMounts<'_> {
    fn mount(
        &mut self,
        track_id: u64,
        sidechain: Option<u64>,
        mut plugin: LoadedClapPlugin,
        node: Box<ClapAudioNode>,
    ) -> Result<(), ExportError> {
        queue_offline_node(
            self.engine,
            self.channels,
            track_id,
            sidechain,
            &mut plugin,
            node,
        )?;
        self.plugins.push((track_id, sidechain, plugin));
        Ok(())
    }
}

impl Drop for OfflineMounts<'_> {
    fn drop(&mut self) {
        detach_offline_plugins(self.engine, self.channels, self.plugins);
    }
}

fn queue_offline_node(
    engine: &mut AudioEngine,
    channels: &mut EngineChannels,
    track_id: u64,
    sidechain: Option<u64>,
    plugin: &mut LoadedClapPlugin,
    node: Box<ClapAudioNode>,
) -> Result<(), ExportError> {
    let role = plugin.role;
    // The offline worker owns both ends. Reserve the entire mount, draining
    // previous batches without advancing the transport or the DSP clock.
    let needed = if role.is_effect() { 2 } else { 1 };
    if channels.clap_cmd_tx.slots() < needed {
        engine.render_interleaved_f32(&mut [], 2);
    }
    if channels.clap_cmd_tx.slots() < needed
        || matches!(role, ClapPluginRole::Effect(i) if usize::from(i) >= crate::clap_host::MAX_TRACK_EFFECTS)
    {
        plugin.deactivate_node(node);
        return Err(ExportError::Clap {
            track_id,
            plugin_id: plugin.plugin_id.clone(),
            source: ClapHostError::TrackCapacityReached,
        });
    }
    channels
        .clap_cmd_tx
        .push(ClapTrackCommand::SetNode {
            track_id,
            role,
            node: Some(node),
        })
        .expect("reserved an offline plug-in slot");
    if role.is_effect() {
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetSidechain {
                track_id,
                role,
                source_track_id: sidechain,
            })
            .expect("reserved the sidechain route with the offline plug-in");
    }
    Ok(())
}

/// Retirement is a shared queue, not a synchronous reply for the last
/// slot detached. In particular a replaced or rejected mount can already
/// be waiting. Only the owner may deactivate the returned processor.
fn deactivate_retired_nodes(
    channels: &mut EngineChannels,
    plugins: &mut [(u64, Option<u64>, LoadedClapPlugin)],
    preferred: usize,
) -> bool {
    let preferred_id = plugins[preferred].2.instance_id();
    let mut returned = false;
    while let Ok(ClapPluginGarbage::Node(node)) = channels.clap_garbage_rx.pop() {
        let id = node.instance_id();
        if id == preferred_id {
            plugins[preferred].2.deactivate_node(node);
            returned = true;
        } else if let Some((_, _, owner)) =
            plugins.iter_mut().find(|(_, _, p)| p.instance_id() == id)
        {
            owner.deactivate_node(node);
        }
    }
    returned
}

/// Detaches every offline CLAP node and runs the plug-in's `deactivate` on
/// the returned node. Called on success and on every early error path.
fn detach_offline_plugins(
    engine: &mut AudioEngine,
    channels: &mut EngineChannels,
    plugins: &mut [(u64, Option<u64>, LoadedClapPlugin)],
) {
    if plugins.is_empty() {
        return;
    }
    // Setup may have stopped with a completely full ring, before the
    // first render. Make the mounts visible before asking for nodes back.
    engine.render_interleaved_f32(&mut [], 2);
    for index in 0..plugins.len() {
        let (track_id, _, plugin) = &plugins[index];
        let role = plugin.role;
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: *track_id,
                role,
                node: None,
            })
            .expect("drained offline plug-in commands before detach");
        engine.render_interleaved_f32(&mut [], 2);
        deactivate_retired_nodes(channels, plugins, index);
    }
}

fn poll_offline_plugins(
    engine: &mut AudioEngine,
    channels: &mut EngineChannels,
    plugins: &mut [(u64, Option<u64>, LoadedClapPlugin)],
    sample_rate: u32,
) -> Result<(), ExportError> {
    for index in 0..plugins.len() {
        let (track_id, sidechain_track_id, plugin) = &mut plugins[index];
        let (track_id, sidechain_track_id) = (*track_id, *sidechain_track_id);
        plugin.poll_main_thread();
        if !plugin.take_restart_requested() {
            continue;
        }
        let error_plugin_id = plugin.plugin_id.clone();
        let error_track_id = track_id;
        let error = |source| ExportError::Clap {
            track_id: error_track_id,
            plugin_id: error_plugin_id.clone(),
            source,
        };
        let role = plugin.role;
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id,
                role,
                node: None,
            })
            .map_err(|_| error(ClapHostError::TrackCapacityReached))?;
        engine.render_interleaved_f32(&mut [], 2);
        if !deactivate_retired_nodes(channels, plugins, index) {
            return Err(error(ClapHostError::Instance(
                "restart node was not returned".to_owned(),
            )));
        }
        let plugin = &mut plugins[index].2;
        let plugin_id = plugin.plugin_id.clone();
        let node = plugin
            .reactivate(sample_rate, MAX_BLOCK_FRAMES)
            .map_err(|source| ExportError::Clap {
                track_id,
                plugin_id: plugin_id.clone(),
                source,
            })?;
        // Restarts reset the route, so re-use the same paired mount.
        queue_offline_node(engine, channels, track_id, sidechain_track_id, plugin, node)?;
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
    // Match expand_for_plugin_in_reporting: relative samples and SoundFonts
    // belong to the project folder, not the export worker's working directory.
    let project_dir = project_path.and_then(Path::parent);
    for sample in crate::sample_refs::project_sample_paths(project) {
        let source = match project_dir {
            Some(dir) => dir.join(sample),
            None => sample.into(),
        };
        if paths_refer_to_same_file(path, &source)? {
            return Err(ExportError::ProtectedDestination);
        }
    }
    Ok(())
}

/// Linear gain for LUFS/peak normalization of a collected interleaved render.
#[cfg(test)]
fn normalization_gain(collected: &[f32], sample_rate: u32, config: ExportConfig) -> f32 {
    let peak = collected
        .iter()
        .fold(0.0_f32, |acc, &sample| acc.max(sample.abs()));
    let integrated = config.normalize_target_lufs.map(|_| {
        let mut meter = crate::loudness::LoudnessMeter::new(sample_rate);
        for pair in collected.as_chunks::<2>().0 {
            meter.push_frame(pair[0], pair[1]);
        }
        meter.integrated_lufs()
    });
    normalization_gain_from(peak, integrated, config)
}

/// Streaming normalization stage: clean (pre-gain) interleaved stereo
/// samples are measured (peak, and BS.1770 loudness when a LUFS target is
/// set) and spooled to a temporary raw-`f32` file beside the destination,
/// so memory stays bounded for arbitrarily long renders. The temp file is
/// removed when the stage (or its reader) drops, including on errors and
/// cancellation.
struct NormalizeStage {
    file: std::io::BufWriter<tempfile::NamedTempFile>,
    meter: Option<crate::loudness::LoudnessMeter>,
    pending_left: Option<f32>,
    peak: f32,
}

impl NormalizeStage {
    fn create(
        destination: &Path,
        sample_rate: u32,
        config: ExportConfig,
    ) -> Result<Self, ExportError> {
        let dir = destination
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let file = tempfile::Builder::new()
            .prefix(".overdaw-normalize-")
            .suffix(".f32")
            .tempfile_in(dir)
            .map_err(ExportError::Io)?;
        Ok(Self {
            file: std::io::BufWriter::with_capacity(1 << 20, file),
            meter: config
                .normalize_target_lufs
                .map(|_| crate::loudness::LoudnessMeter::new(sample_rate)),
            pending_left: None,
            peak: 0.0,
        })
    }

    fn push(&mut self, clean: f32) -> Result<(), ExportError> {
        use std::io::Write;
        self.peak = self.peak.max(clean.abs());
        if let Some(meter) = &mut self.meter {
            match self.pending_left.take() {
                Some(left) => meter.push_frame(left, clean),
                None => self.pending_left = Some(clean),
            }
        }
        self.file
            .write_all(&clean.to_le_bytes())
            .map_err(ExportError::Io)
    }

    /// Computes the normalization gain and rewinds the stage for reading.
    fn finish(self, config: ExportConfig) -> Result<(f32, StagedSamples), ExportError> {
        use std::io::Seek;
        let integrated = self.meter.as_ref().map(|meter| meter.integrated_lufs());
        let gain = normalization_gain_from(self.peak, integrated, config);
        let mut file = self
            .file
            .into_inner()
            .map_err(|err| ExportError::Io(err.into_error()))?;
        file.as_file_mut()
            .seek(std::io::SeekFrom::Start(0))
            .map_err(ExportError::Io)?;
        Ok((
            gain,
            StagedSamples {
                reader: std::io::BufReader::with_capacity(1 << 20, file),
            },
        ))
    }
}

/// Reads a [`NormalizeStage`] back, one sample at a time.
struct StagedSamples {
    reader: std::io::BufReader<tempfile::NamedTempFile>,
}

impl StagedSamples {
    fn next_sample(&mut self) -> Result<Option<f32>, ExportError> {
        use std::io::Read;
        let mut bytes = [0_u8; 4];
        match self.reader.read_exact(&mut bytes) {
            Ok(()) => Ok(Some(f32::from_le_bytes(bytes))),
            Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => Ok(None),
            Err(err) => Err(ExportError::Io(err)),
        }
    }
}

/// Normalization gain from a render's sample `peak` and, when a LUFS target
/// is set, its `integrated` loudness.
fn normalization_gain_from(peak: f32, integrated: Option<f32>, config: ExportConfig) -> f32 {
    let mut gain = 1.0_f32;
    if let Some(target) = config.normalize_target_lufs {
        let integrated = integrated.unwrap_or(f32::NEG_INFINITY);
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
    mut collect: Option<&mut NormalizeStage>,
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
            if let Some(stage) = collect.as_mut() {
                stage.push(clean)?;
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

    fn compressor() -> (LoadedClapPlugin, Box<ClapAudioNode>) {
        LoadedClapPlugin::load_from_path(
            Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
            "org.overdaw.compressor",
            "",
            ClapPluginRole::Effect(0),
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap()
    }

    #[test]
    fn offline_mount_preserves_routes_at_command_ring_boundary() {
        let mut project = Project::demo_4bar();
        let destination = project.tracks[0].id;
        let source = project.add_track("Key").unwrap();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        engine.disable_clap_swap_budget();
        let mut plugins = Vec::new();
        let mut offline = OfflineMounts {
            engine: &mut engine,
            channels: &mut channels,
            plugins: &mut plugins,
        };
        // Exercise the real 2048-slot ring boundary without loading a thousand plug-ins.
        for (track_id, free) in [(destination, 1), (daw_core::MASTER_BUS_ID, 0)] {
            while offline.channels.clap_cmd_tx.slots() > free {
                offline
                    .channels
                    .clap_cmd_tx
                    .push(ClapTrackCommand::SetSidechain {
                        track_id,
                        role: ClapPluginRole::Effect(0),
                        source_track_id: None,
                    })
                    .unwrap();
            }
            let (plugin, node) = compressor();
            offline.mount(track_id, Some(source), plugin, node).unwrap();
            offline.engine.render_interleaved_f32(&mut [], 2);
            assert_eq!(offline.engine.test_sidechain_source(track_id, 0), source);
        }
    }

    #[test]
    fn offline_teardown_returns_nodes_to_their_own_instances_out_of_order() {
        let mut project = Project::demo_4bar();
        let first = project.tracks[0].id;
        let second = project.add_track("Second compressor").unwrap();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        engine.disable_clap_swap_budget();
        let mut plugins = Vec::new();
        {
            let mut offline = OfflineMounts {
                engine: &mut engine,
                channels: &mut channels,
                plugins: &mut plugins,
            };
            for track in [first, second] {
                let (plugin, node) = compressor();
                offline.mount(track, None, plugin, node).unwrap();
            }
            // Ordinary nodes; complete a pending detach of the second before
            // cleanup starts with the first. Both owners must be reusable.
            offline
                .channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id: second,
                    role: ClapPluginRole::Effect(0),
                    node: None,
                })
                .unwrap();
        }
        assert!(channels.clap_garbage_rx.pop().is_err());
        for (_, _, owner) in &mut plugins {
            let node = owner.reactivate(48_000, MAX_BLOCK_FRAMES).unwrap();
            owner.deactivate_node(node);
        }
    }

    #[test]
    fn offline_setup_error_deactivates_mounts_before_first_render() {
        let project = Project::demo_4bar();
        let track_id = project.tracks[0].id;
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        engine.disable_clap_swap_budget();
        let capacity = channels.clap_cmd_tx.slots();
        let mut plugins = Vec::new();
        let setup = (|| -> Result<(), ClapHostError> {
            let mut offline = OfflineMounts {
                engine: &mut engine,
                channels: &mut channels,
                plugins: &mut plugins,
            };
            let (plugin, node) = compressor();
            offline.mount(track_id, None, plugin, node).unwrap();
            LoadedClapPlugin::load_from_path(
                Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
                "org.overdaw.missing",
                "",
                ClapPluginRole::Effect(1),
                48_000,
                MAX_BLOCK_FRAMES,
                None,
            )?;
            Ok(())
        })();
        assert!(setup.is_err());
        assert_eq!(channels.clap_cmd_tx.slots(), capacity);
        assert!(channels.clap_garbage_rx.pop().is_err());
        let plugin = &mut plugins[0].2;
        let fresh = plugin
            .reactivate(48_000, MAX_BLOCK_FRAMES)
            .expect("previous processor was deactivated");
        plugin.deactivate_node(fresh);
    }

    #[test]
    fn plugin_tails_add_up_through_groups_and_returns() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let other = project.add_track("Parallel").unwrap();
        let group = project.add_group_track("Bus").unwrap();
        let ret = project.add_return_track("Verb").unwrap();
        assert!(project.set_output_bus(track, Some(group)));
        project.track_mut(group).unwrap().set_send(ret, 0.5);
        // A 2 s delay into a bus that sends to a 3 s reverb; a parallel 4 s track.
        let own = std::collections::HashMap::from([
            (track, 96_000),
            (group, 0),
            (ret, 144_000),
            (other, 192_000),
        ]);
        assert_eq!(
            serial_tail_frames(&project.tracks, &own, u64::MAX),
            240_000,
            "delay then reverb ring in series"
        );
        assert_eq!(serial_tail_frames(&project.tracks, &own, 200_000), 200_000);
    }

    #[test]
    fn plugin_tails_include_active_automation_only_sends() {
        let mut project = Project::demo_4bar();
        let source = project.tracks[0].id;
        let ret = project.add_return_track("Verb").unwrap();
        let mut lane = daw_core::AutomationLane::default();
        lane.insert_point(0, 0.5);
        project
            .track_mut(source)
            .unwrap()
            .send_automation
            .push(daw_core::SendLane {
                return_id: ret,
                lane,
            });
        let own = std::collections::HashMap::from([(source, 96_000), (ret, 144_000)]);
        assert_eq!(serial_tail_frames(&project.tracks, &own, u64::MAX), 144_000);
        project.track_mut(source).unwrap().send_automation[0]
            .lane
            .enabled = true;
        assert_eq!(serial_tail_frames(&project.tracks, &own, u64::MAX), 240_000);
        assert_eq!(serial_tail_frames(&project.tracks, &own, 200_000), 200_000);
    }

    #[test]
    fn over_budget_project_export_is_refused_not_truncated() {
        // Safe-mode projects (loop expansions past the budgets) must
        // fail export with a clear reason; rendering them would
        // silently truncate loops.
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let extreme = project.add_clip(track, "Extreme", 0, u64::MAX).unwrap();
        project.add_note(track, extreme, 60, 100, 0, 1).unwrap();
        {
            let clip = project.clip_mut(track, extreme).unwrap();
            clip.looped = true;
            clip.loop_length_ticks = Some(1);
        }
        assert!(project.validate_loop_budgets().is_err());
        let destination = temp_wav_path("over_budget");
        let config = ExportConfig {
            sample_rate: 8_000,
            format: WavFormat::Float32,
            range: ExportRange::FullSong,
            tail_secs: 0.0,
            ..Default::default()
        };
        let err = export_project_to_wav(&project, &destination, config).unwrap_err();
        assert!(
            matches!(err, ExportError::LoopBudgetExceeded(_)),
            "expected LoopBudgetExceeded, got {err:?}"
        );
        assert!(
            !destination.exists(),
            "a refused export must not write a partial file"
        );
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
    fn exports_protect_project_relative_sampler_media_and_its_aliases() {
        let dir = tempfile::tempdir().unwrap();
        let project_path = dir.path().join("song.json");
        let samples = dir.path().join("Samples");
        std::fs::create_dir(&samples).unwrap();
        let source = samples.join("kick.wav");
        crate::audio_input::write_recording_wav(&source, 8_000, &[0.25; 800]).unwrap();
        let original = std::fs::read(&source).unwrap();
        let alias = dir.path().join("stem.wav");
        std::fs::hard_link(&source, &alias).unwrap();

        let mut project = Project::demo_4bar();
        let sample = crate::sample_refs::SampleRef::whole("Samples/kick.wav");
        project.tracks[0].clap_instrument = Some(daw_core::ClapPluginConfig {
            bundle_path: crate::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
            plugin_id: daw_plugins::SAMPLER_ID.to_owned(),
            state_blob: crate::sample_refs::pack_sampler_ref_state(&[], &sample, None).into(),
            ..Default::default()
        });
        let config = ExportConfig {
            sample_rate: 8_000,
            tail_secs: 0.0,
            ..Default::default()
        };
        let options = ExportOptions {
            project_path: Some(&project_path),
            overwrite: true,
            ..Default::default()
        };

        let mix = export_project_to_audio(&project, &source, config, options);
        assert!(
            matches!(mix, Err(ExportError::ProtectedDestination)),
            "{mix:?}"
        );
        let stem =
            export_tracks_to_audio(&project, &alias, config, options, &[project.tracks[0].id]);
        assert!(
            matches!(stem, Err(ExportError::ProtectedDestination)),
            "{stem:?}"
        );
        assert_eq!(std::fs::read(&source).unwrap(), original);
        assert_eq!(std::fs::read(&alias).unwrap(), original);
        // Only an unsaved project resolves that reference against the CWD.
        let relative = Path::new(&sample.path);
        validate_export_destination(&project, relative, Some(&project_path)).unwrap();
        assert!(matches!(
            validate_export_destination(&project, relative, None),
            Err(ExportError::ProtectedDestination)
        ));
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
        assert!(!f32_summary.latency_capped, "normal project is not capped");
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
    fn hardware_direct_tracks_are_excluded_from_main_mix_but_render_as_tracks() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        assert!(project.set_hardware_output(track, Some(1)));
        project.transport.loop_region =
            daw_core::LoopRegion::bars(0, 1, project.transport.time_signature, true);
        let config = ExportConfig {
            sample_rate: 48_000,
            format: WavFormat::Float32,
            range: ExportRange::LoopRegion,
            tail_secs: 0.0,
            dither: false,
            normalize_target_lufs: None,
            normalize_peak_ceiling_db: None,
            container: None,
            auto_plugin_tail: false,
        };
        let options = ExportOptions {
            overwrite: true,
            ..ExportOptions::default()
        };
        let main_path = temp_wav_path("hardware_main");
        let main =
            export_project_to_wav_with_options(&project, &main_path, config, options).unwrap();
        assert!(
            main.peak_amplitude < 1e-4,
            "main stereo export must not fold hardware-direct pairs into Master: {}",
            main.peak_amplitude
        );
        let _ = std::fs::remove_file(&main_path);

        let track_path = temp_wav_path("hardware_track");
        let stem = export_tracks_to_wav(&project, &track_path, config, options, &[track]).unwrap();
        assert!(
            stem.peak_amplitude > 0.01,
            "track render must tap the hardware-direct track: {}",
            stem.peak_amplitude
        );
        let _ = std::fs::remove_file(&track_path);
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
    fn normalized_exports_stream_through_a_temp_stage_and_clean_it_up() {
        let mut project = Project::demo_4bar();
        project.transport.loop_region =
            daw_core::LoopRegion::bars(0, 2, TimeSignature::FOUR_FOUR, true);
        let dir = tempfile::tempdir().unwrap();
        for format in [WavFormat::Pcm16, WavFormat::Pcm24, WavFormat::Float32] {
            let path = dir.path().join(format!("norm_{format:?}.wav"));
            let cfg = ExportConfig {
                format,
                range: ExportRange::LoopRegion,
                tail_secs: 0.0,
                normalize_target_lufs: Some(-16.0),
                ..ExportConfig::default()
            };
            let summary = export_project_to_wav(&project, &path, cfg).unwrap();
            assert!(summary.frames_written > 0);
            let audio = crate::decode_audio_file(&path).unwrap();
            assert_eq!(audio.left_slice().len() as u64, summary.frames_written);
            let mut meter = crate::loudness::LoudnessMeter::new(audio.sample_rate);
            let mut peak = 0.0_f32;
            for (l, r) in audio.left_slice().iter().zip(audio.right_slice()) {
                meter.push_frame(*l, *r);
                peak = peak.max(l.abs()).max(r.abs());
            }
            let integrated = meter.integrated_lufs();
            assert!(
                (integrated + 16.0).abs() <= 0.5,
                "{format:?}: {integrated} LUFS, want -16 ±0.5"
            );
            assert!(
                (peak - summary.peak_amplitude).abs() < 1e-3,
                "{format:?}: reported peak {} vs file {peak}",
                summary.peak_amplitude
            );
        }
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| !name.starts_with("norm_"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "temp stage left behind: {leftovers:?}"
        );
    }

    #[test]
    fn cancelled_normalized_export_leaves_no_destination_or_stage() {
        let mut project = Project::demo_4bar();
        project.transport.loop_region =
            daw_core::LoopRegion::bars(0, 4, TimeSignature::FOUR_FOUR, true);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cancelled.wav");
        let cancel = AtomicBool::new(false);
        let done = AtomicU64::new(0);
        // Cancel once rendering has visibly started.
        let cfg = ExportConfig {
            range: ExportRange::LoopRegion,
            tail_secs: 0.0,
            normalize_peak_ceiling_db: Some(-1.0),
            ..ExportConfig::default()
        };
        let finished = AtomicBool::new(false);
        let err = std::thread::scope(|scope| {
            scope.spawn(|| {
                while done.load(Ordering::Relaxed) == 0 && !finished.load(Ordering::Relaxed) {
                    std::thread::yield_now();
                }
                cancel.store(true, Ordering::Relaxed);
            });
            let result = export_project_to_wav_with_options(
                &project,
                &path,
                cfg,
                ExportOptions {
                    cancel: Some(&cancel),
                    progress_done: Some(&done),
                    ..ExportOptions::default()
                },
            );
            finished.store(true, Ordering::Relaxed);
            result
        });
        // Either the cancel landed mid-render, or the render finished first
        // (fast machines); with a cancel the directory must be empty.
        if matches!(err, Err(ExportError::Cancelled)) {
            let entries: Vec<_> = std::fs::read_dir(dir.path())
                .unwrap()
                .filter_map(Result::ok)
                .map(|entry| entry.file_name())
                .collect();
            assert!(entries.is_empty(), "left behind: {entries:?}");
        } else {
            assert!(err.is_ok(), "{err:?}");
        }
    }

    #[test]
    fn flac_wav_source_reads_matching_blocks_without_loading_the_song() {
        struct Capture(Vec<i32>);
        impl flacenc::source::Fill for Capture {
            fn fill_interleaved(
                &mut self,
                interleaved: &[i32],
            ) -> Result<(), flacenc::error::SourceError> {
                self.0.extend_from_slice(interleaved);
                Ok(())
            }
            fn fill_le_bytes(
                &mut self,
                _: &[u8],
                _: usize,
            ) -> Result<(), flacenc::error::SourceError> {
                unreachable!("the WAV source fills interleaved samples")
            }
        }
        use flacenc::source::Source;
        let dir = tempfile::tempdir().unwrap();
        for bits in [16_u16, 24] {
            let path = dir.path().join(format!("src{bits}.wav"));
            let spec = hound::WavSpec {
                channels: 2,
                sample_rate: 44_100,
                bits_per_sample: bits,
                sample_format: hound::SampleFormat::Int,
            };
            let frames = 10_000_usize; // not a multiple of the block size
            let expected: Vec<i32> = (0..frames * 2)
                .map(|i| ((i as i32 * 37) % 30_000) - 15_000)
                .collect();
            let mut writer = hound::WavWriter::create(&path, spec).unwrap();
            for &sample in &expected {
                if bits == 16 {
                    writer.write_sample(sample as i16).unwrap();
                } else {
                    writer.write_sample(sample * 100).unwrap();
                }
            }
            writer.finalize().unwrap();
            let mut reader = hound::WavReader::open(&path).unwrap();
            let mut source = WavFlacSource {
                reader: &mut reader,
                bits: usize::from(bits),
                sample_rate: 44_100,
                block: Vec::new(),
                read_error: None,
                cancel: None,
            };
            assert_eq!(source.len_hint(), Some(frames));
            let mut capture = Capture(Vec::new());
            let mut reads = Vec::new();
            loop {
                let read = source.read_samples(4_096, &mut capture).unwrap();
                reads.push(read);
                if read == 0 {
                    break;
                }
            }
            assert_eq!(reads, vec![4_096, 4_096, 1_808, 0]);
            assert!(
                source.block.capacity() <= 4_096 * 2 + 64,
                "one block buffered"
            );
            let want: Vec<i32> = if bits == 16 {
                expected
            } else {
                expected.iter().map(|s| s * 100).collect()
            };
            assert_eq!(capture.0, want, "{bits}-bit samples");
        }
    }

    #[test]
    fn streamed_flac_is_byte_identical_to_the_whole_stream_encoder() {
        use flacenc::component::BitRepr;
        use flacenc::error::Verify;
        let dir = tempfile::tempdir().unwrap();
        for bits in [16_u16, 24] {
            let wav = dir.path().join(format!("in{bits}.wav"));
            let spec = hound::WavSpec {
                channels: 2,
                sample_rate: 48_000,
                bits_per_sample: bits,
                sample_format: hound::SampleFormat::Int,
            };
            let frames = 9_000_usize;
            let samples: Vec<i32> = (0..frames * 2)
                .map(|i| {
                    let t = i as f32 / 96.0;
                    let scale = if bits == 16 { 20_000.0 } else { 5_000_000.0 };
                    (t.sin() * scale) as i32
                })
                .collect();
            let mut writer = hound::WavWriter::create(&wav, spec).unwrap();
            for &sample in &samples {
                if bits == 16 {
                    writer.write_sample(sample as i16).unwrap();
                } else {
                    writer.write_sample(sample).unwrap();
                }
            }
            writer.finalize().unwrap();

            let out = dir.path().join(format!("out{bits}.flac"));
            let mut file = AtomicFile::create(&out).unwrap();
            encode_flac_file(&wav, usize::from(bits), &mut file, None, None).unwrap();
            file.commit(true).unwrap();
            let streamed = std::fs::read(&out).unwrap();

            let encoder = flacenc::config::Encoder::default().into_verified().unwrap();
            let source =
                flacenc::source::MemSource::from_samples(&samples, 2, usize::from(bits), 48_000);
            let mut stream =
                flacenc::encode_with_fixed_block_size(&encoder, source, encoder.block_size)
                    .unwrap();
            stream
                .stream_info_mut()
                .set_block_sizes(encoder.block_size, encoder.block_size)
                .unwrap();
            let mut sink = flacenc::bitsink::ByteSink::new();
            stream.write(&mut sink).unwrap();
            assert_eq!(streamed.len(), sink.as_slice().len(), "{bits}-bit length");
            assert!(streamed == sink.as_slice(), "{bits}-bit bytes differ");
        }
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
