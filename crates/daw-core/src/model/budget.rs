//! Loop and compiled-event budgets that keep edits and loads bounded.

use super::*;

impl Project {
    /// Estimates expanded loop note/control/audio-schedule sizes without
    /// allocating them. Rejects projects whose tiling would hang or exhaust
    /// memory when the sequence or audio schedule is prepared.
    pub fn validate_loop_budgets(&self) -> Result<(), String> {
        self.validate_with_midi_events(0, 0)
    }

    /// An imported clip is unlooped. Count its events against the project
    /// before adopting any tracks, meter or tempo changes.
    pub(super) fn validate_with_midi_events(
        &self,
        mut note_events: u128,
        mut control_events: u128,
    ) -> Result<(), String> {
        if note_events > MAX_COMPILED_NOTE_EVENTS as u128
            || control_events > MAX_COMPILED_CONTROL_EVENTS as u128
        {
            return Err("import exceeds the MIDI event budget".to_owned());
        }
        let mut audio_entries: u128 = 0;
        let max_iterations = u128::from(MAX_LOOP_ITERATIONS_PER_CLIP);

        for track in &self.tracks {
            if !track.is_frozen() {
                for clip in &track.clips {
                    if clip.length_ticks == 0 || clip.muted {
                        continue;
                    }
                    let cycle = if clip.looped {
                        clip.loop_cycle_ticks()
                    } else {
                        clip.length_ticks.max(1)
                    };
                    let iterations: u128 = if clip.looped {
                        u128::from(clip.length_ticks.div_ceil(cycle).max(1))
                    } else {
                        1
                    };
                    if iterations > max_iterations {
                        return Err(format!(
                            "looped MIDI clip on track {} expands to {iterations} repetitions (max {MAX_LOOP_ITERATIONS_PER_CLIP})",
                            track.id
                        ));
                    }
                    let (notes_in_cycle, controls_in_cycle) = clip.cycle_event_counts(cycle);
                    let (notes_in_cycle, controls_in_cycle) =
                        (u128::from(notes_in_cycle), u128::from(controls_in_cycle));
                    note_events = note_events.saturating_add(
                        notes_in_cycle.saturating_mul(iterations).saturating_mul(2),
                    );
                    if note_events > MAX_COMPILED_NOTE_EVENTS as u128 {
                        return Err(format!(
                            "project expands to more than {MAX_COMPILED_NOTE_EVENTS} compiled note events"
                        ));
                    }
                    control_events =
                        control_events.saturating_add(controls_in_cycle.saturating_mul(iterations));
                    if control_events > MAX_COMPILED_CONTROL_EVENTS as u128 {
                        return Err(format!(
                            "project expands to more than {MAX_COMPILED_CONTROL_EVENTS} compiled control events"
                        ));
                    }
                }
            }

            for clip in track.playback_audio_clips() {
                if clip.length_ticks == 0 || clip.muted {
                    continue;
                }
                let cycle = clip.loop_cycle_ticks();
                let iterations: u128 = if clip.looped {
                    u128::from(clip.length_ticks.div_ceil(cycle).max(1))
                } else {
                    1
                };
                if iterations > max_iterations {
                    return Err(format!(
                        "looped audio clip on track {} expands to {iterations} repetitions (max {MAX_LOOP_ITERATIONS_PER_CLIP})",
                        track.id
                    ));
                }
                audio_entries = audio_entries.saturating_add(iterations);
                if audio_entries > MAX_SCHEDULED_AUDIO_CLIPS as u128 {
                    return Err(format!(
                        "project expands to more than {MAX_SCHEDULED_AUDIO_CLIPS} scheduled audio clips"
                    ));
                }
            }
        }
        Ok(())
    }

    /// Compiled note events (on + off) one note of `clip` costs: two per
    /// loop repetition, the same accounting as
    /// [`Self::validate_loop_budgets`]. `0` for clips that compile to nothing
    /// (muted or empty).
    pub(super) fn note_event_multiplier(clip: &Clip) -> u128 {
        if clip.length_ticks == 0 || clip.muted {
            return 0;
        }
        let iterations = if clip.looped {
            u128::from(clip.length_ticks.div_ceil(clip.loop_cycle_ticks()).max(1))
        } else {
            1
        };
        iterations * 2
    }

    /// Compiled note events of one track (frozen tracks compile nothing).
    pub(super) fn track_note_events(track: &Track) -> u128 {
        if track.is_frozen() {
            return 0;
        }
        track
            .clips
            .iter()
            .map(|clip| {
                let cycle = if clip.looped {
                    clip.loop_cycle_ticks()
                } else {
                    clip.length_ticks.max(1)
                };
                let (notes, _) = clip.cycle_event_counts(cycle);
                u128::from(notes).saturating_mul(Self::note_event_multiplier(clip))
            })
            .fold(0, u128::saturating_add)
    }

    /// Compiled note events the whole project produces today.
    #[must_use]
    pub fn compiled_note_events(&self) -> u128 {
        self.tracks
            .iter()
            .map(|t| Self::track_note_events(t))
            .fold(0, u128::saturating_add)
    }

    /// Whether adding `extra` compiled note events keeps the project within
    /// [`MAX_COMPILED_NOTE_EVENTS`]. Growth operations check this *before*
    /// allocating anything, so an oversized request never builds (or
    /// half-applies) its result. A project already over budget cannot grow
    /// further but stays editable otherwise.
    #[must_use]
    pub fn note_events_fit(&self, extra: u128) -> bool {
        extra == 0
            || self.compiled_note_events().saturating_add(extra) <= MAX_COMPILED_NOTE_EVENTS as u128
    }

    /// Budget check for an edit that turned `before` into `self`: `Err`
    /// when this edit pushed a project that was saveable past the
    /// playback/save budgets ([`Self::validate_loop_budgets`]). An edit
    /// on a project that was already over budget is not blamed (so the
    /// user can still delete material to get back under it). Editors
    /// reject such an edit as a whole instead of committing a project
    /// that can no longer be saved.
    pub fn edit_budget_error(&self, before: &Self) -> Result<(), String> {
        match self.validate_loop_budgets() {
            Ok(()) => Ok(()),
            Err(err) if before.validate_loop_budgets().is_ok() => Err(err),
            Err(_) => Ok(()),
        }
    }

    /// Longest looped length for one MIDI clip that keeps the project-wide
    /// compiled note/control totals (see [`Self::validate_loop_budgets`])
    /// within budget, given the clip's per-cycle note/control counts.
    /// Minimizes the per-clip iteration cap and the remaining project
    /// budget over every other clip; at least one iteration is always
    /// allowed (a looped clip of length >= 1 expands to one cycle).
    pub(super) fn midi_loop_length_cap(&self, track_id: u64, clip: &Clip) -> u64 {
        let clip_id = clip.id;
        let cycle = clip.loop_cycle_ticks();
        let (notes_in_cycle, controls_in_cycle) = clip.cycle_event_counts(cycle);
        let mut other_notes: u128 = 0;
        let mut other_controls: u128 = 0;
        for track in &self.tracks {
            if track.is_frozen() {
                continue;
            }
            for clip in &track.clips {
                if (track.id == track_id && clip.id == clip_id)
                    || clip.length_ticks == 0
                    || clip.muted
                {
                    continue;
                }
                let other_cycle = if clip.looped {
                    clip.loop_cycle_ticks()
                } else {
                    clip.length_ticks.max(1)
                };
                let iterations: u128 = if clip.looped {
                    u128::from(clip.length_ticks.div_ceil(other_cycle).max(1))
                } else {
                    1
                };
                let (notes, controls) = clip.cycle_event_counts(other_cycle);
                other_notes = other_notes.saturating_add(u128::from(notes) * iterations * 2);
                other_controls = other_controls.saturating_add(u128::from(controls) * iterations);
            }
        }
        let mut max_iterations = u128::from(MAX_LOOP_ITERATIONS_PER_CLIP);
        let per_cycle_notes = u128::from(notes_in_cycle) * 2;
        if let Some(allowed) = (MAX_COMPILED_NOTE_EVENTS as u128)
            .saturating_sub(other_notes)
            .checked_div(per_cycle_notes)
        {
            max_iterations = max_iterations.min(allowed);
        }
        let per_cycle_controls = u128::from(controls_in_cycle);
        if let Some(allowed) = (MAX_COMPILED_CONTROL_EVENTS as u128)
            .saturating_sub(other_controls)
            .checked_div(per_cycle_controls)
        {
            max_iterations = max_iterations.min(allowed);
        }
        cycle
            .max(1)
            .saturating_mul(max_iterations.max(1).min(u128::from(u64::MAX)) as u64)
    }

    /// Longest looped length for one audio clip that keeps the project-wide
    /// scheduled-audio total (see [`Self::validate_loop_budgets`]) within
    /// budget. Minimizes the per-clip iteration cap and the remaining
    /// project budget over every other clip; at least one iteration is
    /// always allowed.
    pub(super) fn audio_loop_length_cap(&self, track_id: u64, clip_id: u64, cycle: u64) -> u64 {
        let mut other_entries: u128 = 0;
        for track in &self.tracks {
            for clip in track.playback_audio_clips() {
                if (track.id == track_id && clip.id == clip_id)
                    || clip.length_ticks == 0
                    || clip.muted
                {
                    continue;
                }
                let iterations: u128 = if clip.looped {
                    u128::from(clip.length_ticks.div_ceil(clip.loop_cycle_ticks()).max(1))
                } else {
                    1
                };
                other_entries = other_entries.saturating_add(iterations);
            }
        }
        let remaining = (MAX_SCHEDULED_AUDIO_CLIPS as u128).saturating_sub(other_entries);
        let max_iterations = u128::from(MAX_LOOP_ITERATIONS_PER_CLIP)
            .min(remaining)
            .max(1);
        cycle
            .max(1)
            .saturating_mul(max_iterations.min(u128::from(u64::MAX)) as u64)
    }
}
