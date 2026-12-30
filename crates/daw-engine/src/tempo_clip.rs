//! Offline preparation for audio clips that keep a fixed length in beats.

use std::sync::Arc;

use daw_core::{AudioClip, DecodedAudio, StretchMode, TempoMap};

use crate::audio_edit::{
    AudioEdit, AudioEditError, MAX_CLIP_FRAMES, process_audio_window, process_audio_window_beats,
    process_audio_window_repitch,
};
use crate::audio_file::compute_waveform_peaks;

/// A render job keyed by its source buffer and the frame counts at each tempo boundary.
#[derive(Debug, Clone)]
pub struct TempoClipRender {
    pub clip_id: u64,
    /// Loop iteration this render covers (0 for non-looped clips and for
    /// the first cycle). Later cycles render separately because a tempo
    /// point in a later cycle changes that cycle's wall-clock length.
    pub iter_index: u64,
    source: Arc<DecodedAudio>,
    source_start: usize,
    pub(crate) spans: Vec<(usize, usize)>,
    /// Total non-destructive transpose applied by the selected mode.
    pub pitch_semitones: f32,
    pub stretch_mode: StretchMode,
}

/// Direct schedule rate when a cycle needs no offline render.
pub fn direct_rate(
    clip: &AudioClip,
    tempo: &TempoMap,
    start_tick: u64,
    end_tick: u64,
    cycle: u64,
) -> f64 {
    clip.direct_playback_rate(tempo, start_tick, end_tick, cycle)
}

impl TempoClipRender {
    #[cfg(test)]
    pub(crate) fn new(
        clip: &AudioClip,
        tempo: &TempoMap,
        source: &Arc<DecodedAudio>,
    ) -> Option<Self> {
        let window_end_tick = if clip.looped {
            clip.start_tick.saturating_add(clip.loop_cycle_ticks())
        } else {
            clip.end_tick()
        };
        Self::for_cycle(clip, tempo, source, clip.start_tick, window_end_tick)
    }

    /// Render job for one loop iteration covering
    /// `[iter_start_tick, iter_end_tick)`, stretched against the tempo map
    /// spans inside that exact window. Returns `None` when the window
    /// plays at natural rate (no stretch needed).
    pub fn for_cycle(
        clip: &AudioClip,
        tempo: &TempoMap,
        source: &Arc<DecodedAudio>,
        iter_start_tick: u64,
        iter_end_tick: u64,
    ) -> Option<Self> {
        if iter_end_tick <= iter_start_tick {
            return None;
        }
        let pitch = clip.total_pitch_semitones();
        let mode = clip.stretch_mode;
        let cycle = clip.loop_cycle_ticks().max(1);
        let (iter_index, cycle_start) = if clip.looped {
            let index = iter_start_tick.saturating_sub(clip.start_tick) / cycle;
            (
                index,
                clip.start_tick.saturating_add(index.saturating_mul(cycle)),
            )
        } else {
            (0, clip.start_tick)
        };
        let window_full = if clip.looped {
            cycle
        } else {
            clip.length_ticks.max(1)
        };
        let offset_start = iter_start_tick.saturating_sub(cycle_start);
        let offset_end = offset_start.saturating_add(iter_end_tick - iter_start_tick);
        if !clip.warp_markers.is_empty() {
            let mut render = Self::from_warp_cycle(
                clip,
                tempo,
                source,
                iter_start_tick,
                iter_end_tick,
                cycle_start,
                offset_start,
                offset_end,
                iter_index,
            )?;
            render.pitch_semitones = pitch;
            render.stretch_mode = mode;
            return Some(render);
        }
        let rate = source.sample_rate;
        let start = tempo.tick_to_sample(iter_start_tick, rate);
        let end = tempo.tick_to_sample(iter_end_tick, rate);
        // Repitch plays directly through the schedule's playback rate when
        // the cycle crosses no tempo change (or the clip does not follow
        // tempo at all); only spans crossing a tempo change need a render.
        if mode == StretchMode::Repitch
            && (!clip.follow_tempo
                || tempo
                    .next_change_sample(start, rate)
                    .is_none_or(|change| change >= end))
        {
            return None;
        }
        if !clip.follow_tempo {
            if !clip.has_pitch_shift() {
                return None;
            }
            // Pitch shifting needs an offline render even at natural tempo.
            let source_frames =
                ((clip.source_duration_secs(tempo) * f64::from(rate)).round() as usize).max(1);
            let source_start = (clip.offset_secs * f64::from(rate)).round() as usize;
            return Some(Self {
                clip_id: clip.id,
                iter_index,
                source: Arc::clone(source),
                source_start,
                spans: vec![(source_frames, source_frames)],
                pitch_semitones: pitch,
                stretch_mode: mode,
            });
        }
        let source_frames_total =
            ((clip.source_duration_secs(tempo) * f64::from(rate)).round() as usize).max(1);
        let within_start = (source_frames_total as f64 * offset_start as f64
            / window_full.max(1) as f64)
            .round() as usize;
        let within_end = (source_frames_total as f64 * offset_end as f64
            / window_full.max(1) as f64)
            .round() as usize;
        let source_frames = within_end.saturating_sub(within_start).max(1);
        let source_start = (clip.offset_secs * f64::from(rate)).round() as usize + within_start;
        let mut spans = Vec::new();
        let mut source_offset = 0usize;
        let mut output_offset = start;
        let mut sample = start;
        while let Some(change) = tempo
            .next_change_sample(sample, rate)
            .filter(|&change| change < end)
        {
            sample = change;
            let tick_offset = tempo
                .sample_to_tick(change, rate)
                .saturating_sub(cycle_start);
            let fraction = tick_offset as f64 / window_full.max(1) as f64;
            let source_boundary = ((source_frames_total as f64 * fraction).round() as usize)
                .saturating_sub(within_start);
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
        if spans
            .iter()
            .all(|&(input, output)| plays_at_natural_rate(input, output))
            && !clip.has_pitch_shift()
        {
            return None;
        }
        Some(Self {
            clip_id: clip.id,
            iter_index,
            source: Arc::clone(source),
            source_start,
            spans,
            pitch_semitones: pitch,
            stretch_mode: mode,
        })
    }

    /// Split the cycle at warp pins and at tempo changes between them. Each
    /// resulting span has a constant source-to-output frame ratio.
    #[allow(clippy::too_many_arguments)]
    fn from_warp_cycle(
        clip: &AudioClip,
        tempo: &TempoMap,
        source: &Arc<DecodedAudio>,
        iter_start_tick: u64,
        iter_end_tick: u64,
        cycle_start: u64,
        offset_start: u64,
        offset_end: u64,
        iter_index: u64,
    ) -> Option<Self> {
        let rate = source.sample_rate;
        let secs_start = clip.source_secs_at_cycle_offset(offset_start, tempo);
        let secs_end = clip.source_secs_at_cycle_offset(offset_end, tempo);
        let cycle = clip.loop_cycle_ticks();
        let mut points: Vec<(u64, f64)> = Vec::with_capacity(clip.warp_markers.len() + 2);
        points.push((iter_start_tick, secs_start));
        for marker in &clip.warp_markers {
            // Markers are clip-relative; first-cycle pins repeat every cycle.
            if marker.offset_ticks > 0 && marker.offset_ticks < cycle {
                let shifted = cycle_start.saturating_add(marker.offset_ticks);
                if shifted > iter_start_tick && shifted < iter_end_tick {
                    points.push((shifted, marker.source_secs));
                }
            }
        }
        points.push((iter_end_tick, secs_end));
        points.sort_by_key(|(tick, _)| *tick);
        let source_frame = |secs: f64| (secs * f64::from(rate)).round() as usize;
        let source_start = source_frame(secs_start);
        let source_end = source_frame(secs_end);
        let output_end = tempo.tick_to_sample(iter_end_tick, rate);
        let mut last_src = source_start;
        let mut last_dst = tempo.tick_to_sample(iter_start_tick, rate);
        let mut spans = Vec::new();
        for pair in points.windows(2) {
            let (tick0, secs0) = pair[0];
            let (tick1, secs1) = pair[1];
            if tick1 <= tick0 {
                continue;
            }
            // Between warp pins the source moves linearly in *ticks*, not
            // seconds. Its playback rate therefore changes at each tempo step.
            let cuts = tempo.change_ticks_between(tick0, tick1).chain([tick1]);
            for tick in cuts {
                let secs = if tick == tick1 {
                    secs1
                } else {
                    let fraction = (tick - tick0) as f64 / (tick1 - tick0) as f64;
                    secs0 + (secs1 - secs0) * fraction
                };
                let src = source_frame(secs);
                let dst = tempo.tick_to_sample(tick, rate);
                // Difference absolute frame boundaries so fractional frames
                // do not accumulate drift. Coalesce sub-frame spans rather
                // than advancing only one clock and losing source/output frames.
                if tick != iter_end_tick && (src >= source_end || dst >= output_end) {
                    continue;
                }
                if src > last_src && dst > last_dst {
                    spans.push((src - last_src, (dst - last_dst) as usize));
                    last_src = src;
                    last_dst = dst;
                }
            }
        }
        // 1:1 spans need no stretch, but a pitch shift still needs the
        // offline render (the caller fills in pitch/mode), mirroring the
        // `!clip.has_pitch_shift()` guard on the non-warp path.
        if spans.is_empty()
            || (spans.iter().all(|&(input, output)| input == output) && !clip.has_pitch_shift())
        {
            return None;
        }
        Some(Self {
            clip_id: clip.id,
            iter_index,
            source: Arc::clone(source),
            source_start,
            spans,
            // Filled in by `for_cycle` from the clip.
            pitch_semitones: 0.0,
            stretch_mode: StretchMode::Spectral,
        })
    }

    pub(crate) fn source_start(&self) -> usize {
        self.source_start
    }

    /// Whether both requests render from the very same decoded source
    /// buffer (identity, not just content): a re-decoded or replaced
    /// take is a different source even at the same path.
    pub(crate) fn shares_source_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.source, &other.source)
    }

    pub(crate) fn matches(&self, other: &Self) -> bool {
        self.clip_id == other.clip_id
            && self.iter_index == other.iter_index
            && Arc::ptr_eq(&self.source, &other.source)
            && self.source_start == other.source_start
            && self.spans == other.spans
            && self.stretch_mode == other.stretch_mode
            && self.pitch_semitones.to_bits() == other.pitch_semitones.to_bits()
    }

    /// Renders one span with the clip's selected stretch mode.
    fn render_span(
        &self,
        start: usize,
        source: usize,
        target: usize,
    ) -> Result<Arc<DecodedAudio>, AudioEditError> {
        match self.stretch_mode {
            StretchMode::Spectral => process_audio_window(
                &self.source,
                start,
                source,
                target,
                AudioEdit {
                    pitch_semitones: self.pitch_semitones,
                    ..Default::default()
                },
            ),
            StretchMode::Repitch => {
                // The schedule plays renders at rate 1.0, so the transpose
                // must be folded into the render. For a plain single span
                // the output shortens (pure varispeed). A warped or
                // tempo-split render must keep every span's output length so
                // its timeline position (and therefore every warp pin) stays
                // exact; there the source consumed is scaled by the pitch
                // factor instead.
                let pitch_factor = 2.0_f64.powf(f64::from(self.pitch_semitones) / 12.0);
                if !pitch_factor.is_finite() || pitch_factor <= 0.0 {
                    return Err(AudioEditError::InvalidPitch);
                }
                if self.spans.len() > 1 {
                    // Preserve the requested playback rate even when the
                    // recording ends partway through the span. Clamping the
                    // input length would audibly slow the remaining material
                    // and stretch it through the intended silent tail.
                    let scaled_source = ((source as f64 * pitch_factor).round() as usize).max(1);
                    process_audio_window_repitch(&self.source, start, scaled_source, target)
                } else {
                    let adjusted = ((target as f64 / pitch_factor).round() as usize).max(1);
                    process_audio_window_repitch(&self.source, start, source, adjusted)
                }
            }
            StretchMode::Beats => process_audio_window_beats(
                &self.source,
                start,
                source,
                target,
                self.pitch_semitones,
            ),
        }
    }

    /// Prepares stereo PCM for the current song tempo off the audio callback.
    pub fn render(&self) -> Result<Arc<DecodedAudio>, AudioEditError> {
        if let [(source, target)] = self.spans.as_slice() {
            return self.render_span(self.source_start, *source, *target);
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
            let audio = self.render_span(start, source, target)?;
            left.extend_from_slice(audio.left_slice());
            right.extend_from_slice(audio.right_slice());
            start = start
                .checked_add(source)
                .ok_or(AudioEditError::TooManyFrames)?;
        }
        let peaks = compute_waveform_peaks(&left, &right);
        Ok(Arc::new(DecodedAudio::from_channels(
            self.source.sample_rate,
            left,
            right,
            peaks,
        )))
    }
}

/// Whether a `(source, target)` span is close enough to 1:1 to play the
/// source unstretched: rounding a clip to whole ticks (e.g. a freeze render's
/// length) leaves a few samples of mismatch that must not trigger a ~1.0005
/// time-stretch, which would only add artifacts. The bound (0.2 %, at most
/// 256 frames ≈ 5 ms) keeps any accepted drift inaudible.
fn plays_at_natural_rate(input: usize, output: usize) -> bool {
    let diff = input.abs_diff(output);
    diff <= 256 && diff.saturating_mul(500) <= output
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
        Arc::new(DecodedAudio::from_channels(
            RATE,
            left.clone(),
            left,
            Vec::new(),
        ))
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

    fn looped_following_clip(tempo: &TempoMap) -> AudioClip {
        let mut project = Project::default();
        let track = project.add_track("Audio").unwrap();
        let id = project
            .add_audio_clip(track, "Loop", "loop.wav", 0, 8 * u64::from(PPQ))
            .unwrap();
        let mut clip = project.audio_clip(track, id).unwrap().clone();
        clip.looped = true;
        clip.loop_length_ticks = Some(4 * u64::from(PPQ));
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
            offset_ticks: u64::from(PPQ),
        }];
        let render = TempoClipRender::new(&clip, &tempo, &source(2)).unwrap();
        assert_eq!(render.spans, vec![(1_000, 500), (1_000, 1_500)]);
        let audio = render.render().unwrap();
        assert_eq!(audio.left_slice().len(), 2_000);
    }

    #[test]
    fn warped_partial_cycle_splits_at_interior_steps_without_duplicating_pins() {
        let base = TempoMap::constant(120.0);
        let mut clip = looped_following_clip(&base);
        let beat = u64::from(PPQ);
        let cycle = clip.loop_cycle_ticks();
        clip.warp_markers = vec![daw_core::WarpMarker {
            source_secs: 1.0,
            offset_ticks: 2 * beat,
        }];
        let tempo = TempoMap::new(
            120.0,
            &[
                TempoPoint {
                    tick: cycle + beat,
                    bpm: 60.0,
                },
                TempoPoint {
                    tick: cycle + 2 * beat,
                    bpm: 180.0,
                },
            ],
        );
        let src = source(2);
        let end = cycle + 5 * beat / 2;
        for mode in [
            StretchMode::Spectral,
            StretchMode::Beats,
            StretchMode::Repitch,
        ] {
            clip.stretch_mode = mode;
            assert!(TempoClipRender::for_cycle(&clip, &tempo, &src, 0, cycle).is_none());
            let render = TempoClipRender::for_cycle(&clip, &tempo, &src, cycle, end).unwrap();
            assert_eq!(render.iter_index, 1);
            assert_eq!(render.spans, [(500, 500), (500, 1_000), (250, 167)]);
            assert_eq!(render.render().unwrap().left_slice().len(), 1_667);
        }
    }

    #[test]
    fn subframe_warp_cuts_conserve_the_entire_trimmed_source_and_timeline() {
        let tempo = TempoMap::constant(120.0);
        let mut clip = following_clip(&tempo);
        clip.offset_secs = 0.0006;
        // At 1 kHz two early pins round onto previous source/output frames.
        clip.warp_markers = [(1, 0.0007), (2, 0.0015), (u64::from(PPQ), 0.3496)]
            .map(|(offset_ticks, source_secs)| daw_core::WarpMarker {
                offset_ticks,
                source_secs,
            })
            .to_vec();
        let render = TempoClipRender::new(&clip, &tempo, &source(3)).unwrap();
        assert_eq!(render.source_start(), 1);
        assert!(render.spans.iter().all(|&(src, dst)| src > 0 && dst > 0));
        assert_eq!(
            render.spans.iter().map(|&(src, _)| src).sum::<usize>(),
            2_000
        );
        assert_eq!(
            render.spans.iter().map(|&(_, dst)| dst).sum::<usize>(),
            2_000
        );
    }

    #[test]
    fn warp_pitch_shift_still_renders_at_natural_spans() {
        // A warp marker at its natural position makes every span 1:1, but
        // a pitch shift still needs the offline render; without it the
        // editor's pitch/detune controls silently do nothing.
        let tempo = TempoMap::constant(120.0);
        let mut clip = following_clip(&tempo);
        clip.warp_markers = vec![daw_core::WarpMarker {
            source_secs: 1.0,
            offset_ticks: 2 * u64::from(PPQ),
        }];
        clip.pitch_semitones = 12;
        let render = TempoClipRender::new(&clip, &tempo, &source(2))
            .expect("pitch-shifted warped clip needs a render even at 1:1 spans");
        assert_eq!(render.spans, vec![(1_000, 1_000), (1_000, 1_000)]);
        assert_eq!(render.pitch_semitones, 12.0);
        // Without a pitch shift the same clip plays unstretched.
        clip.pitch_semitones = 0;
        assert!(TempoClipRender::new(&clip, &tempo, &source(2)).is_none());
    }

    #[test]
    fn following_clips_play_unstretched_at_their_own_tempo() {
        let tempo = TempoMap::constant(120.0);
        let clip = following_clip(&tempo);
        assert_eq!(clip.source_window_secs, Some(2.0));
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
        assert_eq!(audio.left_slice().len(), expected);
        assert_eq!(audio.left_slice().len(), 3_000);
        // The unchanged first span is a straight copy of the source.
        assert_eq!(audio.left_slice()[..1_000], source(2).left_slice()[..1_000]);
    }

    #[test]
    fn frozen_follow_clip_stretches_conserving_samples_across_tempo_change() {
        // Section C: a frozen clip (follow_tempo + source window + baked
        // Spectral mode, as track_render Freeze creates) must time-stretch
        // with tempo changes — samples conserved at span boundaries, no
        // drift/duplicate/drop — and play unstretched at its own tempo via
        // the combined natural-rate guard.
        let mut clip = following_clip(&TempoMap::constant(120.0));
        clip.stretch_mode = StretchMode::Spectral;
        assert!(clip.follow_tempo);
        assert_eq!(clip.source_window_secs, Some(2.0));
        assert!(clip.warp_markers.is_empty());
        let src = source(2);

        // At its own tempo: natural rate, no render job.
        let own = TempoMap::constant(120.0);
        assert!(
            TempoClipRender::new(&clip, &own, &src).is_none(),
            "frozen clip plays unstretched at its freeze tempo"
        );

        // Tempo halving mid-clip: spans split at the change, inputs sum to
        // the full source window and outputs to the retimed beat span.
        let tempo = TempoMap::new(
            120.0,
            &[TempoPoint {
                tick: 2 * u64::from(PPQ),
                bpm: 60.0,
            }],
        );
        let render = TempoClipRender::new(&clip, &tempo, &src).expect("tempo change stretches");
        assert_eq!(render.stretch_mode, StretchMode::Spectral);
        assert_eq!(render.spans, vec![(1_000, 1_000), (1_000, 2_000)]);
        let input_total: usize = render.spans.iter().map(|&(input, _)| input).sum();
        let output_total: usize = render.spans.iter().map(|&(_, output)| output).sum();
        assert_eq!(input_total, 2_000, "every source frame exactly once");
        assert_eq!(
            output_total,
            tempo.tick_to_sample(clip.end_tick(), RATE) as usize,
            "output fills the retimed tick span exactly"
        );
        let audio = render.render().unwrap();
        assert_eq!(audio.left_slice().len(), output_total);
        assert!(audio.left_slice().iter().all(|frame| frame.is_finite()));

        // Uniform tempo change: the whole frozen window stretches to the
        // new beat span instead of keeping its seconds (drift).
        let slow = TempoMap::constant(60.0);
        let render = TempoClipRender::new(&clip, &slow, &src).expect("uniform change stretches");
        assert_eq!(render.spans, vec![(2_000, 4_000)]);
        assert_eq!(render.render().unwrap().left_slice().len(), 4_000);
    }

    #[test]
    fn looped_follow_clip_renders_later_cycle_at_its_tempo() {
        // Two-cycle looped clip, tempo drops 120 -> 60 BPM at the cycle
        // boundary: cycle 2 must be twice as long as cycle 1.
        let clip = looped_following_clip(&TempoMap::constant(120.0));
        let cycle = clip.loop_cycle_ticks();
        assert_eq!(clip.length_ticks, 2 * cycle);
        assert_eq!(clip.source_window_secs, Some(2.0));
        let tempo = TempoMap::new(
            120.0,
            &[TempoPoint {
                tick: cycle,
                bpm: 60.0,
            }],
        );
        let src = source(2);
        let first = TempoClipRender::for_cycle(&clip, &tempo, &src, 0, cycle);
        // Cycle 1 plays at its own tempo: no stretch needed.
        assert!(first.is_none(), "cycle 1 is unstretched");
        let second = TempoClipRender::for_cycle(&clip, &tempo, &src, cycle, 2 * cycle)
            .expect("cycle 2 stretches against the slower tempo");
        assert_eq!(second.iter_index, 1);
        let audio = second.render().unwrap();
        let cycle1_frames = tempo.tick_to_sample(cycle, RATE) as usize;
        assert_eq!(cycle1_frames, 2_000);
        assert_eq!(audio.left_slice().len(), 2 * cycle1_frames);
        assert!(
            audio.left_slice().iter().any(|&frame| frame.abs() > 0.01),
            "cycle 2 renders audio through its full end"
        );
        // The whole clip through the schedule builder must agree.
        let mut project = Project::default();
        let track = project.add_track("Audio").unwrap();
        let id = project
            .add_audio_clip(track, "Loop", "loop.wav", 0, 2 * cycle)
            .unwrap();
        {
            let stored = project.audio_clip_mut(track, id).unwrap();
            *stored = clip.clone();
            stored.id = id;
        }
        project.transport.bpm = 120.0;
        project.tempo_points = vec![TempoPoint {
            tick: cycle,
            bpm: 60.0,
        }];
        let mut cache = crate::AudioBufferCache::default();
        cache.insert("loop.wav", Arc::clone(&src));
        let (schedule, _) = cache.build_schedule(&project);
        assert_eq!(schedule.clips.len(), 2);
        assert_eq!(schedule.clips[0].buffer.left_slice().len(), 2_000);
        assert_eq!(schedule.clips[1].buffer.left_slice().len(), 4_000);
        assert_eq!(schedule.clips[1].end_tick, 2 * cycle);
    }

    #[test]
    fn tick_rounding_mismatch_plays_unstretched_but_real_tempo_changes_stretch() {
        let tempo = TempoMap::constant(120.0);
        let mut clip = following_clip(&tempo);
        // A source a few milliseconds shorter than the clip's tick span
        // (whole-tick rounding) plays as-is.
        clip.source_window_secs = Some(2.0 - 0.003);
        let src = source(2);
        assert!(TempoClipRender::for_cycle(&clip, &tempo, &src, 0, clip.end_tick()).is_none());
        // A genuine 1 % tempo difference still renders a stretch.
        clip.source_window_secs = Some(2.0 * 1.01);
        assert!(TempoClipRender::for_cycle(&clip, &tempo, &src, 0, clip.end_tick()).is_some());
        assert!(plays_at_natural_rate(48_000, 48_025));
        assert!(!plays_at_natural_rate(48_000, 48_400), "beyond 256 frames");
        assert!(!plays_at_natural_rate(100, 101), "beyond 0.2 %");
    }

    #[test]
    fn slipped_warped_clip_preserves_all_warp_segments() {
        let tempo = TempoMap::constant(120.0);
        let mut clip = following_clip(&tempo); // window 2.0s, length 3840 ticks
        clip.warp_markers = vec![daw_core::WarpMarker {
            source_secs: 0.75,
            offset_ticks: u64::from(PPQ), // tick 960
        }];
        // Warp-aware slip by +1.25s of source: the offset and every marker
        // shift together from the drag-start snapshot, so the curve stays
        // monotonic and both segments survive.
        let snapshot = clip.warp_markers.clone();
        clip.offset_secs = 1.25;
        clip.warp_markers = daw_core::shifted_warp_markers(&snapshot, 1.25);
        let render = TempoClipRender::new(&clip, &tempo, &source(2))
            .expect("slipped warped clip still renders");
        assert_eq!(
            render.spans,
            vec![(750, 500), (1_250, 1_500)],
            "both warp segments survive a warp-aware slip"
        );
        // Dragging back to the start offset restores the snapshot exactly.
        clip.offset_secs = 0.0;
        clip.warp_markers = daw_core::shifted_warp_markers(&snapshot, 0.0);
        assert_eq!(clip.warp_markers, snapshot);
        let render = TempoClipRender::new(&clip, &tempo, &source(2)).unwrap();
        assert_eq!(render.spans, vec![(750, 500), (1_250, 1_500)]);
    }

    #[test]
    fn repitch_tempo_span_keeps_its_rate_when_source_runs_out() {
        let mut clip = following_clip(&TempoMap::constant(120.));
        clip.stretch_mode = StretchMode::Repitch;
        clip.pitch_semitones = 12;
        let tempo = TempoMap::new(
            120.,
            &[TempoPoint {
                tick: 1920,
                bpm: 60.,
            }],
        );
        // Final span starts at source 1 s and wants two source seconds for
        // its 2 s target. Only one second of input is available.
        let src = source(2);
        let render = TempoClipRender::new(&clip, &tempo, &src).unwrap();
        assert_eq!(render.spans, vec![(1000, 1000), (1000, 2000)]);
        let pcm = render.render().unwrap();
        assert_eq!(pcm.left_slice().len(), 3000);
        assert_eq!(pcm.left_slice()[1010..1990], src.left_slice()[1010..1990]);
        assert!(pcm.left_slice()[2000..].iter().all(|x| *x == 0.));
        assert!(pcm.right_slice()[2000..].iter().all(|x| *x == 0.));
    }

    #[test]
    fn repitch_render_applies_pitch_transpose() {
        let tempo = TempoMap::constant(120.0);
        let mut clip = following_clip(&tempo);
        clip.warp_markers = vec![daw_core::WarpMarker {
            source_secs: 1.0,
            offset_ticks: u64::from(PPQ),
        }];
        clip.stretch_mode = StretchMode::Repitch;
        let unpitched = TempoClipRender::new(&clip, &tempo, &source(2)).unwrap();
        assert_eq!(unpitched.render().unwrap().left_slice().len(), 2_000);
        clip.pitch_semitones = 12;
        let render = TempoClipRender::new(&clip, &tempo, &source(2)).unwrap();
        assert_eq!(render.pitch_semitones, 12.0);
        assert_eq!(
            render.render().unwrap().left_slice().len(),
            2_000,
            "warped repitch keeps the timeline length so pins stay aligned"
        );
        // Span boundaries stay on their ticks: a warp render cannot shorten
        // the timeline just because the pitch factor changes the sample rate.
        let span_total: usize = render.spans.iter().map(|&(_, target)| target).sum();
        assert_eq!(render.render().unwrap().left_slice().len(), span_total);
    }
}
