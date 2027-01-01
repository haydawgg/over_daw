use super::*;

impl TimelineView {
    /// Renders the arrangement toolbar, pinned ruler, track gutter, and scrollable clip canvas.
    #[allow(clippy::too_many_arguments)]
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        project: &mut Project,
        audio_cache: &AudioBufferCache,
        selected_track_id: &mut Option<u64>,
        selected_clip: &mut Option<SelectedClip>,
        editor_focus: &mut EditorFocus,
        playhead_tick: u64,
        total_display_bars: u32,
        recording: Option<&crate::recording::RecordingState>,
        command: Option<Id>,
    ) -> TimelineOutput {
        let mut out = TimelineOutput::default();
        let recording_preview = recording.and_then(|state| state.session.as_ref());
        // A take owns its position from count-in/pre-roll until the last file lands.
        let section_time_locked =
            recording.is_some_and(crate::recording::RecordingState::timing_locked);
        let pane_top = ui.cursor().top();
        let meter = project.signature_map();
        let tempo = project.tempo_map();
        let ticks_per_beat = project.transport.time_signature.ticks_per_beat().max(1);
        self.apply_wheel_zoom(ui, ticks_per_beat);
        self.step_zoom_glide(ui, ticks_per_beat);
        self.sync_selection(project, *selected_track_id, *selected_clip);
        self.automation_lanes.retain(|id, params| {
            let Some(track) = project.track(*id) else {
                return false;
            };
            params.retain(|param| param.exists(project, track));
            !params.is_empty()
        });
        if self.auto_drag.is_some_and(|d| {
            !self
                .automation_lanes
                .get(&d.track_id)
                .is_some_and(|params| params.contains(&d.param))
        }) {
            self.auto_drag = None;
        }
        let mut actions: Vec<ClipAction> = Vec::new();

        let release = ui.input(|input| input.pointer.primary_released());
        if !release && !ui.input(|i| i.pointer.primary_down()) {
            self.drag = TimelineDrag::None;
            self.auto_drag = None;
            self.section_drag = None;
            self.last_ruler_seek = None;
        }
        self.file_drop_target = None;
        self.file_drop_new_track_tick = None;
        self.hover_hint = None;

        // Toolbar row: one creation menu, edit settings, view controls, then the
        // selection menu. Automation settings live in the transport's Auto menu.
        let view_width = ui.available_width();
        let fit_starter = self.fit_starter && view_width > 200. && !ui.is_sizing_pass();
        let song_beats =
            meter.bar_tick(u64::from(total_display_bars.max(1))) as f32 / ticks_per_beat as f32;
        let fit_width = view_width - (view_width * 0.22).clamp(144., 190.) - 6.;
        let song_zoom = (fit_width / song_beats).clamp(0.01, 160.);
        if fit_starter {
            self.fit_starter = false;
            self.zoom_glide = None;
            self.pixels_per_beat = (song_zoom * 0.97).max(0.01);
            self.pending_scroll_tick = Some(0);
        }
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            // With the browser and inspector both open on a small screen, zoom
            // and Follow move into the options menu, then the heading goes.
            let tight = ui.available_width() < 660.0;
            let gap = |ui: &mut egui::Ui| {
                if !tight {
                    ui.add_space(8.0);
                    theme::divider_v(ui, 16.0);
                    ui.add_space(8.0);
                }
            };
            if ui.available_width() >= 500.0
                && theme::editor_heading(ui, "Arrangement", *editor_focus == EditorFocus::Timeline)
                .clicked()
            {
                *editor_focus = EditorFocus::Timeline;
            }
            if !tight {
                ui.add_space(8.0);
            }

            let can_add_track = project.tracks.len() < MAX_TRACKS;
            let can_add_clip = selected_track_id
                .and_then(|id| project.track(id))
                .is_some_and(|track| track.accepts_clips() && !track.is_frozen());
            // Ctrl+T works from any pane; the piano keys ignore Ctrl chords.
            let add_track_shortcut = can_add_track
                && crate::modal_focus::shortcuts_allowed(ui.ctx())
                && Id::AddTrack.consume(ui.ctx());
            let mut add_track_clicked = false;
            let mut add_clip_clicked = false;
            let performing = self.performing;
            let add_button = (!performing).then(|| theme::menu_button(
                ui,
                Button::new("Add")
                    .with_icon(Icon::Plus)
                    .small()
                    .tooltip("Add a track, clip, step pattern, or audio file"),
                |ui| {
                    ui.set_min_width(240.0);
                    if ui
                        .add_enabled(
                            can_add_track,
                            egui::Button::new("Track")
                                .shortcut_text(Id::AddTrack.shortcut(ui.ctx())),
                        )
                        .on_disabled_hover_text(format!("Maximum {MAX_TRACKS} tracks reached"))
                        .clicked()
                    {
                        add_track_clicked = true;
                        ui.close();
                    }
                    if ui
                        .add_enabled(
                            can_add_track,
                            egui::Button::new("Audio Track")
                                .shortcut_text(Id::AddAudioTrack.shortcut(ui.ctx())),
                        )
                        .on_hover_text("Add a track that records from your audio input")
                        .on_disabled_hover_text(format!("Maximum {MAX_TRACKS} tracks reached"))
                        .clicked()
                    {
                        out.new_audio_track = true;
                        ui.close();
                    }
                    if ui
                        .add_enabled(can_add_track, egui::Button::new("Drum Track"))
                        .on_hover_text("Add a Drums track with a step pattern ready to program")
                        .on_disabled_hover_text(format!("Maximum {MAX_TRACKS} tracks reached"))
                        .clicked()
                    {
                        out.new_drum_track = true;
                        ui.close();
                    }
                    ui.add_enabled_ui(can_add_track, |ui| {
                        ui.menu_button("Track from Template", |ui| {
                            ui.set_min_width(200.0);
                            if self.track_templates.is_empty() {
                                ui.label(
                                    egui::RichText::new(
                                        "No templates yet. Right-click a track header and \
                                         choose “Save as Track Template”.",
                                    )
                                    .color(theme::palette::text_muted()),
                                );
                            }
                            for template in &self.track_templates {
                                if ui.button(&template.name).clicked() {
                                    out.add_template = Some(template.path.clone());
                                    ui.close();
                                }
                            }
                        });
                    });
                    ui.separator();
                    if ui
                        .add_enabled(can_add_clip, egui::Button::new("MIDI Clip"))
                        .on_hover_text(
                            "Create a MIDI clip at the playhead (or double-click a lane). \
                             At the loop start it fills the loop.",
                        )
                        .on_disabled_hover_text("Select an unfrozen instrument or audio track")
                        .clicked()
                    {
                        add_clip_clicked = true;
                        ui.close();
                    }
                    if ui
                        .add_enabled(self.can_add_pattern, egui::Button::new("Step Pattern"))
                        .on_hover_text(
                            "Create a step pattern on this drum instrument or a new Drums track",
                        )
                        .clicked()
                    {
                        out.new_pattern = true;
                        ui.close();
                    }
                    if ui
                        .add_enabled(
                            can_add_clip,
                            egui::Button::new("Audio File…"),
                        )
                        .on_hover_text(
                            "Import a WAV, FLAC, MP3, or OGG file onto the selected track",
                        )
                        .on_disabled_hover_text("Select an unfrozen instrument or audio track")
                        .clicked()
                    {
                        *editor_focus = EditorFocus::Timeline;
                        out.open_audio_import_modal = true;
                        ui.close();
                    }
                },
            ).0);
            if add_button.is_some_and(|button| button.clicked()) {
                // Pick up templates saved since the menu last opened.
                out.refresh_templates = true;
            }
            if add_track_clicked || add_track_shortcut {
                add_track(
                    project,
                    &mut out,
                    selected_track_id,
                    selected_clip,
                    editor_focus,
                );
            }
            if add_clip_clicked && let Some(tid) = *selected_track_id {
                let start_tick = meter.floor(playhead_tick, self.snap);
                let len = project.new_clip_length(
                    start_tick,
                    meter.shift_bars(start_tick, 2).saturating_sub(start_tick),
                );
                let clip_count = project.track(tid).map_or(0, |t| t.clips.len());
                if let Some(cid) =
                    project.add_clip(tid, format!("Clip {}", clip_count + 1), start_tick, len)
                {
                    *selected_clip = Some(SelectedClip::Midi(cid));
                    *editor_focus = EditorFocus::PianoRoll;
                    out.sequence_dirty = true;
                    out.discrete_edited = true;
                }
            }

            if !performing {
            gap(ui);
            theme::Dropdown::new(
                "arrangement_snap",
                match self.snap {
                    GridDivision::Bar => "Snap: Bar",
                    GridDivision::Beat => "Snap: Beat",
                    _ => "Snap: Off",
                },
            )
            .small()
            .width(96.0)
            .tooltip("Snap edits to the grid")
            .show(ui, |ui| {
                for (div, label) in [
                    (GridDivision::Bar, "Bar"),
                    (GridDivision::Beat, "Beat"),
                    (GridDivision::Off, "Off"),
                ] {
                    if ui.selectable_value(&mut self.snap, div, label).clicked() {
                        ui.close();
                    }
                }
            });
            ui.add_space(6.0);
            let mut mode = self.edit_mode;
            if theme::segmented_with_tips(
                ui,
                "arrangement_edit_mode",
                &mut mode,
                &[(EditMode::Clips, "Clips"), (EditMode::Range, "Range")],
                &[
                    "Clips: drag clips to move them, or drag empty space to select clips",
                    "Range: drag across tracks to select a span of time to clear, cut, copy, duplicate or loop",
                ],
                theme::Size::Small,
            ) {
                self.set_edit_mode(mode);
            }
            }

            gap(ui);
            let mut zoom = 1.0_f32;
            let mut fit = false;
            if !tight {
            if ui
                .add(
                    Button::icon(Icon::Minus)
                        .small()
                        .kind(Kind::Ghost)
                        .accessible_label("Zoom out")
                        .tooltip("Zoom out (Ctrl+scroll)"),
                )
                .clicked()
            {
                zoom = 1.0 / 1.25;
            }
            if ui
                .add(
                    Button::icon(Icon::Plus)
                        .small()
                        .kind(Kind::Ghost)
                        .accessible_label("Zoom in")
                        .tooltip("Zoom in (Ctrl+scroll)"),
                )
                .clicked()
            {
                zoom = 1.25;
            }
            if ui
                .add(
                    Button::icon(Icon::Fit)
                        .small()
                        .kind(Kind::Ghost)
                        .accessible_label("Zoom to fit")
                        .tooltip(if self.selection.is_empty() {
                            "Fit the whole song"
                        } else {
                            "Fit the selected clips (deselect to fit the whole song)"
                        }),
                )
                .clicked()
            {
                fit = true;
            }
            ui.add_space(4.0);
            if ui
                .add(
                    Button::new("Follow")
                        .small()
                        .toggled(self.follow_playhead, role::accent(), OnStyle::Tint)
                        .tooltip("Scroll to keep the playhead in view while playing"),
                )
                .clicked()
            {
                self.follow_playhead = !self.follow_playhead;
            }
            }

            // Selection actions and view options sit at the far end.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let options = ui.add(
                    Button::icon(Icon::MoreVert)
                        .small()
                        .kind(Kind::Ghost)
                        .accessible_label("Arrangement view options")
                        .tooltip("Arrangement view options"),
                );
                egui::Popup::menu(&options)
                    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                    .show(|ui| {
                        ui.set_min_width(200.0);
                        if tight {
                            if ui.button("Zoom In").clicked() {
                                zoom = 1.25;
                            }
                            if ui.button("Zoom Out").clicked() {
                                zoom = 1.0 / 1.25;
                            }
                            fit = ui.button("Zoom to Fit").clicked();
                            crate::theme::checkbox(ui, &mut self.follow_playhead, "Follow Playhead");
                            ui.separator();
                        }
                        ui.label(theme::micro_heading("Track height"));
                        // Past the fixed sizes: rows that fit the view.
                        const FIT: usize = ROW_HEIGHTS.len();
                        let mut index = if self.fit_rows {
                            FIT
                        } else {
                            self.row_height_index
                        };
                        if theme::segmented(
                            ui,
                            "arrangement_row_height",
                            &mut index,
                            &[(FIT, "Fit all"), (0, "Small"), (1, "Medium"), (2, "Large")],
                            theme::Size::Small,
                        ) {
                            self.fit_rows = index == FIT;
                            if !self.fit_rows {
                                self.row_height_index = index;
                            }
                        }
                        ui.label(
                            egui::RichText::new("Or Alt+scroll over the tracks")
                                .size(12.0)
                                .color(theme::palette::text_faint()),
                        );
                    });
                let group_len = self.selection.len();
                let group = self.selection.clone();
                let label = if group_len > 1 {
                    format!("Actions ({group_len})")
                } else {
                    "Actions".to_owned()
                };
                if performing {
                    return;
                }
                let version =
                    selected_track_id.and_then(|track| self.versions.playing(project, track));
                theme::menu_button(ui, Button::new(label).small(), |ui| {
                    ui.set_min_width(230.0);
                    let action =
                        if let Some((track, tick)) = self.range_paste_destination(project) {
                            let duplicate = ui
                                .add_enabled(
                                    !section_time_locked,
                                    egui::Button::new("Duplicate Range")
                                        .shortcut_text(Id::Duplicate.shortcut(ui.ctx())),
                                )
                                .clicked();
                            let paste = paste_menu_item(ui, track, tick, "Paste at Range Start");
                            duplicate.then_some(ClipAction::Duplicate).or(paste)
                        } else if let (Some(track), Some(clip)) = (*selected_track_id, *selected_clip) {
                            clip_menu(
                                ui,
                                project,
                                audio_cache,
                                track,
                                clip,
                                playhead_tick,
                                self.snap,
                                None,
                                &group,
                                section_time_locked,
                                version,
                            )
                        } else {
                            ui.weak("Select a clip to edit it.");
                            selected_track_id.and_then(|track| {
                                paste_menu_item(
                                    ui,
                                    track,
                                    meter.floor(playhead_tick, self.snap),
                                    "Paste at Playhead",
                                )
                            })
                        };
                    ui.separator();
                    let select_all = ui
                        .add(
                            egui::Button::new("Select All Clips")
                                .shortcut_text(crate::CommandId::SelectAll.shortcut(ui.ctx())),
                        )
                        .clicked();
                    ui.separator();
                    let loop_region = project.transport.loop_region;
                    let loop_ok = loop_region.enabled && loop_region.is_valid();
                    let mut section_action: Option<ClipAction> = None;
                    for (id, section) in section_commands() {
                        let label = id.menu_label();
                        if sections::menu_entry(ui, loop_ok && !section_time_locked, label, "")
                            .on_disabled_hover_text(if section_time_locked {
                                sections::LOCK_HINT
                            } else {
                                "Enable and set a loop region first"
                            })
                            .clicked()
                        {
                            section_action = Some(section);
                        }
                    }
                    if let Some(action) = action
                        .or(section_action)
                        .or(select_all.then_some(ClipAction::SelectAll))
                    {
                        actions.push(action);
                        ui.close();
                    }
                });
            });
            if zoom != 1.0 {
                self.pixels_per_beat = (self.pixels_per_beat * zoom).clamp(0.01, 160.0);
            }
            if fit {
                let width = fit_width;
                let ticks_per_beat = project.transport.time_signature.ticks_per_beat().max(1);
                match clipboard::group_span(project, &self.selection) {
                    Some((start, end)) if end > start => {
                        // Leave a little room on both sides of the selection.
                        let beats = (end - start) as f32 / ticks_per_beat as f32;
                        self.pixels_per_beat = (width * 0.9 / beats).clamp(0.01, 160.0);
                        let margin =
                            (width * 0.05 / self.pixels_per_beat * ticks_per_beat as f32) as u64;
                        self.pending_scroll_tick = Some(start.saturating_sub(margin));
                    }
                    _ => {
                        self.pixels_per_beat = song_zoom;
                        self.pending_scroll_tick = Some(0);
                    }
                }
            }
        });

        ui.add_space(4.0);

        let ruler_height = 24.0
            + if project.tempo_points.is_empty() {
                0.0
            } else {
                12.0
            };
        let gutter_width = (ui.available_width() * 0.22).clamp(144.0, 190.0);

        let px_per_tick = self.pixels_per_beat / (ticks_per_beat as f32);
        // The grid runs to the end of the song or of the view, whichever is
        // further, so a short song leaves no dead area to its right.
        let song_ticks = meter.bar_tick(u64::from(canvas_bars(total_display_bars)));
        let song_width = (song_ticks as f32 * px_per_tick).max(400.0);
        let view_width = ui.available_width() - gutter_width;
        let (canvas_ticks, canvas_width) = if song_width < view_width {
            let last = (view_width / px_per_tick) as u64;
            (
                meter.bar_tick(meter.bar_index(last) + 1).max(song_ticks),
                view_width,
            )
        } else {
            (song_ticks, song_width)
        };

        // 1. Reserve pinned Header + Bar/Beat Ruler row ABOVE vertical scroll.
        let mut ruler_viewport_rect = egui::Rect::NOTHING;
        let mut ruler_resp_opt = None;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            let (spacer_rect, _) = ui
                .allocate_exact_size(egui::vec2(gutter_width, ruler_height), egui::Sense::hover());
            ui.painter()
                .rect_filled(spacer_rect, 0.0, theme::palette::spacer());
            let master = Button::new("Master")
                .small()
                .toggled(
                    self.show_master_automation,
                    AutoParam::Volume.color(),
                    OnStyle::Tint,
                )
                .tooltip("Show master volume and master plug-in automation lanes");
            let tempo = Button::new("Tempo")
                .small()
                .toggled(self.tempo_lane.visible, role::accent(), OnStyle::Tint)
                .tooltip("Show tempo and meter changes");
            // Right-aligned with the section buttons below, each as wide as its name.
            let slot = |right: f32, button: &Button| {
                egui::Rect::from_min_size(
                    egui::pos2(right - button.width(ui), spacer_rect.center().y - 10.0),
                    egui::vec2(button.width(ui), 20.0),
                )
            };
            let tempo_button = slot(spacer_rect.right() - HEADER_INSET, &tempo);
            let master_button = slot(tempo_button.left() - HEADER_INSET, &master);
            // A narrow gutter leaves no room beside Master and Tempo: drop the
            // caption rather than paint "TRACK" under the Master button.
            let caption = ui.painter().layout_no_wrap(
                "TRACKS".to_owned(),
                egui::FontId::new(10.5, theme::semibold()),
                theme::palette::text_faint(),
            );
            if spacer_rect.left() + 8.0 + caption.size().x + 6.0 <= master_button.left() {
                ui.painter().galley(
                    egui::pos2(
                        spacer_rect.left() + 8.0,
                        spacer_rect.center().y - caption.size().y / 2.0,
                    ),
                    caption,
                    theme::palette::text_faint(),
                );
            }
            if ui.put(master_button, master).clicked() {
                self.show_master_automation = !self.show_master_automation;
            }
            if ui.put(tempo_button, tempo).clicked() {
                self.tempo_lane.visible = !self.tempo_lane.visible;
            }
            // `put` leaves the cursor at the last button. The ruler starts where
            // the header column ends, exactly above the lanes.
            ui.advance_cursor_after_rect(spacer_rect);

            let ruler_w = ui.available_width().max(120.0);
            let (r_rect, r_resp) = ui.allocate_exact_size(
                egui::vec2(ruler_w, ruler_height),
                egui::Sense::click_and_drag(),
            );
            r_resp.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::Role::Button,
                    true,
                    "Arrangement ruler: click to move the playhead",
                )
            });
            ruler_viewport_rect = r_rect;
            ruler_resp_opt = Some(r_resp.on_hover_text(Id::AddMarker.hint(
                ui.ctx(),
                "Click or drag to move the playhead · drag a loop edge to resize the loop
Shift+drag: draw a loop · Ctrl/⌘+Shift+drag: draw a punch range
Right-click: set a punch locator or add a marker",
            )));
        });

        let sections_h = sections_lane_height(project);
        let section_response = ui
            .horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                let (header, _) = ui.allocate_exact_size(
                    egui::vec2(gutter_width, sections_h),
                    egui::Sense::hover(),
                );
                ui.painter()
                    .rect_filled(header, 0.0, theme::palette::spacer());
                // A narrow gutter has room for one word: the lock wins.
                let roomy = header.width() >= 176.0;
                if roomy || !section_time_locked {
                    ui.painter().text(
                        header.left_center() + egui::vec2(8.0, 0.0),
                        egui::Align2::LEFT_CENTER,
                        "SECTIONS",
                        egui::FontId::new(10.5, theme::semibold()),
                        theme::palette::text_faint(),
                    );
                }
                let cue_button = Button::new("Cue")
                    .small()
                    .toggled(self.cue_panel_open, role::accent(), OnStyle::Tint)
                    .accessible_label("Cue Desk")
                    .tooltip(
                        "Cue Desk: launch the next section on the downbeat while the song plays",
                    );
                let plus = egui::Rect::from_center_size(
                    header.right_center() - egui::vec2(HEADER_INSET + 10.0, 0.0),
                    egui::vec2(20.0, 20.0),
                );
                let cue = egui::Rect::from_min_size(
                    egui::pos2(
                        plus.left() - HEADER_INSET - cue_button.width(ui),
                        plus.top(),
                    ),
                    egui::vec2(cue_button.width(ui), 20.0),
                );
                if section_time_locked {
                    let at = if roomy {
                        cue.left_center() - egui::vec2(6.0, 0.0)
                    } else {
                        header.left_center() + egui::vec2(8.0, 0.0)
                    };
                    ui.painter().text(
                        at,
                        if roomy {
                            egui::Align2::RIGHT_CENTER
                        } else {
                            egui::Align2::LEFT_CENTER
                        },
                        "LOCKED",
                        egui::FontId::new(10.5, theme::semibold()),
                        role::SOLO,
                    );
                }
                if ui.put(cue, cue_button).clicked() {
                    self.cue_panel_open = !self.cue_panel_open;
                }
                let append = project.markers.iter().any(|m| m.tick == playhead_tick);
                if ui
                    .put(
                        plus,
                        Button::icon(Icon::Plus)
                            .small()
                            .accessible_label("Add section")
                            .tooltip(if append {
                                "Append a section after the last one"
                            } else {
                                "Start a section at the playhead"
                            }),
                    )
                    .clicked()
                {
                    let tick = if append {
                        project.next_section_start()
                    } else {
                        playhead_tick
                    };
                    self.add_song_section(project, tick, &mut out);
                    *editor_focus = EditorFocus::Timeline;
                }
                ui.advance_cursor_after_rect(header);
                ui.allocate_exact_size(
                    egui::vec2(ruler_viewport_rect.width(), sections_h),
                    // Keyboard targets belong to the sections, not this pointer surface.
                    egui::Sense::CLICK | egui::Sense::DRAG,
                )
                .1
            })
            .inner;
        let tempo_response = self.tempo_lane.visible.then(|| {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                let (name_rect, _) = ui.allocate_exact_size(
                    egui::vec2(gutter_width, tempo_lane::HEIGHT),
                    egui::Sense::hover(),
                );
                ui.painter()
                    .rect_filled(name_rect, 0.0, theme::palette::bg0());
                ui.painter().text(
                    name_rect.left_center() + egui::vec2(8.0, 0.0),
                    egui::Align2::LEFT_CENTER,
                    "Tempo",
                    egui::FontId::proportional(12.0),
                    theme::palette::text_muted(),
                );
                ui.allocate_exact_size(
                    egui::vec2(ruler_viewport_rect.width(), tempo_lane::HEIGHT),
                    egui::Sense::click_and_drag(),
                )
                .1
                .on_hover_text(
                    "Double-click to add or edit a tempo change. Drag a point to move it.",
                )
            })
            .inner
        });

        let meter_response = self.tempo_lane.visible.then(|| {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                let (name_rect, _) =
                    ui.allocate_exact_size(egui::vec2(gutter_width, 22.0), egui::Sense::hover());
                ui.painter()
                    .rect_filled(name_rect, 0.0, theme::palette::bg0());
                ui.painter().text(
                    name_rect.left_center() + egui::vec2(8.0, 0.0),
                    egui::Align2::LEFT_CENTER,
                    "Meter",
                    egui::FontId::proportional(12.0),
                    theme::palette::text_muted(),
                );
                ui.allocate_exact_size(
                    egui::vec2(ruler_viewport_rect.width(), 22.0),
                    egui::Sense::click_and_drag(),
                )
                .1
                .on_hover_text("Right-click a bar to set its meter or remove a change.")
            })
            .inner
        });

        self.fit_row_height_to(project, ui.available_height());
        let lane_height = self.row_height();

        // 2. Vertically scrollable Track Gutter + Horizontally scrollable Track Lanes.
        let mut h_scroll_x = 0.0_f32;
        let mut lanes_viewport = egui::Rect::NOTHING;
        #[cfg(test)]
        {
            self.last_track_header_rects.clear();
            self.last_lane_rects.clear();
        }
        let mut horizontal_scroll = egui::ScrollArea::horizontal()
            .id_salt("timeline_horizontal_scroll")
            .auto_shrink([false, false]);
        if let Some(tick) = self.pending_scroll_tick.take() {
            self.follow_scroll = None;
            horizontal_scroll =
                horizontal_scroll.horizontal_scroll_offset(tick as f32 * px_per_tick);
        } else if let Some(offset) = self.follow_scroll_offset(ui, project, playhead_tick) {
            horizontal_scroll =
                horizontal_scroll.horizontal_scroll_offset(offset as f32 * px_per_tick);
        }

        let grid = Grid {
            meter: &meter,
            canvas_ticks,
            ticks_per_beat,
            px_per_tick,
            playhead_tick,
            release,
        };
        let mut frame = TimelineFrame {
            project,
            selected_track_id,
            selected_clip,
            editor_focus,
            out: &mut out,
            actions: &mut actions,
            rename_rect: None,
            clip_has_focus: false,
            section_time_locked,
        };
        #[cfg(test)]
        let given_bottom = ui.max_rect().bottom();
        let _tracks = egui::ScrollArea::vertical()
            .id_salt("timeline_vertical_scroll")
            .auto_shrink([false, false])
            // Never taller than the space left: overflowing past the clip
            // would push the editor below down behind a blank band.
            .min_scrolled_height(0.0)
            .show(ui, |ui| {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    // Left Track Gutter.
                    ui.vertical(|ui| {
                        self.draw_gutter(ui, &mut frame, audio_cache, gutter_width, lane_height);
                    });

                    // Right Horizontally Scrollable Track Lanes.
                    let h_out = horizontal_scroll.show(ui, |ui| {
                        ui.vertical(|ui| {
                            self.draw_canvas(
                                ui,
                                &mut frame,
                                grid,
                                &tempo,
                                audio_cache,
                                recording_preview,
                                canvas_width,
                                lane_height,
                            );
                        });
                    });
                    h_scroll_x = h_out.state.clamped_offset().x;
                    lanes_viewport = h_out.inner_rect;
                });
            });
        #[cfg(test)]
        {
            self.last_tracks_viewport = (_tracks.inner_rect, given_bottom);
            self.last_bar_one = [
                Some(ruler_viewport_rect),
                Some(section_response.rect),
                tempo_response.as_ref().map(|r| r.rect),
                meter_response.as_ref().map(|r| r.rect),
            ]
            .into_iter()
            .flatten()
            .map(|row| (row.left(), lanes_viewport.left()))
            .collect();
        }
        // Scrolled down, the top edge cuts through a track row. A short shade
        // there says "more above" instead of leaving a stray sliver of buttons.
        let scrolled = _tracks.state.clamped_offset().y;
        if scrolled > 0.5 {
            let top = _tracks.inner_rect;
            let fade_h = scrolled.min(14.0);
            let shade = theme::palette::SHADOW.gamma_multiply(0.55);
            let mut mesh = egui::Mesh::default();
            mesh.colored_vertex(top.left_top(), shade);
            mesh.colored_vertex(top.right_top(), shade);
            mesh.colored_vertex(
                egui::pos2(top.right(), top.top() + fade_h),
                egui::Color32::TRANSPARENT,
            );
            mesh.colored_vertex(
                egui::pos2(top.left(), top.top() + fade_h),
                egui::Color32::TRANSPARENT,
            );
            mesh.add_triangle(0, 1, 2);
            mesh.add_triangle(0, 2, 3);
            ui.painter().with_clip_rect(top).add(mesh);
        }
        self.apply_drag_autoscroll(ui, lanes_viewport, h_scroll_x, canvas_width, px_per_tick);

        self.draw_ruler(
            ui,
            &mut frame,
            grid,
            ruler_viewport_rect,
            ruler_resp_opt,
            tempo_response,
            h_scroll_x,
            lanes_viewport,
            canvas_ticks,
            meter_response,
        );
        let section_has_focus = self.draw_sections_lane(
            ui,
            &mut frame,
            section_response,
            ruler_viewport_rect.left() - h_scroll_x,
            px_per_tick,
            lanes_viewport,
            playhead_tick,
        );
        let clip_has_focus = frame.clip_has_focus;
        let rename_rect = frame.rename_rect;

        match command {
            Some(Id::DeleteTrack) => out.deleted_track_id = *selected_track_id,
            Some(Id::SaveTrackTemplate) => out.save_template_track_id = *selected_track_id,
            Some(Id::HideAutomation) => {
                if let Some(track) = *selected_track_id {
                    self.automation_lanes.remove(&track);
                }
            }
            Some(id @ (Id::MoveTrackUp | Id::MoveTrackDown)) => {
                if let Some(track) = *selected_track_id
                    && let Some(to) = super::actions::track_destination(project, track, id)
                {
                    out.discrete_edited |= project.move_track(track, to);
                }
            }
            Some(id) => {
                if let Some(action) = self.command_action(
                    id,
                    ui.ctx(),
                    project,
                    *selected_track_id,
                    *selected_clip,
                    playhead_tick,
                ) {
                    actions.push(action);
                }
            }
            None => {}
        }
        // Delete selected MIDI or audio clip on Delete/Backspace when timeline has exclusive focus.
        let owns_shortcuts = !section_has_focus
            && editor_focus.owns_shortcuts(EditorFocus::Timeline, ui.ctx(), clip_has_focus);
        if owns_shortcuts {
            // The app consumes Duplicate Track before drawing, while
            // standalone timelines can still report the same request.
            if Id::DuplicateTrack.consume(ui.ctx())
                && let Some(track) = *selected_track_id
            {
                out.duplicate_track_id = Some(track);
            }
            if Id::AddMarker.pressed(ui) {
                project.add_marker(playhead_tick);
                out.discrete_edited = true;
                out.status =
                    Some("Added a marker at the playhead (drag its flag to move it)".to_owned());
            }
            for (id, forward) in [(Id::PreviousMarker, false), (Id::NextMarker, true)] {
                if !theme::slider_has_focus(ui.ctx())
                    && id.consume(ui.ctx())
                    && let Some(marker) = project.adjacent_marker(playhead_tick, forward)
                {
                    out.seek_tick = Some(marker.tick);
                }
            }
            let edit = crate::clipboard::edit_shortcuts(ui);
            let delete = Id::Delete.pressed(ui);
            let has_range = self.active_range().is_some();
            let has_selection = !self.selection.is_empty() || has_range;
            if edit.select_all {
                actions.push(ClipAction::SelectAll);
            } else if has_selection && edit.cut {
                actions.push(ClipAction::Cut);
            } else if has_selection && edit.copy {
                actions.push(ClipAction::Copy);
            } else if has_selection && delete {
                actions.push(ClipAction::Delete);
            } else if has_selection && edit.duplicate {
                actions.push(ClipAction::Duplicate);
            } else if has_selection && Id::RepeatToLoopEnd.pressed(ui) {
                actions.push(ClipAction::Repeat(repeat::Extent::LoopEnd));
            } else if has_selection && edit.loop_selection {
                actions.push(ClipAction::LoopSelection);
            } else if self.selection.len() == 1 && edit.split {
                actions.push(ClipAction::Split);
            } else if self.selection.len() > 1 && Id::Join.consume(ui.ctx()) {
                actions.push(ClipAction::Join);
            } else if let Some(id) = [Id::DuplicateLinked, Id::LinkClips, Id::MakeIndependent]
                .into_iter()
                .find(|id| !self.selection.is_empty() && id.pressed(ui))
            {
                actions.extend(self.command_action(
                    id,
                    ui.ctx(),
                    project,
                    *selected_track_id,
                    *selected_clip,
                    playhead_tick,
                ));
            } else if has_selection && Id::MuteClip.pressed(ui) {
                actions.push(ClipAction::ToggleMute);
            } else if Id::Rename.pressed(ui) {
                // F2 renames the one selected clip, otherwise the selected track.
                if self.selection.len() == 1 {
                    actions.push(ClipAction::Rename);
                } else if let Some(track) =
                    selected_track_id.and_then(|id| project.tracks.iter().find(|t| t.id == id))
                {
                    self.renaming = Some((track.id, track.name.clone(), false));
                }
            }
            // With a range, paste lands at its start on its top track.
            let paste_at = self.paste_destination(
                project,
                selected_track_id.map(|t| (t, meter.floor(playhead_tick, self.snap))),
            );
            if let (Some(item), Some((track, tick))) = (edit.paste, paste_at) {
                actions.push(ClipAction::Paste { track, tick, item });
            }
        }
        for action in actions {
            // Also covers commands queued from the palette, ruler and clip menu.
            if section_time_locked
                && ((matches!(action, ClipAction::Duplicate) && self.active_range().is_some())
                    || matches!(
                        action,
                        ClipAction::InsertSilence
                            | ClipAction::DeleteTime
                            | ClipAction::DuplicateTime
                            | ClipAction::LoopSelection
                            | ClipAction::Repeat(_)
                    ))
            {
                out.status = Some(
                    if matches!(action, ClipAction::Repeat(_)) {
                        repeat::RECORDING
                    } else {
                        sections::LOCK_HINT
                    }
                    .to_owned(),
                );
                continue;
            }
            self.apply_clip_action(
                ui,
                project,
                action,
                selected_track_id,
                selected_clip,
                playhead_tick,
                &mut out,
            );
        }
        if owns_shortcuts && !theme::slider_has_focus(ui.ctx()) {
            if selected_clip.is_some() && Id::EditClip.pressed(ui) {
                out.open_clip_editor = true;
            }
            self.navigate_clips(
                ui,
                project,
                selected_track_id,
                selected_clip,
                playhead_tick,
                &meter,
                &mut out,
            );
        }

        // Clip moves and trims only change the project on release. Holding them as a gesture
        // takes the undo snapshot once at the start instead of cloning the project every
        // frame of the drag.
        if !release
            && matches!(
                self.drag,
                TimelineDrag::Moving { .. }
                    | TimelineDrag::Trimming { .. }
                    | TimelineDrag::Slip { .. }
            )
        {
            out.gesture_active = true;
        }
        if release {
            self.drag = TimelineDrag::None;
        }

        self.take_pill_rects = std::mem::take(&mut self.take_pill_rects_next);
        if !ui.input(|i| i.pointer.primary_down()) {
            self.height_drag = None;
        }
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.take_menu = None;
        }
        self.show_take_menu(ui, project, &mut out);
        self.finish_version_rename(ui, project, &mut out);
        self.show_clip_rename(ui, project, rename_rect, &mut out);
        theme::pane_focus_frame(ui, pane_top, *editor_focus == EditorFocus::Timeline);
        out
    }
}
