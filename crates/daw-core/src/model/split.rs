//! Splitting and slicing MIDI and audio clips.

use super::*;

impl Project {
    /// Notes clipped to clip-local `[from, to)`, rebased to start at 0.
    pub(super) fn notes_in_range(notes: &[MidiNote], from: u64, to: u64) -> Vec<MidiNote> {
        notes
            .iter()
            .filter_map(|note| {
                let start = note.start_tick.max(from);
                let end = note.end_tick().min(to);
                (start < end).then(|| MidiNote {
                    start_tick: start - from,
                    duration_ticks: end - start,
                    ..*note
                })
            })
            .collect()
    }

    /// Control points in clip-local `[from, to)`, rebased to start at 0.
    pub(super) fn controls_in_range(
        points: &[MidiControlPoint],
        from: u64,
        to: u64,
    ) -> Vec<MidiControlPoint> {
        points
            .iter()
            .filter(|point| point.tick >= from && point.tick < to)
            .map(|point| MidiControlPoint {
                tick: point.tick - from,
                ..*point
            })
            .collect()
    }

    /// Source position at the end of `[from, to)`: a `to` landing exactly
    /// on a loop-cycle boundary evaluates at the cycle end instead of
    /// wrapping back to the cycle start.
    fn source_secs_at_interval_end(clip: &AudioClip, tempo: &TempoMap, from: u64, to: u64) -> f64 {
        if clip.looped && to > from && to > clip.start_tick {
            let cycle = clip.loop_cycle_ticks().max(1);
            let rel = to.saturating_sub(clip.start_tick);
            if rel.is_multiple_of(cycle) {
                if !clip.follow_tempo && clip.warp_markers.is_empty() {
                    return clip.offset_secs
                        + (tempo.tick_to_seconds(to) - tempo.tick_to_seconds(to - cycle));
                }
                return clip.source_secs_at_cycle_offset(cycle, tempo);
            }
        }
        clip.source_secs_at_tick(to, tempo)
    }

    /// One unlooped slice of `clip` covering `[from, to)`: source offset is
    /// the warp-aware position at `from`. Only passes from the same file
    /// share its pins. An extension must have enough source on every pass.
    pub(super) fn audio_unlooped_slice(
        clip: &AudioClip,
        from: u64,
        to: u64,
        tempo: &TempoMap,
        id: u64,
    ) -> Option<AudioClip> {
        let orig_start = clip.start_tick;
        let orig_end = clip.end_tick();
        let mut piece = clip.clone();
        piece.id = id;
        piece.start_tick = from;
        piece.looped = false;
        piece.loop_length_ticks = None;
        piece.project_fades_to(orig_start, orig_end, from, to);
        piece.set_length_ticks(to.saturating_sub(from).max(1));
        let nominal_start = clip.source_secs_at_tick(from, tempo);
        piece.offset_secs = clip.edit_source_origin(from, tempo, nominal_start);
        if piece.offset_secs < -1e-9 {
            return None;
        }
        piece.offset_secs = piece.offset_secs.max(0.);
        let delta = piece.offset_secs - clip.offset_secs;
        if clip.follow_tempo || !clip.warp_markers.is_empty() || clip.source_window_secs.is_some() {
            piece.source_window_secs = Some(
                (Self::source_secs_at_interval_end(clip, tempo, from, to) - nominal_start).max(0.0),
            );
        }
        // Switching to another recording before or after splitting must
        // yield the same cursor and window, including on a second split.
        let mut unwarped_delta = delta;
        if (!clip.warp_markers.is_empty() || clip.unwarped_take_window.is_some())
            && clip
                .takes
                .iter()
                .any(|take| take.file_path != clip.file_path)
        {
            let mut plain = clip.clone();
            plain.warp_markers.clear();
            if let Some((follow, seconds)) = plain.unwarped_take_window.take() {
                plain.follow_tempo = follow;
                plain.source_window_secs = (seconds > 0.0).then_some(seconds);
            }
            let start = plain.source_secs_at_tick(from, tempo);
            unwarped_delta = plain.edit_source_origin(from, tempo, start) - plain.offset_secs;
            let duration = Self::source_secs_at_interval_end(&plain, tempo, from, to) - start;
            piece.unwarped_take_window = Some((plain.follow_tempo, duration.max(0.0)));
        }
        for (index, take) in piece.takes.iter_mut().enumerate() {
            take.offset_secs += if take.file_path == clip.file_path {
                delta
            } else {
                unwarped_delta
            };
            // The live offset above is authoritative for the active pass.
            if index != clip.active_take && take.offset_secs < -1e-9 {
                return None;
            }
            take.offset_secs = take.offset_secs.max(0.);
        }
        piece.active_take = if piece.takes.is_empty() {
            0
        } else {
            clip.active_take.min(piece.takes.len() - 1)
        };
        piece.warp_markers = rebase_warp_markers(clip, from, to);
        piece.preserve_linear_warp_after_slice(!clip.warp_markers.is_empty(), tempo);
        Some(piece)
    }

    /// A cycle-aligned looped piece of `clip` covering `[from, to)`: the
    /// window restarts at `from`, first-cycle warp pins shift with it.
    fn audio_looped_piece(clip: &AudioClip, from: u64, to: u64, id: u64) -> AudioClip {
        let cycle = clip.loop_cycle_ticks();
        let orig_start = clip.start_tick;
        let orig_end = clip.end_tick();
        let mut piece = clip.clone();
        piece.id = id;
        piece.start_tick = from;
        piece.looped = true;
        piece.loop_length_ticks = Some(cycle);
        piece.project_fades_to(orig_start, orig_end, from, to);
        piece.set_length_ticks(to.saturating_sub(from).max(1));
        piece.offset_secs = clip.offset_secs;
        piece.active_take = if piece.takes.is_empty() {
            0
        } else {
            clip.active_take.min(piece.takes.len() - 1)
        };
        // First-cycle pins keep their in-cycle offset at the new start.
        piece
            .warp_markers
            .retain(|marker| marker.offset_ticks > 0 && marker.offset_ticks < cycle);
        piece
    }

    /// Slices `[from, to)` of `clip` into pieces that preserve repetitions
    /// and the original clip's fade envelopes via offset projection.
    pub(super) fn audio_slice_pieces(
        allocate: &mut impl FnMut() -> u64,
        clip: &AudioClip,
        from: u64,
        to: u64,
        tempo: &TempoMap,
        first_id: u64,
    ) -> Vec<AudioClip> {
        if from >= to {
            return Vec::new();
        }
        if !clip.looped {
            Self::audio_unlooped_slice(clip, from, to, tempo, first_id)
                .into_iter()
                .collect()
        } else {
            let cycle = clip.loop_cycle_ticks();
            let phase = from.saturating_sub(clip.start_tick) % cycle;
            if phase == 0 {
                vec![Self::audio_looped_piece(clip, from, to, first_id)]
            } else {
                let boundary = from.saturating_add(cycle - phase);
                let Some(first) =
                    Self::audio_unlooped_slice(clip, from, to.min(boundary), tempo, first_id)
                else {
                    return Vec::new();
                };
                let mut out = vec![first];
                if to > boundary {
                    out.push(Self::audio_looped_piece(clip, boundary, to, allocate()));
                }
                out
            }
        }
    }

    /// Splits a MIDI clip at clip-local `cut`: left keeps IDs, right gets
    /// fresh ones. Looped clips are materialised first so every repetition
    /// survives; takes are sliced with their halves.
    pub(super) fn split_midi_at(
        allocate: &mut impl FnMut() -> u64,
        clip: &Clip,
        cut: u64,
    ) -> Option<(Clip, Clip)> {
        Self::split_midi_at_with_track(allocate, None, clip, cut)
    }

    /// Like [`Self::split_midi_at`], also considering preceding unmuted clips
    /// on `prior_track` when computing inherited controller state at `cut`.
    pub(super) fn split_midi_at_with_track(
        allocate: &mut impl FnMut() -> u64,
        prior_track: Option<&Track>,
        clip: &Clip,
        cut: u64,
    ) -> Option<(Clip, Clip)> {
        let mut full = clip.clone();
        if !full.materialize_loop(allocate) {
            return None;
        }
        let original_length = full.length_ticks;
        // Materialization clamps a pathological loop at the iteration cap.
        // The caller validated `cut` against the pre-materialization length,
        // so the cut can now sit past the surviving content. Refuse instead
        // of underflowing `original_length - cut`.
        if cut >= original_length {
            return None;
        }

        let mut left = full.clone();
        left.length_ticks = cut;
        left.notes = Self::notes_in_range(&full.notes, 0, cut);
        left.control_events = Self::controls_in_range(&full.control_events, 0, cut);
        left.takes = full
            .takes
            .iter()
            .map(|take| MidiTake {
                name: take.name.clone(),
                notes: Self::notes_in_range(&take.notes, 0, cut),
                control_events: Self::controls_in_range(&take.control_events, 0, cut),
            })
            .collect();
        left.active_take = if left.takes.is_empty() {
            0
        } else {
            full.active_take.min(left.takes.len() - 1)
        };
        left.looped = false;
        left.loop_length_ticks = None;

        let full_controls = full.control_events.clone();
        let full_takes = full.takes.clone();

        let mut right = full;
        right.advance_sources((clip.offset_ticks.saturating_add(cut)) as i64);
        right.id = allocate();
        right.start_tick = clip.start_tick.saturating_add(cut);
        right.length_ticks = original_length - cut;
        right.notes = Self::notes_in_range(&right.notes.clone(), cut, original_length);
        for note in &mut right.notes {
            note.id = allocate();
        }
        right.control_events = Self::controls_in_range(&full_controls, cut, original_length);
        for point in &mut right.control_events {
            point.id = allocate();
        }
        comp_expression::carry_at_split(
            prior_track,
            clip,
            &full_controls,
            cut,
            &right.notes,
            &mut right.control_events,
            allocate,
        );
        right.takes = full_takes
            .iter()
            .map(|take| {
                let notes = Self::notes_in_range(&take.notes, cut, original_length);
                let mut control_events =
                    Self::controls_in_range(&take.control_events, cut, original_length);
                comp_expression::carry_at_split(
                    prior_track,
                    clip,
                    &take.control_events,
                    cut,
                    &notes,
                    &mut control_events,
                    allocate,
                );
                MidiTake {
                    name: take.name.clone(),
                    notes,
                    control_events,
                }
            })
            .collect();
        for take in &mut right.takes {
            for note in &mut take.notes {
                note.id = allocate();
            }
            for point in &mut take.control_events {
                point.id = allocate();
            }
        }
        right.trimmed_notes.clear();
        right.trimmed_control_events.clear();
        right.trim_chase_ids.clear();
        right.trimmed_takes.clear();
        right.active_take = if right.takes.is_empty() {
            0
        } else {
            clip.active_take.min(right.takes.len() - 1)
        };
        right.offset_ticks = 0;
        right.looped = false;
        right.loop_length_ticks = None;
        Some((left, right))
    }

    /// Splits an audio clip at absolute `cut_tick` into pieces that preserve
    /// loop repetitions and fade envelopes. The leftmost piece keeps the clip ID.
    pub(super) fn split_audio_at(
        allocate: &mut impl FnMut() -> u64,
        clip: &AudioClip,
        cut: u64,
        tempo: &TempoMap,
    ) -> Vec<AudioClip> {
        let mut pieces =
            Self::audio_slice_pieces(allocate, clip, clip.start_tick, cut, tempo, clip.id);
        let rest_first_id = allocate();
        let mut rest =
            Self::audio_slice_pieces(allocate, clip, cut, clip.end_tick(), tempo, rest_first_id);
        pieces.append(&mut rest);
        pieces
    }

    /// Splits the MIDI clip at absolute `cut_tick`, returning the right
    /// half's ID (the left half keeps `clip_id`). Looped clips are
    /// materialised so both halves keep exactly what was audible, and takes
    /// are sliced with their halves so each can comp independently.
    pub fn split_midi_clip(&mut self, track_id: u64, clip_id: u64, cut_tick: u64) -> Option<u64> {
        let prior_track = self.track(track_id).filter(|t| !t.is_frozen())?.clone();
        let clip = prior_track.clips.iter().find(|c| c.id == clip_id)?.clone();
        let cut = cut_tick.checked_sub(clip.start_tick)?;
        if cut == 0 || cut >= clip.length_ticks {
            return None;
        }
        let mut next_id = self.next_id.max(1);
        let mut allocate = || {
            let id = next_id;
            next_id = next_id.saturating_add(1);
            id
        };
        let (left, right) =
            Self::split_midi_at_with_track(&mut allocate, Some(&prior_track), &clip, cut)?;
        let right_id = right.id;
        let track = self.track_mut(track_id).filter(|t| !t.is_frozen())?;
        let pos = track.clips.iter().position(|c| c.id == clip_id)?;
        track.clips[pos] = left;
        track.clips.push(right);
        self.next_id = next_id;
        // Neither half is the phrase any more, even if one holds all its notes.
        self.make_independent(clip_id);
        Some(right_id)
    }

    /// Splits the audio clip at absolute `cut_tick`, returning the piece IDs
    /// (leftmost first). Used by the UI clip split so looped clips keep
    /// their repetitions instead of unlooping into silence.
    pub fn split_audio_clip(
        &mut self,
        track_id: u64,
        clip_id: u64,
        cut_tick: u64,
    ) -> Option<Vec<u64>> {
        let tempo = self.tempo_map();
        let clip = self.audio_clip(track_id, clip_id)?.clone();
        if cut_tick <= clip.start_tick || cut_tick >= clip.end_tick() {
            return None;
        }
        let mut next_id = self.next_id.max(1);
        let mut allocate = || {
            let id = next_id;
            next_id = next_id.saturating_add(1);
            id
        };
        let pieces = Self::split_audio_at(&mut allocate, &clip, cut_tick, &tempo);
        let ids: Vec<u64> = pieces.iter().map(|piece| piece.id).collect();
        let track = self.track_mut(track_id).filter(|t| !t.is_frozen())?;
        let pos = track.audio_clips.iter().position(|c| c.id == clip_id)?;
        track.audio_clips.splice(pos..pos + 1, pieces);
        self.next_id = next_id;
        Some(ids)
    }

    /// Keeps only the `keep` tick ranges of an audio clip and drops the rest,
    /// as Strip Silence does. Each range becomes its own piece (looped clips
    /// keep their repetitions, takes and warp pins ride along). The clip's
    /// own fade-in stays on a piece that still starts at the clip start and
    /// its fade-out on one that still ends at the clip end; new edges rely
    /// on the engine's de-click ramp. The first piece keeps the clip ID.
    ///
    /// Returns the piece IDs in order, or `None` (project unchanged) when the
    /// track is frozen, the clip is missing, or the ranges are empty,
    /// unsorted, overlapping or outside the clip.
    pub fn keep_audio_ranges(
        &mut self,
        track_id: u64,
        clip_id: u64,
        keep: &[std::ops::Range<u64>],
    ) -> Option<Vec<u64>> {
        let tempo = self.tempo_map();
        let clip = self.audio_clip(track_id, clip_id)?.clone();
        if self.track(track_id)?.is_frozen() || keep.is_empty() {
            return None;
        }
        let (start, end) = (clip.start_tick, clip.end_tick());
        let mut previous_end = start;
        for range in keep {
            if range.start >= range.end || range.start < previous_end || range.end > end {
                return None;
            }
            previous_end = range.end;
        }
        let mut next_id = self.next_id.max(1);
        let mut allocate = || {
            let id = next_id;
            next_id = next_id.saturating_add(1);
            id
        };
        let mut pieces = Vec::new();
        for (index, range) in keep.iter().enumerate() {
            let first_id = if index == 0 { clip.id } else { allocate() };
            let mut slice = Self::audio_slice_pieces(
                &mut allocate,
                &clip,
                range.start,
                range.end,
                &tempo,
                first_id,
            );
            if range.start > start
                && let Some(first) = slice.first_mut()
            {
                first.fade_in_ticks = 0;
                first.fade_in_offset_ticks = 0;
                first.fade_in_sliced = false;
            }
            if range.end < end
                && let Some(last) = slice.last_mut()
            {
                last.fade_out_ticks = 0;
                last.fade_out_offset_ticks = 0;
                last.fade_out_sliced = false;
            }
            pieces.append(&mut slice);
        }
        let ids: Vec<u64> = pieces.iter().map(|piece| piece.id).collect();
        let track = self.track_mut(track_id)?;
        let pos = track.audio_clips.iter().position(|c| c.id == clip_id)?;
        track.audio_clips.splice(pos..pos + 1, pieces);
        self.next_id = next_id;
        Some(ids)
    }

    /// Left-trims (or extends) an audio clip so it starts at `next_start`.
    ///
    /// Looped clips trimmed inward are replaced by slice pieces
    /// ([`Self::audio_slice_pieces`]): a partial lead-in stays unlooped at
    /// its in-cycle phase and the cycle-aligned remainder keeps looping
    /// from the original offset — shifting `offset_secs` on a still-looped
    /// clip would replay the wrong window every cycle. Outward extension
    /// of a looped clip is only clean by whole cycles (phase preserved),
    /// or by backing into source before the loop window when available
    /// (prepended as an unlooped piece). Non-looped clips slip `offset_secs`
    /// along the warp curve, prune markers at/before `next_start`, and
    /// keep the remaining warped `duration_secs`.
    ///
    /// Returns the ID of the piece that keeps the original clip ID (the
    /// first piece when trimming inward, the looped remainder when
    /// extending outward), or `None` when the trim is invalid (frozen
    /// track, missing clip, `next_start` outside the clip, or an outward
    /// extension beyond the available source).
    pub fn trim_audio_clip_start(
        &mut self,
        track_id: u64,
        clip_id: u64,
        next_start: u64,
    ) -> Option<u64> {
        let tempo = self.tempo_map();
        let clip = self.audio_clip(track_id, clip_id)?;
        if self.track(track_id).is_some_and(|t| t.is_frozen()) {
            return None;
        }
        let start = clip.start_tick;
        let end = clip.end_tick();
        if next_start >= end || next_start == start {
            return None;
        }
        let mut next_id = self.next_id.max(1);
        let mut allocate = || {
            let id = next_id;
            next_id = next_id.saturating_add(1);
            id
        };

        if clip.looped && next_start > start {
            let pieces =
                Self::audio_slice_pieces(&mut allocate, clip, next_start, end, &tempo, clip.id);
            let first_id = pieces.first().map(|piece| piece.id)?;
            let track = self.track_mut(track_id)?;
            let pos = track.audio_clips.iter().position(|c| c.id == clip_id)?;
            track.audio_clips.splice(pos..pos + 1, pieces);
            self.next_id = next_id;
            return Some(first_id);
        }

        if clip.looped && next_start < start {
            let cycle = clip.loop_cycle_ticks().max(1);
            let back = start - next_start;
            if back.is_multiple_of(cycle) {
                // Whole-cycle extension: phase and offset are unchanged.
                // Clamp to whole cycles within the loop budget *before*
                // moving the start, so the clip's end stays put (letting
                // `set_length_ticks` clamp afterwards would pull the end
                // left instead).
                let allowed = loop_max_length(cycle)
                    .min(self.audio_loop_length_cap(track_id, clip_id, cycle))
                    .saturating_sub(clip.length_ticks);
                let back = back.min(allowed - allowed % cycle);
                if back == 0 {
                    return None;
                }
                let track = self.track_mut(track_id)?;
                let pos = track.audio_clips.iter().position(|c| c.id == clip_id)?;
                let extended = track.audio_clips[pos].length_ticks.saturating_add(back);
                track.audio_clips[pos].start_tick = end.saturating_sub(extended);
                track.audio_clips[pos].set_length_ticks(extended);
                debug_assert_eq!(track.audio_clips[pos].end_tick(), end);
                return Some(clip_id);
            }
            // Partial extension: back into the source before the loop
            // window, if there is enough of it. Evaluate the de-looped
            // clip's warp curve extrapolated before its start.
            let mut probe = clip.clone();
            probe.looped = false;
            probe.loop_length_ticks = None;
            probe.length_ticks = cycle;
            let mut prepend =
                Self::audio_unlooped_slice(&probe, next_start, start, &tempo, allocate())?;
            // Move the original fade-in to the new edge. The fade-out
            // belongs to the loop's end, not this seam.
            prepend.fade_in_ticks = clip.fade_in_ticks;
            prepend.fade_in_offset_ticks = clip.fade_in_offset_ticks;
            prepend.fade_in_sliced = clip.fade_in_sliced;
            prepend.fade_out_ticks = 0;
            prepend.clamp_fades();
            let mut remainder = clip.clone();
            remainder.fade_in_ticks = 0;
            let track = self.track_mut(track_id)?;
            let pos = track.audio_clips.iter().position(|c| c.id == clip_id)?;
            track.audio_clips.splice(pos..pos + 1, [prepend, remainder]);
            self.next_id = next_id;
            return Some(clip_id);
        }

        let trimmed = Self::audio_unlooped_slice(clip, next_start, end, &tempo, clip_id)?;
        *self.audio_clip_mut(track_id, clip_id)? = trimmed;
        Some(clip_id)
    }
}

#[cfg(test)]
mod keep_ranges_tests {
    use super::*;

    fn take() -> (Project, u64, u64) {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let clip = project
            .add_audio_clip(track, "Vocal", "vocal.wav", 960, 4 * 3_840)
            .unwrap();
        let audio = project.audio_clip_mut(track, clip).unwrap();
        audio.fade_in_ticks = 120;
        audio.fade_out_ticks = 240;
        audio.offset_secs = 0.25;
        (project, track, clip)
    }

    fn warped_passes(follow: bool) -> (Project, u64, u64) {
        let (mut p, t, c) = take();
        p.transport.bpm = 120.;
        let clip = p.audio_clip_mut(t, c).unwrap();
        clip.length_ticks = 3840;
        clip.offset_secs = 1.;
        clip.follow_tempo = follow;
        clip.source_window_secs = Some(if follow { 3. } else { 2. });
        clip.warp_markers = vec![WarpMarker {
            offset_ticks: 1920,
            source_secs: 1.5,
        }];
        clip.takes = [("vocal.wav", 1.), ("other.wav", 2.), ("vocal.wav", 3.)]
            .map(|(path, offset_secs)| AudioTake {
                name: "Pass".into(),
                file_path: path.into(),
                offset_secs,
                recording_gaps: vec![],
                recording_errors: 0,
            })
            .to_vec();
        (p, t, c)
    }

    #[test]
    fn trimming_warped_passes_commutes_with_selecting_another_file() {
        for follow in [false, true] {
            let (mut p, t, c) = warped_passes(follow);
            let mut reference = p.clone();
            assert!(reference.set_audio_clip_take(t, c, 1));
            for start in [1920, 2880, 3360] {
                assert_eq!(p.trim_audio_clip_start(t, c, start), Some(c));
                assert_eq!(reference.trim_audio_clip_start(t, c, start), Some(c));
                let mut switched = p.clone();
                assert!(switched.set_audio_clip_take(t, c, 1));
                let alternate = switched.audio_clip(t, c).unwrap();
                let expected = reference.audio_clip(t, c).unwrap();
                assert_eq!(alternate.follow_tempo, follow);
                let map = p.tempo_map();
                for tick in (start..=4800).step_by(120) {
                    assert!(
                        (alternate.source_secs_at_tick(tick, &map)
                            - expected.source_secs_at_tick(tick, &map))
                        .abs()
                            < 1e-9
                    );
                }
                let active = p.audio_clip(t, c).unwrap();
                assert_eq!(active.takes[2].offset_secs, active.offset_secs + 2.);
            }
        }
    }

    #[test]
    fn right_trim_keeps_other_files_at_their_own_speed() {
        for follow in [false, true] {
            let (mut p, t, c) = warped_passes(follow);
            for length in [2880, 1920, 960] {
                assert!(p.resize_audio_clip(t, c, length));
                let mut switched = p.clone();
                assert!(switched.set_audio_clip_take(t, c, 1));
                let alternate = switched.audio_clip(t, c).unwrap();
                assert_eq!(alternate.follow_tempo, follow);
                let expected = if follow { 3. } else { 2. } * length as f64 / 3840.;
                assert_eq!(alternate.source_duration_secs(&p.tempo_map()), expected);
            }
        }
    }

    #[test]
    fn extending_a_warped_pass_checks_the_other_files_own_cursor() {
        for looped in [false, true] {
            let (mut p, t, c) = warped_passes(false);
            let clip = p.audio_clip_mut(t, c).unwrap();
            clip.looped = looped;
            clip.loop_length_ticks = looped.then_some(3840);
            clip.takes[1].offset_secs = 0.3;
            let original = p.clone();
            // The pin needs only 0.25 seconds, but the other file needs 0.5.
            assert_eq!(p.trim_audio_clip_start(t, c, 0), None);
            assert_eq!(p, original);
            p.audio_clip_mut(t, c).unwrap().takes[1].offset_secs = 0.75;
            assert_eq!(p.trim_audio_clip_start(t, c, 0), Some(c));
            let first = &p.track(t).unwrap().audio_clips[0];
            assert_eq!(first.takes[1].offset_secs, 0.25);
        }
    }

    #[test]
    fn repitch_extends_only_with_real_source_and_keeps_the_nominal_duration() {
        let (mut project, track, clip) = take();
        project.transport.bpm = 120.0;
        let audio = project.audio_clip_mut(track, clip).unwrap();
        audio.stretch_mode = StretchMode::Repitch;
        audio.pitch_semitones = 12;
        audio.offset_secs = 0.25;
        audio.source_window_secs = Some(8.0);
        audio.takes.push(AudioTake {
            recording_gaps: vec![],
            recording_errors: 0,
            name: "alternate".to_owned(),
            file_path: "take.wav".into(),
            offset_secs: 1.0,
        });
        // Backing up 1/4 second needs 1/2 second of source at twice speed.
        let before = project.clone();
        assert!(project.trim_audio_clip_start(track, clip, 480).is_none());
        assert_eq!(project, before);
        // Move in one second and then extend back: both take offsets make the round trip.
        assert!(project.trim_audio_clip_start(track, clip, 2880).is_some());
        let inward = project.audio_clip(track, clip).unwrap();
        assert_eq!(inward.offset_secs, 2.25);
        assert_eq!(inward.takes[0].offset_secs, 3.0);
        assert_eq!(inward.source_window_secs, Some(7.0));
        assert!(project.trim_audio_clip_start(track, clip, 960).is_some());
        let restored = project.audio_clip(track, clip).unwrap();
        assert_eq!(restored.offset_secs, 0.25);
        assert_eq!(restored.takes[0].offset_secs, 1.0);
        assert_eq!(restored.source_window_secs, Some(8.0));
    }

    #[test]
    fn repitch_extension_refuses_to_clamp_an_inactive_take() {
        for looped in [false, true] {
            let (mut project, track, id) = take();
            project.transport.bpm = 120.;
            let clip = project.audio_clip_mut(track, id).unwrap();
            clip.start_tick = 1920;
            clip.offset_secs = 2.;
            clip.stretch_mode = StretchMode::Repitch;
            clip.pitch_semitones = 12;
            clip.looped = looped;
            clip.loop_length_ticks = looped.then_some(1920);
            clip.takes = [2., 0.75]
                .map(|offset_secs| AudioTake {
                    name: "Pass".into(),
                    file_path: "vocal.wav".into(),
                    offset_secs,
                    recording_gaps: vec![],
                    recording_errors: 0,
                })
                .to_vec();
            let original = project.clone();
            // Half a second of timeline needs one second of source for *each* pass.
            assert_eq!(project.trim_audio_clip_start(track, id, 960), None);
            assert_eq!(project, original);
            project.audio_clip_mut(track, id).unwrap().takes[1].offset_secs = 1.25;
            assert_eq!(project.trim_audio_clip_start(track, id, 960), Some(id));
            let first = project
                .track(track)
                .unwrap()
                .audio_clips
                .iter()
                .find(|c| c.start_tick == 960)
                .unwrap();
            assert_eq!(first.offset_secs, 1.);
            assert_eq!(first.takes[1].offset_secs, 0.25);
        }
    }

    #[test]
    fn warp_slice_matching_endpoint_duration_preserves_intermediate_tempo_map() {
        let (mut p, t, c) = take();
        p.transport.bpm = 120.;
        p.tempo_points = vec![crate::TempoPoint {
            tick: 1920,
            bpm: 60.,
        }];
        let clip = p.audio_clip_mut(t, c).unwrap();
        clip.start_tick = 0;
        clip.length_ticks = 5760;
        clip.offset_secs = 0.;
        clip.source_window_secs = Some(4.);
        clip.warp_markers = vec![WarpMarker {
            offset_ticks: 3840,
            source_secs: 3.,
        }];
        let original = p.clone();
        let map = p.tempo_map();
        // Three seconds in both maps, but first 1920 ticks should consume 1.5, not 1.
        assert!(p.split_audio_clip(t, c, 3840).is_some());
        let left = p.audio_clip(t, c).unwrap();
        assert!(left.warp_markers.is_empty() && left.follow_tempo);
        for tick in (0..=3840).step_by(96) {
            assert!(
                (left.source_secs_at_tick(tick, &map)
                    - original
                        .audio_clip(t, c)
                        .unwrap()
                        .source_secs_at_tick(tick, &map))
                .abs()
                    < 1e-9
            );
        }
        // A tempo change exactly at the right edge affects only the next
        // piece. A genuinely natural left slice stays independent of future tempo.
        let mut straight = original.clone();
        straight.tempo_points[0].tick = 3840;
        straight.audio_clip_mut(t, c).unwrap().warp_markers[0].source_secs = 2.;
        assert!(straight.split_audio_clip(t, c, 3840).is_some());
        let neutral = straight.audio_clip(t, c).unwrap();
        assert!(!neutral.follow_tempo && neutral.source_window_secs.is_none());

        let mut resized = original;
        assert!(resized.resize_audio_clip(t, c, 3840));
        assert_eq!(
            resized
                .audio_clip(t, c)
                .unwrap()
                .source_secs_at_tick(960, &map),
            0.75
        );
    }

    #[test]
    fn repitch_terminal_span_trim_uses_the_physical_source_cursor() {
        for (pitch, origin) in [(12, 3.25), (-12, 1.75), (0, 2.25)] {
            let (mut project, track, id) = take();
            project.transport.bpm = 120.;
            project.tempo_points = vec![crate::TempoPoint {
                tick: 1920,
                bpm: 60.,
            }];
            let c = project.audio_clip_mut(track, id).unwrap();
            c.start_tick = 0;
            c.length_ticks = 5760;
            c.offset_secs = 0.25;
            c.follow_tempo = true;
            c.source_window_secs = Some(3.);
            c.stretch_mode = StretchMode::Repitch;
            c.pitch_semitones = pitch;
            c.takes = [0.25, 1.25]
                .into_iter()
                .map(|offset_secs| AudioTake {
                    name: "Pass".into(),
                    file_path: "vocal.wav".into(),
                    offset_secs,
                    recording_gaps: vec![],
                    recording_errors: 0,
                })
                .collect();
            let before = project.clone();
            assert!(project.trim_audio_clip_start(track, id, 3840).is_some());
            let clip = project.audio_clip(track, id).unwrap();
            assert_eq!(clip.offset_secs, origin, "pitch {pitch}");
            assert_eq!(clip.takes[1].offset_secs, origin + 1.);
            assert_eq!(clip.source_window_secs, Some(1.));
            let mut split = before;
            let pieces = split.split_audio_clip(track, id, 3840).unwrap();
            let right = split.audio_clip(track, pieces[1]).unwrap();
            assert_eq!(right.offset_secs, origin);
            assert_eq!(right.source_window_secs, Some(1.));
        }
    }

    #[test]
    fn keeps_each_range_at_its_source_position() {
        let (mut project, track, clip) = take();
        let tempo = project.tempo_map();
        let original = project.audio_clip(track, clip).unwrap().clone();
        let keep = [960..2_000, 4_000..6_400, 9_000..16_320];
        let ids = project.keep_audio_ranges(track, clip, &keep).unwrap();
        assert_eq!(ids.len(), 3);
        assert_eq!(ids[0], clip, "the first piece keeps the clip ID");
        let pieces: Vec<_> = ids
            .iter()
            .map(|&id| project.audio_clip(track, id).unwrap().clone())
            .collect();
        for (piece, range) in pieces.iter().zip(&keep) {
            assert_eq!(
                (piece.start_tick, piece.end_tick()),
                (range.start, range.end)
            );
            let expected = original.source_secs_at_tick(range.start, &tempo);
            assert!((piece.offset_secs - expected).abs() < 1e-12);
        }
        // Outer fades stay where the clip's edges still are; new edges get none.
        assert_eq!(
            (pieces[0].fade_in_ticks, pieces[0].fade_out_ticks),
            (120, 0)
        );
        assert_eq!((pieces[1].fade_in_ticks, pieces[1].fade_out_ticks), (0, 0));
        assert_eq!(
            (pieces[2].fade_in_ticks, pieces[2].fade_out_ticks),
            (0, 240)
        );
        assert_eq!(project.tracks[0].audio_clips.len(), 3);
        assert!(project.next_id > *ids.iter().max().unwrap());
    }

    #[test]
    #[allow(clippy::single_range_in_vec_init)] // one kept range is the case under test
    fn refuses_bad_ranges_without_changing_anything() {
        let (mut project, track, clip) = take();
        let before = project.clone();
        for keep in [
            vec![],
            vec![900..2_000],
            vec![2_000..2_000],
            vec![3_000..4_000, 3_500..5_000],
            vec![5_000..6_000, 2_000..3_000],
            vec![15_000..16_321],
        ] {
            assert!(
                project.keep_audio_ranges(track, clip, &keep).is_none(),
                "{keep:?}"
            );
            assert_eq!(project, before);
        }
        let frozen = project.audio_clip(track, clip).cloned();
        project.track_mut(track).unwrap().frozen = frozen;
        assert!(
            project
                .keep_audio_ranges(track, clip, &[960..2_000])
                .is_none()
        );
    }

    #[test]
    fn looped_clips_keep_their_repetitions() {
        let (mut project, track, clip) = take();
        let audio = project.audio_clip_mut(track, clip).unwrap();
        audio.looped = true;
        audio.loop_length_ticks = Some(3_840);
        let ids = project
            .keep_audio_ranges(track, clip, &[960..2_000, 4_800..16_320])
            .unwrap();
        let tail: Vec<_> = ids[1..]
            .iter()
            .map(|&id| project.audio_clip(track, id).unwrap())
            .collect();
        // The second range starts on a cycle boundary and stays looped.
        assert!(
            tail.iter()
                .any(|piece| piece.looped && piece.start_tick == 4_800)
        );
    }
}

/// A clip that lies wholly inside a range after [`Project::split_range`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangePiece {
    Midi { track_id: u64, clip_id: u64 },
    Audio { track_id: u64, clip_id: u64 },
}

impl Project {
    /// Cuts every clip on `track_ids` that crosses `start` or `end`, then
    /// returns the clips lying wholly inside `start..end`. Frozen and unknown
    /// tracks are skipped. Returns nothing (and changes nothing) for an
    /// empty range.
    pub fn split_range(&mut self, track_ids: &[u64], start: u64, end: u64) -> Vec<RangePiece> {
        let mut pieces = Vec::new();
        if start >= end {
            return pieces;
        }
        for &track_id in track_ids {
            if self.track(track_id).is_none_or(Track::is_frozen) {
                continue;
            }
            for cut in [start, end] {
                // A split replaces the clip list, so find crossings again
                // after each one (looped audio can split into several pieces).
                while let Some(id) = self.track(track_id).and_then(|t| {
                    t.clips
                        .iter()
                        .find(|c| c.start_tick < cut && cut < c.start_tick + c.length_ticks)
                        .map(|c| c.id)
                }) {
                    if self.split_midi_clip(track_id, id, cut).is_none() {
                        break;
                    }
                }
                while let Some(id) = self.track(track_id).and_then(|t| {
                    t.audio_clips
                        .iter()
                        .find(|c| c.start_tick < cut && cut < c.end_tick())
                        .map(|c| c.id)
                }) {
                    if self.split_audio_clip(track_id, id, cut).is_none() {
                        break;
                    }
                }
            }
            let Some(track) = self.track(track_id) else {
                continue;
            };
            pieces.extend(
                track
                    .clips
                    .iter()
                    .filter(|c| c.start_tick >= start && c.start_tick + c.length_ticks <= end)
                    .map(|c| RangePiece::Midi {
                        track_id,
                        clip_id: c.id,
                    }),
            );
            pieces.extend(
                track
                    .audio_clips
                    .iter()
                    .filter(|c| c.start_tick >= start && c.end_tick() <= end)
                    .map(|c| RangePiece::Audio {
                        track_id,
                        clip_id: c.id,
                    }),
            );
        }
        pieces
    }

    /// Removes everything on `track_ids` between `start` and `end`, cutting
    /// clips that cross the edges so the music outside the range stays put.
    /// Automation and other tracks are untouched. Returns whether anything
    /// was removed.
    pub fn clear_range(&mut self, track_ids: &[u64], start: u64, end: u64) -> bool {
        let pieces = self.split_range(track_ids, start, end);
        let mut removed = false;
        for piece in pieces {
            removed |= match piece {
                RangePiece::Midi { track_id, clip_id } => self.delete_clip(track_id, clip_id),
                RangePiece::Audio { track_id, clip_id } => {
                    self.delete_audio_clip(track_id, clip_id)
                }
            };
        }
        removed
    }
}
