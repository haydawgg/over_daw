# OverDAW AI Studio context - daw-engine: stem separation and transcription

Generated: 2026-12-11 21:56
Repository: https://github.com/haydawgg/over_daw.git
Commit: 1fd465d (main)
Working tree: modified tracked files (packs contain the working tree)

Contents (10 files):
- `crates/daw-engine/src/audio_to_midi/mod.rs` (1475 lines, 53.1 KB)
- `crates/daw-engine/src/audio_to_midi/ingest.rs` (1204 lines, 45.0 KB)
- `crates/daw-engine/src/audio_to_midi/worker.rs` (846 lines, 30.5 KB)
- `crates/daw-engine/src/audio_to_midi/stems.rs` (1292 lines, 46.9 KB)
- `crates/daw-engine/src/audio_to_midi/transcribe.rs` (3071 lines, 111.7 KB)
- `crates/daw-engine/src/audio_to_midi/multi_instrument.rs` (735 lines, 28.1 KB)
- `crates/daw-engine/src/audio_to_midi/drum_kit.rs` (340 lines, 10.4 KB)
- `crates/daw-engine/src/audio_to_midi/musical.rs` (547 lines, 19.7 KB)
- `crates/daw-engine/src/audio_to_midi/profile.rs` (927 lines, 30.9 KB)
- `crates/daw-engine/src/audio_to_midi/soundfont.rs` (235 lines, 7.2 KB)

Every file is verbatim. It starts after a `### FILE` heading and a four-backtick fence, and ends at the matching fence.

---

### FILE `crates/daw-engine/src/audio_to_midi/mod.rs` (1475 lines, 53.1 KB)

````rust
pub mod drum_kit;
pub mod ingest;
pub mod multi_instrument;
pub mod musical;
pub mod profile;
pub mod soundfont;
pub mod stems;
pub mod transcribe;
pub mod worker;

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use daw_core::{ClapPluginConfig, LoopRegion, MidiControlKind, Project, clamp_bpm};

pub use drum_kit::{ExtractedDrumKit, extract_song_drum_kit};
pub use ingest::{AudioSource, DownloadedAudio};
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
        let midi_notes =
            notes_to_midi_notes_aligned(chosen_notes, &tempo, phase_shift, eff_quantize);
        let last_bend_tick = stem
            .control_events
            .iter()
            .map(|&(secs, _, _)| tempo.seconds_to_tick((secs - phase_shift).max(0.0)))
            .max()
            .map_or(0, |t| t + 1);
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
            for &(secs, kind, value) in &stem.control_events {
                let tick = tempo.seconds_to_tick((secs - phase_shift).max(0.0));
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
            for staged in crate::sample_refs::sample_ref_paths(&id, blob) {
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
                    crate::sample_refs::remap_sample_ref_paths(&id, blob, |path| {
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
            pitch_bend: None,
        }
    }

    fn result_with_all_stems(bpm: Option<f64>) -> ImportResult {
        ImportResult {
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
        let blob = crate::sample_refs::set_pad_sample_ref(
            &blob,
            0,
            &daw_plugins::DrumPadMeta::default(),
            crate::sample_refs::SampleRef::whole(pad.to_string_lossy()),
        );
        result.stems[0].extracted_drum_kit = Some(ExtractedDrumKit {
            plugin_config: daw_core::ClapPluginConfig {
                bundle_path: crate::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
                plugin_id: daw_plugins::DRUM_RACK_ID.to_owned(),
                plugin_name: "Sampled Kit (1 pads)".to_owned(),
                state_blob: blob.into(),
                ..Default::default()
            },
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
        let pads = crate::sample_refs::sample_ref_paths(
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
````

### FILE `crates/daw-engine/src/audio_to_midi/ingest.rs` (1204 lines, 45.0 KB)

````rust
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

/// Wall-clock bound for the metadata probe. yt-dlp's `--socket-timeout`
/// only bounds single socket operations; retries, redirects and extractor
/// work can still run far longer, and the probe must never stall an
/// import indefinitely.
const PROBE_TIMEOUT: Duration = Duration::from_secs(30);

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
fn run_probe(cmd: &mut Command, cancel: &AtomicBool, timeout: Duration) -> Result<Option<String>> {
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
            let _ = child.kill();
            let _ = child.wait();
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
                let _ = child.kill();
                let _ = child.wait();
                return Ok(None);
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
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
    buffer: &AudioBuffer,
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
        return AudioBuffer::new(buffer.sample_rate, buffer.channels.clone());
    }
    let ceiling_gain_db = (ceiling / peak).log10() * 20.0;
    // Without a loudness target this stage is ceiling-only: never boost.
    let mut gain_db = if target_lufs.is_some() {
        ceiling_gain_db
    } else {
        ceiling_gain_db.min(0.0)
    };
    if let Some(target) = target_lufs {
        let mut meter = crate::loudness::LoudnessMeter::new(buffer.sample_rate);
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
        return AudioBuffer::new(buffer.sample_rate, buffer.channels.clone());
    }
    AudioBuffer::new(
        buffer.sample_rate,
        buffer
            .channels
            .iter()
            .map(|ch| ch.iter().map(|&s| s * gain).collect())
            .collect(),
    )
}

/// Prepares audio for stem separation: 44.1 kHz stereo, loudness-staged to
/// ≈−14 LUFS (boost capped at +18 dB, peak ceiling −1 dBFS) so HTDemucs
/// sees mastered-mix levels even from quiet uploads.
pub fn prepare_for_separation(buffer: &AudioBuffer) -> Result<AudioBuffer> {
    let resampled = resample(buffer, SEPARATION_SAMPLE_RATE, 2)?;
    Ok(gain_stage(&resampled, Some(-14.0), 18.0, 0.89))
}

/// [`prepare_for_separation`] with cooperative cancellation.
pub fn prepare_for_separation_with_cancel(
    buffer: &AudioBuffer,
    cancel: &AtomicBool,
) -> Result<AudioBuffer> {
    let resampled = resample_with_cancel(buffer, SEPARATION_SAMPLE_RATE, 2, Some(cancel))?;
    Ok(gain_stage(&resampled, Some(-14.0), 18.0, 0.89))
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
    Ok(gain_stage(&resampled, None, 0.0, 0.89))
}

/// Prepares a stem for Basic Pitch / spectral transcription: 22.05 kHz mono.
pub fn prepare_for_transcription(buffer: &AudioBuffer) -> Result<AudioBuffer> {
    let resampled = resample(buffer, TRANSCRIPTION_SAMPLE_RATE, 1)?;
    Ok(gain_stage(&resampled, None, 0.0, 0.89))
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
````

### FILE `crates/daw-engine/src/audio_to_midi/worker.rs` (846 lines, 30.5 KB)

````rust
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, Sender, channel};

use super::ingest::{
    load_audio, prepare_for_separation_with_cancel, prepare_for_transcription_with_cancel,
};
use super::profile::{InstrumentRole, StemProfile};
use super::stems::{LocalOnnxSeparator, RemoteApiSeparator, SeparatorBackend};
use super::transcribe::{
    MelodicTranscriber, TranscriptionConfig, estimate_bpm, estimate_tempo_and_phase,
    local_melodic_transcriber_box, split_other_layers, transcribe_stem_detailed,
};
use super::{
    AudioBuffer, AudioSource, AudioToMidiError, ImportResult, Result, StemKind, StemTranscription,
    check_cancelled, msg,
};

pub const MAX_PIPELINE_DURATION_SECS: f64 = 15.0 * 60.0;

/// Which transcription backend the pipeline runs (Batch 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TranscriptionMode {
    /// 6-stem HTDemucs separation + per-stem Basic Pitch / spectral transcription.
    #[default]
    SixStemHybrid,
    /// MuScriptor transformer directly on the full mix (up to 35 GM instruments).
    MuScriptorMultiInstrument,
}

#[derive(Debug, Clone)]
pub struct PipelineConfig {
    pub source: AudioSource,
    pub enabled_stems: Vec<StemKind>,
    pub backend: SeparatorBackend,
    pub transcription: TranscriptionConfig,
    /// Where to stage separated stem WAVs (and the sampled drum kit) so the
    /// review step can offer original-audio stem tracks and a song-sampled
    /// Drum Rack. `None` writes no audio at all (MIDI/GM-only imports).
    /// This is scratch space owned by the caller (a temporary directory):
    /// staged files are never referenced by a project directly — the import
    /// copies only the selected ones into project media
    /// ([`super::adopt_import_media`]), and the caller deletes the rest.
    pub audio_staging_dir: Option<std::path::PathBuf>,
    pub mode: TranscriptionMode,
    /// Softly prune short/quiet out-of-key bleed notes (Batch 3 key cleanup).
    pub prune_out_of_key_bleed: bool,
}

impl PipelineConfig {
    #[must_use]
    pub fn stems(&self) -> Vec<StemKind> {
        if self.enabled_stems.is_empty() {
            StemKind::ALL.to_vec()
        } else {
            self.enabled_stems.clone()
        }
    }
}

#[derive(Debug, Clone)]
pub enum PipelineProgress {
    /// Non-fatal backend fallback notice (shown immediately, kept in the result).
    Warning(String),
    Downloading(f32),
    SeparatingStems(f32),
    TranscribingStem(StemKind, f32),
    Ready(Box<ImportResult>),
    Cancelled,
    Error(String),
}

pub fn spawn_pipeline(
    config: PipelineConfig,
) -> Result<(Receiver<PipelineProgress>, Arc<AtomicBool>)> {
    let (sender, receiver) = channel::<PipelineProgress>();
    let cancel = Arc::new(AtomicBool::new(false));
    let worker_cancel = Arc::clone(&cancel);
    std::thread::Builder::new()
        .name("overdaw-audio-to-midi".to_owned())
        .spawn(move || {
            let result = run_pipeline_default(&config, &worker_cancel, &sender);
            let _ = sender.send(match result {
                Ok(import) => PipelineProgress::Ready(Box::new(import)),
                Err(AudioToMidiError::Cancelled) => PipelineProgress::Cancelled,
                Err(err) => PipelineProgress::Error(err.to_string()),
            });
        })
        .map_err(|err| msg(format!("could not start the import worker: {err}")))?;
    Ok((receiver, cancel))
}

fn run_pipeline_default(
    config: &PipelineConfig,
    cancel: &AtomicBool,
    progress: &Sender<PipelineProgress>,
) -> Result<ImportResult> {
    let separator: Box<dyn super::StemSeparator> = match &config.backend {
        SeparatorBackend::Api { endpoint } => Box::new(RemoteApiSeparator::new(endpoint.clone())),
        SeparatorBackend::LocalOnnx => Box::new(LocalOnnxSeparator::new()),
    };
    let melodic = local_melodic_transcriber_box();
    run_pipeline(config, &*separator, &*melodic, cancel, progress)
}

fn slugify(text: &str) -> String {
    let slug: String = text
        .chars()
        .take(40)
        .map(|c| {
            if c.is_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    let slug = slug.trim_matches('_');
    if slug.is_empty() {
        "import".to_owned()
    } else {
        slug.to_owned()
    }
}

fn save_stem_audio(
    config: &PipelineConfig,
    kind: StemKind,
    audio: &AudioBuffer,
    slug: &str,
    stamp: u64,
) -> Option<std::path::PathBuf> {
    let dir = config.audio_staging_dir.as_ref()?.join("stems");
    if audio.frames() == 0 || audio.sample_rate == 0 {
        return None;
    }
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join(format!("{slug}-{stamp}-{}.wav", slugify(kind.label())));
    let left = &audio.channels[0];
    let right = audio.channels.get(1).unwrap_or(left);
    let mut interleaved = Vec::with_capacity(audio.frames() * 2);
    for (&l, &r) in left.iter().zip(right.iter()) {
        interleaved.push(l);
        interleaved.push(r);
    }
    crate::audio_input::write_recording_wav(&path, audio.sample_rate, &interleaved).ok()?;
    Some(path)
}

fn rhythm_mix(stems: &[super::Stem]) -> Option<AudioBuffer> {
    let rhythm: Vec<&AudioBuffer> = stems
        .iter()
        .filter(|s| matches!(s.kind, StemKind::Drums | StemKind::Bass))
        .map(|s| &s.audio)
        .collect();
    let first = rhythm.first().copied()?;
    let frames = rhythm.iter().map(|b| b.frames()).min().unwrap_or(0);
    if frames == 0 {
        return None;
    }
    // RMS-normalize each stem before summing (drums weighted higher), so a
    // loud sustained bass cannot mask kick transients in the flux.
    let mut mono = vec![0.0_f32; frames];
    for buf in rhythm {
        let m = buf.mono();
        let rms = (m[..frames.min(m.len())]
            .iter()
            .map(|&s| f64::from(s * s))
            .sum::<f64>()
            / frames.max(1) as f64)
            .sqrt();
        let weight = if buf.sample_rate > 0
            && stems
                .iter()
                .any(|s| s.kind == StemKind::Drums && std::ptr::eq(&s.audio, buf))
        {
            1.5
        } else {
            1.0
        };
        let scale = if rms > 1e-6 { weight / rms as f32 } else { 0.0 };
        for (dst, &src) in mono.iter_mut().zip(m.iter().take(frames)) {
            *dst += src * scale;
        }
    }
    Some(AudioBuffer::new(first.sample_rate, vec![mono]))
}

pub fn run_pipeline(
    config: &PipelineConfig,
    separator: &dyn super::StemSeparator,
    melodic: &dyn MelodicTranscriber,
    cancel: &AtomicBool,
    progress: &Sender<PipelineProgress>,
) -> Result<ImportResult> {
    let send = |event: PipelineProgress| {
        let _ = progress.send(event);
    };
    check_cancelled(cancel)?;
    if config.mode == TranscriptionMode::SixStemHybrid
        && let SeparatorBackend::Api { endpoint } = &config.backend
    {
        if endpoint.trim().is_empty() {
            return Err(msg("remote API selected but no endpoint configured: \
                 enter the stem-separation service URL in the import panel"));
        }
        return Err(msg(format!(
            "remote stem API at {} is not implemented yet: use the Local backend",
            endpoint
        )));
    }
    let audio = load_audio(&config.source, cancel, &|frac| {
        send(PipelineProgress::Downloading(frac));
    })?;
    check_cancelled(cancel)?;
    let title = config.source.title();
    let duration_secs = audio.duration_secs();
    if duration_secs > MAX_PIPELINE_DURATION_SECS {
        return Err(msg(format!(
            "audio is {:.1} minutes long; the in-memory pipeline supports at most \
             {:.0} minutes (split the file and import the parts)",
            duration_secs / 60.0,
            MAX_PIPELINE_DURATION_SECS / 60.0
        )));
    }
    let mix = prepare_for_separation_with_cancel(&audio, cancel)?;
    drop(audio);

    // Batch 3: MuScriptor transcribes the full mix into GM instrument tracks
    // directly (no stem separation). The 6-stem hybrid below is the default.
    if config.mode == TranscriptionMode::MuScriptorMultiInstrument {
        let output = super::multi_instrument::transcribe_multi_instrument(&mix, cancel, &|frac| {
            send(PipelineProgress::SeparatingStems(frac))
        })?;
        let mut warnings = Vec::new();
        if let Some(warning) =
            super::multi_instrument::token_budget_warning(&output.truncated_chunks)
        {
            send(PipelineProgress::Warning(warning.clone()));
            warnings.push(warning);
        }
        let mut transcriptions = output.tracks;
        if transcriptions.is_empty() {
            return Err(msg(
                "MuScriptor transcription produced no instrument tracks",
            ));
        }
        let (bpm, beat_phase_secs) = match estimate_tempo_and_phase(&mix) {
            Some((bpm, phase)) => (Some(bpm), phase),
            None => {
                let mut onsets: Vec<f64> = transcriptions
                    .iter()
                    .flat_map(|s| s.notes.iter().map(|n| n.start_secs))
                    .collect();
                onsets.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                (estimate_bpm(&onsets), 0.0)
            }
        };
        let detected_key = super::detect_key(&transcriptions);
        for stem in &mut transcriptions {
            if stem.kind.is_melodic() && !stem.is_drum {
                super::cleanup_melodic_notes(
                    stem.kind,
                    &mut stem.notes,
                    detected_key,
                    config.prune_out_of_key_bleed,
                );
            }
        }
        let tempo_points = bpm.map_or_else(Vec::new, |b| {
            super::extract_tempo_points(&mix, b, beat_phase_secs, 4)
        });
        return Ok(ImportResult {
            title,
            bpm,
            beat_phase_secs,
            duration_secs,
            stems: transcriptions,
            separator_label: "MuScriptor multi-instrument (full mix)".to_owned(),
            transcriber_label: "MuScriptor Small ONNX".to_owned(),
            detected_key,
            tempo_points,
            warnings,
        });
    }

    let enabled = config.stems();
    let stems = separator.separate(&mix, &enabled, cancel, &|frac| {
        send(PipelineProgress::SeparatingStems(frac));
    })?;
    check_cancelled(cancel)?;
    if stems.is_empty() {
        return Err(msg("stem separation produced no stems"));
    }
    let mut warnings: Vec<String> = Vec::new();
    let separator_label = separator.effective_label();
    if separator_label.contains("unavailable") {
        warnings.push(format!("Stem separation: {separator_label}"));
        send(PipelineProgress::Warning(format!(
            "Stem separation fell back: {separator_label}"
        )));
    }

    // Estimate BPM + beat phase from Drums+Bass audio (falling back to full mix).
    // Keep both buffers: they are the tempo-drift extraction source below.
    let rhythm_audio = rhythm_mix(&stems);
    let audio_tempo = rhythm_audio
        .as_ref()
        .and_then(estimate_tempo_and_phase)
        .or_else(|| estimate_tempo_and_phase(&mix));
    let slug = slugify(&title);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());

    let mut transcriptions = Vec::with_capacity(stems.len() + 1);
    let mut all_onsets: Vec<f64> = Vec::new();
    let mut drum_onsets: Vec<f64> = Vec::new();

    for stem in stems {
        check_cancelled(cancel)?;
        let prepared_owned;
        let prepared: &AudioBuffer = if stem.kind == StemKind::Drums {
            &stem.audio
        } else {
            prepared_owned = prepare_for_transcription_with_cancel(&stem.audio, cancel)?;
            &prepared_owned
        };
        let mut output = transcribe_stem_detailed(
            stem.kind,
            prepared,
            melodic,
            &config.transcription,
            cancel,
            &|frac| {
                send(PipelineProgress::TranscribingStem(stem.kind, frac));
            },
        )?;
        if let Some(warning) = &output.warning
            && !warnings.contains(warning)
        {
            warnings.push(warning.clone());
            send(PipelineProgress::Warning(warning.clone()));
        }
        // Pre-cleanup (overlap trim + guitar cap, no key pruning) so the
        // profile/split below are measured on cleaned notes, not ghosts.
        if stem.kind.is_melodic() {
            super::cleanup_melodic_notes(stem.kind, &mut output.notes, None, false);
        }
        for note in &output.notes {
            all_onsets.push(note.start_secs);
            if stem.kind == StemKind::Drums {
                drum_onsets.push(note.start_secs);
            }
        }
        let profile = StemProfile::analyze(&stem.audio, &output.notes);
        let role = InstrumentRole::classify(stem.kind, &profile);
        // Batch 2: persist the isolated stem audio (and, for drums, a sampled
        // kit) while the buffers are still alive, for the review step.
        let audio_stem_path = save_stem_audio(config, stem.kind, &stem.audio, &slug, stamp);
        let extracted_drum_kit = match &config.audio_staging_dir {
            Some(staging) if stem.kind == StemKind::Drums => super::extract_song_drum_kit(
                &staging.join("kits"),
                &title,
                &stem.audio,
                &output.notes,
                cancel,
            ),
            _ => None,
        };

        // If "Other" clearly mixes sustained chords with an upper melody, split into 2 tracks!
        if stem.kind == StemKind::Other
            && let Some((pad_notes, lead_notes)) = split_other_layers(&output.notes)
        {
            let mut pad_profile = StemProfile::analyze(&stem.audio, &pad_notes);
            let mut lead_profile = StemProfile::analyze(&stem.audio, &lead_notes);
            // Both layers were analyzed on the SAME unsplit audio: scale
            // loudness by each layer's note-energy share so the pair sums
            // to the stem level instead of double-counting it.
            let energy_share = |ns: &[super::TranscribedNote]| -> f64 {
                ns.iter()
                    .map(|n| n.duration_secs() * (f64::from(n.velocity) / 127.0).powi(2))
                    .sum()
            };
            let total_energy = energy_share(&pad_notes) + energy_share(&lead_notes);
            if total_energy > 0.0 {
                for (profile, layer_notes) in [
                    (&mut pad_profile, &pad_notes),
                    (&mut lead_profile, &lead_notes),
                ] {
                    let share = (energy_share(layer_notes) / total_energy).clamp(0.01, 1.0);
                    let adj = (10.0 * share.log10()) as f32;
                    profile.integrated_lufs += adj;
                    profile.rms_db += adj;
                }
            }
            let pad_role = InstrumentRole::classify(StemKind::Other, &pad_profile);
            let lead_role = match InstrumentRole::classify(StemKind::Other, &lead_profile) {
                InstrumentRole::StringsPad => {
                    if lead_profile.sustain_ratio < 0.32 {
                        InstrumentRole::SynthPluck
                    } else {
                        InstrumentRole::SynthLead
                    }
                }
                role => role,
            };
            transcriptions.push(StemTranscription {
                kind: StemKind::Other,
                name: pad_role.track_name().to_owned(),
                role: pad_role,
                gm_program: pad_role.gm_program(),
                is_drum: false,
                profile: pad_profile,
                notes: pad_notes,
                control_events: Vec::new(),
                // The saved WAV is the UNSPLIT stem audio: offering it as
                // either layer's "original audio" would render the other
                // layer twice. Offer it on neither split layer.
                audio_stem_path: None,
                extracted_drum_kit: None,
            });
            transcriptions.push(StemTranscription {
                kind: StemKind::Other,
                name: lead_role.track_name().to_owned(),
                role: lead_role,
                gm_program: lead_role.gm_program(),
                is_drum: false,
                profile: lead_profile,
                notes: lead_notes,
                control_events: output.control_events,
                audio_stem_path: None,
                extracted_drum_kit: None,
            });
            // The saved WAV is the unsplit stem: keep it as its own
            // review row so A/B comparison stays available and the file
            // is not orphaned. Choosing it plays the original stem;
            // the split layers above carry no audio path, so the other
            // layer can never be rendered twice through it.
            if audio_stem_path.is_some() {
                transcriptions.push(StemTranscription {
                    kind: StemKind::Other,
                    name: format!("{} (Original Audio)", role.track_name()),
                    role,
                    gm_program: role.gm_program(),
                    is_drum: false,
                    profile,
                    notes: Vec::new(),
                    control_events: Vec::new(),
                    audio_stem_path,
                    extracted_drum_kit: None,
                });
            }
            continue;
        }

        transcriptions.push(StemTranscription {
            kind: stem.kind,
            name: role.track_name().to_owned(),
            role,
            gm_program: role.gm_program(),
            is_drum: role.is_drum(),
            profile,
            notes: output.notes,
            control_events: output.control_events,
            audio_stem_path,
            extracted_drum_kit,
        });
    }

    check_cancelled(cancel)?;
    let (bpm, beat_phase_secs) = match audio_tempo {
        Some((bpm, phase)) => (Some(bpm), phase),
        None => (
            estimate_bpm(&drum_onsets).or_else(|| estimate_bpm(&all_onsets)),
            0.0,
        ),
    };

    // Batch 3: key detection + bleed cleanup + variable tempo map.
    let detected_key = super::detect_key(&transcriptions);
    for stem in &mut transcriptions {
        if stem.kind.is_melodic() && !stem.is_drum {
            super::cleanup_melodic_notes(
                stem.kind,
                &mut stem.notes,
                detected_key,
                config.prune_out_of_key_bleed,
            );
        }
    }
    let tempo_source = rhythm_audio.as_ref().unwrap_or(&mix);
    let tempo_points = bpm.map_or_else(Vec::new, |b| {
        super::extract_tempo_points(tempo_source, b, beat_phase_secs, 4)
    });

    Ok(ImportResult {
        title,
        bpm,
        beat_phase_secs,
        duration_secs,
        stems: transcriptions,
        separator_label,
        transcriber_label: melodic.effective_label(),
        detected_key,
        tempo_points,
        warnings,
    })
}

pub fn apply_result(
    project: &mut daw_core::Project,
    result: &ImportResult,
    quantize: bool,
    adopt_bpm: bool,
) -> Vec<u64> {
    super::apply_import_result(project, result, quantize, adopt_bpm)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio_to_midi::ingest::decode_local_file;
    use crate::audio_to_midi::stems::{Stem, StemSeparator};
    use crate::audio_to_midi::transcribe::SpectralMelodicTranscriber;
    use std::f32::consts::TAU;
    use std::path::PathBuf;

    /// Stub separator returning the mix as every requested stem.
    struct PassthroughSeparator;
    impl StemSeparator for PassthroughSeparator {
        fn label(&self) -> &'static str {
            "stub separator"
        }
        fn separate(
            &self,
            audio: &crate::audio_to_midi::AudioBuffer,
            enabled: &[StemKind],
            _cancel: &AtomicBool,
            progress: &dyn Fn(f32),
        ) -> Result<Vec<Stem>> {
            progress(1.0);
            Ok(enabled
                .iter()
                .map(|&kind| Stem {
                    kind,
                    audio: audio.clone(),
                })
                .collect())
        }
    }

    struct FailingSeparator;
    impl StemSeparator for FailingSeparator {
        fn label(&self) -> &'static str {
            "failing stub"
        }
        fn separate(
            &self,
            _audio: &crate::audio_to_midi::AudioBuffer,
            _enabled: &[StemKind],
            _cancel: &AtomicBool,
            _progress: &dyn Fn(f32),
        ) -> Result<Vec<Stem>> {
            Err(msg("synthetic separation failure"))
        }
    }

    fn write_tone_wav(path: &std::path::Path) {
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 44_100,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::new(std::fs::File::create(path).unwrap(), spec).unwrap();
        // Melody (440 Hz, then 523 Hz) + a kick thump at 0.25 s.
        for i in 0..44_100 {
            let t = i as f32 / 44_100.0;
            let mut sample = if t < 0.45 {
                0.5 * (TAU * 440.0 * t).sin()
            } else {
                0.5 * (TAU * 523.25 * t).sin()
            };
            let kick_t = t - 0.25;
            if kick_t >= 0.0 {
                sample += 0.8 * (TAU * 55.0 * t).sin() * (-kick_t * 25.0).exp();
            }
            let s16 = (sample.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16;
            writer.write_sample(s16).unwrap();
            writer.write_sample(s16).unwrap();
        }
        writer.finalize().unwrap();
    }

    fn config_for(path: PathBuf) -> PipelineConfig {
        PipelineConfig {
            source: AudioSource::File(path),
            enabled_stems: vec![StemKind::Drums, StemKind::Other],
            backend: SeparatorBackend::LocalOnnx,
            transcription: TranscriptionConfig {
                onset_threshold: 0.35,
                frame_threshold: 0.25,
                min_note_secs: 0.08,
            },
            audio_staging_dir: None,
            mode: TranscriptionMode::default(),
            prune_out_of_key_bleed: true,
        }
    }

    fn drain(rx: &Receiver<PipelineProgress>) -> Vec<PipelineProgress> {
        let mut events = Vec::new();
        while let Ok(event) = rx.try_recv() {
            events.push(event);
        }
        events
    }

    #[test]
    fn pipeline_runs_end_to_end_and_reports_ready() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("beat.wav");
        write_tone_wav(&path);
        let config = config_for(path);
        let cancel = AtomicBool::new(false);
        let (tx, rx) = channel();
        let result = run_pipeline(
            &config,
            &PassthroughSeparator,
            &SpectralMelodicTranscriber,
            &cancel,
            &tx,
        )
        .unwrap();
        // Batch 1 may also split "Other" into pad + lead layers.
        assert!(
            result.stems.len() == 2 || result.stems.len() == 3,
            "enabled stems transcribed: {:?}",
            result.stems.iter().map(|s| s.kind).collect::<Vec<_>>()
        );
        let melody = result
            .stems
            .iter()
            .find(|stem| {
                stem.kind == StemKind::Other && stem.notes.iter().any(|note| note.pitch == 69)
            })
            .unwrap_or_else(|| panic!("440 Hz transcribed: {:?}", result.stems));
        let _ = melody;
        let drums = result
            .stems
            .iter()
            .find(|stem| stem.kind == StemKind::Drums)
            .unwrap();
        assert!(
            drums.notes.iter().any(|note| note.pitch == 36),
            "kick detected through the drum detector: {:?}",
            drums.notes
        );
        assert_eq!(result.separator_label, "stub separator");
        // Progress streamed Downloading → Separating → Transcribing events.
        let events = drain(&rx);
        assert!(
            events
                .iter()
                .any(|e| matches!(e, PipelineProgress::Downloading(_)))
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, PipelineProgress::SeparatingStems(_)))
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, PipelineProgress::TranscribingStem(StemKind::Other, _)))
        );
        // And applying it builds tracks/clips at bar 1.
        let mut project = daw_core::Project::demo_4bar();
        let tracks = crate::audio_to_midi::apply_import_result(&mut project, &result, true, false);
        assert_eq!(tracks.len(), result.stems.len());
        for track_id in &tracks {
            let track = project.track(*track_id).unwrap();
            assert_eq!(track.clips.len(), 1);
            assert_eq!(track.clips[0].start_tick, 0);
            assert!(!track.clips[0].notes.is_empty());
        }
        let drum_track = project.track(tracks[0]).unwrap();
        assert_eq!(
            drum_track
                .clap_instrument
                .as_ref()
                .map(|cfg| cfg.plugin_id.as_str()),
            Some("org.overdaw.drums")
        );
    }

    #[test]
    fn empty_stem_selection_defaults_to_all_six() {
        let config = PipelineConfig {
            source: AudioSource::File(std::path::PathBuf::from("unused.wav")),
            enabled_stems: Vec::new(),
            backend: SeparatorBackend::LocalOnnx,
            transcription: TranscriptionConfig::default(),
            audio_staging_dir: None,
            mode: TranscriptionMode::default(),
            prune_out_of_key_bleed: true,
        };
        assert_eq!(config.stems(), StemKind::ALL.to_vec());
    }

    #[test]
    fn remote_api_is_rejected_before_ingest() {
        // The API backend is a stub: it must fail fast, before decoding a
        // (here deliberately missing) source, not after a long download.
        let config = PipelineConfig {
            source: AudioSource::File(std::path::PathBuf::from("/definitely/missing/audio.wav")),
            enabled_stems: vec![StemKind::Other],
            backend: SeparatorBackend::Api {
                endpoint: "https://stems.example.test/v1".to_owned(),
            },
            transcription: TranscriptionConfig::default(),
            audio_staging_dir: None,
            mode: TranscriptionMode::default(),
            prune_out_of_key_bleed: true,
        };
        let cancel = AtomicBool::new(false);
        let (tx, _rx) = channel();
        let err = run_pipeline(
            &config,
            &PassthroughSeparator,
            &SpectralMelodicTranscriber,
            &cancel,
            &tx,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("remote stem API"), "{err}");
        assert!(err.contains("not implemented"), "{err}");
    }

    #[test]
    fn pipeline_propagates_cancellation_and_separator_errors() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("beat.wav");
        write_tone_wav(&path);
        let config = config_for(path.clone());

        // Pre-cancelled: fails before any decode work.
        let cancel = AtomicBool::new(true);
        let (tx, _rx) = channel();
        let err = run_pipeline(
            &config,
            &PassthroughSeparator,
            &SpectralMelodicTranscriber,
            &cancel,
            &tx,
        )
        .unwrap_err();
        assert!(matches!(
            err,
            crate::audio_to_midi::AudioToMidiError::Cancelled
        ));

        // Separator failure surfaces as that error, not a panic/empty result.
        let cancel = AtomicBool::new(false);
        let (tx, _rx) = channel();
        let err = run_pipeline(
            &config,
            &FailingSeparator,
            &SpectralMelodicTranscriber,
            &cancel,
            &tx,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("synthetic separation failure"), "{err}");

        // The decode path itself is exercised by load via the first test;
        // decode_local_file on the same file must agree on length.
        let decoded = decode_local_file(&path).unwrap();
        assert_eq!(decoded.frames(), 44_100);
    }

    // Without ONNX the local backend is the deterministic DSP fallback; with
    // ONNX this would download the 258 MB HTDemucs model in `cargo test`, so
    // the channel path is covered by `run_pipeline` here instead.
    #[cfg(not(feature = "onnx"))]
    #[test]
    fn spawned_worker_reports_ready_over_channel() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("beat.wav");
        write_tone_wav(&path);
        let config = PipelineConfig {
            enabled_stems: vec![StemKind::Other],
            ..config_for(path)
        };
        let (rx, _cancel) = spawn_pipeline(config).expect("spawn worker");
        let mut ready = None;
        for _ in 0..300 {
            if let Ok(event) = rx.recv_timeout(std::time::Duration::from_millis(200)) {
                match event {
                    PipelineProgress::Ready(result) => {
                        ready = Some(result);
                        break;
                    }
                    PipelineProgress::Error(message) => panic!("worker error: {message}"),
                    _ => {}
                }
            }
        }
        let result = ready.expect("worker reported Ready");
        assert_eq!(result.stems[0].kind, StemKind::Other);
        let _: &crate::audio_to_midi::transcribe::TranscribedNote = result.stems[0]
            .notes
            .first()
            .expect("at least one transcribed note");
    }

    #[cfg(not(feature = "onnx"))]
    #[test]
    fn spawned_worker_honors_cancellation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("beat.wav");
        write_tone_wav(&path);
        let config = config_for(path);
        let (rx, cancel) = spawn_pipeline(config).expect("spawn worker");
        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut saw_cancel = false;
        for _ in 0..300 {
            match rx.recv_timeout(std::time::Duration::from_millis(200)) {
                Ok(PipelineProgress::Cancelled) => {
                    saw_cancel = true;
                    break;
                }
                Ok(PipelineProgress::Error(message)) => {
                    panic!("cancellation reported as an error: {message}");
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        assert!(saw_cancel, "cancelled worker must report Cancelled");
    }
}
````

### FILE `crates/daw-engine/src/audio_to_midi/stems.rs` (1292 lines, 46.9 KB)

````rust
//! Stem separation: a [`StemSeparator`] trait with three implementations.
//!
//! - [`LocalOnnxSeparator`] — HTDemucs ONNX via `ort` (feature `onnx`), with
//!   chunked overlap-add inference so long tracks never need the whole
//!   waveform in one model call. Model weights auto-download into the OS
//!   cache dir (see [`ensure_model_cached`]) on first use. When the `onnx`
//!   feature is off, the model cannot be fetched, or inference fails, it
//!   falls back to the built-in DSP separator so the feature always works.
//! - [`HeuristicSeparator`] — a pure-Rust filter-bank split (sustained low
//!   band → Bass, mid band → Vocals, transient residual → Drums, remainder
//!   → Other). Crude next to HTDemucs, but real and dependency-free.
//! - [`RemoteApiSeparator`] — a stub behind [`SeparatorBackend::Api`] so an
//!   external HTTP stem service can be swapped in without touching DAW code.
//!
//! Model download URLs can be overridden with the `OVERDAW_HTDEMUCS_URL`
//! environment variable (useful for mirrors / redistribution).

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use sha2::Digest;

#[cfg(feature = "onnx")]
use super::ingest::SEPARATION_SAMPLE_RATE;
use super::{AudioBuffer, Result, StemKind, check_cancelled, model_cache_dir, msg};

/// Default HTDemucs ONNX export (StemSplitio's MIT-licensed single-file
/// 6-stem build on Hugging Face); override with `OVERDAW_HTDEMUCS_URL` if
/// it ever moves.
pub const HTDEMUCS_MODEL_URL: &str =
    "https://huggingface.co/StemSplitio/htdemucs-6s-onnx/resolve/main/htdemucs_6s.onnx";
/// File name the HTDemucs weights are cached under.
pub const HTDEMUCS_MODEL_FILE: &str = "htdemucs_6s.onnx";
/// SHA-256 of the pinned StemSplitio `htdemucs_6s.onnx`. Corrupt/partial
/// caches are replaced.
pub const HTDEMUCS_MODEL_SHA256: &str =
    "48f8e84945579f8ab340e083339e9221e03785dbe733a52c388200b6d3ca779a";
/// HTDemucs segment length in samples at 44.1 kHz (7.8 s).
pub const HTDEMUCS_SEGMENT_SAMPLES: usize = 343_980;

/// Which separation backend the pipeline should use.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SeparatorBackend {
    /// On-device: HTDemucs ONNX when compiled in, built-in DSP otherwise.
    #[default]
    LocalOnnx,
    /// A remote HTTP stem-separation service at `endpoint` (stubbed).
    Api {
        /// POST endpoint of the external service.
        endpoint: String,
    },
}

/// One separated stem: stereo (or mono-duplicated) PCM at the input rate.
#[derive(Debug, Clone)]
pub struct Stem {
    pub kind: StemKind,
    pub audio: AudioBuffer,
}

/// Separates a 44.1 kHz stereo mix into labeled stems.
///
/// Implementations must honor cooperative cancellation and report progress
/// in `0.0..=1.0` through the callback. They always run on a background
/// worker thread — never on the audio or UI thread.
pub trait StemSeparator: Send + Sync {
    /// Static label describing this separator.
    fn label(&self) -> &'static str;

    /// Label to report after a run (may reflect a fallback that occurred).
    fn effective_label(&self) -> String {
        self.label().to_owned()
    }

    /// Separates `audio` (44.1 kHz stereo) into the `enabled` stems.
    fn separate(
        &self,
        audio: &AudioBuffer,
        enabled: &[StemKind],
        cancel: &AtomicBool,
        progress: &dyn Fn(f32),
    ) -> Result<Vec<Stem>>;
}

/// The failure recorded by [`LocalOnnxSeparator`] when its ONNX attempt did
/// not produce stems, so the UI progress label can say why a fallback ran.
type FallbackNote = Arc<Mutex<Option<String>>>;

/// On-device separator: HTDemucs ONNX when available, DSP fallback always.
#[derive(Default)]
pub struct LocalOnnxSeparator {
    last_note: FallbackNote,
}

impl LocalOnnxSeparator {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl StemSeparator for LocalOnnxSeparator {
    fn label(&self) -> &'static str {
        #[cfg(feature = "onnx")]
        {
            "HTDemucs 6-Stem ONNX (local)"
        }
        #[cfg(not(feature = "onnx"))]
        {
            "Built-in DSP stem separation (build with --features onnx for HTDemucs)"
        }
    }

    fn effective_label(&self) -> String {
        let note = self
            .last_note
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        match note {
            Some(note) => format!("{} — {}", self.label(), note),
            None => self.label().to_owned(),
        }
    }

    fn separate(
        &self,
        audio: &AudioBuffer,
        enabled: &[StemKind],
        cancel: &AtomicBool,
        progress: &dyn Fn(f32),
    ) -> Result<Vec<Stem>> {
        #[cfg(feature = "onnx")]
        {
            match OnnxDemucsSeparator::new().separate(audio, enabled, cancel, progress) {
                Ok(stems) => {
                    // Clear a note from an earlier fallback run.
                    *self
                        .last_note
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
                    return Ok(stems);
                }
                Err(super::AudioToMidiError::Cancelled) => {
                    return Err(super::AudioToMidiError::Cancelled);
                }
                Err(err) => {
                    *self
                        .last_note
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(format!(
                        "ONNX unavailable ({err}); built-in DSP fallback used"
                    ));
                }
            }
        }
        #[cfg(not(feature = "onnx"))]
        {
            *self
                .last_note
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                Some("this build has no ONNX runtime; built-in DSP fallback used".to_owned());
        }
        HeuristicSeparator.separate(audio, enabled, cancel, progress)
    }
}

/// Stub of a remote stem-separation API. The endpoint/config plumbing is in
/// place; actual HTTP exchange awaits a concrete service contract, so runs
/// fail with an actionable message instead of silently producing nothing.
#[derive(Debug, Clone, Default)]
pub struct RemoteApiSeparator {
    /// POST endpoint of the external service.
    pub endpoint: String,
    /// Optional bearer token sent with requests.
    pub api_key: Option<String>,
}

impl RemoteApiSeparator {
    #[must_use]
    pub fn new(endpoint: impl Into<String>) -> Self {
        Self {
            endpoint: endpoint.into(),
            api_key: None,
        }
    }
}

impl StemSeparator for RemoteApiSeparator {
    fn label(&self) -> &'static str {
        "Remote API stem separation"
    }

    fn separate(
        &self,
        _audio: &AudioBuffer,
        _enabled: &[StemKind],
        _cancel: &AtomicBool,
        _progress: &dyn Fn(f32),
    ) -> Result<Vec<Stem>> {
        if self.endpoint.trim().is_empty() {
            return Err(msg("remote API selected but no endpoint configured: \
                 enter the stem-separation service URL in the import panel"));
        }
        Err(msg(format!(
            "remote stem API at {} is not implemented yet: \
             use the Local backend, or implement the POST contract in \
             RemoteApiSeparator::separate (daw-engine audio_to_midi::stems)",
            self.endpoint
        )))
    }
}

/// One-pole low-pass filter state.
struct OnePole {
    state: f32,
    coeff: f32,
}

impl OnePole {
    fn new(sample_rate: u32, cutoff_hz: f32) -> Self {
        let coeff = (-2.0 * std::f32::consts::PI * cutoff_hz / sample_rate.max(1) as f32).exp();
        Self { state: 0.0, coeff }
    }

    fn step(&mut self, input: f32) -> f32 {
        self.state = self.coeff * self.state + (1.0 - self.coeff) * input;
        self.state
    }
}

fn lowpass(samples: &[f32], sample_rate: u32, cutoff_hz: f32) -> Vec<f32> {
    let mut filter = OnePole::new(sample_rate, cutoff_hz);
    samples.iter().map(|&s| filter.step(s)).collect()
}

/// Pure-Rust stem separation by filter bank. Mono-oriented (channels are
/// processed independently with matched filters, so stereo stays stereo):
///
/// - `Bass` = twice-lowpassed 150 Hz (sustained sub content),
/// - `Drums` = transient residual: high-passed (above ~700 Hz) audio plus
///   the low band gated by an envelope-rise transient detector,
/// - `Vocals` = 300 Hz–3.4 kHz band,
/// - `Other` = whatever remains of the mix after subtracting the above.
pub struct HeuristicSeparator;

impl StemSeparator for HeuristicSeparator {
    fn label(&self) -> &'static str {
        "Built-in DSP stem separation"
    }

    fn separate(
        &self,
        audio: &AudioBuffer,
        enabled: &[StemKind],
        cancel: &AtomicBool,
        progress: &dyn Fn(f32),
    ) -> Result<Vec<Stem>> {
        if audio.sample_rate == 0 || audio.channels.is_empty() {
            return Err(msg("cannot separate audio with no channels"));
        }
        let mut stems = Vec::with_capacity(enabled.len());
        for (index, &kind) in enabled.iter().enumerate() {
            check_cancelled(cancel)?;
            let mut channels = Vec::with_capacity(audio.channels.len());
            for channel in &audio.channels {
                channels.push(heuristic_channel(kind, channel, audio.sample_rate, cancel)?);
            }
            stems.push(Stem {
                kind,
                audio: AudioBuffer::new(audio.sample_rate, channels),
            });
            progress((index + 1) as f32 / enabled.len().max(1) as f32);
        }
        Ok(stems)
    }
}

/// Per-sample gate `0.0..=1.0` that opens while the signal's smoothed
/// envelope is rising fastest. Envelope-based (not hop-energy-based) so a
/// sustained low sine — whose per-hop energy oscillates at its own period —
/// reads as steady and keeps the gate closed.
fn transient_gate(signal: &[f32], sample_rate: u32) -> Vec<f32> {
    let mut envelope = OnePole::new(sample_rate, 30.0);
    let env: Vec<f32> = signal.iter().map(|&s| envelope.step(s.abs())).collect();
    let delay = (sample_rate / 100).max(1) as usize; // 10 ms look-back
    let mut flux = vec![0.0_f32; signal.len()];
    let mut peak = 0.0_f32;
    for (index, slot) in flux.iter_mut().enumerate() {
        let before = if index >= delay {
            env[index - delay]
        } else {
            0.0
        };
        *slot = (env[index] - before).max(0.0);
        peak = peak.max(*slot);
    }
    if peak <= 1e-12 {
        return vec![0.0; signal.len()];
    }
    let mut smoother = OnePole::new(sample_rate, 60.0);
    flux.iter()
        .map(|&value| smoother.step((value / peak).sqrt().min(1.0)))
        .collect()
}

fn heuristic_channel(
    kind: StemKind,
    channel: &[f32],
    sample_rate: u32,
    cancel: &AtomicBool,
) -> Result<Vec<f32>> {
    let lp150 = lowpass(channel, sample_rate, 150.0);
    check_cancelled(cancel)?;
    let lp150_twice = lowpass(&lp150, sample_rate, 150.0);
    check_cancelled(cancel)?;
    let lp300 = lowpass(channel, sample_rate, 300.0);
    check_cancelled(cancel)?;
    let lp700 = lowpass(channel, sample_rate, 700.0);
    check_cancelled(cancel)?;
    let lp3400 = lowpass(channel, sample_rate, 3_400.0);
    check_cancelled(cancel)?;
    let lp5500 = lowpass(channel, sample_rate, 5_500.0);
    check_cancelled(cancel)?;

    let output: Vec<f32> = match kind {
        StemKind::Bass => lp150_twice,
        StemKind::Drums => {
            let gate = transient_gate(&lp150_twice, sample_rate);
            channel
                .iter()
                .zip(&lp700)
                .zip(&lp150_twice)
                .zip(&gate)
                .map(|(((sample, lp700), low), gate)| (sample - lp700) * 0.9 + low * gate * 1.5)
                .collect()
        }
        StemKind::Vocals => lp3400
            .iter()
            .zip(&lp300)
            .map(|(high, low)| high - low)
            .collect(),
        StemKind::Guitar => {
            let band: Vec<f32> = lp3400
                .iter()
                .zip(&lp150_twice)
                .map(|(hi, lo)| hi - lo)
                .collect();
            let gate = transient_gate(&band, sample_rate);
            band.iter()
                .zip(&gate)
                .map(|(s, g)| s * (0.45 + 0.55 * g))
                .collect()
        }
        StemKind::Piano => lp5500
            .iter()
            .zip(&lp150_twice)
            .map(|(hi, lo)| (hi - lo) * 0.85)
            .collect(),
        StemKind::Other => channel
            .iter()
            .zip(&lp150_twice)
            .zip(&lp3400)
            .zip(&lp300)
            .map(|(((sample, bass), mid_high), mid_low)| sample - bass - (mid_high - mid_low))
            .collect(),
    };
    Ok(output
        .into_iter()
        .map(|s| s.clamp(-1.5, 1.5) * 0.9)
        .collect())
}

/// Ensures the model at `url` exists in `dir` under `file_name`, downloading
/// it atomically (to a uniquely named `.part` sibling, verified, then
/// renamed) when needed. A partial/interrupted download never leaves a
/// corrupt cache entry, and concurrent downloads cannot delete each other's
/// in-progress file.
pub fn ensure_model_cached<F>(
    dir: &Path,
    file_name: &str,
    _url: &str,
    expected_sha256: Option<&str>,
    cancel: &AtomicBool,
    progress: &dyn Fn(f32),
    fetch: F,
) -> Result<PathBuf>
where
    F: FnOnce(&Path, &AtomicBool, &dyn Fn(f32)) -> Result<()>,
{
    // file_name must be a single path component: never let a caller escape
    // the cache directory (public API).
    let name_path = Path::new(file_name);
    if name_path.is_absolute()
        || name_path.components().count() != 1
        || file_name.contains(['/', '\\'])
        || file_name == "."
        || file_name == ".."
    {
        return Err(msg(format!(
            "invalid model file name {file_name:?}: expected a plain file name"
        )));
    }
    let dest = dir.join(file_name);
    if model_is_valid(&dest, expected_sha256) {
        progress(1.0);
        return Ok(dest);
    }
    std::fs::create_dir_all(dir)?;
    // Unique partial name: two processes/threads downloading the same model
    // never share (or delete) each other's partial file.
    static PARTIAL_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = PARTIAL_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let partial = dir.join(format!("{file_name}.{}.{nonce}.part", std::process::id()));
    // Guard: any early return removes this download's partial file.
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _cleanup = Cleanup(partial.clone());

    fetch(&partial, cancel, progress)?;
    check_cancelled(cancel)?;
    let downloaded = std::fs::metadata(&partial).map_or(0, |meta| meta.len());
    if downloaded == 0 {
        return Err(msg(format!("downloaded model {file_name} is empty")));
    }

    if let Some(expected) = expected_sha256 {
        let actual = file_sha256(&partial)?;
        if actual != expected {
            return Err(msg(format!(
                "downloaded model {file_name} failed its SHA-256 check \
                 (expected {expected}, got {actual}); refusing to use it"
            )));
        }
    }
    // Another writer may have finished first: prefer a valid cache entry.
    if model_is_valid(&dest, expected_sha256) {
        return Ok(dest);
    }
    // Atomic on the same filesystem: readers never see a half-written model.
    // Windows refuses rename-over-existing; drop the (invalid) file first.
    if dest.exists() {
        let _ = std::fs::remove_file(&dest);
    }
    std::fs::rename(&partial, &dest)?;
    progress(1.0);
    Ok(dest)
}

/// Whether `path` is a usable cached model: present, non-empty, and (when a
/// digest is pinned) matching it. Case-insensitive with an optional
/// `sha256:` prefix, so published digests in either form work.
fn model_is_valid(path: &Path, expected_sha256: Option<&str>) -> bool {
    if !path.is_file() || std::fs::metadata(path).map_or(0, |meta| meta.len()) == 0 {
        return false;
    }
    let Some(expected) = expected_sha256 else {
        return true;
    };
    let expected = expected
        .trim()
        .strip_prefix("sha256:")
        .unwrap_or(expected.trim())
        .to_ascii_lowercase();
    file_sha256(path).is_ok_and(|actual| actual == expected)
}

/// Downloads `url` to `dest` with `ureq`, streaming so cancellation stays
/// responsive and progress can report bytes received.
fn download_to(url: &str, dest: &Path, cancel: &AtomicBool, progress: &dyn Fn(f32)) -> Result<()> {
    // Bounded connect/read timeouts: a stalled server must not hang the
    // worker (cancellation cannot interrupt a blocked socket read).
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(std::time::Duration::from_secs(15))
        .timeout_read(std::time::Duration::from_secs(30))
        .build();
    let response = agent
        .get(url)
        .call()
        .map_err(|err| msg(format!("could not download {url}: {err}")))?;
    let total: u64 = response
        .header("Content-Length")
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let mut reader = response.into_reader();
    let mut file = std::fs::File::create(dest)?;
    let mut buffer = [0_u8; 64 * 1024];
    let mut received: u64 = 0;
    loop {
        check_cancelled(cancel)?;
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        file.write_all(&buffer[..read])?;
        received += read as u64;
        if total > 0 {
            progress(0.95 * received as f32 / total as f32);
        }
    }
    file.sync_all()?;
    if total > 0 && received != total {
        return Err(msg(format!(
            "download incomplete: received {received} of {total} bytes"
        )));
    }
    Ok(())
}

/// Downloads (or reuses) a model by name from its official URL into the
/// pipeline cache dir. See [`ensure_model_cached`] for the atomicity rules.
pub fn ensure_model(
    file_name: &str,
    default_url: &str,
    env_override: Option<&str>,
    expected_sha256: Option<&str>,
    cancel: &AtomicBool,
    progress: &dyn Fn(f32),
) -> Result<PathBuf> {
    let url = env_override
        .and_then(|name| std::env::var(name).ok())
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| default_url.to_owned());
    let dir = model_cache_dir();
    ensure_model_cached(
        dir.as_path(),
        file_name,
        &url,
        expected_sha256,
        cancel,
        progress,
        |dest, cancel, progress| download_to(&url, dest, cancel, progress),
    )
}

/// SHA-256 hex digest of a file (used for model cache validation).
pub fn file_sha256(path: &Path) -> Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = sha2::Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex(&hasher.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

#[cfg(feature = "onnx")]
mod onnx_impl {
    use super::*;
    use std::sync::OnceLock;

    /// HTDemucs ONNX separator with chunked overlap-add inference.
    ///
    /// The StemSplitio export takes a `[1, 2, T]` waveform segment and
    /// returns either one `[1, 4, 2, T]` tensor (Demucs order: drums, bass,
    /// other, vocals) or one tensor per stem; both shapes are handled, as
    /// are per-stem output names. Anything else is an error, and the caller
    /// (`LocalOnnxSeparator`) falls back to the DSP separator.
    #[derive(Default)]
    pub struct OnnxDemucsSeparator;

    impl OnnxDemucsSeparator {
        pub fn new() -> Self {
            Self
        }

        fn load_session(
            &self,
            cancel: &AtomicBool,
            progress: &dyn Fn(f32),
        ) -> Result<ort::session::Session> {
            let path = ensure_model(
                HTDEMUCS_MODEL_FILE,
                HTDEMUCS_MODEL_URL,
                Some("OVERDAW_HTDEMUCS_URL"),
                Some(HTDEMUCS_MODEL_SHA256),
                cancel,
                &|frac| progress(frac * 0.3),
            )?;
            load_onnx_session(&path)
        }
    }

    /// The process-wide ONNX Runtime environment. ONNX Runtime permits only
    /// one environment per process, so sessions for HTDemucs and Basic Pitch
    /// must share it; creating a second one makes every later session fail.
    fn ort_environment() -> Result<&'static ort::environment::Environment> {
        static ENV: OnceLock<std::result::Result<ort::environment::Environment, String>> =
            OnceLock::new();
        ENV.get_or_init(|| {
            ort::init()
                .with_name("overdaw-audio-to-midi")
                .build()
                .map_err(|err| err.to_string())
        })
        .as_ref()
        .map_err(|err| msg(format!("ONNX Runtime init failed: {err}")))
    }

    /// Builds a session on the best available execution provider.
    ///
    /// Provider probing happens ONCE per process (the winner — and failures
    /// before it — are cached), so a machine without the preferred EP does
    /// not pay a failed `commit_from_file` per model per stem.
    /// `OVERDAW_ONNX_PROVIDER=cpu|cuda|directml|coreml|rocm|migraphx`
    /// overrides the choice at runtime.
    #[allow(
        clippy::vec_init_then_push,
        reason = "provider trials are cfg-gated per platform/EP"
    )]
    pub fn load_onnx_session(path: &Path) -> Result<ort::session::Session> {
        use ort::ep::CPU;
        let env = ort_environment()?;
        let cpu = || CPU::default().with_arena_allocator(true).build();
        let build =
            |providers: Vec<ort::ep::ExecutionProviderDispatch>| -> Result<ort::session::Session> {
                let builder = ort::session::Session::builder(env)
                    .map_err(|err| msg(format!("ONNX session builder failed: {err}")))?;
                let mut builder = builder
                    .with_execution_providers(providers)
                    .map_err(|err| msg(format!("ONNX session options failed: {err}")))?;
                builder = builder
                    .with_intra_op_spinning(false)
                    .map_err(|err| msg(format!("ONNX session options failed: {err}")))?;
                builder.commit_from_file(path).map_err(|err| {
                    msg(format!(
                        "could not load ONNX model {}: {err}",
                        path.display()
                    ))
                })
            };

        // `mut` is only used when a GPU execution-provider feature pushes a
        // trial; the plain `onnx` build has none.
        #[allow(clippy::type_complexity, unused_mut)]
        let mut trials: Vec<(&str, Box<dyn Fn() -> ort::ep::ExecutionProviderDispatch>)> =
            Vec::new();
        #[cfg(feature = "cuda")]
        trials.push(("cuda", Box::new(|| ort::ep::CUDA::default().build())));
        #[cfg(all(feature = "directml", target_os = "windows"))]
        trials.push((
            "directml",
            Box::new(|| ort::ep::DirectML::default().build()),
        ));
        #[cfg(all(feature = "coreml", target_os = "macos"))]
        trials.push(("coreml", Box::new(|| ort::ep::CoreML::default().build())));
        #[cfg(all(feature = "rocm", target_os = "linux"))]
        trials.push(("rocm", Box::new(|| ort::ep::ROCm::default().build())));
        #[cfg(all(feature = "migraphx", target_os = "linux"))]
        trials.push((
            "migraphx",
            Box::new(|| ort::ep::MIGraphX::default().build()),
        ));

        let override_name = std::env::var("OVERDAW_ONNX_PROVIDER")
            .ok()
            .map(|v| v.trim().to_ascii_lowercase())
            .filter(|v| !v.is_empty());
        if override_name.as_deref() == Some("cpu") {
            return build(vec![cpu()]);
        }

        static PROVIDER_CACHE: OnceLock<std::sync::Mutex<Option<usize>>> = OnceLock::new();
        let cache = PROVIDER_CACHE.get_or_init(|| std::sync::Mutex::new(None));
        // An explicit override always scans from the first trial (the
        // cached winner may sit later in the list than the wanted EP).
        let start_idx = if override_name.is_some() {
            0
        } else {
            cache
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .unwrap_or(0)
                .min(trials.len().saturating_sub(1))
        };

        for (idx, (name, make)) in trials.iter().enumerate().skip(start_idx) {
            if let Some(want) = &override_name
                && want != name
            {
                continue;
            }
            match build(vec![make(), cpu()]) {
                Ok(session) => {
                    *cache.lock().unwrap_or_else(|poison| poison.into_inner()) = Some(idx);
                    return Ok(session);
                }
                Err(err) => {
                    eprintln!("overdaw: {name} EP unavailable ({err}); trying next provider");
                }
            }
        }
        build(vec![cpu()])
    }

    fn demucs_slot(kind: StemKind) -> usize {
        match kind {
            StemKind::Drums => 0,
            StemKind::Bass => 1,
            StemKind::Other => 2,
            StemKind::Vocals => 3,
            StemKind::Guitar => 4,
            StemKind::Piano => 5,
        }
    }

    impl StemSeparator for OnnxDemucsSeparator {
        fn label(&self) -> &'static str {
            "HTDemucs 6-Stem ONNX (local)"
        }

        fn separate(
            &self,
            audio: &AudioBuffer,
            enabled: &[StemKind],
            cancel: &AtomicBool,
            progress: &dyn Fn(f32),
        ) -> Result<Vec<Stem>> {
            if audio.sample_rate != SEPARATION_SAMPLE_RATE || audio.channels.len() != 2 {
                return Err(msg(format!(
                    "HTDemucs expects 44.1 kHz stereo, got {} Hz / {} channel(s)",
                    audio.sample_rate,
                    audio.channels.len()
                )));
            }
            let mut session = self.load_session(cancel, progress)?;
            let frames = audio.frames();
            let segment = HTDEMUCS_SEGMENT_SAMPLES;
            let fade = (segment / 4).max(1);
            let shift = segment.saturating_sub(fade).max(1);

            let slot_indices: Vec<usize> = enabled.iter().map(|&kind| demucs_slot(kind)).collect();
            let mut accum: Vec<(Vec<f32>, Vec<f32>)> = slot_indices
                .iter()
                .map(|_| (vec![0.0; frames], vec![0.0; frames]))
                .collect();
            let mut weights = vec![0.0_f32; frames];

            let mut start = 0_usize;
            let mut done_chunks = 0_usize;
            let total_chunks = frames.div_ceil(shift).max(1);
            let input_name = session
                .inputs()
                .first()
                .map_or_else(|| "mix".to_owned(), |input| input.name().to_owned());

            loop {
                check_cancelled(cancel)?;
                let end = (start + segment).min(frames);
                let take = end - start;
                if take == 0 {
                    break;
                }
                let mut input = vec![0.0_f32; segment * 2];
                for channel in 0..2 {
                    let source = &audio.channels[channel][start..end];
                    let target = &mut input[channel * segment..channel * segment + take];
                    for (slot, &sample) in target.iter_mut().zip(source) {
                        *slot = sample.clamp(-1.0, 1.0);
                    }
                }
                let tensor = ort::value::TensorRef::from_array_view((
                    vec![1_i64, 2, segment as i64],
                    input.as_slice(),
                ))
                .map_err(|err| msg(format!("HTDemucs input tensor failed: {err}")))?;

                let outputs = session
                    .run(ort::inputs![input_name.as_str() => tensor])
                    .map_err(|err| msg(format!("HTDemucs inference failed: {err}")))?;
                let stems = extract_demucs_outputs(&outputs, segment)?;

                let fade_in = start > 0;
                let fade_out = end < frames;
                for frame in 0..take {
                    let w_in = if fade_in && frame < fade {
                        (frame + 1) as f32 / (fade + 1) as f32
                    } else {
                        1.0
                    };
                    let w_out = if fade_out && frame >= segment.saturating_sub(fade) {
                        let rem = segment - frame;
                        rem as f32 / (fade + 1) as f32
                    } else {
                        1.0
                    };
                    let weight = w_in.min(w_out);
                    weights[start + frame] += weight;
                    for (enabled_index, &model_slot) in slot_indices.iter().enumerate() {
                        if let Some((left, right)) = stems.get(model_slot) {
                            let accumulator = &mut accum[enabled_index];
                            accumulator.0[start + frame] += left[frame] * weight;
                            accumulator.1[start + frame] += right[frame] * weight;
                        }
                    }
                }
                done_chunks += 1;
                progress(0.3 + 0.7 * done_chunks as f32 / total_chunks as f32);
                if end >= frames {
                    break;
                }
                start += shift;
            }

            let mut result = Vec::with_capacity(enabled.len());
            for (&kind, (mut left, mut right)) in enabled.iter().zip(accum) {
                for channel in [&mut left, &mut right] {
                    for (sample, &weight) in channel.iter_mut().zip(&weights) {
                        *sample = if weight > 1e-6 { *sample / weight } else { 0.0 };
                    }
                }
                result.push(Stem {
                    kind,
                    audio: AudioBuffer::new(audio.sample_rate, vec![left, right]),
                });
            }
            Ok(result)
        }
    }
    /// Normalizes whatever the HTDemucs export returns into per-stem
    /// `[left, right]` segment buffers in slot order (see `demucs_slot`).
    fn extract_demucs_outputs(
        outputs: &ort::session::SessionOutputs<'_>,
        segment: usize,
    ) -> Result<Vec<(Vec<f32>, Vec<f32>)>> {
        let expected = segment * 2;
        if outputs.len() == 1 {
            let (shape, data) = outputs[0]
                .try_extract_tensor::<f32>()
                .map_err(|err| msg(format!("HTDemucs output is not a float tensor: {err}")))?;
            let dims: Vec<usize> = shape
                .iter()
                .map(|&dim| usize::try_from(dim).unwrap_or(0))
                .collect();
            let stem_count = match dims.as_slice() {
                [1, count, 2, frames] | [count, 2, frames]
                    if (*count == 4 || *count == 6) && *frames == segment =>
                {
                    *count
                }
                _ => {
                    return Err(msg(format!(
                        "unexpected HTDemucs output shape {dims:?} ({} values, want [1, 6, 2, {segment}])",
                        data.len(),
                    )));
                }
            };
            if data.len() == stem_count * expected {
                let mut stems = Vec::with_capacity(stem_count);
                for stem in 0..stem_count {
                    let base = stem * expected;
                    stems.push((
                        data[base..base + segment].to_vec(),
                        data[base + segment..base + 2 * segment].to_vec(),
                    ));
                }
                return Ok(stems);
            }
            return Err(msg(format!(
                "unexpected HTDemucs output size {} (expected {})",
                data.len(),
                stem_count * expected,
            )));
        }
        if outputs.len() >= 4 {
            let total = if outputs.len() >= 6 { 6 } else { 4 };
            let mut by_kind: Vec<Option<(Vec<f32>, Vec<f32>)>> = vec![None; total];
            for (index, (output_name, output)) in outputs.iter().enumerate() {
                let name = output_name.to_ascii_lowercase();
                let (shape, data) = output
                    .try_extract_tensor::<f32>()
                    .map_err(|err| msg(format!("HTDemucs stem output is not float: {err}")))?;
                let dims: Vec<usize> = shape
                    .iter()
                    .map(|&dim| usize::try_from(dim).unwrap_or(0))
                    .collect();
                let layout_ok = matches!(
                    dims.as_slice(),
                    [2, frames] | [1, 2, frames] if *frames == segment
                );
                if !layout_ok || data.len() != expected {
                    return Err(msg(format!(
                        "HTDemucs stem output {name} has shape {dims:?} / {} values, want [2, {segment}]",
                        data.len()
                    )));
                }
                let pair = (data[..segment].to_vec(), data[segment..].to_vec());
                let slot = if name.contains("drum") {
                    0
                } else if name.contains("bass") {
                    1
                } else if name.contains("other") {
                    2
                } else if name.contains("vocal") {
                    3
                } else if name.contains("guitar") && total >= 6 {
                    4
                } else if name.contains("piano") && total >= 6 {
                    5
                } else {
                    index.min(total - 1)
                };
                by_kind[slot] = Some(pair);
            }
            let mut stems = Vec::with_capacity(total);
            for slot in by_kind {
                stems.push(slot.ok_or_else(|| msg("HTDemucs outputs did not cover all stems"))?);
            }
            return Ok(stems);
        }
        Err(msg(format!(
            "HTDemucs returned {} outputs (expected 1, 4, or 6)",
            outputs.len()
        )))
    }
}

#[cfg(feature = "onnx")]
pub use onnx_impl::OnnxDemucsSeparator;
#[cfg(feature = "onnx")]
pub use onnx_impl::load_onnx_session;

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    fn mix_with_kick_bass_and_tone() -> AudioBuffer {
        let rate = 44_100_u32;
        let frames = rate as usize; // 1 s
        let mut mono = vec![0.0_f32; frames];
        for (i, sample) in mono.iter_mut().enumerate() {
            let t = i as f32 / rate as f32;
            // Sustained 55 Hz bass.
            *sample += 0.5 * (TAU * 55.0 * t).sin();
            // 660 Hz tone in the second half.
            if t >= 0.5 {
                *sample += 0.3 * (TAU * 660.0 * t).sin();
            }
            // Kick-like thump at 0.1 s: fast-decaying 60 Hz burst.
            let kick_t = t - 0.1;
            if kick_t >= 0.0 {
                *sample += 0.9 * (TAU * 60.0 * t).sin() * (-kick_t * 30.0).exp();
            }
        }
        AudioBuffer::new(rate, vec![mono.clone(), mono])
    }

    fn energy(samples: &[f32]) -> f32 {
        samples.iter().map(|s| s * s).sum()
    }

    #[test]
    fn heuristic_separator_keeps_bass_in_bass_and_produces_all_stems() {
        let audio = mix_with_kick_bass_and_tone();
        let cancel = AtomicBool::new(false);
        let last_progress = std::cell::Cell::new(0.0_f32);
        let stems = HeuristicSeparator
            .separate(&audio, &StemKind::ALL, &cancel, &|p| last_progress.set(p))
            .unwrap();
        assert_eq!(stems.len(), StemKind::ALL.len());
        assert!((last_progress.get() - 1.0).abs() < 1e-6);
        for stem in &stems {
            assert_eq!(stem.audio.frames(), audio.frames());
            assert_eq!(stem.audio.sample_rate, 44_100);
        }
        let by_kind = |kind: StemKind| {
            stems
                .iter()
                .find(|stem| stem.kind == kind)
                .map(|stem| energy(&stem.audio.channels[0]))
                .unwrap_or(0.0)
        };
        // Sustained 55 Hz lives mostly in Bass; the 660 Hz tone (second
        // half) must show up in Other/Vocals, not Bass.
        assert!(
            by_kind(StemKind::Bass) > by_kind(StemKind::Vocals),
            "bass stem dominates vocals on a bass-heavy mix"
        );
        assert!(by_kind(StemKind::Other) > 0.0);
        assert!(by_kind(StemKind::Piano) > 0.0);
        assert!(by_kind(StemKind::Guitar) > 0.0);
        // Drums stem carries the kick attack: energy concentrated near 0.1 s.
        let drums = &stems
            .iter()
            .find(|s| s.kind == StemKind::Drums)
            .unwrap()
            .audio
            .channels[0];
        let attack_region = energy(&drums[3_000..8_000]);
        // After the kick decayed but before the 660 Hz tone starts (0.5 s):
        // the residual there is just sustained bass, which the drum stem
        // should mostly reject.
        let quiet_region = energy(&drums[15_000..20_000]);
        assert!(
            attack_region > quiet_region * 2.0,
            "drum transient energy should peak at the kick ({attack_region} vs {quiet_region})"
        );
    }

    /// Live-inference smoke test against the real HTDemucs model
    /// (258 MB, downloaded into the cache dir on first run). Ignored by
    /// default; run with `--ignored --features onnx`.
    #[cfg(feature = "onnx")]
    #[test]
    #[ignore = "requires the HTDemucs ONNX model (258 MB download on first use)"]
    fn htdemucs_onnx_smoke_separates_a_tone() {
        let audio = mix_with_kick_bass_and_tone();
        let cancel = AtomicBool::new(false);
        let separator = LocalOnnxSeparator::new();
        let stems = separator
            .separate(
                &audio,
                &[StemKind::Bass, StemKind::Drums],
                &cancel,
                &|frac| {
                    eprintln!("separation progress: {frac:.2}");
                },
            )
            .expect("htdemucs separation");
        eprintln!("separator label: {}", separator.effective_label());
        assert_eq!(stems.len(), 2);
        for stem in &stems {
            assert_eq!(stem.audio.frames(), audio.frames());
            assert!(
                stem.audio.channels[0].iter().any(|s| s.abs() > 1e-4),
                "{} stem is silent",
                stem.kind.label()
            );
        }
        assert!(
            separator
                .effective_label()
                .starts_with("HTDemucs 6-Stem ONNX")
                && !separator.effective_label().contains("unavailable"),
            "expected the ONNX path without fallback, got: {}",
            separator.effective_label()
        );
    }

    #[test]
    fn separator_honors_cancellation() {
        let audio = mix_with_kick_bass_and_tone();
        let cancel = AtomicBool::new(true);
        let err = HeuristicSeparator
            .separate(&audio, &StemKind::ALL, &cancel, &|_| {})
            .unwrap_err();
        assert!(matches!(err, super::super::AudioToMidiError::Cancelled));
    }

    #[test]
    fn remote_api_separator_is_an_honest_stub() {
        let audio = mix_with_kick_bass_and_tone();
        let cancel = AtomicBool::new(false);
        let missing = RemoteApiSeparator::default()
            .separate(&audio, &StemKind::ALL, &cancel, &|_| {})
            .unwrap_err()
            .to_string();
        assert!(missing.contains("no endpoint"), "{missing}");
        let stub = RemoteApiSeparator::new("https://stems.example.test/v1/separate")
            .separate(&audio, &StemKind::ALL, &cancel, &|_| {})
            .unwrap_err()
            .to_string();
        assert!(stub.contains("not implemented"), "{stub}");
    }

    #[test]
    fn model_cache_download_is_atomic_and_checksum_verified() {
        let dir = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        let payload = b"fake-model-bytes".to_vec();
        let mut hasher = sha2::Sha256::new();
        hasher.update(&payload);
        let digest = hex(&hasher.finalize());

        let dest = ensure_model_cached(
            dir.path(),
            "model.onnx",
            "https://example.test/model.onnx",
            Some(&digest),
            &cancel,
            &|_| {},
            |dest, _cancel, progress| {
                std::fs::write(dest, &payload)?;
                progress(0.5);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), payload);
        assert!(!has_partial(dir.path()), "no partial left behind");

        // Second call reuses the cache without fetching.
        let mut fetched = false;
        let again = ensure_model_cached(
            dir.path(),
            "model.onnx",
            "https://example.test/model.onnx",
            Some(&digest),
            &cancel,
            &|_| {},
            |_dest, _cancel, _progress| {
                fetched = true;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(again, dest);
        assert!(!fetched);
    }

    #[test]
    fn model_cache_rejects_checksum_mismatch_and_cancellation_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        // Wrong expected digest: nothing is left in the cache.
        let err = ensure_model_cached(
            dir.path(),
            "bad.onnx",
            "https://example.test/bad.onnx",
            Some("0000000000000000000000000000000000000000000000000000000000000000"),
            &cancel,
            &|_| {},
            |dest, _cancel, _progress| {
                std::fs::write(dest, b"not the right model")?;
                Ok(())
            },
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("SHA-256"), "{err}");
        assert!(!dir.path().join("bad.onnx").exists());
        assert!(!has_partial(dir.path()));

        // Cancellation mid-download removes the partial file.
        let cancelling = AtomicBool::new(true);
        let err = ensure_model_cached(
            dir.path(),
            "slow.onnx",
            "https://example.test/slow.onnx",
            None,
            &cancelling,
            &|_| {},
            |dest, _cancel, _progress| {
                std::fs::write(dest, b"partial")?;
                Err(super::super::AudioToMidiError::Cancelled)
            },
        )
        .unwrap_err();
        assert!(matches!(err, super::super::AudioToMidiError::Cancelled));
        assert!(!dir.path().join("slow.onnx").exists());
        assert!(!has_partial(dir.path()));
    }

    fn has_partial(dir: &Path) -> bool {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .filter_map(std::result::Result::ok)
            .any(|entry| entry.file_name().to_string_lossy().ends_with(".part"))
    }

    #[test]
    fn model_cache_rejects_path_escape_and_recovers_a_stale_entry() {
        let dir = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        for bad in ["../escape.onnx", "nested/model.onnx", "/abs/model.onnx"] {
            let err =
                ensure_model_cached(dir.path(), bad, "u", None, &cancel, &|_| {}, |_, _, _| {
                    Ok(())
                })
                .unwrap_err()
                .to_string();
            assert!(err.contains("invalid model file name"), "{bad}: {err}");
        }

        // A zero-byte cache entry is not treated as valid.
        let stale = dir.path().join("stale.onnx");
        std::fs::write(&stale, b"").unwrap();
        let dest = ensure_model_cached(
            dir.path(),
            "stale.onnx",
            "u",
            None,
            &cancel,
            &|_| {},
            |dest, _, _| {
                std::fs::write(dest, b"fresh bytes")?;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(std::fs::read(dest).unwrap(), b"fresh bytes");
    }

    #[test]
    fn concurrent_model_downloads_do_not_share_or_delete_partials() {
        let dir = std::sync::Arc::new(tempfile::tempdir().unwrap());
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let payload = b"concurrent-model".to_vec();
        let mut hasher = sha2::Sha256::new();
        hasher.update(&payload);
        let digest = hex(&hasher.finalize());
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let mut handles = Vec::new();
        for _ in 0..2 {
            let dir = std::sync::Arc::clone(&dir);
            let cancel = std::sync::Arc::clone(&cancel);
            let digest = digest.clone();
            let payload = payload.clone();
            let barrier = std::sync::Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                ensure_model_cached(
                    dir.path(),
                    "shared.onnx",
                    "u",
                    Some(&digest),
                    &cancel,
                    &|_| {},
                    |dest, _, _| {
                        barrier.wait();
                        // Stagger the writes so their lifetimes overlap.
                        std::thread::sleep(std::time::Duration::from_millis(20));
                        std::fs::write(dest, &payload)?;
                        Ok(())
                    },
                )
            }));
        }
        for handle in handles {
            let path = handle.join().unwrap().expect("both downloads succeed");
            assert_eq!(std::fs::read(path).unwrap(), payload);
        }
        assert!(!has_partial(dir.path()));
    }

    #[test]
    fn all_pinned_model_hashes_reject_tampered_payloads() {
        // Audit #8: these three downloads were unverified.
        let cases = [
            (
                crate::audio_to_midi::transcribe::OAF_DRUMS_MODEL_FILE,
                crate::audio_to_midi::transcribe::OAF_DRUMS_MODEL_SHA256,
            ),
            (
                crate::audio_to_midi::multi_instrument::MUSCRIPTOR_COND_FILE,
                crate::audio_to_midi::multi_instrument::MUSCRIPTOR_COND_SHA256,
            ),
            (
                crate::audio_to_midi::multi_instrument::MUSCRIPTOR_LM_FILE,
                crate::audio_to_midi::multi_instrument::MUSCRIPTOR_LM_SHA256,
            ),
        ];
        for (file, sha) in cases {
            let dir = tempfile::tempdir().unwrap();
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let result = ensure_model_cached(
                dir.path(),
                file,
                "u",
                Some(sha),
                &cancel,
                &|_| {},
                |dest, _, _| {
                    std::fs::write(dest, b"tampered payload")?;
                    Ok(())
                },
            );
            assert!(result.is_err(), "{file} accepted a tampered download");
            assert!(!dir.path().join(file).exists(), "{file} was published");
        }
    }
}
````

### FILE `crates/daw-engine/src/audio_to_midi/transcribe.rs` (3071 lines, 111.7 KB)

````rust
use std::sync::atomic::AtomicBool;

use daw_core::{MidiControlKind, PPQ, clamp_bpm, snap_tick};

use crate::fft::fft_magnitudes;

use super::{AudioBuffer, Result, StemKind, check_cancelled, msg};

#[cfg(feature = "onnx")]
use crate::audio_to_midi::stems::ensure_model;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TranscribedNote {
    pub pitch: u8,
    pub velocity: u8,
    pub start_secs: f64,
    pub end_secs: f64,
    pub pitch_bend: Option<i16>,
}

impl TranscribedNote {
    #[must_use]
    pub fn duration_secs(self) -> f64 {
        (self.end_secs - self.start_secs).max(0.0)
    }
}

#[derive(Debug, Clone, Default)]
pub struct MelodicOutput {
    pub notes: Vec<TranscribedNote>,
    pub control_events: Vec<(f64, MidiControlKind, i16)>,
    /// Non-fatal provenance note (e.g. neural backend fell back to DSP),
    /// surfaced in the import review as a warning.
    pub warning: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TranscriptionConfig {
    pub onset_threshold: f32,
    pub frame_threshold: f32,
    pub min_note_secs: f64,
}

impl Default for TranscriptionConfig {
    fn default() -> Self {
        Self {
            onset_threshold: 0.38,
            frame_threshold: 0.25,
            min_note_secs: 0.05,
        }
    }
}

impl TranscriptionConfig {
    #[must_use]
    pub fn sanitized(self) -> Self {
        let defaults = Self::default();
        let unit = |value: f32, fallback: f32| {
            if value.is_finite() {
                value.clamp(0.0, 1.0)
            } else {
                fallback
            }
        };
        Self {
            onset_threshold: unit(self.onset_threshold, defaults.onset_threshold),
            frame_threshold: unit(self.frame_threshold, defaults.frame_threshold),
            min_note_secs: if self.min_note_secs.is_finite() {
                self.min_note_secs.clamp(0.01, 1.0)
            } else {
                defaults.min_note_secs
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DecodeOptions {
    pub min_pitch: u8,
    pub max_pitch: u8,
    pub monophonic: bool,
    pub suppress_harmonics: bool,
    pub extract_pitch_bend: bool,
    pub min_rearticulate_secs: f64,
    /// Infer onsets from frame-activation jumps (Basic Pitch path only).
    pub infer_onsets: bool,
    /// Run the residual-energy recovery pass for notes with no onset peak.
    pub residual_pass: bool,
    /// Multipliers on the global TranscriptionConfig thresholds.
    pub onset_scale: f32,
    pub frame_scale: f32,
    pub end_scale: f32,
    /// Per-stem minimum note length override (seconds).
    pub min_note_secs: Option<f64>,
    /// The onset curve was derived from activation rises (no onset model):
    /// a rise only re-articulates a held note after a real decay, or a
    /// slow attack ramp is cut into many short notes.
    pub onsets_from_rise: bool,
}

impl Default for DecodeOptions {
    fn default() -> Self {
        Self {
            min_pitch: 21,
            max_pitch: 108,
            monophonic: false,
            suppress_harmonics: true,
            extract_pitch_bend: false,
            min_rearticulate_secs: 0.055,
            infer_onsets: false,
            residual_pass: false,
            onset_scale: 1.0,
            frame_scale: 1.0,
            end_scale: 1.0,
            min_note_secs: None,
            onsets_from_rise: false,
        }
    }
}

impl DecodeOptions {
    #[must_use]
    pub const fn for_stem(kind: StemKind) -> Self {
        match kind {
            StemKind::Bass => Self {
                min_pitch: 21,
                max_pitch: 57,
                monophonic: true,
                suppress_harmonics: true,
                extract_pitch_bend: true,
                min_rearticulate_secs: 0.04,
                infer_onsets: false,
                residual_pass: false,
                onset_scale: 0.65,
                frame_scale: 0.75,
                end_scale: 1.0,
                min_note_secs: Some(0.05),
                onsets_from_rise: false,
            },
            StemKind::Vocals => Self {
                min_pitch: 36,
                max_pitch: 96,
                monophonic: false,
                suppress_harmonics: true,
                extract_pitch_bend: true,
                min_rearticulate_secs: 0.04,
                infer_onsets: false,
                residual_pass: false,
                onset_scale: 0.7,
                frame_scale: 0.8,
                end_scale: 0.85,
                min_note_secs: Some(0.045),
                onsets_from_rise: false,
            },
            StemKind::Guitar => Self {
                min_pitch: 33,
                max_pitch: 96,
                monophonic: false,
                suppress_harmonics: true,
                extract_pitch_bend: true,
                min_rearticulate_secs: 0.045,
                infer_onsets: false,
                residual_pass: false,
                onset_scale: 0.8,
                frame_scale: 0.85,
                end_scale: 1.0,
                min_note_secs: Some(0.045),
                onsets_from_rise: false,
            },
            StemKind::Piano => Self {
                min_pitch: 21,
                max_pitch: 108,
                monophonic: false,
                suppress_harmonics: true,
                extract_pitch_bend: false,
                min_rearticulate_secs: 0.04,
                infer_onsets: false,
                residual_pass: false,
                onset_scale: 0.85,
                frame_scale: 0.9,
                end_scale: 1.0,
                min_note_secs: Some(0.04),
                onsets_from_rise: false,
            },
            StemKind::Other => Self {
                min_pitch: 21,
                max_pitch: 108,
                monophonic: false,
                suppress_harmonics: true,
                extract_pitch_bend: true,
                min_rearticulate_secs: 0.05,
                infer_onsets: false,
                residual_pass: false,
                onset_scale: 0.85,
                frame_scale: 0.9,
                end_scale: 1.0,
                min_note_secs: Some(0.05),
                onsets_from_rise: false,
            },
            StemKind::Drums => Self {
                min_pitch: 33,
                max_pitch: 103,
                monophonic: false,
                suppress_harmonics: true,
                extract_pitch_bend: false,
                min_rearticulate_secs: 0.055,
                infer_onsets: false,
                residual_pass: false,
                onset_scale: 1.0,
                frame_scale: 1.0,
                end_scale: 1.0,
                min_note_secs: None,
                onsets_from_rise: false,
            },
        }
    }
}

#[must_use]
pub fn seconds_to_tick(secs: f64, bpm: f64) -> u64 {
    if !secs.is_finite() || secs <= 0.0 {
        return 0;
    }
    (secs * clamp_bpm(bpm) * f64::from(PPQ) / 60.0).round() as u64
}

const QUANTIZE_STEP_TICKS: u64 = 240;

#[must_use]
pub fn notes_to_midi_notes(
    notes: &[TranscribedNote],
    bpm: f64,
    quantize: bool,
) -> Vec<(u8, u8, u64, u64)> {
    notes_to_midi_notes_with_tempo(notes, &daw_core::TempoMap::constant(bpm), quantize)
}

#[must_use]
pub fn notes_to_midi_notes_with_tempo(
    notes: &[TranscribedNote],
    tempo: &daw_core::TempoMap,
    quantize: bool,
) -> Vec<(u8, u8, u64, u64)> {
    notes_to_midi_notes_aligned(notes, tempo, 0.0, if quantize { 1.0 } else { 0.0 })
}

#[must_use]
pub fn notes_to_midi_notes_aligned(
    notes: &[TranscribedNote],
    tempo: &daw_core::TempoMap,
    beat_phase_secs: f64,
    quantize_strength: f32,
) -> Vec<(u8, u8, u64, u64)> {
    let shift = if beat_phase_secs.is_finite() && beat_phase_secs > 0.0 {
        beat_phase_secs
    } else {
        0.0
    };
    let strength = if quantize_strength.is_finite() {
        quantize_strength.clamp(0.0, 1.0)
    } else {
        0.0
    };
    // Filter degenerate notes instead of manufacturing phantom notes at 0.
    let valid: Vec<&TranscribedNote> = notes
        .iter()
        .filter(|n| {
            n.start_secs.is_finite()
                && n.end_secs.is_finite()
                && n.end_secs > n.start_secs
                && n.start_secs >= 0.0
        })
        .collect();
    // Shift by the full beat phase for every stem, and clamp pre-beat-1
    // pickups at tick 0. Audio stems, pitch bends, and the tempo map all
    // take the same `-shift`, so nothing may pad its own stem here or the
    // stems import out of sync with each other.
    let mut out: Vec<(u8, u8, u64, u64)> = Vec::with_capacity(valid.len());
    for note in valid {
        let raw_start = (note.start_secs - shift).max(0.0);
        let raw_end = (note.end_secs - shift).max(raw_start);
        let orig_start = tempo.seconds_to_tick(raw_start);
        let orig_end = tempo.seconds_to_tick(raw_end);
        let orig_dur = orig_end.saturating_sub(orig_start);

        let start = if strength > 0.0 {
            let snapped = snap_tick(orig_start, QUANTIZE_STEP_TICKS);
            let blended =
                orig_start as f64 + (snapped as f64 - orig_start as f64) * f64::from(strength);
            blended.round().max(0.0) as u64
        } else {
            orig_start
        };
        // Blend the END tick with the same strength (continuous at every
        // strength; no magic >=0.99 duration snap).
        let end_blended = if strength > 0.0 {
            let snapped_end = snap_tick(orig_end, QUANTIZE_STEP_TICKS);
            let blended =
                orig_end as f64 + (snapped_end as f64 - orig_end as f64) * f64::from(strength);
            (blended.round() as u64).max(start + 1)
        } else {
            orig_end
        };
        let mut dur = end_blended.saturating_sub(start).max(1);
        if orig_dur >= 60 {
            dur = dur.max(60);
        }
        out.push((note.pitch.min(127), note.velocity.clamp(1, 127), start, dur));
    }
    out.sort_by_key(|&(pitch, _, start, _)| (start, pitch));
    // Resolve same-pitch collisions created by snapping (and pre-existing
    // overlaps): merge duplicates at the same tick (keep louder), trim a
    // note's end to the next same-pitch start.
    // Track the last emitted index per pitch: in polyphonic material the
    // previous entry in `merged` is another chord tone, which would hide
    // an overlapping note of the same pitch from the trim pass.
    let mut merged: Vec<(u8, u8, u64, u64)> = Vec::with_capacity(out.len());
    let mut last_by_pitch: [Option<usize>; 128] = [None; 128];
    for note in out {
        let pitch_slot = note.0.min(127) as usize;
        if let Some(prev_index) = last_by_pitch[pitch_slot]
            && let Some(prev) = merged.get_mut(prev_index)
            && prev.0 == note.0
            && note.2 < prev.2 + prev.3
        {
            if note.2 == prev.2 {
                if note.1 > prev.1 {
                    *prev = note;
                }
                continue;
            }
            prev.3 = note.2 - prev.2;
        }
        last_by_pitch[pitch_slot] = Some(merged.len());
        merged.push(note);
    }
    merged
}

/// Estimates BPM using pairwise onset-interval histogram voting (much more robust than
/// adjacent deltas when 16th-note hats or syncopation are present).
#[must_use]
pub fn estimate_bpm(onsets_secs: &[f64]) -> Option<f64> {
    let mut onsets: Vec<f64> = onsets_secs
        .iter()
        .copied()
        .filter(|secs| secs.is_finite() && *secs >= 0.0)
        .collect();
    onsets.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    onsets.dedup_by(|later, earlier| (*later - *earlier).abs() < 0.03);
    if onsets.len() < 3 {
        return None;
    }

    // 1-BPM bins across 60..=180 BPM.
    let mut hist = [0.0_f64; 121];
    for i in 0..onsets.len() {
        for &later in onsets.iter().skip(i + 1).take(12) {
            let dt = later - onsets[i];
            if dt > 2.5 {
                break;
            }
            if dt < 0.22 {
                continue;
            }
            let mut bpm = 60.0 / dt;
            while bpm > 180.0 {
                bpm *= 0.5;
            }
            while bpm < 60.0 {
                bpm *= 2.0;
            }
            let bin = (bpm.round() as usize).clamp(60, 180) - 60;
            // Gentle perceptual prior centered near 118 BPM.
            let prior = (-0.5 * ((bpm / 118.0).log2() / 0.65).powi(2)).exp();
            hist[bin] += prior;
            if bin > 0 {
                hist[bin - 1] += prior * 0.45;
            }
            if bin + 1 < hist.len() {
                hist[bin + 1] += prior * 0.45;
            }
        }
    }

    let (best_bin, &best_score) = hist
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal))?;
    if best_score <= 0.0 {
        return None;
    }
    let best_bpm = (best_bin + 60) as f64;
    // Refine off the 1-BPM bin grid: median of interval BPMs folded into
    // the winning octave neighborhood.
    let mut folded: Vec<f64> = Vec::new();
    for i in 0..onsets.len() {
        for &later in onsets.iter().skip(i + 1).take(12) {
            let dt = later - onsets[i];
            if dt > 2.5 {
                break;
            }
            if dt < 0.22 {
                continue;
            }
            let mut bpm = 60.0 / dt;
            while bpm > best_bpm * 1.5 {
                bpm *= 0.5;
            }
            while bpm < best_bpm / 1.5 {
                bpm *= 2.0;
            }
            if (bpm - best_bpm).abs() <= best_bpm * 0.06 {
                folded.push(bpm);
            }
        }
    }
    if folded.len() >= 3 {
        folded.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let median = folded[folded.len() / 2];
        return Some(clamp_bpm((median * 100.0).round() / 100.0));
    }
    Some(clamp_bpm(best_bpm))
}

/// Estimates `(bpm, beat_phase_secs)` directly from a rhythmic audio buffer (e.g. Drums + Bass)
/// using onset-strength autocorrelation + beat-grid phase correlation.
/// Scoring uses mean-centered, normalized autocorrelation over an extended
/// 40..240 BPM range with parabolic sub-frame refinement of both lag and
/// phase, and a prominence gate so near-silent bleed cannot yield a
/// spurious tempo.
#[must_use]
pub fn estimate_tempo_and_phase(audio: &AudioBuffer) -> Option<(f64, f64)> {
    let sr = audio.sample_rate;
    let mono = audio.mono();
    if sr == 0 || mono.len() < sr as usize * 2 {
        return None;
    }
    let hop = ((f64::from(sr) / 100.0).round() as usize).max(1);
    let frame_secs = hop as f64 / f64::from(sr);
    let n_frames = mono.len() / hop;
    if n_frames < 200 {
        return None;
    }

    // Half-wave rectified log-energy onset envelope.
    let mut log_energy = Vec::with_capacity(n_frames);
    for frame in 0..n_frames {
        let slice = &mono[frame * hop..(frame + 1) * hop];
        let e = slice.iter().map(|s| s * s).sum::<f32>() / slice.len() as f32;
        log_energy.push((1.0 + 1_000.0 * e).ln());
    }
    let mut flux = vec![0.0_f64; n_frames];
    let mut mean_flux = 0.0_f64;
    for i in 1..n_frames {
        let diff = f64::from((log_energy[i] - log_energy[i - 1]).max(0.0));
        flux[i] = diff;
        mean_flux += diff;
    }
    mean_flux /= n_frames as f64;
    if mean_flux <= 1e-6 {
        return None;
    }
    // Mean-center for normalized correlation (negative values allowed).
    for v in &mut flux {
        *v -= mean_flux;
    }
    let mut prefix_sq = vec![0.0_f64; n_frames + 1];
    for (i, &v) in flux.iter().enumerate() {
        prefix_sq[i + 1] = prefix_sq[i] + v * v;
    }
    let norm_corr = |lag: usize| -> f64 {
        if lag == 0 || lag >= n_frames {
            return 0.0;
        }
        let num: f64 = (lag..n_frames).map(|i| flux[i] * flux[i - lag]).sum();
        let den_a = prefix_sq[n_frames] - prefix_sq[lag];
        let den_b = prefix_sq[n_frames - lag];
        let den = (den_a * den_b).sqrt();
        if den <= 1e-12 { 0.0 } else { num / den }
    };
    let score = |lag: usize| -> f64 {
        let mut sc = norm_corr(lag);
        if lag * 2 < n_frames {
            sc += 0.5 * norm_corr(lag * 2);
        }
        let bpm = 60.0 / (lag as f64 * frame_secs);
        let prior = (-0.5 * ((bpm / 118.0).log2() / 0.90).powi(2)).exp();
        sc * (0.85 + 0.15 * prior)
    };

    // Lags covering 40..240 BPM.
    let min_lag = ((60.0 / (240.0 * frame_secs)).ceil() as usize).max(1);
    let max_lag = ((60.0 / (40.0 * frame_secs)).floor() as usize).min(n_frames / 2);
    if min_lag >= max_lag {
        return None;
    }
    let mut best_lag = min_lag;
    let mut best_score = f64::NEG_INFINITY;
    for lag in min_lag..=max_lag {
        let sc = score(lag);
        if sc > best_score {
            best_score = sc;
            best_lag = lag;
        }
    }
    if !best_score.is_finite() || best_score <= 0.03 {
        return None;
    }

    // Parabolic sub-frame refinement of the lag on the scoring function.
    let refined_lag = if best_lag > min_lag && best_lag < max_lag {
        let (a, b, c) = (score(best_lag - 1), score(best_lag), score(best_lag + 1));
        let denom = a - 2.0 * b + c;
        let offset = if denom.abs() > 1e-9 {
            (0.5 * (a - c) / denom).clamp(-0.5, 0.5)
        } else {
            0.0
        };
        best_lag as f64 + offset
    } else {
        best_lag as f64
    };
    let bpm = clamp_bpm(60.0 / (refined_lag * frame_secs));
    let period_frames = 60.0 / (bpm * frame_secs);
    let period_secs = 60.0 / bpm;

    // Beat-grid phase: normalized mean peak flux at beat positions, with
    // parabolic sub-frame refinement (circular neighbors).
    let phase_steps = (period_frames.round() as usize).max(1);
    let phase_score = |phase: usize| -> f64 {
        let mut sum = 0.0_f64;
        let mut count = 0.0_f64;
        let mut t = phase as f64;
        while (t.round() as usize) < n_frames {
            let idx = t.round() as usize;
            let lo = idx.saturating_sub(1);
            let hi = (idx + 1).min(n_frames - 1);
            sum += flux[lo..=hi].iter().copied().fold(f64::MIN, f64::max);
            count += 1.0;
            t += period_frames;
        }
        if count > 0.0 {
            sum / count
        } else {
            f64::NEG_INFINITY
        }
    };
    let mut best_phase = 0_usize;
    let mut best_phase_score = f64::NEG_INFINITY;
    let mut phase_scores = Vec::with_capacity(phase_steps);
    for phase in 0..phase_steps {
        let sc = phase_score(phase);
        phase_scores.push(sc);
        if sc > best_phase_score {
            best_phase_score = sc;
            best_phase = phase;
        }
    }
    let phase_offset = if phase_steps >= 3 {
        let prev = phase_scores[(best_phase + phase_steps - 1) % phase_steps];
        let cur = phase_scores[best_phase];
        let next = phase_scores[(best_phase + 1) % phase_steps];
        let denom = prev - 2.0 * cur + next;
        if denom.abs() > 1e-9 {
            (0.5 * (prev - next) / denom).clamp(-0.5, 0.5)
        } else {
            0.0
        }
    } else {
        0.0
    };
    let beat_phase_secs = ((best_phase as f64 + phase_offset) * frame_secs).rem_euclid(period_secs);
    Some((bpm, beat_phase_secs))
}

#[must_use]
pub fn activations_to_notes(
    note_frames: &[f32],
    onset_frames: &[f32],
    n_frames: usize,
    pitches_per_frame: usize,
    frame_secs: f64,
    midi_offset: u8,
    config: &TranscriptionConfig,
) -> Vec<TranscribedNote> {
    activations_to_notes_with_options(
        note_frames,
        onset_frames,
        n_frames,
        pitches_per_frame,
        frame_secs,
        midi_offset,
        config,
        &DecodeOptions::default(),
    )
}

#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn activations_to_notes_with_options(
    note_frames: &[f32],
    onset_frames: &[f32],
    n_frames: usize,
    pitches_per_frame: usize,
    frame_secs: f64,
    midi_offset: u8,
    config: &TranscriptionConfig,
    opts: &DecodeOptions,
) -> Vec<TranscribedNote> {
    activations_to_notes_impl(
        note_frames,
        onset_frames,
        n_frames,
        pitches_per_frame,
        frame_secs,
        midi_offset,
        config,
        opts,
        None,
    )
}

/// Decoder core. `frame_times`, when supplied (Basic Pitch stitching),
/// gives the true sample-accurate time of each frame; otherwise frames are
/// uniform at `frame_secs` spacing (spectral path).
#[allow(clippy::too_many_arguments)]
fn activations_to_notes_impl(
    note_frames: &[f32],
    onset_frames_in: &[f32],
    n_frames: usize,
    pitches_per_frame: usize,
    frame_secs: f64,
    midi_offset: u8,
    config: &TranscriptionConfig,
    opts: &DecodeOptions,
    frame_times: Option<&[f64]>,
) -> Vec<TranscribedNote> {
    let config = config.sanitized();
    if n_frames == 0 || pitches_per_frame == 0 || frame_secs <= 0.0 {
        return Vec::new();
    }
    let onset_thr = config.onset_threshold * opts.onset_scale;
    let frame_thr = config.frame_threshold * opts.frame_scale;
    let end_thr = frame_thr * 0.8 * opts.end_scale;
    let min_note = opts
        .min_note_secs
        .map_or(config.min_note_secs, |v| v.clamp(0.01, 1.0));
    let at = |frames: &[f32], frame: usize, pitch: usize| -> f32 {
        frames
            .get(frame * pitches_per_frame + pitch)
            .copied()
            .unwrap_or(0.0)
    };
    let t_of = |frame: usize| -> f64 {
        match frame_times {
            Some(times) if frame < times.len() => times[frame],
            _ => frame as f64 * frame_secs,
        }
    };

    // Inferred onsets (upstream Basic Pitch trick): rescaled positive
    // frame-activation diffs, max-combined with the model's onset head, so
    // repeated/legato notes with weak onset heads still re-articulate.
    let eff_holder: Option<Vec<f32>> = if opts.infer_onsets && !onset_frames_in.is_empty() {
        let mut eff = onset_frames_in.to_vec();
        let max_onset = eff.iter().copied().fold(0.0_f32, f32::max);
        let mut diffs = vec![0.0_f32; n_frames * pitches_per_frame];
        let mut max_diff = 0.0_f32;
        for frame in 1..n_frames {
            for pitch in 0..pitches_per_frame {
                let d =
                    (at(note_frames, frame, pitch) - at(note_frames, frame - 1, pitch)).max(0.0);
                diffs[frame * pitches_per_frame + pitch] = d;
                max_diff = max_diff.max(d);
            }
        }
        if max_onset > 0.0 && max_diff > 0.0 {
            let scale = max_onset / max_diff;
            for (slot, diff) in eff.iter_mut().zip(&diffs) {
                *slot = (*slot).max(*diff * scale);
            }
        }
        Some(eff)
    } else {
        None
    };
    let onset_frames: &[f32] = eff_holder.as_deref().unwrap_or(onset_frames_in);

    let is_onset_peak = |frame: usize, pitch: usize| -> (bool, f32) {
        if onset_frames.is_empty() {
            let cur = at(note_frames, frame, pitch);
            let prev = if frame > 0 {
                at(note_frames, frame - 1, pitch)
            } else {
                0.0
            };
            return (cur >= onset_thr && cur > prev + 0.08, cur);
        }
        let cur = at(onset_frames, frame, pitch);
        if cur < onset_thr {
            return (false, cur);
        }
        let prev = if frame > 0 {
            at(onset_frames, frame - 1, pitch)
        } else {
            0.0
        };
        let next = if frame + 1 < n_frames {
            at(onset_frames, frame + 1, pitch)
        } else {
            0.0
        };
        // First frame of a plateau counts (broad onsets), not the last.
        (
            cur >= prev && cur >= next && (frame == 0 || cur > prev),
            cur,
        )
    };

    let min_reart_frames = ((opts.min_rearticulate_secs / frame_secs).round() as usize).max(2);
    // Energy tolerance: consecutive below-end-threshold frames before a
    // note actually ends (upstream: 11 frames ≈ 128 ms), backdated to the
    // first below-threshold frame.
    let tol_frames = ((0.128 / frame_secs).round() as usize).clamp(1, 16);

    #[derive(Clone, Copy)]
    struct Active {
        start: usize,
        sum: f64,
        count: usize,
        below: usize,
        first_below: usize,
        restart_at: Option<usize>,
        /// Highest activation since the note (re)started, and the lowest
        /// since that peak: without an onset head a "fresh onset" must
        /// follow a real decay, not just another frame of the attack ramp.
        peak: f32,
        trough: f32,
    }
    // Rise-only onsets (no onset head, e.g. the DSP transcriber) fire on
    // every frame of a slow attack; require a dip below this share of the
    // note's peak before a rise counts as a re-articulation.
    let needs_dip = onset_frames.is_empty() || opts.onsets_from_rise;
    const REARTICULATE_DIP: f32 = 0.7;

    let mut notes: Vec<TranscribedNote> = Vec::new();
    for pitch_index in 0..pitches_per_frame {
        let pitch = pitch_for(midi_offset, pitch_index);
        if pitch < opts.min_pitch || pitch > opts.max_pitch {
            continue;
        }
        let mut active: Option<Active> = None;
        for frame in 0..n_frames {
            let note_act = at(note_frames, frame, pitch_index);
            let (onset_peak, onset_act) = is_onset_peak(frame, pitch_index);
            let Some(mut a) = active else {
                let strong_onset = onset_peak && note_act >= frame_thr;
                let certain = note_act >= 0.92 && onset_act >= onset_thr * 0.55;
                if strong_onset || certain {
                    active = Some(Active {
                        start: frame,
                        sum: f64::from(note_act.max(0.0)),
                        count: 1,
                        below: 0,
                        first_below: frame,
                        restart_at: None,
                        peak: note_act,
                        trough: note_act,
                    });
                }
                continue;
            };
            if note_act > a.peak {
                a.peak = note_act;
                a.trough = note_act;
            } else {
                a.trough = a.trough.min(note_act);
            }
            let decayed = !needs_dip || a.trough < a.peak * REARTICULATE_DIP;
            if onset_peak
                && decayed
                && frame.saturating_sub(a.start) >= min_reart_frames
                && note_act >= end_thr
            {
                // Fresh onset while active: re-articulate the repeated note.
                // Fragments ended this way may be as short as the
                // re-articulation window, not the full min-note length.
                push_note(
                    &mut notes,
                    pitch,
                    t_of(a.start),
                    t_of(frame),
                    a.sum / a.count.max(1) as f64,
                    min_note.min(opts.min_rearticulate_secs),
                );
                active = Some(Active {
                    start: frame,
                    sum: f64::from(note_act.max(0.0)),
                    count: 1,
                    below: 0,
                    first_below: frame,
                    restart_at: None,
                    peak: note_act,
                    trough: note_act,
                });
            } else if note_act < end_thr {
                if a.below == 0 {
                    a.first_below = frame;
                }
                a.below += 1;
                if onset_peak && frame.saturating_sub(a.start) >= min_reart_frames {
                    a.restart_at = Some(frame);
                }
                if a.below >= tol_frames {
                    let restart_at = a.restart_at;
                    push_note(
                        &mut notes,
                        pitch,
                        t_of(a.start),
                        t_of(a.first_below),
                        a.sum / a.count.max(1) as f64,
                        min_note,
                    );
                    active = restart_at.filter(|&rf| rf > a.start).map(|rf| Active {
                        start: rf,
                        sum: f64::from(note_act.max(0.0)),
                        count: 1,
                        below: 0,
                        first_below: rf,
                        restart_at: None,
                        peak: note_act,
                        trough: note_act,
                    });
                } else {
                    active = Some(a);
                }
            } else {
                a.below = 0;
                a.restart_at = None;
                a.sum += f64::from(note_act.max(0.0));
                a.count += 1;
                active = Some(a);
            }
        }
        if let Some(a) = active {
            // Trailing below-threshold frames never extend the note.
            let end_frame = if a.below > 0 { a.first_below } else { n_frames };
            push_note(
                &mut notes,
                pitch,
                t_of(a.start),
                t_of(end_frame),
                a.sum / a.count.max(1) as f64,
                min_note,
            );
        }
    }

    // Residual-energy recovery (melodia-style): sustained regions with no
    // onset peak still become notes; emitted spans (and their ±1-semitone
    // neighbours) are marked covered so leakage does not re-emit.
    if opts.residual_pass {
        let frame_of_secs = |secs: f64| -> usize {
            match frame_times {
                Some(times) => times.partition_point(|&t| t < secs),
                None => (secs / frame_secs).round() as usize,
            }
        };
        let mut covered = vec![false; n_frames * pitches_per_frame];
        for note in &notes {
            let Some(pitch_idx) = note.pitch.checked_sub(midi_offset) else {
                continue;
            };
            let pitch_idx = usize::from(pitch_idx);
            if pitch_idx >= pitches_per_frame {
                continue;
            }
            let s = frame_of_secs(note.start_secs).min(n_frames);
            let e = frame_of_secs(note.end_secs).min(n_frames);
            for f in s..e {
                covered[f * pitches_per_frame + pitch_idx] = true;
            }
        }
        for pitch_index in 0..pitches_per_frame {
            let pitch = pitch_for(midi_offset, pitch_index);
            if pitch < opts.min_pitch || pitch > opts.max_pitch {
                continue;
            }
            let mut frame = 0_usize;
            while frame < n_frames {
                let idx = frame * pitches_per_frame + pitch_index;
                if covered[idx] || at(note_frames, frame, pitch_index) < frame_thr {
                    frame += 1;
                    continue;
                }
                let seg_start = frame;
                let mut sum = 0.0_f64;
                let mut count = 0_usize;
                while frame < n_frames
                    && !covered[frame * pitches_per_frame + pitch_index]
                    && at(note_frames, frame, pitch_index) >= frame_thr
                {
                    sum += f64::from(at(note_frames, frame, pitch_index).max(0.0));
                    count += 1;
                    frame += 1;
                }
                let seg_end = frame;
                let (ss, es) = (t_of(seg_start), t_of(seg_end));
                if es - ss >= min_note && count > 0 {
                    push_note(&mut notes, pitch, ss, es, sum / count as f64, min_note);
                    for pf in
                        pitch_index.saturating_sub(1)..=(pitch_index + 1).min(pitches_per_frame - 1)
                    {
                        for ff in seg_start..seg_end {
                            covered[ff * pitches_per_frame + pf] = true;
                        }
                    }
                }
            }
        }
    }

    notes.sort_by(|a, b| {
        a.start_secs
            .partial_cmp(&b.start_secs)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.pitch.cmp(&b.pitch))
    });

    if opts.suppress_harmonics {
        notes = prune_harmonic_ghosts(notes);
    }
    if opts.monophonic {
        notes = enforce_monophonic(notes, min_note);
    }
    notes
}

fn prune_harmonic_ghosts(notes: Vec<TranscribedNote>) -> Vec<TranscribedNote> {
    const HARMONICS: [i16; 4] = [12, 19, 24, 28];
    let mut keep = vec![true; notes.len()];
    for (i, candidate) in notes.iter().enumerate() {
        for (j, other) in notes.iter().enumerate() {
            if i == j || !keep[j] {
                continue;
            }
            if (candidate.start_secs - other.start_secs).abs() > 0.04 {
                continue;
            }
            let interval = i16::from(candidate.pitch) - i16::from(other.pitch);
            if HARMONICS.contains(&interval)
                && f32::from(candidate.velocity) < f32::from(other.velocity) * 0.72
                && candidate.end_secs <= other.end_secs + 0.08
            {
                keep[i] = false;
                break;
            }
        }
    }
    notes
        .into_iter()
        .zip(keep)
        .filter_map(|(note, k)| k.then_some(note))
        .collect()
}

fn enforce_monophonic(mut notes: Vec<TranscribedNote>, min_note_secs: f64) -> Vec<TranscribedNote> {
    if notes.len() <= 1 {
        return notes;
    }
    fn score(note: &TranscribedNote) -> f32 {
        f32::from(note.velocity) * (note.duration_secs().min(2.0) as f32).sqrt()
    }
    notes.sort_by(|a, b| {
        a.start_secs
            .partial_cmp(&b.start_secs)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(b.velocity.cmp(&a.velocity))
    });
    let mut out: Vec<TranscribedNote> = Vec::with_capacity(notes.len());
    for note in notes {
        // A predecessor truncated below half the minimum length by this
        // note's start is dropped outright (never a veto, never a stub).
        let stub = out.last().is_some_and(|prev| {
            (note.start_secs - prev.start_secs) >= 0.03
                && prev.end_secs > note.start_secs
                && (note.start_secs - prev.start_secs) < min_note_secs * 0.5
        });
        if stub {
            out.pop();
            out.push(note);
            continue;
        }
        if let Some(prev) = out.last_mut() {
            if (note.start_secs - prev.start_secs).abs() < 0.03 {
                // Simultaneous cluster: keep the stronger note.
                if score(&note) > score(prev) {
                    *prev = note;
                }
                continue;
            }
            if prev.end_secs > note.start_secs {
                prev.end_secs = note.start_secs;
            }
        }
        out.push(note);
    }
    out.retain(|n| n.duration_secs() >= min_note_secs * 0.5);
    out
}

/// Splits a dense `"Other"` melodic stem into `(pad_notes, lead_notes)` when it clearly contains
/// both sustained lower chords and an active upper melody.
#[must_use]
pub fn split_other_layers(
    notes: &[TranscribedNote],
) -> Option<(Vec<TranscribedNote>, Vec<TranscribedNote>)> {
    if notes.len() < 16 {
        return None;
    }
    let mut pitches: Vec<u8> = notes.iter().map(|n| n.pitch).collect();
    pitches.sort_unstable();
    let p25 = pitches[pitches.len() / 4];
    let p75 = pitches[pitches.len() * 3 / 4];
    if p75.saturating_sub(p25) < 10 {
        return None;
    }
    let split_pitch = pitches[pitches.len() * 3 / 5];
    let mut pads = Vec::new();
    let mut lead = Vec::new();
    for &note in notes {
        if note.pitch >= split_pitch && note.duration_secs() < 0.75 {
            lead.push(note);
        } else {
            pads.push(note);
        }
    }
    if pads.len() < 6 || lead.len() < 6 {
        return None;
    }
    // Evidence gate: only split on positive two-layer evidence. A single
    // wide-range instrument (solo lead, arp, pad voicings) must stay merged
    // — a wrong split audibly fragments one melody across two patches.
    let median_of = |ns: &[TranscribedNote]| -> f64 {
        let mut v: Vec<f64> = ns.iter().map(|n| n.duration_secs()).collect();
        v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        v[v.len() / 2]
    };
    let median_pitch_of = |ns: &[TranscribedNote]| -> i32 {
        let mut v: Vec<i32> = ns.iter().map(|n| i32::from(n.pitch)).collect();
        v.sort_unstable();
        v[v.len() / 2]
    };
    // Count shares (not duration-weighted: short lead notes against long
    // chord pads would never reach a duration share threshold).
    let pad_share = pads.len() as f64 / notes.len().max(1) as f64;
    let lead_share = lead.len() as f64 / notes.len().max(1) as f64;
    let pitch_gap = (median_pitch_of(&lead) - median_pitch_of(&pads)).abs();
    let (pad_med_dur, lead_med_dur) = (median_of(&pads), median_of(&lead));
    let dur_ratio_ok = lead_med_dur > 0.0 && pad_med_dur / lead_med_dur >= 1.8;
    if pad_share >= 0.20 && lead_share >= 0.20 && pitch_gap >= 7 && dur_ratio_ok {
        Some((pads, lead))
    } else {
        None
    }
}

fn pitch_for(midi_offset: u8, pitch_index: usize) -> u8 {
    let pitch = u16::from(midi_offset).saturating_add(pitch_index as u16);
    pitch.min(127) as u8
}

fn push_note(
    notes: &mut Vec<TranscribedNote>,
    pitch: u8,
    start_secs: f64,
    end_secs: f64,
    mean_act: f64,
    min_secs: f64,
) {
    if !start_secs.is_finite() || !end_secs.is_finite() || end_secs - start_secs < min_secs {
        return;
    }
    let mean = if mean_act.is_finite() {
        mean_act.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let velocity = (1.0 + 126.0 * mean).round().clamp(1.0, 127.0) as u8;
    notes.push(TranscribedNote {
        pitch: pitch.min(127),
        velocity,
        start_secs,
        end_secs,
        pitch_bend: None,
    });
}

pub trait MelodicTranscriber: Send + Sync {
    fn label(&self) -> &'static str;
    fn effective_label(&self) -> String {
        self.label().to_owned()
    }
    fn transcribe_melodic(
        &self,
        audio: &AudioBuffer,
        config: &TranscriptionConfig,
        cancel: &AtomicBool,
        progress: &dyn Fn(f32),
    ) -> Result<Vec<TranscribedNote>>;

    fn transcribe_stem_melodic(
        &self,
        kind: StemKind,
        audio: &AudioBuffer,
        config: &TranscriptionConfig,
        cancel: &AtomicBool,
        progress: &dyn Fn(f32),
    ) -> Result<MelodicOutput> {
        let _ = kind;
        let notes = self.transcribe_melodic(audio, config, cancel, progress)?;
        Ok(MelodicOutput {
            notes,
            control_events: Vec::new(),
            warning: None,
        })
    }
}

pub fn transcribe_stem(
    kind: StemKind,
    audio: &AudioBuffer,
    melodic: &dyn MelodicTranscriber,
    config: &TranscriptionConfig,
    cancel: &AtomicBool,
    progress: &dyn Fn(f32),
) -> Result<Vec<TranscribedNote>> {
    Ok(transcribe_stem_detailed(kind, audio, melodic, config, cancel, progress)?.notes)
}

pub fn transcribe_stem_detailed(
    kind: StemKind,
    audio: &AudioBuffer,
    melodic: &dyn MelodicTranscriber,
    config: &TranscriptionConfig,
    cancel: &AtomicBool,
    progress: &dyn Fn(f32),
) -> Result<MelodicOutput> {
    match kind {
        StemKind::Drums => {
            let (notes, warning) = transcribe_drums_auto(audio, config, cancel, progress)?;
            Ok(MelodicOutput {
                notes,
                control_events: Vec::new(),
                warning,
            })
        }
        _ => melodic.transcribe_stem_melodic(kind, audio, config, cancel, progress),
    }
}

pub struct SpectralMelodicTranscriber;

const FFT_SIZE_LOW: usize = 16_384;
const FFT_SIZE_HIGH: usize = 4_096;
const FFT_HOP: usize = 512;
const LOWEST_PITCH: u8 = 21;
const PITCH_COUNT: usize = 88;
const LOW_HIGH_SPLIT_MIDI: u8 = 57;

impl SpectralMelodicTranscriber {
    fn run_with_options(
        audio: &AudioBuffer,
        config: &TranscriptionConfig,
        opts: &DecodeOptions,
        cancel: &AtomicBool,
        progress: &dyn Fn(f32),
    ) -> Result<MelodicOutput> {
        let mono = audio.mono();
        if audio.sample_rate == 0 || mono.is_empty() {
            return Err(msg("cannot transcribe empty audio"));
        }
        let frame_secs = FFT_HOP as f64 / f64::from(audio.sample_rate);
        let n_frames = mono.len().div_ceil(FFT_HOP);
        let mut note_frames = vec![0.0_f32; n_frames * PITCH_COUNT];
        let mut onset_frames = vec![0.0_f32; n_frames * PITCH_COUNT];

        let hann = |n: usize| -> Vec<f32> {
            (0..n)
                .map(|i| {
                    let phase = 2.0 * std::f32::consts::PI * i as f32 / (n - 1) as f32;
                    0.5 - 0.5 * phase.cos()
                })
                .collect()
        };
        let win_low = hann(FFT_SIZE_LOW);
        let win_high = hann(FFT_SIZE_HIGH);
        let mut buf_low = vec![0.0_f32; FFT_SIZE_LOW];
        let mut buf_high = vec![0.0_f32; FFT_SIZE_HIGH];
        let mut spec_low = vec![0.0_f32; FFT_SIZE_LOW / 2];
        let mut spec_high = vec![0.0_f32; FFT_SIZE_HIGH / 2];

        let mut raw: Vec<Vec<f32>> = Vec::with_capacity(n_frames);
        let mut frame_peaks: Vec<f32> = Vec::with_capacity(n_frames);
        let mut last_progress = -1.0_f32;

        for frame in 0..n_frames {
            check_cancelled(cancel)?;
            let center = frame * FFT_HOP;

            // Update high-resolution bass spectrum every 2nd hop (46 ms at 22.05 kHz).
            if frame.is_multiple_of(2) {
                let half = FFT_SIZE_LOW / 2;
                for (i, slot) in buf_low.iter_mut().enumerate() {
                    let idx = center.saturating_add(i).checked_sub(half);
                    let sample = idx.and_then(|j| mono.get(j).copied()).unwrap_or(0.0);
                    *slot = sample * win_low[i];
                }
                fft_magnitudes(&buf_low, &mut spec_low);
            }

            let half_hi = FFT_SIZE_HIGH / 2;
            let mut rms = 0.0_f32;
            for (i, slot) in buf_high.iter_mut().enumerate() {
                let idx = center.saturating_add(i).checked_sub(half_hi);
                let sample = idx.and_then(|j| mono.get(j).copied()).unwrap_or(0.0);
                *slot = sample * win_high[i];
                rms += sample * sample;
            }
            rms = (rms / FFT_SIZE_HIGH as f32).sqrt();
            fft_magnitudes(&buf_high, &mut spec_high);

            let mut activation = vec![0.0_f32; PITCH_COUNT];
            let mut local_peak = 0.0_f32;
            if rms > 1e-5 {
                let sr = audio.sample_rate as f32;
                for (pitch_index, slot) in activation.iter_mut().enumerate() {
                    let pitch = LOWEST_PITCH + pitch_index as u8;
                    if pitch < opts.min_pitch || pitch > opts.max_pitch {
                        continue;
                    }
                    let freq = 440.0 * 2.0_f32.powf((f32::from(pitch) - 69.0) / 12.0);
                    let (spec, fft_size, scale_norm) = if pitch <= LOW_HIGH_SPLIT_MIDI {
                        (&spec_low, FFT_SIZE_LOW, 0.25_f32)
                    } else {
                        (&spec_high, FFT_SIZE_HIGH, 1.0_f32)
                    };
                    let bin = freq * fft_size as f32 / sr;
                    let hi = ((bin * 1.015).ceil() as usize).min(fft_size / 2 - 1);
                    let lo = ((bin * 0.985).floor() as usize).min(hi);
                    let magnitude = (lo..=hi).fold(0.0_f32, |acc, b| acc.max(spec[b])) * scale_norm;
                    *slot = magnitude;
                    local_peak = local_peak.max(magnitude);
                }
            }
            frame_peaks.push(local_peak);
            raw.push(activation);

            let value = frame as f32 / n_frames.max(1) as f32 * 0.75;
            if last_progress < 0.0 || value - last_progress >= 0.01 {
                progress(value);
                last_progress = value;
            }
        }

        let global_peak = frame_peaks.iter().copied().fold(0.0_f32, f32::max);
        if global_peak <= 0.0 {
            return Ok(MelodicOutput::default());
        }

        // Local sliding-window normalization (prevents loud choruses from silencing verses)
        // plus iterative multi-harmonic template cancellation (+12, +19, +24, +28).
        let norm_radius = ((1.5 / frame_secs).round() as usize).max(4);
        let floor_peak = global_peak * 0.14;
        let mut prev_activation = vec![0.0_f32; PITCH_COUNT];

        for (frame, activation) in raw.iter_mut().enumerate() {
            let lo = frame.saturating_sub(norm_radius);
            let hi = (frame + norm_radius + 1).min(n_frames);
            let local_max = frame_peaks[lo..hi]
                .iter()
                .copied()
                .fold(floor_peak, f32::max);
            let scale = 1.0 / local_max;
            for value in activation.iter_mut() {
                *value = (*value * scale).clamp(0.0, 1.0);
            }
            // Low band: adjacent semitones sit only ~3 bins apart in the
            // long window while its Hann main lobe spans ~4, so a bass note
            // leaks into both neighbours. Keep a low pitch only where it is
            // a spectral peak among its neighbours; attenuate the shoulders.
            {
                let snapshot = activation.clone();
                let low_count = usize::from(LOW_HIGH_SPLIT_MIDI - LOWEST_PITCH) + 1;
                for index in 0..low_count.min(PITCH_COUNT) {
                    let below = index.checked_sub(1).map_or(0.0, |i| snapshot[i]);
                    let above = snapshot.get(index + 1).copied().unwrap_or(0.0);
                    if snapshot[index] < below.max(above) {
                        activation[index] *= 0.3;
                    }
                }
            }
            // Cancel harmonic overtones from a snapshot (single application,
            // total subtraction capped per bin), gated on the stem options.
            if opts.suppress_harmonics {
                let snapshot = activation.clone();
                for base in 0..PITCH_COUNT {
                    let fund = snapshot[base];
                    if fund < 0.18 {
                        continue;
                    }
                    for &(interval, atten) in
                        &[(12_usize, 0.55_f32), (19, 0.35), (24, 0.30), (28, 0.22)]
                    {
                        if let Some(harm) = activation.get_mut(base + interval) {
                            let sub = (fund * atten).min(snapshot[base + interval] * 0.9);
                            *harm = (*harm - sub).max(0.0);
                        }
                    }
                }
            }
            for (pitch_index, &value) in activation.iter().enumerate() {
                note_frames[frame * PITCH_COUNT + pitch_index] = value;
                let rise = (value - prev_activation[pitch_index]).max(0.0);
                // Low-band spectra refresh every 2nd hop, so per-frame rises
                // are half-rate: scale them up to the high band's cadence.
                let onset_scale = if LOWEST_PITCH + pitch_index as u8 <= LOW_HIGH_SPLIT_MIDI {
                    2.0
                } else {
                    1.0
                };
                onset_frames[frame * PITCH_COUNT + pitch_index] =
                    (rise * 2.8 * onset_scale).clamp(0.0, 1.0);
                prev_activation[pitch_index] = value;
            }
        }

        progress(1.0);
        let opts = DecodeOptions {
            onsets_from_rise: true,
            ..*opts
        };
        let mut notes = activations_to_notes_with_options(
            &note_frames,
            &onset_frames,
            n_frames,
            PITCH_COUNT,
            frame_secs,
            LOWEST_PITCH,
            config,
            &opts,
        );
        refine_low_onsets(&mut notes, &mono, audio.sample_rate);
        Ok(MelodicOutput {
            notes,
            control_events: Vec::new(),
            warning: None,
        })
    }
}

/// Low notes are pitched from a 16,384-sample window (~0.74 s at
/// 22.05 kHz), centred on each frame, so their activation starts rising up
/// to half a window *before* the note sounds: unrefined, bass onsets land
/// 100-370 ms early. Pitch stays from the long window; timing comes from a
/// short (1,024-sample, ~46 ms) energy envelope: the strongest energy rise
/// between the detected start and half a long window later becomes the
/// onset. Notes without a clear rise (>= +3 dB) are left alone.
fn refine_low_onsets(notes: &mut [TranscribedNote], mono: &[f32], sample_rate: u32) {
    const ENV_HOP: usize = 256;
    const ENV_WIN: usize = 1_024;
    const MIN_RISE: f32 = 2.0; // energy ratio, +3 dB
    if sample_rate == 0 || mono.len() < ENV_WIN || notes.is_empty() {
        return;
    }
    let frames = mono.len() / ENV_HOP;
    let energy: Vec<f32> = (0..frames)
        .map(|f| {
            let start = (f * ENV_HOP).saturating_sub(ENV_WIN / 2);
            let end = (start + ENV_WIN).min(mono.len());
            mono[start..end].iter().map(|s| s * s).sum::<f32>() + 1e-9
        })
        .collect();
    let secs_per_frame = ENV_HOP as f64 / f64::from(sample_rate);
    // The long window's half span, scaled to this sample rate.
    let search = (FFT_SIZE_LOW / 2).div_ceil(ENV_HOP);
    for note in notes.iter_mut().filter(|n| n.pitch <= LOW_HIGH_SPLIT_MIDI) {
        let from = ((note.start_secs / secs_per_frame).round() as usize).max(1);
        let to = (from + search).min(frames);
        let latest = ((note.end_secs / secs_per_frame) as usize).min(to);
        let best = (from..latest)
            .map(|f| (f, energy[f] / energy[f - 1]))
            .max_by(|a, b| a.1.total_cmp(&b.1));
        if let Some((frame, rise)) = best
            && rise >= MIN_RISE
        {
            // The envelope window is centred: its rise peaks about a
            // quarter window before the sound's own onset.
            let onset = (frame as f64 + (ENV_WIN / 4) as f64 / ENV_HOP as f64) * secs_per_frame;
            if onset > note.start_secs && onset < note.end_secs - 0.02 {
                note.start_secs = onset;
            }
        }
    }
}

impl MelodicTranscriber for SpectralMelodicTranscriber {
    fn label(&self) -> &'static str {
        "Built-in multi-res spectral transcription"
    }

    fn transcribe_melodic(
        &self,
        audio: &AudioBuffer,
        config: &TranscriptionConfig,
        cancel: &AtomicBool,
        progress: &dyn Fn(f32),
    ) -> Result<Vec<TranscribedNote>> {
        Ok(
            Self::run_with_options(audio, config, &DecodeOptions::default(), cancel, progress)?
                .notes,
        )
    }

    fn transcribe_stem_melodic(
        &self,
        kind: StemKind,
        audio: &AudioBuffer,
        config: &TranscriptionConfig,
        cancel: &AtomicBool,
        progress: &dyn Fn(f32),
    ) -> Result<MelodicOutput> {
        Self::run_with_options(
            audio,
            config,
            &DecodeOptions::for_stem(kind),
            cancel,
            progress,
        )
    }
}

/// Multi-band independent drum detector:
/// - Evaluates Kick (36), Low/Mid Tom (41/45), Snare (38), Closed/Open Hat (42/46), and Crash (49)
///   **concurrently** so simultaneous hits (kick+hat, snare+hat) are preserved.
/// - Does not discard the opening 20 ms (preserves beat-1 downbeats).
pub fn transcribe_drums(
    audio: &AudioBuffer,
    config: &TranscriptionConfig,
    cancel: &AtomicBool,
    progress: &dyn Fn(f32),
) -> Result<Vec<TranscribedNote>> {
    let config = config.sanitized();
    let mono = audio.mono();
    let sample_rate = audio.sample_rate.max(1);
    if mono.is_empty() {
        return Ok(Vec::new());
    }

    const HOP: usize = 256;
    const BANDS: usize = 5;
    let n_blocks = mono.len().div_ceil(HOP);

    let mut lp120 = OnePoleState::new(sample_rate, 120.0);
    let mut lp320 = OnePoleState::new(sample_rate, 320.0);
    let mut lp600 = OnePoleState::new(sample_rate, 600.0);
    let mut lp1800 = OnePoleState::new(sample_rate, 1_800.0);
    let mut lp5500 = OnePoleState::new(sample_rate, 5_500.0);
    let mut lp9000 = OnePoleState::new(sample_rate, 9_000.0);

    // Bands: 0 = sub kick (<120), 1 = tom (120..320), 2 = snare body+snap, 3 = crash (3k..9k), 4 = hat (>5.5k)
    let mut energies = vec![[0.0_f32; BANDS]; n_blocks];
    let mut snare_body = vec![0.0_f32; n_blocks];
    let mut snare_snap = vec![0.0_f32; n_blocks];

    for (index, &sample) in mono.iter().enumerate() {
        if index.is_multiple_of(8_192) {
            check_cancelled(cancel)?;
        }
        let f120 = lp120.step(sample);
        let f320 = lp320.step(sample);
        let f600 = lp600.step(sample);
        let f1800 = lp1800.step(sample);
        let f5500 = lp5500.step(sample);
        let f9000 = lp9000.step(sample);

        let kick = f120;
        let tom = f320 - f120;
        let s_body = f600 - f120;
        let s_snap = f5500 - f1800;
        let crash = f9000 - f1800;
        let hat = sample - f5500;

        let b = index / HOP;
        energies[b][0] += kick * kick;
        energies[b][1] += tom * tom;
        energies[b][2] += s_body * s_body * 0.4 + s_snap * s_snap;
        energies[b][3] += crash * crash;
        energies[b][4] += hat * hat;
        snare_body[b] += s_body * s_body;
        snare_snap[b] += s_snap * s_snap;
    }

    let flux: Vec<[f32; BANDS]> = energies
        .iter()
        .enumerate()
        .map(|(block, energy)| {
            let prev = if block == 0 {
                [0.0; BANDS]
            } else {
                energies[block - 1]
            };
            std::array::from_fn(|band| (energy[band] - prev[band]).max(0.0))
        })
        .collect();

    let mut peaks = [0.0_f32; BANDS];
    let mut means = [0.0_f32; BANDS];
    for entry in &flux {
        for band in 0..BANDS {
            peaks[band] = peaks[band].max(entry[band]);
            means[band] += entry[band];
        }
    }
    if peaks.iter().all(|&p| p <= 1e-12) {
        return Ok(Vec::new());
    }
    for m in &mut means {
        *m /= n_blocks.max(1) as f32;
    }
    // Per-band LOCAL peaks (+/-4 s sliding max): a whole-track global peak
    // (one loud crash) must not silence quiet verses in that band.
    let win_blocks = ((4.0 * sample_rate as f64) / HOP as f64).round() as usize;
    let mut local_peaks = vec![[0.0_f32; BANDS]; n_blocks];
    for band in 0..BANDS {
        let col: Vec<f32> = flux.iter().map(|e| e[band]).collect();
        let smax = sliding_window_max(&col, win_blocks);
        for block in 0..n_blocks {
            local_peaks[block][band] = smax[block];
        }
    }

    let thresh = 0.14 + 0.34 * config.onset_threshold;
    // Fixed ~45 ms refractory, independent of the melodic min-note setting
    // (which otherwise silently destroys hats/16ths at high slider values).
    let base_refract = (((0.045 * f64::from(sample_rate)) as usize) / HOP).max(1);
    let refract = [
        base_refract,
        base_refract.max(4),
        base_refract,
        (base_refract * 3).max(12),
        (base_refract * 3 / 4).max(1),
    ];
    let open_hat_window = ((0.14 * f64::from(sample_rate)) as usize / HOP).max(4);
    let crash_window = ((0.24 * f64::from(sample_rate)) as usize / HOP).max(8);

    let mut last_hit: [Option<usize>; BANDS] = [None; BANDS];
    let mut notes = Vec::new();

    for block in 0..n_blocks {
        if block.is_multiple_of(32) {
            progress(block as f32 / n_blocks.max(1) as f32);
        }
        let start_secs = block as f64 * HOP as f64 / f64::from(sample_rate);
        // 1. Kick (36)
        if is_band_peak(
            &flux,
            block,
            0,
            local_peaks[block][0],
            means[0],
            thresh,
            last_hit[0],
            refract[0],
        ) {
            last_hit[0] = Some(block);
            let ratio = (flux[block][0] / local_peaks[block][0]).sqrt();
            notes.push(drum_hit(36, ratio, start_secs, 0.14));
        }

        // 2. Snare (38) — require both body and snap wire energy so hats/kicks don't false-trigger.
        if is_band_peak(
            &flux,
            block,
            2,
            local_peaks[block][2],
            means[2],
            thresh * 1.05,
            last_hit[2],
            refract[2],
        ) && snare_snap[block] > 1e-7
            && snare_body[block] > snare_snap[block] * 0.08
        {
            last_hit[2] = Some(block);
            let ratio = (flux[block][2] / local_peaks[block][2]).sqrt();
            notes.push(drum_hit(38, ratio, start_secs, 0.14));
        }

        // 3. Tom (41/45) — evaluated concurrently with kick/snare, but the
        // tom band must dominate both the kick sub-band (leakage proxy) and
        // the snare snap, or kick/snare hits read as toms.
        if is_band_peak(
            &flux,
            block,
            1,
            local_peaks[block][1],
            means[1],
            thresh * 1.25,
            last_hit[1],
            refract[1],
        ) && snare_snap[block] < energies[block][1] * 0.5
            && flux[block][1] > flux[block][0] * 0.5
        {
            last_hit[1] = Some(block);
            let ratio = (flux[block][1] / local_peaks[block][1]).sqrt();
            let pitch = if energies[block][0] > energies[block][1] * 0.45 {
                41 // Low Tom
            } else {
                45 // Mid Tom
            };
            notes.push(drum_hit(pitch, ratio, start_secs, 0.16));
        }

        // 4. Crash (49) — strong high-mid burst with sustained wash.
        if is_band_peak(
            &flux,
            block,
            3,
            local_peaks[block][3],
            means[3],
            (thresh * 1.35).min(0.85),
            last_hit[3],
            refract[3],
        ) {
            let tail_idx = (block + crash_window).min(n_blocks - 1);
            let sustains = energies[tail_idx][3] > energies[block][3] * 0.18;
            if sustains {
                last_hit[3] = Some(block);
                let ratio = (flux[block][3] / local_peaks[block][3]).sqrt();
                notes.push(drum_hit(49, ratio, start_secs, 0.35));
            }
        }

        // 5. Hi-Hat (42 Closed / 46 Open) — fires concurrently with kick or snare!
        if is_band_peak(
            &flux,
            block,
            4,
            local_peaks[block][4],
            means[4],
            thresh * 0.95,
            last_hit[4],
            refract[4],
        ) {
            last_hit[4] = Some(block);
            let ratio = (flux[block][4] / local_peaks[block][4]).sqrt();
            // Open vs closed from the MEDIAN hat-band energy over
            // +60..140 ms (a single tail block is noise-dominated and
            // lands on the next 16th hat in dense patterns).
            let open_start =
                block + ((0.06 * f64::from(sample_rate)) / HOP as f64).round() as usize;
            let open_end = (block + open_hat_window).min(n_blocks - 1);
            let open = if open_start < open_end {
                let mut tail: Vec<f32> = energies[open_start..=open_end]
                    .iter()
                    .map(|e| e[4])
                    .collect();
                tail.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                let median = tail[tail.len() / 2];
                median > energies[block][4] * 0.22
            } else {
                false
            };
            let (pitch, dur) = if open { (46, 0.25) } else { (42, 0.08) };
            notes.push(drum_hit(pitch, ratio, start_secs, dur));
        }
    }

    notes.sort_by(|a, b| {
        a.start_secs
            .partial_cmp(&b.start_secs)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.pitch.cmp(&b.pitch))
    });
    progress(1.0);
    Ok(notes)
}

/// Sliding-window maximum over `values` with the given radius (in samples),
/// via a monotonic deque — O(n).
fn sliding_window_max(values: &[f32], radius: usize) -> Vec<f32> {
    use std::collections::VecDeque;
    let mut out = vec![0.0_f32; values.len()];
    let mut dq: VecDeque<usize> = VecDeque::new();
    let mut right = 0_usize;
    for i in 0..values.len() {
        let target_right = (i + radius + 1).min(values.len());
        while right < target_right {
            while dq.back().is_some_and(|&b| values[b] <= values[right]) {
                dq.pop_back();
            }
            dq.push_back(right);
            right += 1;
        }
        while dq.front().is_some_and(|&b| b + radius < i) {
            dq.pop_front();
        }
        out[i] = values[dq.front().copied().unwrap_or(i)];
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn is_band_peak<const N: usize>(
    flux: &[[f32; N]],
    block: usize,
    band: usize,
    peak: f32,
    mean: f32,
    thresh_ratio: f32,
    last_hit: Option<usize>,
    refract: usize,
) -> bool {
    if peak <= 1e-12 {
        return false;
    }
    let val = flux[block][band];
    if val <= mean * 2.0 {
        return false;
    }
    let ratio = (val / peak).sqrt();
    if ratio < thresh_ratio {
        return false;
    }
    let local_max = (block == 0 || val >= flux[block - 1][band])
        && (block + 1 >= flux.len() || val >= flux[block + 1][band]);
    local_max && last_hit.is_none_or(|last| block.saturating_sub(last) >= refract)
}

fn drum_hit(pitch: u8, ratio: f32, start_secs: f64, dur_secs: f64) -> TranscribedNote {
    // Ratio is threshold-relative (hits only exist above ~0.3), so rescale
    // above the floor: soft ghost hits can now be quiet.
    let scaled = ((ratio - 0.25) / 0.75).clamp(0.0, 1.0).powf(0.7);
    let velocity = (15.0 + 112.0 * scaled).round().clamp(1.0, 127.0) as u8;
    TranscribedNote {
        pitch,
        velocity,
        start_secs,
        end_secs: start_secs + dur_secs,
        pitch_bend: None,
    }
}

struct OnePoleState {
    state: f32,
    coeff: f32,
}

impl OnePoleState {
    fn new(sample_rate: u32, cutoff_hz: f32) -> Self {
        let coeff = (-2.0 * std::f32::consts::PI * cutoff_hz / sample_rate.max(1) as f32).exp();
        Self { state: 0.0, coeff }
    }
    fn step(&mut self, input: f32) -> f32 {
        self.state = self.coeff * self.state + (1.0 - self.coeff) * input;
        self.state
    }
}

/// Extracts smoothed MIDI PitchBend (±2 semitones) events from Basic Pitch's 264-bin contour
/// activation map (`3` bins/semitone, centered at `pitch_index * 3 + 1`).
#[allow(dead_code)]
fn extract_contour_pitch_bends(
    notes: &[TranscribedNote],
    contour: &[f32],
    n_frames: usize,
    frame_secs: f64,
    midi_offset: u8,
    frame_times: Option<&[f64]>,
) -> Vec<(f64, MidiControlKind, i16)> {
    const BINS_PER_FRAME: usize = 264;
    if notes.is_empty() || contour.len() < n_frames * BINS_PER_FRAME || frame_secs <= 0.0 {
        return Vec::new();
    }
    let mut events: Vec<(f64, MidiControlKind, i16)> = Vec::new();
    let mut last_emitted: i16 = 0;
    let t_of = |frame: usize| -> f64 {
        match frame_times {
            Some(times) if frame < times.len() => times[frame],
            _ => frame as f64 * frame_secs,
        }
    };

    for (note_idx, note) in notes.iter().enumerate() {
        // A single channel bend lane cannot represent overlapping notes:
        // suppress bends for any note that overlaps another (upstream
        // drop_overlapping_pitch_bends behavior).
        let overlaps_other = notes.iter().enumerate().any(|(j, other)| {
            j != note_idx && other.start_secs < note.end_secs && note.start_secs < other.end_secs
        });
        if overlaps_other {
            continue;
        }
        let Some(pitch_idx) = note.pitch.checked_sub(midi_offset) else {
            continue;
        };
        let pitch_idx = usize::from(pitch_idx);
        if pitch_idx >= 88 {
            continue;
        }
        let center = pitch_idx * 3 + 1;
        let lo_bin = center.saturating_sub(15);
        let hi_bin = (center + 15).min(BINS_PER_FRAME - 1);
        let start_f = match frame_times {
            Some(times) => times.partition_point(|&t| t < note.start_secs),
            None => (note.start_secs / frame_secs).floor() as usize,
        }
        .min(n_frames);
        let end_f = match frame_times {
            Some(times) => times.partition_point(|&t| t <= note.end_secs),
            None => (note.end_secs / frame_secs).ceil() as usize,
        }
        .min(n_frames);
        if end_f <= start_f + 1 {
            continue;
        }

        let mut prev_bend = 0_i16;
        let mut last_emit_frame: Option<usize> = None;
        for frame in start_f..end_f {
            let base = frame * BINS_PER_FRAME;
            let mut w_sum = 0.0_f64;
            let mut offset_sum = 0.0_f64;
            for bin in lo_bin..=hi_bin {
                let w = f64::from(contour[base + bin].max(0.0));
                if w > 0.15 {
                    w_sum += w;
                    offset_sum += w * (bin as f64 - center as f64);
                }
            }
            if w_sum <= 0.25 {
                continue;
            }
            let avg_bins = offset_sum / w_sum;
            // Basic Pitch: 3 bins = 1 semitone; ±2 semitones = ±8192 ticks => 4096/3 ticks/bin.
            let raw = (avg_bins * (4096.0 / 3.0)).round() as i32;
            let bend = raw.clamp(-8_192, 8_191) as i16;
            let min_interval_ok = last_emit_frame.is_none_or(|lf| frame.saturating_sub(lf) >= 2);
            if (bend.abs_diff(prev_bend) >= 200 && min_interval_ok)
                || (frame == start_f && bend.abs() >= 180)
            {
                events.push((t_of(frame), MidiControlKind::PitchBend, bend));
                prev_bend = bend;
                last_emitted = bend;
                last_emit_frame = Some(frame);
            }
        }
        if last_emitted != 0 {
            events.push((note.end_secs, MidiControlKind::PitchBend, 0));
            last_emitted = 0;
        }
    }
    events
}

pub const BASIC_PITCH_MODEL_URL: &str = "https://raw.githubusercontent.com/spotify/basic-pitch/v0.4.0/basic_pitch/saved_models/icassp_2022/nmp.onnx";
pub const BASIC_PITCH_MODEL_FILE: &str = "nmp.onnx";
pub const BASIC_PITCH_MODEL_SHA256: &str =
    "2c3c1d144bfa61ad236e92e169c13535c880469a12a047d4e73451f2c059a0ec";

#[cfg(feature = "onnx")]
mod basic_pitch_impl {
    use super::*;
    use std::path::PathBuf;
    use std::sync::Mutex;

    const BP_FFT_HOP: usize = 256;
    pub(super) const WINDOW_SAMPLES: usize = 22_050 * 2 - BP_FFT_HOP;
    pub(super) const OVERLAP_FRAMES: usize = 30;
    pub(super) const OVERLAP_SAMPLES: usize = OVERLAP_FRAMES * BP_FFT_HOP;
    pub(super) const HOP_SAMPLES: usize = WINDOW_SAMPLES - OVERLAP_SAMPLES;

    pub struct BasicPitchTranscriber {
        last_note: Mutex<Option<String>>,
        /// Cached session, loaded once per transcriber (per pipeline run)
        /// instead of rebuilding + re-optimizing the graph per stem.
        session: Mutex<Option<ort::session::Session>>,
    }

    /// Basic Pitch outputs: (note activations, onset activations, pitch contour).
    type NoteOnsetContour = (Vec<f32>, Vec<f32>, Option<Vec<f32>>);

    impl Default for BasicPitchTranscriber {
        fn default() -> Self {
            Self {
                last_note: Mutex::new(None),
                session: Mutex::new(None),
            }
        }
    }

    /// Leading + trailing half-overlap padding. The trailing pad is what
    /// lets the last window cover the song's final ~174 ms.
    fn padded_input(mono: &[f32]) -> Vec<f32> {
        std::iter::once(vec![0.0; OVERLAP_SAMPLES / 2])
            .chain(std::iter::once(mono.to_vec()))
            .chain(std::iter::once(vec![0.0; OVERLAP_SAMPLES / 2]))
            .flatten()
            .collect()
    }

    impl BasicPitchTranscriber {
        #[must_use]
        pub fn new() -> Self {
            Self::default()
        }

        fn transcribe_onnx(
            &self,
            audio: &AudioBuffer,
            config: &TranscriptionConfig,
            opts: &DecodeOptions,
            cancel: &AtomicBool,
            progress: &dyn Fn(f32),
        ) -> Result<MelodicOutput> {
            if audio.sample_rate != 22_050 || audio.channel_count() != 1 {
                return Err(msg(format!(
                    "Basic Pitch expects 22.05 kHz mono, got {} Hz / {} channel(s)",
                    audio.sample_rate,
                    audio.channel_count()
                )));
            }
            let model_path: PathBuf = ensure_model(
                BASIC_PITCH_MODEL_FILE,
                BASIC_PITCH_MODEL_URL,
                Some("OVERDAW_BASIC_PITCH_URL"),
                Some(BASIC_PITCH_MODEL_SHA256),
                cancel,
                &|frac| progress(frac * 0.3),
            )?;
            let mut session_guard = self
                .session
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if session_guard.is_none() {
                *session_guard = Some(super::super::stems::load_onnx_session(&model_path)?);
            }
            let session = session_guard.as_mut().expect("session just loaded");
            let input_name = session.inputs().first().map_or_else(
                || "serving_default_input_2:0".to_owned(),
                |input| input.name().to_owned(),
            );
            let mono = &audio.channels[0];
            let padded = padded_input(mono);

            let mut note_all: Vec<f32> = Vec::new();
            let mut onset_all: Vec<f32> = Vec::new();
            let mut contour_all: Vec<f32> = Vec::new();
            let mut frame_times: Vec<f64> = Vec::new();
            let mut has_contour = false;
            let mut total_frames = 0_usize;
            let mut window_start = 0_usize;

            loop {
                check_cancelled(cancel)?;
                if window_start >= padded.len() {
                    break;
                }
                let end = (window_start + WINDOW_SAMPLES).min(padded.len());
                let mut window = vec![0.0_f32; WINDOW_SAMPLES];
                window[..end - window_start].copy_from_slice(&padded[window_start..end]);

                let tensor = ort::value::TensorRef::from_array_view((
                    vec![1_i64, WINDOW_SAMPLES as i64, 1],
                    window.as_slice(),
                ))
                .map_err(|err| msg(format!("Basic Pitch input tensor failed: {err}")))?;
                let outputs = session
                    .run(ort::inputs![input_name.as_str() => tensor])
                    .map_err(|err| msg(format!("Basic Pitch inference failed: {err}")))?;
                let (note, onset, contour) = extract_note_onset_contour(&outputs)?;
                let frames_here = note.len() / 88;
                if frames_here <= OVERLAP_FRAMES {
                    return Err(msg(format!(
                        "Basic Pitch returned only {frames_here} frames (need more than {OVERLAP_FRAMES})"
                    )));
                }
                let strip = OVERLAP_FRAMES / 2;
                let valid_contour = contour.as_ref().filter(|c| c.len() == frames_here * 264);
                if valid_contour.is_some() {
                    has_contour = true;
                }
                for frame in strip..frames_here - strip {
                    note_all.extend_from_slice(&note[frame * 88..(frame + 1) * 88]);
                    onset_all.extend_from_slice(&onset[frame * 88..(frame + 1) * 88]);
                    // Zero-fill invalid/missing contour windows so frame
                    // alignment is preserved (one bad window must not kill
                    // bends for the whole song).
                    match valid_contour {
                        Some(c) => {
                            contour_all.extend_from_slice(&c[frame * 264..(frame + 1) * 264]);
                        }
                        None => contour_all.extend(std::iter::repeat_n(0.0_f32, 264)),
                    }
                    // Sample-accurate time: window start + frame offset,
                    // minus the 3840-sample left pad. Without this, stitching
                    // (142 frames kept per 36164-sample hop) drifts later by
                    // ~8.5 ms per window.
                    let padded_pos = window_start + frame * BP_FFT_HOP;
                    frame_times.push((padded_pos as f64 - (OVERLAP_SAMPLES / 2) as f64) / 22_050.0);
                    total_frames += 1;
                }
                progress(0.3 + 0.7 * end as f32 / padded.len().max(1) as f32);
                if end >= padded.len() {
                    break;
                }
                window_start += HOP_SAMPLES;
            }

            let duration_secs = mono.len() as f64 / 22_050.0;
            let keep_by_time = frame_times.partition_point(|&t| t <= duration_secs);
            let keep = keep_by_time.min(total_frames);
            note_all.truncate(keep * 88);
            onset_all.truncate(keep * 88);
            contour_all.truncate(keep * 264);
            frame_times.truncate(keep);
            let frame_secs = BP_FFT_HOP as f64 / 22_050.0;
            // Upstream decoder behavior for the ONNX path: inferred onsets,
            // residual-energy recovery, and no harmonic-ghost pruning
            // (Basic Pitch has no such stage; the spectral path keeps it).
            let mut bp_opts = *opts;
            bp_opts.infer_onsets = true;
            bp_opts.residual_pass = true;
            bp_opts.suppress_harmonics = false;
            let notes = activations_to_notes_impl(
                &note_all,
                &onset_all,
                keep,
                88,
                frame_secs,
                LOWEST_PITCH,
                config,
                &bp_opts,
                Some(&frame_times),
            );
            let control_events = if opts.extract_pitch_bend && has_contour {
                extract_contour_pitch_bends(
                    &notes,
                    &contour_all,
                    keep,
                    frame_secs,
                    LOWEST_PITCH,
                    Some(&frame_times),
                )
            } else {
                Vec::new()
            };
            Ok(MelodicOutput {
                notes,
                control_events,
                warning: None,
            })
        }
    }

    fn extract_note_onset_contour(
        outputs: &ort::session::SessionOutputs<'_>,
    ) -> Result<NoteOnsetContour> {
        let by_name = |needle_a: &str, needle_b: &str| -> Option<usize> {
            outputs.iter().position(|(name, _)| {
                let lower = name.to_ascii_lowercase();
                lower.contains(needle_a) && !lower.contains(needle_b)
            })
        };
        let note_index = by_name("statefulpartitionedcall:1", "contour")
            .or_else(|| by_name("note", "onset"))
            .unwrap_or(1);
        let onset_index = by_name("statefulpartitionedcall:2", "contour")
            .or_else(|| by_name("onset", "note"))
            .unwrap_or(2);
        let contour_index =
            by_name("statefulpartitionedcall:0", "onset").or_else(|| by_name("contour", "onset"));

        if outputs.len() < 2 || note_index >= outputs.len() || onset_index >= outputs.len() {
            return Err(msg(format!(
                "Basic Pitch returned {} outputs (need note and onset)",
                outputs.len()
            )));
        }
        let take = |index: usize| -> Result<Vec<f32>> {
            let (_, data) = outputs[index]
                .try_extract_tensor::<f32>()
                .map_err(|err| msg(format!("Basic Pitch output {index} is not float: {err}")))?;
            Ok(data.to_vec())
        };
        let note = take(note_index)?;
        let onset = take(onset_index)?;
        if note.is_empty()
            || onset.is_empty()
            || !note.len().is_multiple_of(88)
            || onset.len() != note.len()
        {
            return Err(msg(format!(
                "unexpected Basic Pitch output sizes (note {}, onset {}); expected equal multiples of 88",
                note.len(),
                onset.len()
            )));
        }
        let contour = contour_index
            .filter(|&idx| idx < outputs.len() && idx != note_index && idx != onset_index)
            .and_then(|idx| take(idx).ok());
        Ok((note, onset, contour))
    }

    impl MelodicTranscriber for BasicPitchTranscriber {
        fn label(&self) -> &'static str {
            "Spotify Basic Pitch (local ONNX)"
        }

        fn effective_label(&self) -> String {
            let note = self
                .last_note
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            match note {
                Some(note) => format!("{} — {note}", self.label()),
                None => self.label().to_owned(),
            }
        }

        fn transcribe_melodic(
            &self,
            audio: &AudioBuffer,
            config: &TranscriptionConfig,
            cancel: &AtomicBool,
            progress: &dyn Fn(f32),
        ) -> Result<Vec<TranscribedNote>> {
            Ok(self
                .transcribe_stem_melodic(StemKind::Other, audio, config, cancel, progress)?
                .notes)
        }

        fn transcribe_stem_melodic(
            &self,
            kind: StemKind,
            audio: &AudioBuffer,
            config: &TranscriptionConfig,
            cancel: &AtomicBool,
            progress: &dyn Fn(f32),
        ) -> Result<MelodicOutput> {
            let opts = DecodeOptions::for_stem(kind);
            match self.transcribe_onnx(audio, config, &opts, cancel, progress) {
                Ok(out) => Ok(out),
                Err(super::super::AudioToMidiError::Cancelled) => {
                    Err(super::super::AudioToMidiError::Cancelled)
                }
                Err(err) => {
                    let note =
                        format!("Basic Pitch unavailable ({err}); built-in spectral fallback used");
                    *self
                        .last_note
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(note.clone());
                    let mut out = SpectralMelodicTranscriber
                        .transcribe_stem_melodic(kind, audio, config, cancel, progress)?;
                    out.warning = Some(note);
                    Ok(out)
                }
            }
        }
    }

    pub fn local_melodic_transcriber() -> Box<dyn MelodicTranscriber> {
        Box::new(BasicPitchTranscriber::new())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn padded_input_keeps_a_trailing_half_overlap() {
            let mono = vec![0.25_f32; 39_990];
            let padded = padded_input(&mono);
            assert_eq!(padded.len(), 39_990 + OVERLAP_SAMPLES);
            assert!(
                padded[padded.len() - OVERLAP_SAMPLES / 2..]
                    .iter()
                    .all(|&s| s == 0.0),
                "trailing half-overlap must be silence"
            );
        }
    }
}

#[cfg(feature = "onnx")]
pub use basic_pitch_impl::local_melodic_transcriber;

#[must_use]
pub fn local_melodic_transcriber_box() -> Box<dyn MelodicTranscriber> {
    #[cfg(feature = "onnx")]
    {
        local_melodic_transcriber()
    }
    #[cfg(not(feature = "onnx"))]
    {
        Box::new(SpectralMelodicTranscriber)
    }
}

pub const OAF_DRUMS_MODEL_URL: &str =
    "https://huggingface.co/thebluescreen/oaf-drums-onnx/resolve/main/oaf_drums.onnx";
pub const OAF_DRUMS_MODEL_FILE: &str = "oaf_drums.onnx";
pub const OAF_DRUMS_MODEL_SHA256: &str =
    "23d4b05ce7e9715bdb4396823d68bc886e8a958fa9f6266c0f7132b78098b521";
// Eight trained GM drum pitches of Magenta Onsets & Frames Drums (E-GMD):
// kick, snare, toms, closed hi-hat, ride, ride bell/cowbell, crash, clave.
#[cfg(feature = "onnx")]
const OAF_DRUM_PITCHES: [u8; 8] = [36, 38, 48, 42, 51, 53, 49, 75];

/// Uses Magenta Onsets & Frames Drums ONNX when compiled with `--features onnx`,
/// falling back cleanly to the built-in multi-band drum detector on any error.
/// Returns `(notes, warning)` where `warning` is `Some` exactly when the
/// DSP fallback ran (the reason is included, never swallowed).
pub fn transcribe_drums_auto(
    audio: &AudioBuffer,
    config: &TranscriptionConfig,
    cancel: &AtomicBool,
    progress: &dyn Fn(f32),
) -> Result<(Vec<TranscribedNote>, Option<String>)> {
    #[cfg(feature = "onnx")]
    {
        match transcribe_drums_onnx(audio, config, cancel, progress) {
            Ok(notes) => Ok((notes, None)),
            Err(super::AudioToMidiError::Cancelled) => Err(super::AudioToMidiError::Cancelled),
            Err(err) => {
                let notes = transcribe_drums(audio, config, cancel, progress)?;
                Ok((
                    notes,
                    Some(format!(
                        "OAF drums unavailable ({err}); DSP drum detector used"
                    )),
                ))
            }
        }
    }
    #[cfg(not(feature = "onnx"))]
    {
        let notes = transcribe_drums(audio, config, cancel, progress)?;
        Ok((
            notes,
            Some(
                "OAF drums unavailable (ONNX disabled in this build); DSP drum detector used"
                    .to_owned(),
            ),
        ))
    }
}

/// First and end frame kept from one drum chunk: 1 s (100 frames) is
/// stripped from each interior seam, 1.9 s is kept per 2 s chunk, and the
/// final chunk keeps everything after its left strip.
#[cfg(any(feature = "onnx", test))]
fn drum_chunk_keep_range(start: usize, n_frames: usize, is_last: bool) -> (usize, usize) {
    let keep_start = if start == 0 { 0 } else { 100 };
    let keep_end = if is_last {
        n_frames
    } else {
        n_frames.min(1900)
    };
    (keep_start.min(n_frames), keep_end)
}

#[cfg(feature = "onnx")]
fn transcribe_drums_onnx(
    audio: &AudioBuffer,
    config: &TranscriptionConfig,
    cancel: &AtomicBool,
    progress: &dyn Fn(f32),
) -> Result<Vec<TranscribedNote>> {
    let config = config.sanitized();
    let prepared = if audio.sample_rate == 44_100 {
        audio.mono()
    } else {
        super::ingest::resample_with_cancel(audio, 44_100, 1, Some(cancel))?.mono()
    };
    if prepared.len() < 2_049 {
        return Ok(Vec::new());
    }
    let model_path = ensure_model(
        OAF_DRUMS_MODEL_FILE,
        OAF_DRUMS_MODEL_URL,
        Some("OVERDAW_DRUMS_ONNX_URL"),
        // A custom override URL is trusted as-is (dev/self-hosted models);
        // the pinned default download is always verified.
        if std::env::var("OVERDAW_DRUMS_ONNX_URL")
            .ok()
            .is_none_or(|value| value.trim().is_empty())
        {
            Some(OAF_DRUMS_MODEL_SHA256)
        } else {
            None
        },
        cancel,
        &|frac| progress(frac * 0.25),
    )?;
    let mut session = super::stems::load_onnx_session(&model_path)?;
    let input_name = session
        .inputs()
        .first()
        .map_or_else(|| "waveform".to_owned(), |input| input.name().to_owned());

    // Process in 20 s chunks with 2 s overlap (1 s stripped at interior seams).
    const CHUNK_SAMPLES: usize = 44_100 * 20;
    const OVERLAP_SAMPLES: usize = 44_100 * 2;
    const HOP_SAMPLES: usize = CHUNK_SAMPLES - OVERLAP_SAMPLES;
    const FRAMES_PER_SEC: f64 = 100.0;

    let mut onset_all: Vec<f32> = Vec::new();
    let mut vel_all: Vec<f32> = Vec::new();
    let mut total_frames = 0_usize;
    let mut start = 0_usize;
    let expected_total = prepared.len() / 441 + 1;

    loop {
        check_cancelled(cancel)?;
        let end = (start + CHUNK_SAMPLES).min(prepared.len());
        let slice = &prepared[start..end];
        if slice.len() < 2_049 {
            // Too short to infer, but its duration still belongs to the
            // song: pad silence instead of silently truncating the tail.
            let tail = expected_total.saturating_sub(total_frames);
            onset_all.extend(std::iter::repeat_n(0.0_f32, tail * 8));
            vel_all.extend(std::iter::repeat_n(0.0_f32, tail * 8));
            total_frames = expected_total;
            break;
        }
        let chunk: Vec<f32> = slice.iter().map(|s| s.clamp(-1.0, 1.0)).collect();
        let tensor = ort::value::TensorRef::from_array_view((
            vec![1_i64, chunk.len() as i64],
            chunk.as_slice(),
        ))
        .map_err(|err| msg(format!("OaF drums tensor failed: {err}")))?;
        let outputs = session
            .run(ort::inputs![input_name.as_str() => tensor])
            .map_err(|err| msg(format!("OaF drums inference failed: {err}")))?;
        if outputs.len() < 2 {
            return Err(msg("OaF drums model returned fewer than 2 outputs"));
        }
        let onset_idx = outputs
            .iter()
            .position(|(name, _)| name.to_ascii_lowercase().contains("onset"))
            .unwrap_or(0);
        let vel_idx = outputs
            .iter()
            .position(|(name, _)| name.to_ascii_lowercase().contains("vel"))
            .unwrap_or(1);
        let (_, onsets) = outputs[onset_idx]
            .try_extract_tensor::<f32>()
            .map_err(|err| msg(format!("OaF drums onset output invalid: {err}")))?;
        let (_, vels) = outputs[vel_idx]
            .try_extract_tensor::<f32>()
            .map_err(|err| msg(format!("OaF drums velocity output invalid: {err}")))?;

        let n_frames = (onsets.len() / 8).min(vels.len() / 8);
        let base_frame = start / 441;
        let is_last = end >= prepared.len();
        // Strip 1 s of overlap on each interior seam: keep 0..1900 on the
        // first chunk, 100..1900 on interior chunks, and 100..end on the
        // final chunk. Chunk starts advance by exactly 1800 frames, so the
        // kept ranges stay contiguous without duplicating seam frames.
        let (keep_start, keep_end) = drum_chunk_keep_range(start, n_frames, is_last);
        let first_global = base_frame.saturating_add(keep_start).min(expected_total);
        let gap = first_global.saturating_sub(total_frames);
        if gap > 0 {
            // A short previous chunk must not shift later hits: pad silence.
            onset_all.extend(std::iter::repeat_n(0.0_f32, gap * 8));
            vel_all.extend(std::iter::repeat_n(0.0_f32, gap * 8));
            total_frames = first_global;
        }
        for frame in keep_start..keep_end {
            let global = base_frame.saturating_add(frame);
            if global < total_frames {
                continue;
            }
            if global > total_frames {
                let gap = global - total_frames;
                onset_all.extend(std::iter::repeat_n(0.0_f32, gap * 8));
                vel_all.extend(std::iter::repeat_n(0.0_f32, gap * 8));
                total_frames = global;
            }
            onset_all.extend_from_slice(&onsets[frame * 8..(frame + 1) * 8]);
            vel_all.extend_from_slice(&vels[frame * 8..(frame + 1) * 8]);
            total_frames += 1;
        }
        progress(0.25 + 0.75 * end as f32 / prepared.len().max(1) as f32);
        if end >= prepared.len() {
            // Keep the full song length even when the final chunk was short.
            let expected = expected_total;
            let tail = expected.saturating_sub(total_frames);
            if tail > 0 {
                onset_all.extend(std::iter::repeat_n(0.0_f32, tail * 8));
                vel_all.extend(std::iter::repeat_n(0.0_f32, tail * 8));
                total_frames = expected;
            }
            break;
        }
        start += HOP_SAMPLES;
    }

    // Local peak-picking per drum class with refractory spacing.
    let threshold = config.onset_threshold.clamp(0.2, 0.85);
    let refract = ((0.045 * FRAMES_PER_SEC).round() as usize).max(2);
    let mut notes = Vec::new();
    for (drum_idx, &pitch) in OAF_DRUM_PITCHES.iter().enumerate() {
        let mut last: Option<usize> = None;
        for frame in 0..total_frames {
            let p = onset_all[frame * 8 + drum_idx];
            if p < threshold {
                continue;
            }
            let prev = if frame > 0 {
                onset_all[(frame - 1) * 8 + drum_idx]
            } else {
                0.0
            };
            let next = if frame + 1 < total_frames {
                onset_all[(frame + 1) * 8 + drum_idx]
            } else {
                0.0
            };
            if p < prev || p <= next {
                continue;
            }
            if last.is_some_and(|l| frame.saturating_sub(l) < refract) {
                continue;
            }
            last = Some(frame);
            let v = vel_all[frame * 8 + drum_idx].clamp(0.08, 1.0);
            let velocity = (v * 127.0).round().clamp(1.0, 127.0) as u8;
            let start_secs = frame as f64 / FRAMES_PER_SEC;
            notes.push(TranscribedNote {
                pitch,
                velocity,
                start_secs,
                end_secs: start_secs + 0.14,
                pitch_bend: None,
            });
        }
    }
    notes.sort_by(|a, b| {
        a.start_secs
            .partial_cmp(&b.start_secs)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.pitch.cmp(&b.pitch))
    });
    Ok(notes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    #[test]
    fn aligned_notes_shift_by_full_phase_and_clamp_pickups() {
        // Beat 1 at 0.40 s, 120 BPM (0.5 s per beat, 960 ticks). A stem
        // whose earliest note is a 0.05 s pickup must take the same full
        // shift as a later-entering stem: pickup clamps to tick 0, and
        // the 1.20 s note lands at 0.80 s = 1536 ticks in both stems.
        let tempo = daw_core::TempoMap::constant(120.0);
        let stem_a = vec![
            TranscribedNote {
                pitch: 60,
                velocity: 100,
                start_secs: 0.05,
                end_secs: 0.30,
                pitch_bend: None,
            },
            TranscribedNote {
                pitch: 64,
                velocity: 100,
                start_secs: 1.20,
                end_secs: 1.45,
                pitch_bend: None,
            },
        ];
        let stem_b = vec![TranscribedNote {
            pitch: 40,
            velocity: 100,
            start_secs: 1.20,
            end_secs: 1.45,
            pitch_bend: None,
        }];
        let notes_a = notes_to_midi_notes_aligned(&stem_a, &tempo, 0.40, 0.0);
        let notes_b = notes_to_midi_notes_aligned(&stem_b, &tempo, 0.40, 0.0);
        assert_eq!(notes_a[0].2, 0, "pickup clamps to tick 0, not padded");
        assert_eq!(notes_a[1].2, 1536);
        assert_eq!(notes_b[0].2, 1536, "both stems share one global shift");
    }

    #[test]
    fn aligned_notes_trim_same_pitch_behind_chord_tones() {
        // Overlapping same-pitch notes separated by another pitch in the
        // chord: the second MIDI 60 must trim the first, even though it
        // is not the last entry in sort order.
        let tempo = daw_core::TempoMap::constant(120.0);
        let stem = vec![
            TranscribedNote {
                pitch: 60,
                velocity: 100,
                start_secs: 0.0,
                end_secs: 1.0,
                pitch_bend: None,
            },
            TranscribedNote {
                pitch: 64,
                velocity: 100,
                start_secs: 0.1,
                end_secs: 0.3,
                pitch_bend: None,
            },
            TranscribedNote {
                pitch: 60,
                velocity: 90,
                start_secs: 0.5,
                end_secs: 1.0,
                pitch_bend: None,
            },
        ];
        let notes = notes_to_midi_notes_aligned(&stem, &tempo, 0.0, 0.0);
        let first = notes.iter().find(|n| n.0 == 60).expect("MIDI 60 present");
        assert_eq!(first.2 + first.3, 960, "first note trimmed at second start");
    }

    #[test]
    fn activations_become_notes_with_velocity_and_min_duration() {
        // 88 pitches; pitch index 39 = MIDI 60 active on frames 2..8 with a
        // peak of 0.8; a 1-frame blip on MIDI 64 must be filtered out.
        let (frames, pitches) = (12_usize, 88_usize);
        let frame_secs = 0.025;
        let mut note = vec![0.0_f32; frames * pitches];
        let mut onset = vec![0.0_f32; frames * pitches];
        for frame in 2..8 {
            note[frame * pitches + 39] = if frame == 3 { 0.8 } else { 0.6 };
        }
        onset[2 * pitches + 39] = 0.9;
        note[5 * pitches + 43] = 0.9;
        onset[5 * pitches + 43] = 0.9;

        let config = TranscriptionConfig {
            onset_threshold: 0.5,
            frame_threshold: 0.3,
            min_note_secs: 0.08,
        };
        let notes = activations_to_notes(&note, &onset, frames, pitches, frame_secs, 21, &config);
        assert_eq!(notes.len(), 1, "blip filtered, got {notes:?}");
        let n = notes[0];
        assert_eq!(n.pitch, 60);
        assert!((n.start_secs - 0.05).abs() < 1e-9, "start {}", n.start_secs);
        assert!((n.end_secs - 0.2).abs() < 1e-9, "end {}", n.end_secs);
        // Velocity derives from the MEAN frame activation over the note
        // ((0.6*5 + 0.8)/6), not the onset spike.
        let mean_act = (0.6 * 5.0 + 0.8) / 6.0;
        assert_eq!(n.velocity, (1.0_f32 + 126.0 * mean_act).round() as u8);

        // No onset activation → no note (frame level alone never triggers).
        let silent_onset = vec![0.0_f32; frames * pitches];
        assert!(
            activations_to_notes(
                &note,
                &silent_onset,
                frames,
                pitches,
                frame_secs,
                21,
                &config
            )
            .is_empty()
        );
    }

    #[test]
    fn seconds_convert_to_ticks_and_quantize_to_sixteenths() {
        assert_eq!(seconds_to_tick(1.0, 120.0), 1_920); // 1 s at 120 BPM = 2 beats
        assert_eq!(seconds_to_tick(0.5, 120.0), 960);
        assert_eq!(seconds_to_tick(0.0, 120.0), 0);
        assert_eq!(seconds_to_tick(-1.0, 120.0), 0);
        assert_eq!(seconds_to_tick(f64::NAN, 120.0), 0);

        let notes = vec![TranscribedNote {
            pitch: 60,
            velocity: 100,
            start_secs: 0.51, // 979 ticks → snaps to 960
            end_secs: 0.99,
            pitch_bend: None,
        }];
        let straight = notes_to_midi_notes(&notes, 120.0, false);
        assert_eq!(straight[0].2, 979);
        let quantized = notes_to_midi_notes(&notes, 120.0, true);
        assert_eq!(quantized[0].2, 960, "start snapped to the 16th grid");
        assert!(quantized[0].3 >= 120, "minimum 32nd duration");
        assert_eq!(quantized[0].0, 60);

        // Degenerate spans are filtered out (no phantom notes at tick 0);
        // out-of-range pitch/velocity on a valid note still clamp.
        let degenerate = vec![TranscribedNote {
            pitch: 200,
            velocity: 0,
            start_secs: 0.5,
            end_secs: 0.5,
            pitch_bend: None,
        }];
        for quantize in [false, true] {
            let out = notes_to_midi_notes(&degenerate, 120.0, quantize);
            assert!(out.is_empty(), "degenerate note filtered: {out:?}");
        }
        let clamped = vec![TranscribedNote {
            pitch: 200,  // clamped to 127
            velocity: 0, // clamped to 1
            start_secs: 0.5,
            end_secs: 0.56,
            pitch_bend: None,
        }];
        for quantize in [false, true] {
            let out = notes_to_midi_notes(&clamped, 120.0, quantize);
            assert_eq!(out.len(), 1);
            assert_eq!(out[0].0, 127);
            assert_eq!(out[0].1, 1);
            assert!(out[0].3 >= 60, "duration {}", out[0].3);
        }
    }

    #[test]
    fn spectral_bass_sustained_low_sine_triggers_at_defaults() {
        // Regression: low pitches (MIDI <= 57) use the 16384 FFT updated
        // every 2nd hop, which historically never crossed the default
        // onset threshold for sustained tones.
        let sr = 22_050_u32;
        let frames = (sr * 2) as usize;
        let mono: Vec<f32> = (0..frames)
            .map(|i| 0.5 * (2.0 * std::f32::consts::PI * 55.0 * i as f32 / sr as f32).sin())
            .collect();
        let audio = AudioBuffer::new(sr, vec![mono]);
        let cancel = AtomicBool::new(false);
        let out = SpectralMelodicTranscriber
            .transcribe_stem_melodic(
                StemKind::Bass,
                &audio,
                &TranscriptionConfig::default(),
                &cancel,
                &|_| {},
            )
            .unwrap();
        assert!(
            out.notes
                .iter()
                .any(|n| (32..=34).contains(&(n.pitch as i32))),
            "55 Hz (MIDI 33) sustained tone detected at defaults: {:?}",
            out.notes
        );
    }

    #[test]
    fn tempo_and_phase_from_click_train() {
        // Clicks at 90 BPM starting 0.37 s in, 12 s long.
        let sr = 44_100_u32;
        let secs = 12.0_f64;
        let mut mono = vec![0.0_f32; (sr as f64 * secs) as usize];
        let period = 60.0 / 90.0;
        let mut t = 0.37_f64;
        while t < secs {
            let idx = (t * sr as f64) as usize;
            for (off, amp) in [(0_usize, 0.9_f32), (10, 0.5), (20, 0.25)] {
                if idx + off < mono.len() {
                    mono[idx + off] += amp * (if off == 0 { 1.0 } else { -0.5 });
                }
            }
            t += period;
        }
        let audio = AudioBuffer::new(sr, vec![mono]);
        let (bpm, phase) = estimate_tempo_and_phase(&audio).expect("tempo estimated");
        assert!((bpm - 90.0).abs() < 1.5, "bpm {bpm}");
        let phase_err = (phase - 0.37).abs().min((phase + period - 0.37).abs());
        assert!(phase_err < 0.03, "phase {phase} (err {phase_err})");
    }

    #[test]
    fn split_other_layers_rejects_single_wide_layer() {
        let mk = |pitch: u8, start: f64, dur: f64| TranscribedNote {
            pitch,
            velocity: 90,
            start_secs: start,
            end_secs: start + dur,
            pitch_bend: None,
        };
        // Pure wide-range arp: all short notes — must not split.
        let arp: Vec<_> = (0..24)
            .map(|i| mk(55 + (i % 12) as u8, i as f64 * 0.13, 0.1))
            .collect();
        assert!(split_other_layers(&arp).is_none(), "pure arp stays merged");
        // Pure sustained pad chords: all long — must not split.
        let pad: Vec<_> = (0..8)
            .flat_map(|i| {
                [48_u8, 52, 55, 59]
                    .iter()
                    .map(move |&p| mk(p, i as f64 * 2.0, 1.8))
                    .collect::<Vec<_>>()
            })
            .collect();
        assert!(split_other_layers(&pad).is_none(), "pure pad stays merged");
        // Genuine two layers: low long pad + high short lead.
        let mut mixed = pad.clone();
        for i in 0..16 {
            mixed.push(mk(72 + (i % 5) as u8, i as f64 * 0.5 + 0.1, 0.18));
        }
        assert!(
            split_other_layers(&mixed).is_some(),
            "pad + lead evidence splits"
        );
    }

    #[test]
    fn chord_doublings_survive_polyphonic_decode() {
        // C-major voicing with octave/fifth doublings at equal velocity:
        // harmonic pruning must not delete the doublings (velocity ratio
        // gate) and both doublings must be retained.
        let (frames, pitches) = (40_usize, 88_usize);
        let mut note = vec![0.0_f32; frames * pitches];
        let mut onset = vec![0.0_f32; frames * pitches];
        for &midi in &[48_u8, 55, 60, 64, 67, 72] {
            let idx = usize::from(midi - 21);
            for f in 2..20 {
                note[f * pitches + idx] = 0.6;
            }
            onset[2 * pitches + idx] = 0.9;
        }
        let notes = activations_to_notes_with_options(
            &note,
            &onset,
            frames,
            pitches,
            0.025,
            21,
            &TranscriptionConfig::default(),
            &DecodeOptions::for_stem(StemKind::Piano),
        );
        let got: Vec<u8> = notes.iter().map(|n| n.pitch).collect();
        for want in [48_u8, 55, 60, 64, 67, 72] {
            assert!(got.contains(&want), "chord tone {want} retained: {got:?}");
        }
    }

    #[test]
    fn bpm_estimation_from_regular_onsets() {
        let at_120: Vec<f64> = (0..8).map(|i| i as f64 * 0.5).collect();
        let bpm = estimate_bpm(&at_120).expect("120 bpm");
        assert!((bpm - 120.0).abs() < 2.0, "{bpm}");
        let at_140: Vec<f64> = (0..8).map(|i| i as f64 * 60.0 / 140.0).collect();
        let bpm = estimate_bpm(&at_140).expect("140 bpm");
        assert!((bpm - 140.0).abs() < 2.0, "{bpm}");
        // Double-time hats fold onto the beat.
        let hats: Vec<f64> = (0..16).map(|i| i as f64 * 0.25).collect();
        let bpm = estimate_bpm(&hats).expect("hats");
        assert!((bpm - 120.0).abs() < 2.0, "{bpm}");
        assert!(estimate_bpm(&[0.0, 0.5]).is_none());
        assert!(estimate_bpm(&[]).is_none());
    }

    fn lcg_noise(frames: usize, seed: u32) -> Vec<f32> {
        let mut state = seed;
        (0..frames)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (state >> 9) as f32 / (1u32 << 23) as f32 - 1.0
            })
            .collect()
    }

    #[test]
    fn drum_detector_maps_kick_snare_hat_to_gm_notes() {
        let rate = 22_050_u32;
        let frames = rate as usize * 2;
        let mut mono = vec![0.0_f32; frames];
        // Kick at 0.25 s: 55 Hz decaying burst.
        for i in 0..3_000 {
            let at = (0.25 * rate as f32) as usize + i;
            let t = i as f32 / rate as f32;
            mono[at] += 0.9 * (TAU * 55.0 * t).sin() * (-t * 25.0).exp();
        }
        // Snare at 1.0 s: band-passed noise burst (body + snap, like a real
        // snare — raw white noise would be spectrally flat by construction).
        let noise = lcg_noise(3_000, 42);
        let mut lp_a = 0.0_f32;
        let mut lp_b = 0.0_f32;
        for (i, &sample) in noise.iter().enumerate() {
            let at = rate as usize + i;
            let t = i as f32 / rate as f32;
            // Band-pass ≈ 210 Hz–1.2 kHz (snare body) plus snap from the
            // unfiltered residue added below.
            lp_a += 0.35 * (sample - lp_a);
            lp_b += 0.06 * (sample - lp_b);
            mono[at] += (3.0 * (lp_a - lp_b) + 0.35 * sample) * (-t * 28.0).exp();
        }
        // Hat at 1.6 s: differenced (bright) noise, short.
        let hat_noise = lcg_noise(1_500, 7);
        let mut prev = 0.0_f32;
        for (i, &sample) in hat_noise.iter().enumerate() {
            let bright = sample - prev;
            prev = sample;
            let at = (1.6 * rate as f32) as usize + i;
            let t = i as f32 / rate as f32;
            mono[at] += 0.6 * bright * (-t * 90.0).exp();
        }
        let audio = AudioBuffer::new(rate, vec![mono]);
        let config = TranscriptionConfig::default();
        let cancel = AtomicBool::new(false);
        let notes = transcribe_drums(&audio, &config, &cancel, &|_| {}).unwrap();
        let near = |pitch: u8, secs: f64| {
            notes
                .iter()
                .any(|n| n.pitch == pitch && (n.start_secs - secs).abs() < 0.08)
        };
        assert!(near(36, 0.25), "kick (36) near 0.25s in {notes:?}");
        assert!(near(38, 1.0), "snare (38) near 1.0s in {notes:?}");
        assert!(near(42, 1.6), "hat (42) near 1.6s in {notes:?}");
        assert!(notes.iter().all(|n| n.velocity >= 40));
        // Batch 1 assigns fixed per-piece durations (closed hat is short).
        assert!(notes.iter().all(|n| n.duration_secs() >= 0.04));
        let kick = notes.iter().find(|n| n.pitch == 36).unwrap();
        assert!(
            kick.duration_secs() > 0.1,
            "kick duration {}",
            kick.duration_secs()
        );
    }

    #[test]
    fn spectral_transcriber_finds_sine_melody_pitches() {
        let rate = 22_050_u32;
        let mut mono = vec![0.0_f32; rate as usize]; // 1 s
        // A4 (69) for 0..0.4 s, C5 (72) for 0.5..0.9 s.
        for (i, sample) in mono.iter_mut().enumerate() {
            let t = i as f32 / rate as f32;
            *sample = if t < 0.4 {
                0.6 * (TAU * 440.0 * t).sin()
            } else if (0.5..0.9).contains(&t) {
                0.6 * (TAU * 523.25 * t).sin()
            } else {
                0.0
            };
        }
        let audio = AudioBuffer::new(rate, vec![mono]);
        let config = TranscriptionConfig {
            onset_threshold: 0.35,
            frame_threshold: 0.25,
            min_note_secs: 0.08,
        };
        let cancel = AtomicBool::new(false);
        let notes = SpectralMelodicTranscriber
            .transcribe_melodic(&audio, &config, &cancel, &|_| {})
            .unwrap();
        let pitches: Vec<u8> = notes.iter().map(|n| n.pitch).collect();
        assert!(pitches.contains(&69), "A4 transcribed, got {notes:?}");
        assert!(pitches.contains(&72), "C5 transcribed, got {notes:?}");
        // Nothing far from the melody: a broken spectrum (e.g. a wrong FFT
        // butterfly) still "finds" both pitches amid dozens of junk notes.
        assert!(
            pitches
                .iter()
                .all(|&p| p.abs_diff(69) <= 1 || p.abs_diff(72) <= 1),
            "only the melody (±1 semitone) is transcribed, got {pitches:?}"
        );
        let a4 = notes.iter().find(|n| n.pitch == 69).unwrap();
        assert!(a4.start_secs < 0.15, "A4 starts early: {}", a4.start_secs);
    }

    /// Windowing math must match upstream exactly; the old shared 512 hop
    /// stretched every note roughly 2x and duplicated window strips.
    #[cfg(feature = "onnx")]
    #[test]
    fn basic_pitch_window_constants_match_upstream() {
        use super::basic_pitch_impl::{HOP_SAMPLES, OVERLAP_SAMPLES, WINDOW_SAMPLES};
        assert_eq!(WINDOW_SAMPLES, 43_844);
        assert_eq!(OVERLAP_SAMPLES, 30 * 256);
        assert_eq!(HOP_SAMPLES, 43_844 - 7_680);
        assert_eq!(HOP_SAMPLES, 36_164);
    }

    /// Live-inference smoke test against the real Basic Pitch model
    /// (downloaded + checksum-verified into the cache dir on first run).
    /// Ignored by default because it needs the model/network once.
    #[cfg(feature = "onnx")]
    #[test]
    #[ignore = "requires the Basic Pitch ONNX model (downloaded on first use)"]
    fn basic_pitch_onnx_smoke_transcribes_a_tone() {
        let rate = 22_050_u32;
        let mono: Vec<f32> = (0..rate as usize)
            .map(|i| 0.6 * (TAU * 440.0 * i as f32 / rate as f32).sin())
            .collect();
        let audio = AudioBuffer::new(rate, vec![mono]);
        let config = TranscriptionConfig::default();
        let cancel = AtomicBool::new(false);
        let transcriber = super::basic_pitch_impl::BasicPitchTranscriber::new();
        let notes = transcriber
            .transcribe_melodic(&audio, &config, &cancel, &|_| {})
            .expect("basic pitch inference");
        let label = transcriber.effective_label();
        eprintln!("basic pitch label: {label}");
        // The spectral fallback also finds A4; only this label proves the
        // ONNX path actually ran.
        assert!(
            label.starts_with("Spotify Basic Pitch") && !label.contains("unavailable"),
            "expected the real Basic Pitch path, got: {label}"
        );
        let a4 = notes
            .iter()
            .find(|note| note.pitch == 69)
            .unwrap_or_else(|| panic!("expected A4 (69) from the model, got {notes:?}"));
        // A 1 s tone must produce a note inside the source length. The old
        // 512-hop bug stretched it to ~2.4 s.
        assert!(a4.start_secs < 0.2, "A4 starts at {}", a4.start_secs);
        assert!(
            a4.end_secs <= 1.05,
            "A4 ends at {} s for 1 s of audio",
            a4.end_secs
        );
        assert!(
            a4.duration_secs() <= 1.05,
            "A4 duration {} s for 1 s of audio",
            a4.duration_secs()
        );
    }

    #[test]
    fn drum_threshold_is_monotonic_and_ignores_a_steady_intro() {
        let rate = 22_050_u32;
        let frames = rate as usize * 2;
        // Kick at 0.4 s and 1.2 s on a bed of steady 220 Hz tone from t=0.
        let mut mono = vec![0.0_f32; frames];
        for (i, sample) in mono.iter_mut().enumerate() {
            let t = i as f32 / rate as f32;
            *sample += 0.2 * (TAU * 220.0 * t).sin();
            for at in [0.4_f32, 1.2] {
                let kick_t = t - at;
                if kick_t >= 0.0 {
                    *sample += 0.8 * (TAU * 55.0 * t).sin() * (-kick_t * 25.0).exp();
                }
            }
        }
        let audio = AudioBuffer::new(rate, vec![mono]);
        let cancel = AtomicBool::new(false);
        let low = TranscriptionConfig {
            onset_threshold: 0.1,
            ..TranscriptionConfig::default()
        };
        let high = TranscriptionConfig {
            onset_threshold: 0.9,
            ..TranscriptionConfig::default()
        };
        let low_notes = transcribe_drums(&audio, &low, &cancel, &|_| {}).unwrap();
        let high_notes = transcribe_drums(&audio, &high, &cancel, &|_| {}).unwrap();
        assert!(
            high_notes.len() <= low_notes.len(),
            "higher threshold must not add hits: {} vs {}",
            high_notes.len(),
            low_notes.len()
        );
        // Batch 1 keeps genuine beat-1 hits, so the stream-start block may
        // classify the steady tone; the intro after that must stay silent
        // until the first kick at 0.4 s.
        assert!(
            low_notes
                .iter()
                .all(|note| note.start_secs < 0.02 || note.start_secs > 0.05),
            "false hit on the intro: {low_notes:?}"
        );
        assert!(
            low_notes
                .iter()
                .any(|note| note.pitch == 36 && (note.start_secs - 0.4).abs() < 0.1),
            "kick still detected: {low_notes:?}"
        );
    }

    #[test]
    fn tempo_map_conversion_follows_tempo_changes() {
        // 1 beat at 120 BPM, then 1 beat at 60 BPM: the second beat starts at
        // tick 960 but at 1.5 s (0.5 + 1.0), not 1.0 s.
        let tempo = daw_core::TempoMap::new(
            120.0,
            &[daw_core::TempoPoint {
                tick: 960,
                bpm: 60.0,
            }],
        );
        let notes = vec![TranscribedNote {
            pitch: 60,
            velocity: 100,
            start_secs: 1.5,
            end_secs: 2.5,
            pitch_bend: None,
        }];
        let ticks = notes_to_midi_notes_with_tempo(&notes, &tempo, false);
        assert_eq!(
            ticks[0].2, 1_920,
            "1.5 s is beat 3: 0.5 s at 120 BPM then 1 s at 60 BPM"
        );
        assert_eq!(ticks[0].3, 960, "1 s at 60 BPM is one beat");
    }

    #[test]
    fn contour_bends_use_fractional_frame_times() {
        // Audit #7: deriving frames from `secs / frame_secs` ignored the
        // stitched frame_times, so long songs read bends from the wrong
        // (later) part of the contour.
        let frames = 300_usize;
        let mut contour = vec![0.0_f32; frames * 264];
        let note = TranscribedNote {
            pitch: 60,
            velocity: 100,
            start_secs: 2.0,
            end_secs: 2.1,
            pitch_bend: None,
        };
        let center = 60 * 3 + 1 + 15;
        for frame in 100..106 {
            contour[frame * 264 + center] = 1.0;
        }
        // 20 ms per frame instead of the nominal 10 ms.
        let times: Vec<f64> = (0..frames).map(|i| i as f64 * 0.02).collect();
        let events = extract_contour_pitch_bends(&[note], &contour, frames, 0.01, 0, Some(&times));
        assert!(!events.is_empty());
        for (secs, kind, value) in events {
            if kind == MidiControlKind::PitchBend && value != 0 {
                assert!(
                    (2.0..=2.1).contains(&secs),
                    "bend emitted at {secs}, outside the note (frame_times ignored)"
                );
            }
        }
    }

    #[test]
    fn drum_chunk_bounds_strip_one_second_per_interior_seam() {
        // Audit #15: interior seams kept overlap frames / duplicated hits.
        assert_eq!(drum_chunk_keep_range(0, 2_001, false), (0, 1_900));
        assert_eq!(drum_chunk_keep_range(793_800, 1_799, false), (100, 1_799));
        assert_eq!(drum_chunk_keep_range(793_800, 1_799, true), (100, 1_799));
    }

    #[test]
    fn empty_audio_transcribes_to_nothing() {
        let audio = AudioBuffer::new(22_050, vec![vec![0.0; 4_410]]);
        let cancel = AtomicBool::new(false);
        let config = TranscriptionConfig::default();
        assert!(
            transcribe_drums(&audio, &config, &cancel, &|_| {})
                .unwrap()
                .is_empty()
        );
        assert!(
            SpectralMelodicTranscriber
                .transcribe_melodic(&audio, &config, &cancel, &|_| {})
                .unwrap()
                .is_empty()
        );
    }
}
````

### FILE `crates/daw-engine/src/audio_to_midi/multi_instrument.rs` (735 lines, 28.1 KB)

````rust
use std::collections::BTreeMap;
#[cfg(feature = "onnx")]
use std::collections::HashMap;
use std::sync::atomic::AtomicBool;

use super::profile::InstrumentRole;
#[cfg(feature = "onnx")]
use super::profile::StemProfile;
use super::{AudioBuffer, Result, StemKind, StemTranscription, msg};
#[cfg(feature = "onnx")]
use super::{TranscribedNote, check_cancelled};

#[cfg(feature = "onnx")]
use super::ingest::resample_with_cancel;
#[cfg(feature = "onnx")]
use super::stems::{ensure_model, load_onnx_session};

pub const MUSCRIPTOR_COND_URL: &str =
    "https://huggingface.co/unifolia/muscriptor-small-onnx/resolve/main/muscriptor-small-cond.onnx";
pub const MUSCRIPTOR_COND_FILE: &str = "muscriptor-small-cond.onnx";
pub const MUSCRIPTOR_COND_SHA256: &str =
    "bfdd8edb30affe9f085cf145400cbd3b320822946468a42d88664d2cd1d91d6b";

pub const MUSCRIPTOR_LM_URL: &str =
    "https://huggingface.co/unifolia/muscriptor-small-onnx/resolve/main/muscriptor-small-lm.onnx";
pub const MUSCRIPTOR_LM_FILE: &str = "muscriptor-small-lm.onnx";
pub const MUSCRIPTOR_LM_SHA256: &str =
    "88231c3343ecb11f8e3cba4dbf22835e7398122425025a5c00c60e4dfd2e1c66";

// Exact MuScriptor MT3_FULL_PLUS 1393-token vocabulary layout:
//   0: PAD, 1: EOS, 2: UNK
//   3..=1003: SHIFT (0..=1000 in 10 ms steps)
//   1004..=1131: PITCH (0..=127)
//   1132: VELOCITY 0 (note-off), 1133: VELOCITY 1 (note-on)
//   1134: TIE (end of tie prologue)
//   1135..=1264: PROGRAM (0..=129; encoded key 128 = drums, 96 is a real melodic program)
//   1265..=1392: DRUM (0..=127, instantaneous GM percussion hit)
const TOK_EOS: i64 = 1;
const TOK_SHIFT_START: i64 = 3;
const TOK_SHIFT_END: i64 = 1_003;
const TOK_PITCH_START: i64 = 1_004;
const TOK_PITCH_END: i64 = 1_131;
const TOK_VEL_OFF: i64 = 1_132;
const TOK_VEL_ON: i64 = 1_133;
const TOK_TIE: i64 = 1_134;
const TOK_PROG_START: i64 = 1_135;
const TOK_PROG_END: i64 = 1_264;
const TOK_DRUM_START: i64 = 1_265;
const TOK_DRUM_END: i64 = 1_392;
#[cfg(feature = "onnx")]
const VOCAB_SIZE: usize = 1_393;

#[cfg(feature = "onnx")]
const MUSCRIPTOR_SAMPLE_RATE: u32 = 16_000;
const CHUNK_SECS: f64 = 5.0;
#[cfg(feature = "onnx")]
const CHUNK_SAMPLES: usize = 80_000;
#[cfg(feature = "onnx")]
const LEAD_IN_SECS: f64 = 0.2;
#[cfg(feature = "onnx")]
const LEAD_IN_SAMPLES: usize = 3_200;
#[cfg(feature = "onnx")]
const MAX_TOKENS_PER_CHUNK: usize = 2000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TrackKey {
    pub is_drum: bool,
    pub program: u8,
}

#[derive(Debug, Clone)]
pub struct DecodedNote {
    pub track: TrackKey,
    pub pitch: u8,
    pub start_secs: f64,
    pub end_secs: f64,
}

/// MuScriptor output: one track per detected instrument, plus the chunks
/// whose generation hit the token budget before end-of-sequence.
#[derive(Debug, Default)]
pub struct MultiInstrumentOutput {
    pub tracks: Vec<StemTranscription>,
    /// `(start_secs, end_secs)` of every chunk cut off by the token budget
    /// (song time, lead-in removed). Notes there are incomplete.
    pub truncated_chunks: Vec<(f64, f64)>,
}

/// Greedy autoregressive generation: feeds `first` to `next_token`, then
/// each produced token, until end-of-sequence or `max_tokens` body tokens.
/// Returns the body tokens and whether EOS was actually reached — `false`
/// means the budget ran out mid-sequence (a dense passage) and the chunk's
/// transcription is incomplete, which the caller must report rather than
/// pass off as a full result.
#[cfg_attr(not(feature = "onnx"), allow(dead_code))]
pub(crate) fn generate_until_eos(
    first: Vec<i64>,
    max_tokens: usize,
    mut next_token: impl FnMut(&[i64]) -> Result<i64>,
) -> Result<(Vec<i64>, bool)> {
    let mut body = Vec::new();
    let mut step = first;
    for _ in 0..max_tokens {
        let token = next_token(&step)?;
        if token == TOK_EOS {
            return Ok((body, true));
        }
        body.push(token);
        step = vec![token];
    }
    Ok((body, false))
}

/// User-facing warning for chunks cut off by the token budget, or `None`.
#[must_use]
pub fn token_budget_warning(truncated: &[(f64, f64)]) -> Option<String> {
    let (first, last) = (truncated.first()?, truncated.last()?);
    let fmt = |secs: f64| {
        let secs = secs.max(0.0);
        format!("{}:{:04.1}", (secs / 60.0).floor() as u64, secs % 60.0)
    };
    Some(format!(
        "MuScriptor hit its note budget in {} dense section(s) between {} and {}; notes \
         there may be missing. Try the 6-stem engine for very dense arrangements.",
        truncated.len(),
        fmt(first.0),
        fmt(last.1)
    ))
}

/// Maps a General MIDI program (0..=127) + drum flag to OverDAW's `StemKind` and best `InstrumentRole`.
#[must_use]
pub fn classify_gm_program(program: u8, is_drum: bool) -> (StemKind, InstrumentRole, String) {
    if is_drum {
        return (
            StemKind::Drums,
            InstrumentRole::AcousticKit,
            "Drums".to_owned(),
        );
    }
    let name = daw_plugins::GM_PROGRAM_NAMES
        .get(usize::from(program))
        .copied()
        .unwrap_or("Instrument")
        .to_owned();
    let (kind, role) = match program {
        0..=1 => (StemKind::Piano, InstrumentRole::AcousticPiano),
        2..=5 => (StemKind::Piano, InstrumentRole::ElectricPiano),
        6..=15 => (StemKind::Piano, InstrumentRole::BrightKeys),
        16..=23 => (StemKind::Other, InstrumentRole::OrganBrass),
        24..=25 => (StemKind::Guitar, InstrumentRole::AcousticGuitar),
        26..=28 => (StemKind::Guitar, InstrumentRole::CleanElectricGuitar),
        29..=31 => (StemKind::Guitar, InstrumentRole::DistortedGuitar),
        32..=37 => (StemKind::Bass, InstrumentRole::WarmElectricBass),
        38 => (StemKind::Bass, InstrumentRole::Sub808Bass),
        39 => (StemKind::Bass, InstrumentRole::SynthBass),
        // MT3 group representatives (violin/viola/cello/harp/ensemble...)
        40..=43 | 46..=50 => (StemKind::Other, InstrumentRole::StringsPad),
        44..=45 => (StemKind::Other, InstrumentRole::StringsPad),
        51 => (StemKind::Other, InstrumentRole::StringsPad),
        52..=54 => (StemKind::Vocals, InstrumentRole::LeadVocal),
        55..=79 => (StemKind::Other, InstrumentRole::OrganBrass),
        80..=87 => (StemKind::Other, InstrumentRole::SynthLead),
        88..=95 => (StemKind::Other, InstrumentRole::StringsPad),
        _ => (StemKind::Other, InstrumentRole::SynthPluck),
    };
    (kind, role, name)
}

/// Encodes still-sounding `(program, pitch)` notes as a MuScriptor tie prologue `[prog, pitch..., TIE]`.
#[must_use]
pub fn build_tie_prologue(active: &BTreeMap<(u8, u8), f64>) -> Vec<i64> {
    let mut tokens = Vec::with_capacity(active.len() * 2 + 1);
    let mut current_prog: Option<u8> = None;
    for &(program, pitch) in active.keys() {
        if current_prog != Some(program) {
            tokens.push(TOK_PROG_START + i64::from(program));
            current_prog = Some(program);
        }
        tokens.push(TOK_PITCH_START + i64::from(pitch));
    }
    tokens.push(TOK_TIE);
    tokens
}

/// Decodes one 5-second chunk's body token stream, maintaining active notes across chunk boundaries.
pub fn decode_chunk_body(
    body_tokens: &[i64],
    chunk_start_secs: f64,
    active: &mut BTreeMap<(u8, u8), f64>,
    finished: &mut Vec<DecodedNote>,
) {
    let mut local_secs = 0.0_f64;
    // Reference OpenNoteTracker semantics: registers start unset per chunk
    // and pitches are ignored unless both program and velocity are set.
    let mut program: Option<u8> = None;
    let mut vel_on: Option<bool> = None;

    for &tok in body_tokens {
        if tok == TOK_EOS {
            break;
        }
        match tok {
            TOK_SHIFT_START..=TOK_SHIFT_END => {
                let t = (tok - TOK_SHIFT_START) as f64 * 0.01;
                if t > 0.0 {
                    local_secs = t;
                }
            }
            TOK_PROG_START..=TOK_PROG_END => {
                let raw = (tok - TOK_PROG_START) as u32;
                // Keep the upstream encoding as the active key: 128 is
                // the DRUM_PROGRAM sentinel and must round-trip through
                // the tie prologue unchanged, while a real GM program 96
                // ("FX 1 (rain)") stays melodic. 129 clamps into 127 only
                // via the range cap below (masked upstream ideally).
                program = Some(if raw == 128 { 128 } else { raw.min(127) as u8 });
            }
            TOK_VEL_OFF => vel_on = Some(false),
            TOK_VEL_ON => vel_on = Some(true),
            TOK_TIE => {
                program = None;
                vel_on = None;
            }
            TOK_PITCH_START..=TOK_PITCH_END => {
                // Events at/after the chunk window belong to the next chunk
                // (reference drops t >= next_seek_time; clamping duplicated
                // them at the seam).
                if local_secs >= CHUNK_SECS {
                    continue;
                }
                let (Some(prog), Some(on)) = (program, vel_on) else {
                    continue;
                };
                let pitch = (tok - TOK_PITCH_START) as u8;
                let now = chunk_start_secs + local_secs;
                let is_drum = prog == 128;
                let track_program = if is_drum { 0 } else { prog };
                if on {
                    if let Some(prev_start) = active.insert((prog, pitch), now)
                        && now > prev_start + 0.01
                    {
                        finished.push(DecodedNote {
                            track: TrackKey {
                                is_drum,
                                program: track_program,
                            },
                            pitch,
                            start_secs: prev_start,
                            end_secs: now,
                        });
                    }
                } else if let Some(start) = active.remove(&(prog, pitch))
                    && now > start + 0.01
                {
                    finished.push(DecodedNote {
                        track: TrackKey {
                            is_drum,
                            program: track_program,
                        },
                        pitch,
                        start_secs: start,
                        end_secs: now,
                    });
                }
            }
            TOK_DRUM_START..=TOK_DRUM_END => {
                if local_secs >= CHUNK_SECS {
                    continue;
                }
                let pitch = (tok - TOK_DRUM_START) as u8;
                let now = chunk_start_secs + local_secs;
                finished.push(DecodedNote {
                    track: TrackKey {
                        is_drum: true,
                        program: 0,
                    },
                    pitch,
                    start_secs: now,
                    end_secs: now + 0.12,
                });
            }
            _ => {}
        }
    }
}

/// Estimates natural MIDI velocity (45..=118) for each decoded note from the full-mix RMS
/// energy in a 40 ms window around the note's onset (since MuScriptor outputs binary velocity).
#[cfg(feature = "onnx")]
fn note_window_rms(mono: &[f32], sr: f64, note: &TranscribedNote) -> f32 {
    if mono.is_empty() {
        return 0.0;
    }
    let win = (0.04 * sr).round() as usize;
    let start = ((note.start_secs * sr).round() as usize).min(mono.len() - 1);
    let end = (start + win).min(mono.len());
    let slice = &mono[start..end];
    (slice.iter().map(|s| s * s).sum::<f32>() / slice.len().max(1) as f32).sqrt()
}

/// Scales velocities against a GLOBAL peak (computed across all tracks),
/// so cross-track dynamics survive — per-track peaks made every
/// instrument's loudest note 118 regardless of its real level.
#[cfg(feature = "onnx")]
fn estimate_note_velocities(mono: &[f32], sr: f64, notes: &mut [TranscribedNote], peak_rms: f32) {
    if mono.is_empty() || notes.is_empty() {
        return;
    }
    let peak_rms = peak_rms.max(1e-6);
    for note in notes.iter_mut() {
        let rms = note_window_rms(mono, sr, note);
        let norm = (rms / peak_rms).sqrt().clamp(0.0, 1.0);
        note.velocity = (48.0 + 70.0 * norm).round().clamp(1.0, 127.0) as u8;
    }
}

/// Runs MuScriptor Small ONNX multi-instrument transcription on the full mix, returning one
/// `StemTranscription` per detected GM instrument program + drums.
pub fn transcribe_multi_instrument(
    audio: &AudioBuffer,
    cancel: &AtomicBool,
    progress: &dyn Fn(f32),
) -> Result<MultiInstrumentOutput> {
    #[cfg(not(feature = "onnx"))]
    {
        let _ = (audio, cancel, progress);
        Err(msg(
            "MuScriptor multi-instrument mode requires an ONNX build \
             (cargo run -p daw-ui --release --features onnx)",
        ))
    }
    #[cfg(feature = "onnx")]
    {
        transcribe_muscriptor_onnx(audio, cancel, progress)
    }
}

#[cfg(feature = "onnx")]
fn transcribe_muscriptor_onnx(
    audio: &AudioBuffer,
    cancel: &AtomicBool,
    progress: &dyn Fn(f32),
) -> Result<MultiInstrumentOutput> {
    check_cancelled(cancel)?;
    let cond_path = ensure_model(
        MUSCRIPTOR_COND_FILE,
        MUSCRIPTOR_COND_URL,
        Some("OVERDAW_MUSCRIPTOR_COND_URL"),
        if std::env::var("OVERDAW_MUSCRIPTOR_COND_URL")
            .ok()
            .is_none_or(|value| value.trim().is_empty())
        {
            Some(MUSCRIPTOR_COND_SHA256)
        } else {
            None
        },
        cancel,
        &|f| progress(f * 0.05),
    )?;
    let lm_path = ensure_model(
        MUSCRIPTOR_LM_FILE,
        MUSCRIPTOR_LM_URL,
        Some("OVERDAW_MUSCRIPTOR_LM_URL"),
        if std::env::var("OVERDAW_MUSCRIPTOR_LM_URL")
            .ok()
            .is_none_or(|value| value.trim().is_empty())
        {
            Some(MUSCRIPTOR_LM_SHA256)
        } else {
            None
        },
        cancel,
        &|f| progress(0.05 + f * 0.25),
    )?;

    let mut cond_session = load_onnx_session(&cond_path)?;
    let mut lm_session = load_onnx_session(&lm_path)?;

    // Resample to 16 kHz mono + prepend 0.2 s lead-in silence so beat-1 notes aren't lost.
    let resampled = resample_with_cancel(audio, MUSCRIPTOR_SAMPLE_RATE, 1, Some(cancel))?;
    let raw_mono = &resampled.channels[0];
    let mut signal = vec![0.0_f32; LEAD_IN_SAMPLES + raw_mono.len()];
    signal[LEAD_IN_SAMPLES..].copy_from_slice(raw_mono);

    let total_chunks = signal.len().div_ceil(CHUNK_SAMPLES).max(1);
    let mut active: BTreeMap<(u8, u8), f64> = BTreeMap::new();
    let mut decoded: Vec<DecodedNote> = Vec::new();
    let mut truncated_chunks: Vec<(f64, f64)> = Vec::new();

    for chunk_idx in 0..total_chunks {
        check_cancelled(cancel)?;
        let start_sample = chunk_idx * CHUNK_SAMPLES;
        let end_sample = (start_sample + CHUNK_SAMPLES).min(signal.len());
        let chunk_start_secs = start_sample as f64 / f64::from(MUSCRIPTOR_SAMPLE_RATE);

        let mut chunk_audio = vec![0.0_f32; CHUNK_SAMPLES];
        let copy_len = end_sample - start_sample;
        chunk_audio[..copy_len].copy_from_slice(&signal[start_sample..end_sample]);

        // Skip silent chunks cleanly (closing any lingering tied notes).
        let rms = (chunk_audio[..copy_len].iter().map(|s| s * s).sum::<f32>()
            / copy_len.max(1) as f32)
            .sqrt();
        if rms < 1e-3 {
            for ((program, pitch), start) in std::mem::take(&mut active) {
                if chunk_start_secs > start + 0.01 {
                    decoded.push(DecodedNote {
                        track: TrackKey {
                            is_drum: program == 128,
                            program: if program == 128 { 0 } else { program },
                        },
                        pitch,
                        start_secs: start,
                        end_secs: chunk_start_secs,
                    });
                }
            }
            progress(0.30 + 0.70 * (chunk_idx + 1) as f32 / total_chunks as f32);
            continue;
        }

        // 1. Conditioner: audio [1, 80000] + instrument [1, 1] + dataset [1, 1] -> prefix [1, P, 768]
        let audio_t = ort::value::TensorRef::from_array_view((
            vec![1_i64, CHUNK_SAMPLES as i64],
            chunk_audio.as_slice(),
        ))
        .map_err(|e| msg(format!("MuScriptor audio tensor failed: {e}")))?;
        let inst_arr = [1_i64]; // 1 = unconditional (all 35 instrument groups + drums)
        let inst_t = ort::value::TensorRef::from_array_view((vec![1_i64, 1], inst_arr.as_slice()))
            .map_err(|e| msg(format!("MuScriptor instrument tensor failed: {e}")))?;
        let ds_arr = [1_i64];
        let ds_t = ort::value::TensorRef::from_array_view((vec![1_i64, 1], ds_arr.as_slice()))
            .map_err(|e| msg(format!("MuScriptor dataset tensor failed: {e}")))?;

        let cond_out = cond_session
            .run(ort::inputs![
                "audio" => audio_t,
                "instrument" => inst_t,
                "dataset" => ds_t,
            ])
            .map_err(|e| msg(format!("MuScriptor conditioner failed: {e}")))?;
        let (prefix_shape, prefix_data) = cond_out[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| msg(format!("MuScriptor prefix extract failed: {e}")))?;
        let prefix_dims: Vec<i64> = prefix_shape.iter().copied().collect();
        let prefix_vec = prefix_data.to_vec();

        // 2. LM Prefill with tie prologue + greedy KV-cache decode loop.
        let prologue = build_tie_prologue(&active);
        let mut past_k_dims = vec![14_i64, 1, 0, 12, 64];
        let mut past_v_dims = vec![14_i64, 1, 0, 12, 64];
        let mut past_k: Vec<f32> = Vec::new();
        let mut past_v: Vec<f32> = Vec::new();

        // The reference generator always seeds position 0 with BOS (1393).
        let first_tokens: Vec<i64> = std::iter::once(1393).chain(prologue).collect();
        let mut first_step = true;

        let (body_tokens, reached_eos) =
            generate_until_eos(first_tokens, MAX_TOKENS_PER_CHUNK, |step_tokens| {
                check_cancelled(cancel)?;
                let tok_t = ort::value::TensorRef::from_array_view((
                    vec![1_i64, step_tokens.len() as i64],
                    step_tokens,
                ))
                .map_err(|e| msg(format!("MuScriptor token tensor failed: {e}")))?;

                let empty_prefix: [f32; 0] = [];
                let (p_shape, p_slice): (Vec<i64>, &[f32]) = if first_step {
                    (prefix_dims.clone(), prefix_vec.as_slice())
                } else {
                    (vec![1, 0, 768], &empty_prefix)
                };
                let prefix_t = ort::value::TensorRef::from_array_view((p_shape, p_slice))
                    .map_err(|e| msg(format!("MuScriptor prefix tensor failed: {e}")))?;
                let pk_t = ort::value::TensorRef::from_array_view((
                    past_k_dims.clone(),
                    past_k.as_slice(),
                ))
                .map_err(|e| msg(format!("MuScriptor past_k tensor failed: {e}")))?;
                let pv_t = ort::value::TensorRef::from_array_view((
                    past_v_dims.clone(),
                    past_v.as_slice(),
                ))
                .map_err(|e| msg(format!("MuScriptor past_v tensor failed: {e}")))?;

                let lm_out = lm_session
                    .run(ort::inputs![
                        "tokens" => tok_t,
                        "prefix" => prefix_t,
                        "past_k" => pk_t,
                        "past_v" => pv_t,
                    ])
                    .map_err(|e| msg(format!("MuScriptor LM step failed: {e}")))?;

                let (_, logits) = lm_out[0]
                    .try_extract_tensor::<f32>()
                    .map_err(|e| msg(format!("MuScriptor logits extract failed: {e}")))?;
                // Take the last row of logits (handles both [1, 1393] and [1, S, 1393]).
                let tail_start = logits.len().saturating_sub(VOCAB_SIZE);
                let next_tok = logits[tail_start..]
                    .iter()
                    .enumerate()
                    .max_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal))
                    .map_or(TOK_EOS, |(idx, _)| idx as i64);
                if next_tok == TOK_EOS {
                    return Ok(next_tok);
                }

                let (nk_shape, nk_data) = lm_out[1]
                    .try_extract_tensor::<f32>()
                    .map_err(|e| msg(format!("MuScriptor present_k failed: {e}")))?;
                let (nv_shape, nv_data) = lm_out[2]
                    .try_extract_tensor::<f32>()
                    .map_err(|e| msg(format!("MuScriptor present_v failed: {e}")))?;
                past_k_dims = nk_shape.iter().copied().collect();
                past_v_dims = nv_shape.iter().copied().collect();
                past_k = nk_data.to_vec();
                past_v = nv_data.to_vec();
                first_step = false;
                Ok(next_tok)
            })?;
        if !reached_eos {
            let end_secs = end_sample as f64 / f64::from(MUSCRIPTOR_SAMPLE_RATE);
            truncated_chunks.push((
                (chunk_start_secs - LEAD_IN_SECS).max(0.0),
                (end_secs - LEAD_IN_SECS).max(0.0),
            ));
        }

        decode_chunk_body(&body_tokens, chunk_start_secs, &mut active, &mut decoded);
        progress(0.30 + 0.70 * (chunk_idx + 1) as f32 / total_chunks as f32);
    }

    // Flush any notes still active at song end.
    let end_secs = signal.len() as f64 / f64::from(MUSCRIPTOR_SAMPLE_RATE);
    for ((program, pitch), start) in active {
        if end_secs > start + 0.01 {
            decoded.push(DecodedNote {
                track: TrackKey {
                    is_drum: program == 128,
                    program: if program == 128 { 0 } else { program },
                },
                pitch,
                start_secs: start,
                end_secs,
            });
        }
    }

    // Remove the 0.2 s lead-in offset and group notes by `(is_drum, gm_program)`.
    let mut by_track: HashMap<TrackKey, Vec<TranscribedNote>> = HashMap::new();
    for note in decoded {
        let start = (note.start_secs - LEAD_IN_SECS).max(0.0);
        let end = (note.end_secs - LEAD_IN_SECS).max(start + 0.03);
        by_track
            .entry(note.track)
            .or_default()
            .push(TranscribedNote {
                pitch: note.pitch.min(127),
                velocity: 96,
                start_secs: start,
                end_secs: end,
                pitch_bend: None,
            });
    }

    let mono = audio.mono();
    let sr = f64::from(audio.sample_rate.max(1));
    let global_peak_rms = by_track
        .values()
        .flat_map(|ns| ns.iter())
        .map(|n| note_window_rms(&mono, sr, n))
        .fold(0.0_f32, f32::max);
    let mut keys: Vec<TrackKey> = by_track.keys().copied().collect();
    keys.sort_by_key(|k| (!k.is_drum, k.program));

    let mut tracks = Vec::with_capacity(keys.len());
    for key in keys {
        let Some(mut notes) = by_track.remove(&key) else {
            continue;
        };
        if notes.is_empty() {
            continue;
        }
        estimate_note_velocities(&mono, sr, &mut notes, global_peak_rms);
        let (kind, role, name) = classify_gm_program(key.program, key.is_drum);
        let profile = StemProfile::from_notes(&notes);
        tracks.push(StemTranscription {
            kind,
            name,
            role,
            gm_program: key.program,
            is_drum: key.is_drum,
            profile,
            notes,
            control_events: Vec::new(),
            audio_stem_path: None,
            extracted_drum_kit: None,
        });
    }
    Ok(MultiInstrumentOutput {
        tracks,
        truncated_chunks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_chunk_body_tracks_program_pitch_and_velocity_tokens() {
        let mut active = BTreeMap::new();
        let mut finished = Vec::new();
        // Program 0, velocity-on, pitch 60 at t=0, shift +1.00 s, velocity-off, pitch 60.
        let body = [
            TOK_PROG_START,
            TOK_VEL_ON,
            TOK_PITCH_START + 60,
            TOK_SHIFT_START + 100,
            TOK_VEL_OFF,
            TOK_PITCH_START + 60,
        ];
        decode_chunk_body(&body, 5.0, &mut active, &mut finished);
        assert_eq!(finished.len(), 1);
        assert_eq!(finished[0].pitch, 60);
        assert_eq!(finished[0].start_secs, 5.0);
        assert!((finished[0].end_secs - 6.0).abs() < 1e-9);
        assert!(!finished[0].track.is_drum);
        assert!(active.is_empty());
    }

    #[test]
    fn tie_prologue_groups_pitches_by_program() {
        let mut active = BTreeMap::new();
        active.insert((0_u8, 60_u8), 0.0);
        active.insert((0_u8, 64_u8), 0.1);
        active.insert((38_u8, 36_u8), 0.2);
        let prologue = build_tie_prologue(&active);
        assert_eq!(
            prologue,
            vec![
                TOK_PROG_START,
                TOK_PITCH_START + 60,
                TOK_PITCH_START + 64,
                TOK_PROG_START + 38,
                TOK_PITCH_START + 36,
                TOK_TIE,
            ]
        );
    }

    #[test]
    fn classify_gm_program_maps_common_programs() {
        let (kind, role, _) = classify_gm_program(0, false);
        assert_eq!(kind, StemKind::Piano);
        assert_eq!(role, InstrumentRole::AcousticPiano);
        let (kind, role, _) = classify_gm_program(38, false);
        assert_eq!(kind, StemKind::Bass);
        assert_eq!(role, InstrumentRole::Sub808Bass);
        let (kind, _, _) = classify_gm_program(0, true);
        assert_eq!(kind, StemKind::Drums);
        let (kind, _, name) = classify_gm_program(96, true);
        assert_eq!(kind, StemKind::Drums);
        assert_eq!(name, "Drums");
        // Program 96 without the drum flag is GM "FX 1 (rain)", melodic.
        let (kind, _, _) = classify_gm_program(96, false);
        assert_ne!(kind, StemKind::Drums);
    }

    #[test]
    fn drum_program_token_decodes_as_drums_and_ties_as_128() {
        // Encoded drum key 128 must round-trip through the tie prologue
        // as token 1263, and decode to a drum track at program 0.
        let mut active = BTreeMap::new();
        active.insert((128_u8, 36_u8), 0.0);
        let prologue = build_tie_prologue(&active);
        assert_eq!(prologue[0], TOK_PROG_START + 128);
        assert_eq!(prologue[0], 1263);

        let mut active = BTreeMap::new();
        let mut finished = Vec::new();
        let body = [
            TOK_PROG_START + 128,
            TOK_VEL_ON,
            TOK_PITCH_START + 36,
            TOK_SHIFT_START + 50,
            TOK_VEL_OFF,
            TOK_PITCH_START + 36,
        ];
        decode_chunk_body(&body, 0.0, &mut active, &mut finished);
        assert_eq!(finished.len(), 1);
        assert!(finished[0].track.is_drum);
        assert_eq!(finished[0].track.program, 0);
    }

    #[test]
    fn generation_reports_whether_eos_was_reached() {
        // Model emits 3 body tokens then EOS: complete.
        let mut script = vec![10_i64, 11, 12, TOK_EOS].into_iter();
        let (body, eos) =
            generate_until_eos(vec![1393], 100, |_| Ok(script.next().unwrap())).unwrap();
        assert_eq!(body, vec![10, 11, 12]);
        assert!(eos);
        // A dense chunk that never emits EOS exhausts the budget: flagged.
        let mut fed = Vec::new();
        let (body, eos) = generate_until_eos(vec![1393, 7], 5, |step| {
            fed.push(step.to_vec());
            Ok(42)
        })
        .unwrap();
        assert_eq!(body.len(), 5);
        assert!(
            !eos,
            "budget exhaustion must not look like a finished chunk"
        );
        assert_eq!(fed[0], vec![1393, 7], "prologue fed first");
        assert_eq!(fed[1], vec![42], "then one token at a time");
        // Errors (e.g. cancellation) propagate.
        assert!(generate_until_eos(vec![1], 5, |_| Err(msg("stop"))).is_err());
    }

    #[test]
    fn budget_warning_names_the_affected_span() {
        assert_eq!(token_budget_warning(&[]), None);
        let warning = token_budget_warning(&[(64.8, 69.8), (125.0, 130.0)]).unwrap();
        assert!(warning.contains("2 dense section(s)"), "{warning}");
        assert!(
            warning.contains("1:04.8") && warning.contains("2:10.0"),
            "{warning}"
        );
    }
}
````

### FILE `crates/daw-engine/src/audio_to_midi/drum_kit.rs` (340 lines, 10.4 KB)

````rust
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use daw_core::ClapPluginConfig;
use daw_plugins::{DrumPadMeta, RACK_BASE_KEY};

use crate::audio_input::write_recording_wav;
use crate::clap_host::BUILTIN_BUNDLE_PATH;
use crate::sample_refs::{SampleRef, set_pad_sample_ref};

use super::{AudioBuffer, TranscribedNote};

#[derive(Debug, Clone)]
pub struct ExtractedDrumKit {
    pub plugin_config: ClapPluginConfig,
    pub remapped_notes: Vec<TranscribedNote>,
    pub pad_count: usize,
}

struct PadSpec {
    pad_index: usize,
    name: &'static str,
    gm_pitches: &'static [u8],
    slice_secs: f64,
    choke_group: u8,
}

const PAD_SPECS: &[PadSpec] = &[
    PadSpec {
        pad_index: 0,
        name: "Kick",
        gm_pitches: &[35, 36],
        slice_secs: 0.32,
        choke_group: 0,
    },
    PadSpec {
        pad_index: 1,
        name: "Rim",
        gm_pitches: &[37],
        slice_secs: 0.16,
        choke_group: 0,
    },
    PadSpec {
        pad_index: 2,
        name: "Snare",
        gm_pitches: &[38, 40],
        slice_secs: 0.34,
        choke_group: 0,
    },
    PadSpec {
        pad_index: 3,
        name: "Clap",
        gm_pitches: &[39],
        slice_secs: 0.28,
        choke_group: 0,
    },
    PadSpec {
        pad_index: 4,
        name: "Low Tom",
        gm_pitches: &[41, 43],
        slice_secs: 0.45,
        choke_group: 0,
    },
    PadSpec {
        pad_index: 5,
        name: "Mid Tom",
        gm_pitches: &[45, 47],
        slice_secs: 0.40,
        choke_group: 0,
    },
    PadSpec {
        pad_index: 6,
        name: "Closed Hat",
        gm_pitches: &[42, 44],
        slice_secs: 0.14,
        choke_group: 1,
    },
    PadSpec {
        pad_index: 7,
        name: "High Tom",
        gm_pitches: &[48, 50],
        slice_secs: 0.36,
        choke_group: 0,
    },
    PadSpec {
        pad_index: 8,
        name: "Ride",
        gm_pitches: &[51, 59],
        slice_secs: 0.70,
        choke_group: 0,
    },
    PadSpec {
        pad_index: 9,
        name: "Bell",
        gm_pitches: &[53, 56],
        slice_secs: 0.45,
        choke_group: 0,
    },
    PadSpec {
        pad_index: 10,
        name: "Open Hat",
        gm_pitches: &[46],
        slice_secs: 0.55,
        choke_group: 1,
    },
    PadSpec {
        pad_index: 11,
        name: "Crash",
        gm_pitches: &[49, 52, 55, 57],
        slice_secs: 0.90,
        choke_group: 0,
    },
    PadSpec {
        pad_index: 12,
        name: "Clave",
        gm_pitches: &[75],
        slice_secs: 0.18,
        choke_group: 0,
    },
];

/// Samples the cleanest isolated hits from `drum_audio` into WAV one-shots
/// (in a new folder under `kit_root`, normally import staging space) and
/// builds an `OverDAW Drum Rack` configuration + pad-remapped MIDI notes.
#[must_use]
pub fn extract_song_drum_kit(
    kit_root: &Path,
    title: &str,
    drum_audio: &AudioBuffer,
    drum_notes: &[TranscribedNote],
    cancel: &std::sync::atomic::AtomicBool,
) -> Option<ExtractedDrumKit> {
    let frames = drum_audio.frames();
    let sr = drum_audio.sample_rate;
    if frames < 2048 || sr == 0 || drum_notes.is_empty() {
        return None;
    }

    let safe: String = title
        .chars()
        .take(28)
        .map(|c| {
            if c.is_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let kit_dir: PathBuf = kit_root.join(format!("{}-{stamp}", safe.trim_matches('_')));
    std::fs::create_dir_all(&kit_dir).ok()?;

    let left = &drum_audio.channels[0];
    let right = drum_audio.channels.get(1).unwrap_or(left);

    // One sorted time axis for every hit: nearest-neighbour and "next onset"
    // queries are binary searches instead of full scans (the old score
    // closure was O(N) per comparison, i.e. O(N^2) per pad on a dense song).
    let mut all_times: Vec<f64> = drum_notes.iter().map(|note| note.start_secs).collect();
    all_times.sort_by(f64::total_cmp);
    let nearest = |times: &[f64], at: f64| -> Option<f64> {
        let index = times.partition_point(|&t| t < at);
        let before = index.checked_sub(1).map(|i| at - times[i]);
        let after = times.get(index).map(|&t| t - at);
        match (before, after) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    };

    let mut state_blob = daw_plugins::preset_state(daw_plugins::DRUM_RACK_ID, &[])?;
    let mut pitch_to_pad: HashMap<u8, u8> = HashMap::new();
    let mut pad_count = 0_usize;

    for spec in PAD_SPECS {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return None;
        }
        let mut same_times: Vec<f64> = Vec::new();
        let mut other_times: Vec<f64> = Vec::new();
        let mut candidates: Vec<&TranscribedNote> = Vec::new();
        for note in drum_notes {
            if spec.gm_pitches.contains(&note.pitch) {
                same_times.push(note.start_secs);
                candidates.push(note);
            } else {
                other_times.push(note.start_secs);
            }
        }
        if candidates.is_empty() {
            continue;
        }
        same_times.sort_by(f64::total_cmp);
        other_times.sort_by(f64::total_cmp);

        // Score every candidate exactly once: isolation from other pieces,
        // then room before the next hit on the same pad, scaled by velocity.
        let mut best: Option<(f64, &TranscribedNote)> = None;
        for &note in &candidates {
            let nearest_other = nearest(&other_times, note.start_secs).unwrap_or(1.0);
            let next_same = same_times
                .get(same_times.partition_point(|&t| t <= note.start_secs + 0.02))
                .map_or(spec.slice_secs, |&t| t - note.start_secs)
                .min(spec.slice_secs);
            let isolation = nearest_other.min(0.25) * 4.0;
            let headroom = (next_same / spec.slice_secs).min(1.0);
            let score = f64::from(note.velocity) * (0.4 + 0.6 * isolation) * (0.5 + 0.5 * headroom);
            if best.is_none_or(|(best_score, _)| score > best_score) {
                best = Some((score, note));
            }
        }
        let hit = best?.1;
        let pre_frames = (0.004 * f64::from(sr)).round() as usize;
        let center = (hit.start_secs * f64::from(sr)).round() as usize;
        let start = center.saturating_sub(pre_frames).min(frames - 1);

        // Trim slice before the next onset on any piece so bleed stays minimal.
        let next_any = all_times
            .get(all_times.partition_point(|&t| t <= hit.start_secs + 0.045))
            .map_or(spec.slice_secs, |&t| t - hit.start_secs)
            .min(spec.slice_secs);
        let slice_len = ((next_any * f64::from(sr)).round() as usize)
            .clamp((0.06 * f64::from(sr)) as usize, daw_plugins::MAX_PAD_FRAMES)
            .min(frames - start);
        if slice_len < 64 {
            continue;
        }

        let peak = left[start..start + slice_len]
            .iter()
            .chain(&right[start..start + slice_len])
            .fold(0.0_f32, |acc, &s| acc.max(s.abs()));
        if peak < 1e-4 {
            continue;
        }
        let norm = (0.89 / peak).min(6.0);
        let fade_in = (0.002 * f64::from(sr)).round().max(1.0) as usize;
        let fade_out = (slice_len / 5)
            .max((0.015 * f64::from(sr)) as usize)
            .min(slice_len);

        let mut interleaved = Vec::with_capacity(slice_len * 2);
        for i in 0..slice_len {
            let env_in = if i < fade_in {
                i as f32 / fade_in as f32
            } else {
                1.0
            };
            let env_out = if slice_len - i <= fade_out {
                (slice_len - i) as f32 / fade_out as f32
            } else {
                1.0
            };
            let g = norm * env_in * env_out;
            interleaved.push((left[start + i] * g).clamp(-1.0, 1.0));
            interleaved.push((right[start + i] * g).clamp(-1.0, 1.0));
        }

        let wav_path = kit_dir.join(format!(
            "{:02}-{}.wav",
            spec.pad_index + 1,
            spec.name.replace(' ', "_")
        ));
        if write_recording_wav(&wav_path, sr, &interleaved).is_err() {
            continue;
        }

        let meta = DrumPadMeta {
            name: spec.name.to_owned(),
            one_shot: true,
            choke_group: spec.choke_group,
            sample_rate: sr,
            frame_count: slice_len as u32,
            ..Default::default()
        };
        let sample_ref = SampleRef {
            path: wav_path.to_string_lossy().into_owned(),
            start_frame: 0,
            frames: slice_len as u32,
        };
        state_blob = set_pad_sample_ref(&state_blob, spec.pad_index, &meta, sample_ref);
        for &p in spec.gm_pitches {
            pitch_to_pad.insert(p, RACK_BASE_KEY + spec.pad_index as u8);
        }
        pad_count += 1;
    }

    if pad_count == 0 {
        return None;
    }

    let remapped_notes: Vec<TranscribedNote> = drum_notes
        .iter()
        .filter_map(|note| {
            let key = pitch_to_pad.get(&note.pitch).copied()?;
            Some(TranscribedNote {
                pitch: key,
                ..*note
            })
        })
        .collect();

    Some(ExtractedDrumKit {
        plugin_config: ClapPluginConfig {
            bundle_path: BUILTIN_BUNDLE_PATH.to_owned(),
            plugin_id: daw_plugins::DRUM_RACK_ID.to_owned(),
            plugin_name: format!("Sampled Kit ({pad_count} pads)"),
            state_blob: state_blob.into(),
            ..Default::default()
        },
        remapped_notes,
        pad_count,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extraction_stops_immediately_when_cancelled() {
        let dir = tempfile::tempdir().unwrap();
        let sr = 44_100_u32;
        let audio = AudioBuffer::new(sr, vec![vec![0.1_f32; sr as usize]]);
        let notes = vec![TranscribedNote {
            pitch: 36,
            velocity: 100,
            start_secs: 0.2,
            end_secs: 0.4,
            pitch_bend: None,
        }];
        let cancel = std::sync::atomic::AtomicBool::new(true);
        assert!(extract_song_drum_kit(dir.path(), "Cancelled", &audio, &notes, &cancel).is_none());
    }
}
````

### FILE `crates/daw-engine/src/audio_to_midi/musical.rs` (547 lines, 19.7 KB)

````rust
use daw_core::{TempoPoint, clamp_bpm, normalize_tempo_points};

use super::{AudioBuffer, StemKind, StemTranscription, TranscribedNote};

const NOTE_NAMES: [&str; 12] = [
    "C", "C♯", "D", "E♭", "E", "F", "F♯", "G", "A♭", "A", "B♭", "B",
];

// Krumhansl-Schmuckler pitch-class key profiles.
const MAJOR_PROFILE: [f64; 12] = [
    6.35, 2.23, 3.48, 2.33, 4.38, 4.09, 2.52, 5.19, 2.39, 3.66, 2.29, 2.88,
];
const MINOR_PROFILE: [f64; 12] = [
    6.33, 2.68, 3.52, 5.38, 2.60, 3.53, 2.54, 4.75, 3.98, 2.69, 3.34, 3.17,
];
const MAJOR_SCALE: [u8; 7] = [0, 2, 4, 5, 7, 9, 11];
const MINOR_SCALE: [u8; 7] = [0, 2, 3, 5, 7, 8, 10];

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KeyEstimate {
    pub root: u8,
    pub minor: bool,
    pub confidence: f32,
    /// Absolute K-S correlation of the winning key (prune gate uses this).
    pub correlation: f32,
    /// Margin over the runner-up key (prune gate uses this; ties refuse).
    pub margin: f32,
}

impl KeyEstimate {
    #[must_use]
    pub fn label(self) -> String {
        let name = NOTE_NAMES[usize::from(self.root % 12)];
        if self.minor {
            format!("{name} Minor")
        } else {
            format!("{name} Major")
        }
    }

    #[must_use]
    pub fn contains_pitch(self, pitch: u8) -> bool {
        let degree = (pitch % 12 + 12 - (self.root % 12)) % 12;
        if self.minor {
            // Allow harmonic/melodic minor leading tone (11) as musical.
            MINOR_SCALE.contains(&degree) || degree == 11
        } else {
            MAJOR_SCALE.contains(&degree)
        }
    }
}

/// Estimates the global musical key across all melodic stems via Krumhansl-Schmuckler correlation.
#[must_use]
pub fn detect_key(stems: &[StemTranscription]) -> Option<KeyEstimate> {
    let mut hist = [0.0_f64; 12];
    let mut total = 0.0_f64;
    for stem in stems {
        if stem.kind == StemKind::Drums || stem.role.is_drum() {
            continue;
        }
        let stem_weight = match stem.kind {
            StemKind::Bass => 1.8,
            StemKind::Piano | StemKind::Guitar => 1.25,
            StemKind::Vocals => 0.9,
            StemKind::Other => 1.0,
            StemKind::Drums => 0.0,
        };
        for note in &stem.notes {
            let w = stem_weight
                * note.duration_secs().clamp(0.05, 2.0)
                * (f64::from(note.velocity) / 127.0);
            hist[usize::from(note.pitch % 12)] += w;
            total += w;
        }
    }
    if total < 0.5 {
        return None;
    }

    let corr = |profile: &[f64; 12], root: usize| -> f64 {
        let mean_x = hist.iter().sum::<f64>() / 12.0;
        let mean_y = profile.iter().sum::<f64>() / 12.0;
        let mut num = 0.0;
        let mut dx2 = 0.0;
        let mut dy2 = 0.0;
        for pc in 0..12 {
            let x = hist[(pc + root) % 12] - mean_x;
            let y = profile[pc] - mean_y;
            num += x * y;
            dx2 += x * x;
            dy2 += y * y;
        }
        if dx2 <= 1e-12 || dy2 <= 1e-12 {
            -1.0
        } else {
            num / (dx2 * dy2).sqrt()
        }
    };

    let mut best = (0_u8, false, f64::NEG_INFINITY);
    let mut second = f64::NEG_INFINITY;
    for root in 0..12_usize {
        for (minor, profile) in [(false, &MAJOR_PROFILE), (true, &MINOR_PROFILE)] {
            let score = corr(profile, root);
            if score > best.2 {
                second = best.2;
                best = (root as u8, minor, score);
            } else if score > second {
                second = score;
            }
        }
    }
    if best.2 <= 0.15 {
        return None;
    }
    let margin = (best.2 - second).max(0.0);
    let confidence = ((best.2 * 0.7 + margin * 1.5) as f32).clamp(0.0, 1.0);
    Some(KeyEstimate {
        root: best.0,
        minor: best.1,
        confidence,
        correlation: best.2 as f32,
        margin: margin as f32,
    })
}

/// Softly prunes isolated, short, low-velocity out-of-key bleed glitches while keeping real
/// chromatic passing notes and intentional blue notes intact.
pub fn cleanup_melodic_notes(
    kind: StemKind,
    notes: &mut Vec<TranscribedNote>,
    key: Option<KeyEstimate>,
    prune_out_of_key_bleed: bool,
) {
    if notes.is_empty() {
        return;
    }
    notes.sort_by(|a, b| {
        a.start_secs
            .partial_cmp(&b.start_secs)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.pitch.cmp(&b.pitch))
    });

    // Durations before step 1 truncation (prune judges these, so a
    // truncated fragment of a long note is not mistaken for a glitch).
    let orig_durs: Vec<(f64, u8, f64)> = notes
        .iter()
        .map(|n| (n.start_secs, n.pitch, n.duration_secs()))
        .collect();

    // 1. Clean tiny same-pitch overlaps (<25 ms).
    for i in 0..notes.len() {
        let pitch = notes[i].pitch;
        let end = notes[i].end_secs;
        for next in notes.iter().skip(i + 1) {
            if next.start_secs > end {
                break;
            }
            if next.pitch == pitch && next.start_secs < end {
                notes[i].end_secs = next.start_secs.max(notes[i].start_secs + 0.015);
                break;
            }
        }
    }

    // 2. Cap guitar to 6 physical strings (keep 6 strongest voices at any onset cluster).
    if kind == StemKind::Guitar {
        enforce_max_polyphony(notes, 6);
    }

    // 3. Soft out-of-key bleed pruning — only on an absolute fit with a
    // clear margin over the runner-up (a tied/ambiguous key must not prune).
    let prune_key = key.filter(|k| k.correlation >= 0.6 && k.margin >= 0.08);
    if prune_out_of_key_bleed && let Some(key) = prune_key {
        let snapshot = notes.clone();
        let mut keep = vec![true; notes.len()];
        for (i, n) in snapshot.iter().enumerate() {
            if key.contains_pitch(n.pitch) {
                continue;
            }
            // Only prune short/quiet notes that truly overlap (>=20 ms,
            // onset-coincident within 30 ms — the bleed-ghost signature) a
            // louder in-key semitone neighbour. Abutting chromatic passing
            // tones are sequential music, not bleed.
            let orig_dur = orig_durs
                .iter()
                .find(|(st, p, _)| *st == n.start_secs && *p == n.pitch)
                .map_or_else(|| n.duration_secs(), |x| x.2);
            let short_and_quiet = orig_dur < 0.085 && n.velocity < 56;
            let clashes = snapshot.iter().enumerate().any(|(j, other)| {
                if i == j
                    || !key.contains_pitch(other.pitch)
                    || other.pitch.abs_diff(n.pitch) != 1
                    || other.velocity <= n.velocity.saturating_add(12)
                {
                    return false;
                }
                let overlap = other.end_secs.min(n.end_secs) - other.start_secs.max(n.start_secs);
                overlap >= 0.02 && (other.start_secs - n.start_secs).abs() <= 0.03
            });
            if short_and_quiet && clashes {
                keep[i] = false;
            }
        }
        let mut idx = 0;
        notes.retain(|_| {
            let k = keep[idx];
            idx += 1;
            k
        });
    }
}

fn enforce_max_polyphony(notes: &mut Vec<TranscribedNote>, max_voices: usize) {
    if notes.len() <= max_voices {
        return;
    }
    let mut keep = vec![true; notes.len()];
    for i in 0..notes.len() {
        if !keep[i] {
            continue;
        }
        let t = notes[i].start_secs + 0.005;
        let mut active: Vec<(usize, u8, u8, f32)> = Vec::new();
        for (j, n) in notes.iter().enumerate() {
            if keep[j] && n.start_secs <= t && n.end_secs > t {
                let score = f32::from(n.velocity) * (n.duration_secs() as f32).sqrt();
                active.push((j, n.velocity, n.pitch, score));
            }
        }
        if active.len() > max_voices {
            // Keep highest scores; on ties keep the lowest pitch (root).
            active.sort_by(|a, b| {
                b.3.partial_cmp(&a.3)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then(a.2.cmp(&b.2))
            });
            for &(drop_idx, _, _, _) in active.iter().skip(max_voices) {
                keep[drop_idx] = false;
            }
        }
    }
    let mut idx = 0;
    notes.retain(|_| {
        let k = keep[idx];
        idx += 1;
        k
    });
}

/// Extracts variable tempo points (`daw_core::TempoPoint`) every 4 bars across a song so live
/// recordings that drift in tempo stay locked to the arrangement grid.
#[must_use]
pub fn extract_tempo_points(
    audio: &AudioBuffer,
    base_bpm: f64,
    beat_phase_secs: f64,
    beats_per_bar: u8,
) -> Vec<TempoPoint> {
    let base_bpm = clamp_bpm(base_bpm);
    let sr = audio.sample_rate;
    let mono = audio.mono();
    if sr == 0 || mono.len() < sr as usize * 12 {
        return Vec::new();
    }

    const ENV_HZ: usize = 100;
    let hop = (sr as usize / ENV_HZ).max(1);
    let n_frames = mono.len() / hop;

    let mut log_e = Vec::with_capacity(n_frames);
    for f in 0..n_frames {
        let slice = &mono[f * hop..(f + 1) * hop];
        let e = slice.iter().map(|s| s * s).sum::<f32>() / slice.len() as f32;
        log_e.push((1.0 + 1_000.0 * e).ln());
    }
    let mut flux = vec![0.0_f64; n_frames];
    for i in 1..n_frames {
        flux[i] = f64::from((log_e[i] - log_e[i - 1]).max(0.0));
    }

    let bpb = f64::from(beats_per_bar.max(1));
    let bar_ticks = u64::from(daw_core::PPQ) * u64::from(beats_per_bar.max(1));
    let frame_secs = hop as f64 / f64::from(sr);
    let window_secs = 4.0 * bpb * 60.0 / base_bpm;
    let win_frames = (window_secs / frame_secs).round() as usize;
    let min_lag_abs = ((60.0 / (240.0 * frame_secs)).ceil() as usize).max(1);
    let max_lag_abs = (60.0 / (20.0 * frame_secs)).floor() as usize;
    if win_frames < min_lag_abs * 2 || n_frames < win_frames * 2 {
        return Vec::new();
    }

    // Mean-centered flux for normalized correlation; the rectified copy
    // retains the absolute-energy gate for silent segments.
    let rectified = flux.clone();
    let mean_flux = flux.iter().sum::<f64>() / flux.len().max(1) as f64;
    for v in &mut flux {
        *v -= mean_flux;
    }

    let mut points: Vec<TempoPoint> = Vec::new();
    let mut active_bpm = base_bpm;
    let mut cursor_secs = beat_phase_secs.max(0.0) + window_secs;
    let mut bar_index = 4_u64;
    // A drift candidate must be confirmed by the next window before it is
    // emitted (kills single-window lag-quantization zigzag).
    let mut pending: Option<(f64, u64)> = None;

    while ((cursor_secs + window_secs) / frame_secs) as usize <= n_frames {
        let start = (cursor_secs / frame_secs) as usize;
        let end = (start + win_frames).min(n_frames);
        let seg = &flux[start..end];
        let seg_energy: f64 = rectified[start..end].iter().sum();
        if seg_energy > 1.0 && seg.len() > min_lag_abs * 2 {
            // Search ±15% around the ACTIVE tempo's lag.
            let center_lag = 60.0 / (active_bpm * frame_secs);
            let min_lag = ((center_lag * 0.85).floor() as usize)
                .clamp(min_lag_abs, max_lag_abs)
                .min(seg.len() - 1);
            let max_lag = ((center_lag * 1.15).ceil() as usize)
                .clamp(min_lag, max_lag_abs)
                .min(seg.len() - 1);
            if min_lag < max_lag {
                let mut prefix_sq = vec![0.0_f64; seg.len() + 1];
                for (i, &v) in seg.iter().enumerate() {
                    prefix_sq[i + 1] = prefix_sq[i] + v * v;
                }
                let norm_corr = |lag: usize| -> f64 {
                    if lag == 0 || lag >= seg.len() {
                        return 0.0;
                    }
                    let num: f64 = (lag..seg.len()).map(|i| seg[i] * seg[i - lag]).sum();
                    let den_a = prefix_sq[seg.len()] - prefix_sq[lag];
                    let den_b = prefix_sq[seg.len() - lag];
                    let den = (den_a * den_b).sqrt();
                    if den <= 1e-12 { 0.0 } else { num / den }
                };
                let base_lag = (center_lag.round() as usize).clamp(min_lag, max_lag);
                let base_score = norm_corr(base_lag);
                let mut scores: Vec<f64> = Vec::with_capacity(max_lag - min_lag + 1);
                let mut best_idx = 0_usize;
                let mut best_score = f64::NEG_INFINITY;
                for lag in min_lag..=max_lag {
                    let sc = norm_corr(lag);
                    if sc > best_score {
                        best_score = sc;
                        best_idx = lag - min_lag;
                    }
                    scores.push(sc);
                }
                let prominent = best_score >= 0.25 && best_score >= 1.15 * base_score;
                if prominent {
                    let best_lag = min_lag + best_idx;
                    let refined_lag = if best_idx > 0 && best_idx + 1 < scores.len() {
                        let (a, b, c) =
                            (scores[best_idx - 1], scores[best_idx], scores[best_idx + 1]);
                        let denom = a - 2.0 * b + c;
                        let offset = if denom.abs() > 1e-9 {
                            (0.5 * (a - c) / denom).clamp(-0.5, 0.5)
                        } else {
                            0.0
                        };
                        best_lag as f64 + offset
                    } else {
                        best_lag as f64
                    };
                    let local_bpm =
                        clamp_bpm((60.0 / (refined_lag * frame_secs) * 10.0).round() / 10.0);
                    if (local_bpm - active_bpm).abs() >= 1.5 {
                        match pending {
                            Some((pending_bpm, pending_bar))
                                if (local_bpm - pending_bpm).abs() < 1.5 =>
                            {
                                points.push(TempoPoint {
                                    tick: pending_bar.saturating_mul(bar_ticks),
                                    bpm: local_bpm,
                                });
                                active_bpm = local_bpm;
                                pending = None;
                            }
                            _ => pending = Some((local_bpm, bar_index)),
                        }
                    } else {
                        pending = None;
                    }
                } else {
                    pending = None;
                }
            }
        }
        // Advance to the next window using the tempo map actually emitted so
        // far, anchored at the detected beat phase. Reusing the pre-update
        // BPM ignored a change confirmed at the window start and let the
        // detection grid drift away from the project's bar grid.
        let next_bar = bar_index.saturating_add(4);
        let emitted = daw_core::TempoMap::new(base_bpm, &points);
        cursor_secs = beat_phase_secs.max(0.0) + emitted.tick_to_seconds(next_bar * bar_ticks);
        bar_index = next_bar;
    }

    normalize_tempo_points(&mut points);
    points
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio_to_midi::profile::{InstrumentRole, StemProfile};

    fn note(pitch: u8, velocity: u8, start: f64, end: f64) -> TranscribedNote {
        TranscribedNote {
            pitch,
            velocity,
            start_secs: start,
            end_secs: end,
            pitch_bend: None,
        }
    }

    fn stem(kind: StemKind, notes: Vec<TranscribedNote>) -> StemTranscription {
        let role = InstrumentRole::classify(kind, &StemProfile::default());
        StemTranscription {
            kind,
            name: kind.track_name().to_owned(),
            role,
            gm_program: role.gm_program(),
            is_drum: role.is_drum(),
            profile: StemProfile::default(),
            notes,
            control_events: Vec::new(),
            audio_stem_path: None,
            extracted_drum_kit: None,
        }
    }

    #[test]
    fn detect_key_finds_c_major_from_a_triad() {
        let stems = vec![stem(
            StemKind::Piano,
            vec![
                note(60, 100, 0.0, 1.0),
                note(64, 100, 0.0, 1.0),
                note(67, 100, 0.0, 1.0),
                note(72, 100, 1.0, 2.0),
                note(76, 100, 1.0, 2.0),
            ],
        )];
        let key = detect_key(&stems).expect("key detected");
        assert!(!key.minor, "major triad should not read as minor");
        assert_eq!(key.root, 0, "C major root, got {}", key.label());
        assert!(key.confidence > 0.3);
    }

    #[test]
    fn cleanup_prunes_quiet_out_of_key_semitone_clash_only() {
        let key = KeyEstimate {
            root: 0,
            minor: false,
            confidence: 0.9,
            correlation: 0.9,
            margin: 0.3,
        };
        let mut notes = vec![
            note(60, 110, 0.0, 0.5),
            // Onset-coincident bleed ghost: starts with C, overlaps it.
            note(61, 30, 0.01, 0.09),
            note(62, 30, 0.2, 0.28), // short and quiet but a whole tone away (D is in-key)
        ];
        cleanup_melodic_notes(StemKind::Piano, &mut notes, Some(key), true);
        assert!(
            notes.iter().all(|n| n.pitch != 61),
            "bleed glitch pruned: {notes:?}"
        );
        assert!(
            notes.iter().any(|n| n.pitch == 62),
            "in-key note kept: {notes:?}"
        );
    }

    #[test]
    fn cleanup_caps_guitar_at_six_voices() {
        let mut notes: Vec<TranscribedNote> = (60..=75)
            .map(|pitch| note(pitch, 100 - (pitch - 60), 0.0, 0.5))
            .collect();
        cleanup_melodic_notes(StemKind::Guitar, &mut notes, None, false);
        assert_eq!(notes.len(), 6, "six strings max: {notes:?}");
        assert!(notes.iter().all(|n| n.velocity >= 95));
    }

    #[test]
    fn tempo_points_land_on_their_bars_with_a_phase_offset() {
        // Audit #14: detection windows drifted from the emitted tempo map and
        // the phase was subtracted twice downstream.
        let sr = 44_100_u32;
        let secs = 70.0_f64;
        let mut mono = vec![0.0_f32; (sr as f64 * secs) as usize];
        let phase = 0.35_f64;
        let mut t = phase;
        let mut beat = 0_u64;
        let mut bpm = 120.0_f64;
        let mut clicks = 0_usize;
        while t < secs {
            let idx = (t * f64::from(sr)) as usize;
            for (off, amp) in [(0_usize, 0.9_f32), (10, 0.5), (20, 0.25)] {
                if idx + off < mono.len() {
                    mono[idx + off] += amp * if off == 0 { 1.0 } else { -0.5 };
                }
            }
            clicks += 1;
            beat += 1;
            t += 60.0 / bpm;
            if beat.is_multiple_of(4) {
                let bar = beat / 4;
                bpm = match bar {
                    4..=11 => 105.0,
                    12.. => 118.0,
                    _ => 120.0,
                };
            }
        }
        assert!(clicks > 16, "need several bars of clicks");
        let audio = AudioBuffer::new(sr, vec![mono]);
        let points = extract_tempo_points(&audio, 120.0, phase, 4);
        assert!(!points.is_empty(), "no drift detected");
        let bar_ticks = 3_840_u64;
        assert!(
            points
                .iter()
                .any(|p| p.tick == 4 * bar_ticks && (p.bpm - 105.0).abs() < 4.0),
            "105 BPM point missing or off-bar: {points:?}"
        );
        assert!(
            points
                .iter()
                .any(|p| p.tick == 12 * bar_ticks && (p.bpm - 118.0).abs() < 4.0),
            "118 BPM point missing or off-bar: {points:?}"
        );
    }

    #[test]
    fn tempo_points_need_twelve_seconds_of_audio() {
        let audio = AudioBuffer::new(100, vec![vec![0.5; 100 * 5]]);
        assert!(extract_tempo_points(&audio, 120.0, 0.0, 4).is_empty());
    }
}
````

### FILE `crates/daw-engine/src/audio_to_midi/profile.rs` (927 lines, 30.9 KB)

````rust
use daw_core::{AdsrParams, ClapPluginConfig, FilterParams, SynthPatch, Track, Waveform};
use daw_plugins::Kernel as _;

use crate::clap_host::BUILTIN_BUNDLE_PATH;
use crate::fft::fft_magnitudes;
use crate::loudness::LoudnessMeter;

use super::{AudioBuffer, StemKind, TranscribedNote};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StemProfile {
    pub integrated_lufs: f32,
    pub rms_db: f32,
    pub pan: f32,
    pub stereo_width: f32,
    pub brightness_hz: f32,
    pub noisiness: f32,
    pub attack_sharpness: f32,
    pub low_energy_ratio: f32,
    pub sustain_ratio: f32,
    pub polyphony: f32,
    pub median_pitch: u8,
}

impl Default for StemProfile {
    fn default() -> Self {
        Self {
            integrated_lufs: -18.0,
            rms_db: -18.0,
            pan: 0.0,
            stereo_width: 1.0,
            brightness_hz: 1_500.0,
            noisiness: 0.15,
            attack_sharpness: 0.5,
            low_energy_ratio: 0.1,
            sustain_ratio: 0.5,
            polyphony: 1.0,
            median_pitch: 60,
        }
    }
}

impl StemProfile {
    #[must_use]
    pub fn analyze(audio: &AudioBuffer, notes: &[TranscribedNote]) -> Self {
        let frames = audio.frames();
        if frames == 0 || audio.sample_rate == 0 || audio.channels.is_empty() {
            return Self::default();
        }
        let sample_rate = audio.sample_rate;
        let left = &audio.channels[0];
        let right = audio.channels.get(1).unwrap_or(left);

        let mut meter = LoudnessMeter::new(sample_rate);
        let mut sum_l2 = 0.0_f64;
        let mut sum_r2 = 0.0_f64;
        let mut sum_mid2 = 0.0_f64;
        let mut sum_side2 = 0.0_f64;
        for (&l, &r) in left.iter().zip(right) {
            meter.push_frame(l, r);
            let lf = f64::from(l);
            let rf = f64::from(r);
            sum_l2 += lf * lf;
            sum_r2 += rf * rf;
            let mid = 0.5 * (lf + rf);
            let side = 0.5 * (lf - rf);
            sum_mid2 += mid * mid;
            sum_side2 += side * side;
        }
        let rms = (((sum_l2 + sum_r2) / (2.0 * frames as f64)).sqrt()).max(1e-9);
        let rms_db = (20.0 * rms.log10()) as f32;
        let lufs = meter.integrated_lufs();
        let integrated_lufs = if lufs.is_finite() { lufs } else { rms_db };

        let l_rms = (sum_l2 / frames as f64).sqrt();
        let r_rms = (sum_r2 / frames as f64).sqrt();
        let pan = if l_rms + r_rms > 1e-9 {
            (((r_rms - l_rms) / (r_rms + l_rms)) as f32).clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let stereo_width = if sum_mid2 > 1e-12 {
            let ratio = (sum_side2 / sum_mid2).sqrt() as f32;
            (0.4 + ratio * 1.1).clamp(0.25, 1.65)
        } else {
            1.0
        };

        let mono = audio.mono();
        // Per-channel spectra averaged (power-domain features must never be
        // computed on a waveform mono sum, which cancels stereo content).
        let (brightness_hz, noisiness, low_energy_ratio) = {
            let mut acc = (0.0_f32, 0.0_f32, 0.0_f32);
            let mut n = 0.0_f32;
            for channel in &audio.channels {
                let (b, nz, lo) = spectral_features(channel, sample_rate);
                acc.0 += b;
                acc.1 += nz;
                acc.2 += lo;
                n += 1.0;
            }
            if n > 0.0 {
                (acc.0 / n, acc.1 / n, acc.2 / n)
            } else {
                spectral_features(&mono, sample_rate)
            }
        };
        let attack_sharpness = envelope_attack_sharpness(&mono, sample_rate);
        let (sustain_ratio, polyphony, median_pitch) = note_features(notes);

        Self {
            integrated_lufs,
            rms_db,
            pan,
            stereo_width,
            brightness_hz,
            noisiness,
            attack_sharpness,
            low_energy_ratio,
            sustain_ratio,
            polyphony,
            median_pitch,
        }
    }
}

impl StemProfile {
    /// Neutral audio features with real note-derived features — for
    /// multi-instrument tracks, where analyzing the full mix per track
    /// would assign every track the mix's loudness/brightness.
    #[cfg(feature = "onnx")]
    #[must_use]
    pub(crate) fn from_notes(notes: &[TranscribedNote]) -> Self {
        let (sustain_ratio, polyphony, median_pitch) = note_features(notes);
        Self {
            sustain_ratio,
            polyphony,
            median_pitch,
            ..Self::default()
        }
    }
}

fn spectral_features(mono: &[f32], sample_rate: u32) -> (f32, f32, f32) {
    const FFT_N: usize = 2_048;
    if mono.len() < FFT_N {
        return (1_500.0, 0.15, 0.1);
    }
    let window: Vec<f32> = (0..FFT_N)
        .map(|i| {
            let phase = 2.0 * std::f32::consts::PI * i as f32 / (FFT_N - 1) as f32;
            0.5 - 0.5 * phase.cos()
        })
        .collect();
    let stride = (mono.len() / 4000).max(FFT_N);
    let bin_hz = sample_rate as f32 / FFT_N as f32;
    let mut buf = vec![0.0_f32; FFT_N];
    let mut mags = vec![0.0_f32; FFT_N / 2];

    let mut weighted_centroid = 0.0_f64;
    let mut weighted_flatness = 0.0_f64;
    let mut low_power = 0.0_f64;
    let mut total_power = 0.0_f64;
    let mut frame_weight = 0.0_f64;

    let mut pos = 0_usize;
    while pos + FFT_N <= mono.len() {
        let mut energy = 0.0_f64;
        for i in 0..FFT_N {
            let s = mono[pos + i];
            buf[i] = s * window[i];
            energy += f64::from(s * s);
        }
        if energy > 1e-6 {
            fft_magnitudes(&buf, &mut mags);
            let mut mag_sum = 0.0_f64;
            let mut freq_sum = 0.0_f64;
            let mut band_mag_sum = 0.0_f64;
            let mut log_sum = 0.0_f64;
            let mut flat_bins = 0_usize;
            for (bin, &mag) in mags.iter().enumerate().skip(1) {
                let freq = bin as f32 * bin_hz;
                let m = f64::from(mag);
                let p = m * m;
                mag_sum += m;
                freq_sum += m * f64::from(freq);
                total_power += p;
                if freq <= 95.0 {
                    low_power += p;
                }
                if (200.0..=8_000.0).contains(&freq) {
                    band_mag_sum += m;
                    log_sum += (m.max(1e-9)).ln();
                    flat_bins += 1;
                }
            }
            if mag_sum > 1e-9 && flat_bins > 0 {
                let centroid = freq_sum / mag_sum;
                let arith = band_mag_sum / flat_bins as f64;
                let geom = (log_sum / flat_bins as f64).exp();
                let flatness = (geom / arith.max(1e-9)).clamp(0.0, 1.0);
                weighted_centroid += centroid * energy;
                weighted_flatness += flatness * energy;
                frame_weight += energy;
            }
        }
        pos += stride;
    }

    if frame_weight <= 0.0 || total_power <= 0.0 {
        return (1_500.0, 0.15, 0.1);
    }
    (
        (weighted_centroid / frame_weight) as f32,
        (weighted_flatness / frame_weight) as f32,
        (low_power / total_power) as f32,
    )
}

fn envelope_attack_sharpness(mono: &[f32], sample_rate: u32) -> f32 {
    let hop = (sample_rate / 100).max(1) as usize;
    let blocks = mono.len() / hop;
    if blocks < 4 {
        return 0.5;
    }
    let mut env = Vec::with_capacity(blocks);
    let mut peak_rms = 0.0_f32;
    for b in 0..blocks {
        let slice = &mono[b * hop..(b + 1) * hop];
        let rms = (slice.iter().map(|s| s * s).sum::<f32>() / slice.len() as f32).sqrt();
        peak_rms = peak_rms.max(rms);
        env.push(rms);
    }
    if peak_rms <= 1e-6 {
        return 0.5;
    }
    let mut rises = Vec::new();
    for pair in env.windows(2) {
        let diff = (pair[1] - pair[0]) / peak_rms;
        if diff > 0.04 {
            rises.push(diff);
        }
    }
    if rises.is_empty() {
        return 0.15;
    }
    rises.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let p75 = rises[rises.len() * 3 / 4];
    (p75 * 2.4).clamp(0.0, 1.0)
}

fn note_features(notes: &[TranscribedNote]) -> (f32, f32, u8) {
    if notes.is_empty() {
        return (0.5, 1.0, 60);
    }
    let mut pitches: Vec<u8> = notes.iter().map(|n| n.pitch).collect();
    pitches.sort_unstable();
    let median_pitch = pitches[pitches.len() / 2];

    let mut durs: Vec<f64> = notes.iter().map(|n| n.duration_secs()).collect();
    durs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let median_dur = durs[durs.len() / 2];
    let sustain_ratio = (median_dur / 0.8).clamp(0.0, 1.0) as f32;

    let mut starts: Vec<f64> = notes.iter().map(|n| n.start_secs).collect();
    let mut ends: Vec<f64> = notes.iter().map(|n| n.end_secs).collect();
    starts.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    ends.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mut overlap_sum = 0_usize;
    for note in notes {
        let mid = 0.5 * (note.start_secs + note.end_secs);
        let started = starts.partition_point(|&t| t <= mid);
        let ended = ends.partition_point(|&t| t < mid);
        overlap_sum += started.saturating_sub(ended).max(1);
    }
    let polyphony = overlap_sum as f32 / notes.len() as f32;
    (sustain_ratio, polyphony, median_pitch)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InstrumentRole {
    AcousticKit,
    Electronic808Kit,
    CrispDanceKit,
    LoFiKit,
    Sub808Bass,
    WarmElectricBass,
    SynthBass,
    AcousticGuitar,
    CleanElectricGuitar,
    DistortedGuitar,
    AcousticPiano,
    ElectricPiano,
    BrightKeys,
    StringsPad,
    SynthLead,
    SynthPluck,
    OrganBrass,
    LeadVocal,
    VocalHarmony,
}

impl InstrumentRole {
    pub const ALL: [Self; 19] = [
        Self::AcousticKit,
        Self::Electronic808Kit,
        Self::CrispDanceKit,
        Self::LoFiKit,
        Self::Sub808Bass,
        Self::WarmElectricBass,
        Self::SynthBass,
        Self::AcousticGuitar,
        Self::CleanElectricGuitar,
        Self::DistortedGuitar,
        Self::AcousticPiano,
        Self::ElectricPiano,
        Self::BrightKeys,
        Self::StringsPad,
        Self::SynthLead,
        Self::SynthPluck,
        Self::OrganBrass,
        Self::LeadVocal,
        Self::VocalHarmony,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::AcousticKit => "Acoustic Drum Kit",
            Self::Electronic808Kit => "808 / Trap Drums",
            Self::CrispDanceKit => "Crisp Electronic Drums",
            Self::LoFiKit => "Lo-Fi Crunchy Drums",
            Self::Sub808Bass => "Sub / 808 Bass",
            Self::WarmElectricBass => "Warm Electric Bass",
            Self::SynthBass => "Bright Synth Bass",
            Self::AcousticGuitar => "Acoustic Guitar",
            Self::CleanElectricGuitar => "Clean Electric Guitar",
            Self::DistortedGuitar => "Overdriven / Rock Guitar",
            Self::AcousticPiano => "Acoustic Piano",
            Self::ElectricPiano => "Electric Piano (Rhodes)",
            Self::BrightKeys => "Bright Keys / Bell",
            Self::StringsPad => "Strings / Warm Pad",
            Self::SynthLead => "Synth Lead",
            Self::SynthPluck => "Pluck / Arp Synth",
            Self::OrganBrass => "Organ / Brass",
            Self::LeadVocal => "Lead Vocal Synth",
            Self::VocalHarmony => "Choir / Vocal Pad",
        }
    }

    #[must_use]
    pub const fn track_name(self) -> &'static str {
        match self {
            Self::AcousticKit | Self::Electronic808Kit | Self::CrispDanceKit | Self::LoFiKit => {
                "Drums"
            }
            Self::Sub808Bass => "Sub Bass",
            Self::WarmElectricBass => "Bass",
            Self::SynthBass => "Synth Bass",
            Self::AcousticGuitar => "Acoustic Guitar",
            Self::CleanElectricGuitar => "Electric Guitar",
            Self::DistortedGuitar => "Rock Guitar",
            Self::AcousticPiano => "Piano",
            Self::ElectricPiano => "Electric Piano",
            Self::BrightKeys => "Keys",
            Self::StringsPad => "Strings / Pad",
            Self::SynthLead => "Synth Lead",
            Self::SynthPluck => "Pluck Synth",
            Self::OrganBrass => "Organ / Brass",
            Self::LeadVocal => "Vocals",
            Self::VocalHarmony => "Vocal Pad",
        }
    }

    /// General MIDI Program number (0..=127), ready for the SoundFont2 GM Player.
    #[must_use]
    pub const fn gm_program(self) -> u8 {
        match self {
            Self::AcousticKit | Self::LoFiKit => 0,
            // Matches the review UI's "GM Drum Kit (808 / Electronic)"
            // choice (bank 128, program 25); melodic program 25 is a
            // different bank, so there is no collision.
            Self::Electronic808Kit | Self::CrispDanceKit => 25,
            Self::Sub808Bass => 38,
            Self::WarmElectricBass => 33,
            Self::SynthBass => 39,
            Self::AcousticGuitar => 25,
            Self::CleanElectricGuitar => 27,
            Self::DistortedGuitar => 30,
            Self::AcousticPiano => 0,
            Self::ElectricPiano => 4,
            Self::BrightKeys => 1,
            Self::StringsPad => 48,
            Self::SynthLead => 81,
            Self::SynthPluck => 80,
            Self::OrganBrass => 18,
            Self::LeadVocal => 53,
            Self::VocalHarmony => 52,
        }
    }

    #[must_use]
    pub const fn is_drum(self) -> bool {
        matches!(
            self,
            Self::AcousticKit | Self::Electronic808Kit | Self::CrispDanceKit | Self::LoFiKit
        )
    }

    #[must_use]
    pub fn classify(kind: StemKind, p: &StemProfile) -> Self {
        match kind {
            StemKind::Drums => {
                if p.low_energy_ratio > 0.38 {
                    Self::Electronic808Kit
                } else if p.noisiness > 0.36 && p.brightness_hz < 2_200.0 {
                    Self::LoFiKit
                } else if p.attack_sharpness > 0.72 && p.brightness_hz > 2_800.0 {
                    Self::CrispDanceKit
                } else {
                    Self::AcousticKit
                }
            }
            StemKind::Bass => {
                // Sub-808 requires ALL of: low register, sub-heavy spectrum,
                // and sustained notes. Low-energy alone fires for nearly
                // every real bass (fundamentals sit under 95 Hz).
                if p.low_energy_ratio > 0.55 && p.median_pitch <= 40 && p.sustain_ratio >= 0.45 {
                    Self::Sub808Bass
                } else if p.brightness_hz > 650.0 || p.noisiness > 0.18 {
                    Self::SynthBass
                } else {
                    Self::WarmElectricBass
                }
            }
            StemKind::Guitar => {
                if p.noisiness > 0.24 || (p.sustain_ratio > 0.55 && p.brightness_hz > 1_900.0) {
                    Self::DistortedGuitar
                } else if p.brightness_hz > 2_100.0 && p.attack_sharpness > 0.55 {
                    Self::AcousticGuitar
                } else {
                    Self::CleanElectricGuitar
                }
            }
            StemKind::Piano => {
                if p.brightness_hz < 1_100.0 {
                    Self::ElectricPiano
                } else if p.brightness_hz > 2_600.0 && p.sustain_ratio < 0.45 {
                    Self::BrightKeys
                } else {
                    Self::AcousticPiano
                }
            }
            StemKind::Other => {
                if p.attack_sharpness < 0.34 && (p.polyphony >= 1.6 || p.sustain_ratio >= 0.6) {
                    Self::StringsPad
                } else if p.polyphony < 1.35 && p.median_pitch >= 60 {
                    if p.sustain_ratio < 0.32 && p.attack_sharpness > 0.5 {
                        Self::SynthPluck
                    } else {
                        Self::SynthLead
                    }
                } else if p.brightness_hz > 1_800.0 && p.sustain_ratio >= 0.45 {
                    Self::OrganBrass
                } else {
                    Self::StringsPad
                }
            }
            StemKind::Vocals => {
                if p.polyphony >= 1.75 {
                    Self::VocalHarmony
                } else {
                    Self::LeadVocal
                }
            }
        }
    }
}

fn builtin_plugin(plugin_id: &str, name: &str, params: &[(u32, f64)]) -> ClapPluginConfig {
    let state_blob = daw_plugins::preset_state(plugin_id, params)
        .unwrap_or_default()
        .into();
    ClapPluginConfig {
        bundle_path: BUILTIN_BUNDLE_PATH.to_owned(),
        plugin_id: plugin_id.to_owned(),
        plugin_name: name.to_owned(),
        state_blob,
        ..Default::default()
    }
}

fn fm_keys(params: &[(u32, f64)]) -> ClapPluginConfig {
    builtin_plugin(daw_plugins::FmKeys::INFO.id, "OverDAW FM Keys", params)
}

fn chorus(params: &[(u32, f64)]) -> ClapPluginConfig {
    builtin_plugin(daw_plugins::Chorus::INFO.id, "OverDAW Chorus", params)
}

fn eq(params: &[(u32, f64)]) -> ClapPluginConfig {
    builtin_plugin(daw_plugins::EQ_ID, "OverDAW EQ", params)
}

fn compressor(params: &[(u32, f64)]) -> ClapPluginConfig {
    builtin_plugin(daw_plugins::COMPRESSOR_ID, "OverDAW Compressor", params)
}

fn saturator(params: &[(u32, f64)]) -> ClapPluginConfig {
    builtin_plugin(daw_plugins::SATURATOR_ID, "OverDAW Saturator", params)
}

fn reverb(params: &[(u32, f64)]) -> ClapPluginConfig {
    builtin_plugin(daw_plugins::REVERB_ID, "OverDAW Reverb", params)
}

fn drums_preset(preset_name: &str) -> ClapPluginConfig {
    let params = daw_plugins::presets::factory_presets_for(daw_plugins::DRUMS_ID)
        .into_iter()
        .find(|p| p.name == preset_name)
        .map_or(&[][..], |p| p.params);
    builtin_plugin(daw_plugins::DRUMS_ID, "OverDAW Drums", params)
}

/// Applies detailed built-in instrument, filter, insert FX, and mix balance to `track`.
pub fn configure_track_for_role(
    track: &mut Track,
    role: InstrumentRole,
    profile: &StemProfile,
    reference_lufs: f32,
    match_mix_levels: bool,
) {
    track.clap_instrument = None;
    track.clap_effects.clear();
    track.filter = FilterParams::default();

    let cutoff_hint = (profile.brightness_hz * 1.9).clamp(320.0, 14_000.0);

    match role {
        InstrumentRole::AcousticKit => {
            track.clap_instrument = Some(drums_preset("Studio Kit"));
            track.clap_effects.push(compressor(&[
                (0, -16.0),
                (1, 2.5),
                (2, 20.0),
                (3, 140.0),
                (4, 6.0),
                (5, 1.5),
            ]));
            track
                .clap_effects
                .push(reverb(&[(0, 0.25), (1, 0.6), (2, 6.0), (4, 0.12)]));
        }
        InstrumentRole::Electronic808Kit => {
            track.clap_instrument = Some(drums_preset("Punchy 808"));
            track
                .clap_effects
                .push(saturator(&[(0, 4.0), (1, 0.45), (2, 0.8), (3, -1.5)]));
        }
        InstrumentRole::CrispDanceKit => {
            track.clap_instrument = Some(drums_preset("Crisp House"));
            track.clap_effects.push(compressor(&[
                (0, -14.0),
                (1, 3.0),
                (2, 12.0),
                (3, 90.0),
                (5, 1.5),
            ]));
        }
        InstrumentRole::LoFiKit => {
            track.clap_instrument = Some(drums_preset("Lo-Fi Crunchy"));
            track.clap_effects.push(eq(&[(12, 1.0), (13, 9_500.0)]));
        }
        InstrumentRole::Sub808Bass => {
            track.clap_instrument = Some(fm_keys(&[
                (0, 1.0),
                (1, 0.12),
                (2, 0.35),
                (3, 4.0),
                (4, 1.1),
                (5, 0.72),
                (6, 160.0),
                (8, 1.5),
                (9, 1.0),
            ]));
            track.clap_effects.push(compressor(&[
                (0, -18.0),
                (1, 4.0),
                (2, 10.0),
                (3, 120.0),
                (5, 2.0),
            ]));
        }
        InstrumentRole::WarmElectricBass => {
            track.patch = SynthPatch {
                waveform: Waveform::Sine,
                adsr: AdsrParams {
                    attack_secs: 0.006,
                    decay_secs: 0.24,
                    sustain_level: 0.58,
                    release_secs: 0.09,
                },
                gain: 0.34,
            };
            track.filter = FilterParams {
                enabled: true,
                cutoff_hz: cutoff_hint.clamp(700.0, 1_100.0),
                resonance: 0.18,
            };
            track
                .clap_effects
                .push(saturator(&[(0, 5.0), (1, 0.4), (2, 0.45), (3, -1.5)]));
            track.clap_effects.push(compressor(&[
                (0, -18.0),
                (1, 3.5),
                (2, 15.0),
                (3, 130.0),
                (5, 2.0),
            ]));
        }
        InstrumentRole::SynthBass => {
            track.patch = SynthPatch {
                waveform: Waveform::Saw,
                adsr: AdsrParams {
                    attack_secs: 0.004,
                    decay_secs: 0.18,
                    sustain_level: 0.68,
                    release_secs: 0.08,
                },
                gain: 0.30,
            };
            track.filter = FilterParams {
                enabled: true,
                cutoff_hz: cutoff_hint.clamp(550.0, 2_400.0),
                resonance: 0.32,
            };
            track
                .clap_effects
                .push(saturator(&[(0, 7.0), (1, 0.5), (2, 0.65), (3, -2.0)]));
        }
        InstrumentRole::AcousticGuitar => {
            track.clap_instrument = Some(fm_keys(&[
                (0, 2.0),
                (1, 0.42),
                (2, 0.28),
                (3, 2.0),
                (4, 0.95),
                (5, 0.30),
                (6, 220.0),
                (7, 0.8),
                (8, 3.0),
                (9, -3.0),
            ]));
            track
                .clap_effects
                .push(eq(&[(0, 1.0), (1, 95.0), (8, 2.5), (7, 3_200.0)]));
            track
                .clap_effects
                .push(reverb(&[(0, 0.35), (1, 0.55), (2, 10.0), (4, 0.18)]));
        }
        InstrumentRole::CleanElectricGuitar => {
            track.clap_instrument = Some(fm_keys(&[
                (0, 1.0),
                (1, 0.35),
                (2, 0.45),
                (3, 3.0),
                (4, 1.3),
                (5, 0.40),
                (6, 260.0),
                (7, 0.75),
                (8, 4.0),
                (9, -3.0),
            ]));
            track
                .clap_effects
                .push(chorus(&[(0, 0.45), (1, 2.2), (2, 12.0), (5, 0.32)]));
            track
                .clap_effects
                .push(reverb(&[(0, 0.45), (1, 0.5), (2, 14.0), (4, 0.22)]));
        }
        InstrumentRole::DistortedGuitar => {
            track.patch = SynthPatch {
                waveform: Waveform::Saw,
                adsr: AdsrParams {
                    attack_secs: 0.005,
                    decay_secs: 0.32,
                    sustain_level: 0.62,
                    release_secs: 0.14,
                },
                gain: 0.24,
            };
            track.filter = FilterParams {
                enabled: true,
                cutoff_hz: cutoff_hint.clamp(1_800.0, 4_200.0),
                resonance: 0.22,
            };
            track
                .clap_effects
                .push(saturator(&[(0, 16.0), (1, 0.85), (2, 0.55), (3, -5.0)]));
            track.clap_effects.push(eq(&[
                (0, 1.0),
                (1, 110.0),
                (8, 2.0),
                (7, 2_400.0),
                (12, 1.0),
                (13, 6_500.0),
            ]));
            track
                .clap_effects
                .push(reverb(&[(0, 0.32), (1, 0.6), (2, 8.0), (4, 0.15)]));
        }
        InstrumentRole::AcousticPiano => {
            track.clap_instrument = Some(fm_keys(&[
                (0, 1.0),
                (1, 0.52),
                (2, 0.65),
                (3, 2.0),
                (4, 2.1),
                (5, 0.45),
                (6, 360.0),
                (7, 0.85),
                (8, 4.0),
                (9, -2.5),
            ]));
            track.clap_effects.push(eq(&[(0, 1.0), (1, 55.0)]));
            track
                .clap_effects
                .push(reverb(&[(0, 0.45), (1, 0.5), (2, 14.0), (4, 0.22)]));
        }
        InstrumentRole::ElectricPiano => {
            track.clap_instrument = Some(fm_keys(&[
                (0, 2.0),
                (1, 0.28),
                (2, 0.55),
                (3, 3.0),
                (4, 1.5),
                (5, 0.4),
                (6, 380.0),
                (7, 0.72),
                (8, 6.0),
                (9, -3.0),
            ]));
            track
                .clap_effects
                .push(chorus(&[(0, 0.35), (1, 2.4), (2, 13.0), (5, 0.35)]));
            track
                .clap_effects
                .push(reverb(&[(0, 0.42), (1, 0.5), (2, 12.0), (4, 0.20)]));
        }
        InstrumentRole::BrightKeys => {
            track.clap_instrument = Some(fm_keys(&[
                (0, 3.0),
                (1, 0.62),
                (2, 0.9),
                (3, 2.0),
                (4, 1.8),
                (5, 0.18),
                (6, 450.0),
                (7, 0.78),
                (8, 6.0),
                (9, -4.0),
            ]));
            track
                .clap_effects
                .push(reverb(&[(0, 0.55), (1, 0.45), (2, 18.0), (4, 0.26)]));
        }
        InstrumentRole::StringsPad => {
            track.patch = SynthPatch {
                waveform: Waveform::Saw,
                adsr: AdsrParams {
                    attack_secs: 0.28,
                    decay_secs: 0.45,
                    sustain_level: 0.75,
                    release_secs: 0.65,
                },
                gain: 0.18,
            };
            track.filter = FilterParams {
                enabled: true,
                cutoff_hz: cutoff_hint.clamp(1_200.0, 4_200.0),
                resonance: 0.14,
            };
            track.clap_effects.push(chorus(&[
                (0, 0.35),
                (1, 3.2),
                (2, 15.0),
                (3, 0.9),
                (5, 0.65),
            ]));
            track
                .clap_effects
                .push(reverb(&[(0, 0.75), (1, 0.4), (2, 22.0), (4, 0.36)]));
        }
        InstrumentRole::SynthLead => {
            track.patch = SynthPatch {
                waveform: Waveform::Saw,
                adsr: AdsrParams {
                    attack_secs: 0.012,
                    decay_secs: 0.22,
                    sustain_level: 0.72,
                    release_secs: 0.18,
                },
                gain: 0.22,
            };
            track.filter = FilterParams {
                enabled: true,
                cutoff_hz: cutoff_hint.clamp(1_600.0, 6_500.0),
                resonance: 0.28,
            };
            track
                .clap_effects
                .push(chorus(&[(0, 0.6), (1, 2.0), (2, 10.0), (5, 0.30)]));
            track
                .clap_effects
                .push(reverb(&[(0, 0.5), (1, 0.45), (2, 16.0), (4, 0.24)]));
        }
        InstrumentRole::SynthPluck => {
            track.patch = SynthPatch {
                waveform: Waveform::Square,
                adsr: AdsrParams {
                    attack_secs: 0.003,
                    decay_secs: 0.18,
                    sustain_level: 0.12,
                    release_secs: 0.14,
                },
                gain: 0.24,
            };
            track.filter = FilterParams {
                enabled: true,
                cutoff_hz: cutoff_hint.clamp(1_400.0, 5_500.0),
                resonance: 0.26,
            };
            track
                .clap_effects
                .push(reverb(&[(0, 0.45), (1, 0.5), (2, 12.0), (4, 0.24)]));
        }
        InstrumentRole::OrganBrass => {
            track.clap_instrument = Some(fm_keys(&[
                (0, 1.0),
                (1, 0.55),
                (2, 3.0),
                (3, 18.0),
                (4, 4.0),
                (5, 0.85),
                (6, 160.0),
                (7, 0.4),
                (8, 8.0),
                (9, -3.5),
            ]));
            track
                .clap_effects
                .push(chorus(&[(0, 0.8), (1, 2.5), (2, 11.0), (5, 0.35)]));
            track
                .clap_effects
                .push(reverb(&[(0, 0.45), (1, 0.5), (2, 14.0), (4, 0.22)]));
        }
        InstrumentRole::LeadVocal => {
            track.patch = SynthPatch {
                waveform: Waveform::Saw,
                adsr: AdsrParams {
                    attack_secs: 0.035,
                    decay_secs: 0.22,
                    sustain_level: 0.78,
                    release_secs: 0.18,
                },
                gain: 0.22,
            };
            track.filter = FilterParams {
                enabled: true,
                cutoff_hz: cutoff_hint.clamp(1_100.0, 6_000.0),
                resonance: 0.16,
            };
            track
                .clap_effects
                .push(eq(&[(0, 1.0), (1, 120.0), (8, 2.5), (7, 2_800.0)]));
            track
                .clap_effects
                .push(reverb(&[(0, 0.55), (1, 0.45), (2, 20.0), (4, 0.28)]));
        }
        InstrumentRole::VocalHarmony => {
            track.patch = SynthPatch {
                waveform: Waveform::Sine,
                adsr: AdsrParams {
                    attack_secs: 0.16,
                    decay_secs: 0.35,
                    sustain_level: 0.76,
                    release_secs: 0.42,
                },
                gain: 0.17,
            };
            track.filter = FilterParams {
                enabled: true,
                cutoff_hz: cutoff_hint.clamp(1_000.0, 5_000.0),
                resonance: 0.12,
            };
            track
                .clap_effects
                .push(chorus(&[(0, 0.4), (1, 3.0), (2, 14.0), (5, 0.55)]));
            track
                .clap_effects
                .push(reverb(&[(0, 0.7), (1, 0.4), (2, 24.0), (4, 0.38)]));
        }
    }

    if match_mix_levels {
        let rel_db = if profile.integrated_lufs.is_finite() && reference_lufs.is_finite() {
            (profile.integrated_lufs - reference_lufs).clamp(-14.0, 4.0)
        } else {
            0.0
        };
        let gain = 1.0 * 10.0_f32.powf(rel_db / 20.0);
        track.volume = gain.clamp(0.1, 1.5);
        // Keep kick/bass centered; preserve stereo placement on melodic stems.
        let pan_scale = match role {
            InstrumentRole::AcousticKit
            | InstrumentRole::Electronic808Kit
            | InstrumentRole::CrispDanceKit
            | InstrumentRole::LoFiKit
            | InstrumentRole::Sub808Bass
            | InstrumentRole::WarmElectricBass
            | InstrumentRole::SynthBass => 0.15,
            _ => 0.75,
        };
        track.pan = (profile.pan * pan_scale).clamp(-0.85, 0.85);
        track.stereo_width = profile.stereo_width.clamp(0.4, 1.5);
    }
}
````

### FILE `crates/daw-engine/src/audio_to_midi/soundfont.rs` (235 lines, 7.2 KB)

````rust
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use daw_core::ClapPluginConfig;

use crate::clap_host::BUILTIN_BUNDLE_PATH;

use super::profile::{InstrumentRole, StemProfile};
use super::stems::ensure_model_cached;
use super::{Result, model_cache_dir};

pub const DEFAULT_SOUNDFONT_URL: &str = "https://huggingface.co/AEmotionStudio/muscriptor-models/resolve/main/shared/MuseScore_General.sf2";
pub const DEFAULT_SOUNDFONT_FILE: &str = "MuseScore_General.sf2";
pub const DEFAULT_SOUNDFONT_SHA256: &str =
    "ee51d2c4b1525e70f19a45909c4fd7a2e26d91d115fa89dbf5a6bc413d8b9bf3";

#[must_use]
pub fn soundfont_cache_dir() -> PathBuf {
    model_cache_dir().join("soundfonts")
}

/// Checks env override, OverDAW cache, and common OS SoundFont locations without touching the network.
/// Delegates to `daw-plugins`, which owns discovery because manual GM
/// Player inserts must fall back the same way and cannot depend on
/// `daw-engine`.
#[must_use]
pub fn find_available_soundfont() -> Option<PathBuf> {
    daw_plugins::find_available_soundfont()
}

/// Downloads and SHA-256-verifies `MuseScore_General.sf2` (MIT, ~215 MB) if no SoundFont is present.
pub fn ensure_default_soundfont(cancel: &AtomicBool, progress: &dyn Fn(f32)) -> Result<PathBuf> {
    if let Some(existing) = find_available_soundfont() {
        progress(1.0);
        return Ok(existing);
    }
    let url = std::env::var("OVERDAW_SOUNDFONT_URL")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_SOUNDFONT_URL.to_owned());
    let expected_sha = if url == DEFAULT_SOUNDFONT_URL {
        Some(DEFAULT_SOUNDFONT_SHA256)
    } else {
        None
    };
    let dir = soundfont_cache_dir();
    ensure_model_cached(
        &dir,
        DEFAULT_SOUNDFONT_FILE,
        &url,
        expected_sha,
        cancel,
        progress,
        |dest, cancel, progress| download_soundfont(&url, dest, cancel, progress),
    )
}

fn download_soundfont(
    url: &str,
    dest: &Path,
    cancel: &AtomicBool,
    progress: &dyn Fn(f32),
) -> Result<()> {
    use std::io::{Read, Write};
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(std::time::Duration::from_secs(15))
        .timeout_read(std::time::Duration::from_secs(60))
        .build();
    let response = agent
        .get(url)
        .call()
        .map_err(|err| super::msg(format!("could not download SoundFont {url}: {err}")))?;
    let total: u64 = response
        .header("Content-Length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut reader = response.into_reader();
    let mut file = std::fs::File::create(dest)?;
    let mut buf = [0_u8; 64 * 1024];
    let mut received: u64 = 0;
    loop {
        super::check_cancelled(cancel)?;
        let read = reader.read(&mut buf)?;
        if read == 0 {
            break;
        }
        file.write_all(&buf[..read])?;
        received += read as u64;
        if total > 0 {
            progress(0.95 * received as f32 / total as f32);
        }
    }
    file.sync_all()?;
    if total > 0 && received != total {
        return Err(super::msg(format!(
            "SoundFont download incomplete: {received} of {total} bytes"
        )));
    }
    Ok(())
}

/// Builds an `OverDAW GM Player` CLAP plugin config for a given GM program or drum kit.
#[must_use]
pub fn gm_player_config(
    sf2_path: &Path,
    program: u8,
    drum_mode: bool,
    role_hint: Option<InstrumentRole>,
) -> ClapPluginConfig {
    let (reverb, chorus) = match role_hint {
        Some(
            InstrumentRole::AcousticKit
            | InstrumentRole::Electronic808Kit
            | InstrumentRole::CrispDanceKit
            | InstrumentRole::LoFiKit,
        ) => (0.14, 0.0),
        Some(
            InstrumentRole::Sub808Bass
            | InstrumentRole::WarmElectricBass
            | InstrumentRole::SynthBass,
        ) => (0.05, 0.0),
        Some(InstrumentRole::StringsPad | InstrumentRole::VocalHarmony) => (0.42, 0.25),
        Some(InstrumentRole::CleanElectricGuitar | InstrumentRole::ElectricPiano) => (0.28, 0.22),
        _ => (0.24, 0.10),
    };
    let name = if drum_mode {
        format!("GM Drums (Kit {program})")
    } else {
        let idx = usize::from(program.min(127));
        format!("GM: {}", daw_plugins::GM_PROGRAM_NAMES[idx])
    };
    let state_blob = daw_plugins::pack_gm_state(
        &sf2_path.to_string_lossy(),
        program,
        drum_mode,
        0,
        reverb,
        chorus,
        0.0,
    )
    .into();
    ClapPluginConfig {
        bundle_path: BUILTIN_BUNDLE_PATH.to_owned(),
        plugin_id: daw_plugins::GM_PLAYER_ID.to_owned(),
        plugin_name: name,
        state_blob,
        ..Default::default()
    }
}

/// Configures a track with `OverDAW GM Player` + light mix-matched volume/pan/width.
#[allow(
    clippy::too_many_arguments,
    reason = "mirrors configure_track_for_role's flat parameter list"
)]
pub fn configure_track_for_gm(
    track: &mut daw_core::Track,
    sf2_path: &Path,
    program: u8,
    drum_mode: bool,
    role_hint: InstrumentRole,
    profile: &StemProfile,
    reference_lufs: f32,
    match_mix_levels: bool,
) {
    track.clap_instrument = Some(gm_player_config(
        sf2_path,
        program,
        drum_mode,
        Some(role_hint),
    ));
    track.clap_effects.clear();
    track.filter = daw_core::FilterParams::default();

    // Subtle mix-hygiene EQ on melodic tracks so low-end stays tight.
    if !drum_mode
        && !matches!(
            role_hint,
            InstrumentRole::Sub808Bass
                | InstrumentRole::WarmElectricBass
                | InstrumentRole::SynthBass
        )
    {
        let hpf = match role_hint {
            InstrumentRole::AcousticPiano | InstrumentRole::ElectricPiano => 65.0,
            _ => 105.0,
        };
        let state = daw_plugins::preset_state(daw_plugins::EQ_ID, &[(0, 1.0), (1, hpf)])
            .unwrap_or_default()
            .into();
        track.clap_effects.push(ClapPluginConfig {
            bundle_path: BUILTIN_BUNDLE_PATH.to_owned(),
            plugin_id: daw_plugins::EQ_ID.to_owned(),
            plugin_name: "OverDAW EQ".to_owned(),
            state_blob: state,
            ..Default::default()
        });
    }

    if match_mix_levels {
        let rel_db = if profile.integrated_lufs.is_finite() && reference_lufs.is_finite() {
            (profile.integrated_lufs - reference_lufs).clamp(-14.0, 4.0)
        } else {
            0.0
        };
        track.volume = (0.85 * 10.0_f32.powf(rel_db / 20.0)).clamp(0.28, 1.2);
        let pan_scale = if drum_mode
            || matches!(
                role_hint,
                InstrumentRole::Sub808Bass
                    | InstrumentRole::WarmElectricBass
                    | InstrumentRole::SynthBass
            ) {
            0.15
        } else {
            0.75
        };
        track.pan = (profile.pan * pan_scale).clamp(-0.85, 0.85);
        track.stereo_width = profile.stereo_width.clamp(0.4, 1.5);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gm_discovery_searches_the_engine_cache_directory() {
        let dirs = daw_plugins::gm_player::soundfont_cache_dirs();
        assert!(
            dirs.contains(&soundfont_cache_dir()),
            "GM player must search {dirs:?} for the downloaded font"
        );
    }
}
````

