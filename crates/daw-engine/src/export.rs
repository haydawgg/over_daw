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
    /// When true, extend the export tail for sounding native synth releases
    /// and CLAP `PluginTail` reports along the rendered signal paths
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
                        let automated = track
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

/// Sum serial inserts and take the longest parallel route before adding
/// the master chain. Identical aggregation for activation and the range end.
fn mounted_tail_frames(
    tracks: &[daw_core::Shared<daw_core::Track>],
    plugins: &mut [(u64, Option<u64>, LoadedClapPlugin)],
    cap: u64,
    mut chains: std::collections::HashMap<u64, u64>,
    mut reported: impl FnMut(u64, &mut LoadedClapPlugin) -> Result<u32, ClapHostError>,
) -> Result<(u64, u64), ExportError> {
    // Both built-in sample instruments report safe upper bounds, not the
    // duration actually played: the sampler budgets for its slowest key;
    // a rack pad's decay may outlast its entire recording. Render that full
    // budget, but do not *write* an exactly silent suffix attributable only
    // to these instruments. Preserve user padding and other processors' tails.
    let has_trimmable_tail = |p: &LoadedClapPlugin| {
        matches!(
            p.plugin_id.as_str(),
            daw_plugins::SAMPLER_ID | daw_plugins::DRUM_RACK_ID
        ) && crate::clap_host::is_builtin_bundle(Path::new(&p.bundle_path))
    };
    let mut other = plugins
        .iter()
        .any(|(_, _, p)| has_trimmable_tail(p))
        .then(|| chains.clone());
    let (mut master, mut other_master) = (0, 0);
    for (id, _, plugin) in plugins {
        let amount = reported(*id, plugin).map_err(|source| ExportError::Clap {
            track_id: *id,
            plugin_id: plugin.plugin_id.clone(),
            source,
        })?;
        let at_master = *id == daw_core::MASTER_BUS_ID;
        let chain = if at_master {
            &mut master
        } else {
            chains.entry(*id).or_insert(0)
        };
        *chain = add_plugin_tail(*chain, amount, cap);
        if !has_trimmable_tail(plugin)
            && let Some(other) = &mut other
        {
            let chain = if at_master {
                &mut other_master
            } else {
                other.entry(*id).or_insert(0)
            };
            *chain = add_plugin_tail(*chain, amount, cap);
        }
    }
    let full = serial_tail_frames(tracks, &chains, cap)
        .saturating_add(master)
        .min(cap);
    let floor = other.map_or(full, |other| {
        serial_tail_frames(tracks, &other, cap)
            .saturating_add(other_master)
            .min(cap)
    });
    Ok((full, floor))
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

/// Media the renderer actually omitted from an explicitly partial export.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RenderOmission {
    Audio(crate::MissingMedia),
    Plugin {
        track_id: u64,
        plugin_id: String,
        reason: String,
    },
}

/// Summary returned when an offline WAV export succeeds.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, PartialEq)]
pub struct ExportSummary {
    pub frames_written: u64,
    pub duration_secs: f64,
    pub peak_amplitude: f32,
    /// A plug-in chain exceeded max latency compensation during the
    /// render, so that chain played late in the exported file.
    #[serde(default)]
    pub latency_capped: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub omissions: Vec<RenderOmission>,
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
    MissingPluginMedia {
        track_id: u64,
        plugin_id: String,
        reason: String,
    },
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
            Self::MissingPluginMedia {
                track_id,
                plugin_id,
                reason,
            } => {
                write!(
                    f,
                    "media unavailable for {plugin_id} on track {track_id}: {reason}"
                )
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
            respect_solo: false,
        },
    )
}

/// The shared desktop/engine capture budget for a protected musical
/// comparison. Eight slow bars can easily exceed thirty seconds; the
/// desktop already bounds these excerpts to two minutes.
pub const COMPARISON_SAMPLE_RATE: u32 = 48_000;
pub const MAX_COMPARISON_SECS: u32 = 120;
pub const MAX_COMPARISON_FRAMES: u64 = COMPARISON_SAMPLE_RATE as u64 * MAX_COMPARISON_SECS as u64;

/// Render a full 48 kHz verification master and keep one short, interleaved
/// stereo excerpt before quantization. Both outputs share the same DSP pass,
/// including pre-roll, latency compensation and plug-in state.
pub fn export_comparison(
    project: &Project,
    path: &Path,
    project_path: Option<&Path>,
    [start, end]: [u64; 2],
) -> Result<(ExportSummary, Vec<f32>), ExportError> {
    project
        .validate_loop_budgets()
        .map_err(ExportError::LoopBudgetExceeded)?;
    if start >= end || end - start > MAX_COMPARISON_FRAMES {
        return Err(ExportError::RangeTooLarge);
    }
    let mut excerpt = Excerpt {
        start,
        end,
        samples: Vec::with_capacity((end - start) as usize * 2),
    };
    let summary = render_to_wav_inner(
        project,
        project,
        path,
        ExportConfig {
            sample_rate: COMPARISON_SAMPLE_RATE,
            range: ExportRange::FullSong,
            format: WavFormat::Pcm16,
            tail_secs: 0.5,
            dither: false,
            ..Default::default()
        },
        ExportOptions {
            project_path,
            ..Default::default()
        },
        false,
        TrackRenderFlags {
            stem_taps: &[],
            audible_ids: &[],
            is_track_render: false,
            respect_solo: false,
        },
        WavFormat::Pcm16,
        Some(&mut excerpt),
    )?;
    Ok((summary, excerpt.samples))
}

struct Excerpt {
    start: u64,
    end: u64,
    samples: Vec<f32>,
}

/// A static VCA mute closes the same gate as an explicit track mute,
/// including pre-fader sends and detector feeds. A zero VCA fader does
/// not close that gate. Match the graph's valid VCA assignment check.
fn muted_for_render(project: &Project, track: &daw_core::Track) -> bool {
    track.muted
        || track
            .vca
            .and_then(|id| project.track(id))
            .is_some_and(|vca| vca.is_vca() && vca.muted)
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
            if muted_for_render(project, track) && !taps.contains(&track.id) {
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

/// Tracks whose media or devices the native offline Master render needs.
/// Work back from the master, keeping sends and detector feeds that
/// bypass an otherwise muted parent, then apply the same solo and track
/// limits as the render. Hardware-only routes without a Master dependency
/// are excluded. This is possible signal-path coverage, not a waveform or
/// exact loudness analysis.
#[must_use]
pub fn master_render_dependency_ids(project: &Project) -> Vec<u64> {
    let mut taps: Vec<_> = project
        .tracks
        .iter()
        .filter(|track| {
            !muted_for_render(project, track)
                && track.output_bus.is_none()
                && track.hardware_output.is_none()
        })
        .map(|track| track.id)
        .collect();
    taps.extend(
        project
            .master_effects
            .iter()
            .filter(|cfg| !cfg.bypassed)
            .filter_map(|cfg| cfg.sidechain_track_id)
            .filter(|id| {
                project
                    .track(*id)
                    .is_some_and(|track| !muted_for_render(project, track))
            }),
    );
    let dependencies = audible_dependency_ids(project, &taps);
    let any_solo = project
        .tracks
        .iter()
        .take(MAX_TRACKS)
        .any(|track| track.solo && !track.is_return());
    project
        .tracks
        .iter()
        .take(MAX_TRACKS)
        .filter(|track| {
            !track.muted
                && dependencies.contains(&track.id)
                && (!any_solo
                    || track.is_return()
                    || daw_core::Track::solo_audible(track, &project.tracks))
        })
        .map(|track| track.id)
        .collect()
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
    export_tracks_inner(project, path, config, options, track_ids, false)
}

/// Renders diagnostic taps (e.g. Co-Producer bus-first diagnostics) while
/// preserving effective solo and mute gates so solo-excluded members are not
/// reintroduced into a group or return measurement.
pub fn export_diagnostic_tracks_to_wav(
    project: &Project,
    path: &Path,
    config: ExportConfig,
    options: ExportOptions<'_>,
    track_ids: &[u64],
) -> Result<ExportSummary, ExportError> {
    export_tracks_inner(project, path, config, options, track_ids, true)
}

fn export_tracks_inner(
    project: &Project,
    path: &Path,
    config: ExportConfig,
    options: ExportOptions<'_>,
    track_ids: &[u64],
    respect_solo: bool,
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

    let mut audible = audible_dependency_ids(project, &taps);
    if respect_solo {
        let any_solo = project
            .tracks
            .iter()
            .take(MAX_TRACKS)
            .any(|track| track.solo && !track.is_return());
        audible.retain(|id| {
            project.track(*id).is_some_and(|track| {
                !muted_for_render(project, track)
                    && (!any_solo
                        || track.is_return()
                        || daw_core::Track::solo_audible(track, &project.tracks))
            })
        });
    }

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
            respect_solo,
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
    respect_solo: bool,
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
            None,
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
        None,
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
    mut excerpt: Option<&mut Excerpt>,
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
    let mut omissions: Vec<_> = warnings.into_iter().map(RenderOmission::Audio).collect();
    // The plugin instances outlive the audio nodes, including during error unwinding.
    let mut mounted_claps = Vec::new();
    // Relative sample-reference paths resolve against the project folder.
    let project_dir = options.project_path.and_then(Path::parent);
    let (mut engine, mut channels) =
        AudioEngine::from_project_with_audio(sample_rate, render_project, audio_schedule);
    // Track/stem/freeze renders are summation ingredients: never let the
    // mix-bus soft clipper reshape them before they are summed again.
    engine.disable_clap_swap_budget();
    engine.exclude_hardware_monitor();
    if preserve_headroom || track_flags.is_track_render {
        engine.disable_output_soft_clip();
    }
    if !track_flags.stem_taps.is_empty() {
        engine.prepare_stem_render(
            track_flags.stem_taps,
            track_flags.audible_ids,
            track_flags.respect_solo,
        );
    }

    let mut offline = OfflineMounts {
        engine: &mut engine,
        channels: &mut channels,
        plugins: &mut mounted_claps,
    };

    let rendering_stems = !track_flags.stem_taps.is_empty();
    let master_ids = master_render_dependency_ids(render_project);
    for track in render_project
        .tracks
        .iter()
        .take(MAX_TRACKS)
        .filter(|track| {
            !track.is_frozen()
                && (if rendering_stems {
                    track_flags.audible_ids.contains(&track.id)
                } else {
                    master_ids.contains(&track.id)
                })
        })
    {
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
                Err(err) if options.allow_missing_media => (
                    std::borrow::Cow::Borrowed(cfg.state_blob.as_ref()),
                    vec![err.to_string()],
                ),
                Err(err) => {
                    return Err(ExportError::MissingPluginMedia {
                        track_id: track.id,
                        plugin_id: cfg.plugin_id.clone(),
                        reason: err.to_string(),
                    });
                }
            };
            if !warnings.is_empty() && !options.allow_missing_media {
                return Err(ExportError::MissingPluginMedia {
                    track_id: track.id,
                    plugin_id: cfg.plugin_id.clone(),
                    reason: warnings.join("; "),
                });
            }
            omissions.extend(warnings.into_iter().map(|reason| RenderOmission::Plugin {
                track_id: track.id,
                plugin_id: cfg.plugin_id.clone(),
                reason,
            }));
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
            offline.mount(track.id, cfg.sidechain_track_id, loaded, node)?;
        }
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
                Err(err) if options.allow_missing_media => (
                    std::borrow::Cow::Borrowed(cfg.state_blob.as_ref()),
                    vec![err.to_string()],
                ),
                Err(err) => {
                    return Err(ExportError::MissingPluginMedia {
                        track_id: daw_core::MASTER_BUS_ID,
                        plugin_id: cfg.plugin_id.clone(),
                        reason: err.to_string(),
                    });
                }
            };
            if !warnings.is_empty() && !options.allow_missing_media {
                return Err(ExportError::MissingPluginMedia {
                    track_id: daw_core::MASTER_BUS_ID,
                    plugin_id: cfg.plugin_id.clone(),
                    reason: warnings.join("; "),
                });
            }
            omissions.extend(warnings.into_iter().map(|reason| RenderOmission::Plugin {
                track_id: daw_core::MASTER_BUS_ID,
                plugin_id: cfg.plugin_id.clone(),
                reason,
            }));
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
            offline.mount(
                daw_core::MASTER_BUS_ID,
                cfg.sidechain_track_id,
                loaded,
                node,
            )?;
        }
    }

    // Estimate on activation for initial progress and validate the final range
    // again when the processor has seen the song's actual parameter values.
    let mut tail_frames = configured_tail_frames;
    let mut keep_tail = configured_tail_frames;
    if config.auto_plugin_tail {
        let (full, floor) = mounted_tail_frames(
            &render_project.tracks,
            offline.plugins,
            max_auto_tail_frames,
            Default::default(),
            |_, plugin| Ok(plugin.tail_frames()),
        )?;
        tail_frames = tail_frames.max(full);
        keep_tail = keep_tail.max(floor);
    }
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
            for playing in [true, false] {
                let frames = if playing {
                    end_sample
                } else {
                    if config.auto_plugin_tail {
                        // The fallback synth continues feeding its inserts and buses
                        // after Stop. Count only voices sounding at the range boundary,
                        // and only on tracks involved in this Master or stem render.
                        let ids = if rendering_stems {
                            track_flags.audible_ids
                        } else {
                            &master_ids
                        };
                        let sources = engine.pending_synth_tails(ids);
                        let (actual, floor) = mounted_tail_frames(
                            &render_project.tracks,
                            mounted_claps,
                            max_auto_tail_frames,
                            sources,
                            |id, plugin| {
                                engine
                                    .processed_local_tail(id, plugin.role)
                                    .map_or_else(|| plugin.processed_controller_tail(), Ok)
                            },
                        )?;
                        tail_frames = tail_frames.max(actual);
                        keep_tail = keep_tail.max(floor);
                        let total_frames = song_frames.saturating_add(tail_frames);
                        if total_frames > max_wav_frames {
                            return Err(ExportError::RangeTooLarge);
                        }
                        if let Some(total) = options.progress_total {
                            total.store(total_frames, Ordering::Relaxed);
                        }
                    }
                    tail_frames + output_latency
                };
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
                    excerpt.as_deref_mut(),
                    (!playing && tail_frames > keep_tail)
                        .then_some(song_frames.saturating_add(keep_tail)),
                )?;
            }
            if tail_frames > keep_tail {
                if let Some(total) = options.progress_total {
                    total.store(frames_written, Ordering::Relaxed);
                }
                if let Some(capture) = excerpt.as_deref_mut() {
                    let kept = frames_written
                        .min(capture.end)
                        .saturating_sub(capture.start);
                    capture.samples.truncate(kept.saturating_mul(2) as usize);
                }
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
        omissions,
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
    let project_dir = project_path.and_then(Path::parent);
    // Direct engine callers may supply projects straight from disk. Protect
    // inactive takes and frozen audio even when playback never opens them.
    let protected = project
        .tracks
        .iter()
        .flat_map(|track| {
            track.all_media_paths().map(Path::new).chain(
                track
                    .clap_instrument
                    .iter()
                    .chain(track.clap_effects.iter())
                    .map(|plugin| Path::new(&plugin.bundle_path))
                    .filter(|path| !crate::clap_host::is_builtin_bundle(path)),
            )
        })
        .chain(
            project
                .master_effects
                .iter()
                .map(|plugin| Path::new(&plugin.bundle_path))
                .filter(|path| !crate::clap_host::is_builtin_bundle(path)),
        );
    if let Some(song) = project_path
        && paths_refer_to_same_file(path, song)?
    {
        return Err(ExportError::ProtectedDestination);
    }
    for source in protected {
        if paths_refer_to_same_file(path, source)? {
            return Err(ExportError::ProtectedDestination);
        }
        if let Some(folder) = project_dir
            && source.is_relative()
        {
            let resolved = daw_core::file_io::project_media_path(folder, &source.to_string_lossy());
            if paths_refer_to_same_file(path, &resolved)? {
                return Err(ExportError::ProtectedDestination);
            }
        }
    }
    // Match expand_for_plugin_in_reporting: relative samples and SoundFonts
    // belong to the project folder, not the export worker's working directory.
    for sample in crate::sample_refs::project_sample_paths(project) {
        let source = match project_dir {
            Some(dir) => daw_core::file_io::project_media_path(dir, &sample),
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

/// Defers only a run of *exact* trailing digital zeroes and only beyond a
/// known floor. A later nonzero frame flushes all preceding silence, however
/// long the gap. Work on float input, before dither, normalization or encoding:
/// quiet notes are never mistaken for silence. Memory is constant.
#[derive(Default)]
struct SilentSuffix {
    pending_frames: u64,
}

impl SilentSuffix {
    fn split<'a>(&mut self, stereo: &'a [f32], written: u64, floor: u64) -> (u64, &'a [f32]) {
        let frames = stereo.len() / 2;
        let keep = floor
            .saturating_sub(written.saturating_add(self.pending_frames))
            .min(frames as u64) as usize;
        let last = stereo[keep * 2..]
            .as_chunks::<2>()
            .0
            .iter()
            .rposition(|f| f[0].to_bits() != 0 || f[1].to_bits() != 0);
        let end = keep + last.map_or(0, |i| i + 1);
        let flush = if end > 0 {
            std::mem::take(&mut self.pending_frames)
        } else {
            0
        };
        self.pending_frames += (frames - end) as u64;
        (flush, &stereo[..end * 2])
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
    mut excerpt: Option<&mut Excerpt>,
    silence_floor: Option<u64>,
) -> Result<(), ExportError> {
    let mut suffix = SilentSuffix::default();
    let mut remaining = total_frames;
    while remaining > 0 {
        let chunk = remaining.min(EXPORT_CHUNK_FRAMES as u64) as usize;
        let slice = &mut buffer[..chunk * 2];
        render(slice)?;

        let skip = (*skip_frames).min(chunk as u64);
        *skip_frames -= skip;
        let written = &slice[skip as usize * 2..];
        let clean_sample = |sample: f32| {
            if sample.is_finite() {
                if preserve_headroom {
                    sample
                } else {
                    sample.clamp(-1.0, 1.0)
                }
            } else {
                0.0
            }
        };
        if let Some(capture) = excerpt.as_deref_mut() {
            let offset = frames_written.saturating_add(suffix.pending_frames);
            let first = capture.start.saturating_sub(offset);
            let last = capture
                .end
                .saturating_sub(offset)
                .min((written.len() / 2) as u64);
            if first < last {
                capture.samples.extend(
                    written[first as usize * 2..last as usize * 2]
                        .iter()
                        .copied()
                        .map(clean_sample),
                );
            }
        }
        let (flush, written) = silence_floor.map_or((0, written), |floor| {
            suffix.split(written, *frames_written, floor)
        });
        for sample in std::iter::repeat_n(0.0, (flush * 2) as usize).chain(written.iter().copied())
        {
            let clean = clean_sample(sample);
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

        *frames_written = frames_written.saturating_add(flush + (written.len() / 2) as u64);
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
mod tests;
