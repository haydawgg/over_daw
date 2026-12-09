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
        if !clip.warp_markers.is_empty() {
            return Self::from_warp_markers(clip, tempo, source);
        }
        if !clip.follow_tempo {
            return None;
        }
        let rate = source.sample_rate;
        let start = tempo.tick_to_sample(clip.start_tick, rate);
        // Looped clips render one loop cycle cleanly; the engine repeats
        // the rendered cycle across the clip's full length.
        let window_end_tick = if clip.looped {
            clip.start_tick.saturating_add(clip.loop_cycle_ticks())
        } else {
            clip.end_tick()
        };
        let end = tempo.tick_to_sample(window_end_tick, rate);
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
            let fraction = tick_offset as f64 / (window_end_tick - clip.start_tick).max(1) as f64;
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

    /// Warp-marker spans: each adjacent marker pair (plus clip bounds)
    /// defines a `(source_frames, target_frames)` span for the stretcher.
    fn from_warp_markers(
        clip: &AudioClip,
        tempo: &TempoMap,
        source: &Arc<DecodedAudio>,
    ) -> Option<Self> {
        let rate = source.sample_rate;
        let source_start = (clip.offset_secs * f64::from(rate)).round() as usize;
        let source_frames_total =
            ((clip.source_duration_secs(tempo) * f64::from(rate)).round() as usize).max(1);
        // Boundary points (absolute tick, source secs within the clip window).
        let window_end_tick = if clip.looped {
            clip.start_tick.saturating_add(clip.loop_cycle_ticks())
        } else {
            clip.end_tick()
        };
        let mut points: Vec<(u64, f64)> = Vec::with_capacity(clip.warp_markers.len() + 2);
        points.push((clip.start_tick, clip.offset_secs));
        for marker in &clip.warp_markers {
            if marker.clip_tick > clip.start_tick && marker.clip_tick < window_end_tick {
                points.push((marker.clip_tick, marker.source_secs));
            }
        }
        points.push((
            window_end_tick,
            clip.offset_secs + clip.source_duration_secs(tempo),
        ));
        points.sort_by_key(|(tick, _)| *tick);
        let mut spans: Vec<(usize, usize)> = Vec::new();
        for pair in points.windows(2) {
            let (tick0, secs0) = pair[0];
            let (tick1, secs1) = pair[1];
            let src = ((secs1 - secs0) * f64::from(rate)).round() as usize;
            let dst = tempo
                .tick_to_sample(tick1, rate)
                .saturating_sub(tempo.tick_to_sample(tick0, rate)) as usize;
            if src > 0 && dst > 0 {
                spans.push((src, dst));
            }
        }
        let _ = source_frames_total;
        if spans.is_empty() || spans.iter().all(|&(input, output)| input == output) {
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

#[cfg(test)]
mod tests {
    use daw_core::{PPQ, Project, TempoPoint};

    use super::*;

    const RATE: u32 = 1_000;

    fn source(seconds: usize) -> Arc<DecodedAudio> {
        let left: Vec<f32> = (0..seconds * RATE as usize)
            .map(|i| (i as f32 * 0.05).sin() * 0.5)
            .collect();
        Arc::new(DecodedAudio {
            sample_rate: RATE,
            right: left.clone(),
            left,
            peaks: Vec::new(),
        })
    }

    /// Four beats at 120 BPM: two seconds of audio over 4 * PPQ ticks.
    fn following_clip(tempo: &TempoMap) -> AudioClip {
        let mut project = Project::default();
        let track = project.add_track("Audio").unwrap();
        let id = project
            .add_audio_clip(track, "Loop", "loop.wav", 0, 4 * u64::from(PPQ))
            .unwrap();
        let mut clip = project.audio_clip(track, id).unwrap().clone();
        clip.set_follow_tempo(true, tempo);
        clip
    }

    #[test]
    fn warp_markers_define_stretch_spans() {
        let tempo = TempoMap::constant(120.0);
        let mut clip = following_clip(&tempo);
        // Pin the source midpoint (1.0 s) to tick 960 (one beat): the first
        // half compresses to 0.5 s of timeline, the second stretches to 1.5 s.
        clip.warp_markers = vec![daw_core::WarpMarker {
            source_secs: 1.0,
            clip_tick: u64::from(PPQ),
        }];
        let render = TempoClipRender::new(&clip, &tempo, &source(2)).unwrap();
        assert_eq!(render.spans, vec![(1_000, 500), (1_000, 1_500)]);
        let audio = render.render().unwrap();
        assert_eq!(audio.left.len(), 2_000);
    }

    #[test]
    fn following_clips_play_unstretched_at_their_own_tempo() {
        let tempo = TempoMap::constant(120.0);
        let clip = following_clip(&tempo);
        assert_eq!(clip.duration_secs, Some(2.0));
        assert!(TempoClipRender::new(&clip, &tempo, &source(2)).is_none());
    }

    #[test]
    fn following_clips_stretch_each_tempo_segment_to_its_beats() {
        let clip = following_clip(&TempoMap::constant(120.0));
        // The second half of the clip plays at half speed.
        let tempo = TempoMap::new(
            120.0,
            &[TempoPoint {
                tick: 2 * u64::from(PPQ),
                bpm: 60.0,
            }],
        );
        let render = TempoClipRender::new(&clip, &tempo, &source(2)).unwrap();
        assert_eq!(render.spans, vec![(1_000, 1_000), (1_000, 2_000)]);
        let audio = render.render().unwrap();
        let expected = tempo.tick_to_sample(clip.end_tick(), RATE) as usize;
        assert_eq!(audio.left.len(), expected);
        assert_eq!(audio.left.len(), 3_000);
        // The unchanged first span is a straight copy of the source.
        assert_eq!(audio.left[..1_000], source(2).left[..1_000]);
    }
}
