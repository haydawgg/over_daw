//! Sample-accurate MIDI event sequencer with drift-free loop wrapping
//! and multi-track [`NoteSink`] dispatch.

use daw_core::{
    DEFAULT_BPM, LoopRegion, NoteEvent, NoteEventKind, PPQ, PreparedSequence, SequenceData,
    SequenceNoteIndex, clamp_bpm, next_loop_segment, sample_to_tick, sample_to_tick_floor,
    tick_to_sample,
};

use crate::synth::NoteSource;

/// Per-subchunk song-timeline context supplied to [`NoteSink::render_chunk`] for audio clips.
#[derive(Debug, Clone, Copy)]
pub struct AudioRenderContext {
    pub start_sample: u64,
    pub playing: bool,
    pub loop_start_sample: Option<u64>,
    pub loop_end_sample: Option<u64>,
    pub bpm: f64,
    pub sample_rate: u32,
}

/// Real-time target receiving sample-accurate sequencer note events and rendering chunks.
pub trait NoteSink {
    fn note_on(
        &mut self,
        track_id: u64,
        pitch: u8,
        velocity: u8,
        source: NoteSource,
        note_id: Option<u64>,
    );

    fn note_off(&mut self, track_id: u64, pitch: u8, source: NoteSource, note_id: Option<u64>);

    fn release_source(&mut self, source: NoteSource);

    fn release_sequencer_voices_except(&mut self, keep: impl FnMut(u64, u64, u8) -> bool);

    fn render_chunk(
        &mut self,
        left: &mut [f32],
        right: &mut [f32],
        frames: usize,
        audio_ctx: Option<AudioRenderContext>,
    );
}

/// Schedules pre-sorted [`SequenceData`] events into a [`NoteSink`] with exact
/// sample offsets inside every rendered audio block.
pub struct Sequencer {
    sequence: Box<SequenceData>,
    notes: SequenceNoteIndex,
    notes_indexed: bool,
    chase_pending: bool,
    playing: bool,
    bpm: f64,
    sample_rate: u32,
    loop_enabled: bool,
    loop_start_tick: u64,
    loop_end_tick: u64,
    playhead_sample: u64,
    next_event_idx: usize,
    applied_seek_generation: u64,
}

impl Sequencer {
    /// Creates a stopped sequencer loaded with `initial_sequence` and `loop_region`.
    #[must_use]
    pub fn new(sample_rate: u32, initial_sequence: SequenceData, loop_region: LoopRegion) -> Self {
        let loop_start_tick = loop_region.start_tick;
        let loop_end_tick = loop_region
            .end_tick
            .max(loop_start_tick.saturating_add(u64::from(PPQ)));

        let PreparedSequence { sequence, notes } = PreparedSequence::new(initial_sequence);
        Self {
            sequence,
            notes,
            notes_indexed: true,
            chase_pending: false,
            playing: false,
            bpm: DEFAULT_BPM,
            sample_rate: sample_rate.max(1),
            loop_enabled: loop_region.enabled,
            loop_start_tick,
            loop_end_tick,
            playhead_sample: 0,
            next_event_idx: 0,
            applied_seek_generation: 0,
        }
    }

    /// Smoothly rescales `playhead_sample` for a new sample rate without tick rounding
    /// or rewinding `next_event_idx`.
    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        let new_sr = sample_rate.max(1);
        if new_sr == self.sample_rate {
            return;
        }
        let scaled =
            (self.playhead_sample as f64) * (f64::from(new_sr) / f64::from(self.sample_rate));
        self.sample_rate = new_sr;
        self.playhead_sample = if scaled.is_finite() && scaled >= 0.0 {
            scaled.round() as u64
        } else {
            0
        };
        self.clamp_playhead_below_loop_end();
    }

    /// Smoothly scales `playhead_sample` when BPM changes without rounding to ticks or
    /// rewinding `next_event_idx` (preventing double-triggers and dropped note-offs).
    pub fn set_bpm(&mut self, bpm: f64) {
        let new_bpm = clamp_bpm(bpm);
        if (new_bpm - self.bpm).abs() <= f64::EPSILON {
            return;
        }
        let scaled = (self.playhead_sample as f64) * (self.bpm / new_bpm);
        self.bpm = new_bpm;
        self.playhead_sample = if scaled.is_finite() && scaled >= 0.0 {
            scaled.round() as u64
        } else {
            0
        };
        self.clamp_playhead_below_loop_end();
    }

    /// Returns the active tempo in BPM.
    #[must_use]
    pub const fn bpm(&self) -> f64 {
        self.bpm
    }

    /// Starts or pauses playback at the current playhead.
    pub fn set_playing(&mut self, playing: bool, sink: &mut impl NoteSink) {
        if self.playing == playing {
            return;
        }
        self.playing = playing;
        if playing {
            self.resync_event_idx(self.playhead_sample);
        } else {
            sink.release_source(NoteSource::Sequencer);
        }
        self.chase_pending = playing;
    }

    /// Stops playback, releases sequencer voices, and rewinds to loop start (or tick 0).
    pub fn stop_and_rewind(&mut self, generation: u64, sink: &mut impl NoteSink) {
        self.playing = false;
        self.chase_pending = false;
        sink.release_source(NoteSource::Sequencer);
        let target_tick = if self.loop_enabled {
            self.loop_start_tick
        } else {
            0
        };
        self.playhead_sample = tick_to_sample(target_tick, self.bpm, self.sample_rate);
        self.resync_event_idx(self.playhead_sample);
        self.applied_seek_generation = self.applied_seek_generation.max(generation);
    }

    /// Seeks the playhead to `tick` and releases any sounding sequencer voices.
    pub fn seek_tick(&mut self, tick: u64, generation: u64, sink: &mut impl NoteSink) {
        sink.release_source(NoteSource::Sequencer);
        self.playhead_sample = tick_to_sample(tick, self.bpm, self.sample_rate);
        self.resync_event_idx(self.playhead_sample);
        self.chase_pending = self.playing;
        self.applied_seek_generation = self.applied_seek_generation.max(generation);
    }

    /// Most recent seek/rewind generation applied by the sequencer.
    #[must_use]
    pub const fn applied_seek_generation(&self) -> u64 {
        self.applied_seek_generation
    }

    pub fn acknowledge_transport(&mut self, generation: u64) {
        self.applied_seek_generation = self.applied_seek_generation.max(generation);
    }

    /// Enables or disables loop wrapping.
    pub fn set_loop_enabled(&mut self, enabled: bool) {
        self.loop_enabled = enabled;
    }

    /// Updates loop bounds in PPQ ticks (ignores degenerate zero-length ranges).
    pub fn set_loop_range(&mut self, start_tick: u64, end_tick: u64) {
        if end_tick > start_tick {
            self.loop_start_tick = start_tick;
            self.loop_end_tick = end_tick;
        }
    }

    /// Replaces the active sequence snapshot and returns the old one for UI-thread dropping.
    ///
    /// Keeps loop bounds unchanged and preserves active sequencer voices whose first
    /// remaining event for `(track_id, note_id)` is `NoteOff` with matching `pitch`.
    #[must_use]
    pub fn swap_sequence(
        &mut self,
        new_sequence: Box<SequenceData>,
        sink: &mut impl NoteSink,
    ) -> Box<SequenceData> {
        let playhead_sample = self.playhead_sample;
        let bpm = self.bpm;
        let sr = self.sample_rate;

        let next_idx = new_sequence
            .events
            .partition_point(|ev| tick_to_sample(ev.tick, bpm, sr) < playhead_sample);

        sink.release_sequencer_voices_except(|track_id, note_id, pitch| {
            new_sequence.events[next_idx..]
                .iter()
                .find(|ev| ev.track_id == track_id && ev.note_id == note_id)
                .is_some_and(|ev| ev.kind == NoteEventKind::NoteOff && ev.pitch == pitch)
        });

        let old = std::mem::replace(&mut self.sequence, new_sequence);
        self.notes_indexed = false;
        self.next_event_idx = next_idx;
        old
    }

    /// Swaps a sequence whose active notes can be looked up at seek points and during edits.
    pub fn swap_prepared_sequence(
        &mut self,
        new_sequence: PreparedSequence,
        sink: &mut impl NoteSink,
    ) -> PreparedSequence {
        let playhead_sample = self.playhead_sample;
        let position = |tick| tick_to_sample(tick, self.bpm, self.sample_rate);
        let next_idx = new_sequence
            .sequence
            .events
            .partition_point(|ev| position(ev.tick) < playhead_sample);
        sink.release_sequencer_voices_except(|track_id, note_id, pitch| {
            new_sequence
                .notes
                .note(track_id, note_id)
                .is_some_and(|(event, end)| {
                    event.pitch == pitch
                        && position(event.tick) < playhead_sample
                        && position(end) >= playhead_sample
                })
        });

        self.next_event_idx = next_idx;
        self.notes_indexed = true;
        PreparedSequence {
            sequence: std::mem::replace(&mut self.sequence, new_sequence.sequence),
            notes: std::mem::replace(&mut self.notes, new_sequence.notes),
        }
    }

    /// Returns whether transport playback is active.
    #[must_use]
    pub const fn is_playing(&self) -> bool {
        self.playing
    }

    /// Returns whether loop mode is active.
    #[must_use]
    pub const fn is_loop_enabled(&self) -> bool {
        self.loop_enabled
    }

    /// Returns the current playhead sample index.
    #[must_use]
    pub const fn playhead_sample(&self) -> u64 {
        self.playhead_sample
    }

    /// Returns the current playhead tick floored to avoid premature beat flicker.
    #[must_use]
    pub fn playhead_tick_display(&self) -> u64 {
        sample_to_tick_floor(self.playhead_sample, self.bpm, self.sample_rate)
    }

    /// Active track automation from the current sequence.
    #[must_use]
    pub fn automation(&self) -> &[daw_core::TrackAutomation] {
        &self.sequence.automation
    }

    /// Returns the nearest playhead tick.
    #[must_use]
    pub fn playhead_tick(&self) -> u64 {
        sample_to_tick(self.playhead_sample, self.bpm, self.sample_rate)
    }

    /// Advances sequencer playback by `frames` and renders audio through `sink`.
    ///
    /// Performs zero heap allocations and zero deallocations.
    pub fn process_block(
        &mut self,
        sink: &mut impl NoteSink,
        left: &mut [f32],
        right: &mut [f32],
        frames: usize,
    ) {
        let frames = frames.min(left.len()).min(right.len());
        if frames == 0 {
            return;
        }

        let loop_start_sample = tick_to_sample(self.loop_start_tick, self.bpm, self.sample_rate);
        let loop_end_sample = tick_to_sample(self.loop_end_tick, self.bpm, self.sample_rate);
        let active_loop_start = self.loop_enabled.then_some(loop_start_sample);
        let active_loop_end = self.loop_enabled.then_some(loop_end_sample);

        if !self.playing {
            sink.render_chunk(
                left,
                right,
                frames,
                Some(AudioRenderContext {
                    start_sample: self.playhead_sample,
                    playing: false,
                    loop_start_sample: active_loop_start,
                    loop_end_sample: active_loop_end,
                    bpm: self.bpm,
                    sample_rate: self.sample_rate,
                }),
            );
            return;
        }

        let mut remaining = frames;
        let mut out_offset = 0_usize;

        while remaining > 0 {
            let step = next_loop_segment(
                self.playhead_sample,
                remaining as u64,
                loop_start_sample,
                loop_end_sample,
                self.loop_enabled,
            );
            let seg_frames = step.frames as usize;
            if seg_frames == 0 {
                break;
            }

            if step.seg_start_sample < self.playhead_sample {
                sink.release_source(NoteSource::Sequencer);
                self.resync_event_idx(step.seg_start_sample);
                self.chase_pending = true;
            }
            if std::mem::take(&mut self.chase_pending) {
                self.chase_at(step.seg_start_sample, None, sink);
            }

            let seg_end_sample = step.seg_start_sample + step.frames;
            let mut cursor = step.seg_start_sample;
            let mut rendered = 0_usize;

            while rendered < seg_frames {
                let Some(ev) = self.sequence.events.get(self.next_event_idx).copied() else {
                    break;
                };
                let ev_sample = tick_to_sample(ev.tick, self.bpm, self.sample_rate);
                if ev_sample >= seg_end_sample {
                    break;
                }

                if ev_sample > cursor {
                    let chunk = (ev_sample - cursor) as usize;
                    let start = out_offset + rendered;
                    sink.render_chunk(
                        &mut left[start..],
                        &mut right[start..],
                        chunk,
                        Some(AudioRenderContext {
                            start_sample: cursor,
                            playing: true,
                            loop_start_sample: active_loop_start,
                            loop_end_sample: active_loop_end,
                            bpm: self.bpm,
                            sample_rate: self.sample_rate,
                        }),
                    );
                    rendered += chunk;
                    cursor = ev_sample;
                }

                match ev.kind {
                    NoteEventKind::NoteOn => {
                        sink.note_on(
                            ev.track_id,
                            ev.pitch,
                            ev.velocity,
                            NoteSource::Sequencer,
                            Some(ev.note_id),
                        );
                    }
                    NoteEventKind::NoteOff => {
                        sink.note_off(
                            ev.track_id,
                            ev.pitch,
                            NoteSource::Sequencer,
                            Some(ev.note_id),
                        );
                    }
                }
                self.next_event_idx += 1;
            }

            if rendered < seg_frames {
                let tail = seg_frames - rendered;
                let start = out_offset + rendered;
                sink.render_chunk(
                    &mut left[start..],
                    &mut right[start..],
                    tail,
                    Some(AudioRenderContext {
                        start_sample: cursor,
                        playing: true,
                        loop_start_sample: active_loop_start,
                        loop_end_sample: active_loop_end,
                        bpm: self.bpm,
                        sample_rate: self.sample_rate,
                    }),
                );
            }

            if step.hit_loop_end {
                while let Some(ev) = self.sequence.events.get(self.next_event_idx).copied() {
                    let ev_sample = tick_to_sample(ev.tick, self.bpm, self.sample_rate);
                    if ev_sample > loop_end_sample {
                        break;
                    }
                    if ev.kind == NoteEventKind::NoteOff {
                        sink.note_off(
                            ev.track_id,
                            ev.pitch,
                            NoteSource::Sequencer,
                            Some(ev.note_id),
                        );
                    }
                    self.next_event_idx += 1;
                }
                sink.release_source(NoteSource::Sequencer);
                self.resync_event_idx(loop_start_sample);
                self.chase_pending = true;
            }

            self.playhead_sample = step.next_cursor_sample;
            out_offset += seg_frames;
            remaining -= seg_frames;
        }
    }

    fn clamp_playhead_below_loop_end(&mut self) {
        if self.loop_enabled {
            let loop_start = tick_to_sample(self.loop_start_tick, self.bpm, self.sample_rate);
            let loop_end = tick_to_sample(self.loop_end_tick, self.bpm, self.sample_rate);
            if loop_end > loop_start && self.playhead_sample >= loop_end {
                self.playhead_sample = loop_end - 1;
            }
        }
    }

    fn resync_event_idx(&mut self, target_sample: u64) {
        let bpm = self.bpm;
        let sr = self.sample_rate;
        self.next_event_idx = self
            .sequence
            .events
            .partition_point(|ev| tick_to_sample(ev.tick, bpm, sr) < target_sample);
    }

    pub(crate) fn restore_track_notes(&self, track_id: u64, sink: &mut impl NoteSink) {
        if self.playing && !self.chase_pending {
            self.chase_at(self.playhead_sample, Some(track_id), sink);
        }
    }

    fn chase_at(&self, target_sample: u64, track: Option<u64>, sink: &mut impl NoteSink) {
        let position = |tick| tick_to_sample(tick, self.bpm, self.sample_rate);
        let mut trigger = |event: NoteEvent, end_tick| {
            if track.is_none_or(|track| event.track_id == track)
                && position(event.tick) < target_sample
                && position(end_tick) > target_sample
            {
                sink.note_on(
                    event.track_id,
                    event.pitch,
                    event.velocity,
                    NoteSource::Sequencer,
                    Some(event.note_id),
                );
            }
        };

        if self.notes_indexed {
            let tick = sample_to_tick_floor(target_sample, self.bpm, self.sample_rate);
            self.notes
                .visit(tick.saturating_sub(1), tick.saturating_add(2), trigger);
        } else {
            let (before, after) = self.sequence.events.split_at(self.next_event_idx);
            for &end in after
                .iter()
                .filter(|event| event.kind == NoteEventKind::NoteOff)
            {
                if let Some(&start) = before
                    .iter()
                    .rev()
                    .find(|event| event.track_id == end.track_id && event.note_id == end.note_id)
                    && start.kind == NoteEventKind::NoteOn
                {
                    trigger(start, end.tick);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synth::Synth;
    use daw_core::{AdsrParams, NoteEvent, TimeSignature};

    struct SingleSynthSink {
        track_id: u64,
        synth: Synth,
    }

    impl SingleSynthSink {
        fn new(track_id: u64, sample_rate: u32) -> Self {
            Self {
                track_id,
                synth: Synth::new(sample_rate),
            }
        }
    }

    impl NoteSink for SingleSynthSink {
        fn note_on(
            &mut self,
            track_id: u64,
            pitch: u8,
            velocity: u8,
            source: NoteSource,
            note_id: Option<u64>,
        ) {
            if track_id == self.track_id {
                self.synth.note_on(pitch, velocity, source, note_id);
            }
        }

        fn note_off(&mut self, track_id: u64, pitch: u8, source: NoteSource, note_id: Option<u64>) {
            if track_id == self.track_id {
                self.synth.note_off(pitch, source, note_id);
            }
        }

        fn release_source(&mut self, source: NoteSource) {
            self.synth.release_source(source);
        }

        fn release_sequencer_voices_except(&mut self, mut keep: impl FnMut(u64, u64, u8) -> bool) {
            let tid = self.track_id;
            self.synth
                .release_sequencer_voices_except(|nid, pitch| keep(tid, nid, pitch));
        }

        fn render_chunk(
            &mut self,
            left: &mut [f32],
            right: &mut [f32],
            frames: usize,
            _audio_ctx: Option<AudioRenderContext>,
        ) {
            self.synth.render_add(left, right, frames);
        }
    }

    #[test]
    fn sequencer_triggers_notes_at_exact_sample_offset_and_preserves_live_notes_across_wrap() {
        let seq = SequenceData {
            events: vec![
                NoteEvent {
                    tick: 240,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 1,
                    pitch: 69,
                    velocity: 100,
                },
                NoteEvent {
                    tick: 480,
                    kind: NoteEventKind::NoteOff,
                    track_id: 1,
                    note_id: 1,
                    pitch: 69,
                    velocity: 0,
                },
            ],
            ..Default::default()
        };

        let loop_region = LoopRegion {
            enabled: true,
            start_tick: 0,
            end_tick: 960,
        };
        let mut sink = SingleSynthSink::new(1, 48_000);
        let mut sequencer = Sequencer::new(48_000, seq, loop_region);
        sequencer.set_playing(true, &mut sink);

        let mut left = vec![0.0_f32; 8_000];
        let mut right = vec![0.0_f32; 8_000];
        sequencer.process_block(&mut sink, &mut left, &mut right, 8_000);

        assert!(left[..6_000].iter().all(|&s| s == 0.0));
        assert!(left[6_001..6_100].iter().any(|&s| s.abs() > 0.001));

        sink.synth.note_on(60, 100, NoteSource::Live, None);
        let mut buf_l = vec![0.0_f32; 313];
        let mut buf_r = vec![0.0_f32; 313];
        for _ in 0..80 {
            buf_l.fill(0.0);
            buf_r.fill(0.0);
            sequencer.process_block(&mut sink, &mut buf_l, &mut buf_r, 313);
        }

        assert!(sequencer.playhead_sample() < 24_000);
        assert_eq!(sequencer.playhead_sample(), 33_040 % 24_000);
        assert!(sink.synth.active_voice_count() >= 1);
    }

    #[test]
    fn sequencer_has_zero_drift_across_many_loops_with_prime_buffer_size() {
        let seq = SequenceData {
            events: vec![
                NoteEvent {
                    tick: 0,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 1,
                    pitch: 60,
                    velocity: 120,
                },
                NoteEvent {
                    tick: 240,
                    kind: NoteEventKind::NoteOff,
                    track_id: 1,
                    note_id: 1,
                    pitch: 60,
                    velocity: 0,
                },
            ],
            ..Default::default()
        };

        let loop_region = LoopRegion::bars(0, 1, TimeSignature::FOUR_FOUR, true);
        let mut sink = SingleSynthSink::new(1, 48_000);
        let mut sequencer = Sequencer::new(48_000, seq, loop_region);
        sequencer.set_playing(true, &mut sink);

        let loop_len = 96_000_u64;
        let block_size = 317_usize;
        let mut left = vec![0.0_f32; block_size];
        let mut right = vec![0.0_f32; block_size];

        let total_blocks = (10 * loop_len as usize) / block_size;
        let mut total_samples = 0_u64;
        for _ in 0..total_blocks {
            left.fill(0.0);
            right.fill(0.0);
            sequencer.process_block(&mut sink, &mut left, &mut right, block_size);
            total_samples += block_size as u64;
            assert_eq!(sequencer.playhead_sample(), total_samples % loop_len);
        }
    }

    #[test]
    fn dragging_bpm_during_playback_never_double_triggers_or_drops_note_off() {
        let seq = SequenceData {
            events: vec![
                NoteEvent {
                    tick: 480,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 7,
                    pitch: 64,
                    velocity: 100,
                },
                NoteEvent {
                    tick: 1_440,
                    kind: NoteEventKind::NoteOff,
                    track_id: 1,
                    note_id: 7,
                    pitch: 64,
                    velocity: 0,
                },
            ],
            ..Default::default()
        };

        let loop_region = LoopRegion::bars(0, 1, TimeSignature::FOUR_FOUR, true);
        let mut sink = SingleSynthSink::new(1, 48_000);
        sink.synth.set_adsr(AdsrParams {
            attack_secs: 0.002,
            decay_secs: 0.01,
            sustain_level: 0.8,
            release_secs: 0.005,
        });
        let mut sequencer = Sequencer::new(48_000, seq, loop_region);
        sequencer.set_playing(true, &mut sink);

        let mut left = [0.0_f32; 256];
        let mut right = [0.0_f32; 256];

        let bpm_sweep = [
            120.0, 121.3, 123.7, 127.0, 131.5, 136.2, 140.0, 134.8, 128.4, 118.2, 110.5, 102.0,
        ];
        let mut max_voices_seen = 0_u8;
        let mut saw_note_on = false;

        for step in 0..240 {
            if step % 3 == 0 {
                let bpm = bpm_sweep[(step / 3) % bpm_sweep.len()];
                sequencer.set_bpm(bpm);
            }
            left.fill(0.0);
            right.fill(0.0);
            sequencer.process_block(&mut sink, &mut left, &mut right, 256);

            let voices = sink.synth.active_voice_count();
            max_voices_seen = max_voices_seen.max(voices);
            if voices > 0 {
                saw_note_on = true;
            }
            if sequencer.playhead_tick() > 2_000 && sequencer.playhead_tick() < 3_800 {
                assert_eq!(
                    voices,
                    0,
                    "NoteOff was dropped while sweeping BPM (playhead tick {})",
                    sequencer.playhead_tick()
                );
            }
        }

        assert!(saw_note_on, "NoteOn should have triggered during BPM sweep");
        assert_eq!(
            max_voices_seen, 1,
            "NoteOn double-triggered during BPM sweep (max voices = {max_voices_seen})"
        );
    }

    #[test]
    fn overlapping_same_pitch_notes_do_not_cut_each_other_off() {
        let seq = SequenceData {
            events: vec![
                NoteEvent {
                    tick: 0,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 10,
                    pitch: 60,
                    velocity: 100,
                },
                NoteEvent {
                    tick: 480,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 11,
                    pitch: 60,
                    velocity: 100,
                },
                NoteEvent {
                    tick: 960,
                    kind: NoteEventKind::NoteOff,
                    track_id: 1,
                    note_id: 10,
                    pitch: 60,
                    velocity: 0,
                },
                NoteEvent {
                    tick: 1_440,
                    kind: NoteEventKind::NoteOff,
                    track_id: 1,
                    note_id: 11,
                    pitch: 60,
                    velocity: 0,
                },
            ],
            ..Default::default()
        };

        let loop_region = LoopRegion::bars(0, 1, TimeSignature::FOUR_FOUR, true);
        let mut sink = SingleSynthSink::new(1, 48_000);
        sink.synth.set_adsr(AdsrParams {
            attack_secs: 0.002,
            decay_secs: 0.01,
            sustain_level: 0.8,
            release_secs: 0.005,
        });
        let mut sequencer = Sequencer::new(48_000, seq, loop_region);
        sequencer.set_playing(true, &mut sink);

        let mut left = vec![0.0_f32; 26_400];
        let mut right = vec![0.0_f32; 26_400];
        sequencer.process_block(&mut sink, &mut left, &mut right, 26_400);

        assert_eq!(sink.synth.active_voice_count(), 1);
        assert!(left[26_300..26_400].iter().any(|&s| s.abs() > 0.05));

        let mut tail_l = vec![0.0_f32; 12_000];
        let mut tail_r = vec![0.0_f32; 12_000];
        sequencer.process_block(&mut sink, &mut tail_l, &mut tail_r, 12_000);
        assert_eq!(sink.synth.active_voice_count(), 0);
    }

    #[test]
    fn swap_sequence_preserves_unaffected_sustaining_note_and_releases_removed_note() {
        let initial = SequenceData {
            events: vec![
                NoteEvent {
                    tick: 0,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 1,
                    pitch: 60,
                    velocity: 100,
                },
                NoteEvent {
                    tick: 0,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 2,
                    pitch: 67,
                    velocity: 100,
                },
                NoteEvent {
                    tick: 1_920,
                    kind: NoteEventKind::NoteOff,
                    track_id: 1,
                    note_id: 1,
                    pitch: 60,
                    velocity: 0,
                },
                NoteEvent {
                    tick: 1_920,
                    kind: NoteEventKind::NoteOff,
                    track_id: 1,
                    note_id: 2,
                    pitch: 67,
                    velocity: 0,
                },
            ],
            ..Default::default()
        };

        let loop_region = LoopRegion::bars(0, 1, TimeSignature::FOUR_FOUR, true);
        let mut sink = SingleSynthSink::new(1, 48_000);
        sink.synth.set_adsr(AdsrParams {
            attack_secs: 0.002,
            decay_secs: 0.01,
            sustain_level: 0.8,
            release_secs: 0.005,
        });
        let mut sequencer = Sequencer::new(48_000, initial, loop_region);
        sequencer.set_playing(true, &mut sink);

        let mut left = vec![0.0_f32; 12_000];
        let mut right = vec![0.0_f32; 12_000];
        sequencer.process_block(&mut sink, &mut left, &mut right, 12_000);
        assert_eq!(sink.synth.active_voice_count(), 2);

        let edited = Box::new(SequenceData {
            events: vec![
                NoteEvent {
                    tick: 0,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 1,
                    pitch: 60,
                    velocity: 100,
                },
                NoteEvent {
                    tick: 1_920,
                    kind: NoteEventKind::NoteOff,
                    track_id: 1,
                    note_id: 1,
                    pitch: 60,
                    velocity: 0,
                },
            ],
            ..Default::default()
        });
        let _old = sequencer.swap_sequence(edited, &mut sink);

        let mut after_l = vec![0.0_f32; 2_000];
        let mut after_r = vec![0.0_f32; 2_000];
        sequencer.process_block(&mut sink, &mut after_l, &mut after_r, 2_000);
        assert_eq!(sink.synth.active_voice_count(), 1);
    }

    #[test]
    fn swap_sequence_releases_transposed_or_future_moved_note_while_keeping_unchanged_note() {
        let initial = SequenceData {
            events: vec![
                NoteEvent {
                    tick: 0,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 1,
                    pitch: 60,
                    velocity: 100,
                },
                NoteEvent {
                    tick: 0,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 2,
                    pitch: 64,
                    velocity: 100,
                },
                NoteEvent {
                    tick: 0,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 3,
                    pitch: 67,
                    velocity: 100,
                },
                NoteEvent {
                    tick: 1_920,
                    kind: NoteEventKind::NoteOff,
                    track_id: 1,
                    note_id: 1,
                    pitch: 60,
                    velocity: 0,
                },
                NoteEvent {
                    tick: 1_920,
                    kind: NoteEventKind::NoteOff,
                    track_id: 1,
                    note_id: 2,
                    pitch: 64,
                    velocity: 0,
                },
                NoteEvent {
                    tick: 1_920,
                    kind: NoteEventKind::NoteOff,
                    track_id: 1,
                    note_id: 3,
                    pitch: 67,
                    velocity: 0,
                },
            ],
            ..Default::default()
        };

        let loop_region = LoopRegion::bars(0, 1, TimeSignature::FOUR_FOUR, true);
        let mut sink = SingleSynthSink::new(1, 48_000);
        sink.synth.set_adsr(AdsrParams {
            attack_secs: 0.002,
            decay_secs: 0.01,
            sustain_level: 0.8,
            release_secs: 0.005,
        });
        let mut sequencer = Sequencer::new(48_000, initial, loop_region);
        sequencer.set_playing(true, &mut sink);

        let mut left = vec![0.0_f32; 12_000];
        let mut right = vec![0.0_f32; 12_000];
        sequencer.process_block(&mut sink, &mut left, &mut right, 12_000);
        assert_eq!(sink.synth.active_voice_count(), 3);

        let edited = Box::new(SequenceData {
            events: vec![
                NoteEvent {
                    tick: 0,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 1,
                    pitch: 62,
                    velocity: 100,
                },
                NoteEvent {
                    tick: 0,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 3,
                    pitch: 67,
                    velocity: 100,
                },
                NoteEvent {
                    tick: 960,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 2,
                    pitch: 64,
                    velocity: 100,
                },
                NoteEvent {
                    tick: 1_920,
                    kind: NoteEventKind::NoteOff,
                    track_id: 1,
                    note_id: 1,
                    pitch: 62,
                    velocity: 0,
                },
                NoteEvent {
                    tick: 1_920,
                    kind: NoteEventKind::NoteOff,
                    track_id: 1,
                    note_id: 2,
                    pitch: 64,
                    velocity: 0,
                },
                NoteEvent {
                    tick: 1_920,
                    kind: NoteEventKind::NoteOff,
                    track_id: 1,
                    note_id: 3,
                    pitch: 67,
                    velocity: 0,
                },
            ],
            ..Default::default()
        });

        let _old = sequencer.swap_sequence(edited, &mut sink);

        let mut mid_l = vec![0.0_f32; 2_000];
        let mut mid_r = vec![0.0_f32; 2_000];
        sequencer.process_block(&mut sink, &mut mid_l, &mut mid_r, 2_000);
        assert_eq!(sink.synth.active_voice_count(), 1);

        let mut next_l = vec![0.0_f32; 12_000];
        let mut next_r = vec![0.0_f32; 12_000];
        sequencer.process_block(&mut sink, &mut next_l, &mut next_r, 12_000);
        assert_eq!(sink.synth.active_voice_count(), 2);
    }
}
