use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, Sender, channel};

use super::beatbox::{self, Voice};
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
    /// A dry recording, transcribed without separation or layer splitting.
    SingleInstrument(StemKind),
    Melody,
    Drums,
    /// Vocal percussion, named by the person's own examples. `None` learns
    /// them from the start of the recording.
    Beatbox(Option<Voice>),
    /// 6-stem HTDemucs separation + per-stem Basic Pitch / spectral transcription.
    #[default]
    SixStemHybrid,
    /// MuScriptor transformer directly on the full mix (up to 35 GM instruments).
    MuScriptorMultiInstrument,
}

impl TranscriptionMode {
    pub const fn direct_kind(self) -> Option<StemKind> {
        match self {
            Self::SingleInstrument(kind) => Some(kind),
            Self::Melody => Some(StemKind::Vocals),
            Self::Drums | Self::Beatbox(_) => Some(StemKind::Drums),
            Self::SixStemHybrid | Self::MuScriptorMultiInstrument => None,
        }
    }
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
        if let Some(kind) = self.mode.direct_kind() {
            vec![kind]
        } else if self.enabled_stems.is_empty() {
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
    /// The sounds a beatbox recording opened with, to keep for the next one.
    Learned(Voice),
    Downloading(f32),
    SeparatingStems(f32),
    TranscribingStem(StemKind, f32),
    Ready(Box<ImportResult>),
    Cancelled,
    Error(String),
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Quality {
    Fast,
    #[default]
    Standard,
    CrossCheck,
}

pub fn spawn_pipeline(
    config: PipelineConfig,
) -> Result<(Receiver<PipelineProgress>, Arc<AtomicBool>)> {
    spawn_pipeline_with_quality(config, Quality::Standard)
}

pub fn spawn_pipeline_with_quality(
    config: PipelineConfig,
    quality: Quality,
) -> Result<(Receiver<PipelineProgress>, Arc<AtomicBool>)> {
    let (sender, receiver) = channel::<PipelineProgress>();
    let cancel = Arc::new(AtomicBool::new(false));
    let worker_cancel = Arc::clone(&cancel);
    std::thread::Builder::new()
        .name("overdaw-audio-to-midi".to_owned())
        .spawn(move || {
            let result = run_pipeline_default(&config, &worker_cancel, &sender, quality);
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
    quality: Quality,
) -> Result<ImportResult> {
    let separator: Box<dyn super::StemSeparator> = match &config.backend {
        SeparatorBackend::Api { endpoint } => Box::new(RemoteApiSeparator::new(endpoint.clone())),
        SeparatorBackend::LocalOnnx if quality == Quality::Fast => {
            Box::new(super::stems::HeuristicSeparator)
        }
        SeparatorBackend::LocalOnnx => Box::new(LocalOnnxSeparator::new()),
    };
    let melodic = local_melodic_transcriber_box();
    run_pipeline_quality(config, &*separator, &*melodic, cancel, progress, quality)
}

/// A separated stem this far below the loudest one is treated as empty.
/// On Slakh, empty vocal stems sat 50-60 dB below; every stem with real
/// content was within 32 dB.
const SILENT_STEM_BELOW_LOUDEST_DB: f32 = 40.0;

/// RMS level over all channels in dBFS.
fn level_db(audio: &AudioBuffer) -> f32 {
    let (sum, count) = audio
        .channels
        .iter()
        .flatten()
        .fold((0.0_f64, 0_usize), |(s, n), &x| {
            (s + f64::from(x) * f64::from(x), n + 1)
        });
    if count == 0 || sum <= 0.0 {
        return f32::NEG_INFINITY;
    }
    (10.0 * (sum / count as f64).log10()) as f32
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
    daw_engine::audio_input::write_recording_wav(&path, audio.sample_rate, &interleaved)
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
    run_pipeline_quality(
        config,
        separator,
        melodic,
        cancel,
        progress,
        Quality::Standard,
    )
}

fn run_pipeline_quality(
    config: &PipelineConfig,
    separator: &dyn super::StemSeparator,
    melodic: &dyn MelodicTranscriber,
    cancel: &AtomicBool,
    progress: &Sender<PipelineProgress>,
    quality: Quality,
) -> Result<ImportResult> {
    let send = |event: PipelineProgress| {
        let _ = progress.send(event);
    };
    // There is one way to name a voice's own sounds.
    let quality = match config.mode {
        TranscriptionMode::Beatbox(_) => Quality::Standard,
        _ => quality,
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
    let mut duration_secs = audio.duration_secs();
    if duration_secs > MAX_PIPELINE_DURATION_SECS {
        return Err(msg(format!(
            "audio is {:.1} minutes long; the in-memory pipeline supports at most \
             {:.0} minutes (split the file and import the parts)",
            duration_secs / 60.0,
            MAX_PIPELINE_DURATION_SECS / 60.0
        )));
    }
    let mut mix = prepare_for_separation_with_cancel(&audio, cancel)?;
    drop(audio);
    let voice = match config.mode {
        TranscriptionMode::Beatbox(None) => {
            let (voice, start) = beatbox::learn(&mix, &config.transcription)?;
            // The examples are not part of the beat, which then starts at once.
            let skip = ((start - 0.02).max(0.0) * f64::from(mix.sample_rate)) as usize;
            for channel in &mut mix.channels {
                channel.drain(..skip.min(channel.len()));
            }
            duration_secs = mix.duration_secs();
            send(PipelineProgress::Learned(voice));
            Some(voice)
        }
        TranscriptionMode::Beatbox(known) => known,
        _ => None,
    };
    let mut source_audio = super::review::SourceAudio::from_mix(&mix, cancel)?;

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
            source_audio: Some(Arc::new(source_audio)),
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
    let direct = config.mode.direct_kind();
    let stems = if direct.is_some() {
        Vec::new()
    } else {
        separator.separate(&mix, &enabled, cancel, &|frac| {
            send(PipelineProgress::SeparatingStems(frac));
        })?
    };
    check_cancelled(cancel)?;
    if direct.is_none() && stems.is_empty() {
        return Err(msg("stem separation produced no stems"));
    }
    let mut warnings: Vec<String> = Vec::new();
    let separator_label = if direct.is_some() {
        "Direct audio".to_owned()
    } else {
        separator.effective_label()
    };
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

    let mut guitar_energy = Vec::new();
    let mut piano_energy = Vec::new();
    let mut drum_label = None;
    let loudest_stem_db = stems
        .iter()
        .map(|s| level_db(&s.audio))
        .fold(f32::NEG_INFINITY, f32::max);
    // Consume separated buffers as we go. Direct input borrows the mix.
    let inputs = stems
        .into_iter()
        .map(|s| (s.kind, std::borrow::Cow::Owned(s.audio)))
        .chain(direct.map(|kind| (kind, std::borrow::Cow::Borrowed(&mix))));
    for (kind, mut input) in inputs {
        check_cancelled(cancel)?;
        let audio = input.as_ref();
        // Transcription normalizes its input, which turns a separator's
        // near-silent leakage into full-scale notes: an instrumental song's
        // vocal stem at -80 dB gave 170-250 false notes on Slakh.
        let silent =
            direct.is_none() && level_db(audio) < loudest_stem_db - SILENT_STEM_BELOW_LOUDEST_DB;
        if silent {
            let warning = format!(
                "The {} stem is over {SILENT_STEM_BELOW_LOUDEST_DB:.0} dB quieter than the loudest stem; no notes transcribed.",
                kind.label()
            );
            warnings.push(warning.clone());
            send(PipelineProgress::Warning(warning));
        }
        if direct.is_none() && !silent {
            match kind {
                StemKind::Guitar => guitar_energy = super::musical::chord_energy(audio),
                StemKind::Piano => piano_energy = super::musical::chord_energy(audio),
                _ => {}
            }
        }
        let settings = if direct.is_some() {
            config.transcription
        } else {
            config.transcription.relative_to(
                TranscriptionConfig::import_defaults(StemKind::Other),
                TranscriptionConfig::import_defaults(kind),
            )
        };
        let prepared_owned = if kind == StemKind::Drums || silent {
            None
        } else {
            Some(prepare_for_transcription_with_cancel(audio, cancel)?)
        };
        let prepared = prepared_owned.as_ref().unwrap_or(audio);
        // The correction editor cannot repeat a beatbox pass.
        if direct.is_some() && voice.is_none() {
            source_audio.settings =
                Some((quality, settings, config.mode == TranscriptionMode::Melody));
        }
        let mut output = if silent {
            super::transcribe::MelodicOutput {
                notes: Vec::new(),
                control_events: Vec::new(),
                warning: None,
            }
        } else if let Some(voice) = &voice {
            super::transcribe::MelodicOutput {
                notes: beatbox::transcribe(audio, voice, &settings),
                control_events: Vec::new(),
                warning: None,
            }
        } else {
            detect(
                quality,
                kind,
                prepared,
                melodic,
                &settings,
                cancel,
                &|frac| {
                    send(PipelineProgress::TranscribingStem(kind, frac));
                },
            )?
        };
        if kind == StemKind::Drums {
            drum_label = Some(if voice.is_some() {
                "Your beatbox sounds"
            } else if quality == Quality::Fast || output.warning.is_some() {
                "DSP drums"
            } else {
                "OaF drums (ONNX)"
            });
        }
        if config.mode == TranscriptionMode::Melody {
            output.notes = super::transcribe::enforce_monophonic(
                output.notes,
                config.transcription.sanitized().min_note_secs,
            );
        }
        if let Some(warning) = &output.warning
            && !warnings.contains(warning)
        {
            warnings.push(warning.clone());
            send(PipelineProgress::Warning(warning.clone()));
        }
        // Pre-cleanup (overlap trim + guitar cap, no key pruning) so the
        // profile/split below are measured on cleaned notes, not ghosts.
        if kind.is_melodic() {
            super::cleanup_melodic_notes(kind, &mut output.notes, None, false);
            let minimum = settings.sanitized().min_note_secs;
            output.notes.retain(|n| n.duration_secs() >= minimum);
        }
        if kind == StemKind::Vocals {
            output.notes = super::transcribe::consolidate_sung_notes(
                std::mem::take(&mut output.notes),
                &prepared.channels[0],
                prepared.sample_rate,
            );
        }
        if quality == Quality::CrossCheck
            && let Some(warning) = super::expression::refine(kind, prepared, &mut output, cancel)?
        {
            send(PipelineProgress::Warning(warning.clone()));
            warnings.push(warning);
        }
        if direct.is_none() && !silent {
            // Save the detector input while it is available, even for MIDI-only imports.
            let mut isolated = match prepared_owned {
                Some(mono) => super::review::SourceAudio::from_mono(mono, cancel)?,
                None => super::review::SourceAudio::from_mix(audio, cancel)?,
            };
            isolated.settings = Some((quality, settings, false));
            source_audio.stems.insert(kind, Arc::new(isolated));
        }
        let profile = StemProfile::analyze(audio, &output.notes);
        let role = InstrumentRole::classify(kind, &profile);
        // Batch 2: persist the isolated stem audio (and, for drums, a sampled
        // kit) while the buffers are still alive, for the review step.
        if config.audio_staging_dir.is_some()
            && let std::borrow::Cow::Owned(stem) = &mut input
        {
            separator.prepare_playback(&mix, kind, stem, cancel)?;
        }
        let audio = input.as_ref();
        let audio_stem_path = match save_stem_audio(config, kind, audio, &slug, stamp) {
            Ok(path) => path,
            Err(err) => {
                let warning = format!(
                    "Could not save the {} stem audio for the review step: {err}",
                    kind.label()
                );
                if !warnings.contains(&warning) {
                    warnings.push(warning.clone());
                    send(PipelineProgress::Warning(warning));
                }
                None
            }
        };
        let extracted_drum_kit = match &config.audio_staging_dir {
            Some(staging) if kind == StemKind::Drums => super::extract_song_drum_kit(
                &staging.join("kits"),
                &title,
                audio,
                &output.notes,
                cancel,
            ),
            _ => None,
        };

        // If "Other" clearly mixes sustained chords with an upper melody, split into 2 tracks!
        if direct.is_none()
            && kind == StemKind::Other
            && let Some((pad_notes, lead_notes)) = split_other_layers(&output.notes)
        {
            let mut pad_profile = StemProfile::analyze(audio, &pad_notes);
            let mut lead_profile = StemProfile::analyze(audio, &lead_notes);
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
            kind,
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
    if direct.is_none() {
        if quality == Quality::CrossCheck || separator.uses_overlapping_bands() {
            let copies = super::musical::collapse_band_copies(&mut transcriptions);
            if copies > 0 {
                warnings.push(format!(
                    "Filtered {copies} notes repeated across three or more stems."
                ));
            }
        }
        let removed = super::musical::remove_stem_bleed(&mut transcriptions);
        if removed > 0 {
            warnings.push(format!(
                "Filtered {removed} likely duplicate notes on quieter stems."
            ));
        }
        let filtered =
            super::musical::filter_mix_attacks(&mut transcriptions, &source_audio, cancel)?;
        if filtered > 0 {
            warnings.push(format!(
                "Filtered {filtered} likely repeated or leaked accompaniment notes."
            ));
        }
        let moved = super::musical::assign_chord_notes(
            &mut transcriptions,
            &guitar_energy,
            &piano_energy,
            cancel,
        )?;
        if moved > 0 {
            warnings.push(format!(
                "Reassigned {moved} chord notes between guitar and piano."
            ));
        }
    }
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
    let (bpm, beat_phase_secs) = match audio_tempo {
        Some((bpm, phase)) => (Some(bpm), phase),
        None => {
            let estimate = |drums_only: bool| {
                let mut starts: Vec<_> = transcriptions
                    .iter()
                    .filter(|s| !drums_only || s.is_drum)
                    .flat_map(|s| s.notes.iter().map(|n| n.start_secs))
                    .collect();
                starts.sort_by(f64::total_cmp);
                estimate_bpm(&starts)
            };
            (estimate(true).or_else(|| estimate(false)), 0.0)
        }
    };
    let tempo_source = rhythm_audio.as_ref().unwrap_or(&mix);
    let tempo_points = bpm.map_or_else(Vec::new, |b| {
        super::extract_tempo_points(tempo_source, b, beat_phase_secs, 4)
    });

    Ok(ImportResult {
        source_audio: Some(Arc::new(source_audio)),
        title,
        bpm,
        beat_phase_secs,
        duration_secs,
        stems: transcriptions,
        separator_label,
        transcriber_label: match quality {
            Quality::Fast => "Fast local DSP".to_owned(),
            Quality::CrossCheck => format!(
                "{} + DSP cross-check",
                if enabled.len() == 1 && drum_label.is_some() {
                    drum_label.unwrap_or_default().to_owned()
                } else {
                    melodic.effective_label()
                }
            ),
            Quality::Standard => match drum_label {
                Some(label) if enabled.len() == 1 => label.to_owned(),
                Some(label) => format!("{} + {label}", melodic.effective_label()),
                None => melodic.effective_label(),
            },
        },
        detected_key,
        tempo_points,
        warnings,
    })
}

/// Compare a second, half-hop-shifted spectral pass with the primary
/// detector. Disagreement flags a note for review instead of deleting it.
pub(super) fn detect(
    quality: Quality,
    kind: StemKind,
    audio: &AudioBuffer,
    model: &dyn MelodicTranscriber,
    settings: &TranscriptionConfig,
    cancel: &AtomicBool,
    progress: &dyn Fn(f32),
) -> Result<super::MelodicOutput> {
    use super::transcribe::{MelodicOutput, SpectralMelodicTranscriber, transcribe_drums};
    let dsp = settings.relative_to(
        TranscriptionConfig::import_defaults(kind),
        TranscriptionConfig::default(),
    );
    let local = |input: &AudioBuffer, cb: &dyn Fn(f32)| {
        if kind == StemKind::Drums {
            Ok(MelodicOutput {
                notes: transcribe_drums(input, &dsp, cancel, cb)?,
                ..Default::default()
            })
        } else {
            transcribe_stem_detailed(kind, input, &SpectralMelodicTranscriber, &dsp, cancel, cb)
        }
    };
    if quality == Quality::Fast {
        return local(audio, progress);
    }
    let scale = if quality == Quality::CrossCheck {
        0.65
    } else {
        1.
    };
    let mut out = transcribe_stem_detailed(kind, audio, model, settings, cancel, &|f| {
        progress(scale * f)
    })?;
    if quality == Quality::CrossCheck && !out.notes.is_empty() {
        check_cancelled(cancel)?;
        let pad = if kind == StemKind::Drums {
            audio.sample_rate as usize * 128 / 22050
        } else {
            256
        };
        let rate = audio.sample_rate.max(1) as usize;
        let offset = pad as f64 / rate as f64;
        let mut check = MelodicOutput::default();
        // Only the secondary pass is chunked. Keep one second of context
        // on each side and assign each attack to exactly one core window.
        let size = 30 * rate;
        for core in (0..audio.frames()).step_by(size) {
            check_cancelled(cancel)?;
            let from = core.saturating_sub(rate);
            let stop = (core + size).min(audio.frames());
            let to = (stop + rate).min(audio.frames());
            let mut samples = vec![0.; pad + to - from];
            for channel in &audio.channels {
                for (dst, src) in samples[pad..].iter_mut().zip(&channel[from..to]) {
                    *dst += src / audio.channels.len() as f32;
                }
            }
            let shifted = AudioBuffer::new(audio.sample_rate, vec![samples]);
            let part = local(&shifted, &|f| {
                progress(
                    scale
                        + (1. - scale) * (core as f32 + f * (stop - core) as f32)
                            / audio.frames() as f32,
                )
            })?;
            for mut n in part.notes {
                n.start_secs += from as f64 / rate as f64;
                n.end_secs += from as f64 / rate as f64;
                let at = (n.start_secs - offset) * rate as f64;
                if (core == 0 || at >= core as f64) && at < stop as f64 {
                    check.notes.push(n);
                }
            }
        }
        check
            .notes
            .sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
        let mut used = vec![false; check.notes.len()];
        for n in &mut out.notes {
            let at = n.start_secs + offset;
            let first = check.notes.partition_point(|m| m.start_secs < at - 0.05);
            let support = check.notes[first..]
                .iter()
                .enumerate()
                .take_while(|(_, m)| m.start_secs <= at + 0.05)
                .filter(|(i, m)| !used[first + i] && m.pitch == n.pitch)
                .min_by(|(_, a), (_, b)| {
                    (a.start_secs - at)
                        .abs()
                        .total_cmp(&(b.start_secs - at).abs())
                });
            let strength = n.confidence.unwrap_or(0.5);
            if let Some((i, m)) = support {
                used[first + i] = true;
                let attack = (1. - (m.start_secs - at).abs() / 0.05) as f32;
                let duration = (m.duration_secs().min(n.duration_secs())
                    / m.duration_secs().max(n.duration_secs()).max(0.001))
                    as f32;
                n.confidence = Some(0.5 + 0.5 * strength * (0.6 + 0.2 * attack + 0.2 * duration));
                n.velocity = ((3 * u16::from(n.velocity) + u16::from(m.velocity) + 2) / 4) as u8;
            } else {
                // Strong original evidence can stand alone, especially
                // when dense chords mask quiet strings in the DSP pass.
                n.confidence = Some(strength * 0.85);
            }
        }
        if kind == StemKind::Piano
            && audio.sample_rate == 22050
            && let [mono] = audio.channels.as_slice()
        {
            out.notes
                .sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
            let ends: Vec<_> = out.notes.iter().map(|n| n.end_secs).collect();
            super::transcribe::follow_piano_releases(&mut out.notes, mono, cancel)?;
            super::expression::pedal(&mut out, &ends);
        }
    }
    progress(1.);
    Ok(out)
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
    use crate::ingest::decode_local_file;
    use crate::stems::{Stem, StemSeparator};
    use crate::transcribe::SpectralMelodicTranscriber;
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
            audio: &crate::AudioBuffer,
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
            _audio: &crate::AudioBuffer,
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
    fn only_separated_imports_check_sustain_fragments_against_the_mix() {
        use crate::TranscribedNote;

        struct Fragmented;
        impl MelodicTranscriber for Fragmented {
            fn label(&self) -> &'static str {
                "fragmented melody"
            }

            fn transcribe_melodic(
                &self,
                _: &AudioBuffer,
                _: &TranscriptionConfig,
                _: &AtomicBool,
                _: &dyn Fn(f32),
            ) -> Result<Vec<TranscribedNote>> {
                Ok([(69, 0., 0.12), (69, 0.12, 0.23), (72, 0.45, 0.8)]
                    .map(|(pitch, start_secs, end_secs)| TranscribedNote {
                        pitch,
                        velocity: 90,
                        start_secs,
                        end_secs,
                        confidence: None,
                        pitch_bend: None,
                    })
                    .to_vec())
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fragment.wav");
        write_tone_wav(&path);
        let mut config = config_for(path);
        config.enabled_stems = vec![StemKind::Piano];
        let run = |config: &PipelineConfig| {
            let result = run_pipeline(
                config,
                &PassthroughSeparator,
                &Fragmented,
                &AtomicBool::new(false),
                &channel().0,
            )
            .unwrap();
            result.stems[0]
                .notes
                .iter()
                .map(|n| n.pitch)
                .collect::<Vec<_>>()
        };
        assert_eq!(run(&config), [69, 72]);
        config.mode = TranscriptionMode::SingleInstrument(StemKind::Piano);
        assert_eq!(run(&config), [69, 69, 72]);
    }

    #[test]
    fn silent_stem_level_is_far_below_a_real_one() {
        let tone = AudioBuffer::new(44_100, vec![vec![0.1; 4_410], vec![0.1; 4_410]]);
        let leak = AudioBuffer::new(44_100, vec![vec![1e-4; 4_410], vec![1e-4; 4_410]]);
        assert!((level_db(&tone) + 20.0).abs() < 0.01);
        assert!(level_db(&leak) < level_db(&tone) - SILENT_STEM_BELOW_LOUDEST_DB);
        assert_eq!(
            level_db(&AudioBuffer::new(44_100, vec![])),
            f32::NEG_INFINITY
        );
    }

    #[test]
    fn a_beatbox_take_teaches_its_sounds_once_and_leaves_only_the_beat() {
        let (audio, truth) = beatbox::tests::lesson(beatbox::tests::MOUTHS[1]);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("beat.wav");
        let interleaved: Vec<f32> = audio.channels[0].iter().flat_map(|&s| [s, s]).collect();
        daw_engine::write_recording_wav(&path, audio.sample_rate, &interleaved).unwrap();
        let mut config = config_for(path);
        let mut run = |known| {
            config.mode = TranscriptionMode::Beatbox(known);
            let (tx, rx) = channel();
            let result = run_pipeline(
                &config,
                &FailingSeparator,
                &SpectralMelodicTranscriber,
                &AtomicBool::new(false),
                &tx,
            )
            .unwrap();
            let learned = drain(&rx).into_iter().find_map(|event| match event {
                PipelineProgress::Learned(voice) => Some(voice),
                _ => None,
            });
            (result.stems[0].notes.clone(), learned)
        };
        let (beat, learned) = run(None);
        assert!(learned.is_some());
        let named: Vec<_> = beat.iter().map(|note| note.pitch).collect();
        let expected: Vec<_> = truth.iter().map(|&(_, pitch)| pitch).collect();
        assert_eq!(named, expected);
        assert!(beat[0].start_secs < 0.05, "the examples are cut away");

        // The same recording with the sounds already known: nothing is cut.
        let (all, again) = run(learned);
        assert_eq!((all.len(), again), (truth.len() + 12, None));
    }

    #[test]
    fn direct_modes_ignore_stem_selection_and_remote_separator() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("solo.wav");
        write_tone_wav(&path);
        let mut config = config_for(path);
        config.backend = SeparatorBackend::Api {
            endpoint: String::new(),
        };
        let mut modes = vec![
            TranscriptionMode::SingleInstrument(StemKind::Other),
            TranscriptionMode::Melody,
        ];
        if !cfg!(feature = "neural") {
            modes.push(TranscriptionMode::Drums);
        }
        for mode in modes {
            config.mode = mode;
            let (tx, rx) = channel();
            let result = run_pipeline(
                &config,
                &FailingSeparator,
                &SpectralMelodicTranscriber,
                &AtomicBool::new(false),
                &tx,
            )
            .unwrap();
            assert_eq!(result.stems.len(), 1);
            assert_eq!(Some(result.stems[0].kind), mode.direct_kind());
            assert!(
                !drain(&rx)
                    .iter()
                    .any(|p| matches!(p, PipelineProgress::SeparatingStems(_)))
            );
            if mode == TranscriptionMode::Drums {
                assert_eq!(result.transcriber_label, "DSP drums");
            } else {
                assert!(result.stems[0].notes.iter().any(|n| n.pitch == 69));
            }
        }
    }

    #[test]
    fn cross_check_keeps_primary_timings_and_scores_support() {
        let cancel = AtomicBool::new(false);
        let model = SpectralMelodicTranscriber;
        let audio = AudioBuffer::new(
            22050,
            vec![
                (0..22050)
                    .map(|i| (i as f32 * 440. * std::f32::consts::TAU / 22050.).sin() * 0.6)
                    .collect(),
            ],
        );
        let run = |quality| {
            detect(
                quality,
                StemKind::Piano,
                &audio,
                &model,
                &TranscriptionConfig::import_defaults(StemKind::Piano),
                &cancel,
                &|_| {},
            )
            .unwrap()
            .notes
        };
        let base = run(Quality::Standard);
        let verified = run(Quality::CrossCheck);
        assert_eq!(base.len(), verified.len());
        assert!(
            verified
                .iter()
                .any(|n| n.pitch == 69 && n.confidence.unwrap() >= 0.5)
        );
        for (a, b) in base.iter().zip(verified) {
            assert_eq!((a.pitch, a.start_secs), (b.pitch, b.start_secs));
            assert!(b.end_secs >= a.end_secs);
        }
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
        let source = result.source_audio.as_ref().unwrap();
        assert!(source.stems.contains_key(&StemKind::Other));
        assert!(source.stems.contains_key(&StemKind::Drums));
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
        let tracks = crate::apply_import_result(&mut project, &result, true, false);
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
        assert!(matches!(err, crate::AudioToMidiError::Cancelled));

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
    #[cfg(not(feature = "neural"))]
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
        let _: &crate::transcribe::TranscribedNote = result.stems[0]
            .notes
            .first()
            .expect("at least one transcribed note");
    }

    #[cfg(not(feature = "neural"))]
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
