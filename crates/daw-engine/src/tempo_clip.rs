//! Offline preparation for audio clips that keep a fixed length in beats.

use std::sync::Arc;

use daw_core::{AudioClip, DecodedAudio, TempoMap};

use crate::audio_edit::{AudioEdit, AudioEditError, MAX_CLIP_FRAMES, process_audio_window};
use crate::audio_file::compute_waveform_peaks;

/// A render job keyed by its source buffer and the frame counts at each tempo boundary.
#[derive(Debug)]
pub struct TempoClipRender {
    pub clip_id: u64,
    source: Arc<DecodedAudio>,
    source_start: usize,
    spans: Vec<(usize, usize)>,
}

impl TempoClipRender {
    pub(crate) fn new(
        clip: &AudioClip,
        tempo: &TempoMap,
        source: &Arc<DecodedAudio>,
    ) -> Option<Self> {
        if !clip.follow_tempo {
            return None;
        }
        let rate = source.sample_rate;
        let start = tempo.tick_to_sample(clip.start_tick, rate);
        let end = tempo.tick_to_sample(clip.end_tick(), rate);
        let source_start = (clip.offset_secs * f64::from(rate)).round() as usize;
        let source_frames =
            ((clip.source_duration_secs(tempo) * f64::from(rate)).round() as usize).max(1);
        let mut spans = Vec::new();
        let mut source_offset = 0;
        let mut output_offset = start;
        let mut sample = start;
        while let Some(change) = tempo
            .next_change_sample(sample, rate)
            .filter(|&change| change < end)
        {
            sample = change;
            let tick_offset = tempo
                .sample_to_tick(change, rate)
                .saturating_sub(clip.start_tick);
            let fraction = tick_offset as f64 / clip.length_ticks.max(1) as f64;
            let source_boundary = (source_frames as f64 * fraction).round() as usize;
            if source_boundary > source_offset && source_boundary < source_frames {
                spans.push((
                    source_boundary - source_offset,
                    (change - output_offset) as usize,
                ));
                source_offset = source_boundary;
                output_offset = change;
            }
        }
        spans.push((
            source_frames - source_offset,
            end.saturating_sub(output_offset).max(1) as usize,
        ));
        if spans.iter().all(|&(input, output)| input == output) {
            return None;
        }
        Some(Self {
            clip_id: clip.id,
            source: Arc::clone(source),
            source_start,
            spans,
        })
    }

    pub(crate) fn matches(&self, other: &Self) -> bool {
        self.clip_id == other.clip_id
            && Arc::ptr_eq(&self.source, &other.source)
            && self.source_start == other.source_start
            && self.spans == other.spans
    }

    /// Prepares stereo PCM for the current song tempo off the audio callback.
    pub fn render(&self) -> Result<Arc<DecodedAudio>, AudioEditError> {
        if let [(source, target)] = self.spans.as_slice() {
            return process_audio_window(
                &self.source,
                self.source_start,
                *source,
                *target,
                AudioEdit::default(),
            );
        }
        let output_len = self
            .spans
            .iter()
            .fold(0_usize, |total, &(_, frames)| total.saturating_add(frames));
        if output_len > MAX_CLIP_FRAMES {
            return Err(AudioEditError::TooManyFrames);
        }
        let mut left = Vec::new();
        let mut right = Vec::new();
        for channel in [&mut left, &mut right] {
            channel
                .try_reserve_exact(output_len)
                .map_err(|_| AudioEditError::AllocationFailed)?;
        }
        let mut start = self.source_start;
        for &(source, target) in &self.spans {
            let audio =
                process_audio_window(&self.source, start, source, target, AudioEdit::default())?;
            left.extend_from_slice(&audio.left);
            right.extend_from_slice(&audio.right);
            start = start
                .checked_add(source)
                .ok_or(AudioEditError::TooManyFrames)?;
        }
        let peaks = compute_waveform_peaks(&left, &right);
        Ok(Arc::new(DecodedAudio {
            sample_rate: self.source.sample_rate,
            left,
            right,
            peaks,
        }))
    }
}
