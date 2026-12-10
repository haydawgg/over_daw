//! Audio & YouTube-to-MIDI pipeline: ingest a local file or YouTube URL,
//! separate it into instrument stems, transcribe each stem to MIDI notes, and
//! hand the result to the DAW as new tracks/clips.
//!
//! Everything in this module runs **off the real-time audio thread** (and off
//! the UI thread — see [`worker`]). It reuses the engine's existing
//! `symphonia` decoder ([`crate::decode_audio_file`]) and the core project
//! model (`Project`/`Track`/`Clip`/`MidiNote` at 960 PPQ).
//!
//! Two interchangeable local backends exist per stage:
//! - Stem separation: HTDemucs ONNX (`ort`, feature `onnx`) with a pure-Rust
//!   DSP band-split fallback that is always available.
//! - Melodic transcription: Spotify Basic Pitch ONNX (`ort`, feature `onnx`)
//!   with a pure-Rust spectral-pitch fallback.
//!
//! Drums never go through melodic transcription; they use a multi-band
//! transient detector in [`transcribe`].

pub mod ingest;
pub mod stems;
pub mod transcribe;
pub mod worker;

use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use daw_core::{Project, clamp_bpm};

pub use ingest::{AudioSource, DownloadedAudio};
pub use stems::{RemoteApiSeparator, SeparatorBackend, Stem, StemSeparator};
pub use transcribe::{
    TranscribedNote, TranscriptionConfig, notes_to_midi_notes, notes_to_midi_notes_with_tempo,
    seconds_to_tick,
};
pub use worker::{PipelineConfig, PipelineProgress, spawn_pipeline};

/// Errors raised by the audio-to-MIDI pipeline. Messages are written for the
/// status bar / import dialog, so they name the missing tool or file.
#[derive(Debug)]
pub enum AudioToMidiError {
    /// Cooperative cancellation via the shared `AtomicBool`.
    Cancelled,
    /// An OS/process failure (spawn, download, subprocess exit, …).
    Io(std::io::Error),
    /// A human-readable pipeline failure.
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

/// Convenience result type for the pipeline.
pub type Result<T> = std::result::Result<T, AudioToMidiError>;

/// Builds a message error.
pub fn msg(text: impl Into<String>) -> AudioToMidiError {
    AudioToMidiError::Message(text.into())
}

/// Returns [`AudioToMidiError::Cancelled`] when `cancel` is set.
pub fn check_cancelled(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(AudioToMidiError::Cancelled)
    } else {
        Ok(())
    }
}

/// One of the four HTDemucs-style stems.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StemKind {
    Drums,
    Bass,
    Other,
    Vocals,
}

impl StemKind {
    /// All stems in HTDemucs output order.
    pub const ALL: [Self; 4] = [Self::Drums, Self::Bass, Self::Other, Self::Vocals];

    /// Short label used in progress messages and checkboxes.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Drums => "Drums",
            Self::Bass => "Bass",
            Self::Other => "Other",
            Self::Vocals => "Vocals",
        }
    }

    /// Name of the DAW track created for this stem.
    #[must_use]
    pub const fn track_name(self) -> &'static str {
        match self {
            Self::Drums => "Drums",
            Self::Bass => "Bass",
            Self::Other => "Melody",
            Self::Vocals => "Vocals",
        }
    }

    /// Whether this stem goes through melodic pitch transcription.
    #[must_use]
    pub const fn is_melodic(self) -> bool {
        !matches!(self, Self::Drums)
    }
}

/// Decoded PCM owned by the pipeline: one `Vec<f32>` per channel, all of
/// equal length, normalized to roughly `[-1, 1]`.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioBuffer {
    pub sample_rate: u32,
    /// Per-channel samples (channel-major, not interleaved).
    pub channels: Vec<Vec<f32>>,
}

impl AudioBuffer {
    /// Builds a buffer, trimming every channel to the shortest length and
    /// replacing non-finite samples with silence.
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

    /// Number of sample frames per channel.
    #[must_use]
    pub fn frames(&self) -> usize {
        self.channels.first().map_or(0, Vec::len)
    }

    /// Number of channels.
    #[must_use]
    pub fn channel_count(&self) -> usize {
        self.channels.len()
    }

    /// Duration in seconds.
    #[must_use]
    pub fn duration_secs(&self) -> f64 {
        if self.sample_rate == 0 {
            0.0
        } else {
            self.frames() as f64 / f64::from(self.sample_rate)
        }
    }

    /// Mono mixdown (mean of all channels).
    #[must_use]
    pub fn mono(&self) -> Vec<f32> {
        ingest::remix_channels(&self.channels, 1)
            .into_iter()
            .next()
            .unwrap_or_default()
    }
}

/// Referenced type alias kept for ergonomic re-export in `lib.rs`.
pub type PreparedBuffer = AudioBuffer;

/// Everything the worker produced, ready to be applied to a [`Project`].
#[derive(Debug, Clone)]
pub struct ImportResult {
    /// Display title (file stem or "YouTube import").
    pub title: String,
    /// Estimated tempo from the transcription, when one could be detected.
    pub bpm: Option<f64>,
    /// Source duration in seconds.
    pub duration_secs: f64,
    /// One entry per transcribed stem (notes still in seconds).
    pub stems: Vec<StemTranscription>,
    /// Which separator actually ran (e.g. "HTDemucs ONNX (local)").
    pub separator_label: String,
    /// Which melodic transcriber actually ran.
    pub transcriber_label: String,
}

/// Transcription output for one stem, in seconds (ticks are assigned when
/// the result is applied to a project, at the project's tempo).
#[derive(Debug, Clone)]
pub struct StemTranscription {
    pub kind: StemKind,
    pub notes: Vec<TranscribedNote>,
}

/// Applies a finished [`ImportResult`] to `project`: one MIDI track per stem
/// with a clip starting at bar 1 (tick 0), notes converted to ticks at the
/// project tempo (optionally quantized), and default built-in instruments
/// assigned (OverDAW Drums on the drum stem, a synth patch per melodic stem).
///
/// When `adopt_bpm` is set and the project has no musical content yet (the
/// same rule as [`Project::import_midi`]), the detected BPM becomes the
/// project tempo before ticks are computed. Returns the new track IDs.
pub fn apply_import_result(
    project: &mut Project,
    result: &ImportResult,
    quantize: bool,
    adopt_bpm: bool,
) -> Vec<u64> {
    let has_musical_content = project.tracks.iter().any(|t| {
        t.frozen.is_some()
            || !t.audio_clips.is_empty()
            || t.clips.iter().any(|c| !c.notes.is_empty())
    });
    if adopt_bpm
        && !has_musical_content
        && project.tempo_points.is_empty()
        && let Some(bpm) = result.bpm
    {
        let before = project.tempo_map();
        project.transport.bpm = clamp_bpm(bpm);
        project.retime_audio_for_tempo(&before);
    }
    // Ticks go through the full tempo map, so notes after a tempo change
    // line up (a constant map degenerates to the old BPM arithmetic).
    let tempo = project.tempo_map();
    let bar_ticks = project.transport.time_signature.ticks_per_bar().max(1);

    let mut created = Vec::new();
    for stem in &result.stems {
        if project.tracks.len() >= daw_core::MAX_TRACKS {
            break;
        }
        // Even an empty transcription gets its track/clip: the user asked
        // for that stem, and an empty clip is easy to delete.
        let Some(track_id) = project.add_track(stem.kind.track_name()) else {
            break;
        };
        assign_default_instrument(project, track_id, stem.kind);

        let midi_notes = notes_to_midi_notes_with_tempo(&stem.notes, &tempo, quantize);
        let last_tick = midi_notes
            .iter()
            .map(|&(_, _, start, dur)| start.saturating_add(dur))
            .max()
            .unwrap_or(0);
        let bars = last_tick.div_ceil(bar_ticks).max(1);
        let clip_len = bars.saturating_mul(bar_ticks).max(1);
        let clip_name = if result.title.is_empty() {
            stem.kind.label().to_owned()
        } else {
            format!("{} — {}", result.title, stem.kind.label())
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
        }
        created.push(track_id);
    }
    created
}

/// Assigns the built-in instrument for a transcribed stem: the synthesized
/// GM drum machine for drums, a per-stem synth patch otherwise.
fn assign_default_instrument(project: &mut Project, track_id: u64, kind: StemKind) {
    let Some(track) = project.track_mut(track_id) else {
        return;
    };
    match kind {
        StemKind::Drums => {
            track.clap_instrument = Some(daw_core::ClapPluginConfig {
                bundle_path: crate::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
                plugin_id: daw_plugins::DRUMS_ID.to_owned(),
                plugin_name: "OverDAW Drums".to_owned(),
                ..Default::default()
            });
        }
        StemKind::Bass => {
            track.patch = daw_core::SynthPatch {
                waveform: daw_core::Waveform::Square,
                adsr: daw_core::AdsrParams {
                    attack_secs: 0.005,
                    decay_secs: 0.18,
                    sustain_level: 0.75,
                    release_secs: 0.08,
                },
                gain: 0.3,
            };
        }
        StemKind::Other => {
            track.patch = daw_core::SynthPatch {
                waveform: daw_core::Waveform::Saw,
                gain: 0.22,
                ..Default::default()
            };
        }
        StemKind::Vocals => {
            track.patch = daw_core::SynthPatch {
                waveform: daw_core::Waveform::Sine,
                adsr: daw_core::AdsrParams {
                    attack_secs: 0.03,
                    decay_secs: 0.2,
                    sustain_level: 0.8,
                    release_secs: 0.15,
                },
                gain: 0.25,
            };
        }
    }
}

/// Cache directory for downloaded model weights
/// (`<cache>/OverDAW/audio-to-midi/models`, via the `directories` crate),
/// falling back to the OS temp directory when no cache dir is resolvable.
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
            duration_secs: 2.0,
            stems: StemKind::ALL
                .iter()
                .map(|&kind| StemTranscription {
                    kind,
                    notes: vec![note(60, 0.0, 1.0)],
                })
                .collect(),
            separator_label: "stub".to_owned(),
            transcriber_label: "stub".to_owned(),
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
        assert_eq!(created.len(), 4);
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
                    assert_eq!(track.patch.waveform, daw_core::Waveform::Square)
                }
                StemKind::Other => {
                    assert_eq!(track.patch.waveform, daw_core::Waveform::Saw)
                }
                StemKind::Vocals => {
                    assert_eq!(track.patch.waveform, daw_core::Waveform::Sine)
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
        assert_eq!(created.len(), 4);
        assert_eq!(project.transport.bpm, before, "tempo left alone");
    }

    #[test]
    fn apply_creates_an_empty_clip_for_a_stem_with_no_notes() {
        let mut project = empty_project();
        let result = ImportResult {
            title: "Empty".to_owned(),
            bpm: None,
            duration_secs: 0.0,
            stems: vec![StemTranscription {
                kind: StemKind::Vocals,
                notes: Vec::new(),
            }],
            separator_label: "stub".to_owned(),
            transcriber_label: "stub".to_owned(),
        };
        let created = apply_import_result(&mut project, &result, false, false);
        assert_eq!(created.len(), 1);
        let clip = &project.track(created[0]).unwrap().clips[0];
        assert!(clip.notes.is_empty());
        assert!(clip.length_ticks > 0);
    }

    #[test]
    fn stem_kind_labels_and_ordering_are_stable() {
        assert_eq!(
            StemKind::ALL.map(StemKind::label),
            ["Drums", "Bass", "Other", "Vocals"]
        );
        assert_eq!(StemKind::Other.track_name(), "Melody");
        assert!(!StemKind::Drums.is_melodic());
        assert!(StemKind::Vocals.is_melodic());
    }
}
