//! Review source and clip-local analysis. No source file or project
//! media is written. The review owns this snapshot until commit or discard.
use super::{
    AudioBuffer, ImportResult, InstrumentRole, Result, StemKind, StemProfile, StemTranscription,
    TranscriptionConfig, check_cancelled, ingest, msg, transcribe, worker,
};
use daw_core::{AudioClip, DecodedAudio, TempoMap};
use std::sync::{Arc, atomic::AtomicBool};

/// Long review tracks live in private temporary files so inactive stems
/// can be paged out independently. No project media is created.
#[derive(Debug)]
pub enum Samples {
    Memory(Vec<f32>),
    File(memmap2::Mmap),
}

impl Samples {
    fn store(samples: Vec<f32>, cancel: &AtomicBool) -> Result<Self> {
        use std::io::Write;
        if samples.len() <= 2_000_000 {
            return Ok(Self::Memory(samples));
        }
        let mut file = tempfile::tempfile()?;
        let mut bytes = Vec::with_capacity(65536);
        for block in samples.chunks(16384) {
            check_cancelled(cancel)?;
            bytes.clear();
            for sample in block {
                bytes.extend_from_slice(&sample.to_ne_bytes());
            }
            file.write_all(&bytes)?;
        }
        // SAFETY: the private temporary file is fully written. Its only
        // handle is dropped here and no writer can subsequently resize it.
        let map = unsafe { memmap2::Mmap::map(&file)? };
        Ok(Self::File(map))
    }
}
impl std::ops::Deref for Samples {
    type Target = [f32];
    fn deref(&self) -> &Self::Target {
        match self {
            Self::Memory(v) => v,
            Self::File(map) => {
                // SAFETY: all bit patterns are valid f32 values. align_to
                // supplies a correctly aligned slice bounded by the mapping.
                let (prefix, data, suffix) = unsafe { map.align_to::<f32>() };
                debug_assert!(prefix.is_empty() && suffix.is_empty());
                data
            }
        }
    }
}

#[derive(Debug)]
pub struct SourceAudio {
    pub settings: Option<(worker::Quality, TranscriptionConfig, bool)>,
    pub samples: Samples,
    /// Analysis signals before playback-only refinement. Only present on the mix.
    pub stems: std::collections::HashMap<StemKind, Arc<SourceAudio>>,
    pub rate: u32,
    /// Absolute mono peaks, one per 128 samples.
    pub peaks: Vec<f32>,
}

impl SourceAudio {
    pub fn from_mix(mix: &AudioBuffer, cancel: &AtomicBool) -> Result<Self> {
        let audio =
            ingest::resample_with_cancel(mix, ingest::TRANSCRIPTION_SAMPLE_RATE, 1, Some(cancel))?;
        Self::from_mono(audio, cancel)
    }

    pub(super) fn from_mono(mut audio: AudioBuffer, cancel: &AtomicBool) -> Result<Self> {
        let samples = audio
            .channels
            .pop()
            .ok_or_else(|| msg("No source channel"))?;
        let peaks = samples
            .chunks(128)
            .map(|c| c.iter().fold(0f32, |peak, x| peak.max(x.abs())))
            .collect();
        Ok(Self {
            settings: None,
            stems: Default::default(),
            samples: Samples::store(samples, cancel)?,
            rate: audio.sample_rate,
            peaks,
        })
    }

    pub fn interval(&self, start: f64, end: f64) -> &[f32] {
        let frame = |s: f64| ((s * self.rate as f64).round() as usize).min(self.samples.len());
        self.samples
            .get(frame(start)..frame(end))
            .unwrap_or_default()
    }

    /// Reuse import settings when available. Clip-only analysis stays local.
    pub fn analyze(
        &self,
        kind: StemKind,
        span: (f64, f64),
        config: &TranscriptionConfig,
        cancel: &AtomicBool,
    ) -> Result<Vec<super::TranscribedNote>> {
        Ok(self.analyze_detailed(kind, span, config, cancel)?.notes)
    }

    pub fn analyze_detailed(
        &self,
        kind: StemKind,
        span: (f64, f64),
        config: &TranscriptionConfig,
        cancel: &AtomicBool,
    ) -> Result<super::MelodicOutput> {
        check_cancelled(cancel)?;
        if self.rate == 0 || !span.0.is_finite() || !span.1.is_finite() {
            return Err(msg("Invalid audio selection"));
        }
        let span = (
            span.0.max(0.),
            span.1.min(self.samples.len() as f64 / self.rate as f64),
        );
        let samples = self.interval(span.0, span.1);
        if samples.is_empty() {
            return Err(msg("Empty audio selection"));
        }
        let audio = AudioBuffer::new(self.rate, vec![samples.to_vec()]);
        let mut result = if let Some((quality, _, solo)) = self.settings {
            let model = transcribe::local_melodic_transcriber_box();
            let mut out = worker::detect(
                quality,
                kind,
                &audio,
                model.as_ref(),
                config,
                cancel,
                &|_| {},
            )?;
            if solo {
                out.notes =
                    transcribe::enforce_monophonic(out.notes, config.sanitized().min_note_secs);
            }
            if kind.is_melodic() {
                super::cleanup_melodic_notes(kind, &mut out.notes, None, false);
                out.notes
                    .retain(|n| n.duration_secs() >= config.sanitized().min_note_secs);
            }
            if kind == StemKind::Vocals {
                out.notes = transcribe::consolidate_sung_notes(out.notes, samples, self.rate);
            }
            if quality == worker::Quality::CrossCheck
                && let Some(warning) = super::expression::refine(kind, &audio, &mut out, cancel)?
            {
                out.warning = Some(warning);
            }
            out
        } else if kind == StemKind::Drums {
            super::MelodicOutput {
                notes: transcribe::transcribe_drums(&audio, config, cancel, &|_| {})?,
                ..Default::default()
            }
        } else {
            transcribe::transcribe_stem_detailed(
                kind,
                &audio,
                &transcribe::SpectralMelodicTranscriber,
                config,
                cancel,
                &|_| {},
            )?
        };
        for n in &mut result.notes {
            n.start_secs += span.0;
            n.end_secs = (n.end_secs + span.0).min(span.1);
        }
        result.notes.retain(|n| n.end_secs > n.start_secs);
        for event in &mut result.control_events {
            event.0 = (event.0 + span.0).min(span.1);
        }
        Ok(result)
    }
}

/// Move a stereo render into the session cache without decoding its WAV again.
pub fn into_decoded_stereo(audio: AudioBuffer) -> Result<DecodedAudio> {
    let [left, right]: [Vec<f32>; 2] = audio
        .channels
        .try_into()
        .map_err(|_| msg("Expected a stereo render"))?;
    let peaks = daw_engine::audio_file::compute_waveform_peaks(&left, &right);
    Ok(DecodedAudio::from_channels(
        audio.sample_rate,
        left,
        right,
        peaks,
    ))
}

/// Render the arranged, pre-mixer window, repeating only the audible part of
/// the last cycle. Reuse the engine's warp, stretch and transpose preparation.
pub fn clip_audio(
    clip: &AudioClip,
    tempo: &TempoMap,
    source: &Arc<DecodedAudio>,
    cancel: &AtomicBool,
) -> Result<AudioBuffer> {
    let rate = source.sample_rate;
    check_cancelled(cancel)?;
    if rate == 0 {
        return Err(msg("Invalid source sample rate"));
    }
    let sample = |tick| tempo.tick_to_sample(tick, rate);
    let frames = sample(clip.end_tick()).saturating_sub(sample(clip.start_tick));
    if frames == 0
        || frames as f64 > worker::MAX_PIPELINE_DURATION_SECS * rate as f64
        || frames > daw_engine::MAX_CLIP_FRAMES as u64
    {
        return Err(msg(
            "Choose a non-empty clip of at most 15 minutes within the audio render limit",
        ));
    }
    let mut channels = [
        Vec::with_capacity(frames as usize),
        Vec::with_capacity(frames as usize),
    ];
    let mut start = clip.start_tick;
    let cycle = if clip.looped {
        clip.loop_cycle_ticks()
    } else {
        clip.length_ticks
    };
    if clip.length_ticks.div_ceil(cycle) > daw_core::MAX_LOOP_ITERATIONS_PER_CLIP {
        return Err(msg("Too many loop repetitions"));
    }
    while start < clip.end_tick() {
        check_cancelled(cancel)?;
        let end = start.saturating_add(cycle).min(clip.end_tick());
        let count = sample(end).saturating_sub(sample(start)) as usize;
        let rendered = daw_engine::TempoClipRender::for_cycle(clip, tempo, source, start, end)
            .map(|job| job.render())
            .transpose()
            .map_err(|e| msg(e.to_string()))?;
        let audio = rendered.as_ref().unwrap_or(source);
        let offset = if rendered.is_some() {
            0
        } else {
            (clip.offset_secs * rate as f64).round() as usize
        };
        let speed = if rendered.is_some() {
            1.
        } else {
            daw_engine::tempo_clip_direct_rate(clip, tempo, start, end, cycle)
        };
        let left = audio.left_slice();
        let right = audio.right_slice();
        for i in 0..count {
            if i % 65536 == 0 {
                check_cancelled(cancel)?;
            }
            let pos = i as f64 * speed;
            let frame = offset.saturating_add(pos as usize);
            let frac = pos.fract() as f32;
            let value = |channel: &[f32]| {
                let a = channel.get(frame).copied().unwrap_or(0.);
                let b = channel.get(frame.saturating_add(1)).copied().unwrap_or(a);
                a + (b - a) * frac
            };
            channels[0].push(value(left));
            channels[1].push(value(right));
        }
        start = end;
    }
    let fade_in = sample(clip.start_tick.saturating_add(clip.fade_in_ticks))
        .saturating_sub(sample(clip.start_tick));
    let fade_out = sample(clip.end_tick())
        .saturating_sub(sample(clip.end_tick().saturating_sub(clip.fade_out_ticks)));
    for i in 0..frames as usize {
        if i % 65536 == 0 {
            check_cancelled(cancel)?;
        }
        let mut gain = clip.gain;
        if fade_in > 0 {
            gain *= clip.fade_in_curve.eval(i as f32 / fade_in as f32);
        }
        if fade_out > 0 {
            gain *= clip
                .fade_out_curve
                .eval((frames - i as u64) as f32 / fade_out as f32);
        }
        channels[0][i] *= gain;
        channels[1][i] *= gain;
    }
    Ok(AudioBuffer::new(rate, channels.into()))
}

pub fn analyze_clip(
    clip: &AudioClip,
    tempo: &TempoMap,
    source: &Arc<DecodedAudio>,
    kind: StemKind,
    cancel: &AtomicBool,
) -> Result<ImportResult> {
    let audio = clip_audio(clip, tempo, source, cancel)?;
    let duration_secs = audio.duration_secs();
    let source_audio = Arc::new(SourceAudio::from_mix(&audio, cancel)?);
    let notes = source_audio.analyze(
        kind,
        (0., duration_secs),
        &TranscriptionConfig::default(),
        cancel,
    )?;
    let profile = StemProfile::analyze(&audio, &notes);
    let role = InstrumentRole::classify(kind, &profile);
    let stem = StemTranscription {
        kind,
        name: clip.name.clone(),
        role,
        gm_program: role.gm_program(),
        is_drum: kind == StemKind::Drums,
        profile,
        notes,
        control_events: vec![],
        audio_stem_path: None,
        extracted_drum_kit: None,
    };
    Ok(ImportResult {
        title: clip.name.clone(),
        source_audio: Some(source_audio),
        bpm: None,
        beat_phase_secs: 0.,
        duration_secs,
        stems: vec![stem],
        separator_label: "Clip window".into(),
        transcriber_label: "Local DSP".into(),
        detected_key: None,
        tempo_points: vec![],
        warnings: vec![],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_audio_respects_offset_loops_gain_fades_and_repitch() {
        let mut project = daw_core::Project::demo_4bar();
        let track = project.tracks[0].id;
        let id = project
            .add_audio_clip(track, "Take", "take.wav", 960, 2400)
            .unwrap();
        let clip = project.audio_clip_mut(track, id).unwrap();
        clip.offset_secs = 0.1;
        clip.looped = true;
        clip.loop_length_ticks = Some(960);
        clip.gain = 0.5;
        clip.fade_in_ticks = 96;
        clip.fade_out_ticks = 96;
        clip.stretch_mode = daw_core::StretchMode::Repitch;
        clip.pitch_semitones = 12;
        let data = (0..1500).map(|i| i as f32 / 2000.).collect();
        let source = Arc::new(DecodedAudio::from_channels(
            1000,
            data,
            vec![0.; 1500],
            vec![],
        ));
        let tempo = TempoMap::constant(120.);
        let audio = clip_audio(clip, &tempo, &source, &AtomicBool::new(false)).unwrap();
        assert!(audio.channels[1].iter().all(|&s| s == 0.));
        let mono = audio.mono();
        assert_eq!(mono.len(), 1250);
        assert_eq!(mono[0], 0.);
        for i in [100, 600, 1100] {
            assert!((mono[i] - 0.0375).abs() < 1e-6);
        }
        assert!(mono[1249] < mono[1199]);
        assert!(clip_audio(clip, &tempo, &source, &AtomicBool::new(true)).is_err());
        clip.length_ticks = 5000;
        clip.loop_length_ticks = Some(1);
        assert!(clip_audio(clip, &tempo, &source, &AtomicBool::new(false)).is_err());
    }

    #[test]
    fn large_review_samples_are_file_backed_and_cancellable() {
        let flag = AtomicBool::new(false);
        let mut samples = vec![0.; 2_000_001];
        samples[2_000_000] = -0.75;
        let mapped = Samples::store(samples, &flag).unwrap();
        assert!(matches!(mapped, Samples::File(_)));
        assert_eq!(mapped[2_000_000], -0.75);
        flag.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(Samples::store(vec![0.; 2_000_001], &flag).is_err());
    }

    #[test]
    fn local_detection_is_bounded_scored_and_cancellable() {
        let data = (0..22050)
            .map(|i| (std::f32::consts::TAU * 440. * i as f32 / 22050.).sin() * 0.6)
            .collect();
        let cancel = AtomicBool::new(false);
        let source = SourceAudio::from_mix(&AudioBuffer::new(22050, vec![data]), &cancel).unwrap();
        assert_eq!(source.interval(-1., 2.).len(), 22050);
        let detect = |span| {
            source.analyze(
                StemKind::Piano,
                span,
                &TranscriptionConfig::default(),
                &cancel,
            )
        };
        assert!(detect((f64::NAN, 1.)).is_err());
        assert!(detect((0.9, 0.1)).is_err());
        let notes = detect((0.1, 2.)).unwrap();
        assert!(notes.iter().any(|n| n.pitch.abs_diff(69) <= 1), "{notes:?}");
        assert!(notes.iter().all(|n| n.start_secs >= 0.1
            && n.start_secs < n.end_secs
            && n.end_secs <= 1.
            && n.confidence.is_some_and(|v| (0.0..=1.).contains(&v))));
        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(detect((0., 1.)).is_err());
    }
}
