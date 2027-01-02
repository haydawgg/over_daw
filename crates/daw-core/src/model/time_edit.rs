//! Insert, delete and duplicate time across the whole project.

use super::*;

impl Project {
    /// Pins the value every automation lane plays at `ticks` with a
    /// breakpoint, on the lanes an edit of `[start, end)` could reshape, so
    /// ramps crossing the edit's edges keep their values on both sides.
    fn anchor_automation_for_edit(&mut self, start: u64, end: u64, ticks: &[u64], copying: bool) {
        let reshaped = |lane: &AutomationLane| {
            if copying {
                let first = ticks.iter().min().copied().unwrap_or(start);
                let last = ticks.iter().max().copied().unwrap_or(end);
                lane.points
                    .windows(2)
                    .any(|p| p[0].value != p[1].value && p[1].tick > first && p[0].tick < last)
            } else {
                lane.reshaped_by_span(start, end)
            }
        };
        let pin = |lane: &mut AutomationLane| {
            if reshaped(lane) {
                lane.anchor_at(ticks);
            }
        };
        for index in 0..self.tracks.len() {
            let track = &*self.tracks[index];

            if !(reshaped(&track.volume_automation)
                || reshaped(&track.pan_automation)
                || track
                    .send_automation
                    .iter()
                    .any(|send| reshaped(&send.lane))
                || track
                    .param_automation
                    .iter()
                    .any(|param| reshaped(&param.lane)))
            {
                // Untouched tracks stay shared with earlier snapshots.
                continue;
            }
            let track = &mut *self.tracks[index];
            pin(&mut track.volume_automation);
            pin(&mut track.pan_automation);
            for send in &mut track.send_automation {
                pin(&mut send.lane);
            }
            for param in &mut track.param_automation {
                pin(&mut param.lane);
            }
        }
        pin(&mut self.master_volume_automation);
        for param in &mut self.master_param_automation {
            pin(&mut param.lane);
        }
    }

    /// Whether a section edit would have to materialize a loop past the
    /// per-clip cap, or split past the materialized length. Such an edit is
    /// refused before anything mutates.
    fn loop_edit_refused(&self, start_tick: u64, end_tick: u64) -> bool {
        for track in &self.tracks {
            for clip in track.clips.iter().chain(track.version_midi()) {
                if !clip.looped
                    || clip.start_tick >= end_tick
                    || clip.start_tick.saturating_add(clip.length_ticks) <= start_tick
                {
                    continue;
                }
                if !clip.loop_expansion_fits() {
                    return true;
                }
                let materialized = clip.loop_materialized_length();
                let cut_start = start_tick.saturating_sub(clip.start_tick);
                let cut_end = end_tick.saturating_sub(clip.start_tick);
                if clip.start_tick < start_tick && cut_start >= materialized {
                    return true;
                }
                if clip.start_tick < end_tick
                    && end_tick < clip.start_tick.saturating_add(clip.length_ticks)
                    && cut_end >= materialized
                {
                    return true;
                }
            }
        }
        false
    }

    /// `clips` with `length_ticks` of silence put in at `at_tick`. Adds the
    /// clips it had to cut to `split`.
    fn midi_after_insert(
        clips: Vec<Clip>,
        at_tick: u64,
        length_ticks: u64,
        split: &mut Vec<u64>,
        allocate: &mut impl FnMut() -> u64,
    ) -> Vec<Clip> {
        let mut out = Vec::new();
        for clip in clips {
            let end = clip.start_tick.saturating_add(clip.length_ticks);
            if end <= at_tick {
                out.push(clip);
            } else if clip.start_tick >= at_tick {
                let mut clip = clip;
                clip.start_tick = clip.start_tick.saturating_add(length_ticks);
                out.push(clip);
            } else {
                let Some((left, right)) =
                    Self::split_midi_at(allocate, &clip, at_tick - clip.start_tick)
                else {
                    // Preflight refused this edit; keep the clip intact.
                    out.push(clip);
                    continue;
                };
                split.push(left.id);
                out.push(left);
                let mut right = right;
                right.start_tick = right.start_tick.saturating_add(length_ticks);
                out.push(right);
            }
        }
        out
    }

    /// `clips` without what `range` held, closed up.
    fn midi_after_delete(
        clips: Vec<Clip>,
        range: std::ops::Range<u64>,
        allocate: &mut impl FnMut() -> u64,
    ) -> Vec<Clip> {
        let (start_tick, end_tick) = (range.start, range.end);
        let removed = end_tick - start_tick;
        let mut out = Vec::new();
        for clip in clips {
            let clip_end = clip.start_tick.saturating_add(clip.length_ticks);
            if clip_end <= start_tick {
                out.push(clip);
                continue;
            }
            if clip.start_tick >= end_tick {
                let mut clip = clip;
                clip.start_tick -= removed;
                out.push(clip);
                continue;
            }
            // Overlapping the deleted range: keep the surviving edges.
            // Looped patterns are materialised first so later cycles
            // survive the ripple exactly as played.
            let mut clip = clip;
            if !clip.materialize_loop(allocate) {
                debug_assert!(false, "loop preflight must prevent this");
                out.push(clip);
                continue;
            }
            if clip.start_tick < start_tick {
                let cut = start_tick - clip.start_tick;
                let mut left = clip.clone();
                left.length_ticks = cut;
                left.notes = Self::notes_in_range(&clip.notes, 0, cut);
                left.control_events = Self::controls_in_range(&clip.control_events, 0, cut);
                left.takes = clip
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
                    clip.active_take.min(left.takes.len() - 1)
                };
                left.looped = false;
                left.loop_length_ticks = None;
                out.push(left);
            }
            if clip_end > end_tick {
                let cut = end_tick - clip.start_tick;
                let mut right = clip.clone();
                right.advance_sources(clip.offset_ticks.saturating_add(cut) as i64);
                if clip.start_tick >= start_tick {
                    // No left survivor: the right part keeps the clip ID.
                } else {
                    right.id = allocate();
                }
                right.start_tick = end_tick - removed;
                right.length_ticks = clip_end - end_tick;
                right.notes = Self::notes_in_range(&clip.notes, cut, clip.length_ticks);
                if clip.start_tick < start_tick {
                    for note in &mut right.notes {
                        note.id = allocate();
                    }
                }
                right.control_events =
                    Self::controls_in_range(&clip.control_events, cut, clip.length_ticks);
                if clip.start_tick < start_tick {
                    for point in &mut right.control_events {
                        point.id = allocate();
                    }
                }
                right.trimmed_notes.clear();
                right.trimmed_control_events.clear();
                right.trim_chase_ids.clear();
                right.trimmed_takes.clear();
                right.takes = clip
                    .takes
                    .iter()
                    .map(|take| MidiTake {
                        name: take.name.clone(),
                        notes: Self::notes_in_range(&take.notes, cut, clip.length_ticks),
                        control_events: Self::controls_in_range(
                            &take.control_events,
                            cut,
                            clip.length_ticks,
                        ),
                    })
                    .collect();
                if clip.start_tick < start_tick {
                    for take in &mut right.takes {
                        for note in &mut take.notes {
                            note.id = allocate();
                        }
                        for point in &mut take.control_events {
                            point.id = allocate();
                        }
                    }
                }
                right.active_take = if right.takes.is_empty() {
                    0
                } else {
                    clip.active_take.min(right.takes.len() - 1)
                };
                right.offset_ticks = 0;
                right.looped = false;
                right.loop_length_ticks = None;
                out.push(right);
            }
        }
        out
    }

    /// `clips` with `length_ticks` of silence put in at `at_tick`.
    fn audio_after_insert(
        clips: Vec<AudioClip>,
        at_tick: u64,
        length_ticks: u64,
        tempo: &TempoMap,
        allocate: &mut impl FnMut() -> u64,
    ) -> Vec<AudioClip> {
        let mut audio = Vec::new();
        for clip in clips {
            let end = clip.end_tick();
            if end <= at_tick {
                audio.push(clip);
            } else if clip.start_tick >= at_tick {
                let mut clip = clip;
                clip.start_tick = clip.start_tick.saturating_add(length_ticks);
                audio.push(clip);
            } else {
                let pieces = Self::split_audio_at(allocate, &clip, at_tick, tempo);
                for mut piece in pieces {
                    if piece.start_tick >= at_tick {
                        piece.start_tick = piece.start_tick.saturating_add(length_ticks);
                    }
                    audio.push(piece);
                }
            }
        }
        audio
    }

    /// `clips` without what `range` held, closed up.
    fn audio_after_delete(
        clips: Vec<AudioClip>,
        range: std::ops::Range<u64>,
        tempo: &TempoMap,
        after_tempo: &TempoMap,
        allocate: &mut impl FnMut() -> u64,
    ) -> Vec<AudioClip> {
        let (start_tick, end_tick) = (range.start, range.end);
        let removed = end_tick - start_tick;
        let mut audio = Vec::new();
        for clip in clips {
            let clip_end = clip.end_tick();
            if clip_end <= start_tick {
                audio.push(clip);
                continue;
            }
            if clip.start_tick >= end_tick {
                let mut clip = clip;
                let new_start = clip.start_tick - removed;
                clip.retime(tempo, after_tempo, new_start);
                audio.push(clip);
                continue;
            }
            if clip.start_tick < start_tick {
                let pieces = Self::audio_slice_pieces(
                    allocate,
                    &clip,
                    clip.start_tick,
                    start_tick,
                    tempo,
                    clip.id,
                );
                audio.extend(pieces);
            }
            if clip_end > end_tick {
                let first_id = if clip.start_tick >= start_tick {
                    clip.id
                } else {
                    allocate()
                };
                let mut pieces =
                    Self::audio_slice_pieces(allocate, &clip, end_tick, clip_end, tempo, first_id);
                for piece in &mut pieces {
                    let new_start = piece.start_tick - removed;
                    piece.retime(tempo, after_tempo, new_start);
                }
                audio.extend(pieces);
            }
        }
        audio
    }

    /// Inserts `length_ticks` of silence at `at_tick`: clips straddling the
    /// point are split, and everything at/after it (clips, markers, tempo
    /// points, automation) shifts later by the inserted length.
    pub fn insert_time(&mut self, at_tick: u64, length_ticks: u64) -> bool {
        if length_ticks == 0 {
            return true;
        }
        if self.loop_edit_refused(at_tick, at_tick) {
            return false;
        }
        // A ramp across the insertion point would otherwise stretch over
        // the gap: hold its value up to the point and resume it after.
        let before = at_tick.checked_sub(1);
        let edges: Vec<u64> = before.into_iter().chain([at_tick]).collect();
        self.anchor_automation_for_edit(at_tick, at_tick, &edges, false);
        let tempo = self.tempo_map();
        // Allocate split IDs from a seeded counter (written back after the
        // track loop): the old fixed-size pool silently fell back to ID 0
        // for most right-half notes/controls, corrupting note identity.
        let mut next_id = self.next_id.max(1);
        let mut split = Vec::new();
        for track_idx in 0..self.tracks.len() {
            let mut allocate = || {
                let id = next_id;
                next_id = next_id.saturating_add(1);
                id
            };
            let track = &mut *self.tracks[track_idx];

            let clips = std::mem::take(&mut track.clips);
            track.clips =
                Self::midi_after_insert(clips, at_tick, length_ticks, &mut split, &mut allocate);
            track.change_version_midi(|clips| {
                Self::midi_after_insert(
                    clips,
                    at_tick,
                    length_ticks,
                    &mut Vec::new(),
                    &mut allocate,
                )
            });

            track.change_audio_clips(|clips| {
                Self::audio_after_insert(clips, at_tick, length_ticks, &tempo, &mut allocate)
            });

            // Frozen render tracks the audio clips: shift it wholesale when
            // it sits at/after the insertion point. A straddle would need
            // the baked file spliced, which the model cannot do — drop the
            // freeze instead so the (split) source clips play in sync.
            if let Some(mut frozen) = track.frozen.take() {
                let frozen_end = frozen.end_tick();
                if frozen_end <= at_tick {
                    track.frozen = Some(frozen);
                } else if frozen.start_tick >= at_tick {
                    frozen.start_tick = frozen.start_tick.saturating_add(length_ticks);
                    track.frozen = Some(frozen);
                }
            }

            for lane in [&mut track.volume_automation, &mut track.pan_automation] {
                for point in &mut lane.points {
                    if point.tick >= at_tick {
                        point.tick = point.tick.saturating_add(length_ticks);
                    }
                }
            }
            for send in &mut track.send_automation {
                for point in &mut send.lane.points {
                    if point.tick >= at_tick {
                        point.tick = point.tick.saturating_add(length_ticks);
                    }
                }
            }
            for param in &mut track.param_automation {
                for point in &mut param.lane.points {
                    if point.tick >= at_tick {
                        point.tick = point.tick.saturating_add(length_ticks);
                    }
                }
            }
        }
        self.next_id = next_id;
        for clip in split {
            self.make_independent(clip);
        }
        for point in &mut self.master_volume_automation.points {
            if point.tick >= at_tick {
                point.tick = point.tick.saturating_add(length_ticks);
            }
        }
        for param in &mut self.master_param_automation {
            for point in &mut param.lane.points {
                if point.tick >= at_tick {
                    point.tick = point.tick.saturating_add(length_ticks);
                }
            }
        }
        for marker in &mut self.markers {
            if marker.tick >= at_tick {
                marker.tick = marker.tick.saturating_add(length_ticks);
            }
        }
        self.markers.sort_by_key(|m| m.tick);
        for point in &mut self.signature_points {
            if point.tick >= at_tick {
                point.tick = point.tick.saturating_add(length_ticks);
            }
        }
        for point in &mut self.tempo_points {
            if point.tick >= at_tick {
                point.tick = point.tick.saturating_add(length_ticks);
            }
        }
        normalize_tempo_points(&mut self.tempo_points);
        crate::normalize_signature_points(&mut self.signature_points);
        self.align_chord_players();
        true
    }

    /// Ripple-deletes `[start_tick, end_tick)`: content inside is removed
    /// (clips are split at both edges), everything after shifts earlier.
    pub fn delete_time(&mut self, start_tick: u64, end_tick: u64) -> bool {
        if end_tick <= start_tick {
            return true;
        }
        if self.loop_edit_refused(start_tick, end_tick) {
            return false;
        }
        // Breakpoints inside the cut go with it; pin both sides first so the
        // automation before and after plays as it did.
        let before = start_tick.checked_sub(1);
        let edges: Vec<u64> = before.into_iter().chain([end_tick]).collect();
        self.anchor_automation_for_edit(start_tick, end_tick, &edges, false);
        let removed = end_tick - start_tick;
        // Snapshot active, authored MIDI state before discarding the span.
        // A removed section may have been the only place that selected the
        // next instrument or released an earlier pitch bend / pedal.
        let mut state_work = MAX_COMPILED_CONTROL_EVENTS;
        let setup: Vec<_> = self
            .tracks
            .iter()
            .filter_map(|track| {
                let points =
                    control_time::ripple_cut_setup(track, start_tick, end_tick, &mut state_work);
                (!points.is_empty()).then_some((track.id, points))
            })
            .collect();
        let tempo = self.tempo_map();
        // The tempo map after deletion, precomputed so shifted
        // fixed-tempo clips can be retimed from their old start to their
        // new start while the old positions are still on the clips.
        let tempo_at_end = tempo.bpm_at_tick(end_tick);
        let mut after_points: Vec<TempoPoint> = self
            .tempo_points
            .iter()
            .filter(|point| !(start_tick..end_tick).contains(&point.tick))
            .map(|point| TempoPoint {
                tick: if point.tick >= end_tick {
                    point.tick - removed
                } else {
                    point.tick
                },
                bpm: point.bpm,
            })
            .collect();
        // A ripple cut must splice the tempo as it stood at the cut's end on
        // top of the material before the cut, exactly like the meter splice
        // below. Without this, deleting a region that contains a tempo
        // change leaves the earlier tempo playing over the surviving after
        // section, and fixed-tempo audio clips are retimed from the wrong map.
        let mut after_bpm = self.transport.bpm;
        if start_tick == 0 {
            after_bpm = tempo_at_end;
        } else if tempo_at_end != tempo.bpm_at_tick(start_tick - 1) {
            after_points.push(TempoPoint {
                tick: start_tick,
                bpm: tempo_at_end,
            });
        }
        normalize_tempo_points(&mut after_points);
        let after_tempo = TempoMap::new(after_bpm, &after_points);
        let mut next_id = self.next_id.max(1);
        for track_idx in 0..self.tracks.len() {
            let mut allocate = || {
                let id = next_id;
                next_id = next_id.saturating_add(1);
                id
            };
            let track = &mut *self.tracks[track_idx];

            let clips = std::mem::take(&mut track.clips);
            track.clips = Self::midi_after_delete(clips, start_tick..end_tick, &mut allocate);
            track.change_version_midi(|clips| {
                Self::midi_after_delete(clips, start_tick..end_tick, &mut allocate)
            });

            track.change_audio_clips(|clips| {
                Self::audio_after_delete(
                    clips,
                    start_tick..end_tick,
                    &tempo,
                    &after_tempo,
                    &mut allocate,
                )
            });

            // Frozen render tracks the audio clips: shift it wholesale when
            // it sits at/after the deleted range; drop the freeze when the
            // range touches its interior (the baked file cannot be spliced,
            // and the surviving source clips play the edited timeline).
            if let Some(mut frozen) = track.frozen.take() {
                let frozen_end = frozen.end_tick();
                if frozen_end <= start_tick {
                    track.frozen = Some(frozen);
                } else if frozen.start_tick >= end_tick {
                    let new_start = frozen.start_tick - removed;
                    frozen.retime(&tempo, &after_tempo, new_start);
                    track.frozen = Some(frozen);
                }
            }

            for lane in [&mut track.volume_automation, &mut track.pan_automation] {
                lane.points
                    .retain(|p| !(start_tick..end_tick).contains(&p.tick));
                for point in &mut lane.points {
                    if point.tick >= end_tick {
                        point.tick -= removed;
                    }
                }
            }
            for send in &mut track.send_automation {
                send.lane
                    .points
                    .retain(|p| !(start_tick..end_tick).contains(&p.tick));
                for point in &mut send.lane.points {
                    if point.tick >= end_tick {
                        point.tick -= removed;
                    }
                }
            }
            for param in &mut track.param_automation {
                param
                    .lane
                    .points
                    .retain(|p| !(start_tick..end_tick).contains(&p.tick));
                for point in &mut param.lane.points {
                    if point.tick >= end_tick {
                        point.tick -= removed;
                    }
                }
            }
        }
        self.next_id = next_id;
        for (track_id, mut points) in setup {
            // An explicit one-tick controller clip works even if the entire
            // old setup clip was removed or the next note starts after a gap.
            // Keep it first among surviving clips at this join so stable
            // bank/PC ordering precedes their authored boundary events.
            if let Some(id) = self.add_clip(track_id, "MIDI state at section cut", start_tick, 1) {
                for point in &mut points {
                    point.id = self.allocate_id();
                }
                let track = self.track_mut(track_id).expect("Setup track exists");
                let mut clip = track.clips.pop().expect("New setup clip");
                debug_assert_eq!(clip.id, id);
                clip.control_events = points;
                let insert = track
                    .clips
                    .iter()
                    .position(|c| c.start_tick >= start_tick)
                    .unwrap_or(track.clips.len());
                track.clips.insert(insert, clip);
            }
        }
        self.master_volume_automation
            .points
            .retain(|p| !(start_tick..end_tick).contains(&p.tick));
        for point in &mut self.master_volume_automation.points {
            if point.tick >= end_tick {
                point.tick -= removed;
            }
        }
        for param in &mut self.master_param_automation {
            param
                .lane
                .points
                .retain(|p| !(start_tick..end_tick).contains(&p.tick));
            for point in &mut param.lane.points {
                if point.tick >= end_tick {
                    point.tick -= removed;
                }
            }
        }
        self.markers
            .retain(|marker| !(start_tick..end_tick).contains(&marker.tick));
        for marker in &mut self.markers {
            if marker.tick >= end_tick {
                marker.tick -= removed;
            }
        }
        let meter = self.signature_map();
        self.signature_points
            .retain(|point| !(start_tick..=end_tick).contains(&point.tick));
        for point in &mut self.signature_points {
            if point.tick > end_tick {
                point.tick -= removed;
            }
        }
        if start_tick == 0 {
            self.transport.time_signature = meter.at(end_tick);
        } else if meter.at(start_tick - 1) != meter.at(end_tick)
            || meter.floor(end_tick, GridDivision::Bar) == end_tick
                // The point that made start_tick a barline may have been deleted.
                && self.signature_map().floor(start_tick, GridDivision::Bar) != start_tick
        {
            self.signature_points.push(crate::SignaturePoint {
                tick: start_tick,
                signature: meter.at(end_tick),
            });
        }
        self.transport.bpm = after_bpm;
        self.tempo_points = after_points;
        crate::normalize_signature_points(&mut self.signature_points);
        // If the cut ends partway through a bar, the first surviving
        // downbeat must move with the music, even in an unchanged meter.
        if meter.floor(end_tick, GridDivision::Bar) != end_tick {
            let next = meter.bar_tick(meter.bar_index(end_tick).saturating_add(1));
            if next > end_tick && next != u64::MAX {
                let tick = next - removed;
                if self.signature_map().floor(tick, GridDivision::Bar) != tick {
                    self.signature_points.push(crate::SignaturePoint {
                        tick,
                        signature: meter.at(next),
                    });
                    crate::normalize_signature_points(&mut self.signature_points);
                }
            }
        }
        self.align_chord_players();
        true
    }

    /// Duplicates `[start_tick, end_tick)`: inserts the section length at
    /// `end_tick` and copies the section (clips sliced to the range, markers,
    /// tempo points, automation) into the inserted space.
    pub fn duplicate_time(&mut self, start_tick: u64, end_tick: u64) -> bool {
        self.copy_time_to(start_tick, end_tick, end_tick)
    }

    /// Snapshots `[start_tick, end_tick)`, inserts space at `dest_tick`, and
    /// pastes the snapshot directly at `dest_tick` so notes/clips straddling
    /// the source section boundary are never split when `dest_tick != end_tick`.
    pub fn copy_time_to(&mut self, start_tick: u64, end_tick: u64, dest_tick: u64) -> bool {
        if end_tick <= start_tick {
            return true;
        }
        if self.loop_edit_refused(start_tick, end_tick)
            || self.loop_edit_refused(dest_tick, dest_tick)
        {
            return false;
        }
        // Pin the section boundaries so the copy plays exactly what the
        // source plays; when inserting directly at `end_tick`, also pin
        // `end_tick` so following automation keeps its value.
        let mut anchors = vec![start_tick, end_tick - 1];
        anchors.push(dest_tick);
        if let Some(prev) = dest_tick.checked_sub(1) {
            anchors.push(prev);
        }
        anchors.sort_unstable();
        anchors.dedup();
        self.anchor_automation_for_edit(start_tick, end_tick, &anchors, true);
        let len = end_tick - start_tick;
        let tempo = self.tempo_map();
        let meter = self.signature_map();
        let dest_bpm = tempo.bpm_at_tick(dest_tick);
        let dest_meter = meter.at(dest_tick);
        let shift = |tick: u64| tick.saturating_sub(start_tick).saturating_add(dest_tick);

        // Snapshot the section (IDs are placeholders, reassigned on insert).
        let mut midi_copies: Vec<(usize, Clip, u64)> = Vec::new();
        // Carry the known receiver state at the two copy seams, not just
        // the contents of clips intersecting the copied musical range.
        let mut state_work = MAX_COMPILED_CONTROL_EVENTS;
        let mut midi_state_copies = Vec::new();
        for track in &self.tracks {
            let (entry, resume) = control_time::copy_time_setups(
                track,
                start_tick,
                end_tick,
                dest_tick,
                &mut state_work,
            );
            if !entry.is_empty() {
                midi_state_copies.push((track.id, dest_tick, "MIDI state at section copy", entry));
            }
            if !resume.is_empty() {
                midi_state_copies.push((
                    track.id,
                    dest_tick.saturating_add(len),
                    "MIDI state at section copy resume",
                    resume,
                ));
            }
        }
        let mut audio_copies: Vec<(usize, AudioClip)> = Vec::new();
        // The baked file cannot play copies made from the source range.
        // insert_time separately drops freezes straddling the destination.
        let mut frozen_invalidated: Vec<usize> = Vec::new();
        let mut auto_copies: Vec<(usize, u8, Option<usize>, AutomationPoint)> = Vec::new();
        let mut send_auto_copies: Vec<(usize, u64, AutomationPoint)> = Vec::new();
        let mut master_volume_copies: Vec<AutomationPoint> = Vec::new();
        let mut master_param_copies: Vec<(usize, AutomationPoint)> = Vec::new();
        for (index, track) in self.tracks.iter().enumerate() {
            let track = &**track;
            if let Some(frozen) = &track.frozen
                && frozen.start_tick < end_tick
                && frozen.end_tick() > start_tick
            {
                frozen_invalidated.push(index);
            }
            for clip in &track.clips {
                let clip_end = clip.start_tick.saturating_add(clip.length_ticks);
                let from = clip.start_tick.max(start_tick);
                let to = clip_end.min(end_tick);
                if from >= to {
                    continue;
                }
                let mut copy = clip.clone();
                // A linked clip that is copied whole stays part of its phrase,
                // so keep what its edges hide and its loop as they are.
                if (from, to) == (clip.start_tick, clip_end) && self.phrase_of(clip.id).is_some() {
                    copy.start_tick = shift(from);
                    midi_copies.push((index, copy, clip.id));
                    continue;
                }
                if !copy.materialize_loop(&mut || 0) {
                    debug_assert!(false, "loop preflight must prevent this");
                    continue;
                }
                copy.advance_sources(from as i64 - clip.content_start());
                copy.id = 0;
                copy.start_tick = shift(from);
                copy.length_ticks = to - from;
                copy.notes = Self::notes_in_range(
                    &copy.notes.clone(),
                    from - clip.start_tick,
                    to - clip.start_tick,
                );
                let full_controls = copy.control_events.clone();
                copy.control_events = Self::controls_in_range(
                    &full_controls,
                    from - clip.start_tick,
                    to - clip.start_tick,
                );
                comp_expression::carry_at_split(
                    Some(track),
                    clip,
                    &full_controls,
                    from - clip.start_tick,
                    &copy.notes,
                    &mut copy.control_events,
                    &mut || 0,
                );
                copy.trimmed_notes.clear();
                copy.trimmed_control_events.clear();
                copy.trim_chase_ids.clear();
                copy.trimmed_takes.clear();
                copy.takes = copy
                    .takes
                    .iter()
                    .map(|take| {
                        let notes = Self::notes_in_range(
                            &take.notes,
                            from - clip.start_tick,
                            to - clip.start_tick,
                        );
                        let mut control_events = Self::controls_in_range(
                            &take.control_events,
                            from - clip.start_tick,
                            to - clip.start_tick,
                        );
                        comp_expression::carry_at_split(
                            Some(track),
                            clip,
                            &take.control_events,
                            from - clip.start_tick,
                            &notes,
                            &mut control_events,
                            &mut || 0,
                        );
                        MidiTake {
                            name: take.name.clone(),
                            notes,
                            control_events,
                        }
                    })
                    .collect();
                copy.active_take = if copy.takes.is_empty() {
                    0
                } else {
                    clip.active_take.min(copy.takes.len() - 1)
                };
                copy.offset_ticks = 0;
                copy.looped = false;
                copy.loop_length_ticks = None;
                midi_copies.push((index, copy, clip.id));
            }
            for clip in &track.audio_clips {
                let clip_end = clip.end_tick();
                let from = clip.start_tick.max(start_tick);
                let to = clip_end.min(end_tick);
                if from >= to {
                    continue;
                }
                let pieces = Self::audio_slice_pieces(&mut || 0, clip, from, to, &tempo, 0);
                for mut piece in pieces {
                    piece.id = 0;
                    piece.start_tick = shift(piece.start_tick);
                    audio_copies.push((index, piece));
                }
            }
            for (slot, _, lane) in [
                (0_u8, None::<usize>, &track.volume_automation),
                (1_u8, None, &track.pan_automation),
            ] {
                for point in lane
                    .points
                    .iter()
                    .filter(|p| (start_tick..end_tick).contains(&p.tick))
                {
                    auto_copies.push((
                        index,
                        slot,
                        None,
                        AutomationPoint {
                            tick: shift(point.tick),
                            ..*point
                        },
                    ));
                }
            }
            for (param_index, param) in track.param_automation.iter().enumerate() {
                for point in param
                    .lane
                    .points
                    .iter()
                    .filter(|p| (start_tick..end_tick).contains(&p.tick))
                {
                    auto_copies.push((
                        index,
                        2,
                        Some(param_index),
                        AutomationPoint {
                            tick: shift(point.tick),
                            ..*point
                        },
                    ));
                }
            }
            for send in &track.send_automation {
                for point in send
                    .lane
                    .points
                    .iter()
                    .filter(|p| (start_tick..end_tick).contains(&p.tick))
                {
                    send_auto_copies.push((
                        index,
                        send.return_id,
                        AutomationPoint {
                            tick: shift(point.tick),
                            ..*point
                        },
                    ));
                }
            }
        }
        master_volume_copies.extend(
            self.master_volume_automation
                .points
                .iter()
                .filter(|p| (start_tick..end_tick).contains(&p.tick))
                .map(|point| AutomationPoint {
                    tick: shift(point.tick),
                    ..*point
                }),
        );
        for (param_index, param) in self.master_param_automation.iter().enumerate() {
            for point in param
                .lane
                .points
                .iter()
                .filter(|p| (start_tick..end_tick).contains(&p.tick))
            {
                master_param_copies.push((
                    param_index,
                    AutomationPoint {
                        tick: shift(point.tick),
                        ..*point
                    },
                ));
            }
        }
        let marker_copies: Vec<Marker> = self
            .markers
            .iter()
            .filter(|m| (start_tick..end_tick).contains(&m.tick))
            .map(|m| Marker {
                tick: shift(m.tick),
                ..m.clone()
            })
            .collect();
        let signature_copies: Vec<_> = self
            .signature_points
            .iter()
            .filter(|p| (start_tick..end_tick).contains(&p.tick))
            .map(|p| crate::SignaturePoint {
                tick: shift(p.tick),
                ..*p
            })
            .collect();
        let tempo_copies: Vec<TempoPoint> = self
            .tempo_points
            .iter()
            .filter(|p| (start_tick..end_tick).contains(&p.tick))
            .map(|p| TempoPoint {
                tick: shift(p.tick),
                ..*p
            })
            .collect();

        if !self.insert_time(dest_tick, len) {
            return false;
        }
        for index in frozen_invalidated {
            self.tracks[index].frozen = None;
        }

        for (index, mut copy, source) in midi_copies {
            if copy.id != 0 {
                copy.id = self.allocate_id();
                copy.reassign_note_ids(|| self.allocate_id());
                let id = copy.id;
                self.tracks[index].clips.push(copy);
                self.link_copy(source, id);
                continue;
            }
            copy.id = self.allocate_id();
            let mut notes = std::mem::take(&mut copy.notes);
            for note in &mut notes {
                note.id = self.allocate_id();
            }
            copy.notes = notes;
            let mut points = std::mem::take(&mut copy.control_events);
            for point in &mut points {
                point.id = self.allocate_id();
            }
            copy.control_events = points;
            for take in &mut copy.takes {
                for note in &mut take.notes {
                    note.id = self.allocate_id();
                }
                for point in &mut take.control_events {
                    point.id = self.allocate_id();
                }
            }
            self.tracks[index].clips.push(copy);
        }
        for (track_id, tick, name, mut points) in midi_state_copies {
            if let Some(id) = self.add_clip(track_id, name, tick, 1) {
                for point in &mut points {
                    point.id = self.allocate_id();
                }
                let track = self.track_mut(track_id).expect("Setup track exists");
                let mut clip = track.clips.pop().expect("New setup clip");
                debug_assert_eq!(clip.id, id);
                clip.control_events = points;
                let insert = track
                    .clips
                    .iter()
                    .position(|c| c.start_tick >= tick)
                    .unwrap_or(track.clips.len());
                track.clips.insert(insert, clip);
            }
        }
        for (index, mut copy) in audio_copies {
            copy.id = self.allocate_id();
            self.tracks[index].audio_clips.push(copy);
        }
        for (index, slot, param_index, point) in auto_copies {
            let track = &mut *self.tracks[index];
            let lane = match (slot, param_index) {
                (0, _) => &mut track.volume_automation,
                (1, _) => &mut track.pan_automation,
                _ => match param_index.and_then(|i| track.param_automation.get_mut(i)) {
                    Some(param) => &mut param.lane,
                    None => continue,
                },
            };
            lane.points.push(point);
            lane.points.sort_by_key(|p| p.tick);
        }
        for (index, return_id, point) in send_auto_copies {
            let track = &mut *self.tracks[index];
            let lane = if let Some(send) = track
                .send_automation
                .iter_mut()
                .find(|send| send.return_id == return_id)
            {
                &mut send.lane
            } else {
                if track.send_automation.len() >= MAX_RETURNS {
                    continue;
                }
                track.send_automation.push(SendLane {
                    return_id,
                    lane: AutomationLane::default(),
                });
                &mut track
                    .send_automation
                    .last_mut()
                    .expect("lane just pushed")
                    .lane
            };
            lane.points.push(point);
            lane.points.sort_by_key(|p| p.tick);
        }
        self.master_volume_automation
            .points
            .extend(master_volume_copies);
        self.master_volume_automation.points.sort_by_key(|p| p.tick);
        for (param_index, point) in master_param_copies {
            if let Some(param) = self.master_param_automation.get_mut(param_index) {
                param.lane.points.push(point);
                param.lane.points.sort_by_key(|p| p.tick);
            }
        }
        for mut marker in marker_copies {
            marker.id = self.allocate_id();
            self.markers.push(marker);
        }
        self.markers.sort_by_key(|m| m.tick);
        // The copy must start at the tempo/meter the section started at, and
        // the music after the inserted copy must resume at `dest_tick`'s
        // original tempo/meter.
        let start_bpm = tempo.bpm_at_tick(start_tick);
        let end_bpm = tempo.bpm_at_tick(end_tick - 1);
        // Tick zero is represented by the transport's base settings, not
        // an entry in either map (normalization discards zero-tick points).
        // Prepending a section must therefore replace those base settings;
        // the captured destination tempo/meter is restored after the copy.
        if dest_tick == 0 {
            self.transport.bpm = start_bpm;
        } else if (start_bpm - self.tempo_map().bpm_at_tick(dest_tick)).abs() > f64::EPSILON
            || (start_bpm - end_bpm).abs() > f64::EPSILON
        {
            self.tempo_points.push(TempoPoint {
                tick: dest_tick,
                bpm: start_bpm,
            });
        }
        if (dest_bpm - end_bpm).abs() > f64::EPSILON {
            self.tempo_points.push(TempoPoint {
                tick: dest_tick.saturating_add(len),
                bpm: dest_bpm,
            });
        }
        let start_meter = meter.at(start_tick);
        let end_meter = meter.at(end_tick - 1);
        if dest_tick == 0 {
            self.transport.time_signature = start_meter;
        } else if start_meter != self.signature_map().at(dest_tick) || start_meter != end_meter {
            self.signature_points.push(crate::SignaturePoint {
                tick: dest_tick,
                signature: start_meter,
            });
        }
        if dest_meter != end_meter {
            self.signature_points.push(crate::SignaturePoint {
                tick: dest_tick.saturating_add(len),
                signature: dest_meter,
            });
        }
        self.signature_points.extend(signature_copies);
        self.tempo_points.extend(tempo_copies);
        normalize_tempo_points(&mut self.tempo_points);
        crate::normalize_signature_points(&mut self.signature_points);

        // Equal meter values can still have different downbeats. Preserve
        // the first source downbeat in the copy and in the resumed material,
        // including a partial source bar at either join. An ordinary full
        // bar copy already lines up and needs no synthetic conductor events.
        for (src, dst, span) in [
            (start_tick, dest_tick, len),
            (
                dest_tick,
                dest_tick.saturating_add(len),
                u64::MAX - dest_tick,
            ),
        ] {
            let downbeat = if meter.floor(src, GridDivision::Bar) == src {
                src
            } else {
                meter.bar_tick(meter.bar_index(src).saturating_add(1))
            };
            let delta = downbeat.saturating_sub(src);
            if delta >= span {
                continue;
            }
            let Some(tick) = dst.checked_add(delta) else {
                continue;
            };
            if self.signature_map().floor(tick, GridDivision::Bar) != tick {
                self.signature_points.push(crate::SignaturePoint {
                    tick,
                    signature: meter.at(downbeat),
                });
                crate::normalize_signature_points(&mut self.signature_points);
            }
        }
        self.align_chord_players();
        true
    }
}
