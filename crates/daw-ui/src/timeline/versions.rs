//! Saved versions of the takes on a track: the row above the take lanes, the
//! tag beside the track name and the clip menu. The song model does the work
//! (`daw_core::model::TakeVersions`).
use super::*;
use daw_core::{MissingReason, Shared, TakeVersionError, Track};

/// Height of the versions row above the take lanes.
pub(super) const VERSION_ROW_HEIGHT: f32 = 30.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum VersionAction {
    Save,
    /// Saves what plays now into this version.
    Update(u64),
    /// Plays this version. The files it needs that cannot be found.
    Switch(u64, Vec<String>),
    Rename(u64),
    Delete(u64),
    ShowTakes(bool),
}

/// The track (with its linked ones), tempo and meter an answer was worked
/// out for, and the answer.
struct Playing {
    tracks: Vec<Shared<Track>>,
    tempo: daw_core::TempoMap,
    meter: daw_core::SignatureMap,
    playing: Option<(u64, bool)>,
}

#[derive(Default)]
pub(super) struct Versions {
    playing: HashMap<u64, Playing>,
    /// Track, version, the name being typed and whether its field had focus.
    renaming: Option<(u64, u64, String, bool)>,
}

impl Versions {
    /// The version `track` plays and whether it was changed since it was
    /// saved. Worked out again only when something it depends on changed.
    pub(super) fn playing(&mut self, project: &Project, track: u64) -> Option<(u64, bool)> {
        let row = project
            .tracks
            .iter()
            .find(|t| t.id == track)
            .filter(|t| !t.take_versions.saved.is_empty());
        let Some(row) = row else {
            self.playing.remove(&track);
            return None;
        };
        let tracks: Vec<&Shared<Track>> = project
            .tracks
            .iter()
            .filter(|t| t.id == track || row.edit_group != 0 && t.edit_group == row.edit_group)
            .collect();
        let (tempo, meter) = (project.tempo_map(), project.signature_map());
        if let Some(known) = self.playing.get_mut(&track)
            && known.tracks.len() == tracks.len()
            && known.tempo == tempo
            && known.meter == meter
            && known.tracks.iter().zip(&tracks).all(|(old, new)| {
                Shared::ptr_eq(old, new)
                    || old.id == new.id
                        && old.take_versions == new.take_versions
                        && old.audio_clips == new.audio_clips
                        && old.clips == new.clips
                        && old.midi_output_channel == new.midi_output_channel
            })
        {
            return known.playing;
        }
        let playing = project.playing_take_version(track);
        self.playing.insert(
            track,
            Playing {
                tracks: tracks.into_iter().cloned().collect(),
                tempo,
                meter,
                playing,
            },
        );
        playing
    }

    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Whether the take lanes of `track` start with the versions row.
pub(super) fn has_row(track: &Track) -> bool {
    track.has_take_choice()
}

/// Height of the expanded take lanes of `track`.
pub(super) fn lanes_height(track: &Track) -> f32 {
    let row = if has_row(track) {
        VERSION_ROW_HEIGHT
    } else {
        0.0
    };
    row + take_rows(track) as f32 * TAKE_LANE_HEIGHT
}

/// "A" while it plays as saved, "A, edited" after a change.
fn playing_label(track: &Track, playing: Option<(u64, bool)>) -> Option<String> {
    let (id, changed) = playing?;
    let name = &track.take_versions.get(id)?.name;
    Some(if changed {
        format!("{name}, edited")
    } else {
        name.clone()
    })
}

fn switch(track: &Track, id: u64, cache: &AudioBufferCache) -> VersionAction {
    let mut missing: Vec<String> = track
        .take_versions
        .get(id)
        .into_iter()
        .flat_map(|v| &v.clips)
        .map(|c| c.file_path.clone())
        .collect();
    missing.sort_unstable();
    missing.dedup();
    missing.retain(|file| {
        let path = Path::new(file);
        cache.get_cached(path).is_none() && !path.exists()
    });
    VersionAction::Switch(id, missing)
}

/// Every version action as menu entries, for the clip menu, the track tag
/// and versions that do not fit their row.
pub(super) fn version_menu(
    ui: &mut egui::Ui,
    project: &Project,
    track: &Track,
    playing: Option<(u64, bool)>,
    cache: &AudioBufferCache,
    locked: bool,
) -> Option<VersionAction> {
    let mut action = None;
    let frozen = track.is_frozen();
    if locked || frozen {
        theme::help_text(
            ui,
            if frozen {
                "Unfreeze the track to save or switch versions."
            } else {
                "Stop recording to save or switch versions."
            },
        );
        ui.disable();
    }
    for version in &track.take_versions.saved {
        let current = playing.is_some_and(|(id, _)| id == version.id);
        let label = if current {
            playing_label(track, playing).unwrap_or_default()
        } else {
            version.name.clone()
        };
        ui.horizontal(|ui| {
            if ui
                .add(egui::Button::selectable(current, label).min_size(egui::vec2(130.0, 0.0)))
                .on_hover_text(play_hint(
                    &version.name,
                    current && playing.is_some_and(|p| p.1),
                ))
                .clicked()
            {
                action = Some(switch(track, version.id, cache));
                ui.close();
            }
            if ui.small_button("Rename").clicked() {
                action = Some(VersionAction::Rename(version.id));
                ui.close();
            }
            if ui
                .small_button("Delete")
                .on_hover_text("Forget this version. The takes stay.")
                .clicked()
            {
                action = Some(VersionAction::Delete(version.id));
                ui.close();
            }
        });
    }
    if !track.take_versions.saved.is_empty() {
        ui.separator();
    }
    if let Some((id, true)) = playing
        && let Some(version) = track.take_versions.get(id)
        && ui
            .button(format!("Save Changes to {}", version.name))
            .clicked()
    {
        action = Some(VersionAction::Update(id));
        ui.close();
    }
    let unchanged = matches!(playing, Some((_, false)));
    let button = egui::Button::new(format!(
        "Save as Version {}",
        project.next_take_version_name(track.id)
    ));
    if ui
        .add_enabled(
            !unchanged && project.can_save_take_version(track.id),
            button,
        )
        .on_hover_text(SAVE_HINT)
        .on_disabled_hover_text(if unchanged {
            "This version already has what plays now"
        } else {
            "Versions need a clip with two or more takes"
        })
        .clicked()
    {
        action = Some(VersionAction::Save);
        ui.close();
    }
    action
}

const SAVE_HINT: &str = "Remember which take plays where, with its edits, as it sounds now";

fn play_hint(name: &str, changed: bool) -> String {
    if changed {
        format!("Go back to version {name} as it was saved")
    } else {
        format!("Play version {name}")
    }
}

impl TimelineView {
    /// The versions row in the track list: what plays now.
    pub(super) fn version_gutter_row(
        &mut self,
        ui: &mut egui::Ui,
        project: &Project,
        track: &Track,
        width: f32,
    ) {
        let (rect, _) =
            ui.allocate_exact_size(egui::vec2(width, VERSION_ROW_HEIGHT), egui::Sense::hover());
        ui.painter()
            .rect_filled(rect, 2.0, theme::palette::lane_header());
        let playing = self.versions.playing(project, track.id);
        let mut row = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rect.shrink2(egui::vec2(8.0, 0.0)))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        row.spacing_mut().item_spacing.x = 6.0;
        row.label(
            egui::RichText::new("Versions")
                .small()
                .color(theme::palette::text_muted()),
        );
        let (text, color) = match playing_label(track, playing) {
            Some(label) => (format!("Playing {label}"), theme::role::accent()),
            None => ("Not saved".to_owned(), theme::palette::text_faint()),
        };
        row.add(
            egui::Label::new(egui::RichText::new(text).small().color(color))
                .truncate()
                .selectable(false),
        );
    }

    /// The versions row over the lanes: a button per version, kept in view
    /// while the song scrolls.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn version_canvas_row(
        &mut self,
        ui: &mut egui::Ui,
        project: &Project,
        track: &Track,
        width: f32,
        cache: &AudioBufferCache,
        locked: bool,
    ) -> (egui::Rect, Option<VersionAction>) {
        let (rect, _) =
            ui.allocate_exact_size(egui::vec2(width, VERSION_ROW_HEIGHT), egui::Sense::hover());
        ui.painter().rect_filled(rect, 2.0, theme::grid::lane_alt());
        let visible = rect.intersect(ui.clip_rect());
        if !visible.is_positive() {
            return (rect, None);
        }
        let playing = self.versions.playing(project, track.id);
        let mut action = None;
        let mut row = ui.new_child(
            egui::UiBuilder::new()
                .id_salt(("take versions", track.id))
                .max_rect(
                    rect.with_min_x(visible.left() + 6.0)
                        .with_max_x(visible.right() - 6.0),
                )
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        let ui = &mut row;
        ui.spacing_mut().item_spacing.x = 4.0;
        if locked {
            ui.disable();
        }

        let next = project.next_take_version_name(track.id);
        let unchanged = matches!(playing, Some((_, false)));
        let save = Button::new(format!("Save as {next}"))
            .with_icon(Icon::Plus)
            .small()
            .accessible_label(format!("Save as version {next}"));
        let changed = playing
            .filter(|p| p.1)
            .and_then(|(id, _)| track.take_versions.get(id));
        let update = changed.map(|v| {
            let name = theme::fit_label(ui, &v.name, theme::typography::label(), 90.0);
            (
                v.id,
                Button::new(format!("Save to {name}"))
                    .small()
                    .accessible_label(format!("Save changes to version {}", v.name))
                    .tooltip(format!("Replace version {} with what plays now", v.name)),
            )
        });
        // What the buttons after the versions need.
        let mut room = ui.available_width() - save.width(ui) - 16.0;
        if let Some((_, button)) = &update {
            room -= button.width(ui) + 4.0;
        }
        let more = 76.0;
        let mut hidden = false;
        let count = track.take_versions.saved.len();
        for (index, version) in track.take_versions.saved.iter().enumerate() {
            if self
                .versions
                .renaming
                .as_ref()
                .is_some_and(|(t, id, ..)| (*t, *id) == (track.id, version.id))
            {
                self.version_name_field(ui);
                room -= 134.0;
                continue;
            }
            let current = playing.is_some_and(|(id, _)| id == version.id);
            let label = if current {
                playing_label(track, playing).unwrap_or_default()
            } else {
                version.name.clone()
            };
            let label = theme::fit_label(ui, &label, theme::typography::label(), 130.0);
            let button = Button::new(label)
                .small()
                .min_width(30.0)
                .toggled(
                    current,
                    theme::role::accent(),
                    if unchanged {
                        OnStyle::Solid
                    } else {
                        OnStyle::Tint
                    },
                )
                .accessible_label(format!("Version {}", version.name))
                .tooltip(format!(
                    "{}\nRight-click to rename or delete",
                    play_hint(&version.name, current && !unchanged)
                ));
            let needed = button.width(ui) + 4.0;
            let reserve = if index + 1 < count { more } else { 0.0 };
            if hidden || room < needed + reserve {
                hidden = true;
                continue;
            }
            room -= needed;
            let response = ui.add(button);
            if response.clicked() {
                action = Some(switch(track, version.id, cache));
            }
            response.context_menu(|ui| {
                if ui.button("Rename Version").clicked() {
                    action = Some(VersionAction::Rename(version.id));
                    ui.close();
                }
                if ui
                    .button("Delete Version")
                    .on_hover_text("Forget this version. The takes stay.")
                    .clicked()
                {
                    action = Some(VersionAction::Delete(version.id));
                    ui.close();
                }
            });
        }
        if hidden {
            let (_, chosen) = theme::menu_button(ui, Button::new("More").small(), |ui| {
                version_menu(ui, project, track, playing, cache, locked)
            });
            action = action.or(chosen.flatten());
        }
        if let Some((id, button)) = update
            && ui.add(button).clicked()
        {
            action = Some(VersionAction::Update(id));
        }
        let can_save = !unchanged && project.can_save_take_version(track.id);
        let response = ui.add_enabled(can_save, save);
        if response
            .on_hover_text(SAVE_HINT)
            .on_disabled_hover_text("This version already has what plays now")
            .clicked()
        {
            action = Some(VersionAction::Save);
        }
        (rect, action)
    }

    fn version_name_field(&mut self, ui: &mut egui::Ui) {
        let Some((_, _, draft, focused)) = self.versions.renaming.as_mut() else {
            return;
        };
        let mut output = egui::TextEdit::singleline(draft)
            .desired_width(120.0)
            .char_limit(60)
            .hint_text("Version name")
            .show(ui);
        if !*focused {
            output.response.request_focus();
            *focused = true;
            // Typing replaces the old name.
            output
                .state
                .cursor
                .set_char_range(Some(egui::text::CCursorRange::two(
                    egui::text::CCursor::default(),
                    egui::text::CCursor::new(draft.chars().count()),
                )));
            output.state.store(ui.ctx(), output.response.id);
        }
    }

    /// Finishes a rename once its field lost focus. Escape cancels it.
    pub(super) fn finish_version_rename(
        &mut self,
        ui: &egui::Ui,
        project: &mut Project,
        out: &mut TimelineOutput,
    ) {
        let Some((track, id, draft, true)) = self.versions.renaming.clone() else {
            return;
        };
        let typing = ui.ctx().memory(|m| m.focused().is_some());
        let cancel = ui.input(|i| i.key_pressed(egui::Key::Escape));
        let done = ui.input(|i| i.key_pressed(egui::Key::Enter));
        if typing && !cancel && !done {
            return;
        }
        self.versions.renaming = None;
        let old = project
            .track(track)
            .and_then(|t| t.take_versions.get(id))
            .map(|v| v.name.clone());
        if cancel || draft.trim().is_empty() || old.is_none_or(|old| old == draft.trim()) {
            return;
        }
        match project.rename_take_version(track, id, &draft) {
            Ok(()) => out.discrete_edited = true,
            Err(reason) => out.status = Some(reason.to_owned()),
        }
    }

    /// The tag beside the track name: which version plays, with its menu.
    /// Returns nothing to draw for a track without versions.
    pub(super) fn version_tag(
        &mut self,
        ui: &egui::Ui,
        project: &Project,
        track: &Track,
    ) -> Option<Button> {
        if track.take_versions.saved.is_empty() {
            return None;
        }
        let playing = self.versions.playing(project, track.id);
        let label = playing_label(track, playing);
        let shown = theme::fit_label(
            ui,
            label.as_deref().unwrap_or("Versions"),
            theme::typography::label(),
            74.0,
        );
        Some(
            Button::new(shown)
                .small()
                .toggled(label.is_some(), theme::role::accent(), OnStyle::Tint)
                .accessible_label(match &label {
                    Some(label) => format!("Playing version {label}"),
                    None => "Take versions".to_owned(),
                })
                .tooltip(match &label {
                    Some(label) => format!("Playing version {label}. Click to switch or save"),
                    None => "What plays now is not saved as a version".to_owned(),
                }),
        )
    }

    pub(super) fn version_tag_menu(
        &mut self,
        ui: &mut egui::Ui,
        project: &Project,
        track: &Track,
        cache: &AudioBufferCache,
        locked: bool,
    ) -> Option<VersionAction> {
        let playing = self.versions.playing(project, track.id);
        let mut action = version_menu(ui, project, track, playing, cache, locked);
        if take_rows(track) > 0 && !track.is_frozen() {
            let open = self.expanded_takes.contains(&track.id);
            if ui
                .button(if open {
                    "Hide Take Lanes"
                } else {
                    "Show Take Lanes"
                })
                .clicked()
            {
                action = Some(VersionAction::ShowTakes(!open));
                ui.close();
            }
        }
        action
    }

    pub(super) fn apply_version_action(
        &mut self,
        project: &mut Project,
        track: u64,
        action: VersionAction,
        selected_clip: &mut Option<SelectedClip>,
        out: &mut TimelineOutput,
    ) {
        let Some(row) = project.track(track) else {
            return;
        };
        let track_name = row.name.clone();
        let name_of = |project: &Project, id: u64| {
            project
                .track(track)
                .and_then(|t| t.take_versions.get(id))
                .map(|v| v.name.clone())
                .unwrap_or_default()
        };
        match action {
            VersionAction::ShowTakes(show) => {
                if show {
                    self.expanded_takes.insert(track);
                } else {
                    self.expanded_takes.remove(&track);
                }
            }
            VersionAction::Rename(id) => {
                if has_row(row) {
                    self.expanded_takes.insert(track);
                }
                self.versions.renaming = Some((track, id, name_of(project, id), false));
            }
            VersionAction::Save => {
                let name = project.next_take_version_name(track);
                out.status = Some(match project.save_take_version(track, &name) {
                    Ok(_) => {
                        out.discrete_edited = true;
                        format!("Saved what “{track_name}” plays as version {name}")
                    }
                    Err(reason) => reason.to_owned(),
                });
            }
            VersionAction::Update(id) => {
                let name = name_of(project, id);
                out.status = Some(match project.update_take_version(track, id) {
                    Ok(()) => {
                        out.discrete_edited = true;
                        format!("Saved the changes to version {name}")
                    }
                    Err(reason) => reason.to_owned(),
                });
            }
            VersionAction::Delete(id) => {
                let name = name_of(project, id);
                if project.delete_take_version(track, id) {
                    out.discrete_edited = true;
                    out.status = Some(format!("Deleted version {name}. Its takes are still here"));
                }
            }
            VersionAction::Switch(id, missing) => {
                let name = name_of(project, id);
                let unsaved = !matches!(self.versions.playing(project, track), Some((_, false)));
                let clips = |project: &Project| {
                    project
                        .track(track)
                        .map(|t| (t.audio_clips.clone(), t.clips.clone()))
                };
                let before = clips(project);
                let result = project
                    .switch_take_version(track, id, |file| missing.iter().any(|m| m == file));
                let bars = |start, end| bars(project, start, end);
                out.status = Some(match result {
                    Ok(done) => {
                        out.discrete_edited = true;
                        out.audio_clips_dirty = true;
                        out.sequence_dirty = true;
                        let mut text = format!("“{track_name}” plays version {name}");
                        for (start, end) in done.brought_back.into_iter().take(3) {
                            text +=
                                &format!("; {} had been deleted and are back", bars(start, end));
                        }
                        match done.muted {
                            0 => {}
                            1 => text += "; 1 newer clip in its place was muted",
                            n => text += &format!("; {n} newer clips in its place were muted"),
                        }
                        if let Some(kept) = done.kept {
                            text += &format!(". What you had is kept as version “{kept}”");
                        } else if unsaved && before != clips(project) {
                            text += ". Undo brings back what was playing";
                        }
                        text
                    }
                    Err(TakeVersionError::Refused(reason)) => reason.to_owned(),
                    Err(TakeVersionError::Missing(parts)) => {
                        let mut text =
                            format!("Version {name} can’t come back, so nothing changed");
                        for part in parts.iter().take(3) {
                            let bars = bars(part.start, part.end);
                            text += &match &part.reason {
                                MissingReason::File(file) => {
                                    let file = Path::new(file).file_name().map_or_else(
                                        || file.clone(),
                                        |f| f.to_string_lossy().into(),
                                    );
                                    format!("; {bars} need “{file}”, which can’t be found")
                                }
                                MissingReason::OtherTrack(other) => format!(
                                    "; the takes for {bars} are on “{other}” now, so move them back first"
                                ),
                            };
                        }
                        if parts.len() > 3 {
                            text += &format!("; and {} more", parts.len() - 3);
                        }
                        text
                    }
                });
                // The selected clip may have been one the version replaced.
                let gone = |t: u64, clip: SelectedClip| match clip {
                    SelectedClip::Audio(id) => project.audio_clip(t, id).is_none(),
                    SelectedClip::Midi(id) => project.clip(t, id).is_none(),
                };
                self.selection.retain(|&(t, clip)| !gone(t, clip));
                if selected_clip
                    .is_some_and(|clip| !project.tracks.iter().any(|t| !gone(t.id, clip)))
                {
                    *selected_clip = first_clip_on_track(project, track);
                }
            }
        }
    }
}

/// "bars 5 to 8", or "bar 5" for a part inside one bar.
fn bars(project: &Project, start: u64, end: u64) -> String {
    let meter = project.signature_map();
    let first = meter.bar_index(start) + 1;
    let last = meter.bar_index(end.saturating_sub(1).max(start)) + 1;
    if first == last {
        format!("bar {first}")
    } else {
        format!("bars {first} to {last}")
    }
}
