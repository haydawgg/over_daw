use super::*;

impl PianoRollView {
    pub(super) fn capture_groove(&mut self, project: &Project, track: u64, id: u64) {
        let Some(clip) = project.clip(track, id) else {
            return;
        };
        let meter = project.signature_map();
        let step = u64::from(daw_core::PPQ) / 4;
        let mut bins = Vec::<Vec<i64>>::new();
        for note in &clip.notes {
            if !self.selected_notes.is_empty() && !self.selected_notes.contains(&note.id) {
                continue;
            }
            let t = clip.start_tick.saturating_add(note.start_tick);
            let nearest = meter.snap(t, GridDivision::Sixteenth);
            let slot = ((nearest - meter.bar_tick(meter.bar_index(nearest))) / step) as usize;
            if slot >= 256 {
                continue;
            }
            if bins.len() <= slot {
                bins.resize_with(slot + 1, Vec::new);
            }
            bins[slot].push(
                (t as i128 - nearest as i128).clamp(-i128::from(step / 2), i128::from(step / 2))
                    as i64,
            );
        }
        self.groove = bins
            .into_iter()
            .map(|mut v| {
                v.sort_unstable();
                v.get(v.len() / 2).copied().unwrap_or(0)
            })
            .collect();
        self.groove_strength = 1.;
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_note_action(
        &mut self,
        ctx: &egui::Context,
        project: &mut Project,
        track_id: u64,
        clip_id: u64,
        action: NoteAction,
        paste_at: u64,
        snap_step: u64,
        out: &mut PianoRollOutput,
    ) {
        match action {
            NoteAction::SelectAll => {
                self.selected_notes = project
                    .clip(track_id, clip_id)
                    .map(|clip| clip.notes.iter().map(|note| note.id).collect())
                    .unwrap_or_default();
            }
            NoteAction::Copy | NoteAction::Cut => {
                if let Some(item) =
                    ClipboardItem::from_notes(project, track_id, clip_id, &self.selected_notes)
                {
                    let count = clipboard::count_label(self.selected_notes.len(), "note");
                    clipboard::store(ctx, item);
                    if matches!(action, NoteAction::Cut) {
                        self.delete_selected(project, track_id, clip_id, out);
                        out.status = Some(format!("Cut {count}"));
                    } else {
                        out.status = Some(format!("Copied {count}"));
                    }
                } else {
                    out.status = Some("Select notes to copy".to_owned());
                }
            }
            NoteAction::Delete => self.delete_selected(project, track_id, clip_id, out),
            NoteAction::Quantize => {
                // With snap off, quantize to 1/16 so the command still does something useful.
                let effective_step = if snap_step > 1 {
                    snap_step
                } else {
                    GridDivision::Sixteenth.ticks(project.transport.time_signature)
                };
                // Swing only applies to straight 1/8 and 1/16 grids (with snap
                // off, quantize falls back to 1/16, so swing applies there too);
                // triplet, bar, and beat grids snap straight.
                let use_swing = snap_step <= 1
                    || matches!(self.snap, GridDivision::Eighth | GridDivision::Sixteenth);
                let step = effective_step;
                let Some(clip) = project.clip(track_id, clip_id) else {
                    return;
                };
                let length = editable_clip_ticks(clip);
                let looped = clip.looped;
                let origin = clip.start_tick;
                let meter = project.signature_map();
                let targets: Vec<(u64, u64, u8)> = clip
                    .notes
                    .iter()
                    .filter(|n| {
                        self.selected_notes.is_empty() || self.selected_notes.contains(&n.id)
                    })
                    .map(|n| (n.id, n.start_tick, n.pitch))
                    .collect();
                let mut moved = 0;
                for (id, start, pitch) in &targets {
                    let tick = origin.saturating_add(*start);
                    let raw_snapped = if self.groove_strength > 0.
                        && !self.groove.is_empty()
                        && (self.snap == GridDivision::Sixteenth || snap_step <= 1)
                    {
                        let grid = meter.snap(tick, GridDivision::Sixteenth);
                        let slot = (grid - meter.bar_tick(meter.bar_index(grid)))
                            / (u64::from(daw_core::PPQ) / 4);
                        let offset = self.groove.get(slot as usize).copied().unwrap_or(0);
                        grid.saturating_add_signed(
                            (offset as f32 * self.groove_strength).round() as i64
                        )
                    } else if use_swing {
                        let bar = meter.bar_index(tick);
                        let base = meter.bar_tick(bar);
                        base.saturating_add(snap_tick_with_swing(tick - base, step, self.swing))
                            .min(meter.bar_tick(bar + 1))
                    } else {
                        meter.snap(tick, self.snap)
                    }
                    .saturating_sub(origin);
                    // No grid point at the exclusive cycle end: moving there
                    // silences every repeat, and clamping to its final tick
                    // would shorten a sustained note to a one-tick click.
                    if looped && raw_snapped >= length {
                        continue;
                    }
                    let snapped = raw_snapped.min(length.saturating_sub(1));
                    if project.move_note(track_id, clip_id, *id, snapped, *pitch) {
                        moved += 1;
                    }
                }
                let scope = if self.selected_notes.is_empty() {
                    "clip"
                } else {
                    "selection"
                };
                out.status = Some(if moved == 0 {
                    format!("No notes in the {scope} moved")
                } else {
                    format!(
                        "Quantized {} in the {scope}",
                        clipboard::count_label(moved, "note")
                    )
                });
                if moved > 0 {
                    out.sequence_dirty = true;
                    out.discrete_edited = true;
                }
            }
            NoteAction::Legato | NoteAction::Humanize => {
                let scope = if self.selected_notes.is_empty() {
                    "clip"
                } else {
                    "selection"
                };
                let (changed, verb) = if matches!(action, NoteAction::Legato) {
                    let changed = project.legato_notes(track_id, clip_id, &self.selected_notes);
                    (changed, "Legato")
                } else {
                    self.humanize_seed = self.humanize_seed.wrapping_add(1);
                    // About ±10 ms at 120 BPM, and a gentle velocity spread.
                    let changed = project.humanize_notes(
                        track_id,
                        clip_id,
                        &self.selected_notes,
                        HUMANIZE_TIMING_TICKS,
                        HUMANIZE_VELOCITY,
                        self.humanize_seed,
                    );
                    (changed, "Humanized")
                };
                out.status = Some(if changed == 0 {
                    format!("Nothing to change in the {scope}")
                } else {
                    format!(
                        "{verb}: {} in the {scope}",
                        clipboard::count_label(changed, "note")
                    )
                });
                if changed > 0 {
                    out.sequence_dirty = true;
                    out.discrete_edited = true;
                }
            }
            NoteAction::Chop
            | NoteAction::StrumDown
            | NoteAction::StrumUp
            | NoteAction::DoubleSpeed
            | NoteAction::HalfSpeed
            | NoteAction::Reverse
            | NoteAction::Invert => {
                let chop_step = if snap_step > 1 {
                    snap_step
                } else {
                    GridDivision::Eighth.ticks(project.transport.time_signature)
                };
                let (changed, verb) = match action {
                    NoteAction::Chop => (
                        project.chop_notes(track_id, clip_id, &self.selected_notes, chop_step),
                        "Chopped",
                    ),
                    NoteAction::StrumDown => (
                        project.strum_notes(
                            track_id,
                            clip_id,
                            &self.selected_notes,
                            GridDivision::Sixteenth.ticks(project.transport.time_signature) as i64,
                        ),
                        "Strummed down",
                    ),
                    NoteAction::StrumUp => (
                        project.strum_notes(
                            track_id,
                            clip_id,
                            &self.selected_notes,
                            -(GridDivision::Sixteenth.ticks(project.transport.time_signature)
                                as i64),
                        ),
                        "Strummed up",
                    ),
                    NoteAction::DoubleSpeed | NoteAction::HalfSpeed => {
                        let (num, den, verb) = if matches!(action, NoteAction::DoubleSpeed) {
                            (1, 2, "Doubled speed of")
                        } else {
                            (2, 1, "Halved speed of")
                        };
                        match project.try_scale_notes_time(
                            track_id,
                            clip_id,
                            &self.selected_notes,
                            num,
                            den,
                        ) {
                            Ok(changed) => (changed, verb),
                            Err(reason) => {
                                out.status = Some(reason.to_owned());
                                return;
                            }
                        }
                    }
                    NoteAction::Reverse => (
                        project.reverse_notes(track_id, clip_id, &self.selected_notes),
                        "Reversed",
                    ),
                    _ => (
                        project.invert_notes(track_id, clip_id, &self.selected_notes),
                        "Inverted",
                    ),
                };
                out.status = Some(if changed == 0 {
                    "Nothing to transform".to_owned()
                } else {
                    format!("{verb} {}", clipboard::count_label(changed, "note"))
                });
                if changed > 0 {
                    out.sequence_dirty = true;
                    out.discrete_edited = true;
                }
            }
            NoteAction::Duplicate => {
                let Some(clip) = project.clip(track_id, clip_id) else {
                    return;
                };
                let picked = clip
                    .notes
                    .iter()
                    .filter(|note| self.selected_notes.contains(&note.id));
                let (start, end) = picked.fold((u64::MAX, 0), |(lo, hi), note| {
                    (lo.min(note.start_tick), hi.max(note.end_tick()))
                });
                if start == u64::MAX {
                    return;
                }
                let step = snap_step.max(1);
                let offset = (end - start).div_ceil(step) * step;
                if let Some(ClipboardItem::Notes(notes)) =
                    ClipboardItem::from_notes(project, track_id, clip_id, &self.selected_notes)
                {
                    self.place_notes(
                        project,
                        track_id,
                        clip_id,
                        start + offset,
                        &notes,
                        "Duplicated",
                        out,
                    );
                }
            }
            NoteAction::Paste(ClipboardItem::Notes(notes)) => {
                self.place_notes(project, track_id, clip_id, paste_at, &notes, "Pasted", out);
            }
            NoteAction::Paste(_) => {
                out.status =
                    Some("The clipboard holds a clip; paste it in the arrangement".to_owned());
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn place_notes(
        &mut self,
        project: &mut Project,
        track_id: u64,
        clip_id: u64,
        tick: u64,
        notes: &[MidiNote],
        verb: &str,
        out: &mut PianoRollOutput,
    ) {
        // Growing a looped clip only adds playback copies, not editable
        // source space. Refuse the whole phrase before allocating any IDs,
        // rather than reporting a successful edit with silent notes.
        if let Some(clip) = project.clip(track_id, clip_id)
            && clip.looped
        {
            let limit = editable_clip_ticks(clip);
            if notes.iter().any(|note| {
                tick.saturating_add(note.start_tick)
                    .saturating_add(note.duration_ticks.max(1))
                    > limit
            }) {
                out.status = Some(
                    "Notes won’t fit in one loop cycle. Shorten the phrase or turn off looping."
                        .to_owned(),
                );
                return;
            }
        }
        let pasted = clipboard::paste_notes(project, track_id, clip_id, tick, notes);
        if pasted.ids.is_empty() {
            return;
        }
        let mut message = format!(
            "{verb} {}",
            clipboard::count_label(pasted.ids.len(), "note")
        );
        if let Some(length) = pasted.extended_to {
            let meter = project.signature_map();
            let start = project
                .clip(track_id, clip_id)
                .map_or(0, |clip| clip.start_tick);
            let bars = (meter.bars_at(start.saturating_add(length)) - meter.bars_at(start)).ceil();
            message.push_str(&format!(
                " · clip extended to {}",
                clipboard::count_label(bars as usize, "bar")
            ));
        }
        self.selected_notes = pasted.ids;
        out.status = Some(message);
        out.sequence_dirty = true;
        out.discrete_edited = true;
    }

    fn delete_selected(
        &mut self,
        project: &mut Project,
        track_id: u64,
        clip_id: u64,
        out: &mut PianoRollOutput,
    ) {
        if project.delete_notes(track_id, clip_id, &self.selected_notes) > 0 {
            out.sequence_dirty = true;
            out.discrete_edited = true;
        }
        self.selected_notes.clear();
    }
}

const HUMANIZE_TIMING_TICKS: u64 = 20;
const HUMANIZE_VELOCITY: u8 = 8;

/// A note-editing command from the keyboard or the Notes menu.
pub(super) enum NoteAction {
    SelectAll,
    Copy,
    Cut,
    Delete,
    Duplicate,
    /// Snap note starts to the grid (selected notes, or the whole clip when none are selected).
    Quantize,
    /// Stretch each note to the next one so the line plays without gaps.
    Legato,
    /// Nudge timing and velocity slightly so the part sounds less mechanical.
    Humanize,
    /// Split long notes into grid-step slices (Ctrl+U).
    Chop,
    /// Strum chords down / up.
    StrumDown,
    StrumUp,
    /// Double / half speed about the earliest targeted note.
    DoubleSpeed,
    HalfSpeed,
    /// Mirror positions within their span.
    Reverse,
    /// Mirror pitches about the selection midpoint.
    Invert,
    Paste(ClipboardItem),
}

/// Clip-local paste position: the snapped playhead when it is inside the clip, else the clip start.
pub(super) fn paste_anchor(
    playhead: u64,
    clip_start: u64,
    clip_length: u64,
    meter: &daw_core::SignatureMap,
    division: GridDivision,
) -> u64 {
    playhead
        .checked_sub(clip_start)
        .filter(|&local| local < clip_length)
        .map_or(0, |_| {
            meter.floor(playhead, division).saturating_sub(clip_start)
        })
}

impl PianoRollView {
    pub(crate) fn command_enabled(&self, id: Id, ctx: &egui::Context, has_notes: bool) -> bool {
        match id {
            Id::TransposeSelectedDown
            | Id::TransposeSelectedUp
            | Id::Copy
            | Id::Cut
            | Id::Duplicate
            | Id::Delete => has_notes && !self.selected_notes.is_empty(),
            Id::Paste => matches!(
                clipboard::shared_item(ctx).as_deref(),
                Some(ClipboardItem::Notes(_))
            ),
            Id::EditTool | Id::DrawTool | Id::EraseTool => true,
            _ => has_notes,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_command(
        &mut self,
        id: Id,
        ctx: &egui::Context,
        project: &mut Project,
        track: u64,
        clip: u64,
        paste_at: u64,
        snap_step: u64,
        out: &mut PianoRollOutput,
    ) {
        let action = match id {
            Id::SelectAll => NoteAction::SelectAll,
            Id::Copy => NoteAction::Copy,
            Id::Cut => NoteAction::Cut,
            Id::Delete => NoteAction::Delete,
            Id::Duplicate => NoteAction::Duplicate,
            Id::Paste => match clipboard::in_app(ctx) {
                Some(item @ ClipboardItem::Notes(_)) => NoteAction::Paste(item),
                _ => return,
            },
            Id::Quantize => NoteAction::Quantize,
            Id::Chop => NoteAction::Chop,
            Id::Legato => NoteAction::Legato,
            Id::Humanize => NoteAction::Humanize,
            Id::StrumDown => NoteAction::StrumDown,
            Id::StrumUp => NoteAction::StrumUp,
            Id::DoubleSpeed => NoteAction::DoubleSpeed,
            Id::HalfSpeed => NoteAction::HalfSpeed,
            Id::ReverseNotes => NoteAction::Reverse,
            Id::Invert => NoteAction::Invert,
            Id::TransposeSelectedDown
            | Id::TransposeSelectedUp
            | Id::TransposeClipDown
            | Id::TransposeClipUp => {
                let semitones = if matches!(id, Id::TransposeSelectedDown | Id::TransposeClipDown) {
                    -1
                } else {
                    1
                };
                let changed = if matches!(id, Id::TransposeSelectedDown | Id::TransposeSelectedUp) {
                    project.transpose_notes(track, clip, &self.selected_notes, semitones)
                } else {
                    project.transpose_clip(track, clip, semitones)
                };
                out.sequence_dirty |= changed;
                out.discrete_edited |= changed;
                return;
            }
            Id::ClearClip => {
                if project.clear_clip(track, clip) {
                    out.sequence_dirty = true;
                    out.discrete_edited = true;
                    out.status = Some("Cleared clip".to_owned());
                }
                self.selected_notes.clear();
                return;
            }
            Id::EditTool => {
                self.tool = NoteTool::Edit;
                return;
            }
            Id::DrawTool => {
                self.tool = NoteTool::Draw;
                return;
            }
            Id::EraseTool => {
                self.tool = NoteTool::Erase;
                return;
            }
            _ => return,
        };
        self.apply_note_action(ctx, project, track, clip, action, paste_at, snap_step, out);
    }
}
