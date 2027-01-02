//! Clip create/move/resize/delete, looping, gain, takes and comping.

use super::*;

/// Timeline operations which preserve the alignment of linked recordings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkedAudioEdit {
    Split { at: u64 },
    TrimStart { at: u64 },
    Resize { length: u64 },
}

impl Project {
    /// Match an edit group by unique timeline bounds; never guess at a
    /// stacked, frozen, or missing microphone clip.
    #[must_use]
    pub fn linked_audio_members(&self, track: u64, id: u64) -> Option<Vec<(u64, u64)>> {
        let source = self.track(track)?;
        let clip = self.audio_clip(track, id)?;
        let mut result = vec![(track, id)];
        if source.is_frozen() {
            return None;
        }
        if source.edit_group != 0 {
            for t in self
                .tracks
                .iter()
                .filter(|t| t.edit_group == source.edit_group)
            {
                if t.is_frozen() {
                    return None;
                }
                let mut matches = t.audio_clips.iter().filter(|c| {
                    (c.start_tick, c.length_ticks) == (clip.start_tick, clip.length_ticks)
                });
                let matched = matches.next()?;
                if matches.next().is_some() {
                    return None;
                }
                if t.id != track {
                    result.push((t.id, matched.id));
                }
            }
        }
        Some(result)
    }

    /// Apply an exact edge edit to every member of the microphone group.
    /// Returns each track and all of its resulting pieces (left-to-right),
    /// with the selected track first. A failed dry trial never consumes IDs
    /// or exposes a half-edited group, even when loop slices differ.
    pub fn edit_linked_audio(
        &mut self,
        track: u64,
        id: u64,
        edit: LinkedAudioEdit,
    ) -> Result<Vec<(u64, Vec<u64>)>, &'static str> {
        let members = self
            .linked_audio_members(track, id)
            .ok_or("Linked audio needs exactly one matching, unfrozen clip on every group track")?;
        let c = self.audio_clip(track, id).ok_or("Missing audio clip")?;
        let (start, end) = (c.start_tick, c.end_tick());
        let expected_bounds = match edit {
            LinkedAudioEdit::Split { at } if start < at && at < end => (start, end),
            LinkedAudioEdit::TrimStart { at } if at < end && at != start => (at, end),
            LinkedAudioEdit::Resize { length } if length > 0 => (
                start,
                start.checked_add(length).ok_or("Clip end out of range")?,
            ),
            _ => return Err("Invalid audio edge"),
        };
        let mut trial = self.clone();
        let mut results = Vec::with_capacity(members.len());
        for (t, c) in members {
            let row = trial
                .track(t)
                .filter(|t| t.accepts_clips())
                .ok_or("Linked track is not editable")?;
            let pos = row
                .audio_clips
                .iter()
                .position(|x| x.id == c)
                .ok_or("Missing linked clip")?;
            let count = row.audio_clips.len();
            let pieces = match edit {
                LinkedAudioEdit::Split { at } => trial
                    .split_audio_clip(t, c, at)
                    .ok_or("Invalid linked split")?,
                LinkedAudioEdit::TrimStart { at } => {
                    trial.trim_audio_clip_start(t, c, at).ok_or("One linked recording or alternate take lacks the earlier source audio, or the trim is invalid")?;
                    // A loop trim may prepend or materialize multiple pieces;
                    // the trim helper replaces precisely this row's old slot.
                    let row = trial.track(t).ok_or("Missing linked track")?;
                    let added = row
                        .audio_clips
                        .len()
                        .checked_sub(count)
                        .ok_or("Invalid trim result")?;
                    row.audio_clips
                        .get(pos..pos + added + 1)
                        .ok_or("Missing trim pieces")?
                        .iter()
                        .map(|x| x.id)
                        .collect()
                }
                LinkedAudioEdit::Resize { length } => {
                    if trial
                        .audio_clip(t, c)
                        .is_some_and(|x| x.length_ticks != length)
                        && !trial.resize_audio_clip(t, c, length)
                    {
                        return Err("Invalid linked resize");
                    }
                    vec![c]
                }
            };
            let mut cursor = expected_bounds.0;
            for &piece in &pieces {
                let x = trial.audio_clip(t, piece).ok_or("Missing audio piece")?;
                if x.start_tick != cursor || x.length_ticks == 0 {
                    return Err("The linked edit would leave a gap or overlap");
                }
                cursor = x.end_tick();
            }
            if cursor != expected_bounds.1 {
                return Err("One linked member cannot reach the requested boundary");
            }
            results.push((t, pieces));
        }
        // Reject divergent loop-piece geometry and accidental relinking to
        // pre-existing clips. Matching original bounds alone is insufficient.
        for (i, &piece) in results[0].1.iter().enumerate() {
            let mut expected = Vec::with_capacity(results.len());
            for (t, pieces) in &results {
                if pieces.len() != results[0].1.len() {
                    return Err("The linked edit would produce differently sliced recordings");
                }
                expected.push((*t, pieces[i]));
            }
            let mut actual = trial
                .linked_audio_members(track, piece)
                .ok_or("The linked edit would leave ambiguous or misaligned microphones")?;
            expected.sort_unstable();
            actual.sort_unstable();
            if actual != expected {
                return Err("The linked edit would switch to a different recording");
            }
        }
        *self = trial;
        Ok(results)
    }

    /// Adds a MIDI clip to `track_id` at `[start_tick, start_tick + length_ticks)` and returns its ID.
    pub fn add_clip(
        &mut self,
        track_id: u64,
        name: impl Into<String>,
        start_tick: u64,
        length_ticks: u64,
    ) -> Option<u64> {
        if !self.track(track_id)?.accepts_clips() {
            return None;
        }
        let clip_id = self.allocate_id();
        let track = self.track_mut(track_id)?;
        track.clips.push(Clip {
            pattern: None,
            trimmed_notes: Vec::new(),
            trimmed_control_events: Vec::new(),
            trim_chase_ids: Vec::new(),
            trimmed_takes: Vec::new(),
            offset_ticks: 0,
            id: clip_id,
            name: name.into(),
            start_tick,
            length_ticks: length_ticks.max(1),
            notes: Vec::new(),
            control_events: Vec::new(),
            looped: false,
            loop_length_ticks: None,
            takes: Vec::new(),
            active_take: 0,
            sources: Vec::new(),
            muted: false,
            color: None,
        });
        Some(clip_id)
    }

    /// Moves a clip's timeline start tick. Returns `true` if the value changed.
    pub fn move_clip(&mut self, track_id: u64, clip_id: u64, start_tick: u64) -> bool {
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return false;
        };
        if clip.start_tick == start_tick {
            return false;
        }
        clip.start_tick = start_tick;
        true
    }

    /// Resizes a clip's length in ticks (clamped `>= 1`). Returns `true` if changed.
    pub fn resize_clip(&mut self, track_id: u64, clip_id: u64, length_ticks: u64) -> bool {
        if self.track(track_id).is_some_and(|track| track.is_frozen()) {
            return false;
        }
        let Some(clip) = self.clip(track_id, clip_id) else {
            return false;
        };
        let cap = if clip.looped {
            Some(self.midi_loop_length_cap(track_id, clip))
        } else {
            None
        };
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return false;
        };
        let clamped = match cap {
            Some(cap) => length_ticks.max(1).min(cap),
            None => length_ticks.max(1),
        };
        if clip.length_ticks == clamped {
            return false;
        }
        clip.length_ticks = clamped;
        true
    }

    /// Deletes a clip by ID from `track_id`. Returns `true` if a clip was removed.
    pub fn delete_clip(&mut self, track_id: u64, clip_id: u64) -> bool {
        let Some(track) = self.track_mut(track_id).filter(|t| !t.is_frozen()) else {
            return false;
        };
        let before = track.clips.len();
        track.clips.retain(|c| c.id != clip_id);
        track.clips.len() != before
    }

    /// Looks up an audio clip by `(track_id, clip_id)`.
    #[must_use]
    pub fn audio_clip(&self, track_id: u64, clip_id: u64) -> Option<&AudioClip> {
        self.track(track_id)?
            .audio_clips
            .iter()
            .find(|c| c.id == clip_id)
    }

    /// Looks up a mutable audio clip by `(track_id, clip_id)`.
    pub fn audio_clip_mut(&mut self, track_id: u64, clip_id: u64) -> Option<&mut AudioClip> {
        self.track_mut(track_id)
            .filter(|t| !t.is_frozen())?
            .audio_clips
            .iter_mut()
            .find(|c| c.id == clip_id)
    }

    /// Appends an audio clip to `track_id` and returns its unique clip ID.
    pub fn add_audio_clip(
        &mut self,
        track_id: u64,
        name: impl Into<String>,
        file_path: impl Into<String>,
        start_tick: u64,
        length_ticks: u64,
    ) -> Option<u64> {
        if !self.track(track_id)?.accepts_clips() {
            return None;
        }
        let clip_id = self.allocate_id();
        let track = self.track_mut(track_id)?;
        track.audio_clips.push(AudioClip {
            id: clip_id,
            name: name.into(),
            file_path: file_path.into(),
            start_tick,
            length_ticks: length_ticks.max(1),
            recording_gaps: Vec::new(),
            recording_errors: 0,
            unwarped_take_window: None,
            source_window_secs: None,
            follow_tempo: false,
            offset_secs: 0.0,
            gain: default_audio_clip_gain(),
            fade_in_ticks: 0,
            fade_out_ticks: 0,
            fade_in_offset_ticks: 0,
            fade_out_offset_ticks: 0,
            fade_in_sliced: false,
            fade_out_sliced: false,
            fade_in_curve: FadeCurve::EqualPower,
            fade_out_curve: FadeCurve::EqualPower,
            looped: false,
            loop_length_ticks: None,
            takes: Vec::new(),
            active_take: 0,
            muted: false,
            color: None,
            warp_markers: Vec::new(),
            pitch_semitones: 0,
            detune_cents: 0.0,
            stretch_mode: StretchMode::Spectral,
        });
        Some(clip_id)
    }

    /// Moves an audio clip to a new start tick position. Returns `true` if changed.
    pub fn move_audio_clip(&mut self, track_id: u64, clip_id: u64, start_tick: u64) -> bool {
        let tempo = self.tempo_map();
        let Some(clip) = self.audio_clip_mut(track_id, clip_id) else {
            return false;
        };
        if clip.start_tick == start_tick {
            return false;
        }
        clip.retime(&tempo, &tempo, start_tick);
        true
    }

    /// Resizes an audio clip's timeline duration in ticks (clamped `>= 1`). Returns `true` if changed.
    pub fn resize_audio_clip(&mut self, track_id: u64, clip_id: u64, length_ticks: u64) -> bool {
        if self.track(track_id).is_some_and(|track| track.is_frozen()) {
            return false;
        }
        let Some(clip) = self.audio_clip(track_id, clip_id) else {
            return false;
        };
        let cap = if clip.looped {
            Some(self.audio_loop_length_cap(track_id, clip_id, clip.loop_cycle_ticks()))
        } else {
            None
        };
        let clamped = match cap {
            Some(cap) => length_ticks.max(1).min(cap),
            None => length_ticks.max(1),
        };
        if clip.length_ticks == clamped {
            return false;
        }
        // A right-edge edit is a trim/extension, not a new stretch of the
        // existing warped performance. Measure its new source endpoint on
        // the old curve before changing either length or visible pins.
        let warp_end = if !clip.looped && !clip.warp_markers.is_empty() {
            let tempo = self.tempo_map();
            let end = clip.source_secs_at_tick(clip.start_tick.saturating_add(clamped), &tempo);
            if !end.is_finite() || end <= clip.offset_secs {
                return false;
            }
            Some((end, tempo))
        } else {
            None
        };
        let Some(clip) = self.audio_clip_mut(track_id, clip_id) else {
            return false;
        };
        // Capture the other recordings' original playback map before the
        // last pin disappears or the warped endpoint replaces the window.
        // set_length_ticks then resizes it just like an unwarped clip.
        if let Some((_, tempo)) = &warp_end
            && clip.unwarped_take_window.is_none()
            && clip
                .takes
                .iter()
                .any(|take| take.file_path != clip.file_path)
        {
            clip.unwarped_take_window = Some((clip.follow_tempo, clip.source_duration_secs(tempo)));
        }
        clip.project_sliced_fades_for_resize(clamped);
        clip.set_length_ticks(clamped);
        if let Some((end, tempo)) = warp_end {
            clip.source_window_secs = Some(end - clip.offset_secs);
            clip.warp_markers
                .retain(|pin| pin.offset_ticks < clamped && pin.source_secs < end);
            clip.preserve_linear_warp_after_slice(true, &tempo);
        }
        true
    }

    /// Updates an audio clip's linear gain (`0.0..=2.0`). Returns `true` if changed.
    pub fn set_audio_clip_gain(&mut self, track_id: u64, clip_id: u64, gain: f32) -> bool {
        let clamped = sanitize_audio_clip_gain(gain);
        let Some(clip) = self.audio_clip_mut(track_id, clip_id) else {
            return false;
        };
        if (clip.gain - clamped).abs() <= 1e-6 {
            return false;
        }
        clip.gain = clamped;
        true
    }

    /// Length for a new clip starting at `start`: the rest of the loop when
    /// the clip starts where an enabled loop starts (so a fresh clip fills
    /// what the user hears while it cycles), otherwise `default`.
    #[must_use]
    pub fn new_clip_length(&self, start: u64, default: u64) -> u64 {
        let region = self.transport.loop_region;
        if region.enabled && start == region.start_tick && region.end_tick > start {
            region.end_tick - start
        } else {
            default
        }
    }

    /// Toggles pattern looping on a MIDI clip. Enabling for the first time
    /// captures the current length as the loop cycle. Returns `true` if changed.
    pub fn set_clip_looped(&mut self, track_id: u64, clip_id: u64, looped: bool) -> bool {
        if self.track(track_id).is_some_and(|track| track.is_frozen()) {
            return false;
        }
        let Some(clip) = self.clip(track_id, clip_id) else {
            return false;
        };
        if clip.looped == looped {
            return false;
        }
        let cap = if looped {
            self.midi_loop_length_cap(track_id, clip)
        } else {
            0
        };
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return false;
        };
        if clip.looped == looped {
            return false;
        }
        clip.looped = looped;
        if looped && clip.loop_length_ticks.is_none() {
            clip.loop_length_ticks = Some(clip.length_ticks.max(1));
        }
        if looped && clip.length_ticks > cap {
            clip.length_ticks = cap.max(1);
        }
        true
    }

    /// Toggles pattern looping on an audio clip (see [`Self::set_clip_looped`]).
    /// Turning it off leaves one pass at the speed it played: the source window
    /// covers a single cycle, so a longer clip would stretch that cycle over
    /// its whole length or play on into the rest of the file.
    pub fn set_audio_clip_looped(&mut self, track_id: u64, clip_id: u64, looped: bool) -> bool {
        let tempo = self.tempo_map();
        if self.track(track_id).is_some_and(|track| track.is_frozen()) {
            return false;
        }
        let Some(clip) = self.audio_clip(track_id, clip_id) else {
            return false;
        };
        if clip.looped == looped {
            return false;
        }
        if !looped {
            let end = clip
                .end_tick()
                .min(clip.start_tick.saturating_add(clip.loop_cycle_ticks()));
            let Some(pass) =
                Self::audio_unlooped_slice(clip, clip.start_tick, end, &tempo, clip_id)
            else {
                return false;
            };
            let Some(clip) = self.audio_clip_mut(track_id, clip_id) else {
                return false;
            };
            *clip = pass;
            return true;
        }
        let cap = self.audio_loop_length_cap(track_id, clip_id, clip.loop_cycle_ticks());
        let Some(clip) = self.audio_clip_mut(track_id, clip_id) else {
            return false;
        };
        clip.looped = true;
        if clip.loop_length_ticks.is_none() {
            clip.loop_length_ticks = Some(clip.length_ticks.max(1));
        }
        if clip.length_ticks > cap {
            clip.set_length_ticks(cap.max(1));
        }
        if clip.source_window_secs.is_none() {
            // Canonical invariant: a looped clip's `duration_secs` is the
            // source window of one cycle (now the full length).
            clip.source_window_secs = Some(clip.source_duration_secs(&tempo));
        }
        true
    }

    /// Activates MIDI take `index`, mirroring its notes/control events onto
    /// the clip. Returns `true` if the active take changed.
    pub fn set_midi_clip_take(&mut self, track_id: u64, clip_id: u64, index: usize) -> bool {
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return false;
        };
        if index >= clip.takes.len() || clip.active_take == index {
            return false;
        }
        // Preserve edits made to the outgoing take before mirroring the new
        // one onto the clip, or switching away and back would lose them.
        let outgoing = clip.active_take.min(clip.takes.len() - 1);
        clip.takes[outgoing].notes = clip.notes.clone();
        clip.takes[outgoing].control_events = clip.control_events.clone();
        clip.active_take = index;
        // Each take owns its hidden prefix. Swap it along with the visible
        // data while keeping the common timeline-to-source offset.
        if clip.offset_ticks > 0 {
            clip.trimmed_takes
                .resize_with(clip.takes.len(), MidiTake::default);
            let prefix = &mut clip.trimmed_takes[outgoing];
            prefix.notes = std::mem::take(&mut clip.trimmed_notes);
            prefix.control_events = std::mem::take(&mut clip.trimmed_control_events);
            let selected = std::mem::take(&mut clip.trimmed_takes[index]);
            clip.trimmed_notes = selected.notes;
            clip.trimmed_control_events = selected.control_events;
        }
        let take = clip.takes[index].clone();
        clip.notes = take.notes;
        clip.control_events = take.control_events;
        true
    }

    /// Activates audio take `index`, mirroring its file/offset onto the clip.
    /// Returns `true` if the active take changed.
    pub fn set_audio_clip_take(&mut self, track_id: u64, clip_id: u64, index: usize) -> bool {
        let tempo = self.tempo_map();
        let Some(clip) = self.audio_clip_mut(track_id, clip_id) else {
            return false;
        };
        activate_audio_take(clip, index, &tempo)
    }

    /// Swipe-comp: within `[start_tick, end_tick)` of MIDI clip `clip_id`,
    /// activate take `take` (splitting the clip at the range bounds).
    /// Returns `true` if the clip changed. One undo step at the UI layer.
    pub fn comp_midi_take_range(
        &mut self,
        track_id: u64,
        clip_id: u64,
        take: usize,
        start_tick: u64,
        end_tick: u64,
    ) -> bool {
        let Some(mut original) = self.clip(track_id, clip_id).cloned() else {
            return false;
        };
        if self.track(track_id).is_some_and(|t| t.is_frozen()) {
            return false;
        }
        if take >= original.takes.len() || original.takes.is_empty() {
            return false;
        }
        // Comping the already-active take over a sub-range needs no split.
        if take == original.active_take {
            return false;
        }
        // The clip's visible notes/controls are authoritative: sync them
        // into the active take snapshot before slicing, or the comp would
        // resurrect stale take contents over recent edits.
        let sync_index = original.active_take.min(original.takes.len() - 1);
        original.takes[sync_index].notes.clone_from(&original.notes);
        original.takes[sync_index]
            .control_events
            .clone_from(&original.control_events);
        // Looped patterns must be unrolled before range slicing so later
        // cycles comp with their repetitions intact.
        {
            let mut nid = self.next_id.max(1);
            if !original.materialize_loop(&mut || {
                let id = nid;
                nid = nid.saturating_add(1);
                id
            }) {
                return false;
            }
            self.next_id = nid;
        }
        let clip_start = original.start_tick;
        let clip_end = clip_start.saturating_add(original.length_ticks);
        let range_start = start_tick.clamp(clip_start, clip_end);
        let range_end = end_tick.clamp(range_start, clip_end);
        if range_end <= range_start {
            return false;
        }
        let local_start = range_start - clip_start;
        let local_end = range_end - clip_start;
        let sliced_takes = |from: u64, to: u64| -> Vec<MidiTake> {
            original
                .takes
                .iter()
                .map(|t| MidiTake {
                    name: t.name.clone(),
                    notes: Self::notes_in_range(&t.notes, from, to),
                    control_events: Self::controls_in_range(&t.control_events, from, to),
                })
                .collect()
        };
        let mut next_id = self.next_id.max(1);
        let mut allocate = || {
            let id = next_id;
            next_id = next_id.saturating_add(1);
            id
        };
        // Split into [before, rest) then [middle, after).
        let mut pieces: Vec<(Clip, u64, u64)> = Vec::new(); // (clip, local_from, local_to)
        let (head, tail) = if local_start > 0 {
            let Some((l, r)) = Self::split_midi_at(&mut allocate, &original, local_start) else {
                return false;
            };
            pieces.push((l, 0, local_start));
            (r, local_start)
        } else {
            (original.clone(), 0)
        };
        let middle_id = if local_end < original.length_ticks {
            let Some((mid, right)) = Self::split_midi_at(&mut allocate, &head, local_end - tail)
            else {
                return false;
            };
            let mid_id = mid.id;
            pieces.push((mid, local_start, local_end));
            pieces.push((right, local_end, original.length_ticks));
            mid_id
        } else {
            let id = head.id;
            pieces.push((head, local_start, local_end));
            id
        };
        let orig_active = sync_index;
        let Some(track) = self.track(track_id) else {
            return false;
        };
        let mut new_pieces: Vec<Clip> = Vec::with_capacity(pieces.len());
        for (piece_index, (mut clip, from, to)) in pieces.into_iter().enumerate() {
            clip.takes = sliced_takes(from, to);
            let outgoing = if from == local_end { take } else { orig_active };
            comp_expression::carry_at_splice(
                &original,
                track,
                outgoing,
                from,
                &mut clip.takes,
                &mut allocate,
            );
            clip.active_take = orig_active;
            clip.notes.clone_from(&clip.takes[orig_active].notes);
            clip.control_events
                .clone_from(&clip.takes[orig_active].control_events);
            if piece_index > 0 {
                clip.reassign_note_ids(&mut allocate);
            }
            new_pieces.push(clip);
        }
        let Some(track) = self.track_mut(track_id) else {
            return false;
        };
        let Some(pos) = track.clips.iter().position(|c| c.id == clip_id) else {
            return false;
        };
        track.clips.splice(pos..pos + 1, new_pieces.drain(..));
        self.next_id = next_id;
        // Activate the comped take on the middle piece (mirrors its notes in).
        if take != orig_active {
            self.set_midi_clip_take(track_id, middle_id, take);
        }
        true
    }

    /// Swipe-comp for audio clips: see [`Project::comp_midi_take_range`].
    pub fn comp_audio_take_range(
        &mut self,
        track_id: u64,
        clip_id: u64,
        take: usize,
        start_tick: u64,
        end_tick: u64,
    ) -> bool {
        let Some(mut original) = self.audio_clip(track_id, clip_id).cloned() else {
            return false;
        };
        if self.track(track_id).is_some_and(|t| t.is_frozen()) {
            return false;
        }
        if take >= original.takes.len() || original.takes.is_empty() {
            return false;
        }
        // Comping the already-active take over a sub-range needs no split.
        if take == original.active_take {
            return false;
        }
        // The clip's visible file/offset are authoritative: sync them into
        // the active take before slicing, matching the MIDI comp.
        let sync_index = original.active_take.min(original.takes.len() - 1);
        original.takes[sync_index]
            .file_path
            .clone_from(&original.file_path);
        original.takes[sync_index].offset_secs = original.offset_secs;
        original.takes[sync_index]
            .recording_gaps
            .clone_from(&original.recording_gaps);
        original.takes[sync_index].recording_errors = original.recording_errors;
        let clip_start = original.start_tick;
        let clip_end = clip_start.saturating_add(original.length_ticks);
        let range_start = start_tick.clamp(clip_start, clip_end);
        let range_end = end_tick.clamp(range_start, clip_end);
        if range_end <= range_start {
            return false;
        }
        let tempo = self.tempo_map();
        // Select on the unsliced timeline: a different recording has no warp
        // pins from this one. Slicing first would bake its mapping into the
        // replacement's offset, duration and follow-tempo flag. The common
        // slice implementation also accounts for the actual Repitch rate.
        let mut selected = original.clone();
        if !activate_audio_take(&mut selected, take, &tempo) {
            return false;
        }
        let mut next_id = self.next_id.max(1);
        let mut allocate = || {
            let id = next_id;
            next_id = next_id.saturating_add(1);
            id
        };
        let mut pieces = Vec::new();
        for (from, to, source) in [
            (clip_start, range_start, &original),
            (range_start, range_end, &selected),
            (range_end, clip_end, &original),
        ] {
            if from < to {
                let first_id = if pieces.is_empty() {
                    original.id
                } else {
                    allocate()
                };
                pieces.extend(Self::audio_slice_pieces(
                    &mut allocate,
                    source,
                    from,
                    to,
                    &tempo,
                    first_id,
                ));
            }
        }
        // Inactive passes must remain selectable on every resulting piece.
        // Passes from the pinned file share its mapping; a different file
        // keeps the unwarped cursor it would use if selected whole.
        if !original.warp_markers.is_empty()
            && original
                .takes
                .iter()
                .any(|t| t.file_path != original.file_path)
        {
            let mut unpinned = original.clone();
            unpinned.warp_markers.clear();
            for piece in &mut pieces {
                let delta = |source: &AudioClip| {
                    let at = piece.start_tick;
                    source.edit_source_origin(at, &tempo, source.source_secs_at_tick(at, &tempo))
                        - source.offset_secs
                };
                let (pinned_delta, unpinned_delta) = (delta(&original), delta(&unpinned));
                for (index, (out, pass)) in piece.takes.iter_mut().zip(&original.takes).enumerate()
                {
                    if index != piece.active_take {
                        let slip = if pass.file_path == original.file_path {
                            pinned_delta
                        } else {
                            unpinned_delta
                        };
                        out.offset_secs = (pass.offset_secs + slip).max(0.0);
                    }
                }
            }
        }
        let Some(track) = self.track_mut(track_id) else {
            return false;
        };
        let Some(pos) = track.audio_clips.iter().position(|c| c.id == clip_id) else {
            return false;
        };
        track.audio_clips.splice(pos..pos + 1, pieces);
        self.next_id = next_id;
        true
    }
}

/// Select on a whole clip before any split; warp pins are file-specific.
fn activate_audio_take(clip: &mut AudioClip, index: usize, tempo: &TempoMap) -> bool {
    if index >= clip.takes.len() || clip.active_take == index {
        return false;
    }
    // Preserve edits made to the outgoing take before mirroring the new
    // one onto the clip.
    let outgoing = clip.active_take.min(clip.takes.len() - 1);
    clip.takes[outgoing].file_path = clip.file_path.clone();
    clip.takes[outgoing].offset_secs = clip.offset_secs;
    clip.takes[outgoing]
        .recording_gaps
        .clone_from(&clip.recording_gaps);
    clip.takes[outgoing].recording_errors = clip.recording_errors;
    let old_file = clip.takes[outgoing].file_path.clone();
    let old_offset = clip.takes[outgoing].offset_secs;
    clip.active_take = index;
    clip.file_path.clone_from(&clip.takes[index].file_path);
    clip.offset_secs = clip.takes[index].offset_secs;
    clip.recording_gaps
        .clone_from(&clip.takes[index].recording_gaps);
    clip.recording_errors = clip.takes[index].recording_errors;
    if clip.file_path != old_file {
        // Warp pins describe the previous file; never apply them to a
        // different recording.
        clip.warp_markers.clear();
        if let Some((follow, seconds)) = clip.unwarped_take_window.take() {
            clip.follow_tempo = follow;
            clip.source_window_secs = (seconds > 0.0).then_some(seconds);
        }
    } else if clip.offset_secs != old_offset {
        let delta = clip.offset_secs - old_offset;
        let window_end = if clip.looped {
            clip.start_tick.saturating_add(clip.loop_cycle_ticks())
        } else {
            clip.end_tick()
        };
        let window_secs = clip.source_duration_secs(tempo);
        for marker in &mut clip.warp_markers {
            marker.source_secs += delta;
        }
        let start = clip.start_tick;
        clip.warp_markers.retain(|marker| {
            marker.offset_ticks > 0
                && start.saturating_add(marker.offset_ticks) < window_end
                && marker.source_secs >= clip.offset_secs
                && marker.source_secs < clip.offset_secs + window_secs
        });
    }
    true
}

#[cfg(test)]
mod linked_edge_tests {
    use super::*;

    fn pair() -> (Project, [(u64, u64); 2]) {
        let mut p = Project::default();
        p.transport.bpm = 120.0;
        let ids = ["Close", "Room"].map(|name| {
            let t = p.add_track(name).unwrap();
            p.track_mut(t).unwrap().edit_group = 1;
            let c = p
                .add_audio_clip(t, name, format!("{name}.wav"), 1920, 3840)
                .unwrap();
            let x = p.audio_clip_mut(t, c).unwrap();
            x.offset_secs = 1.0;
            x.source_window_secs = Some(2.0);
            (t, c)
        });
        (p, ids)
    }

    #[test]
    fn linked_split_refuses_unequal_loop_pieces_without_consuming_ids() {
        let (mut p, [(a, ac), (b, bc)]) = pair();
        let x = p.audio_clip_mut(a, ac).unwrap();
        x.looped = true;
        x.loop_length_ticks = Some(1920);
        x.source_window_secs = Some(1.0);
        let before = p.clone();
        // The old desktop recipe applied independent splits to a clone,
        // then published it without this final alignment check.
        let mut old_trial = before.clone();
        let left = old_trial.split_audio_clip(a, ac, 2880).unwrap();
        let right = old_trial.split_audio_clip(b, bc, 2880).unwrap();
        assert_eq!((left.len(), right.len()), (3, 2));
        assert!(old_trial.linked_audio_members(a, left[1]).is_none());
        assert!(
            p.edit_linked_audio(a, ac, LinkedAudioEdit::Split { at: 2880 })
                .is_err()
        );
        assert_eq!(p, before);
        let x = p.audio_clip_mut(b, bc).unwrap();
        x.looped = true;
        x.loop_length_ticks = Some(1920);
        x.source_window_secs = Some(1.0);
        let rows = p
            .edit_linked_audio(a, ac, LinkedAudioEdit::Split { at: 2880 })
            .unwrap();
        assert_eq!(rows[0].1.len(), 3);
        assert_eq!(rows[1].1.len(), 3);
        for i in 0..3 {
            let x = p.audio_clip(a, rows[0].1[i]).unwrap();
            let y = p.audio_clip(b, rows[1].1[i]).unwrap();
            assert_eq!(
                (x.start_tick, x.length_ticks),
                (y.start_tick, y.length_ticks)
            );
            assert_eq!(
                p.linked_audio_members(a, x.id).unwrap(),
                vec![(a, x.id), (b, y.id)]
            );
        }
    }

    #[test]
    fn linked_trim_checks_every_inactive_take_and_exact_requested_bounds() {
        let (mut p, [(a, ac), (b, bc)]) = pair();
        let x = p.audio_clip_mut(b, bc).unwrap();
        x.takes = vec![
            AudioTake {
                name: "Active".into(),
                file_path: "active.wav".into(),
                offset_secs: 1.0,
                recording_errors: 0,
                recording_gaps: vec![],
            },
            AudioTake {
                name: "Alternate".into(),
                file_path: "alt.wav".into(),
                offset_secs: 0.125,
                recording_errors: 0,
                recording_gaps: vec![],
            },
        ];
        let before = p.clone();
        assert!(
            p.edit_linked_audio(a, ac, LinkedAudioEdit::TrimStart { at: 960 })
                .is_err()
        );
        assert_eq!(p, before);
        p.audio_clip_mut(b, bc).unwrap().takes[1].offset_secs = 0.75;
        p.edit_linked_audio(a, ac, LinkedAudioEdit::TrimStart { at: 960 })
            .unwrap();
        assert_eq!(p.audio_clip(b, bc).unwrap().takes[1].offset_secs, 0.25);
        for (t, c) in [(a, ac), (b, bc)] {
            assert_eq!(
                (
                    p.audio_clip(t, c).unwrap().start_tick,
                    p.audio_clip(t, c).unwrap().length_ticks
                ),
                (960, 4800)
            );
        }
    }

    #[test]
    fn linked_edge_refuses_relinking_to_existing_recording() {
        let (mut p, [(a, ac), (b, _)]) = pair();
        p.add_audio_clip(b, "Spare", "spare.wav", 1920, 1920)
            .unwrap();
        let before = p.clone();
        assert!(
            p.edit_linked_audio(a, ac, LinkedAudioEdit::Resize { length: 1920 })
                .is_err()
        );
        assert_eq!(p, before);
    }
}
