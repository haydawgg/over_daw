use super::*;

impl TimelineView {
    /// Inline name field over the section block. Enter or clicking away keeps the name;
    /// Escape cancels.
    pub(super) fn show_marker_rename(
        &mut self,
        ui: &egui::Ui,
        project: &mut Project,
        rect: Option<egui::Rect>,
        out: &mut TimelineOutput,
    ) {
        let Some((id, draft, focused)) = self.marker_renaming.as_mut() else {
            return;
        };
        let Some(rect) = rect else {
            if *focused {
                self.marker_renaming = None;
            }
            return;
        };
        let id = *id;
        let response = egui::Area::new(egui::Id::unique("timeline_marker_rename"))
            .order(egui::Order::Foreground)
            .fixed_pos(rect.left_top() - egui::vec2(1.0, 4.0))
            .show(ui.ctx(), |ui| {
                ui.add(
                    egui::TextEdit::singleline(draft)
                        .desired_width(rect.width().clamp(120.0, 280.0))
                        .font(egui::TextStyle::Small)
                        .hint_text("Marker name"),
                )
            })
            .inner;
        let cancel = ui.input(|i| i.key_pressed(egui::Key::Escape));
        if !*focused {
            response.request_focus();
            *focused = true;
            return;
        }
        if response.lost_focus() || !response.has_focus() || cancel {
            let name = draft.clone();
            self.marker_renaming = None;
            if !cancel && project.rename_marker(id, &name) {
                out.discrete_edited = true;
            }
        }
    }

    pub(super) fn start_clip_rename(&mut self, project: &Project, track: u64, clip: SelectedClip) {
        let name = match clip {
            SelectedClip::Midi(id) => project.clip(track, id).map(|c| c.name.clone()),
            SelectedClip::Audio(id) => project.audio_clip(track, id).map(|c| c.name.clone()),
        };
        if let Some(name) = name {
            self.clip_renaming = Some((track, clip, name, false));
        }
    }

    /// Inline name field over the renamed clip's header. Enter or clicking away keeps
    /// the name; Escape cancels. Scrolled out of view, the rename is dropped.
    /// Floating take switcher opened from a clip's "Take N/M ▾" pill.
    pub(super) fn show_take_menu(
        &mut self,
        ui: &egui::Ui,
        project: &mut Project,
        out: &mut TimelineOutput,
    ) {
        let Some((track_id, clip)) = self.take_menu else {
            return;
        };
        let Some(rect) = self
            .take_pill_rects
            .iter()
            .find(|(track, selected, _)| *track == track_id && *selected == clip)
            .map(|(_, _, rect)| *rect)
        else {
            self.take_menu = None;
            return;
        };
        let (take_count, active) = match clip {
            SelectedClip::Midi(id) => project
                .clip(track_id, id)
                .map_or((0, 0), |c| (c.takes.len(), c.active_take)),
            SelectedClip::Audio(id) => project
                .audio_clip(track_id, id)
                .map_or((0, 0), |c| (c.takes.len(), c.active_take)),
        };
        if take_count == 0 {
            self.take_menu = None;
            return;
        }
        // Dismiss on a press outside the pill and its menu footprint.
        let menu_rect = egui::Rect::from_min_size(
            rect.left_bottom(),
            egui::vec2(140.0, take_count as f32 * 26.0 + 12.0),
        );
        if ui.input(|i| i.pointer.primary_pressed())
            && let Some(pos) = ui.input(|i| i.pointer.press_origin())
            && !rect.contains(pos)
            && !menu_rect.contains(pos)
        {
            self.take_menu = None;
            return;
        }
        let mut chosen: Option<usize> = None;
        egui::Area::new(egui::Id::unique("timeline_take_menu"))
            .order(egui::Order::Foreground)
            .fixed_pos(rect.left_bottom())
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_min_width(130.0);
                    for index in 0..take_count {
                        let label = format!(
                            "Take {} {}",
                            index + 1,
                            if index == active { "✓" } else { "" }
                        );
                        if ui.button(label).clicked() {
                            chosen = Some(index);
                        }
                    }
                });
            });
        if let Some(index) = chosen {
            self.take_menu = None;
            let changed = match clip {
                SelectedClip::Midi(id) => project.set_midi_clip_take(track_id, id, index),
                SelectedClip::Audio(id) => linked_take(project, track_id, id, index, None, out),
            };
            if changed {
                mark_clip_edit(out, clip);
            }
        }
    }

    pub(super) fn show_clip_rename(
        &mut self,
        ui: &egui::Ui,
        project: &mut Project,
        rect: Option<egui::Rect>,
        out: &mut TimelineOutput,
    ) {
        let Some((track, clip, draft, focused)) = self.clip_renaming.as_mut() else {
            return;
        };
        let Some(rect) = rect.filter(|r| r.width() > 24.0) else {
            // A rename started by a menu or F2 runs after painting, so the header isn't
            // known until next frame. Drop it only once it has actually been shown.
            if *focused {
                self.clip_renaming = None;
            } else {
                ui.ctx().request_repaint();
            }
            return;
        };
        let (track, clip) = (*track, *clip);
        let width = rect.width().max(140.0);
        let response = egui::Area::new(egui::Id::unique("timeline_clip_rename"))
            .order(egui::Order::Foreground)
            .fixed_pos(rect.left_top() - egui::vec2(1.0, 3.0))
            .show(ui.ctx(), |ui| {
                ui.add(
                    egui::TextEdit::singleline(draft)
                        .desired_width(width)
                        .font(egui::TextStyle::Small)
                        .hint_text("Clip name"),
                )
            })
            .inner;
        let cancel = ui.input(|i| i.key_pressed(egui::Key::Escape));
        if !*focused {
            response.request_focus();
            *focused = true;
            return;
        }
        if !(response.lost_focus() || !response.has_focus() || cancel) {
            return;
        }
        let name = draft.trim().to_owned();
        self.clip_renaming = None;
        if cancel || name.is_empty() {
            return;
        }
        let slot = match clip {
            SelectedClip::Midi(id) => project.clip_mut(track, id).map(|c| &mut c.name),
            SelectedClip::Audio(id) => project.audio_clip_mut(track, id).map(|c| &mut c.name),
        };
        if let Some(slot) = slot
            && *slot != name
        {
            out.status = Some(format!("Renamed clip “{slot}” to “{name}”"));
            *slot = name;
            out.discrete_edited = true;
        }
    }
}

/// "Paste" entry backed by the in-app clipboard (menus can't read the OS clipboard).
pub(super) fn paste_menu_item(
    ui: &mut egui::Ui,
    track: u64,
    tick: u64,
    label: &str,
) -> Option<ClipAction> {
    let item = clipboard::shared_item(ui.ctx())
        .filter(|item| matches!(item.as_ref(), ClipboardItem::Clips(_)));
    let button = egui::Button::new(label).shortcut_text(crate::CommandId::Paste.shortcut(ui.ctx()));
    let clicked = ui
        .add_enabled(item.is_some(), button)
        .on_disabled_hover_text("Copy a clip first")
        .clicked();
    clicked
        .then_some(item)
        .flatten()
        .map(|item| ClipAction::Paste {
            track,
            tick,
            item: (*item).clone(),
        })
}

/// The linked-phrase entries, for a selection that holds MIDI clips.
fn phrase_menu(
    ui: &mut egui::Ui,
    project: &Project,
    group: &[ClipRef],
    range: bool,
) -> Option<ClipAction> {
    let midi = group
        .iter()
        .filter(|(_, clip)| matches!(clip, SelectedClip::Midi(_)))
        .count();
    if midi == 0 {
        return None;
    }
    let ctx = ui.ctx().clone();
    let entry = |ui: &mut egui::Ui, id: Id, label: String, enabled: bool| {
        ui.add_enabled(
            enabled,
            egui::Button::new(label).shortcut_text(id.shortcut(&ctx)),
        )
    };
    let linked = clipboard::linked_count(project, group);
    let mut action = None;
    // A copy of a linked clip is linked anyway.
    if linked < midi
        && !range
        && entry(
            ui,
            Id::DuplicateLinked,
            Id::DuplicateLinked.menu_label().to_owned(),
            true,
        )
        .on_hover_text("The copy plays the same phrase: change the notes in one and both change")
        .clicked()
    {
        action = Some(ClipAction::DuplicateLinked);
    }
    if midi > 1 {
        let sets = clipboard::linkable_sets(project, group);
        let response = entry(
            ui,
            Id::LinkClips,
            Id::LinkClips.menu_label().to_owned(),
            sets.is_ok(),
        );
        if let Err(reason) = sets {
            response.on_disabled_hover_text(reason);
        } else if response
            .on_hover_text("Clips that play the same notes become one phrase")
            .clicked()
        {
            action = Some(ClipAction::LinkClips);
        }
    }
    if linked > 0
        && entry(
            ui,
            Id::MakeIndependent,
            if group.len() > 1 {
                format!("Make {linked} Independent")
            } else {
                "Make Independent".to_owned()
            },
            true,
        )
        .on_hover_text("Edit this clip on its own. The other copies stay linked")
        .clicked()
    {
        action = Some(ClipAction::MakeIndependent);
    }
    action
}

#[allow(clippy::too_many_arguments)]
pub(super) fn clip_menu(
    ui: &mut egui::Ui,
    project: &Project,
    cache: &AudioBufferCache,
    track: u64,
    clip: SelectedClip,
    playhead: u64,
    division: GridDivision,
    range_paste: Option<(u64, u64)>,
    group: &[ClipRef],
    recording: bool,
    version: Option<(u64, bool)>,
) -> Option<ClipAction> {
    let group_len = group.len();
    let ctx = ui.ctx().clone();

    let label = |verb: &str| {
        if group_len > 1 {
            format!("{verb} {group_len} Clips")
        } else {
            verb.to_owned()
        }
    };
    let mut action = None;
    if group_len <= 1 && ui.add(Id::EditClip.button(&ctx)).clicked() {
        action = Some(ClipAction::Edit);
    }
    if group_len <= 1
        && ui
            .add(Id::Rename.button(&ctx))
            .on_hover_text("Or double-click the clip's name")
            .clicked()
    {
        action = Some(ClipAction::Rename);
    }
    if let SelectedClip::Audio(clip_id) = clip {
        ui.separator();
        for id in [
            Id::SplitIntoStems,
            #[cfg(feature = "onnx")]
            Id::ExtractGuitar,
            Id::TranscribeClip,
            Id::TranscribeDrums,
            Id::SliceToDrumRack,
            Id::StripSilence,
            Id::ConsolidateClip,
            Id::RecordingTempo,
        ] {
            let hint = match id {
                Id::ExtractGuitar => {
                    "Isolate guitar on one new track and mute the original clip. Uses becruily’s guitar model for personal, noncommercial use."
                }
                Id::SplitIntoStems => "Create six audio tracks and mute the original clip",
                Id::SliceToDrumRack => {
                    "Map up to 16 transients to pads, add a MIDI pattern and mute the original clip"
                }
                Id::ConsolidateClip => "Render selected audio on one track to a new clip",
                Id::StripSilence => "Preview and remove the quiet gaps in this clip",
                Id::RecordingTempo => {
                    "Make the song's bars follow a take you played without a click"
                }
                Id::TranscribeDrums => "Review detected drum hits before adding a MIDI track",
                _ => "Review detected notes before adding a MIDI track",
            };
            if ui.add(id.button(&ctx)).on_hover_text(hint).clicked() {
                action = Some(ClipAction::AudioCommand(id, track, clip_id));
            }
        }
    }
    ui.separator();
    // Cut, Copy, Paste: the order of the Edit menu and every other app.
    if ui
        .add(egui::Button::new(label(Id::Cut.menu_label())).shortcut_text(Id::Cut.shortcut(&ctx)))
        .clicked()
    {
        action = Some(ClipAction::Cut);
    }
    if ui
        .add(egui::Button::new(label(Id::Copy.menu_label())).shortcut_text(Id::Copy.shortcut(&ctx)))
        .clicked()
    {
        action = Some(ClipAction::Copy);
    }
    let (paste_track, paste_tick) =
        range_paste.unwrap_or((track, project.signature_map().floor(playhead, division)));
    if let Some(paste) = paste_menu_item(
        ui,
        paste_track,
        paste_tick,
        if range_paste.is_some() {
            "Paste at Range Start"
        } else {
            "Paste at Playhead"
        },
    ) {
        action = Some(paste);
    }
    ui.separator();
    if ui
        .add(
            egui::Button::new(if range_paste.is_some() {
                "Duplicate Range".to_owned()
            } else {
                label(Id::Duplicate.menu_label())
            })
            .shortcut_text(Id::Duplicate.shortcut(&ctx)),
        )
        .clicked()
    {
        action = Some(ClipAction::Duplicate);
    }
    if let Some(phrase) = phrase_menu(ui, project, group, range_paste.is_some()) {
        action = Some(phrase);
    }
    let repeats = if recording {
        Err(repeat::RECORDING)
    } else {
        repeat::Plan::loop_selection(project, group)
    };
    let repeat_label = match repeats {
        Ok(count) => format!("Repeat to Loop End · {count}×"),
        Err(_) => Id::RepeatToLoopEnd.menu_label().to_owned(),
    };
    let button = egui::Button::new(repeat_label).shortcut_text(Id::RepeatToLoopEnd.shortcut(&ctx));
    let response = ui.add_enabled(repeats.is_ok(), button);
    if let Err(reason) = repeats {
        response.on_disabled_hover_text(reason);
    } else if response
        .on_hover_text("Repeat whole phrases without moving other clips. For a custom range, Ctrl/Cmd+Shift-drag right.")
        .clicked()
    {
        action = Some(ClipAction::Repeat(repeat::Extent::LoopEnd));
    }
    if ui
        .add(
            egui::Button::new(label(Id::LoopSelection.menu_label()))
                .shortcut_text(Id::LoopSelection.shortcut(&ctx)),
        )
        .on_hover_text("Loop playback over the selected clips")
        .clicked()
    {
        action = Some(ClipAction::LoopSelection);
    }
    if group_len <= 1 {
        let mut looped = match clip {
            SelectedClip::Midi(id) => project.clip(track, id).is_some_and(|c| c.looped),
            SelectedClip::Audio(id) => project.audio_clip(track, id).is_some_and(|c| c.looped),
        };
        if crate::theme::checkbox(ui, &mut looped, "Loop Clip")
            .on_hover_text("Repeat this clip's pattern across its full length")
            .changed()
        {
            action = Some(ClipAction::LoopClip(looped));
        }
        let take_count = match clip {
            SelectedClip::Midi(id) => project.clip(track, id).map_or(0, |c| c.takes.len()),
            SelectedClip::Audio(id) => project.audio_clip(track, id).map_or(0, |c| c.takes.len()),
        };
        if take_count > 1
            && ui
                .button(Id::ExpandTakes.menu_label())
                .on_hover_text("Place a copy of the clip per take, side by side")
                .clicked()
        {
            action = Some(ClipAction::ExpandTakes);
        }
        if take_count > 0
            && ui
                .button(Id::FlattenTake.menu_label())
                .on_hover_text("Discard alternate takes, keeping the active one")
                .clicked()
        {
            action = Some(ClipAction::FlattenTake);
        }
    }
    if matches!(clip, SelectedClip::Audio(_))
        && let Some(row) = project.track(track)
        && (versions::has_row(row) || !row.take_versions.saved.is_empty())
    {
        ui.menu_button("Take Versions", |ui| {
            if let Some(chosen) =
                versions::version_menu(ui, project, row, version, cache, recording)
            {
                action = Some(ClipAction::Version(track, chosen));
            }
        });
    }
    {
        let currently_muted = match clip {
            SelectedClip::Midi(id) => project.clip(track, id).is_some_and(|c| c.muted),
            SelectedClip::Audio(id) => project.audio_clip(track, id).is_some_and(|c| c.muted),
        };
        let verb = if currently_muted {
            "Unmute Clip"
        } else {
            "Mute Clip"
        };
        if ui
            .add(egui::Button::new(label(verb)).shortcut_text(Id::MuteClip.shortcut(&ctx)))
            .on_hover_text("Muted clips produce no playback")
            .clicked()
        {
            action = Some(ClipAction::ToggleMute);
            ui.close();
        }
        if group_len <= 1 {
            ui.label(
                egui::RichText::new("Color")
                    .size(12.0)
                    .color(theme::palette::text_muted()),
            );
            let current = match clip {
                SelectedClip::Midi(id) => project.clip(track, id).and_then(|c| c.color),
                SelectedClip::Audio(id) => project.audio_clip(track, id).and_then(|c| c.color),
            };
            if let Some(color) = crate::color_swatches(ui, current) {
                action = Some(ClipAction::SetClipColor(Some(color)));
                ui.close();
            }
            if current.is_some() && ui.button("Reset Color (Track)").clicked() {
                action = Some(ClipAction::SetClipColor(None));
                ui.close();
            }
        }
    }
    let can_split = group_len <= 1
        && clip.bounds(project, track).is_some_and(|(start, length)| {
            playhead > start && playhead < start.saturating_add(length)
        });
    if ui.add_enabled(can_split, Id::Split.button(&ctx)).clicked() {
        action = Some(ClipAction::Split);
    }
    if group_len > 1 {
        let joinable = joinable_midi_clips(group).is_some();
        if ui
            .add_enabled(
                joinable,
                egui::Button::new(format!("Join {group_len} Clips"))
                    .shortcut_text(Id::Join.shortcut(&ctx)),
            )
            .on_hover_text("Merge the selected MIDI clips into one clip")
            .on_disabled_hover_text("Select two or more MIDI clips on the same track to join them")
            .clicked()
        {
            action = Some(ClipAction::Join);
        }
    }
    let audio = audio_targets(group, Some(track), Some(clip));
    if !audio.is_empty() {
        ui.separator();
        let mut follow = audio.iter().all(|&(track, id)| {
            project
                .audio_clip(track, id)
                .is_some_and(|c| c.follow_tempo)
        });
        if crate::theme::checkbox(ui, &mut follow, "Follow Project Tempo")
            .on_hover_text(
                "Stretch the audio so it keeps its length in beats when the tempo changes",
            )
            .changed()
        {
            action = Some(ClipAction::FollowTempo(follow));
        }
        ui.menu_button("Process Audio", |ui| {
            ui.set_min_width(190.0);
            for id in [
                Id::ReverseAudio,
                Id::NormalizeAudio,
                Id::PitchUpOctave,
                Id::PitchUp,
                Id::PitchDown,
                Id::PitchDownOctave,
                Id::Stretch50,
                Id::Stretch75,
                Id::Stretch150,
                Id::Stretch200,
            ] {
                if matches!(id, Id::PitchUpOctave | Id::Stretch50) {
                    ui.separator();
                }
                let hint = match id {
                    Id::ReverseAudio => "Play the clip backwards",
                    Id::NormalizeAudio => "Raise the level so the loudest peak reaches 0 dBFS",
                    Id::PitchUpOctave | Id::PitchUp | Id::PitchDown | Id::PitchDownOctave => {
                        "Shift the pitch without changing the length"
                    }
                    _ => "Keep the pitch, change the length",
                };
                if ui.button(id.menu_label()).on_hover_text(hint).clicked() {
                    action = id.process().map(ClipAction::Process);
                    ui.close();
                }
            }
        });
    }
    if let SelectedClip::Audio(id) = clip
        && let Some(audio) = project.audio_clip(track, id)
        && cache.cached_failure(Path::new(&audio.file_path)).is_some()
        && ui.button("Locate File…").clicked()
    {
        action = Some(ClipAction::Locate(audio.file_path.clone().into()));
    }
    ui.separator();
    if ui
        .add(
            egui::Button::new(label(Id::Delete.menu_label()))
                .shortcut_text(Id::Delete.shortcut(&ctx)),
        )
        .clicked()
    {
        action = Some(ClipAction::Delete);
    }
    if action.is_some() {
        ui.close();
    }
    action
}

pub(super) fn section_commands() -> [(Id, ClipAction); 3] {
    [
        (Id::InsertSilence, ClipAction::InsertSilence),
        (Id::DeleteTime, ClipAction::DeleteTime),
        (Id::DuplicateTime, ClipAction::DuplicateTime),
    ]
}
