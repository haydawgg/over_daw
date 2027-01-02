//! Note and controller edits inside MIDI clips.

use super::*;

fn move_with_pressure(clip: &mut Clip, id: u64, start: u64, pitch: u8, track_channel: u8) {
    let Some(index) = clip.notes.iter().position(|n| n.id == id) else {
        return;
    };
    let original = clip.notes[index];
    let effective_channel = original.channel.unwrap_or(track_channel);
    for p in &mut clip.control_events {
        if p.kind != MidiControlKind::PolyPressure(original.pitch)
            || p.channel.unwrap_or(track_channel) != effective_channel
        {
            continue;
        }
        let owns = |n: &MidiNote| {
            n.pitch == original.pitch
                && n.channel.unwrap_or(track_channel) == effective_channel
                && p.tick >= n.start_tick
                && p.tick - n.start_tick < n.duration_ticks
        };
        if owns(&original) && !clip.notes.iter().any(|n| n.id != id && owns(n)) {
            p.tick = start.saturating_add(p.tick - original.start_tick);
            p.kind = MidiControlKind::PolyPressure(pitch);
        }
    }
    clip.control_events.sort_by_key(|p| p.dispatch_key());
    let n = &mut clip.notes[index];
    n.start_tick = start;
    n.pitch = pitch;
}

/// Whether an implicit timing correction keeps all currently audible note
/// gates and does not reveal previously hidden attacks in a cropped repeat.
fn quantize_preserves_occurrences(note: &MidiNote, target: u64, end: u64, tail: u64) -> bool {
    if note.start_tick == target || note.start_tick >= end || target >= end {
        return false;
    }
    if tail > 0 && tail < end && note.start_tick >= tail && target < tail {
        return false;
    }
    [end, tail].into_iter().all(|boundary| {
        let audible = boundary
            .saturating_sub(note.start_tick)
            .min(note.duration_ticks.max(1));
        boundary.saturating_sub(target) >= audible
    })
}

impl Project {
    /// Indices of notes targeted by a transform (`note_ids` empty = all).
    fn targeted_indices(clip: &Clip, note_ids: &[u64]) -> Vec<usize> {
        if note_ids.is_empty() {
            (0..clip.notes.len()).collect()
        } else {
            let wanted: HashSet<u64> = note_ids.iter().copied().collect();
            clip.notes
                .iter()
                .enumerate()
                .filter(|(_, note)| wanted.contains(&note.id))
                .map(|(idx, _)| idx)
                .collect()
        }
    }

    /// Chop: split targeted notes longer than `step_ticks` into sequential
    /// step-sized slices. Returns the number of notes chopped.
    pub fn chop_notes(
        &mut self,
        track_id: u64,
        clip_id: u64,
        note_ids: &[u64],
        step_ticks: u64,
    ) -> usize {
        let step = step_ticks.max(1);
        // Pre-count (overflow-safe) before allocating any id or note: a
        // long note chopped at a tiny step can ask for billions of slices.
        let (fresh_needed, multiplier) = {
            let Some(clip) = self.clip(track_id, clip_id) else {
                return 0;
            };
            if self.track(track_id).is_some_and(Track::is_frozen) {
                return 0;
            }
            let targeted: HashSet<usize> =
                Self::targeted_indices(clip, note_ids).into_iter().collect();
            let needed: u128 = clip
                .notes
                .iter()
                .enumerate()
                .filter(|(idx, note)| targeted.contains(idx) && note.duration_ticks > step)
                .map(|(_, note)| u128::from(note.duration_ticks.div_ceil(step)) - 1)
                .fold(0, u128::saturating_add);
            (needed, Self::note_event_multiplier(clip))
        };
        // Refuse (project unchanged) when the slices could never be saved,
        // even in a muted clip that does not count toward playback today.
        if fresh_needed > MAX_COMPILED_NOTE_EVENTS as u128
            || !self.note_events_fit(fresh_needed.saturating_mul(multiplier))
        {
            return 0;
        }
        let fresh_needed = fresh_needed as usize;
        let mut fresh: Vec<u64> = (0..fresh_needed).map(|_| self.allocate_id()).collect();
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return 0;
        };
        let targeted: HashSet<usize> = Self::targeted_indices(clip, note_ids).into_iter().collect();
        let mut chopped = 0_usize;
        let mut out: Vec<MidiNote> = Vec::with_capacity(clip.notes.len() + fresh_needed);
        for (idx, note) in std::mem::take(&mut clip.notes).into_iter().enumerate() {
            if targeted.contains(&idx) && note.duration_ticks > step {
                chopped += 1;
                let mut remaining = note.duration_ticks;
                let mut start = note.start_tick;
                let mut first = true;
                while remaining > 0 {
                    let dur = remaining.min(step);
                    out.push(MidiNote {
                        id: if first {
                            note.id
                        } else {
                            fresh.pop().unwrap_or(0)
                        },
                        start_tick: start,
                        duration_ticks: dur,
                        ..note
                    });
                    first = false;
                    start = start.saturating_add(dur);
                    remaining -= dur;
                }
            } else {
                out.push(note);
            }
        }
        clip.notes = out;
        chopped
    }

    /// Strum: offset chord voices (same start) by `idx * |spread_ticks|`
    /// (pitch-ascending for positive spread, descending for negative),
    /// keeping end ticks aligned. Returns notes moved.
    pub fn strum_notes(
        &mut self,
        track_id: u64,
        clip_id: u64,
        note_ids: &[u64],
        spread_ticks: i64,
    ) -> usize {
        if spread_ticks == 0 {
            return 0;
        }
        let Some(track_channel) = self.track(track_id).map(|t| t.midi_output_channel) else {
            return 0;
        };
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return 0;
        };
        let window = clip.editable_midi_ticks();
        let partial = if clip.looped {
            clip.length_ticks % clip.loop_cycle_ticks()
        } else {
            0
        };
        // Each source attack has to remain inside every pass where it was audible.
        // An incomplete final cycle may be the first release the listener hears.
        let first_release = |note: &MidiNote| {
            let end = window.min(note.end_tick());
            if partial > note.start_tick {
                end.min(partial)
            } else {
                end
            }
        };
        let mut groups = std::collections::BTreeMap::<u64, Vec<usize>>::new();
        for idx in Self::targeted_indices(clip, note_ids) {
            let start = clip.notes[idx].start_tick;
            if start < window {
                groups.entry(start).or_default().push(idx);
            }
        }
        let mut shifts = Vec::new();
        let spread = spread_ticks.unsigned_abs();
        for (start, mut members) in groups {
            if members.len() < 2 {
                continue;
            }
            members.sort_by_key(|&idx| clip.notes[idx].pitch);
            if spread_ticks < 0 {
                members.reverse();
            }
            for (voice, &idx) in members.iter().enumerate().skip(1) {
                let shifted = start.saturating_add((voice as u64).saturating_mul(spread));
                if shifted < first_release(&clip.notes[idx]) {
                    shifts.push((idx, shifted));
                }
            }
        }
        // Pair pressure with the original gates before changing any of the rolled voices.
        control_time::strum_pressure(clip, &shifts, track_channel, first_release);
        for &(idx, start) in &shifts {
            let note = &mut clip.notes[idx];
            note.duration_ticks = note.end_tick() - start;
            note.start_tick = start;
        }
        shifts.len()
    }

    /// Scale a whole loop from its cycle start (including rests),
    /// otherwise scale from the earliest targeted note. Controllers follow
    /// when every note does; key pressure always follows its note.
    pub fn scale_notes_time(
        &mut self,
        track_id: u64,
        clip_id: u64,
        note_ids: &[u64],
        num: u64,
        den: u64,
    ) -> usize {
        self.try_scale_notes_time(track_id, clip_id, note_ids, num, den)
            .unwrap_or(0)
    }

    /// Returns the reason if stretching a selection would place a note
    /// outside the playable source. A rejected edit never changes the clip.
    pub fn try_scale_notes_time(
        &mut self,
        track_id: u64,
        clip_id: u64,
        note_ids: &[u64],
        num: u64,
        den: u64,
    ) -> Result<usize, &'static str> {
        if den == 0 || num == 0 {
            return Ok(0);
        }
        let meter = self.signature_map();
        let Some(track_channel) = self.track(track_id).map(|t| t.midi_output_channel) else {
            return Ok(0);
        };
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return Ok(0);
        };
        let targeted = Self::targeted_indices(clip, note_ids);
        let Some(anchor) = targeted.iter().map(|&idx| clip.notes[idx].start_tick).min() else {
            return Ok(0);
        };
        let scale = |value: u64, n: u64, d: u64| {
            u64::try_from(u128::from(value) * u128::from(n) / u128::from(d)).unwrap_or(u64::MAX)
        };
        if clip.looped && targeted.len() == clip.notes.len() {
            // A loop's leading silence belongs to its rhythm. Map timestamps
            // using the actual integer cycle ratio, so even the last tick
            // of an odd-sized loop remains strictly inside the new cycle.
            let old_cycle = clip.loop_cycle_ticks();
            let new_cycle = scale(old_cycle, num, den).max(1);
            let position = |tick| scale(tick, new_cycle, old_cycle);
            for note in &mut clip.notes {
                note.start_tick = position(note.start_tick);
                note.duration_ticks = scale(note.duration_ticks, num, den).max(1);
            }
            for point in &mut clip.control_events {
                point.tick = position(point.tick);
            }
            let scaled_len = (u128::from(clip.length_ticks) * u128::from(new_cycle)
                + u128::from(old_cycle) / 2)
                / u128::from(old_cycle);
            clip.loop_length_ticks = Some(new_cycle);
            clip.length_ticks = u64::try_from(scaled_len)
                .unwrap_or(u64::MAX)
                .clamp(1, loop_max_length(new_cycle));
            // Tails are clipped at the cycle boundary on playback. An
            // overhanging note must not add an entire extra repetition.
            return Ok(targeted.len());
        }
        let position = |tick: u64| anchor.saturating_add(scale(tick - anchor, num, den));
        if clip.looped {
            let limit = clip.editable_midi_ticks();
            // All repeats share these notes. Don't partially stretch the
            // phrase or lengthen the cycle (which would move other voices).
            // Notes already past an arranged window are silent either way.
            if targeted.iter().any(|&i| {
                let start = clip.notes[i].start_tick;
                start < limit && position(start) >= limit
            }) {
                return Err(
                    "Selected notes would start outside the loop cycle. Select the whole pattern to resize it, or turn off looping.",
                );
            }
        }
        // A pedal release that plays now still has to afterwards.
        let last_control = clip
            .control_events
            .iter()
            .map(|point| point.tick)
            .filter(|&tick| {
                targeted.len() == clip.notes.len() && (anchor..clip.length_ticks).contains(&tick)
            })
            .max()
            .map(|tick| position(tick).saturating_add(1));
        let moved = control_time::Moved::of(clip, &targeted);
        for &idx in &targeted {
            let note = &mut clip.notes[idx];
            note.start_tick = position(note.start_tick);
            note.duration_ticks = scale(note.duration_ticks, num, den).max(1);
        }
        control_time::scale(clip, &moved, anchor, track_channel, |offset| {
            scale(offset, num, den)
        });
        if !clip.looped
            && let Some(max_end) = targeted
                .iter()
                .map(|&idx| clip.notes[idx].end_tick())
                .chain(last_control)
                .max()
            && max_end > clip.length_ticks
        {
            clip.length_ticks = meter
                .next(
                    clip.start_tick.saturating_add(max_end.saturating_sub(1)),
                    GridDivision::Bar,
                )
                .saturating_sub(clip.start_tick);
        }
        Ok(targeted.len())
    }

    /// Mirror the audible gates within the selection, including controllers
    /// when every audible note is targeted. A crop retains offcut data, but
    /// that hidden performance must not set the pivot or enter the result.
    pub fn reverse_notes(&mut self, track_id: u64, clip_id: u64, note_ids: &[u64]) -> usize {
        let mut next_id = self.next_id;
        let Some(track_channel) = self.track(track_id).map(|t| t.midi_output_channel) else {
            return 0;
        };
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return 0;
        };
        let window = clip.editable_midi_ticks();
        let mut targeted = Self::targeted_indices(clip, note_ids);
        targeted.retain(|&i| clip.notes[i].start_tick < window);
        let (Some(span_start), Some(stored_end)) = (
            targeted.iter().map(|&i| clip.notes[i].start_tick).min(),
            targeted.iter().map(|&i| clip.notes[i].end_tick()).max(),
        ) else {
            return 0;
        };
        let span_end = stored_end.min(window);
        let moved = control_time::Moved::for_reverse(clip, &targeted, window);
        for &idx in &targeted {
            let note = &mut clip.notes[idx];
            let played_end = note.end_tick().min(window);
            let start = span_start + (span_end - played_end);
            if start != note.start_tick {
                // The original clip edge gated the held note. Once moved
                // earlier, an untrimmed duration would introduce a new hold.
                note.duration_ticks = played_end - note.start_tick;
                note.start_tick = start;
            }
        }
        control_time::reverse(
            clip,
            &moved,
            span_start..span_end,
            track_channel,
            &mut || {
                let id = next_id.max(1);
                next_id = id.saturating_add(1);
                id
            },
        );
        self.next_id = next_id;
        targeted.len()
    }

    /// Mirror targeted pitches about the selection's midpoint pitch.
    /// Returns notes inverted.
    pub fn invert_notes(&mut self, track_id: u64, clip_id: u64, note_ids: &[u64]) -> usize {
        let Some(track) = self.track_mut(track_id).filter(|t| !t.is_frozen()) else {
            return 0;
        };
        let channel = track.midi_output_channel;
        let Some(clip) = track.clips.iter_mut().find(|c| c.id == clip_id) else {
            return 0;
        };
        let targeted = Self::targeted_indices(clip, note_ids);
        let (Some(lo), Some(hi)) = (
            targeted.iter().map(|&i| clip.notes[i].pitch).min(),
            targeted.iter().map(|&i| clip.notes[i].pitch).max(),
        ) else {
            return 0;
        };
        let mirror = |key: u8| (i16::from(lo) + i16::from(hi) - i16::from(key)) as u8;
        // Remap key pressure against the original voicing, before any notes swap keys.
        if lo != hi {
            pitch_inversion::remap_pressure(clip, &targeted, channel, mirror);
            for &idx in &targeted {
                clip.notes[idx].pitch = mirror(clip.notes[idx].pitch);
            }
        }
        targeted.len()
    }

    /// Deletes an audio clip by ID from `track_id`. Returns `true` if removed.
    pub fn delete_audio_clip(&mut self, track_id: u64, clip_id: u64) -> bool {
        let Some(track) = self.track_mut(track_id).filter(|t| !t.is_frozen()) else {
            return false;
        };
        let before = track.audio_clips.len();
        track.audio_clips.retain(|c| c.id != clip_id);
        track.audio_clips.len() != before
    }

    /// Adds a sanitized MIDI note into `(track_id, clip_id)` and returns its unique note ID.
    pub fn add_note(
        &mut self,
        track_id: u64,
        clip_id: u64,
        pitch: u8,
        velocity: u8,
        start_tick: u64,
        duration_ticks: u64,
    ) -> Option<u64> {
        self.add_note_with_channel(
            track_id,
            clip_id,
            pitch,
            velocity,
            start_tick,
            duration_ticks,
            None,
        )
    }

    /// Like [`Self::add_note`], pinning the note to an explicit MIDI channel.
    #[allow(clippy::too_many_arguments)]
    pub fn add_note_with_channel(
        &mut self,
        track_id: u64,
        clip_id: u64,
        pitch: u8,
        velocity: u8,
        start_tick: u64,
        duration_ticks: u64,
        channel: Option<u8>,
    ) -> Option<u64> {
        let note_id = self.allocate_id();
        let clip = self.clip_mut(track_id, clip_id)?;
        clip.notes.push(MidiNote {
            id: note_id,
            pitch: pitch.min(127),
            velocity: velocity.clamp(1, 127),
            start_tick,
            duration_ticks: duration_ticks.max(1),
            channel: channel.map(|channel| channel.min(15)),
        });
        Some(note_id)
    }

    /// Moves a note to `(start_tick, pitch)` (`pitch` clamped to `0..=127`). Returns `true` if changed.
    pub fn move_note(
        &mut self,
        track_id: u64,
        clip_id: u64,
        note_id: u64,
        start_tick: u64,
        pitch: u8,
    ) -> bool {
        let pitch = pitch.min(127);
        let Some(track_channel) = self.track(track_id).map(|t| t.midi_output_channel) else {
            return false;
        };
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return false;
        };
        let Some(note) = clip.notes.iter_mut().find(|n| n.id == note_id) else {
            return false;
        };
        if note.start_tick == start_tick && note.pitch == pitch {
            return false;
        }
        move_with_pressure(clip, note_id, start_tick, pitch, track_channel);
        true
    }

    /// Apply explicit position, pitch, velocity, and duration edits as one performance.
    /// IDs identify notes on this clip; the original recorded channels stay unchanged.
    pub fn update_notes(&mut self, track_id: u64, clip_id: u64, edits: &[MidiNote]) -> usize {
        let Some(channel) = self.track(track_id).map(|track| track.midi_output_channel) else {
            return 0;
        };
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return 0;
        };
        let by_id: std::collections::HashMap<_, _> = edits.iter().map(|n| (n.id, n)).collect();
        let changed: Vec<_> = clip
            .notes
            .iter()
            .enumerate()
            .filter_map(|(i, old)| {
                let n = by_id.get(&old.id)?;
                let next = MidiNote {
                    start_tick: n.start_tick,
                    pitch: n.pitch.min(127),
                    duration_ticks: n.duration_ticks.max(1),
                    velocity: n.velocity.clamp(1, 127),
                    ..*old
                };
                (next != *old).then_some((i, next))
            })
            .collect();
        control_time::edit_note_pressure(clip, &changed, channel);
        for &(index, note) in &changed {
            clip.notes[index] = note;
        }
        changed.len()
    }

    /// Snap a note only when every currently audible occurrence will keep its duration.
    /// Explicit move/resize commands remain free to edit beyond the arranged range.
    pub fn quantize_note_to(
        &mut self,
        track_id: u64,
        clip_id: u64,
        note_id: u64,
        target: u64,
    ) -> bool {
        let Some(track_channel) = self.track(track_id).map(|t| t.midi_output_channel) else {
            return false;
        };
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return false;
        };
        let end = clip.editable_midi_ticks();
        let tail = if clip.looped {
            clip.length_ticks % clip.loop_cycle_ticks()
        } else {
            0
        };
        let Some(note) = clip.notes.iter_mut().find(|n| n.id == note_id) else {
            return false;
        };
        if !quantize_preserves_occurrences(note, target, end, tail) {
            return false;
        }
        let pitch = note.pitch;
        move_with_pressure(clip, note_id, target, pitch, track_channel);
        true
    }

    /// Apply a set of implicit timing corrections, each note ID at most once,
    /// with the same gate protection and key-pressure ownership as a single
    /// quantize operation. Plain MIDI clips take a single linear pass rather
    /// than repeatedly searching the entire note list.
    pub fn quantize_notes_to(
        &mut self,
        track_id: u64,
        clip_id: u64,
        targets: &[(u64, u64)],
    ) -> usize {
        if targets.is_empty() {
            return 0;
        }
        let Some(track_channel) = self.track(track_id).map(|t| t.midi_output_channel) else {
            return 0;
        };
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return 0;
        };
        let end = clip.editable_midi_ticks();
        let tail = if clip.looped {
            clip.length_ticks % clip.loop_cycle_ticks()
        } else {
            0
        };
        let targets: std::collections::HashMap<_, _> = targets.iter().copied().collect();
        let has_pressure = clip
            .control_events
            .iter()
            .any(|point| matches!(point.kind, MidiControlKind::PolyPressure(_)));
        let mut accepted = Vec::new();
        for (index, note) in clip.notes.iter().enumerate() {
            if let Some(&target) = targets.get(&note.id)
                && quantize_preserves_occurrences(note, target, end, tail)
            {
                accepted.push((index, target));
            }
        }
        if has_pressure && !accepted.is_empty() {
            control_time::move_start_pressure(clip, &accepted, track_channel);
        }
        for &(index, target) in &accepted {
            clip.notes[index].start_tick = target;
        }
        accepted.len()
    }

    /// Resizes a note's `duration_ticks` (clamped `>= 1`). Returns `true` if changed.
    pub fn resize_note(
        &mut self,
        track_id: u64,
        clip_id: u64,
        note_id: u64,
        duration_ticks: u64,
    ) -> bool {
        let duration_ticks = duration_ticks.max(1);
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return false;
        };
        let Some(note) = clip.notes.iter_mut().find(|n| n.id == note_id) else {
            return false;
        };
        if note.duration_ticks == duration_ticks {
            return false;
        }
        note.duration_ticks = duration_ticks;
        true
    }

    /// Sets a note's velocity (`1..=127`). Returns `true` if changed.
    pub fn set_note_velocity(
        &mut self,
        track_id: u64,
        clip_id: u64,
        note_id: u64,
        velocity: u8,
    ) -> bool {
        let velocity = velocity.clamp(1, 127);
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return false;
        };
        let Some(note) = clip.notes.iter_mut().find(|n| n.id == note_id) else {
            return false;
        };
        if note.velocity == velocity {
            return false;
        }
        note.velocity = velocity;
        true
    }

    /// Deletes all notes in `note_ids` from `(track_id, clip_id)`. Returns count removed.
    pub fn delete_notes(&mut self, track_id: u64, clip_id: u64, note_ids: &[u64]) -> usize {
        if note_ids.is_empty() {
            return 0;
        }
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return 0;
        };
        let before = clip.notes.len();
        clip.notes.retain(|n| !note_ids.contains(&n.id));
        let removed = before - clip.notes.len();
        if removed > 0 {
            // Also drop the hidden heads of deleted notes, or untrimming would bring them back.
            clip.trimmed_notes.retain(|n| !note_ids.contains(&n.id));
        }
        removed
    }

    /// Adds (or updates, when a point of the same `kind` already sits at `tick`) a
    /// controller point in `(track_id, clip_id)` and returns its ID.
    pub fn add_control_point(
        &mut self,
        track_id: u64,
        clip_id: u64,
        kind: MidiControlKind,
        tick: u64,
        value: i16,
    ) -> Option<u64> {
        self.add_control_point_with_channel(track_id, clip_id, kind, tick, value, None)
    }

    /// Like [`Self::add_control_point`], pinning the point to an explicit MIDI channel.
    pub fn add_control_point_with_channel(
        &mut self,
        track_id: u64,
        clip_id: u64,
        kind: MidiControlKind,
        tick: u64,
        value: i16,
        channel: Option<u8>,
    ) -> Option<u64> {
        if !kind.is_persistable() {
            return None;
        }
        let value = kind.clamp_value(value);
        let channel = channel.map(|channel| channel.min(15));
        {
            let clip = self.clip_mut(track_id, clip_id)?;
            if let Some(point) = clip
                .control_events
                .iter_mut()
                .find(|p| p.kind == kind && p.tick == tick && p.channel == channel)
            {
                let id = point.id;
                if point.value != value {
                    point.value = value;
                    clip.trim_chase_ids.retain(|&chased| chased != id);
                }
                return Some(id);
            }
        }
        let id = self.allocate_id();
        let clip = self.clip_mut(track_id, clip_id)?;
        clip.control_events.push(MidiControlPoint {
            id,
            tick,
            kind,
            value,
            channel,
        });
        clip.control_events.sort_by_key(|p| p.dispatch_key());
        Some(id)
    }

    /// Moves a controller point to `(tick, value)`. If another point of the same
    /// kind and channel occupies `tick`, that point is replaced (the moved point keeps
    /// its ID). A value-only edit of an ordered bank message preserves its companions.
    /// Returns `true` if changed.
    pub fn move_control_point(
        &mut self,
        track_id: u64,
        clip_id: u64,
        point_id: u64,
        tick: u64,
        value: i16,
    ) -> bool {
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return false;
        };
        let Some(index) = clip.control_events.iter().position(|p| p.id == point_id) else {
            return false;
        };
        let kind = clip.control_events[index].kind;
        let channel = clip.control_events[index].channel;
        let value = kind.clamp_value(value);
        if clip.control_events[index].tick == tick && clip.control_events[index].value == value {
            return false;
        }
        // Exact value edits to an ordered bank message must not erase its
        // same-tick companion. A genuine reposition keeps the old collision
        // policy; the MCP rejects an ambiguous move before reaching here.
        if !(kind.is_bank_program() && clip.control_events[index].tick == tick)
            && let Some(other) = clip.control_events.iter().position(|p| {
                p.id != point_id && p.kind == kind && p.tick == tick && p.channel == channel
            })
        {
            clip.control_events.remove(other);
        }
        let index = clip
            .control_events
            .iter()
            .position(|p| p.id == point_id)
            .unwrap_or(0);
        clip.control_events[index].tick = tick;
        clip.control_events[index].value = value;
        clip.trim_chase_ids.retain(|&chased| chased != point_id);
        clip.control_events.sort_by_key(|p| p.dispatch_key());
        true
    }

    /// Deletes controller points in `point_ids` from `(track_id, clip_id)`. Returns count removed.
    pub fn delete_control_points(
        &mut self,
        track_id: u64,
        clip_id: u64,
        point_ids: &[u64],
    ) -> usize {
        if point_ids.is_empty() {
            return 0;
        }
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return 0;
        };
        let before = clip.control_events.len();
        clip.control_events.retain(|p| !point_ids.contains(&p.id));
        before - clip.control_events.len()
    }

    /// Transposes every note in `(track_id, clip_id)` by `semitones` (clamped to `0..=127`).
    pub fn transpose_clip(&mut self, track_id: u64, clip_id: u64, semitones: i8) -> bool {
        if semitones == 0 {
            return false;
        }
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return false;
        };
        let shift = i16::from(semitones);
        let mut changed = false;
        for note in &mut clip.notes {
            let next_pitch = (i16::from(note.pitch) + shift).clamp(0, 127) as u8;
            if next_pitch != note.pitch {
                note.pitch = next_pitch;
                changed = true;
            }
        }
        // Poly pressure is addressed by key: it follows its notes.
        for point in &mut clip.control_events {
            if let MidiControlKind::PolyPressure(pitch) = point.kind {
                let next_pitch = (i16::from(pitch) + shift).clamp(0, 127) as u8;
                point.kind = MidiControlKind::PolyPressure(next_pitch);
            }
        }
        changed
    }

    /// Transposes only the notes whose IDs appear in `note_ids` by `semitones` (clamped to `0..=127`).
    pub fn transpose_notes(
        &mut self,
        track_id: u64,
        clip_id: u64,
        note_ids: &[u64],
        semitones: i8,
    ) -> bool {
        if semitones == 0 || note_ids.is_empty() {
            return false;
        }
        let Some(track) = self.track_mut(track_id).filter(|t| !t.is_frozen()) else {
            return false;
        };
        let channel = track.midi_output_channel;
        let Some(clip) = track.clips.iter_mut().find(|c| c.id == clip_id) else {
            return false;
        };
        let selected = Self::targeted_indices(clip, note_ids);
        let transpose = |key: u8| (i16::from(key) + i16::from(semitones)).clamp(0, 127) as u8;
        // Like inversion, this is a simultaneous voicing change. Resolve
        // the effective channel and protect both the stationary source key
        // and an occupied destination key before moving any notes.
        pitch_inversion::remap_pressure(clip, &selected, channel, transpose);
        let mut changed = false;
        for i in selected {
            let note = &mut clip.notes[i];
            let next = transpose(note.pitch);
            changed |= next != note.pitch;
            note.pitch = next;
        }
        changed
    }

    /// Merges two or more MIDI clips on one track into a single clip spanning all of them,
    /// keeping exactly what was audible: notes past a clip's end are dropped and notes
    /// that overrun it are shortened. The earliest clip keeps its ID and name.
    /// Refuse a join that would discard takes or combine different mute states.
    pub fn join_clips(&mut self, track_id: u64, clip_ids: &[u64]) -> Option<u64> {
        // A frozen track plays its render; editing the hidden source clips
        // would silently desync it (same guard as every other clip edit).
        if self.track(track_id).is_some_and(|t| t.is_frozen()) {
            return None;
        }
        let mut nid = self.next_id.max(1);
        let track = self.track_mut(track_id)?;
        let mut picked: Vec<Clip> = track
            .clips
            .iter()
            .filter(|clip| clip_ids.contains(&clip.id))
            .cloned()
            .collect();
        // A single resulting clip cannot preserve two different mute states.
        if picked.len() < 2
            || picked
                .iter()
                .any(|clip| clip.muted != picked[0].muted || !clip.takes.is_empty())
        {
            return None;
        }
        // Preserve track order for simultaneous MIDI messages. In particular,
        // the last program change at a tick determines which patch plays.
        let earliest = picked.iter().min_by_key(|c| (c.start_tick, c.id))?;
        let (start, keep) = (earliest.start_tick, earliest.id);
        // Looped clips contribute every repetition, not just the pattern.
        for clip in &mut picked {
            if !clip.materialize_loop(&mut || {
                let id = nid;
                nid = nid.saturating_add(1);
                id
            }) {
                return None;
            }
        }

        let end = picked
            .iter()
            .map(|clip| clip.start_tick.saturating_add(clip.length_ticks))
            .max()
            .unwrap_or(start);
        let mut notes = Vec::new();
        let mut control_events = Vec::new();
        for clip in &picked {
            let shift = clip.start_tick - start;
            for point in clip
                .control_events
                .iter()
                .filter(|p| p.tick < clip.length_ticks)
            {
                control_events.push(MidiControlPoint {
                    tick: point.tick.saturating_add(shift),
                    ..*point
                });
            }
            for note in clip
                .notes
                .iter()
                .filter(|n| n.start_tick < clip.length_ticks)
            {
                notes.push(MidiNote {
                    start_tick: note.start_tick.saturating_add(shift),
                    duration_ticks: note
                        .duration_ticks
                        .min(clip.length_ticks - note.start_tick)
                        .max(1),
                    ..*note
                });
            }
        }
        notes.sort_by_key(|note| (note.start_tick, note.pitch));
        control_events.sort_by_key(|p| (p.tick, p.kind.dispatch_order()));

        track
            .clips
            .retain(|clip| clip.id == keep || !clip_ids.contains(&clip.id));
        let joined = track.clips.iter_mut().find(|clip| clip.id == keep)?;
        joined.length_ticks = (end - start).max(1);
        joined.notes = notes;
        joined.control_events = control_events;
        joined.takes.clear();
        joined.active_take = 0;
        joined.trimmed_notes.clear();
        joined.trimmed_control_events.clear();
        joined.trim_chase_ids.clear();
        joined.trimmed_takes.clear();
        joined.sources.clear();
        joined.offset_ticks = 0;
        // A joined clip is no longer the earliest clip's loop: keeping its
        // cycle would silently drop every note past the old cycle length.
        joined.looped = false;
        joined.loop_length_ticks = None;
        self.next_id = self.next_id.max(nid);
        // The joined clip holds more than its phrase did. The copies of that
        // phrase stay as they are.
        self.make_independent(keep);
        Some(keep)
    }

    /// Makes notes play back-to-back: each targeted note ends where the next targeted note
    /// (of any pitch) begins. Chord notes share an end. The last notes keep their length.
    /// Targets `note_ids`, or every note in the clip when it is empty.
    /// Returns how many notes changed.
    pub fn legato_notes(&mut self, track_id: u64, clip_id: u64, note_ids: &[u64]) -> usize {
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return 0;
        };
        let targeted = |note: &MidiNote| note_ids.is_empty() || note_ids.contains(&note.id);
        let mut starts: Vec<u64> = clip
            .notes
            .iter()
            .filter(|n| targeted(n))
            .map(|n| n.start_tick)
            .collect();
        starts.sort_unstable();
        starts.dedup();
        let mut changed = 0;
        for note in clip.notes.iter_mut().filter(|n| targeted(n)) {
            let next = starts.partition_point(|&start| start <= note.start_tick);
            let Some(&next_start) = starts.get(next) else {
                continue;
            };
            let duration = next_start - note.start_tick;
            if note.duration_ticks != duration {
                note.duration_ticks = duration;
                changed += 1;
            }
        }
        changed
    }

    /// Adds small, repeatable variation so programmed parts sound less mechanical: starts move
    /// by up to `±timing_ticks` (kept inside the clip) and velocities by up to `±velocity`.
    /// `seed` picks the variation, so the same seed gives the same result.
    /// Targets `note_ids`, or every note in the clip when it is empty.
    /// Returns how many notes changed.
    pub fn humanize_notes(
        &mut self,
        track_id: u64,
        clip_id: u64,
        note_ids: &[u64],
        timing_ticks: u64,
        velocity: u8,
        seed: u64,
    ) -> usize {
        if timing_ticks == 0 && velocity == 0 {
            return 0;
        }
        let Some(track_channel) = self.track(track_id).map(|track| track.midi_output_channel)
        else {
            return 0;
        };
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return 0;
        };
        let source_end = clip.editable_midi_ticks();
        let tail = if clip.looped {
            clip.length_ticks % clip.loop_cycle_ticks()
        } else {
            0
        };
        // Preserve original gates until pressure ownership is resolved for
        // the whole batch. Ordinary clips keep the allocation-free path.
        let follow_pressure = timing_ticks != 0
            && clip
                .control_events
                .iter()
                .any(|p| matches!(p.kind, MidiControlKind::PolyPressure(_)));
        let mut retimed = Vec::new();
        let mut retimed_velocities = Vec::new();
        let mut changed = 0;
        for (index, note) in clip.notes.iter_mut().enumerate() {
            if !note_ids.is_empty() && !note_ids.contains(&note.id) {
                continue;
            }
            if note.start_tick >= source_end {
                // Hidden notes beyond the arranged end (or cycle) must not be
                // clamped or altered by humanize.
                continue;
            }
            // Stored durations can run past the arrangement boundary. Keep
            // the portion of a final pickup that was actually audible.
            let last_keeping_gate = |end: u64| {
                let audible = note.duration_ticks.max(1).min(end - note.start_tick);
                end - audible
            };
            let mut first_start = 0u64;
            let mut last_start = if clip.looped {
                let remaining = source_end - note.start_tick;
                if note.duration_ticks.max(1) < remaining {
                    // Delay a short hit only as far as it can keep its whole
                    // duration. Clamping its onset to the final tick makes a click.
                    source_end - note.duration_ticks.max(1)
                } else {
                    // A note that rings to the cycle end is gated there anyway.
                    // Let it move late too (or Humanize only rushes), keeping
                    // at least the humanize window audible.
                    source_end.saturating_sub(timing_ticks).max(note.start_tick)
                }
            } else {
                last_keeping_gate(source_end)
            };
            if tail > 0 && tail < source_end {
                if note.start_tick < tail {
                    // Merely retaining the attack can leave just a one-tick
                    // click. Preserve the audible gate of the cropped copy.
                    last_start = last_start.min(last_keeping_gate(tail));
                } else {
                    // Keep hits after the cropped repeat from sneaking into it.
                    first_start = tail;
                }
            }
            let mut rng = splitmix64(seed ^ note.id.wrapping_mul(0x9E37_79B9_7F4A_7C15));
            let mut offset = |range: u64| -> i64 {
                rng = splitmix64(rng);
                let span = range.saturating_mul(2).saturating_add(1);
                (rng % span) as i64 - range as i64
            };
            let start = note
                .start_tick
                .saturating_add_signed(offset(timing_ticks))
                .clamp(first_start, last_start);
            let vel = (i64::from(note.velocity) + offset(u64::from(velocity))).clamp(1, 127) as u8;
            if (start, vel) != (note.start_tick, note.velocity) {
                if follow_pressure && start != note.start_tick {
                    retimed.push((index, start));
                    retimed_velocities.push(vel);
                } else {
                    note.start_tick = start;
                    note.velocity = vel;
                    changed += 1;
                }
            }
        }
        if !retimed.is_empty() {
            control_time::humanize_start_pressure(clip, &mut retimed, track_channel);
            for ((index, start), vel) in retimed.into_iter().zip(retimed_velocities) {
                let note = &mut clip.notes[index];
                if (note.start_tick, note.velocity) != (start, vel) {
                    note.start_tick = start;
                    note.velocity = vel;
                    changed += 1;
                }
            }
        }
        changed
    }

    /// Removes all notes inside `(track_id, clip_id)`. Returns `true` if the clip was non-empty.
    pub fn clear_clip(&mut self, track_id: u64, clip_id: u64) -> bool {
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return false;
        };
        if clip.notes.is_empty()
            && clip.trimmed_notes.is_empty()
            && clip.trimmed_control_events.is_empty()
            && clip.trimmed_takes.is_empty()
            && clip.control_events.is_empty()
            && clip.takes.is_empty()
        {
            return false;
        }
        clip.notes.clear();
        clip.trimmed_notes.clear();
        clip.trimmed_control_events.clear();
        clip.trim_chase_ids.clear();
        clip.trimmed_takes.clear();
        clip.sources.clear();
        clip.control_events.clear();
        // Takes hold full-pattern snapshots; leaving them would resurrect
        // every note on the next sanitize/take switch.
        clip.takes.clear();
        clip.active_take = 0;
        true
    }
}
