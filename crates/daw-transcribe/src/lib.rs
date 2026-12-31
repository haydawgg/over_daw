//! Audio-to-MIDI for OverDAW: decoding and downloading sources, stem
//! separation, melodic and drum transcription, and importing the result into
//! a project. Split out of `daw-engine` so the real-time engine builds
//! without the ML, download and hashing dependencies.

pub mod beatbox;
pub mod beats;
pub mod drum_kit;
mod expression;
pub mod ingest;
pub mod multi_instrument;
pub mod musical;
#[cfg(feature = "neural")]
pub mod neural;
pub mod profile;
pub mod review;
pub mod sample_facts;
pub mod soundfont;
pub mod stems;
#[cfg(feature = "onnx")]
pub mod stems_guitar;
pub mod transcribe;
pub mod worker;
pub mod youtube_audio;

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use daw_core::{ClapPluginConfig, LoopRegion, MidiControlKind, Project, clamp_bpm};

/// File name and SHA-256 of the pitch-tracking model.
#[must_use]
pub const fn expression_model() -> (&'static str, &'static str) {
    (expression::CREPE_MODEL_FILE, expression::CREPE_MODEL_SHA256)
}

pub use drum_kit::{ExtractedDrumKit, extract_song_drum_kit};
pub use ingest::{
    AudioSource, DownloadedAudio, decode_local_file, prepare_for_separation,
    prepare_for_transcription,
};
pub use musical::{KeyEstimate, cleanup_melodic_notes, detect_key, extract_tempo_points};
pub use profile::{InstrumentRole, StemProfile, configure_track_for_role};
pub use soundfont::{
    DEFAULT_SOUNDFONT_FILE, DEFAULT_SOUNDFONT_SHA256, DEFAULT_SOUNDFONT_URL,
    configure_track_for_gm, ensure_default_soundfont, find_available_soundfont, gm_player_config,
    soundfont_cache_dir,
};
pub use stems::{RemoteApiSeparator, SeparatorBackend, Stem, StemSeparator};
pub use transcribe::{
    DecodeOptions, MelodicOutput, TranscribedNote, TranscriptionConfig, notes_to_midi_notes,
    notes_to_midi_notes_aligned, notes_to_midi_notes_with_tempo, seconds_to_tick,
};
pub use worker::{PipelineConfig, PipelineProgress, TranscriptionMode, spawn_pipeline};

#[derive(Debug)]
pub enum AudioToMidiError {
    Cancelled,
    Io(std::io::Error),
    Message(String),
}

impl fmt::Display for AudioToMidiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => write!(f, "cancelled"),
            Self::Io(err) => write!(f, "{err}"),
            Self::Message(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for AudioToMidiError {}

impl From<std::io::Error> for AudioToMidiError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<String> for AudioToMidiError {
    fn from(value: String) -> Self {
        Self::Message(value)
    }
}

impl From<&str> for AudioToMidiError {
    fn from(value: &str) -> Self {
        Self::Message(value.to_owned())
    }
}

pub type Result<T> = std::result::Result<T, AudioToMidiError>;

pub fn msg(text: impl Into<String>) -> AudioToMidiError {
    AudioToMidiError::Message(text.into())
}

pub fn check_cancelled(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(AudioToMidiError::Cancelled)
    } else {
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StemKind {
    Drums,
    Bass,
    Guitar,
    Piano,
    Other,
    Vocals,
}

impl StemKind {
    pub const ALL: [Self; 6] = [
        Self::Drums,
        Self::Bass,
        Self::Guitar,
        Self::Piano,
        Self::Other,
        Self::Vocals,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Drums => "Drums",
            Self::Bass => "Bass",
            Self::Guitar => "Guitar",
            Self::Piano => "Piano",
            Self::Other => "Other / Synth",
            Self::Vocals => "Vocals",
        }
    }

    #[must_use]
    pub const fn track_name(self) -> &'static str {
        match self {
            Self::Drums => "Drums",
            Self::Bass => "Bass",
            Self::Guitar => "Guitar",
            Self::Piano => "Piano",
            Self::Other => "Synth / Melody",
            Self::Vocals => "Vocals",
        }
    }

    #[must_use]
    pub const fn is_melodic(self) -> bool {
        !matches!(self, Self::Drums)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AudioBuffer {
    pub sample_rate: u32,
    pub channels: Vec<Vec<f32>>,
}

impl AudioBuffer {
    #[must_use]
    pub fn new(sample_rate: u32, channels: Vec<Vec<f32>>) -> Self {
        let frames = channels.iter().map(Vec::len).min().unwrap_or(0);
        let channels = channels
            .into_iter()
            .map(|mut channel| {
                channel.truncate(frames);
                for sample in &mut channel {
                    if !sample.is_finite() {
                        *sample = 0.0;
                    }
                }
                channel
            })
            .collect();
        Self {
            sample_rate,
            channels,
        }
    }

    #[must_use]
    pub fn frames(&self) -> usize {
        self.channels.first().map_or(0, Vec::len)
    }

    #[must_use]
    pub fn channel_count(&self) -> usize {
        self.channels.len()
    }

    #[must_use]
    pub fn duration_secs(&self) -> f64 {
        if self.sample_rate == 0 {
            0.0
        } else {
            self.frames() as f64 / f64::from(self.sample_rate)
        }
    }

    #[must_use]
    pub fn mono(&self) -> Vec<f32> {
        ingest::remix_channels(&self.channels, 1)
            .into_iter()
            .next()
            .unwrap_or_default()
    }
}

pub type PreparedBuffer = AudioBuffer;

#[derive(Debug, Clone)]
pub struct ImportResult {
    pub source_audio: Option<std::sync::Arc<review::SourceAudio>>,
    pub title: String,
    pub bpm: Option<f64>,
    pub beat_phase_secs: f64,
    pub duration_secs: f64,
    pub stems: Vec<StemTranscription>,
    pub separator_label: String,
    pub transcriber_label: String,
    /// Detected musical key (Batch 3), when melodic stems were transcribed.
    pub detected_key: Option<KeyEstimate>,
    /// Variable tempo drift points (Batch 3); empty for steady-tempo songs.
    pub tempo_points: Vec<daw_core::TempoPoint>,
    /// Non-fatal provenance warnings (backend fallbacks), shown in review.
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct StemTranscription {
    pub kind: StemKind,
    pub name: String,
    pub role: InstrumentRole,
    /// General MIDI program for this track (Batch 3: exact MuScriptor program
    /// in multi-instrument mode; otherwise `role.gm_program()`).
    pub gm_program: u8,
    /// Whether this track is a drum track (GM drum kit / sampled kit).
    pub is_drum: bool,
    pub profile: StemProfile,
    pub notes: Vec<TranscribedNote>,
    pub control_events: Vec<(f64, MidiControlKind, i16)>,
    /// Isolated stem audio saved by the worker, when enabled.
    pub audio_stem_path: Option<PathBuf>,
    /// Song-sampled drum kit (Drum Rack), for drum stems when enabled.
    pub extracted_drum_kit: Option<ExtractedDrumKit>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstrumentChoice {
    /// Built-in OverDAW GM SoundFont player at a GM program (drum_mode = kit).
    GmSoundFont {
        program: u8,
        drum_mode: bool,
    },
    /// Drum Rack kit sampled from the song's own drum stem.
    SampledDrumKit,
    BuiltIn(InstrumentRole),
    Clap(ClapPluginConfig),
    /// Keep the isolated stem audio instead of MIDI notes.
    AudioStem,
    Skip,
}

#[derive(Debug, Clone)]
pub struct ImportOptions {
    /// Uniform 1/16 quantize strength (`0` = off), unless
    /// `quantize_per_instrument` is set.
    pub quantize_strength: f32,
    /// Quantize by instrument instead of uniformly: drums 100%, bass/
    /// piano/guitar 50%, vocals/other 25% (one global strength is wrong in
    /// both directions for a full band). Overrides `quantize_strength`.
    pub quantize_per_instrument: bool,
    pub align_to_beat: bool,
    pub adopt_bpm: bool,
    pub replace_existing_tracks: bool,
    pub match_mix_levels: bool,
    /// Also add muted original-audio stem tracks for A/B comparison.
    pub include_muted_audio_stems: bool,
    /// GM SoundFont (.sf2) for `InstrumentChoice::GmSoundFont`, if available.
    pub soundfont_path: Option<PathBuf>,
    /// Apply the detected variable tempo map (`ImportResult::tempo_points`).
    pub follow_tempo_drift: bool,
    pub track_choices: Vec<InstrumentChoice>,
}

impl Default for ImportOptions {
    fn default() -> Self {
        Self {
            quantize_strength: 0.0,
            quantize_per_instrument: false,
            align_to_beat: true,
            adopt_bpm: true,
            replace_existing_tracks: false,
            match_mix_levels: true,
            include_muted_audio_stems: false,
            soundfont_path: find_available_soundfont(),
            follow_tempo_drift: false,
            track_choices: Vec::new(),
        }
    }
}

pub fn apply_import_result(
    project: &mut Project,
    result: &ImportResult,
    quantize: bool,
    adopt_bpm: bool,
) -> Vec<u64> {
    apply_import_result_with_options(
        project,
        result,
        &ImportOptions {
            quantize_strength: if quantize { 1.0 } else { 0.0 },
            adopt_bpm,
            ..ImportOptions::default()
        },
    )
}

pub fn apply_import_result_with_options(
    project: &mut Project,
    result: &ImportResult,
    options: &ImportOptions,
) -> Vec<u64> {
    let active_stems: Vec<(&StemTranscription, InstrumentChoice)> = result
        .stems
        .iter()
        .enumerate()
        .filter_map(|(idx, stem)| {
            let choice = options
                .track_choices
                .get(idx)
                .cloned()
                .unwrap_or(InstrumentChoice::BuiltIn(stem.role));
            (!matches!(choice, InstrumentChoice::Skip)).then_some((stem, choice))
        })
        .collect();

    if active_stems.is_empty() {
        return Vec::new();
    }
    // All or nothing: an import that cannot fit the track limit changes
    // nothing rather than landing a silent partial set of tracks (the UI
    // explains the shortfall before calling this).
    let existing = if options.replace_existing_tracks {
        0
    } else {
        project.tracks.len()
    };
    if existing + import_track_count(result, options) > daw_core::MAX_TRACKS {
        return Vec::new();
    }

    if options.replace_existing_tracks {
        let old_ids: Vec<u64> = project.tracks.iter().map(|t| t.id).collect();
        project.midi_mappings.retain(|mapping| {
            daw_core::midi_target_track_id(&mapping.target).is_none_or(|id| !old_ids.contains(&id))
                && !matches!(
                    &mapping.target,
                    daw_core::MidiLearnTarget::TrackSend { return_id, .. }
                        if old_ids.contains(return_id)
                )
        });
        project.tracks.clear();
        project.tempo_points.clear();
        project.markers.clear();
        project.master_volume_automation = Default::default();
        project.master_param_automation.clear();
        if !result.title.trim().is_empty() {
            project.name = result.title.clone();
        }
    }

    let has_musical_content = project.tracks.iter().any(|t| {
        t.frozen.is_some()
            || !t.audio_clips.is_empty()
            || t.clips.iter().any(|c| !c.notes.is_empty())
    });
    // Batch 3: a detected variable tempo map replaces the single-BPM adoption
    // when the user opted in to following tempo drift.
    // One global beat-phase shift for notes, bends, audio, and tempo
    // points alike; computed here so tempo adoption uses the same value.
    let beat_phase = if result.beat_phase_secs.is_finite() {
        result
            .beat_phase_secs
            .clamp(0.0, result.duration_secs.max(0.0))
    } else {
        0.0
    };
    let phase_shift = if options.align_to_beat {
        beat_phase
    } else {
        0.0
    };
    // Following drift may only rewrite the tempo map when the target project
    // has no musical content/tempo of its own (or everything is replaced).
    let may_rewrite_tempo = options.replace_existing_tracks
        || (!has_musical_content && project.tempo_points.is_empty());
    let follow_drift = options.adopt_bpm
        && options.follow_tempo_drift
        && !result.tempo_points.is_empty()
        && may_rewrite_tempo;
    if follow_drift {
        let before = project.tempo_map();
        if let Some(bpm) = result.bpm {
            project.transport.bpm = clamp_bpm(bpm);
        }
        project.tempo_points = if options.align_to_beat {
            // Detection windows already start at the beat phase and emit bar
            // ticks, so tempo points are phase-aligned. Subtracting the phase
            // again here used to push every point off the bar grid.
            result.tempo_points.clone()
        } else {
            // Without beat alignment the project origin is audio t = 0, so
            // phase-aligned points must move right by the detected phase.
            let detected_bpm = result.bpm.unwrap_or(project.transport.bpm);
            let detected = daw_core::TempoMap::new(detected_bpm, &result.tempo_points);
            result
                .tempo_points
                .iter()
                .map(|point| daw_core::TempoPoint {
                    tick: detected
                        .seconds_to_tick(detected.tick_to_seconds(point.tick) + beat_phase),
                    bpm: point.bpm,
                })
                .collect()
        };
        // Existing fixed-tempo clips keep their played seconds under the
        // new map, exactly as the single-BPM adoption below does.
        project.retime_audio_for_tempo(&before);
    } else if options.adopt_bpm
        && !has_musical_content
        && project.tempo_points.is_empty()
        && let Some(bpm) = result.bpm
    {
        let before = project.tempo_map();
        project.transport.bpm = clamp_bpm(bpm);
        project.retime_audio_for_tempo(&before);
    }

    let reference_lufs = active_stems
        .iter()
        .map(|(stem, _)| stem.profile.integrated_lufs)
        .filter(|v| v.is_finite())
        .fold(f32::NEG_INFINITY, f32::max);
    let reference_lufs = if reference_lufs.is_finite() {
        reference_lufs
    } else {
        -16.0
    };

    let tempo = project.tempo_map();
    let bar_ticks = project.transport.time_signature.ticks_per_bar().max(1);

    let mut created = Vec::new();
    let mut max_end_bars: u32 = 4;

    for (stem, choice) in &active_stems {
        if project.tracks.len() >= daw_core::MAX_TRACKS {
            break;
        }
        let track_label = match &choice {
            InstrumentChoice::BuiltIn(role) => {
                if stem.name.is_empty() {
                    role.track_name().to_owned()
                } else {
                    stem.name.clone()
                }
            }
            InstrumentChoice::Clap(cfg) => {
                if !stem.name.is_empty() {
                    stem.name.clone()
                } else if !cfg.plugin_name.is_empty() {
                    cfg.plugin_name.clone()
                } else {
                    stem.kind.track_name().to_owned()
                }
            }
            InstrumentChoice::GmSoundFont { .. }
            | InstrumentChoice::SampledDrumKit
            | InstrumentChoice::AudioStem => {
                if stem.name.is_empty() {
                    stem.kind.track_name().to_owned()
                } else {
                    stem.name.clone()
                }
            }
            InstrumentChoice::Skip => continue,
        };
        let Some(track_id) = project.add_track(track_label) else {
            break;
        };
        // A sampled kit is only used when it actually covers the stem's
        // notes; otherwise the chosen pitches would silently vanish.
        let sampled_ok = stem.extracted_drum_kit.as_ref().is_some_and(|kit| {
            !kit.remapped_notes.is_empty() && kit.remapped_notes.len() * 2 >= stem.notes.len()
        });
        if let Some(track) = project.track_mut(track_id) {
            match choice {
                InstrumentChoice::BuiltIn(role) => {
                    configure_track_for_role(
                        track,
                        *role,
                        &stem.profile,
                        reference_lufs,
                        options.match_mix_levels,
                    );
                }
                InstrumentChoice::GmSoundFont { program, drum_mode } => {
                    if let Some(sf2) = options.soundfont_path.as_ref().filter(|p| p.is_file()) {
                        configure_track_for_gm(
                            track,
                            sf2,
                            *program,
                            *drum_mode,
                            stem.role,
                            &stem.profile,
                            reference_lufs,
                            options.match_mix_levels,
                        );
                    } else {
                        configure_track_for_role(
                            track,
                            stem.role,
                            &stem.profile,
                            reference_lufs,
                            options.match_mix_levels,
                        );
                    }
                }
                InstrumentChoice::SampledDrumKit => {
                    configure_track_for_role(
                        track,
                        stem.role,
                        &stem.profile,
                        reference_lufs,
                        options.match_mix_levels,
                    );
                    if sampled_ok && let Some(kit) = &stem.extracted_drum_kit {
                        track.clap_instrument = Some(kit.plugin_config.clone());
                    }
                }
                InstrumentChoice::Clap(cfg) => {
                    configure_track_for_role(
                        track,
                        stem.role,
                        &stem.profile,
                        reference_lufs,
                        options.match_mix_levels,
                    );
                    track.clap_instrument = Some(cfg.clone());
                    track.filter.enabled = false;
                }
                InstrumentChoice::AudioStem => {
                    if stem.audio_stem_path.is_some() {
                        // Original audio plays through the track itself; no
                        // instrument is configured. Keep only mix balance.
                        if options.match_mix_levels {
                            let rel_db = if stem.profile.integrated_lufs.is_finite()
                                && reference_lufs.is_finite()
                            {
                                (stem.profile.integrated_lufs - reference_lufs).clamp(-14.0, 4.0)
                            } else {
                                0.0
                            };
                            track.volume = (0.85 * 10.0_f32.powf(rel_db / 20.0)).clamp(0.25, 1.2);
                            let pan_scale = if stem.is_drum { 0.15 } else { 0.75 };
                            track.pan = (stem.profile.pan * pan_scale).clamp(-0.85, 0.85);
                            track.stereo_width = stem.profile.stereo_width.clamp(0.4, 1.5);
                        }
                    } else {
                        configure_track_for_role(
                            track,
                            stem.role,
                            &stem.profile,
                            reference_lufs,
                            options.match_mix_levels,
                        );
                    }
                }
                InstrumentChoice::Skip => {}
            }
        }

        // "Keep as Original Audio Stem": an audio clip instead of MIDI notes.
        if matches!(choice, InstrumentChoice::AudioStem)
            && let Some(audio_path) = &stem.audio_stem_path
        {
            let end_ticks = tempo
                .seconds_to_tick((result.duration_secs - phase_shift).max(0.0))
                .max(1);
            let bars = end_ticks.div_ceil(bar_ticks).max(1);
            max_end_bars = max_end_bars.max(u32::try_from(bars).unwrap_or(u32::MAX));
            let clip_len = bars.saturating_mul(bar_ticks).max(1);
            let base_name = if stem.name.is_empty() {
                stem.kind.label()
            } else {
                &stem.name
            };
            let clip_name = format!("{base_name} (Audio)");
            if let Some(clip_id) = project.add_audio_clip(
                track_id,
                clip_name,
                audio_path.to_string_lossy(),
                0,
                clip_len,
            ) && let Some(clip) = project.audio_clip_mut(track_id, clip_id)
            {
                clip.offset_secs = phase_shift;
                clip.source_window_secs = Some((result.duration_secs - phase_shift).max(0.1));
            }
            created.push(track_id);
            continue;
        }

        let chosen_notes: &[TranscribedNote] = match choice {
            InstrumentChoice::SampledDrumKit if sampled_ok => {
                &stem
                    .extracted_drum_kit
                    .as_ref()
                    .expect("coverage checked above")
                    .remapped_notes
            }
            _ => &stem.notes,
        };
        let eff_quantize = if options.quantize_per_instrument {
            match stem.kind {
                StemKind::Drums => 1.0,
                StemKind::Bass | StemKind::Piano | StemKind::Guitar => 0.5,
                StemKind::Vocals | StemKind::Other => 0.25,
            }
        } else {
            options.quantize_strength
        };
        let mut controls: Vec<_> = stem
            .control_events
            .iter()
            .map(|&(secs, kind, value)| {
                (
                    secs,
                    kind,
                    value,
                    tempo.seconds_to_tick((secs - phase_shift).max(0.)),
                )
            })
            .collect();
        controls.sort_by(|a, b| a.0.total_cmp(&b.0));
        let midi_notes = transcribe::align_with_curves(
            chosen_notes,
            &tempo,
            phase_shift,
            eff_quantize,
            options.quantize_per_instrument && stem.kind == StemKind::Guitar,
            &mut controls,
        );
        let last_bend_tick = controls.iter().map(|c| c.3).max().map_or(0, |t| t + 1);
        let last_tick = midi_notes
            .iter()
            .map(|&(_, _, start, dur)| start.saturating_add(dur))
            .max()
            .unwrap_or(0)
            .max(last_bend_tick);
        let bars = last_tick.div_ceil(bar_ticks).max(1);
        max_end_bars = max_end_bars.max(u32::try_from(bars).unwrap_or(u32::MAX));
        let clip_len = bars.saturating_mul(bar_ticks).max(1);
        let clip_name = if result.title.is_empty() {
            stem.name.clone()
        } else {
            format!("{} — {}", result.title, stem.name)
        };
        if let Some(clip_id) = project.add_clip(track_id, clip_name, 0, clip_len) {
            for (pitch, velocity, start_tick, duration_ticks) in midi_notes {
                let _ = project.add_note(
                    track_id,
                    clip_id,
                    pitch,
                    velocity,
                    start_tick,
                    duration_ticks,
                );
            }
            for (_, kind, value, tick) in controls {
                if tick < clip_len {
                    let _ = project.add_control_point(track_id, clip_id, kind, tick, value);
                }
            }
        }
        created.push(track_id);
    }

    // Batch 2: optional muted original-audio stems for A/B comparison.
    if options.include_muted_audio_stems {
        for (stem, choice) in &active_stems {
            if project.tracks.len() >= daw_core::MAX_TRACKS {
                break;
            }
            if matches!(choice, InstrumentChoice::AudioStem) {
                continue;
            }
            let Some(audio_path) = &stem.audio_stem_path else {
                continue;
            };
            let base_name = if stem.name.is_empty() {
                stem.kind.label()
            } else {
                &stem.name
            };
            let Some(track_id) = project.add_track(format!("{base_name} (Orig Audio)")) else {
                break;
            };
            if let Some(track) = project.track_mut(track_id) {
                track.muted = true;
            }
            let end_ticks = tempo
                .seconds_to_tick((result.duration_secs - phase_shift).max(0.0))
                .max(1);
            let bars = end_ticks.div_ceil(bar_ticks).max(1);
            max_end_bars = max_end_bars.max(u32::try_from(bars).unwrap_or(u32::MAX));
            let clip_len = bars.saturating_mul(bar_ticks).max(1);
            if let Some(clip_id) = project.add_audio_clip(
                track_id,
                format!("{base_name} (Orig Audio)"),
                audio_path.to_string_lossy(),
                0,
                clip_len,
            ) && let Some(clip) = project.audio_clip_mut(track_id, clip_id)
            {
                clip.offset_secs = phase_shift;
                clip.source_window_secs = Some((result.duration_secs - phase_shift).max(0.1));
            }
            created.push(track_id);
        }
    }

    if options.replace_existing_tracks && !created.is_empty() {
        project.transport.loop_region =
            LoopRegion::bars(0, max_end_bars, project.transport.time_signature, true);
        project.transport.playhead_tick = 0;
        if let Some(first) = project.tracks.first_mut() {
            first.armed = true;
        }
    }
    project.normalize_plugin_refs();
    created
}

/// Which staged media one stem needs for the chosen import.
fn stem_needs(choice: &InstrumentChoice, include_muted_audio_stems: bool) -> (bool, bool) {
    let audio = match choice {
        InstrumentChoice::AudioStem => true,
        InstrumentChoice::Skip => false,
        _ => include_muted_audio_stems,
    };
    let kit = matches!(choice, InstrumentChoice::SampledDrumKit);
    (audio, kit)
}

fn file_name_of(path: &Path, fallback: &str) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .map_or_else(|| fallback.to_owned(), str::to_owned)
}

/// Copies the staged media the chosen import actually uses into the
/// project-owned `media_dir` and returns a copy of `result` that references
/// only those copies.
///
/// Analysis stages derived audio (stem WAVs, sampled drum-kit one-shots) in
/// scratch space. Projects must never reference that space directly: OS
/// cache/temp cleanup would silently destroy the media, and it does not
/// travel with the project. Only stems kept as audio (or added as muted A/B
/// stems) and the kits of stems imported as a sampled Drum Rack are copied
/// (staged, synced, never overwriting an existing file); every other
/// staged path is dropped from the returned result. On any failure the
/// files copied so far are removed again and the error is returned, so the
/// import is either fully portable or not performed. Deleting the staging
/// space afterwards is the caller's job.
pub fn adopt_import_media(
    result: &ImportResult,
    choices: &[InstrumentChoice],
    include_muted_audio_stems: bool,
    media_dir: &Path,
) -> std::io::Result<ImportResult> {
    let mut adopted = result.clone();
    let mut copied: Vec<PathBuf> = Vec::new();
    let outcome = (|| -> std::io::Result<()> {
        for (idx, stem) in adopted.stems.iter_mut().enumerate() {
            let choice = choices
                .get(idx)
                .cloned()
                .unwrap_or(InstrumentChoice::BuiltIn(stem.role));
            let (needs_audio, needs_kit) = stem_needs(&choice, include_muted_audio_stems);
            stem.audio_stem_path = match stem.audio_stem_path.take() {
                Some(staged) if needs_audio => {
                    let name = file_name_of(&staged, "stem.wav");
                    let copy = daw_core::file_io::copy_file_unique(&staged, media_dir, &name)?;
                    copied.push(copy.clone());
                    Some(copy)
                }
                _ => None,
            };
            if !needs_kit {
                stem.extracted_drum_kit = None;
                continue;
            }
            let Some(kit) = stem.extracted_drum_kit.as_mut() else {
                continue;
            };
            let blob = &kit.plugin_config.state_blob;
            let id = kit.plugin_config.plugin_id.clone();
            let mut mapping: Vec<(String, String)> = Vec::new();
            for staged in daw_engine::sample_refs::sample_ref_paths(&id, blob) {
                if mapping.iter().any(|(from, _)| *from == staged) {
                    continue;
                }
                let staged_path = Path::new(&staged);
                // One folder per kit keeps "01-Kick.wav" names readable
                // and unique per import.
                let kit_folder = staged_path
                    .parent()
                    .and_then(|p| p.file_name())
                    .and_then(|n| n.to_str())
                    .unwrap_or("Sampled Kit");
                let dir = media_dir.join(kit_folder);
                let copy = daw_core::file_io::copy_file_unique(
                    staged_path,
                    &dir,
                    &file_name_of(staged_path, "pad.wav"),
                )?;
                copied.push(copy.clone());
                mapping.push((staged, copy.to_string_lossy().into_owned()));
            }
            if !mapping.is_empty()
                && let Some(remapped) =
                    daw_engine::sample_refs::remap_sample_ref_paths(&id, blob, |path| {
                        mapping
                            .iter()
                            .find(|(from, _)| from == path)
                            .map(|(_, to)| to.clone())
                    })
            {
                kit.plugin_config.state_blob = remapped.into();
            }
        }
        Ok(())
    })();
    match outcome {
        Ok(()) => Ok(adopted),
        Err(err) => {
            for path in copied {
                let _ = std::fs::remove_file(path);
            }
            Err(err)
        }
    }
}

/// Whether committing `choices` needs any staged media (so the caller can
/// skip creating a media folder for MIDI/GM-only imports).
#[must_use]
pub fn import_needs_media(
    result: &ImportResult,
    choices: &[InstrumentChoice],
    include_muted_audio_stems: bool,
) -> bool {
    result.stems.iter().enumerate().any(|(idx, stem)| {
        let choice = choices
            .get(idx)
            .cloned()
            .unwrap_or(InstrumentChoice::BuiltIn(stem.role));
        let (audio, kit) = stem_needs(&choice, include_muted_audio_stems);
        (audio && stem.audio_stem_path.is_some()) || (kit && stem.extracted_drum_kit.is_some())
    })
}

/// Tracks [`apply_import_result_with_options`] will create for `options`:
/// one per non-skipped stem, plus a muted A/B audio track per non-audio
/// stem that has staged audio when `include_muted_audio_stems` is on.
/// Callers compare it with the free track slots *before* applying, so an
/// import is never silently cut short by [`daw_core::MAX_TRACKS`].
#[must_use]
pub fn import_track_count(result: &ImportResult, options: &ImportOptions) -> usize {
    result
        .stems
        .iter()
        .enumerate()
        .map(|(idx, stem)| {
            let choice = options
                .track_choices
                .get(idx)
                .cloned()
                .unwrap_or(InstrumentChoice::BuiltIn(stem.role));
            match choice {
                InstrumentChoice::Skip => 0,
                InstrumentChoice::AudioStem => 1,
                _ => {
                    1 + usize::from(
                        options.include_muted_audio_stems && stem.audio_stem_path.is_some(),
                    )
                }
            }
        })
        .sum()
}

#[must_use]
pub fn model_cache_dir() -> PathBuf {
    if let Some(dirs) = directories::ProjectDirs::from("org", "overdaw", "OverDAW") {
        return dirs.cache_dir().join("audio-to-midi").join("models");
    }
    std::env::temp_dir()
        .join("overdaw-audio-to-midi-cache")
        .join("models")
}

#[cfg(test)]
mod tests {
    use super::*;
    use daw_core::Project;

    fn note(pitch: u8, start: f64, end: f64) -> TranscribedNote {
        TranscribedNote {
            pitch,
            velocity: 100,
            start_secs: start,
            end_secs: end,
            confidence: None,
            pitch_bend: None,
        }
    }

    fn result_with_all_stems(bpm: Option<f64>) -> ImportResult {
        ImportResult {
            source_audio: None,
            title: "Test".to_owned(),
            bpm,
            beat_phase_secs: 0.0,
            duration_secs: 2.0,
            stems: StemKind::ALL
                .iter()
                .map(|&kind| {
                    let role = InstrumentRole::classify(kind, &StemProfile::default());
                    StemTranscription {
                        kind,
                        name: kind.track_name().to_owned(),
                        role,
                        gm_program: role.gm_program(),
                        is_drum: role.is_drum(),
                        profile: StemProfile::default(),
                        notes: vec![note(60, 0.0, 1.0)],
                        control_events: Vec::new(),
                        audio_stem_path: None,
                        extracted_drum_kit: None,
                    }
                })
                .collect(),
            separator_label: "stub".to_owned(),
            transcriber_label: "stub".to_owned(),
            detected_key: None,
            tempo_points: Vec::new(),
            warnings: Vec::new(),
        }
    }

    fn empty_project() -> Project {
        let mut project = Project::default();
        for track in &mut project.tracks {
            track.clips.clear();
            track.audio_clips.clear();
            track.frozen = None;
        }
        project.tempo_points.clear();
        project.transport.bpm = 120.0;
        project
    }

    #[test]
    fn audio_buffer_truncates_channels_and_sanitizes_non_finite_samples() {
        let buffer = AudioBuffer::new(
            48_000,
            vec![
                vec![0.5, f32::NAN, 0.25, 0.1],
                vec![-0.5, f32::INFINITY, -0.25],
            ],
        );
        assert_eq!(buffer.frames(), 3, "trimmed to the shortest channel");
        assert_eq!(buffer.channel_count(), 2);
        assert_eq!(buffer.channels[0], [0.5, 0.0, 0.25]);
        assert_eq!(buffer.channels[1], [-0.5, 0.0, -0.25]);
        assert!((buffer.duration_secs() - 3.0 / 48_000.0).abs() < 1e-12);
    }

    #[test]
    fn apply_creates_one_clip_per_stem_with_default_instruments() {
        let mut project = empty_project();
        let created = apply_import_result(
            &mut project,
            &result_with_all_stems(Some(140.0)),
            true,
            true,
        );
        assert_eq!(created.len(), StemKind::ALL.len());
        assert_eq!(project.transport.bpm, 140.0, "adopted detected tempo");
        for (&kind, &track_id) in StemKind::ALL.iter().zip(&created) {
            let track = project.track(track_id).unwrap();
            assert_eq!(track.name, kind.track_name());
            assert_eq!(track.clips.len(), 1);
            assert_eq!(track.clips[0].start_tick, 0, "clip starts at bar 1");
            assert!(!track.clips[0].notes.is_empty());
            match kind {
                StemKind::Drums => assert_eq!(
                    track.clap_instrument.as_ref().map(|c| c.plugin_id.as_str()),
                    Some(daw_plugins::DRUMS_ID)
                ),
                StemKind::Bass => {
                    assert_eq!(track.patch.waveform, daw_core::Waveform::Saw)
                }
                StemKind::Guitar | StemKind::Piano => assert!(
                    track.clap_instrument.is_some(),
                    "{kind:?} uses a built-in CLAP instrument in Batch 1"
                ),
                StemKind::Other | StemKind::Vocals => {
                    assert_eq!(track.patch.waveform, daw_core::Waveform::Saw)
                }
            }
        }
        // 1 s at 140 BPM = 2240 ticks (quantize snaps to 16ths: 2160).
        let bass = project.track(created[1]).unwrap().clips[0]
            .notes
            .first()
            .copied()
            .unwrap();
        assert_eq!(bass.start_tick, 0);
        assert!(bass.duration_ticks >= 2_000, "{}", bass.duration_ticks);
    }

    #[test]
    fn apply_does_not_adopt_tempo_into_a_project_with_music() {
        let mut project = Project::demo_4bar();
        let before = project.transport.bpm;
        let created = apply_import_result(
            &mut project,
            &result_with_all_stems(Some(140.0)),
            false,
            true,
        );
        assert_eq!(created.len(), StemKind::ALL.len());
        assert_eq!(project.transport.bpm, before, "tempo left alone");
    }

    #[test]
    fn apply_creates_an_empty_clip_for_a_stem_with_no_notes() {
        let mut project = empty_project();
        let result = ImportResult {
            source_audio: None,
            title: "Empty".to_owned(),
            bpm: None,
            beat_phase_secs: 0.0,
            duration_secs: 0.0,
            stems: vec![StemTranscription {
                kind: StemKind::Vocals,
                name: StemKind::Vocals.track_name().to_owned(),
                role: InstrumentRole::LeadVocal,
                gm_program: InstrumentRole::LeadVocal.gm_program(),
                is_drum: false,
                profile: StemProfile::default(),
                notes: Vec::new(),
                control_events: Vec::new(),
                audio_stem_path: None,
                extracted_drum_kit: None,
            }],
            separator_label: "stub".to_owned(),
            transcriber_label: "stub".to_owned(),
            detected_key: None,
            tempo_points: Vec::new(),
            warnings: Vec::new(),
        };
        let created = apply_import_result(&mut project, &result, false, false);
        assert_eq!(created.len(), 1);
        let clip = &project.track(created[0]).unwrap().clips[0];
        assert!(clip.notes.is_empty());
        assert!(clip.length_ticks > 0);
    }

    #[test]
    fn audio_stem_choice_adds_audio_clip_and_muted_reference_tracks() {
        let mut result = result_with_all_stems(None);
        result.stems[5].audio_stem_path = Some(PathBuf::from("/tmp/vocals.wav"));
        let mut project = empty_project();
        let created = apply_import_result_with_options(
            &mut project,
            &result,
            &ImportOptions {
                include_muted_audio_stems: true,
                track_choices: vec![
                    InstrumentChoice::Skip,
                    InstrumentChoice::Skip,
                    InstrumentChoice::Skip,
                    InstrumentChoice::Skip,
                    InstrumentChoice::Skip,
                    InstrumentChoice::AudioStem,
                ],
                ..ImportOptions::default()
            },
        );
        assert_eq!(created.len(), 1, "audio choice needs no muted duplicate");
        let track = project.track(created[0]).unwrap();
        assert_eq!(track.clips.len(), 0);
        assert_eq!(track.audio_clips.len(), 1);
        assert_eq!(track.audio_clips[0].file_path, "/tmp/vocals.wav");
    }

    #[test]
    fn muted_audio_stems_are_added_for_midi_tracks() {
        let mut result = result_with_all_stems(None);
        result.stems[0].audio_stem_path = Some(PathBuf::from("/tmp/drums.wav"));
        let mut project = empty_project();
        let created = apply_import_result_with_options(
            &mut project,
            &result,
            &ImportOptions {
                include_muted_audio_stems: true,
                track_choices: StemKind::ALL
                    .iter()
                    .enumerate()
                    .map(|(idx, _)| {
                        if idx == 0 {
                            InstrumentChoice::BuiltIn(InstrumentRole::AcousticKit)
                        } else {
                            InstrumentChoice::Skip
                        }
                    })
                    .collect(),
                ..ImportOptions::default()
            },
        );
        assert_eq!(created.len(), 2, "MIDI track plus muted reference");
        let muted = project.track(created[1]).unwrap();
        assert!(muted.muted);
        assert_eq!(muted.audio_clips.len(), 1);
    }

    #[test]
    fn gm_soundfont_choice_configures_gm_player() {
        let mut result = result_with_all_stems(None);
        result.stems[3].gm_program = 0;
        result.stems[3].is_drum = false;
        let mut project = empty_project();
        // The GM choice requires an existing .sf2 file (stale paths fall
        // back to the built-in instead of rendering silent tracks).
        let sf2_dir = tempfile::tempdir().unwrap();
        let sf2_path = sf2_dir.path().join("MuseScore_General.sf2");
        std::fs::write(&sf2_path, b"RIFFfake").unwrap();
        let created = apply_import_result_with_options(
            &mut project,
            &result,
            &ImportOptions {
                soundfont_path: Some(sf2_path),
                track_choices: vec![
                    InstrumentChoice::Skip,
                    InstrumentChoice::Skip,
                    InstrumentChoice::Skip,
                    InstrumentChoice::GmSoundFont {
                        program: 0,
                        drum_mode: false,
                    },
                    InstrumentChoice::Skip,
                    InstrumentChoice::Skip,
                ],
                ..ImportOptions::default()
            },
        );
        assert_eq!(created.len(), 1);
        let track = project.track(created[0]).unwrap();
        assert_eq!(
            track.clap_instrument.as_ref().map(|c| c.plugin_id.as_str()),
            Some(daw_plugins::GM_PLAYER_ID)
        );
    }

    #[test]
    fn sampled_drum_kit_choice_uses_remapped_notes() {
        let mut result = result_with_all_stems(None);
        result.stems[0].extracted_drum_kit = Some(ExtractedDrumKit {
            plugin_config: daw_core::ClapPluginConfig {
                plugin_id: daw_plugins::DRUM_RACK_ID.to_owned(),
                plugin_name: "Sampled Kit (1 pads)".to_owned(),
                ..Default::default()
            },
            pitch_to_pad: [(36, daw_plugins::RACK_BASE_KEY)].into(),
            remapped_notes: vec![note(daw_plugins::RACK_BASE_KEY, 0.0, 0.2)],
            pad_count: 1,
        });
        let mut project = empty_project();
        let created = apply_import_result_with_options(
            &mut project,
            &result,
            &ImportOptions {
                track_choices: vec![
                    InstrumentChoice::SampledDrumKit,
                    InstrumentChoice::Skip,
                    InstrumentChoice::Skip,
                    InstrumentChoice::Skip,
                    InstrumentChoice::Skip,
                    InstrumentChoice::Skip,
                ],
                ..ImportOptions::default()
            },
        );
        assert_eq!(created.len(), 1);
        let track = project.track(created[0]).unwrap();
        assert_eq!(
            track.clap_instrument.as_ref().map(|c| c.plugin_id.as_str()),
            Some(daw_plugins::DRUM_RACK_ID)
        );
        assert_eq!(track.clips[0].notes[0].pitch, daw_plugins::RACK_BASE_KEY);
    }

    /// Stages fake stem WAVs and a one-pad sampled kit the way the worker
    /// does, in `staging`.
    fn staged_result(staging: &Path) -> ImportResult {
        let mut result = result_with_all_stems(None);
        std::fs::create_dir_all(staging.join("stems")).unwrap();
        for (idx, stem) in result.stems.iter_mut().enumerate() {
            let path = staging.join("stems").join(format!("song-{idx}.wav"));
            std::fs::write(&path, format!("stem {idx}")).unwrap();
            stem.audio_stem_path = Some(path);
        }
        let kit_dir = staging.join("kits").join("Song-1");
        std::fs::create_dir_all(&kit_dir).unwrap();
        let pad = kit_dir.join("01-Kick.wav");
        std::fs::write(&pad, b"kick").unwrap();
        let blob = daw_plugins::preset_state(daw_plugins::DRUM_RACK_ID, &[]).unwrap();
        let blob = daw_engine::sample_refs::set_pad_sample_ref(
            &blob,
            0,
            &daw_plugins::DrumPadMeta::default(),
            daw_engine::sample_refs::SampleRef::whole(pad.to_string_lossy()),
        );
        result.stems[0].extracted_drum_kit = Some(ExtractedDrumKit {
            plugin_config: daw_core::ClapPluginConfig {
                bundle_path: daw_engine::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
                plugin_id: daw_plugins::DRUM_RACK_ID.to_owned(),
                plugin_name: "Sampled Kit (1 pads)".to_owned(),
                state_blob: blob.into(),
                ..Default::default()
            },
            pitch_to_pad: [(36, daw_plugins::RACK_BASE_KEY)].into(),
            remapped_notes: vec![note(daw_plugins::RACK_BASE_KEY, 0.0, 0.2)],
            pad_count: 1,
        });
        result
    }

    #[test]
    fn import_media_is_adopted_into_the_project_and_survives_cache_loss() {
        let root = tempfile::tempdir().unwrap();
        let staging = root.path().join("staging");
        let media = root.path().join("Project Recordings");
        let result = staged_result(&staging);
        let choices = vec![
            InstrumentChoice::SampledDrumKit,
            InstrumentChoice::AudioStem,
            InstrumentChoice::GmSoundFont {
                program: 0,
                drum_mode: false,
            },
            InstrumentChoice::Skip,
            InstrumentChoice::Skip,
            InstrumentChoice::Skip,
        ];
        assert!(import_needs_media(&result, &choices, false));
        let adopted = adopt_import_media(&result, &choices, false, &media).unwrap();
        // Only the stem kept as audio is copied; MIDI/GM and skipped stems
        // reference nothing.
        let audio: Vec<_> = adopted
            .stems
            .iter()
            .map(|s| s.audio_stem_path.clone())
            .collect();
        assert!(audio[0].is_none() && audio[2..].iter().all(Option::is_none));
        let kept = audio[1].clone().unwrap();
        assert!(kept.starts_with(&media));
        // The kit's samples are project media too.
        let kit = adopted.stems[0].extracted_drum_kit.as_ref().unwrap();
        let pads = daw_engine::sample_refs::sample_ref_paths(
            daw_plugins::DRUM_RACK_ID,
            &kit.plugin_config.state_blob,
        );
        assert_eq!(pads.len(), 1);
        assert!(Path::new(&pads[0]).starts_with(&media), "{pads:?}");
        // Simulate the OS clearing the cache/staging space.
        std::fs::remove_dir_all(&staging).unwrap();
        assert_eq!(std::fs::read(&kept).unwrap(), b"stem 1");
        assert_eq!(std::fs::read(&pads[0]).unwrap(), b"kick");
        // The project built from the adopted result points only at media.
        let mut project = empty_project();
        let created = apply_import_result_with_options(
            &mut project,
            &adopted,
            &ImportOptions {
                track_choices: choices,
                ..ImportOptions::default()
            },
        );
        assert_eq!(created.len(), 3);
        for track in &project.tracks {
            for path in track.all_media_paths() {
                assert!(Path::new(path).starts_with(&media), "{path}");
            }
        }
    }

    #[test]
    fn midi_only_import_needs_no_media_and_failed_adoption_leaves_nothing() {
        let root = tempfile::tempdir().unwrap();
        let staging = root.path().join("staging");
        let media = root.path().join("media");
        let result = staged_result(&staging);
        let midi_only = vec![InstrumentChoice::BuiltIn(InstrumentRole::AcousticKit); 6];
        assert!(!import_needs_media(&result, &midi_only, false));
        let adopted = adopt_import_media(&result, &midi_only, false, &media).unwrap();
        assert!(adopted.stems.iter().all(|s| s.audio_stem_path.is_none()));
        assert!(!media.exists(), "no media folder for a MIDI-only import");
        // A/B stems requested: every non-skipped stem's audio is needed.
        assert!(import_needs_media(&result, &midi_only, true));
        // One staged stem vanished: the import fails as a whole and the
        // copies made before the failure are removed.
        std::fs::remove_file(staging.join("stems").join("song-3.wav")).unwrap();
        let err = adopt_import_media(&result, &midi_only, true, &media);
        assert!(err.is_err());
        let leftovers = std::fs::read_dir(&media)
            .map(|dir| dir.count())
            .unwrap_or(0);
        assert_eq!(leftovers, 0);
    }

    #[test]
    fn overlapping_bands_preserve_duets_and_distinct_releases() {
        let mut result = result_with_all_stems(None);
        let stems = &mut result.stems[1..4];
        for stem in stems.iter_mut() {
            stem.notes = vec![note(60, 0., 0.45)];
        }
        assert_eq!(musical::collapse_band_copies(&mut stems[..2]), 0);
        stems[2].notes[0].end_secs = 0.85;
        assert_eq!(musical::collapse_band_copies(stems), 0);
        stems[2].notes[0].end_secs = 0.45;
        assert_eq!(musical::collapse_band_copies(stems), 2);
        assert_eq!(stems.iter().map(|s| s.notes.len()).sum::<usize>(), 1);
    }

    #[test]
    fn ringing_piano_stops_at_restrike_and_ignores_silence() {
        let mut notes = [note(69, 0., 0.1), note(69, 0.5, 0.65)];
        let audio: Vec<_> = (0..22050)
            .map(|i| {
                if i < 11025 {
                    (i as f32 * std::f32::consts::TAU * 440. / 22050.).sin()
                } else {
                    0.
                }
            })
            .collect();
        transcribe::follow_piano_releases(&mut notes, &audio, &AtomicBool::new(false)).unwrap();
        assert!((0.4..=0.5).contains(&notes[0].end_secs));
        assert_eq!(notes[1].end_secs, 0.65);
    }

    #[test]
    fn guitar_quantize_preserves_strum_spacing_and_releases() {
        let tempo = daw_core::TempoMap::constant(120.);
        let notes = [
            note(40, 0.055, 0.555),
            note(47, 0.075, 0.575),
            note(52, 0.095, 0.595),
        ];
        let raw = transcribe::aligned_performance(&notes, &tempo, 0., 0., true);
        let snapped = transcribe::aligned_performance(&notes, &tempo, 0., 0.5, true);
        assert_ne!(raw[0].2, snapped[0].2);
        for (a, b) in raw.iter().zip(&snapped) {
            assert_eq!(a.2 - raw[0].2, b.2 - snapped[0].2);
            assert_eq!(a.3, b.3);
        }
    }

    #[test]
    fn per_instrument_quantize_is_an_explicit_option_not_a_magic_strength() {
        let mut result = result_with_all_stems(Some(120.0));
        for stem in &mut result.stems {
            // 0.06 s at 120 BPM = 115 ticks: off the 1/16 (240-tick) grid.
            stem.notes = vec![note(60, 0.06, 0.5)];
        }
        let starts = |options: ImportOptions| {
            let mut project = empty_project();
            let created = apply_import_result_with_options(
                &mut project,
                &result,
                &ImportOptions {
                    align_to_beat: false,
                    ..options
                },
            );
            created
                .iter()
                .map(|id| {
                    let track = project.track(*id).unwrap();
                    (track.name.clone(), track.clips[0].notes[0].start_tick)
                })
                .collect::<Vec<_>>()
        };
        // 0.5 is a plain uniform 50%: every stem moves the same.
        let uniform = starts(ImportOptions {
            quantize_strength: 0.5,
            ..ImportOptions::default()
        });
        assert!(uniform.windows(2).all(|w| w[0].1 == w[1].1), "{uniform:?}");
        // Per-instrument: drums land on the grid, vocals stay loosest.
        let per = starts(ImportOptions {
            quantize_per_instrument: true,
            ..ImportOptions::default()
        });
        let tick = |name: &str| per.iter().find(|(n, _)| n.contains(name)).unwrap().1;
        assert_eq!(tick("Drum"), 0, "{per:?}");
        assert!(tick("Vocal") > tick("Bass"), "{per:?}");
    }

    #[test]
    fn engine_import_entry_point_is_all_or_nothing_at_the_track_limit() {
        let result = result_with_all_stems(None);
        let mut project = empty_project();
        while project.add_track("Filler").is_some() {
            if project.tracks.len() + 3 >= daw_core::MAX_TRACKS {
                break;
            }
        }
        let before = project.clone();
        let created =
            apply_import_result_with_options(&mut project, &result, &ImportOptions::default());
        assert!(created.is_empty(), "6 stems do not fit in 3 free slots");
        assert_eq!(project, before, "nothing partially added");
    }

    #[test]
    fn follow_tempo_drift_adopts_tempo_points() {
        let mut result = result_with_all_stems(Some(120.0));
        result.tempo_points = vec![daw_core::TempoPoint {
            tick: 7_680,
            bpm: 100.0,
        }];
        let mut project = empty_project();
        let created = apply_import_result_with_options(
            &mut project,
            &result,
            &ImportOptions {
                follow_tempo_drift: true,
                ..ImportOptions::default()
            },
        );
        assert!(!created.is_empty());
        assert_eq!(project.tempo_points, result.tempo_points);
        assert_eq!(project.transport.bpm, 120.0);
    }

    #[test]
    fn aligned_tempo_points_are_not_phase_shifted_twice() {
        // Audit #14/#25: detection already anchors bars at the beat phase.
        let mut result = result_with_all_stems(Some(120.0));
        result.beat_phase_secs = 0.35;
        result.tempo_points = vec![daw_core::TempoPoint {
            tick: 7_680,
            bpm: 100.0,
        }];
        let mut project = empty_project();
        apply_import_result_with_options(
            &mut project,
            &result,
            &ImportOptions {
                follow_tempo_drift: true,
                ..ImportOptions::default()
            },
        );
        assert_eq!(project.tempo_points, result.tempo_points);
    }

    #[test]
    fn unaligned_tempo_points_move_right_by_the_beat_phase() {
        let mut result = result_with_all_stems(Some(120.0));
        result.beat_phase_secs = 0.35;
        result.tempo_points = vec![daw_core::TempoPoint {
            tick: 7_680,
            bpm: 100.0,
        }];
        let mut project = empty_project();
        apply_import_result_with_options(
            &mut project,
            &result,
            &ImportOptions {
                align_to_beat: false,
                follow_tempo_drift: true,
                ..ImportOptions::default()
            },
        );
        assert_eq!(project.tempo_points.len(), 1);
        assert!(
            project.tempo_points[0].tick > 7_680,
            "audio-origin import shifts the point right: {:?}",
            project.tempo_points
        );
    }

    #[test]
    fn follow_drift_does_not_clobber_a_projects_existing_tempo() {
        // Audit #25: drift adoption used to overwrite the tempo map of any
        // project, even one with musical content and its own tempo points.
        let mut result = result_with_all_stems(Some(100.0));
        result.tempo_points = vec![daw_core::TempoPoint {
            tick: 7_680,
            bpm: 90.0,
        }];
        let mut project = Project::demo_4bar();
        project.tempo_points = vec![daw_core::TempoPoint {
            tick: 3_840,
            bpm: 128.0,
        }];
        let bpm_before = project.transport.bpm;
        apply_import_result_with_options(
            &mut project,
            &result,
            &ImportOptions {
                follow_tempo_drift: true,
                ..ImportOptions::default()
            },
        );
        assert_eq!(project.transport.bpm, bpm_before);
        assert_eq!(
            project.tempo_points,
            vec![daw_core::TempoPoint {
                tick: 3_840,
                bpm: 128.0,
            }]
        );
    }

    #[test]
    fn stem_kind_labels_and_ordering_are_stable() {
        assert_eq!(
            StemKind::ALL.map(StemKind::label),
            [
                "Drums",
                "Bass",
                "Guitar",
                "Piano",
                "Other / Synth",
                "Vocals"
            ]
        );
        assert_eq!(StemKind::Other.track_name(), "Synth / Melody");
        assert!(!StemKind::Drums.is_melodic());
        assert!(StemKind::Vocals.is_melodic());
    }
}
