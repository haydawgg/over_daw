//! Sample-accurate MIDI event sequencer with drift-free loop wrapping
//! and multi-track [`NoteSink`] dispatch.

use daw_core::{
    ControlChaseIndex, ControlEvent, DEFAULT_BPM, LoopRegion, MidiControlKind, NoteEvent,
    NoteEventKind, PPQ, PreparedSequence, SequenceData, SequenceNoteIndex, TempoMap, clamp_bpm,
    next_loop_segment,
};

use daw_core::command::LegacyControlChase;

use crate::synth::NoteSource;

/// Song-timeline context supplied to [`NoteSink::render_chunk`].
#[derive(Debug, Clone, Copy)]
pub struct AudioRenderContext<'a> {
    /// Playback reached the loop start by wrapping, not by playing into it
    /// (or starting there): only then is the loop-start edge a jump that
    /// needs a de-click.
    pub loop_wrapped: bool,
    pub start_sample: u64,
    pub playing: bool,
    pub loop_region: LoopRegion,
    pub tempo_map: &'a TempoMap,
    pub sample_rate: u32,
}

impl AudioRenderContext<'_> {
    pub(crate) fn tick_to_sample(self, tick: u64) -> u64 {
        self.tempo_map.tick_to_sample(tick, self.sample_rate)
    }

    pub(crate) fn loop_samples(self) -> Option<(u64, u64)> {
        if !self.loop_region.enabled {
            return None;
        }
        let start = self.tick_to_sample(self.loop_region.start_tick);
        let end = self.tick_to_sample(self.loop_region.end_tick);
        (end > start).then_some((start, end))
    }
}

/// Real-time target receiving sample-accurate sequencer note events and rendering chunks.
pub trait NoteSink {
    fn note_on(
        &mut self,
        track_id: u64,
        pitch: u8,
        velocity: u8,
        channel: Option<u8>,
        source: NoteSource,
        note_id: Option<u64>,
    );

    fn note_off(
        &mut self,
        track_id: u64,
        pitch: u8,
        channel: Option<u8>,
        source: NoteSource,
        note_id: Option<u64>,
    );

    /// Sequencer/live controller change (sustain, mod wheel, expression, …).
    /// Default: ignored (sinks without controller support stay silent).
    fn control_change(
        &mut self,
        _track_id: u64,
        _cc: u8,
        _value: u8,
        _channel: Option<u8>,
        _source: NoteSource,
    ) {
    }

    /// Resolves implicit channels to the same channel used by normal dispatch.
    fn default_midi_channel(&self, _track_id: u64) -> u8 {
        0
    }

    /// MIDI patch selection (sinks without program support may ignore it).
    fn program_change(&mut self, _track_id: u64, _program: u8, _channel: Option<u8>) {}

    /// Sequencer/live pitch bend (`-8192..=8191`). Default: ignored.
    fn pitch_bend(
        &mut self,
        _track_id: u64,
        _bend: i16,
        _channel: Option<u8>,
        _source: NoteSource,
    ) {
    }

    /// Sequencer/live channel pressure (`0..=127`). Default: ignored.
    fn channel_pressure(
        &mut self,
        _track_id: u64,
        _value: u8,
        _channel: Option<u8>,
        _source: NoteSource,
    ) {
    }

    /// Sequencer/live polyphonic key pressure (`0..=127`). Default: ignored.
    fn poly_pressure(
        &mut self,
        _track_id: u64,
        _pitch: u8,
        _value: u8,
        _channel: Option<u8>,
        _source: NoteSource,
    ) {
    }

    fn release_source(&mut self, source: NoteSource);

    fn release_sequencer_voices_except(&mut self, keep: impl FnMut(u64, u64, u8) -> bool);

    fn render_chunk(
        &mut self,
        left: &mut [f32],
        right: &mut [f32],
        frames: usize,
        audio_ctx: Option<AudioRenderContext<'_>>,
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
    /// See [`AudioRenderContext::loop_wrapped`].
    loop_wrapped: bool,
    /// Only rendered loop boundaries count, not explicit seeks.
    pub(crate) loop_wraps: u64,
    tempo_map: TempoMap,
    sample_rate: u32,
    loop_region: LoopRegion,
    /// Scratch for legacy swaps that don't carry a prepared chase index.
    legacy_controls: LegacyControlChase,
    /// Checkpointed controller-chase index of the current prepared sequence
    /// (stale after a legacy unprepared swap; see `ControlChaseIndex::covers`).
    controls: ControlChaseIndex,
    playhead_sample: u64,
    next_event_idx: usize,
    next_control_idx: usize,
    applied_seek_generation: u64,
}

impl Sequencer {
    /// Creates a stopped sequencer loaded with `initial_sequence` and `loop_region`.
    #[must_use]
    pub fn new(sample_rate: u32, initial_sequence: SequenceData, loop_region: LoopRegion) -> Self {
        let loop_end_tick = if loop_region.is_valid() {
            loop_region.end_tick
        } else {
            loop_region.start_tick.saturating_add(u64::from(PPQ))
        };

        let PreparedSequence {
            sequence,
            notes,
            controls,
        } = PreparedSequence::new(initial_sequence);
        Self {
            sequence,
            notes,
            controls,
            notes_indexed: true,
            chase_pending: false,
            loop_wrapped: false,
            loop_wraps: 0,
            playing: false,
            tempo_map: TempoMap::constant(DEFAULT_BPM),
            sample_rate: sample_rate.max(1),
            loop_region: LoopRegion {
                end_tick: loop_end_tick,
                ..loop_region
            },
            legacy_controls: LegacyControlChase::default(),
            playhead_sample: 0,
            next_event_idx: 0,
            next_control_idx: 0,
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

    /// Changes a constant project's tempo while keeping the playhead's fractional tick.
    pub fn set_bpm(&mut self, bpm: f64) {
        let new_bpm = clamp_bpm(bpm);
        let old_bpm = self.tempo_map.base_bpm();
        if !self.tempo_map.is_constant() || new_bpm == old_bpm {
            return;
        }
        self.playhead_sample = (self.playhead_sample as f64 * (old_bpm / new_bpm)).round() as u64;
        // Constant maps own no segment allocation.
        self.tempo_map = TempoMap::constant(new_bpm);
        self.clamp_playhead_below_loop_end();
    }

    /// Replaces the song tempo map and returns the old map for off-thread disposal.
    #[must_use]
    pub fn swap_tempo_map(&mut self, tempo_map: TempoMap) -> TempoMap {
        let old = std::mem::replace(&mut self.tempo_map, tempo_map);
        let sample = self.playhead_sample;
        let rate = self.sample_rate;
        let within_loop_end = self.loop_region.enabled
            && sample < old.tick_to_sample(self.loop_region.end_tick, rate);

        // Keep the sub-tick offset from the same tick's rounded sample in both maps.
        let tick = old.sample_to_tick(sample, rate);
        let old_anchor = old.tick_to_sample(tick, rate);
        let new_anchor = self.tick_to_sample(tick);
        let before_anchor = sample < old_anchor;
        let tempo_tick = tick.saturating_sub(u64::from(before_anchor));
        let ratio = old.bpm_at_tick(tempo_tick) / self.tempo_map.bpm_at_tick(tempo_tick);
        let offset = (sample.abs_diff(old_anchor) as f64 * ratio).round() as u64;
        self.playhead_sample = if before_anchor {
            new_anchor.saturating_sub(offset)
        } else {
            new_anchor.saturating_add(offset)
        };

        if self.playing && !self.chase_pending {
            // Keep rounding from crossing an event when a sequence refresh follows the map edit.
            if let Some(index) = self.next_event_idx.checked_sub(1) {
                let previous = self.tick_to_sample(self.sequence.events[index].tick);
                self.playhead_sample = self.playhead_sample.max(previous.saturating_add(1));
            }
            if let Some(next) = self.sequence.events.get(self.next_event_idx) {
                self.playhead_sample = self.playhead_sample.min(self.tick_to_sample(next.tick));
            }
            if let Some(next) = self.sequence.control_events.get(self.next_control_idx) {
                self.playhead_sample = self.playhead_sample.min(self.tick_to_sample(next.tick));
            }
        }
        if within_loop_end {
            self.clamp_playhead_below_loop_end();
        }
        // A pending chase follows a seek, start, or wrap where voices have been released.
        // Otherwise the cursor already records which events have sounded across rounding.
        if self.chase_pending {
            self.resync_event_idx(self.playhead_sample);
        }
        old
    }

    /// Returns the active tempo in BPM.
    #[must_use]
    pub fn bpm(&self) -> f64 {
        self.tempo_map
            .bpm_at_sample(self.playhead_sample, self.sample_rate)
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
        self.loop_wrapped = false;
        sink.release_source(NoteSource::Sequencer);
        let target_tick = if self.loop_region.enabled {
            self.loop_region.start_tick
        } else {
            0
        };
        self.playhead_sample = self.tick_to_sample(target_tick);
        self.resync_event_idx(self.playhead_sample);
        self.applied_seek_generation = self.applied_seek_generation.max(generation);
    }

    /// Seeks the playhead to `tick` and releases any sounding sequencer voices.
    pub fn seek_tick(&mut self, tick: u64, generation: u64, sink: &mut impl NoteSink) {
        sink.release_source(NoteSource::Sequencer);
        self.loop_wrapped = false;
        self.playhead_sample = self.tick_to_sample(tick);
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
        if self.loop_region.enabled != enabled {
            self.loop_wrapped = false;
        }
        self.loop_region.enabled = enabled;
    }

    /// Updates loop bounds in PPQ ticks (ignores degenerate zero-length ranges).
    pub fn set_loop_range(&mut self, start_tick: u64, end_tick: u64) {
        if end_tick > start_tick {
            if (self.loop_region.start_tick, self.loop_region.end_tick) != (start_tick, end_tick) {
                self.loop_wrapped = false;
            }
            self.loop_region.start_tick = start_tick;
            self.loop_region.end_tick = end_tick;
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
        let next_idx = new_sequence
            .events
            .partition_point(|ev| self.tick_to_sample(ev.tick) < playhead_sample);
        let next_control_idx = new_sequence
            .control_events
            .partition_point(|ev| self.tick_to_sample(ev.tick) < playhead_sample);

        sink.release_sequencer_voices_except(|track_id, note_id, pitch| {
            new_sequence.events[next_idx..]
                .iter()
                .find(|ev| ev.track_id == track_id && ev.note_id == note_id)
                .is_some_and(|ev| ev.kind == NoteEventKind::NoteOff && ev.pitch == pitch)
        });

        let old = std::mem::replace(&mut self.sequence, new_sequence);
        self.notes_indexed = false;
        self.next_event_idx = next_idx;
        self.next_control_idx = next_control_idx;
        old
    }

    /// Swaps a sequence whose active notes can be looked up at seek points and during edits.
    /// Exchanges contents with `new_sequence` in place, which then holds the
    /// previous sequence (no allocation or deallocation here).
    pub fn swap_prepared_sequence(
        &mut self,
        new_sequence: &mut PreparedSequence,
        sink: &mut impl NoteSink,
    ) {
        let playhead_sample = self.playhead_sample;
        let position = |tick| self.tick_to_sample(tick);
        let next_idx = new_sequence
            .sequence
            .events
            .partition_point(|ev| position(ev.tick) < playhead_sample);
        let next_control_idx = new_sequence
            .sequence
            .control_events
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

        // Playback goes on without a chase, so a pedal, wheel or bend that was
        // edited before the playhead has to be put right here. Deleting a held
        // pedal would otherwise leave its notes ringing.
        if self.playing && !self.chase_pending && self.notes_indexed {
            new_sequence.controls.visit_changes(
                (&new_sequence.sequence.control_events, next_control_idx),
                &mut self.controls,
                (&self.sequence.control_events, self.next_control_idx),
                sink,
                |sink, track_id| sink.default_midi_channel(track_id),
                |sink, event| fire_control_event(event, sink),
            );
        }

        self.next_event_idx = next_idx;
        self.next_control_idx = next_control_idx;
        self.notes_indexed = true;
        std::mem::swap(&mut self.sequence, &mut new_sequence.sequence);
        std::mem::swap(&mut self.notes, &mut new_sequence.notes);
        std::mem::swap(&mut self.controls, &mut new_sequence.controls);
    }

    /// Returns whether transport playback is active.
    #[must_use]
    pub const fn is_playing(&self) -> bool {
        self.playing
    }

    /// Returns whether loop mode is active.
    #[must_use]
    pub const fn is_loop_enabled(&self) -> bool {
        self.loop_region.enabled
    }

    /// Returns the current playhead sample index.
    #[must_use]
    pub const fn playhead_sample(&self) -> u64 {
        self.playhead_sample
    }

    /// Returns the current playhead tick floored to avoid premature beat flicker.
    #[must_use]
    pub fn playhead_tick_display(&self) -> u64 {
        let floor = self
            .tempo_map
            .sample_to_tick_floor(self.playhead_sample, self.sample_rate);
        let next = floor.saturating_add(1);
        // A stopped seek is placed on the *rounded audio frame* of a tick.
        // At 112 BPM bar 2 is frame 102857 at 48 kHz: the exact inverse
        // floors to the last tick of bar 1 although we have already reached
        // the scheduled frame. Preserve normal floor behavior during play.
        if !self.playing && self.tick_to_sample(next) == self.playhead_sample {
            next
        } else {
            floor
        }
    }

    /// Active track automation from the current sequence.
    #[must_use]
    pub fn automation(&self) -> &[daw_core::TrackAutomation] {
        &self.sequence.automation
    }

    /// Master fader automation from the current sequence.
    #[must_use]
    pub fn master_volume_automation(&self) -> &[daw_core::AutomationPoint] {
        &self.sequence.master_volume
    }

    /// Master insert plug-in automation from the current sequence.
    #[must_use]
    pub fn master_param_automation(&self) -> &[daw_core::ParamAutomation] {
        &self.sequence.master_params
    }

    /// Whether any track or master automation is active (so the engine must
    /// step in short chunks even when only the master is automated).
    #[must_use]
    pub fn has_any_automation(&self) -> bool {
        !self.sequence.automation.is_empty()
            || !self.sequence.master_volume.is_empty()
            || !self.sequence.master_params.is_empty()
    }

    /// Tick of the audio that entered the mix `delay` samples before the playhead, i.e.
    /// what a stage behind `delay` samples of plug-in latency is processing now. While
    /// looping it wraps back to the end of the loop instead of stopping at the loop start.
    #[must_use]
    pub fn tick_delayed_by(&self, delay: u64) -> u64 {
        let mut sample = self.playhead_sample.saturating_sub(delay);
        if self.playing
            && self.loop_region.enabled
            && delay > 0
            && let (start, end) = (
                self.tempo_map
                    .tick_to_sample(self.loop_region.start_tick, self.sample_rate),
                self.tempo_map
                    .tick_to_sample(self.loop_region.end_tick, self.sample_rate),
            )
            && end > start
            && (start..end).contains(&self.playhead_sample)
            && self.playhead_sample.saturating_sub(start) < delay
        {
            let behind = (delay - (self.playhead_sample - start)) % (end - start);
            sample = end - behind;
        }
        self.tempo_map.sample_to_tick(sample, self.sample_rate)
    }

    /// Returns the nearest playhead tick.
    #[must_use]
    pub fn playhead_tick(&self) -> u64 {
        self.tempo_map
            .sample_to_tick(self.playhead_sample, self.sample_rate)
    }

    /// Render context at the current playhead (chunk-start transport for
    /// stages that process whole chunks, e.g. master-bus inserts).
    #[must_use]
    pub fn render_context(&self) -> AudioRenderContext<'_> {
        AudioRenderContext {
            loop_wrapped: self.loop_wrapped,
            start_sample: self.playhead_sample,
            playing: self.playing,
            loop_region: self.loop_region,
            tempo_map: &self.tempo_map,
            sample_rate: self.sample_rate,
        }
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

        if !self.playing {
            sink.render_chunk(
                left,
                right,
                frames,
                Some(self.audio_context(self.playhead_sample)),
            );
            return;
        }

        let loop_samples = self.audio_context(self.playhead_sample).loop_samples();
        let (loop_start_sample, loop_end_sample) = loop_samples.unwrap_or_default();
        let mut remaining = frames;
        let mut out_offset = 0_usize;

        while remaining > 0 {
            let mut step = next_loop_segment(
                self.playhead_sample,
                remaining as u64,
                loop_start_sample,
                loop_end_sample,
                loop_samples.is_some(),
            );
            if let Some(boundary) = self
                .tempo_map
                .next_change_sample(step.seg_start_sample, self.sample_rate)
                && boundary - step.seg_start_sample < step.frames
            {
                // A tempo change inside the span ends this render without wrapping the loop.
                step.frames = boundary - step.seg_start_sample;
                step.next_cursor_sample = boundary;
                step.hit_loop_end = false;
            }
            let seg_frames = step.frames as usize;
            if seg_frames == 0 {
                break;
            }

            if step.seg_start_sample < self.playhead_sample {
                self.loop_wrapped = true;
                sink.release_source(NoteSource::Sequencer);
                self.resync_event_idx(step.seg_start_sample);
                self.chase_pending = true;
            }
            if std::mem::take(&mut self.chase_pending) {
                self.chase_at(step.seg_start_sample, None, sink);
            }

            let seg_end_sample = step.seg_start_sample.saturating_add(step.frames);
            let mut cursor = step.seg_start_sample;
            let mut rendered = 0_usize;

            while rendered < seg_frames {
                // Merge-step notes and controller events by sample position.
                // Controller wins a tie so sustain-down / bend lands before the
                // note-on it shapes on the same tick.
                let note_ev = self.sequence.events.get(self.next_event_idx).copied();
                let ctrl_ev = self
                    .sequence
                    .control_events
                    .get(self.next_control_idx)
                    .copied();
                let note_sample = note_ev.map(|ev| self.tick_to_sample(ev.tick));
                let ctrl_sample = ctrl_ev.map(|ev| self.tick_to_sample(ev.tick));
                let poly_pressure_tie = ctrl_ev
                    .is_some_and(|ev| matches!(ev.kind, MidiControlKind::PolyPressure(_)))
                    && note_ev.is_some_and(|ev| ev.kind == NoteEventKind::NoteOn);
                let (ev_sample, is_control) = match (ctrl_sample, note_sample) {
                    // Poly pressure at a note-on's tick must run after the
                    // note exists (the synth/CLAP voice ignores pressure
                    // before NoteOn); other controllers stay before notes.
                    (Some(c), Some(n)) if c <= n && !(c == n && poly_pressure_tie) => (c, true),
                    (Some(c), None) => (c, true),
                    (None, Some(n)) => (n, false),
                    (Some(_), Some(n)) => (n, false),
                    (None, None) => break,
                };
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
                        Some(self.audio_context(cursor)),
                    );
                    rendered += chunk;
                    cursor = ev_sample;
                }

                if is_control {
                    let ctrl = ctrl_ev.expect("control sample implies a control event");
                    fire_control_event(ctrl, sink);
                    self.next_control_idx += 1;
                    continue;
                }
                let ev = note_ev.expect("note sample implies a note event");
                match ev.kind {
                    NoteEventKind::NoteOn => {
                        sink.note_on(
                            ev.track_id,
                            ev.pitch,
                            ev.velocity,
                            ev.channel,
                            NoteSource::Sequencer,
                            Some(ev.note_id),
                        );
                    }
                    NoteEventKind::NoteOff => {
                        sink.note_off(
                            ev.track_id,
                            ev.pitch,
                            ev.channel,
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
                    Some(self.audio_context(cursor)),
                );
            }

            if step.hit_loop_end {
                self.loop_wraps = self.loop_wraps.saturating_add(1);
                while let Some(ctrl) = self
                    .sequence
                    .control_events
                    .get(self.next_control_idx)
                    .copied()
                {
                    let ctrl_sample = self.tick_to_sample(ctrl.tick);
                    if ctrl_sample > loop_end_sample {
                        break;
                    }
                    // Events exactly at the loop end belong to the next pass,
                    // not this one: firing them here applies the next bar's
                    // CC (filter sweeps, program changes) inside the loop.
                    // The one exception is pedal-up, which must release the
                    // notes this pass is about to abandon.
                    if ctrl_sample == loop_end_sample
                        && !matches!(ctrl.kind, MidiControlKind::ControlChange(64))
                    {
                        break;
                    }
                    if ctrl_sample == loop_end_sample && ctrl.value >= 64 {
                        break;
                    }
                    fire_control_event(ctrl, sink);
                    self.next_control_idx += 1;
                }
                while let Some(ev) = self.sequence.events.get(self.next_event_idx).copied() {
                    let ev_sample = self.tick_to_sample(ev.tick);
                    if ev_sample > loop_end_sample {
                        break;
                    }
                    if ev.kind == NoteEventKind::NoteOff {
                        sink.note_off(
                            ev.track_id,
                            ev.pitch,
                            ev.channel,
                            NoteSource::Sequencer,
                            Some(ev.note_id),
                        );
                    }
                    self.next_event_idx += 1;
                }
                sink.release_source(NoteSource::Sequencer);
                self.resync_event_idx(loop_start_sample);
                self.chase_pending = true;
                self.loop_wrapped = true;
            }

            self.playhead_sample = step.next_cursor_sample;
            out_offset += seg_frames;
            remaining -= seg_frames;
        }
    }

    fn audio_context(&self, start_sample: u64) -> AudioRenderContext<'_> {
        AudioRenderContext {
            loop_wrapped: self.loop_wrapped,
            start_sample,
            playing: self.playing,
            loop_region: self.loop_region,
            tempo_map: &self.tempo_map,
            sample_rate: self.sample_rate,
        }
    }

    fn tick_to_sample(&self, tick: u64) -> u64 {
        self.tempo_map.tick_to_sample(tick, self.sample_rate)
    }

    fn clamp_playhead_below_loop_end(&mut self) {
        if let Some((_, end)) = self.audio_context(self.playhead_sample).loop_samples() {
            self.playhead_sample = self.playhead_sample.min(end - 1);
        }
    }

    fn resync_event_idx(&mut self, target_sample: u64) {
        self.next_event_idx = self
            .sequence
            .events
            .partition_point(|ev| self.tick_to_sample(ev.tick) < target_sample);
        self.next_control_idx = self
            .sequence
            .control_events
            .partition_point(|ev| self.tick_to_sample(ev.tick) < target_sample);
    }

    pub(crate) fn restore_track_notes(&mut self, track_id: u64, sink: &mut impl NoteSink) {
        if self.playing && !self.chase_pending {
            self.chase_at(self.playhead_sample, Some(track_id), sink);
        }
    }

    fn chase_at(&mut self, target_sample: u64, track: Option<u64>, sink: &mut impl NoteSink) {
        // Chase controllers *before* notes: a note-on chased at a seek must
        // already hear the sustained-pedal / pitch-bend state it starts under,
        // and a recording sink must record the controller first.
        let controls = &self.sequence.control_events;
        let before = controls.partition_point(|ev| self.tick_to_sample(ev.tick) < target_sample);
        let through = before
            + controls[before..]
                .partition_point(|ev| self.tick_to_sample(ev.tick) == target_sample);
        let channel = |track_id| sink.default_midi_channel(track_id);
        if self.notes_indexed && self.controls.covers(controls) {
            self.controls
                .collect(controls, before..through, track, channel);
            for event in self.controls.events(controls) {
                fire_control_event(event, sink);
            }
        } else {
            self.legacy_controls
                .collect(controls, before..through, track, channel);
            for event in self.legacy_controls.events(controls) {
                fire_control_event(event, sink);
            }
        }

        let position = |tick| self.tick_to_sample(tick);
        let mut trigger = |event: NoteEvent, end_tick| {
            if track.is_none_or(|track| event.track_id == track)
                && position(event.tick) < target_sample
                && position(end_tick) > target_sample
            {
                sink.note_on(
                    event.track_id,
                    event.pitch,
                    event.velocity,
                    event.channel,
                    NoteSource::Sequencer,
                    Some(event.note_id),
                );
            }
        };

        if self.notes_indexed {
            let tick = self
                .tempo_map
                .sample_to_tick_floor(target_sample, self.sample_rate);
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

/// Fires one sequencer controller event into `sink` (allocation-free).
fn fire_control_event(ev: ControlEvent, sink: &mut impl NoteSink) {
    match ev.kind {
        MidiControlKind::ProgramChange => {
            sink.program_change(ev.track_id, ev.value.clamp(0, 127) as u8, ev.channel)
        }
        MidiControlKind::ControlChange(cc) => {
            sink.control_change(
                ev.track_id,
                cc,
                ev.value.clamp(0, 127) as u8,
                ev.channel,
                NoteSource::Sequencer,
            );
        }
        MidiControlKind::PitchBend => {
            sink.pitch_bend(
                ev.track_id,
                ev.value.clamp(-8192, 8191),
                ev.channel,
                NoteSource::Sequencer,
            );
        }
        MidiControlKind::ChannelPressure => {
            sink.channel_pressure(
                ev.track_id,
                ev.value.clamp(0, 127) as u8,
                ev.channel,
                NoteSource::Sequencer,
            );
        }
        MidiControlKind::PolyPressure(pitch) => {
            sink.poly_pressure(
                ev.track_id,
                pitch.min(127),
                ev.value.clamp(0, 127) as u8,
                ev.channel,
                NoteSource::Sequencer,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synth::Synth;
    use daw_core::{AdsrParams, NoteEvent, TempoPoint, TimeSignature};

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
            _channel: Option<u8>,
            source: NoteSource,
            note_id: Option<u64>,
        ) {
            if track_id == self.track_id {
                self.synth.note_on(pitch, velocity, source, note_id);
            }
        }

        fn note_off(
            &mut self,
            track_id: u64,
            pitch: u8,
            _channel: Option<u8>,
            source: NoteSource,
            note_id: Option<u64>,
        ) {
            if track_id == self.track_id {
                self.synth.note_off(pitch, source, note_id);
            }
        }

        fn control_change(
            &mut self,
            track_id: u64,
            cc: u8,
            value: u8,
            _channel: Option<u8>,
            source: NoteSource,
        ) {
            if track_id == self.track_id {
                self.synth.control_change(cc, value, source);
            }
        }

        fn pitch_bend(
            &mut self,
            track_id: u64,
            bend: i16,
            _channel: Option<u8>,
            source: NoteSource,
        ) {
            if track_id == self.track_id {
                self.synth.pitch_bend(bend, source);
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
            _audio_ctx: Option<AudioRenderContext<'_>>,
        ) {
            self.synth.render_add(left, right, frames);
        }
    }

    #[derive(Default)]
    struct RecordingSink {
        rendered: usize,
        notes: Vec<(usize, NoteEventKind)>,
        controls: Vec<(usize, MidiControlKind, i16)>,
        note_channels: Vec<Option<u8>>,
        control_channels: Vec<Option<u8>>,
        chunks: Vec<(u64, usize, f64)>,
        /// Cross-type arrival order: 0 note-on, 1 note-off, 2 control, 3 bend.
        order: Vec<u8>,
    }

    impl NoteSink for RecordingSink {
        fn note_on(
            &mut self,
            _: u64,
            _: u8,
            _: u8,
            channel: Option<u8>,
            _: NoteSource,
            _: Option<u64>,
        ) {
            self.order.push(0);
            self.notes.push((self.rendered, NoteEventKind::NoteOn));
            self.note_channels.push(channel);
        }

        fn note_off(&mut self, _: u64, _: u8, channel: Option<u8>, _: NoteSource, _: Option<u64>) {
            self.order.push(1);
            self.notes.push((self.rendered, NoteEventKind::NoteOff));
            self.note_channels.push(channel);
        }

        fn control_change(
            &mut self,
            _: u64,
            cc: u8,
            value: u8,
            channel: Option<u8>,
            _: NoteSource,
        ) {
            self.order.push(2);
            self.controls.push((
                self.rendered,
                MidiControlKind::ControlChange(cc),
                i16::from(value),
            ));
            self.control_channels.push(channel);
        }

        fn pitch_bend(&mut self, _: u64, bend: i16, channel: Option<u8>, _: NoteSource) {
            self.order.push(3);
            self.controls
                .push((self.rendered, MidiControlKind::PitchBend, bend));
            self.control_channels.push(channel);
        }

        fn channel_pressure(&mut self, _: u64, value: u8, channel: Option<u8>, _: NoteSource) {
            self.order.push(4);
            self.controls.push((
                self.rendered,
                MidiControlKind::ChannelPressure,
                i16::from(value),
            ));
            self.control_channels.push(channel);
        }

        fn poly_pressure(
            &mut self,
            _: u64,
            pitch: u8,
            value: u8,
            channel: Option<u8>,
            _: NoteSource,
        ) {
            self.order.push(5);
            self.controls.push((
                self.rendered,
                MidiControlKind::PolyPressure(pitch),
                i16::from(value),
            ));
            self.control_channels.push(channel);
        }

        fn release_source(&mut self, _: NoteSource) {}

        fn release_sequencer_voices_except(&mut self, _: impl FnMut(u64, u64, u8) -> bool) {}

        fn render_chunk(
            &mut self,
            _: &mut [f32],
            _: &mut [f32],
            frames: usize,
            ctx: Option<AudioRenderContext<'_>>,
        ) {
            let ctx = ctx.unwrap();
            let bpm = ctx
                .tempo_map
                .bpm_at_sample(ctx.start_sample, ctx.sample_rate);
            self.chunks.push((ctx.start_sample, frames, bpm));
            self.rendered += frames;
        }
    }

    fn single_note(start_tick: u64, end_tick: u64) -> SequenceData {
        let on = NoteEvent {
            channel: None,
            tick: start_tick,
            kind: NoteEventKind::NoteOn,
            track_id: 1,
            note_id: 1,
            pitch: 60,
            velocity: 100,
        };
        SequenceData {
            events: vec![
                on,
                NoteEvent {
                    tick: end_tick,
                    kind: NoteEventKind::NoteOff,
                    velocity: 0,
                    ..on
                },
            ],
            ..Default::default()
        }
    }

    #[test]
    fn note_and_control_channels_reach_the_sink() {
        let sequence = SequenceData {
            events: vec![
                NoteEvent {
                    tick: 0,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 1,
                    pitch: 60,
                    velocity: 100,
                    channel: Some(4),
                },
                NoteEvent {
                    tick: 48,
                    kind: NoteEventKind::NoteOff,
                    track_id: 1,
                    note_id: 1,
                    pitch: 60,
                    velocity: 0,
                    channel: Some(4),
                },
            ],
            control_events: vec![ControlEvent {
                tick: 0,
                track_id: 1,
                kind: MidiControlKind::ControlChange(1),
                value: 77,
                channel: Some(5),
            }],
            ..Default::default()
        };
        let mut sequencer = Sequencer::new(
            9_600,
            sequence,
            LoopRegion {
                enabled: false,
                start_tick: 0,
                end_tick: 48_000,
            },
        );
        let mut sink = RecordingSink::default();
        sequencer.set_playing(true, &mut sink);
        let mut left = vec![0.0_f32; 512];
        let mut right = vec![0.0_f32; 512];
        sequencer.process_block(&mut sink, &mut left, &mut right, 512);
        assert_eq!(sink.note_channels, [Some(4), Some(4)]);
        assert_eq!(sink.control_channels, [Some(5)]);
    }

    #[test]
    fn pressure_reaches_the_sink_and_only_channel_pressure_is_chased() {
        let pressure = |tick, kind, value| ControlEvent {
            tick,
            track_id: 1,
            kind,
            value,
            channel: Some(2),
        };
        let sequence = SequenceData {
            control_events: vec![
                pressure(0, MidiControlKind::ChannelPressure, 40),
                pressure(0, MidiControlKind::PolyPressure(60), 90),
                pressure(960, MidiControlKind::PolyPressure(62), 5),
            ],
            ..Default::default()
        };
        let loop_region = LoopRegion {
            enabled: false,
            start_tick: 0,
            end_tick: 48_000,
        };
        let mut sequencer = Sequencer::new(48_000, sequence, loop_region);
        let mut sink = RecordingSink::default();
        sequencer.set_playing(true, &mut sink);
        let mut left = vec![0.0_f32; 512];
        let mut right = vec![0.0_f32; 512];
        sequencer.process_block(&mut sink, &mut left, &mut right, 512);
        assert_eq!(
            sink.controls,
            vec![
                (0, MidiControlKind::ChannelPressure, 40),
                (0, MidiControlKind::PolyPressure(60), 90),
            ]
        );
        assert_eq!(sink.control_channels, [Some(2), Some(2)]);

        // A seek past both chases channel pressure but never stale per-key
        // poly pressure.
        sequencer.seek_tick(480, 1, &mut sink);
        sink.controls.clear();
        sequencer.process_block(&mut sink, &mut left, &mut right, 512);
        let chased: Vec<_> = sink
            .controls
            .iter()
            .map(|&(_, kind, value)| (kind, value))
            .collect();
        assert_eq!(chased, vec![(MidiControlKind::ChannelPressure, 40)]);
    }

    #[test]
    fn delayed_ticks_wrap_to_the_loop_end_just_after_the_loop_restarts() {
        // 120 BPM at 9 600 Hz with 960 PPQ: one tick is 5 samples. Loop ticks 480..1 440.
        let loop_region = LoopRegion {
            enabled: true,
            start_tick: 480,
            end_tick: 1_440,
        };
        let mut sequencer = Sequencer::new(9_600, single_note(500, 520), loop_region);
        let mut sink = RecordingSink::default();
        sequencer.seek_tick(490, 1, &mut sink);
        sequencer.set_playing(true, &mut sink);
        assert_eq!(sequencer.tick_delayed_by(0), 490);
        // 10 ticks after the loop start; 60 ticks of latency reach 50 back from the end.
        assert_eq!(sequencer.tick_delayed_by(300), 1_390);
        assert_eq!(sequencer.tick_delayed_by(50), 480);
        sequencer.set_playing(false, &mut sink);
        assert_eq!(sequencer.tick_delayed_by(300), 430, "stopped: no wrap");
    }

    #[test]
    fn loop_crossing_a_tempo_change_splits_chunks_and_repeats_midi_on_exact_samples() {
        let loop_region = LoopRegion {
            enabled: true,
            start_tick: 480,
            end_tick: 1_320,
        };
        let mut sequencer = Sequencer::new(8_000, single_note(1_200, 1_320), loop_region);
        let mut sink = RecordingSink::default();
        let map = TempoMap::new(
            120.0,
            &[TempoPoint {
                tick: 960,
                bpm: 60.0,
            }],
        );
        let _ = sequencer.swap_tempo_map(map);
        sequencer.seek_tick(480, 1, &mut sink);
        sequencer.set_playing(true, &mut sink);

        let frames = 9_001;
        let (mut left, mut right) = (vec![0.0; frames], vec![0.0; frames]);
        sequencer.process_block(&mut sink, &mut left, &mut right, frames);

        assert_eq!(sequencer.playhead_sample(), 6_001);
        assert_eq!(
            sink.notes,
            [
                (4_000, NoteEventKind::NoteOn),
                (5_000, NoteEventKind::NoteOff),
                (9_000, NoteEventKind::NoteOn),
            ]
        );
        assert_eq!(
            sink.chunks,
            [
                (2_000, 2_000, 120.0),
                (4_000, 2_000, 60.0),
                (6_000, 1_000, 60.0),
                (2_000, 2_000, 120.0),
                (4_000, 2_000, 60.0),
                (6_000, 1, 60.0),
            ]
        );
    }

    #[test]
    fn tempo_edit_retains_dispatched_notes_and_seek_chases_at_the_new_tempo() {
        let region = LoopRegion::bars(0, 1, TimeSignature::FOUR_FOUR, false);
        let mut sequencer = Sequencer::new(48_000, single_note(960, 1_200), region);
        let mut sink = RecordingSink::default();
        sequencer.set_playing(true, &mut sink);
        let (mut left, mut right) = (vec![0.0; 24_001], vec![0.0; 24_001]);
        sequencer.process_block(&mut sink, &mut left, &mut right, 24_001);

        // The edit would round back onto the note-on, so retain the first sample after it.
        let map = TempoMap::new(
            120.0,
            &[TempoPoint {
                tick: 480,
                bpm: 300.0,
            }],
        );
        let _ = sequencer.swap_tempo_map(map);
        assert_eq!(sequencer.playhead_sample(), 16_801);
        assert_eq!(sequencer.playhead_tick(), 960);
        sequencer.swap_prepared_sequence(
            &mut PreparedSequence::new(single_note(960, 1_200)),
            &mut sink,
        );
        sequencer.process_block(&mut sink, &mut left, &mut right, 2_401);
        assert_eq!(
            sink.notes,
            [
                (24_000, NoteEventKind::NoteOn),
                (26_400, NoteEventKind::NoteOff)
            ]
        );

        sequencer.seek_tick(1_100, 1, &mut sink);
        sequencer.process_block(&mut sink, &mut left, &mut right, 1);
        assert_eq!(sink.notes.last(), Some(&(26_402, NoteEventKind::NoteOn)));
    }

    #[test]
    fn sequencer_triggers_notes_at_exact_sample_offset_and_preserves_live_notes_across_wrap() {
        let seq = SequenceData {
            events: vec![
                NoteEvent {
                    channel: None,
                    tick: 240,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 1,
                    pitch: 69,
                    velocity: 100,
                },
                NoteEvent {
                    channel: None,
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
                    channel: None,
                    tick: 0,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 1,
                    pitch: 60,
                    velocity: 120,
                },
                NoteEvent {
                    channel: None,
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
                    channel: None,
                    tick: 480,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 7,
                    pitch: 64,
                    velocity: 100,
                },
                NoteEvent {
                    channel: None,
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
                    channel: None,
                    tick: 0,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 10,
                    pitch: 60,
                    velocity: 100,
                },
                NoteEvent {
                    channel: None,
                    tick: 480,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 11,
                    pitch: 60,
                    velocity: 100,
                },
                NoteEvent {
                    channel: None,
                    tick: 960,
                    kind: NoteEventKind::NoteOff,
                    track_id: 1,
                    note_id: 10,
                    pitch: 60,
                    velocity: 0,
                },
                NoteEvent {
                    channel: None,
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
                    channel: None,
                    tick: 0,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 1,
                    pitch: 60,
                    velocity: 100,
                },
                NoteEvent {
                    channel: None,
                    tick: 0,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 2,
                    pitch: 67,
                    velocity: 100,
                },
                NoteEvent {
                    channel: None,
                    tick: 1_920,
                    kind: NoteEventKind::NoteOff,
                    track_id: 1,
                    note_id: 1,
                    pitch: 60,
                    velocity: 0,
                },
                NoteEvent {
                    channel: None,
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
                    channel: None,
                    tick: 0,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 1,
                    pitch: 60,
                    velocity: 100,
                },
                NoteEvent {
                    channel: None,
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
                    channel: None,
                    tick: 0,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 1,
                    pitch: 60,
                    velocity: 100,
                },
                NoteEvent {
                    channel: None,
                    tick: 0,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 2,
                    pitch: 64,
                    velocity: 100,
                },
                NoteEvent {
                    channel: None,
                    tick: 0,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 3,
                    pitch: 67,
                    velocity: 100,
                },
                NoteEvent {
                    channel: None,
                    tick: 1_920,
                    kind: NoteEventKind::NoteOff,
                    track_id: 1,
                    note_id: 1,
                    pitch: 60,
                    velocity: 0,
                },
                NoteEvent {
                    channel: None,
                    tick: 1_920,
                    kind: NoteEventKind::NoteOff,
                    track_id: 1,
                    note_id: 2,
                    pitch: 64,
                    velocity: 0,
                },
                NoteEvent {
                    channel: None,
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
                    channel: None,
                    tick: 0,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 1,
                    pitch: 62,
                    velocity: 100,
                },
                NoteEvent {
                    channel: None,
                    tick: 0,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 3,
                    pitch: 67,
                    velocity: 100,
                },
                NoteEvent {
                    channel: None,
                    tick: 960,
                    kind: NoteEventKind::NoteOn,
                    track_id: 1,
                    note_id: 2,
                    pitch: 64,
                    velocity: 100,
                },
                NoteEvent {
                    channel: None,
                    tick: 1_920,
                    kind: NoteEventKind::NoteOff,
                    track_id: 1,
                    note_id: 1,
                    pitch: 62,
                    velocity: 0,
                },
                NoteEvent {
                    channel: None,
                    tick: 1_920,
                    kind: NoteEventKind::NoteOff,
                    track_id: 1,
                    note_id: 2,
                    pitch: 64,
                    velocity: 0,
                },
                NoteEvent {
                    channel: None,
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

    fn expressive_sequence() -> SequenceData {
        let note = |tick, kind| NoteEvent {
            channel: None,
            tick,
            kind,
            track_id: 1,
            note_id: 1,
            pitch: 60,
            velocity: 100,
        };
        SequenceData {
            events: vec![
                note(240, NoteEventKind::NoteOn),
                note(480, NoteEventKind::NoteOff),
            ],
            control_events: vec![
                ControlEvent {
                    channel: None,
                    tick: 0,
                    track_id: 1,
                    kind: MidiControlKind::ControlChange(64),
                    value: 127,
                },
                ControlEvent {
                    channel: None,
                    tick: 120,
                    track_id: 1,
                    kind: MidiControlKind::ControlChange(1),
                    value: 90,
                },
                ControlEvent {
                    channel: None,
                    tick: 240,
                    track_id: 1,
                    kind: MidiControlKind::PitchBend,
                    value: 4096,
                },
                ControlEvent {
                    channel: None,
                    tick: 480,
                    track_id: 1,
                    kind: MidiControlKind::ControlChange(64),
                    value: 0,
                },
            ],
            ..Default::default()
        }
    }

    #[test]
    fn sequencer_merges_controls_sample_accurately_with_notes() {
        // 120 BPM at 48 kHz = 25 samples/tick.
        let loop_region = LoopRegion {
            enabled: false,
            start_tick: 0,
            end_tick: 960,
        };
        let mut sequencer = Sequencer::new(48_000, expressive_sequence(), loop_region);
        let mut sink = RecordingSink::default();
        sequencer.set_playing(true, &mut sink);
        let mut left = vec![0.0_f32; 13_000];
        let mut right = vec![0.0_f32; 13_000];
        sequencer.process_block(&mut sink, &mut left, &mut right, 13_000);
        assert_eq!(
            sink.controls,
            vec![
                (0, MidiControlKind::ControlChange(64), 127),
                (3_000, MidiControlKind::ControlChange(1), 90),
                // Bend at tick 240 fires before the note-on on the same tick.
                (6_000, MidiControlKind::PitchBend, 4096),
                (12_000, MidiControlKind::ControlChange(64), 0),
            ]
        );
        assert_eq!(
            sink.notes,
            vec![
                (6_000, NoteEventKind::NoteOn),
                (12_000, NoteEventKind::NoteOff),
            ]
        );
    }

    #[test]
    fn sequencer_chases_latest_controls_on_seek() {
        let loop_region = LoopRegion {
            enabled: false,
            start_tick: 0,
            end_tick: 1_920,
        };
        let mut sequencer = Sequencer::new(48_000, expressive_sequence(), loop_region);
        let mut sink = RecordingSink::default();
        sequencer.set_playing(true, &mut sink);
        sink.controls.clear();
        // Seek to tick 960 (sample 24_000): latest bend/mod/sustain before it chase in.
        sequencer.seek_tick(960, 1, &mut sink);
        sink.controls.clear();
        let mut left = vec![0.0_f32; 512];
        let mut right = vec![0.0_f32; 512];
        sequencer.process_block(&mut sink, &mut left, &mut right, 512);
        assert_eq!(
            sink.controls,
            vec![
                (0, MidiControlKind::ControlChange(1), 90),
                (0, MidiControlKind::PitchBend, 4096),
                (0, MidiControlKind::ControlChange(64), 0),
            ]
        );
    }

    #[test]
    fn chase_at_scale_is_linear_and_fires_only_the_latest() {
        // Regression test (audit test #6): 20k prior control events must
        // not turn a seek-chase quadratic on the audio thread.
        let control_events: Vec<ControlEvent> = (0..20_000)
            .map(|i| ControlEvent {
                channel: None,
                tick: i * 10,
                track_id: 1,
                kind: MidiControlKind::ControlChange(1),
                value: (i % 128) as i16,
            })
            .collect();
        let sequence = SequenceData {
            events: Vec::new(),
            control_events,
            ..Default::default()
        };
        let loop_region = LoopRegion {
            enabled: false,
            start_tick: 0,
            end_tick: 200_000,
        };
        let mut sequencer = Sequencer::new(48_000, sequence, loop_region);
        let mut sink = RecordingSink::default();
        sequencer.set_playing(true, &mut sink);
        sink.controls.clear();
        sequencer.seek_tick(199_990, 1, &mut sink);
        sink.controls.clear();
        let mut left = vec![0.0_f32; 512];
        let mut right = vec![0.0_f32; 512];
        let start = std::time::Instant::now();
        sequencer.process_block(&mut sink, &mut left, &mut right, 512);
        let elapsed = start.elapsed();
        assert!(
            elapsed < std::time::Duration::from_secs(2),
            "20k-event chase took {elapsed:?} (quadratic?)"
        );
        // Chase fires only the latest CC1 strictly before the target
        // (i=19998, value 30); the event AT the target (i=19999, value 31)
        // then fires as a normal scheduled event at offset 0.
        assert_eq!(
            sink.controls,
            vec![
                (0, MidiControlKind::ControlChange(1), 30),
                (0, MidiControlKind::ControlChange(1), 31),
            ]
        );
    }

    #[test]
    fn only_a_wrap_marks_the_loop_start_as_a_jump() {
        // 9.6 kHz at 120 BPM: 4_800 samples per beat; loop is beats 2..4.
        let loop_region = LoopRegion {
            enabled: true,
            start_tick: 1_920,
            end_tick: 3_840,
        };
        let mut sequencer = Sequencer::new(9_600, SequenceData::default(), loop_region);
        let mut sink = RecordingSink::default();
        let mut left = vec![0.0_f32; 4_000];
        let mut right = vec![0.0_f32; 4_000];
        sequencer.set_playing(true, &mut sink);
        // Play from bar start into the loop (sample 9_600 is its start).
        for _ in 0..3 {
            sequencer.process_block(&mut sink, &mut left, &mut right, 4_000);
        }
        assert!(!sequencer.render_context().loop_wrapped, "played into it");
        // Past the loop end (sample 19_200): wrapped.
        for _ in 0..3 {
            sequencer.process_block(&mut sink, &mut left, &mut right, 4_000);
        }
        assert!(sequencer.render_context().loop_wrapped);
        sequencer.seek_tick(0, 1, &mut sink);
        assert!(
            !sequencer.render_context().loop_wrapped,
            "a seek starts over"
        );
    }

    #[test]
    fn loop_wrap_does_not_fire_next_bar_controls() {
        // Audit #17: a CC exactly at the loop end belongs to the next pass;
        // firing it inside the loop applies the next bar's state early.
        let loop_region = LoopRegion {
            enabled: true,
            start_tick: 0,
            end_tick: 3_840,
        };
        let sequence = SequenceData {
            events: Vec::new(),
            control_events: vec![
                ControlEvent {
                    channel: None,
                    tick: 0,
                    track_id: 1,
                    kind: MidiControlKind::ControlChange(1),
                    value: 5,
                },
                ControlEvent {
                    channel: None,
                    tick: 3_840,
                    track_id: 1,
                    kind: MidiControlKind::ControlChange(1),
                    value: 127,
                },
            ],
            ..Default::default()
        };
        let mut sequencer = Sequencer::new(9_600, sequence, loop_region);
        let mut sink = RecordingSink::default();
        sequencer.set_playing(true, &mut sink);
        let mut left = vec![0.0_f32; 9_600];
        let mut right = vec![0.0_f32; 9_600];
        // 40 000 frames > two 19 200-sample loop passes at 9.6 kHz / 120 BPM.
        for _ in 0..5 {
            sequencer.process_block(&mut sink, &mut left, &mut right, 8_000);
        }
        assert!(
            sink.controls
                .iter()
                .any(|(_, kind, value)| *kind == MidiControlKind::ControlChange(1) && *value == 5),
            "loop-start CC still fires"
        );
        assert!(
            !sink.controls.iter().any(|(_, kind, value)| *kind
                == MidiControlKind::ControlChange(1)
                && *value == 127),
            "next-bar CC must not fire inside the loop"
        );
    }

    #[test]
    fn chase_fires_controllers_before_chased_notes() {
        // Audit #17: a seek into a bent/sustained note must deliver the
        // controller first, or the note starts unshaped and a recording
        // sink captures the wrong order.
        let mut sequence = single_note(0, 3_840);
        sequence.control_events.push(ControlEvent {
            channel: None,
            tick: 480,
            track_id: 1,
            kind: MidiControlKind::PitchBend,
            value: -4_096,
        });
        let loop_region = LoopRegion {
            enabled: false,
            start_tick: 0,
            end_tick: 100_000,
        };
        let mut sequencer = Sequencer::new(9_600, sequence, loop_region);
        let mut sink = RecordingSink::default();
        sequencer.set_playing(true, &mut sink);
        sink.order.clear();
        sequencer.seek_tick(1_000, 1, &mut sink);
        let mut left = vec![0.0_f32; 256];
        let mut right = vec![0.0_f32; 256];
        sequencer.process_block(&mut sink, &mut left, &mut right, 256);
        let bend = sink
            .order
            .iter()
            .position(|&kind| kind == 3)
            .expect("chased pitch bend");
        let note = sink
            .order
            .iter()
            .position(|&kind| kind == 0)
            .expect("chased note-on");
        assert!(
            bend < note,
            "bend must reach the sink before the note: {:?}",
            sink.order
        );
    }

    #[test]
    fn chase_covers_tracks_beyond_sixteen() {
        // Regression test (audit #6 / test #2): the chase seen-set and
        // scratch must cover track 25 accurately (MAX_TRACKS is 128).
        let mut control_events = Vec::new();
        for track in 1..=25_u64 {
            control_events.push(ControlEvent {
                channel: None,
                tick: track * 100,
                track_id: track,
                kind: MidiControlKind::ControlChange(1),
                value: 10,
            });
            control_events.push(ControlEvent {
                channel: None,
                tick: track * 100 + 50,
                track_id: track,
                kind: MidiControlKind::ControlChange(1),
                value: if track == 25 { 77 } else { 20 },
            });
        }
        control_events.sort_by_key(|e| e.tick);
        let sequence = SequenceData {
            events: Vec::new(),
            control_events,
            ..Default::default()
        };
        let loop_region = LoopRegion {
            enabled: false,
            start_tick: 0,
            end_tick: 200_000,
        };
        let mut sequencer = Sequencer::new(48_000, sequence, loop_region);
        let mut sink = RecordingSink::default();
        sequencer.set_playing(true, &mut sink);
        sink.controls.clear();
        sequencer.seek_tick(2_600, 1, &mut sink);
        sink.controls.clear();
        let mut left = vec![0.0_f32; 512];
        let mut right = vec![0.0_f32; 512];
        sequencer.process_block(&mut sink, &mut left, &mut right, 512);
        // One chased event per track (25), track 25's latest value is 77.
        assert_eq!(sink.controls.len(), 25, "{:?}", sink.controls);
        assert!(
            sink.controls
                .iter()
                .any(|(_, kind, value)| *kind == MidiControlKind::ControlChange(1) && *value == 77),
            "track 25 latest CC1 must chase: {:?}",
            sink.controls
        );
    }

    /// One held note over `controls`, all on track 1 without a channel.
    fn note_with(controls: &[(u64, MidiControlKind, i16)]) -> PreparedSequence {
        let mut sequence = single_note(0, 9_600);
        sequence.control_events = controls
            .iter()
            .map(|&(tick, kind, value)| ControlEvent {
                channel: None,
                tick,
                track_id: 1,
                kind,
                value,
            })
            .collect();
        PreparedSequence::new(sequence)
    }

    /// Plays past tick 960 with `before`, swaps in `after` and returns what
    /// the instrument is sent by the swap and the next block.
    fn sent_by_edit(
        before: &[(u64, MidiControlKind, i16)],
        after: &[(u64, MidiControlKind, i16)],
    ) -> Vec<(MidiControlKind, i16)> {
        let region = LoopRegion {
            enabled: false,
            start_tick: 0,
            end_tick: 100_000,
        };
        let mut sequencer = Sequencer::new(9_600, SequenceData::default(), region);
        let mut sink = RecordingSink::default();
        sequencer.swap_prepared_sequence(&mut note_with(before), &mut sink);
        sequencer.set_playing(true, &mut sink);
        let (mut left, mut right) = (vec![0.0_f32; 6_000], vec![0.0_f32; 6_000]);
        sequencer.process_block(&mut sink, &mut left, &mut right, 6_000);
        sink.controls.clear();
        // The sink's own lists must not count as allocations of the swap.
        sink.controls.reserve(16);
        sink.control_channels.reserve(16);
        sink.order.reserve(16);
        let mut edited = note_with(after);
        assert_no_alloc::assert_no_alloc(|| {
            sequencer.swap_prepared_sequence(&mut edited, &mut sink);
        });
        sequencer.process_block(&mut sink, &mut left, &mut right, 64);
        sink.controls.iter().map(|c| (c.1, c.2)).collect()
    }

    #[test]
    fn deleting_a_held_controller_while_playing_releases_it() {
        const PEDAL: MidiControlKind = MidiControlKind::ControlChange(64);
        const WHEEL: MidiControlKind = MidiControlKind::ControlChange(1);
        const BEND: MidiControlKind = MidiControlKind::PitchBend;
        let release = 5_000;
        assert_eq!(
            sent_by_edit(&[(0, PEDAL, 127), (release, PEDAL, 0)], &[]),
            [(PEDAL, 0)]
        );
        assert_eq!(
            sent_by_edit(&[(0, WHEEL, 90), (0, BEND, 4_096)], &[]),
            [(WHEEL, 0), (BEND, 0)]
        );
        assert_eq!(
            sent_by_edit(&[(0, BEND, 4_096)], &[(0, BEND, -2_048)]),
            [(BEND, -2_048)],
            "a changed value is heard at once"
        );
        assert_eq!(
            sent_by_edit(&[], &[(480, PEDAL, 127)]),
            [(PEDAL, 127)],
            "a pedal drawn before the playhead holds from now on"
        );
    }

    #[test]
    fn edits_that_leave_the_heard_controllers_alone_send_nothing() {
        const PEDAL: MidiControlKind = MidiControlKind::ControlChange(64);
        const VOLUME: MidiControlKind = MidiControlKind::ControlChange(7);
        let held = [(0, PEDAL, 127), (5_000, PEDAL, 0)];
        assert!(sent_by_edit(&held, &held).is_empty());
        assert!(
            sent_by_edit(&held, &[(240, PEDAL, 127), (6_000, PEDAL, 0)]).is_empty(),
            "the pedal is still down"
        );
        assert!(
            sent_by_edit(&[(0, PEDAL, 127), (480, PEDAL, 0)], &[]).is_empty(),
            "it was already up"
        );
        assert!(
            sent_by_edit(&[(0, VOLUME, 80)], &[]).is_empty(),
            "a deleted volume has no neutral value to return to"
        );
    }
}
