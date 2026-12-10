//! Background pipeline execution.
//!
//! The whole import (download → decode → separate → transcribe) runs on a
//! dedicated worker thread spawned by [`spawn_pipeline`]. The UI polls the
//! [`PipelineProgress`] channel; the shared `Arc<AtomicBool>` cancels
//! cooperatively at every stage boundary (and inside the DSP loops).
//! Nothing here touches the real-time audio thread or blocks the UI thread.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, Sender, channel};

use super::ingest::{
    load_audio, prepare_for_separation_with_cancel, prepare_for_transcription_with_cancel,
};
use super::stems::{LocalOnnxSeparator, RemoteApiSeparator, SeparatorBackend};
use super::transcribe::{
    MelodicTranscriber, TranscriptionConfig, estimate_bpm, local_melodic_transcriber_box,
    transcribe_stem,
};
use super::{
    AudioSource, AudioToMidiError, ImportResult, Result, StemKind, StemTranscription,
    check_cancelled, msg,
};

/// Maximum source duration the in-memory pipeline accepts. Four stereo stem
/// buffers at 44.1 kHz plus overlap-add accumulators grow linearly with
/// length; 15 minutes keeps peak use bounded (~1.5–2 GB) on 8 GB machines.
pub const MAX_PIPELINE_DURATION_SECS: f64 = 15.0 * 60.0;

/// Everything the worker needs to run one import.
#[derive(Debug, Clone)]
pub struct PipelineConfig {
    /// Local file or YouTube URL.
    pub source: AudioSource,
    /// Stems to extract/transcribe (empty means all four).
    pub enabled_stems: Vec<StemKind>,
    /// Local ONNX/DSP or remote API separation.
    pub backend: SeparatorBackend,
    /// Onset/frame thresholds and minimum note duration.
    pub transcription: TranscriptionConfig,
}

impl PipelineConfig {
    /// The stems to actually process (defaults to all four when empty).
    #[must_use]
    pub fn stems(&self) -> Vec<StemKind> {
        if self.enabled_stems.is_empty() {
            StemKind::ALL.to_vec()
        } else {
            self.enabled_stems.clone()
        }
    }
}

/// Typed progress events streamed from the worker to the UI.
#[derive(Debug, Clone)]
pub enum PipelineProgress {
    /// Downloading/decoding the source (`0.0..=1.0`).
    Downloading(f32),
    /// Stem separation (`0.0..=1.0`).
    SeparatingStems(f32),
    /// Transcribing one stem (`0.0..=1.0` within that stem).
    TranscribingStem(StemKind, f32),
    /// Finished: the import result, ready to apply to the project.
    Ready(Box<ImportResult>),
    /// The user cancelled; the worker stopped cooperatively.
    Cancelled,
    /// Failed (message is display-ready).
    Error(String),
}

/// Spawns the pipeline on a background thread. Returns the progress channel
/// and the cancellation flag (set it to stop). A spawn failure is returned
/// instead of panicking the caller (the UI thread).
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

/// Runs the full pipeline synchronously with injected backends (used by
/// [`spawn_pipeline`] and by tests with stub separators/transcribers).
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

    // The remote backend is still a stub: fail before a multi-minute
    // download/decode instead of after it.
    if let SeparatorBackend::Api { endpoint } = &config.backend {
        if endpoint.trim().is_empty() {
            return Err(msg("remote API selected but no endpoint configured: \
                 enter the stem-separation service URL in the import panel"));
        }
        return Err(msg(format!(
            "remote stem API at {} is not implemented yet: \
             use the Local backend, or implement the POST contract in \
             RemoteApiSeparator::separate (daw-engine audio_to_midi::stems)",
            endpoint
        )));
    }

    // 1. Ingest.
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

    // 2. Separate stems at 44.1 kHz stereo. The decoded source is dropped
    // before the (larger) stem buffers are built.
    let mix = prepare_for_separation_with_cancel(&audio, cancel)?;
    drop(audio);
    let enabled = config.stems();
    let stems = separator.separate(&mix, &enabled, cancel, &|frac| {
        send(PipelineProgress::SeparatingStems(frac));
    })?;
    drop(mix);
    check_cancelled(cancel)?;
    if stems.is_empty() {
        return Err(msg("stem separation produced no stems"));
    }

    // 3. Transcribe each stem (drums via the transient detector). Consume
    // the stems so each buffer is freed as soon as its notes are extracted.
    let mut transcriptions = Vec::with_capacity(stems.len());
    let mut all_onsets: Vec<f64> = Vec::new();
    let mut drum_onsets: Vec<f64> = Vec::new();
    for stem in stems {
        check_cancelled(cancel)?;
        // Drums keep their own rate (the detector is rate-agnostic); melodic
        // stems are resampled in place without cloning the drum buffer.
        let prepared_owned;
        let prepared: &super::AudioBuffer = if stem.kind == StemKind::Drums {
            &stem.audio
        } else {
            prepared_owned = prepare_for_transcription_with_cancel(&stem.audio, cancel)?;
            &prepared_owned
        };
        let notes = transcribe_stem(
            stem.kind,
            prepared,
            melodic,
            &config.transcription,
            cancel,
            &|frac| {
                send(PipelineProgress::TranscribingStem(stem.kind, frac));
            },
        )?;
        for note in &notes {
            all_onsets.push(note.start_secs);
            if stem.kind == StemKind::Drums {
                drum_onsets.push(note.start_secs);
            }
        }
        transcriptions.push(StemTranscription {
            kind: stem.kind,
            notes,
        });
    }
    // A cancel that raced the last transcription must never produce Ready.
    check_cancelled(cancel)?;

    // Tempo: prefer the drum stem's pulse, fall back to every note onset.
    let bpm = estimate_bpm(&drum_onsets).or_else(|| estimate_bpm(&all_onsets));

    Ok(ImportResult {
        title,
        bpm,
        duration_secs,
        stems: transcriptions,
        separator_label: separator.effective_label(),
        transcriber_label: melodic.effective_label(),
    })
}

/// Applies a worker [`ImportResult`] — convenience re-export so callers do
/// not need to reach into the module tree.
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
        assert_eq!(result.stems.len(), 2);
        let melody = result
            .stems
            .iter()
            .find(|stem| stem.kind == StemKind::Other)
            .unwrap();
        assert!(
            melody.notes.iter().any(|note| note.pitch == 69),
            "440 Hz transcribed: {:?}",
            melody.notes
        );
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
        let bpm_before = project.transport.bpm;
        let _ = bpm_before;
        let tracks = crate::audio_to_midi::apply_import_result(&mut project, &result, true, false);
        assert_eq!(tracks.len(), 2);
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
    fn empty_stem_selection_defaults_to_all_four() {
        let config = PipelineConfig {
            source: AudioSource::File(std::path::PathBuf::from("unused.wav")),
            enabled_stems: Vec::new(),
            backend: SeparatorBackend::LocalOnnx,
            transcription: TranscriptionConfig::default(),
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
    // ONNX this would download the 316 MB HTDemucs model in `cargo test`, so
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
        assert_eq!(result.stems.len(), 1);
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
