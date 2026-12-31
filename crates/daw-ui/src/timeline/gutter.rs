use super::*;

/// Side of a button in a one-line header, and the space after it.
const COMPACT_BUTTON: f32 = 18.0;
const COMPACT_GAP: f32 = 2.0;
/// Width of "GRP", "RET" or "FRZ" in a one-line header.
const COMPACT_LABEL: f32 = 24.0;

/// The controls a one-line header shows beside the name.
struct CompactButtons {
    label: bool,
    arm: bool,
    monitor: bool,
    solo: bool,
    automation: bool,
}

impl CompactButtons {
    fn width(&self) -> f32 {
        let buttons = 1 // Mute is always there.
            + usize::from(self.arm)
            + usize::from(self.monitor)
            + usize::from(self.solo)
            + usize::from(self.automation);
        buttons as f32 * (COMPACT_BUTTON + COMPACT_GAP)
            + if self.label {
                COMPACT_LABEL + COMPACT_GAP
            } else {
                0.0
            }
    }
}

/// How far a group member's header moves in from the group's own.
const GROUP_INDENT: f32 = 10.0;

impl TimelineView {
    pub(super) fn draw_gutter(
        &mut self,
        ui: &mut egui::Ui,
        frame: &mut TimelineFrame<'_>,
        audio_cache: &AudioBufferCache,
        gutter_width: f32,
        lane_height: f32,
    ) {
        let project = &mut *frame.project;
        let selected_track_id = &mut *frame.selected_track_id;
        let selected_clip = &mut *frame.selected_clip;
        let out = &mut *frame.out;
        let editor_focus = &mut *frame.editor_focus;
        ui.set_width(gutter_width);
        ui.spacing_mut().item_spacing.y = 0.0;

        // Recheck on selection and viewport height changes (including DPI
        // changes), without fighting ordinary manual scrolling.
        let target = selected_track_id.map(|id| (id, ui.clip_rect().height().round()));
        let reveal = self.revealed_track != target;
        self.revealed_track = target;
        let mut rows_origin = ui.cursor().left_top();
        let mut move_request: Option<(u64, usize)> = None;
        for idx in 0..project.tracks.len() {
            if self.track_hidden(project, idx) {
                continue;
            }
            let track_id = project.tracks[idx].id;
            let track_name = project.tracks[idx].name.clone();
            let auto_override = project.tracks[idx].automation_mode;
            let muted = project.tracks[idx].muted;
            let solo = project.tracks[idx].solo;
            // Silent because another track is soloed (not muted itself).
            let solo_silenced = !solo
                && !muted
                && !project.tracks[idx].is_return()
                && project.tracks.iter().any(|t| t.solo && !t.is_return())
                && !daw_core::Track::solo_audible(&project.tracks[idx], &project.tracks);
            let armed = project.tracks[idx].armed;
            let monitor = project.tracks[idx].monitor_input;
            let accepts_clips = project.tracks[idx].accepts_clips();
            let is_return = project.tracks[idx].is_return();
            let accent = crate::track_accent_color(&project.tracks[idx]);
            let is_selected = *selected_track_id == Some(track_id);
            let row_height = self.track_height(&project.tracks[idx]);
            // Small rows put the name and buttons on one line.
            let compact_rows = row_height < 50.0;

            let (row_rect, row_resp) = ui.allocate_exact_size(
                egui::vec2(gutter_width, row_height),
                egui::Sense::click_and_drag(),
            );
            if reveal && is_selected && !ui.clip_rect().contains_rect(row_rect) {
                ui.scroll_to_rect(row_rect, Some(egui::Align::Min));
            }
            if idx == 0 {
                rows_origin = row_rect.left_top();
                #[cfg(test)]
                {
                    self.last_track_header_rect = Some(row_rect);
                }
            }
            #[cfg(test)]
            self.last_track_header_rects.push((track_id, row_rect));
            self.header_drop_rects
                .push((track_id, row_rect.intersect(ui.clip_rect())));
            if row_resp.drag_started() {
                self.track_drag = Some(track_id);
            }
            row_resp.widget_info(|| {
                egui::WidgetInfo::selected(egui::Role::Button, true, is_selected, &track_name)
            });
            if row_resp.clicked() {
                *selected_track_id = Some(track_id);
                let still_valid = match *selected_clip {
                    Some(SelectedClip::Midi(cid)) => project.clip(track_id, cid).is_some(),
                    Some(SelectedClip::Audio(cid)) => project.audio_clip(track_id, cid).is_some(),
                    None => false,
                };
                if !still_valid {
                    *selected_clip = first_clip_on_track(project, track_id);
                }
                *editor_focus = EditorFocus::Timeline;
            }
            let track_count = project.tracks.len();
            if row_resp.double_clicked() {
                self.renaming = Some((track_id, track_name.clone(), false));
            }
            row_resp.context_menu(|ui| {
                // F2 renames the selected *clip* when one is selected, so name the
                // gesture that always renames the track.
                if ui
                    .add(
                        egui::Button::new(Id::RenameTrack.menu_label())
                            .shortcut_text("Double-click"),
                    )
                    .clicked()
                {
                    self.renaming = Some((track_id, track_name.clone(), false));
                    ui.close();
                }
                if ui
                    .add_enabled(
                        track_count < MAX_TRACKS,
                        crate::CommandId::DuplicateTrack.button(ui.ctx()),
                    )
                    .clicked()
                {
                    out.duplicate_track_id = Some(track_id);
                    ui.close();
                }
                if ui
                    .add(Id::SaveTrackTemplate.button(ui.ctx()))
                    .on_hover_text(
                        "Save this track's instrument, effects and mix settings \
                                                 (no clips or automation) to reuse in any project",
                    )
                    .clicked()
                {
                    out.save_template_track_id = Some(track_id);
                    ui.close();
                }
                if ui
                    .add_enabled(idx > 0, Id::MoveTrackUp.button(ui.ctx()))
                    .clicked()
                {
                    move_request = Some((track_id, idx - 1));
                    ui.close();
                }
                if ui
                    .add_enabled(idx + 1 < track_count, Id::MoveTrackDown.button(ui.ctx()))
                    .clicked()
                {
                    move_request = Some((track_id, idx + 1));
                    ui.close();
                }
                if let Some(folder) = move_to_folder_menu(ui, project, idx) {
                    project.tracks[idx].folder = folder;
                    out.discrete_edited = true;
                    ui.close();
                }
                ui.separator();
                let open: Vec<AutoParam> = self
                    .automation_lanes
                    .get(&track_id)
                    .cloned()
                    .unwrap_or_default();
                let track = &project.tracks[idx];
                let params: Vec<(AutoParam, String)> = AutoParam::all(project, track)
                    .into_iter()
                    .filter(|_| !track.is_frozen())
                    .map(|p| (p, p.title(project, track)))
                    .collect();
                for (param, title) in params {
                    if ui
                        .add(egui::Button::selectable(
                            open.contains(&param),
                            format!("Show {title} Automation"),
                        ))
                        .clicked()
                    {
                        let lanes = self.automation_lanes.entry(track_id).or_default();
                        if !lanes.contains(&param) {
                            lanes.push(param);
                        }
                        ui.close();
                    }
                }
                if ui
                    .add_enabled(!open.is_empty(), Id::HideAutomation.button(ui.ctx()))
                    .clicked()
                {
                    self.automation_lanes.remove(&track_id);
                    ui.close();
                }
                if let Some(action) = crate::track_render::track_render_menu(ui, track, track_count)
                {
                    out.track_render_action = Some(action);
                    ui.close();
                }
                ui.separator();
                ui.label(
                    egui::RichText::new("Color")
                        .size(12.0)
                        .color(theme::palette::text_muted()),
                );
                if let Some(color) = crate::color_swatches(ui, project.tracks[idx].color) {
                    project.tracks[idx].color = Some(color);
                    out.discrete_edited = true;
                    ui.close();
                }
                ui.separator();
                if ui
                    .add_enabled(
                        project.can_delete_track(track_id),
                        Id::DeleteTrack.button(ui.ctx()),
                    )
                    .on_disabled_hover_text("A project needs at least one instrument track")
                    .clicked()
                {
                    *editor_focus = EditorFocus::Timeline;
                    out.deleted_track_id = Some(track_id);
                    ui.close();
                }
            });

            let bg = if is_selected {
                theme::palette::selected_row()
            } else {
                theme::palette::well_raised()
            };
            ui.painter().rect_filled(row_rect, 2.0, bg);
            // Members of a group indent behind a thin line in the group's color.
            // Their own bar keeps their own color, the one their clips and strip have.
            let group_accent = project.tracks[idx].output_bus.and_then(|gid| {
                project
                    .tracks
                    .iter()
                    .find(|t| t.id == gid && t.is_group())
                    .map(|g| crate::track_accent_color(g))
            });
            let content_left = row_rect.left()
                + if group_accent.is_some() {
                    GROUP_INDENT
                } else {
                    0.0
                };
            if let Some(group) = group_accent {
                ui.painter().rect_filled(
                    egui::Rect::from_min_max(
                        egui::pos2(row_rect.left() + 2.0, row_rect.top()),
                        egui::pos2(row_rect.left() + 4.0, row_rect.bottom()),
                    ),
                    0.0,
                    group,
                );
            }
            ui.painter().rect_filled(
                egui::Rect::from_min_max(
                    egui::pos2(content_left, row_rect.top()),
                    egui::pos2(content_left + 4.0, row_rect.bottom()),
                ),
                1.0,
                accent,
            );
            ui.painter().rect_stroke(
                row_rect,
                2.0,
                egui::Stroke::new(
                    1.0,
                    if is_selected {
                        accent
                    } else {
                        theme::palette::strip_border()
                    },
                ),
                egui::StrokeKind::Inside,
            );
            let level = self.track_levels.get(&track_id).copied().unwrap_or(0.0);
            crate::mixer::paint_zoned_level(
                ui.painter(),
                egui::Rect::from_min_max(
                    egui::pos2(row_rect.right() - 8.0, row_rect.top() + 6.0),
                    egui::pos2(row_rect.right() - 5.0, row_rect.bottom() - 6.0),
                ),
                level,
                true,
            );

            let inner_rect = egui::Rect::from_min_max(
                egui::pos2(content_left + 8.0, row_rect.top() + 4.0),
                egui::pos2(row_rect.right() - 12.0, row_rect.bottom() - 4.0),
            );
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner_rect));
            let shown = self.automation_lanes.contains_key(&track_id);
            let reading = {
                let track = &project.tracks[idx];
                track.volume_automation.is_active()
                    || track.pan_automation.is_active()
                    || track.send_automation.iter().any(|s| s.lane.is_active())
                    || track.param_automation.iter().any(|p| p.lane.is_active())
            };
            // What a one-line row keeps: monitoring and automation only while
            // they are in play. The inspector and right-click menu have both.
            let compact = CompactButtons {
                label: !accepts_clips,
                arm: accepts_clips,
                monitor: accepts_clips && (armed || !monitor),
                solo: !is_return,
                automation: shown || reading,
            };
            let editing_name = self
                .renaming
                .as_ref()
                .is_some_and(|(id, _, _)| *id == track_id);
            let header_body = |ui: &mut egui::Ui| {
                ui.spacing_mut().item_spacing = egui::vec2(3.0, 2.0);
                ui.horizontal(|ui| {
                    if compact_rows {
                        // One line: the name takes what the buttons leave, so
                        // Mute and Solo line up from row to row. A name being typed
                        // gets the buttons' room too.
                        let name = if editing_name {
                            inner_rect.width()
                        } else {
                            (inner_rect.width() - compact.width() - 3.0).max(24.0)
                        };
                        ui.set_min_width(name);
                        ui.set_max_width(name);
                    }
                    if editing_name && let Some((_, draft, focused)) = self.renaming.as_mut() {
                        let response = ui.add(
                            egui::TextEdit::singleline(draft)
                                .desired_width(ui.available_width() - 4.0)
                                .hint_text("Track name"),
                        );
                        let cancel = ui.input(|i| i.key_pressed(egui::Key::Escape));
                        if !*focused {
                            response.request_focus();
                            *focused = true;
                        } else if response.lost_focus() || !response.has_focus() || cancel {
                            let name = draft.trim().to_owned();
                            if !cancel && !name.is_empty() && name != track_name {
                                out.status = Some(format!("Renamed “{track_name}” to “{name}”"));
                                project.tracks[idx].name = name;
                                out.discrete_edited = true;
                            }
                            self.renaming = None;
                        }
                        return;
                    }
                    if project.tracks[idx].is_group()
                        && project
                            .tracks
                            .iter()
                            .any(|t| t.output_bus == Some(track_id))
                    {
                        let collapsed = self.collapsed_groups.contains(&track_id);
                        if ui
                            .add(
                                Button::icon(if collapsed {
                                    Icon::ChevronRight
                                } else {
                                    Icon::ChevronDown
                                })
                                .small()
                                .tooltip(if collapsed {
                                    "Expand group members"
                                } else {
                                    "Collapse group members"
                                }),
                            )
                            .clicked()
                        {
                            if collapsed {
                                self.collapsed_groups.remove(&track_id);
                            } else {
                                self.collapsed_groups.insert(track_id);
                            }
                        }
                    }
                    if let Some(mode) = auto_override {
                        // Per-track write-mode override (toolbar is global).
                        let text = crate::auto_write::automation_mode_label(mode);
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(&text[..1])
                                    .size(10.5)
                                    .strong()
                                    .color(role::AUTO_PARAM),
                            )
                            .selectable(false),
                        )
                        .on_hover_text(format!(
                            "Automation {text} on this track (overrides the toolbar mode; \
                             change it in the Inspector)"
                        ));
                    }
                    let version_tag = (!compact_rows)
                        .then(|| self.version_tag(ui, project, &project.tracks[idx]))
                        .flatten();
                    if let Some(tag) = &version_tag {
                        let name = ui.available_width() - tag.width(ui) - 5.0;
                        ui.set_max_width(ui.min_rect().width() + name.max(24.0));
                    }
                    ui.add(
                        egui::Label::new(egui::RichText::new(&track_name).strong().color(
                            if muted || solo_silenced {
                                theme::palette::text_faint()
                            } else {
                                theme::palette::text_bright()
                            },
                        ))
                        .selectable(false)
                        .truncate(),
                    )
                    .on_hover_text(format!(
                        "{}{} · right-click for track options",
                        if solo_silenced {
                            "Silent: another track is soloed\n"
                        } else {
                            ""
                        },
                        Id::RenameTrack.hint(ui.ctx(), "Double-click to rename")
                    ));
                    if let Some(tag) = version_tag {
                        let (_, chosen) = theme::menu_button(ui, tag, |ui| {
                            self.version_tag_menu(
                                ui,
                                project,
                                &project.tracks[idx],
                                audio_cache,
                                frame.section_time_locked,
                            )
                        });
                        if let Some(action) = chosen.flatten() {
                            frame.actions.push(ClipAction::Version(track_id, action));
                        }
                    }
                    // No hover-only delete ×: track deletion
                    // lives in the header context menu, keeping
                    // headers stable under pointer movement.
                });
                if compact_rows && editing_name {
                    return;
                }
                ui.horizontal(|ui| {
                                            // Five buttons fit even the narrowest track list.
                                            let narrow = gutter_width < 186.0;
                                            // A group member's row is narrower by its indent.
                                            let tight = narrow || group_accent.is_some();
                                            let tight_button = ((inner_rect.width() - if narrow { 14.0 } else { 24.0 }) / 5.0)
                                                .floor()
                                                .clamp(18.0, if narrow { 22.0 } else { 26.0 });
                                            ui.spacing_mut().item_spacing.x = if compact_rows || narrow { 2.0 } else { 4.0 };
                                            let toggle = |text: &str, on: bool, color, style, tip: &str| {
                                                // R / In / A read as icons; M and S stay letters (the DAW convention).
                                                let btn = match text {
                                                    "R" => Button::icon(Icon::Record),
                                                    "In" => Button::icon(theme::monitor_look(on, armed).0),
                                                    "A" => Button::icon(Icon::Automation),
                                                    _ => Button::new(text),
                                                }
                                                    .min_width(if compact_rows { COMPACT_BUTTON } else { 26.0 })
                                                    .toggled(on, color, style)
                                                    .accessible_label(tip)
                                                    .tooltip(tip);
                                                let btn = if compact_rows { btn.fixed_width(COMPACT_BUTTON) } else if tight { btn.fixed_width(tight_button) } else { btn };
                                                if compact_rows { btn.small() } else { btn }
                                            };
                                            if !accepts_clips {
                                                let (label, tip, color) = if is_return {
                                                    (
                                                        if compact_rows { "RET" } else { "RETURN" },
                                                        "Return track: fed by other tracks' sends",
                                                        theme::role::MONITOR,
                                                    )
                                                } else if project.tracks[idx].is_group() {
                                                    (
                                                        if compact_rows { "GRP" } else { "GROUP" },
                                                        "Group bus: sums its member tracks",
                                                        theme::role::accent(),
                                                    )
                                                } else {
                                                    (
                                                        if compact_rows { "FRZ" } else { "FROZEN" },
                                                        "Frozen track: plays its rendered audio; unfreeze to edit",
                                                        theme::palette::text_muted(),
                                                    )
                                                };
                                                let text = egui::Label::new(egui::RichText::new(label).size(10.5).color(color));
                                                if compact_rows {
                                                    ui.add_sized([COMPACT_LABEL, COMPACT_BUTTON], text)
                                                } else {
                                                    ui.add(text)
                                                }
                                                .on_hover_text(tip);
                                            } else {
                                            if ui
                                                .add(toggle(
                                                    "R",
                                                    armed,
                                                    role::RECORD,
                                                    OnStyle::Solid,
                                                    "Arm this track to record its selected MIDI or audio input",
                                                ))
                                                .clicked()
                                            {
                                                let alt = ui.input(|i| i.modifiers.alt);
                                                if alt {
                                                    crate::recording::set_track_armed_exclusive(
                                                        project, track_id, !armed,
                                                    );
                                                } else {
                                                    crate::recording::set_track_armed(
                                                        project, track_id, !armed,
                                                    );
                                                }
                                                out.discrete_edited = true;
                                            }
                                            if (!compact_rows || compact.monitor) && ui
                                                .add(toggle(
                                                    "In",
                                                    monitor,
                                                    role::MONITOR,
                                                    theme::monitor_look(monitor, armed).1,
                                                    "Hear this armed track. For audio, enable Monitor input in Recording options.",
                                                ))
                                                .clicked()
                                            {
                                                project.tracks[idx].monitor_input = !monitor;
                                                out.discrete_edited = true;
                                            }
                                            }
                                            if !compact_rows { ui.add_space(4.0); }
                                            // On one line Mute and Solo come last, where they line up.
                                            for automation in [compact_rows, !compact_rows] {
                                            if automation {
                                            if compact_rows && !compact.automation { continue; }
                                            let a_tip = if reading {
                                                "Automation (in use): show or hide the automation lane"
                                            } else {
                                                "Automation: draw volume, pan, or plug-in parameter changes over this track's lane"
                                            };
                                            if ui
                                                .add(toggle("A", shown || reading, AutoParam::Volume.color(), if shown { OnStyle::Solid } else { OnStyle::Tint }, a_tip))
                                                .clicked()
                                            {
                                                if shown {
                                                    self.automation_lanes.remove(&track_id);
                                                } else {
                                                    self.automation_lanes
                                                        .insert(track_id, vec![AutoParam::Volume]);
                                                }
                                            }
                                            } else {
                                            if ui
                                                .add(toggle("M", muted, role::MUTE, OnStyle::Solid, "Mute · Alt-click: unmute all"))
                                                .clicked()
                                            {
                                                let alt = ui.input(|i| i.modifiers.alt);
                                                out.commands.extend(crate::click_mute(project, track_id, alt));
                                                out.discrete_edited = true;
                                            }
                                            // Returns are not soloable: they follow the tracks feeding them.
                                            if !is_return && ui
                                                .add(toggle("S", solo, role::SOLO, OnStyle::Solid, "Solo · Alt-click: solo only this track"))
                                                .clicked()
                                            {
                                                let alt = ui.input(|i| i.modifiers.alt);
                                                out.commands.extend(crate::click_solo(project, track_id, alt));
                                                out.discrete_edited = true;
                                            }
                                            }
                                            }
                                        });
            };
            if compact_rows {
                child.horizontal(header_body);
            } else {
                child.vertical(header_body);
            }
            self.row_resize_handle(ui, project, idx, row_rect, out);
            // Automation sub-headers aligned with the sub-lane rows.
            if !project.tracks[idx].is_frozen() {
                let lane_params: Vec<AutoParam> = self
                    .automation_lanes
                    .get(&track_id)
                    .cloned()
                    .unwrap_or_default();
                for (lane_pos, param) in lane_params.iter().enumerate() {
                    let param = *param;
                    let (rect, _) = ui.allocate_exact_size(
                        egui::vec2(gutter_width, AUTO_LANE_HEIGHT),
                        egui::Sense::hover(),
                    );
                    ui.painter()
                        .rect_filled(rect, 2.0, theme::palette::lane_header());
                    ui.painter().rect_filled(
                        rect.with_max_x(rect.left() + 3.0),
                        2.0,
                        param.color(),
                    );
                    // Render inside the rect allocated above;
                    // allocating again would consume a second
                    // AUTO_LANE_HEIGHT and misalign every row.
                    let mut lane_ui = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(rect.with_min_x(rect.left() + 6.0))
                            .layout(egui::Layout::left_to_right(egui::Align::Center)),
                    );
                    lane_ui.horizontal(|ui| {
                                                    ui.spacing_mut().item_spacing.x = 3.0;
                                                    let title = param.title(project, &project.tracks[idx]);
                                                    let mut chosen: Option<AutoParam> = None;
                                                    theme::Dropdown::new(
                                                        format!("auto_lane_{track_id}_{lane_pos}"),
                                                        title,
                                                    )
                                                    .small()
                                                    .width(74.0)
                                                    .accessible_label(format!("{} automation", param.title(project, &project.tracks[idx])))
                                                    .tooltip("Automation parameter for this lane")
                                                    .show(ui, |ui| {
                                                        for option in
                                                            AutoParam::all(project, &project.tracks[idx])
                                                        {
                                                            if option != param
                                                                && lane_params.contains(&option)
                                                            {
                                                                continue;
                                                            }
                                                            if ui
                                                                .selectable_label(
                                                                    option == param,
                                                                    option
                                                                        .title(project, &project.tracks[idx]),
                                                                )
                                                                .clicked()
                                                            {
                                                                chosen = Some(option);
                                                                ui.close();
                                                            }
                                                        }
                                                    });
                                                    if let Some(next_param) = chosen
                                                        && let Some(params) = self
                                                            .automation_lanes
                                                            .get_mut(&track_id)
                                                        && let Some(slot) =
                                                            params.iter_mut().find(|p| **p == param)
                                                    {
                                                        *slot = next_param;
                                                    }
                                                    let enabled =
                                                        param.lane(&project.tracks[idx]).enabled;
                                                    if ui
                                                        .add(
                                                            Button::new(if enabled {
                                                                "Read"
                                                            } else {
                                                                "Off"
                                                            })
                                                            .small()
                                                            .toggled(
                                                                enabled,
                                                                role::accent(),
                                                                OnStyle::Tint,
                                                            ).accessible_label("Read automation")
                                                            .tooltip(
                                                                "Read: the lane drives the track · Off: the fader / knob does",
                                                            ),
                                                        )
                                                        .clicked()
                                                    {
                                                        let lane =
                                                            param.lane_mut(&mut project.tracks[idx]);
                                                        lane.enabled = !lane.enabled;
                                                        out.sequence_dirty = true;
                                                        out.discrete_edited = true;
                                                    }
                                                    if ui
                                                        .add(
                                                            Button::icon(Icon::Plus)
                                                                .small()
                                                                .kind(Kind::Ghost)
                                                                .tooltip("Add automation lane"),
                                                        )
                                                        .clicked()
                                                        && let Some(next_param) =
                                                            AutoParam::all(project, &project.tracks[idx])
                                                                .into_iter()
                                                                .find(|p| !lane_params.contains(p))
                                                    {
                                                        self.automation_lanes
                                                            .entry(track_id)
                                                            .or_default()
                                                            .push(next_param);
                                                    }
                                                    if ui
                                                        .add(
                                                            Button::icon(Icon::Close)
                                                                .small()
                                                                .kind(Kind::Ghost)
                                                                .tooltip("Close this automation lane"),
                                                        )
                                                        .clicked()
                                                    {
                                                        self.close_auto_lane(track_id, param);
                                                    }
                                            });
                }
            }
            // Take-lane sub-headers aligned with the take rows.
            if !project.tracks[idx].is_frozen() && self.expanded_takes.contains(&track_id) {
                let take_count = project.tracks[idx]
                    .clips
                    .iter()
                    .map(|c| c.takes.len())
                    .chain(
                        project.tracks[idx]
                            .audio_clips
                            .iter()
                            .map(|c| c.takes.len()),
                    )
                    .max()
                    .unwrap_or(0);
                if versions::has_row(&project.tracks[idx]) {
                    self.version_gutter_row(ui, project, &project.tracks[idx], gutter_width);
                }
                if take_count > 1 {
                    for take_idx in 0..take_count {
                        let (rect, _) = ui.allocate_exact_size(
                            egui::vec2(gutter_width, TAKE_LANE_HEIGHT),
                            egui::Sense::hover(),
                        );
                        ui.painter()
                            .rect_filled(rect, 2.0, theme::palette::lane_header());
                        let mut lane_ui = ui.new_child(
                            egui::UiBuilder::new()
                                .max_rect(rect.shrink2(egui::vec2(8.0, 0.0)))
                                .layout(egui::Layout::left_to_right(egui::Align::Center)),
                        );
                        lane_ui.spacing_mut().item_spacing.x = 6.0;
                        lane_ui.label(
                            egui::RichText::new(format!("Take {}", take_idx + 1))
                                .small()
                                .color(theme::palette::text_muted()),
                        );
                        lane_ui.label(
                            egui::RichText::new("drag to comp")
                                .small()
                                .color(theme::palette::text_faint()),
                        );
                    }
                }
            }
        }

        if let Some(drag_id) = self.track_drag {
            let from = project.tracks.iter().position(|t| t.id == drag_id);
            match (from, ui.ctx().pointer_latest_pos()) {
                (Some(from), Some(pos)) => {
                    let count = project.tracks.len();
                    // Cumulative row starts (sub-lanes add height).
                    let mut starts = Vec::with_capacity(count + 1);
                    let mut acc = rows_origin.y;
                    for (t_idx, t) in project.tracks.iter().enumerate() {
                        starts.push(acc);
                        if self.track_hidden(project, t_idx) {
                            continue;
                        }
                        let extra = if t.is_frozen() {
                            0.0
                        } else {
                            AUTO_LANE_HEIGHT
                                * self.automation_lanes.get(&t.id).map_or(0, Vec::len) as f32
                                + self.take_lanes_height(t)
                        };
                        acc += self.track_height(t) + extra;
                    }
                    starts.push(acc);
                    let slot = starts
                        .iter()
                        .position(|&y| pos.y < y)
                        .map_or(count, |i| i.saturating_sub(1))
                        .min(count);
                    ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                    if slot != from && slot != from + 1 {
                        ui.painter().hline(
                            rows_origin.x..=rows_origin.x + gutter_width,
                            starts[slot],
                            egui::Stroke::new(2.0, role::accent()),
                        );
                    }
                    if !ui.input(|i| i.pointer.primary_down()) {
                        self.track_drag = None;
                        move_request = Some((drag_id, if slot > from { slot - 1 } else { slot }));
                    }
                }
                _ => self.track_drag = None,
            }
        }
        if let Some((id, to)) = move_request
            && project.move_track(id, to)
        {
            out.discrete_edited = true;
        }

        if self.show_master_automation {
            let (header_rect, _) =
                ui.allocate_exact_size(egui::vec2(gutter_width, lane_height), egui::Sense::hover());
            ui.painter()
                .rect_filled(header_rect, 0.0, theme::palette::header());
            ui.painter().text(
                header_rect.left_center() + egui::vec2(8.0, 0.0),
                egui::Align2::LEFT_CENTER,
                "MASTER",
                egui::FontId::proportional(12.0),
                theme::palette::text(),
            );
            let master_lanes = self.master_auto_lanes.clone();
            for (lane_pos, param) in master_lanes.iter().enumerate() {
                let param = *param;
                let (rect, _) = ui.allocate_exact_size(
                    egui::vec2(gutter_width, AUTO_LANE_HEIGHT),
                    egui::Sense::hover(),
                );
                ui.painter()
                    .rect_filled(rect, 2.0, theme::palette::master_lane_header());
                ui.painter()
                    .rect_filled(rect.with_max_x(rect.left() + 3.0), 2.0, param.color());
                let mut lane_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(rect.with_min_x(rect.left() + 6.0))
                        .layout(egui::Layout::left_to_right(egui::Align::Center)),
                );
                lane_ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 3.0;
                    let title = lane_title(project, LaneTarget::Master, param);
                    let mut chosen: Option<AutoParam> = None;
                    theme::Dropdown::new(format!("master_auto_lane_{lane_pos}"), title)
                        .small()
                        .width(96.0)
                        .accessible_label(format!(
                            "{} automation",
                            lane_title(project, LaneTarget::Master, param)
                        ))
                        .tooltip("Master automation parameter for this lane")
                        .show(ui, |ui| {
                            for option in target_all(project, LaneTarget::Master) {
                                if option != param && master_lanes.contains(&option) {
                                    continue;
                                }
                                if ui
                                    .selectable_label(
                                        option == param,
                                        lane_title(project, LaneTarget::Master, option),
                                    )
                                    .clicked()
                                {
                                    chosen = Some(option);
                                    ui.close();
                                }
                            }
                        });
                    if let Some(next) = chosen
                        && let Some(slot) = self.master_auto_lanes.iter_mut().find(|p| **p == param)
                    {
                        *slot = next;
                    }
                    let enabled = lane_ref(project, LaneTarget::Master, param)
                        .is_some_and(|lane| lane.enabled);
                    if ui
                        .add(
                            Button::new(if enabled { "Read" } else { "Off" })
                                .small()
                                .toggled(enabled, role::accent(), OnStyle::Tint)
                                .accessible_label("Read automation")
                                .tooltip(
                                    "Read: the lane drives the master · Off: the fader / knob does",
                                ),
                        )
                        .clicked()
                        && let Some(lane) = lane_mut(project, LaneTarget::Master, param)
                    {
                        lane.enabled = !lane.enabled;
                        out.sequence_dirty = true;
                        out.discrete_edited = true;
                    }
                    if ui
                        .add(
                            Button::icon(Icon::Close)
                                .small()
                                .kind(Kind::Ghost)
                                .tooltip("Close this master automation lane"),
                        )
                        .clicked()
                    {
                        self.close_target_lane(LaneTarget::Master, param);
                    }
                });
            }
        }

        if project.tracks.len() < MAX_TRACKS {
            ui.add_space(4.0);
            let (rect, resp) =
                ui.allocate_exact_size(egui::vec2(gutter_width, 26.0), egui::Sense::click());
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Add Track"));
            self.add_track_drop_rect = Some(rect.intersect(ui.clip_rect()));
            let resp = resp.on_hover_text(crate::CommandId::AddTrack.hint(ui.ctx(), "Add a track"));
            let hovered = resp.hovered();
            let painter = ui.painter();
            if hovered {
                painter.rect_filled(rect, 5.0, theme::palette::bg3());
            }
            painter.rect_stroke(
                rect,
                5.0,
                egui::Stroke::new(
                    1.0,
                    if hovered {
                        theme::palette::BORDER_STRONG
                    } else {
                        theme::palette::BORDER
                    },
                ),
                egui::StrokeKind::Inside,
            );
            let ink = if hovered {
                theme::palette::text()
            } else {
                theme::palette::text_muted()
            };
            theme::paint_add_label(painter, rect, "Add Track", ink);
            if resp.clicked() {
                add_track(project, out, selected_track_id, selected_clip, editor_focus);
            }
        }
    }
}

/// Normalizes a typed folder path: trims each `/` level and drops empty ones.
pub(crate) fn normalize_folder(path: &str) -> String {
    path.split('/')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("/")
}

/// "Move to Folder" submenu for the track at `idx`: the project's existing
/// folders, a field for a new one, and "Remove from Folder". Returns the
/// chosen folder path ("" removes it).
fn move_to_folder_menu(ui: &mut egui::Ui, project: &Project, idx: usize) -> Option<String> {
    let current = project.tracks[idx].folder.clone();
    let mut folders: Vec<&str> = project
        .tracks
        .iter()
        .map(|t| t.folder.as_str())
        .filter(|f| !f.is_empty())
        .collect();
    folders.sort_unstable();
    folders.dedup();
    let mut chosen = None;
    ui.menu_button("Move to Folder", |ui| {
        for folder in &folders {
            if ui
                .add(egui::Button::selectable(
                    current == *folder,
                    folder.replace('/', " / "),
                ))
                .clicked()
                && current != *folder
            {
                chosen = Some((*folder).to_owned());
            }
        }
        if !folders.is_empty() {
            ui.separator();
        }
        let id = ui.scope_id().with("new_folder");
        let mut text: String = ui.data(|d| d.get_temp(id)).unwrap_or_default();
        let field = ui.add(
            egui::TextEdit::singleline(&mut text)
                .hint_text("New folder, e.g. Drums / Room")
                .char_limit(96)
                .desired_width(200.0),
        );
        let entered = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let path = normalize_folder(&text);
        if ui
            .add_enabled(!path.is_empty(), egui::Button::new("Create and Move"))
            .clicked()
            || (entered && !path.is_empty())
        {
            chosen = Some(path);
            text.clear();
        }
        ui.data_mut(|d| d.insert_temp(id, text));
        ui.separator();
        if ui
            .add_enabled(!current.is_empty(), egui::Button::new("Remove from Folder"))
            .clicked()
        {
            chosen = Some(String::new());
        }
    });
    chosen
}

impl TimelineView {
    /// The bottom edge of a track header: drag to resize that track's row,
    /// Alt-drag to resize every track, double-click to return to the default
    /// size. One undo step per drag.
    fn row_resize_handle(
        &mut self,
        ui: &mut egui::Ui,
        project: &mut Project,
        idx: usize,
        row_rect: egui::Rect,
        out: &mut TimelineOutput,
    ) {
        let track_id = project.tracks[idx].id;
        let handle = egui::Rect::from_min_max(
            egui::pos2(row_rect.left(), row_rect.bottom() - 4.0),
            row_rect.right_bottom(),
        );
        let resp = ui
            .interact(
                handle,
                ui.scope_id().with(("row_resize", track_id)),
                egui::Sense::click_and_drag(),
            )
            .on_hover_text(
                "Drag to resize this track · Alt-drag resizes every track · double-click resets",
            );
        resp.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::Role::Splitter,
                true,
                format!("Resize {}", project.tracks[idx].name),
            )
        });
        let active =
            resp.hovered() || resp.dragged() || self.height_drag.is_some_and(|d| d.0 == track_id);
        if active {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
            ui.painter().hline(
                handle.x_range(),
                row_rect.bottom() - 1.0,
                egui::Stroke::new(2.0, role::accent()),
            );
        }
        if resp.double_clicked() {
            let all = ui.input(|i| i.modifiers.alt);
            let mut changed = false;
            for (i, track) in project.tracks.iter_mut().enumerate() {
                if (all || i == idx) && track.lane_height.is_some() {
                    track.lane_height = None;
                    changed = true;
                }
            }
            self.height_drag = None;
            out.discrete_edited |= changed;
            return;
        }
        if resp.drag_started() {
            self.height_drag = Some((track_id, row_rect.height()));
        }
        let Some((drag_id, start_height)) = self.height_drag else {
            return;
        };
        if drag_id != track_id {
            return;
        }
        if resp.dragged() {
            let delta = ui.input(|i| {
                i.pointer
                    .press_origin()
                    .zip(i.pointer.latest_pos())
                    .map_or(0.0, |(from, to)| to.y - from.y)
            });
            let height = (start_height + delta)
                .round()
                .clamp(daw_core::MIN_LANE_HEIGHT, daw_core::MAX_LANE_HEIGHT);
            let all = ui.input(|i| i.modifiers.alt);
            for (i, track) in project.tracks.iter_mut().enumerate() {
                if (all || i == idx) && track.lane_height != Some(height) {
                    track.lane_height = Some(height);
                }
            }
            out.gesture_active = true;
        }
        if resp.drag_stopped() {
            self.height_drag = None;
            out.discrete_edited = true;
        }
    }
}
