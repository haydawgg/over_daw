use super::*;

impl TimelineView {
    /// Selects `clips` (the first becomes primary), marks them edited, and scrolls to them.
    fn select_edited(
        &mut self,
        ui: &egui::Ui,
        project: &Project,
        clips: Vec<ClipRef>,
        selected_track: &mut Option<u64>,
        selected_clip: &mut Option<SelectedClip>,
        out: &mut TimelineOutput,
    ) {
        let Some(&(track, clip)) = clips.first() else {
            return;
        };
        mark_group_edit(out, &clips);
        *selected_track = Some(track);
        *selected_clip = Some(clip);
        self.selection = clips;
        self.reveal_clip(ui, project, track, clip);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_clip_action(
        &mut self,
        ui: &egui::Ui,
        project: &mut Project,
        action: ClipAction,
        selected_track: &mut Option<u64>,
        selected_clip: &mut Option<SelectedClip>,
        playhead: u64,
        out: &mut TimelineOutput,
    ) {
        if self
            .apply_range_action(ui, project, &action, selected_clip, out)
            .is_some()
        {
            return;
        }
        let meter = project.signature_map();
        let mut group = self.selection.clone();
        // Edits that change clips reach every linked take in an Edit group,
        // like a drag. Refuse the whole action when any member cannot be matched.
        if matches!(
            action,
            ClipAction::Cut
                | ClipAction::Delete
                | ClipAction::Duplicate
                | ClipAction::DuplicateLinked
                | ClipAction::Repeat(_)
        ) && !link_selection(project, &mut group)
        {
            out.status = Some(LINK_WARNING.into());
            return;
        }
        match action {
            ClipAction::AudioCommand(id, track, clip) => {
                out.audio_command = Some((id, track, clip));
            }
            ClipAction::Edit => out.open_clip_editor = true,
            ClipAction::Rename => {
                let target = match self.selection.as_slice() {
                    [only] => Some(*only),
                    _ => selected_track.zip(*selected_clip),
                };
                if let Some((track, clip)) = target {
                    self.start_clip_rename(project, track, clip);
                }
            }
            ClipAction::Copy | ClipAction::Cut => {
                let cut = matches!(action, ClipAction::Cut);
                // Paste uses the selected row as the *top* of a group.
                // A linked cut may have started on a lower microphone.
                // Put the top row first so repeated pastes keep that anchor.
                if cut && group.len() > 1 {
                    group.sort_by_cached_key(|(track, _)| {
                        project.tracks.iter().position(|row| row.id == *track)
                    });
                }
                let item = if cut && self.auto_follow {
                    ClipboardItem::for_cut(project, &group)
                } else {
                    ClipboardItem::from_clips(project, &group)
                };
                let Some(item) = item else {
                    out.status = Some("Select clips to copy".to_owned());
                    return;
                };
                let label = clipboard::clips_label(project, &group);
                clipboard::store(ui.ctx(), item);
                if cut {
                    out.sequence_dirty |= self.auto_follow;
                    mark_group_edit(out, &group);
                    clipboard::delete_clips(project, &group, self.auto_follow);
                    self.selection.clear();
                    *selected_track = group.first().map(|&(track, _)| track);
                    *selected_clip = None;
                    out.status.get_or_insert(format!("Cut {label}"));
                } else {
                    out.status = Some(format!("Copied {label}"));
                }
            }
            ClipAction::Delete => {
                let label = clipboard::clips_label(project, &group);
                mark_group_edit(out, &group);
                out.sequence_dirty |= self.auto_follow;
                clipboard::delete_clips(project, &group, self.auto_follow);
                self.selection.clear();
                *selected_clip = None;
                out.status.get_or_insert(format!("Deleted {label}"));
            }
            ClipAction::Paste { track, tick, item } => {
                // The context menus carry their ordinary destination,
                // but a highlighted range overrides them as well.
                let Some((track, tick)) = self.paste_destination(project, Some((track, tick)))
                else {
                    out.status = Some("Select the range again".into());
                    return;
                };
                if project.track(track).is_some_and(daw_core::Track::is_frozen) {
                    out.status = Some("Unfreeze the track before pasting clips".to_owned());
                    return;
                }
                if self.active_range().is_some()
                    && project.track(track).is_none_or(|t| !t.accepts_clips())
                {
                    out.status = Some("The top track of the range cannot accept clips".into());
                    return;
                }
                let ClipboardItem::Clips(clips) = item else {
                    out.status =
                        Some("The clipboard holds notes: paste them in the piano roll".to_owned());
                    return;
                };
                let pasted = match clipboard::paste_clips(project, track, tick, &clips) {
                    Ok(pasted) => pasted,
                    Err(reason) => {
                        out.status = Some(reason.into());
                        return;
                    }
                };
                out.sequence_dirty |= clips.iter().any(|clip| clip.has_automation());
                // The phrase was edited after the copy: paste what was copied.
                let stale = clips.iter().filter(|clip| clip.was_linked()).count()
                    > clipboard::linked_count(project, &pasted);
                out.status = Some(format!(
                    "Pasted {} at {}{}",
                    clipboard::clips_label(project, &pasted),
                    meter.position(tick),
                    if stale {
                        " · independent, because the phrase changed after you copied it"
                    } else if clipboard::linked_count(project, &pasted) > 0 {
                        " · linked"
                    } else {
                        ""
                    }
                ));
                self.select_edited(ui, project, pasted, selected_track, selected_clip, out);
            }
            ClipAction::Repeat(extent) => {
                let result = repeat::Plan::new(project, &group, extent).and_then(|plan| {
                    let copies = plan.commit(project, &group, self.auto_follow)?;
                    Ok((plan, copies))
                });
                match result {
                    Ok((plan, mut copies)) => {
                        // Select just the last repetition. Duplicate continues the phrase
                        // instead of doubling the entire filled range.
                        if let Some(index) = selected_track
                            .zip(*selected_clip)
                            .and_then(|primary| group.iter().position(|&c| c == primary))
                        {
                            copies.swap(0, index);
                        }
                        out.sequence_dirty |= self.auto_follow;
                        out.status = Some(format!(
                            "{}{}",
                            plan.label(&meter),
                            if clipboard::linked_count(project, &copies) > 0 {
                                " · linked"
                            } else {
                                ""
                            }
                        ));
                        self.select_edited(ui, project, copies, selected_track, selected_clip, out);
                        if let (Some(view), Some(primary)) =
                            (self.viewport_ticks, self.pending_scroll_tick)
                        {
                            self.pending_scroll_tick = Some(plan.reveal_tick(view, primary));
                        }
                    }
                    Err(reason) => out.status = Some(reason.into()),
                }
            }
            ClipAction::LoopSelection => {
                if let Some((start, end)) = clipboard::group_span(project, &group) {
                    let region = &mut project.transport.loop_region;
                    region.start_tick = start;
                    region.end_tick = end.max(start + 1);
                    region.enabled = true;
                    out.loop_changed = true;
                    out.discrete_edited = true;
                    out.status = Some(format!(
                        "Looping {} to {}",
                        meter.position(start),
                        meter.position(end)
                    ));
                }
            }
            ClipAction::Duplicate | ClipAction::DuplicateLinked => {
                let copies = match clipboard::duplicate_clips(project, &group, self.auto_follow) {
                    Ok(copies) => copies,
                    Err(reason) => {
                        out.status = Some(reason.into());
                        return;
                    }
                };
                if matches!(action, ClipAction::DuplicateLinked) {
                    for (&(_, source), &(_, copy)) in group.iter().zip(&copies) {
                        if let (SelectedClip::Midi(source), SelectedClip::Midi(copy)) =
                            (source, copy)
                            && let Err(reason) = project.link_phrases(&[source, copy])
                        {
                            out.status = Some(reason.into());
                        }
                    }
                }
                out.sequence_dirty |= self.auto_follow && !copies.is_empty();
                out.status.get_or_insert(format!(
                    "Duplicated {}",
                    clipboard::copies_label(project, &copies)
                ));
                self.select_edited(ui, project, copies, selected_track, selected_clip, out);
            }
            ClipAction::LinkClips => match clipboard::linkable_sets(project, &group) {
                Ok(sets) => {
                    let mut copies = 0;
                    for set in &sets {
                        copies += project.link_phrases(set).unwrap_or(0);
                    }
                    out.discrete_edited = true;
                    out.status = Some(match sets.len() {
                        1 => format!("Linked {copies} clips · edit one and the others follow"),
                        n => format!(
                            "Linked {copies} clips as {n} phrases · edit one and its copies follow"
                        ),
                    });
                }
                Err(reason) => out.status = Some(reason.into()),
            },
            ClipAction::MakeIndependent => {
                // The edit log says which clips left and what stays linked.
                for &(_, clip) in &group {
                    if let SelectedClip::Midi(id) = clip {
                        out.discrete_edited |= project.make_independent(id);
                    }
                }
            }
            ClipAction::Split | ClipAction::SplitAt(_) => {
                let at = match action {
                    ClipAction::SplitAt(tick) => tick,
                    _ => playhead,
                };
                if let (Some(track), Some(clip)) = (*selected_track, *selected_clip)
                    && let Some((right, pieces)) = linked_split(project, track, clip, at, out)
                {
                    mark_clip_edit(out, clip);
                    *selected_clip = Some(right);
                    // Select every right-hand piece, so the next edit (often
                    // Delete) keeps the linked takes together.
                    self.selection = pieces;
                } else if matches!(action, ClipAction::SplitAt(_)) {
                    out.status.get_or_insert_with(|| {
                        "Alt-click inside the clip, away from its edges, to split it".to_owned()
                    });
                } else {
                    out.status.get_or_insert_with(|| {
                        "Move the playhead inside the clip to split it".to_owned()
                    });
                }
            }
            ClipAction::Join => {
                let selection = joinable_midi_clips(&self.selection);
                if let Some((track, ids)) = &selection {
                    if ids.iter().any(|id| {
                        project
                            .clip(*track, *id)
                            .is_some_and(|clip| !clip.takes.is_empty())
                    }) {
                        out.status = Some("Joining would discard recorded takes. Choose MIDI clips without takes.".into());
                        return;
                    }
                    let mut states = ids
                        .iter()
                        .filter_map(|id| project.clip(*track, *id).map(|c| c.muted));
                    if let Some(first) = states.next()
                        && states.any(|muted| muted != first)
                    {
                        out.status =
                            Some("Match the MIDI clips’ mute states before joining them".into());
                        return;
                    }
                }
                if let Some((track, ids)) = selection
                    && let Some(joined) = project.join_clips(track, &ids)
                {
                    let clip = SelectedClip::Midi(joined);
                    mark_clip_edit(out, clip);
                    *selected_track = Some(track);
                    *selected_clip = Some(clip);
                    self.selection = vec![(track, clip)];
                    out.status = Some(format!("Joined {} clips", ids.len()));
                } else {
                    out.status = Some(
                        "Select two or more MIDI clips on the same track to join them".to_owned(),
                    );
                }
            }
            ClipAction::Locate(path) => out.relink_path = Some(path),
            ClipAction::FollowTempo(enabled) => {
                let tempo = project.tempo_map();
                let targets = audio_targets(&group, *selected_track, *selected_clip);
                for &(track, id) in &targets {
                    if let Some(clip) = project.audio_clip_mut(track, id) {
                        clip.set_follow_tempo(enabled, &tempo);
                    }
                }
                out.audio_clips_dirty = true;
                out.discrete_edited = true;
                let noun = clipboard::count_label(targets.len(), "audio clip");
                out.status = Some(if enabled {
                    format!("{noun} now follow the project tempo")
                } else {
                    format!("{noun} now keep their original speed")
                });
            }
            ClipAction::ToggleMute => {
                let targets: Vec<ClipRef> = if group.is_empty() {
                    selected_track
                        .zip(*selected_clip)
                        .map(|pair| vec![pair])
                        .unwrap_or_default()
                } else {
                    group.clone()
                };
                let mut changed = false;
                for (track_id, clip_ref) in &targets {
                    match clip_ref {
                        SelectedClip::Midi(id) => {
                            if let Some(clip) = project.clip_mut(*track_id, *id) {
                                clip.muted = !clip.muted;
                                changed = true;
                            }
                        }
                        SelectedClip::Audio(id) => {
                            if let Some(clip) = project.audio_clip_mut(*track_id, *id) {
                                clip.muted = !clip.muted;
                                changed = true;
                            }
                        }
                    }
                }
                if changed {
                    if targets
                        .iter()
                        .any(|(_, c)| matches!(c, SelectedClip::Audio(_)))
                    {
                        out.audio_clips_dirty = true;
                    }
                    if targets
                        .iter()
                        .any(|(_, c)| matches!(c, SelectedClip::Midi(_)))
                    {
                        out.sequence_dirty = true;
                    }
                    out.discrete_edited = true;
                    out.status = Some("Toggled clip mute".to_owned());
                }
            }
            ClipAction::SetClipColor(color) => {
                let targets: Vec<ClipRef> = if group.is_empty() {
                    selected_track
                        .zip(*selected_clip)
                        .map(|pair| vec![pair])
                        .unwrap_or_default()
                } else {
                    group.clone()
                };
                for (track_id, clip_ref) in &targets {
                    match clip_ref {
                        SelectedClip::Midi(id) => {
                            if let Some(clip) = project.clip_mut(*track_id, *id) {
                                clip.color = color;
                            }
                        }
                        SelectedClip::Audio(id) => {
                            if let Some(clip) = project.audio_clip_mut(*track_id, *id) {
                                clip.color = color;
                            }
                        }
                    }
                }
                out.discrete_edited = true;
            }
            ClipAction::LoopClip(enabled) => {
                let changed = match *selected_clip {
                    Some(SelectedClip::Midi(id)) => (*selected_track)
                        .is_some_and(|track| project.set_clip_looped(track, id, enabled)),
                    Some(SelectedClip::Audio(id)) => (*selected_track)
                        .is_some_and(|track| project.set_audio_clip_looped(track, id, enabled)),
                    None => false,
                };
                if changed && let Some(clip) = *selected_clip {
                    mark_clip_edit(out, clip);
                }
            }
            ClipAction::Version(track, action) => {
                self.apply_version_action(project, track, action, selected_clip, out);
            }
            ClipAction::ExpandTakes => {
                let Some(track) = *selected_track else {
                    return;
                };
                match *selected_clip {
                    Some(SelectedClip::Midi(id)) => {
                        let Some(source) = project.clip(track, id).cloned() else {
                            return;
                        };
                        for (position, index) in (0..source.takes.len())
                            .filter(|&i| i != source.active_take)
                            .enumerate()
                        {
                            let mut copy = source.clone();
                            copy.id = project.allocate_id();
                            copy.start_tick =
                                source.start_tick + (position as u64 + 1) * source.length_ticks;
                            copy.name = format!("{} (Take {})", source.name, index + 1);
                            copy.reassign_note_ids(|| project.allocate_id());
                            let new_id = copy.id;
                            project.track_mut(track).unwrap().clips.push(copy);
                            project.set_midi_clip_take(track, new_id, index);
                            // The copy materialises one take; it must not keep
                            // the source's take lane (stale mirror + dup ids).
                            if let Some(clip) = project.clip_mut(track, new_id) {
                                clip.trimmed_takes.clear();
                                clip.takes.clear();
                                clip.active_take = 0;
                            }
                        }
                    }
                    Some(SelectedClip::Audio(id)) => {
                        let Some(source) = project.audio_clip(track, id).cloned() else {
                            return;
                        };
                        for (position, index) in (0..source.takes.len())
                            .filter(|&i| i != source.active_take)
                            .enumerate()
                        {
                            let mut copy = source.clone();
                            copy.id = project.allocate_id();
                            copy.start_tick =
                                source.start_tick + (position as u64 + 1) * source.length_ticks;
                            copy.name = format!("{} (Take {})", source.name, index + 1);
                            let new_id = copy.id;
                            project.track_mut(track).unwrap().audio_clips.push(copy);
                            project.set_audio_clip_take(track, new_id, index);
                            if let Some(clip) = project.audio_clip_mut(track, new_id) {
                                clip.takes.clear();
                                clip.active_take = 0;
                            }
                        }
                    }
                    None => return,
                }
                if let Some(clip) = *selected_clip {
                    mark_clip_edit(out, clip);
                }
                out.status = Some("Expanded takes into clips".to_owned());
            }
            ClipAction::FlattenTake => {
                let Some(track) = *selected_track else {
                    return;
                };
                let changed = match *selected_clip {
                    Some(SelectedClip::Midi(id)) => {
                        project.clip_mut(track, id).is_some_and(|clip| {
                            let changed = !clip.takes.is_empty();
                            clip.trimmed_takes.clear();
                            clip.takes.clear();
                            clip.active_take = 0;
                            changed
                        })
                    }
                    Some(SelectedClip::Audio(id)) => {
                        project.audio_clip_mut(track, id).is_some_and(|clip| {
                            let changed = !clip.takes.is_empty();
                            clip.takes.clear();
                            clip.active_take = 0;
                            changed
                        })
                    }
                    None => false,
                };
                if changed && let Some(clip) = *selected_clip {
                    mark_clip_edit(out, clip);
                }
            }
            ClipAction::InsertSilence | ClipAction::DeleteTime | ClipAction::DuplicateTime => {
                // The Range tool's span, else the loop.
                let mut region = project.transport.loop_region;
                if let Some(range) = self.active_range() {
                    region.start_tick = range.start;
                    region.end_tick = range.end;
                    region.enabled = true;
                }
                let from_range = self.active_range().is_some();
                if region.enabled && region.is_valid() {
                    let applied = match action {
                        ClipAction::InsertSilence => {
                            project.insert_time(region.start_tick, region.length_ticks())
                        }
                        ClipAction::DeleteTime => {
                            project.delete_time(region.start_tick, region.end_tick)
                        }
                        _ => project.duplicate_time(region.start_tick, region.end_tick),
                    };
                    if applied {
                        out.sequence_dirty = true;
                        out.audio_clips_dirty = true;
                        out.full_engine_sync = true;
                        out.discrete_edited = true;
                        let what = if from_range { "range" } else { "loop" };
                        out.status = Some(match action {
                            ClipAction::InsertSilence => {
                                format!("Inserted {what} length of silence")
                            }
                            ClipAction::DeleteTime => format!("Deleted {what} time (ripple)"),
                            _ => format!("Duplicated {what} time (ripple all tracks)"),
                        });
                        if from_range {
                            self.clear_range_selection();
                        }
                    } else {
                        out.status = Some(
                            "Section edit refused: a looped clip expands too far to edit safely"
                                .to_owned(),
                        );
                    }
                }
            }
            ClipAction::Process(process) => {
                out.clip_process = Some((
                    process,
                    audio_targets(&group, *selected_track, *selected_clip),
                ));
            }
            ClipAction::NewClip { track, tick } => {
                let number = project.track(track).map_or(0, |t| t.clips.len()) + 1;
                let len =
                    project.new_clip_length(tick, meter.shift_bars(tick, 2).saturating_sub(tick));
                if let Some(id) = project.add_clip(track, format!("Clip {number}"), tick, len) {
                    let clip = SelectedClip::Midi(id);
                    self.select_edited(
                        ui,
                        project,
                        vec![(track, clip)],
                        selected_track,
                        selected_clip,
                        out,
                    );
                }
            }
            ClipAction::SelectAll => {
                self.selection = project
                    .tracks
                    .iter()
                    .filter(|track| !track.is_frozen())
                    .flat_map(|t| {
                        t.clips
                            .iter()
                            .map(move |c| (t.id, SelectedClip::Midi(c.id)))
                            .chain(
                                t.audio_clips
                                    .iter()
                                    .map(move |c| (t.id, SelectedClip::Audio(c.id))),
                            )
                    })
                    .collect();
                if let Some(&(track, clip)) = self
                    .selection
                    .iter()
                    .find(|e| Some(e.1) == *selected_clip)
                    .or(self.selection.first())
                {
                    *selected_track = Some(track);
                    *selected_clip = Some(clip);
                }
                out.status = Some(format!(
                    "Selected {}",
                    clipboard::count_label(self.selection.len(), "clip")
                ));
            }
        }
    }
}

/// An arrangement edit requested from a menu or shortcut, applied to the selection.
pub(super) enum ClipAction {
    AudioCommand(Id, u64, u64),
    Edit,
    Rename,
    Copy,
    Cut,
    Paste {
        track: u64,
        tick: u64,
        item: ClipboardItem,
    },
    Duplicate,
    /// Duplicate, with every copy following edits to its source and back.
    DuplicateLinked,
    /// Link the selected clips that already play the same notes.
    LinkClips,
    MakeIndependent,
    Repeat(repeat::Extent),
    LoopSelection,
    Split,
    /// Split the selected clip (and its linked takes) at this tick: Alt-click.
    SplitAt(u64),
    Join,
    Delete,
    ToggleMute,
    SetClipColor(Option<u8>),
    Locate(std::path::PathBuf),
    FollowTempo(bool),
    LoopClip(bool),
    ExpandTakes,
    FlattenTake,
    Version(u64, versions::VersionAction),
    InsertSilence,
    DeleteTime,
    DuplicateTime,
    Process(crate::clip_process::ClipProcess),
    NewClip {
        track: u64,
        tick: u64,
    },
    SelectAll,
}

/// The audio clips an audio-only action applies to: the selection, else the selected clip.
pub(super) fn audio_targets(
    group: &[ClipRef],
    track: Option<u64>,
    clip: Option<SelectedClip>,
) -> Vec<(u64, u64)> {
    let fallback = track.zip(clip);
    let refs = if group.is_empty() {
        fallback.as_slice()
    } else {
        group
    };
    refs.iter()
        .filter_map(|&(track, clip)| match clip {
            SelectedClip::Audio(id) => Some((track, id)),
            SelectedClip::Midi(_) => None,
        })
        .collect()
}

/// The shared track and clip IDs when `group` is two or more MIDI clips on one track.
pub(super) fn joinable_midi_clips(group: &[ClipRef]) -> Option<(u64, Vec<u64>)> {
    let (track, _) = *group.first()?;
    let ids = group
        .iter()
        .map(|&(owner, clip)| match clip {
            SelectedClip::Midi(id) if owner == track => Some(id),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    (ids.len() >= 2).then_some((track, ids))
}

pub(super) fn mark_group_edit(out: &mut TimelineOutput, clips: &[ClipRef]) {
    for &(_, clip) in clips {
        mark_clip_edit(out, clip);
    }
}

pub(super) fn mark_clip_edit(out: &mut TimelineOutput, clip: SelectedClip) {
    match clip {
        SelectedClip::Midi(_) => out.sequence_dirty = true,
        SelectedClip::Audio(_) => out.audio_clips_dirty = true,
    }
    out.discrete_edited = true;
}

impl Id {
    pub(super) fn process(self) -> Option<crate::clip_process::ClipProcess> {
        use crate::clip_process::ClipProcess::*;
        Some(match self {
            Id::ReverseAudio => Reverse,
            Id::NormalizeAudio => Normalize,
            Id::PitchUpOctave => Pitch(12),
            Id::PitchUp => Pitch(1),
            Id::PitchDown => Pitch(-1),
            Id::PitchDownOctave => Pitch(-12),
            Id::Stretch50 => Stretch(50),
            Id::Stretch75 => Stretch(75),
            Id::Stretch150 => Stretch(150),
            Id::Stretch200 => Stretch(200),
            _ => return None,
        })
    }
}

impl TimelineView {
    fn command_group<'a>(&'a self, primary: &'a Option<ClipRef>) -> &'a [ClipRef] {
        if primary.is_some_and(|c| self.selection.contains(&c)) {
            &self.selection
        } else {
            primary.as_slice()
        }
    }

    pub(crate) fn loop_repeat_count(
        &self,
        project: &Project,
        primary: Option<ClipRef>,
    ) -> Result<u64, &'static str> {
        let primary = primary.filter(|&(t, c)| c.bounds(project, t).is_some());
        repeat::Plan::loop_selection(project, self.command_group(&primary))
    }

    pub(crate) fn command_enabled(
        &self,
        id: Id,
        ctx: &egui::Context,
        project: &Project,
        track: Option<u64>,
        clip: Option<SelectedClip>,
        playhead: u64,
    ) -> bool {
        let primary = track
            .zip(clip)
            .filter(|&(t, c)| c.bounds(project, t).is_some());
        let group = self.command_group(&primary);
        match id {
            Id::RenameTrack | Id::SaveTrackTemplate => {
                track.is_some_and(|t| project.track(t).is_some())
            }
            Id::DeleteTrack => track.is_some_and(|t| project.can_delete_track(t)),
            Id::HideAutomation => track.is_some_and(|t| {
                self.automation_lanes
                    .get(&t)
                    .is_some_and(|lanes| !lanes.is_empty())
            }),
            Id::MoveTrackUp | Id::MoveTrackDown => track
                .and_then(|t| track_destination(project, t, id))
                .is_some(),
            Id::SelectAll => project
                .tracks
                .iter()
                .any(|t| !t.clips.is_empty() || !t.audio_clips.is_empty()),
            Id::Paste => {
                self.paste_destination(project, track.map(|t| (t, playhead)))
                    .and_then(|(tid, _)| project.track(tid))
                    .is_some_and(|t| t.accepts_clips() && !t.is_frozen())
                    && matches!(
                        clipboard::shared_item(ctx).as_deref(),
                        Some(ClipboardItem::Clips(_))
                    )
            }
            Id::InsertSilence | Id::DeleteTime | Id::DuplicateTime => {
                self.active_range().is_some()
                    || (project.transport.loop_region.enabled
                        && project.transport.loop_region.is_valid())
            }
            Id::Copy | Id::Cut | Id::Delete | Id::Duplicate | Id::LoopSelection
                if self.active_range().is_some() =>
            {
                true
            }
            Id::RepeatToLoopEnd => self.loop_repeat_count(project, primary).is_ok(),
            Id::Join => joinable_midi_clips(group).is_some(),
            Id::DuplicateLinked => {
                self.active_range().is_none()
                    && group
                        .iter()
                        .any(|(_, c)| matches!(c, SelectedClip::Midi(_)))
            }
            Id::LinkClips => clipboard::linkable_sets(project, group).is_ok(),
            Id::MakeIndependent => clipboard::linked_count(project, group) > 0,
            Id::Rename => track.is_some(),
            Id::LoopClip | Id::EditClip => group.len() == 1,
            Id::Split => {
                group.len() == 1
                    && primary.is_some_and(|(t, c)| {
                        c.bounds(project, t).is_some_and(|(start, len)| {
                            playhead > start && playhead < start.saturating_add(len)
                        })
                    })
            }
            Id::ExpandTakes | Id::FlattenTake => {
                group.len() == 1
                    && primary.is_some_and(|(t, c)| {
                        let count = match c {
                            SelectedClip::Midi(c) => {
                                project.clip(t, c).map_or(0, |c| c.takes.len())
                            }
                            SelectedClip::Audio(c) => {
                                project.audio_clip(t, c).map_or(0, |c| c.takes.len())
                            }
                        };
                        count > usize::from(id == Id::ExpandTakes)
                    })
            }
            Id::FollowTempo => group
                .iter()
                .any(|(_, c)| matches!(c, SelectedClip::Audio(_))),
            _ if id.process().is_some() => group
                .iter()
                .any(|(_, c)| matches!(c, SelectedClip::Audio(_))),
            _ => !group.is_empty(),
        }
    }

    pub(super) fn command_action(
        &mut self,
        id: Id,
        ctx: &egui::Context,
        project: &Project,
        track: Option<u64>,
        clip: Option<SelectedClip>,
        playhead: u64,
    ) -> Option<ClipAction> {
        if !self.command_enabled(id, ctx, project, track, clip, playhead) {
            return None;
        }
        Some(match id {
            Id::SelectAll => ClipAction::SelectAll,
            Id::Copy => ClipAction::Copy,
            Id::Cut => ClipAction::Cut,
            Id::Duplicate => ClipAction::Duplicate,
            Id::Delete => ClipAction::Delete,
            Id::Paste => {
                let (track, tick) = self.paste_destination(
                    project,
                    track.map(|t| (t, project.signature_map().floor(playhead, self.snap))),
                )?;
                ClipAction::Paste {
                    track,
                    tick,
                    item: clipboard::in_app(ctx)?,
                }
            }
            Id::EditClip => ClipAction::Edit,
            Id::Rename if self.selection.len() == 1 => ClipAction::Rename,
            Id::Rename | Id::RenameTrack => {
                let track = project.track(track?)?;
                self.renaming = Some((track.id, track.name.clone(), false));
                return None;
            }
            Id::InsertSilence => ClipAction::InsertSilence,
            Id::DeleteTime => ClipAction::DeleteTime,
            Id::DuplicateTime => ClipAction::DuplicateTime,
            Id::RepeatToLoopEnd => ClipAction::Repeat(repeat::Extent::LoopEnd),
            Id::LoopSelection => ClipAction::LoopSelection,
            Id::Split => ClipAction::Split,
            Id::Join => ClipAction::Join,
            Id::DuplicateLinked => ClipAction::DuplicateLinked,
            Id::LinkClips => ClipAction::LinkClips,
            Id::MakeIndependent => ClipAction::MakeIndependent,
            Id::MuteClip => ClipAction::ToggleMute,
            Id::LoopClip => ClipAction::LoopClip(!match clip? {
                SelectedClip::Midi(c) => project.clip(track?, c)?.looped,
                SelectedClip::Audio(c) => project.audio_clip(track?, c)?.looped,
            }),
            Id::ExpandTakes => ClipAction::ExpandTakes,
            Id::FlattenTake => ClipAction::FlattenTake,
            Id::FollowTempo => ClipAction::FollowTempo(
                !audio_targets(&self.selection, track, clip)
                    .iter()
                    .all(|&(t, c)| project.audio_clip(t, c).is_some_and(|a| a.follow_tempo)),
            ),
            _ => ClipAction::Process(id.process()?),
        })
    }
}

pub(super) fn track_destination(project: &Project, track: u64, id: Id) -> Option<usize> {
    let index = project.tracks.iter().position(|t| t.id == track)?;
    match id {
        Id::MoveTrackUp => index.checked_sub(1),
        Id::MoveTrackDown if index + 1 < project.tracks.len() => Some(index + 1),
        _ => None,
    }
}
