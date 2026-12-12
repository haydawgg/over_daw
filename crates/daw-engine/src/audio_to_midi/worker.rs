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
) -> std::result::Result<Option<std::path::PathBuf>, String> {
    // No staging dir configured (or a degenerate empty stem) is an
    // expected no-op, not a failure; actual I/O failures are reported
    // so the caller can surface them as pipeline warnings instead of
    // silently losing the stem audio the review step relies on.
    let Some(dir) = config.audio_staging_dir.as_ref().map(|d| d.join("stems")) else {
        return Ok(None);
    };
    if audio.frames() == 0 || audio.sample_rate == 0 {
        return Ok(None);
    }
    std::fs::create_dir_all(&dir)
        .map_err(|err| format!("could not create {}: {err}", dir.display()))?;
    let path = dir.join(format!("{slug}-{stamp}-{}.wav", slugify(kind.label())));
    let left = &audio.channels[0];
    let right = audio.channels.get(1).unwrap_or(left);
    let mut interleaved = Vec::with_capacity(audio.frames() * 2);
    for (&l, &r) in left.iter().zip(right.iter()) {
        interleaved.push(l);
        interleaved.push(r);
    }
    crate::audio_input::write_recording_wav(&path, audio.sample_rate, &interleaved)
        .map_err(|err| format!("could not write {}: {err}", path.display()))?;
    Ok(Some(path))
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
    let source_audio = Some(Arc::new(super::review::SourceAudio::from_mix(
        &mix, cancel,
    )?));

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
            source_audio,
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
        let audio_stem_path = match save_stem_audio(config, stem.kind, &stem.audio, &slug, stamp) {
            Ok(path) => path,
            Err(err) => {
                let warning = format!(
                    "Could not save the {} stem audio for the review step: {err}",
                    stem.kind.label()
                );
                if !warnings.contains(&warning) {
                    warnings.push(warning.clone());
                    send(PipelineProgress::Warning(warning));
                }
                None
            }
        };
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
        source_audio,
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
