use super::*;

impl PianoRollView {
    /// Allow manual zoom all the way back out to a sub-point fit.
    pub(super) fn zoom_time(&mut self, factor: f32, fit_zoom: f32) {
        self.pixels_per_beat = (self.pixels_per_beat * factor).clamp(fit_zoom.min(1.), 240.);
        self.fit_time = false;
    }

    /// Renders the Piano Roll toolbar, vertical key gutter, note grid, and bottom velocity lane.
    #[allow(clippy::too_many_arguments)]
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        project: &mut Project,
        selected_track_id: Option<u64>,
        selected_clip_id: Option<u64>,
        editor_focus: &mut EditorFocus,
        playhead_tick: u64,
        command: Option<Id>,
    ) -> PianoRollOutput {
        let mut out = PianoRollOutput::default();
        self.hover_hint = None;
        let pane_top = ui.cursor().top();
        let meter = project.signature_map();
        let sig = project.transport.time_signature;
        let ticks_per_beat = sig.ticks_per_beat().max(1);
        let ticks_per_bar = sig.ticks_per_bar().max(1);
        let snap_step = self.snap.ticks(meter.at(playhead_tick));
        let ui_time = ui.input(|i| i.time);

        // Expire brief auto-off audition notes triggered by pure single clicks.
        if let Some((tid, pitch, release_at)) = self.pending_click_audition {
            if ui_time >= release_at {
                out.audition_events.push((tid, false, pitch, 0));
                self.pending_click_audition = None;
            } else {
                ui.ctx().request_repaint_after(Duration::from_millis(16));
            }
        }

        // Release active drag / audition note when pointer is released.
        // A final move and button-up can arrive in one frame. Keep pointer
        // drags until the grid or lane below has applied that last position.
        let finish_grid_drag = matches!(
            self.drag,
            PianoDrag::Moving { .. }
                | PianoDrag::Resizing { .. }
                | PianoDrag::Creating { .. }
                | PianoDrag::StepVelocity { .. }
                | PianoDrag::DrumPaint { .. }
                | PianoDrag::EditingVelocity
                | PianoDrag::EditingController { .. }
        ) && ui.input(|i| i.focused && i.pointer.primary_released());
        if !finish_grid_drag && !ui.input(|i| i.pointer.primary_down()) {
            self.release_drag(&mut out);
        }

        // Detect clip change to clear selection and center vertical scroll near notes or C4.
        let clip_key = selected_track_id.zip(selected_clip_id);
        let clip_changed = clip_key != self.active_clip_key;
        if clip_changed {
            if let Some((tid, pitch)) = self.cancel_active_drag() {
                out.audition_events.push((tid, false, pitch, 0));
            }
            self.active_clip_key = clip_key;
            self.deselected_channel = None;
            self.selected_notes.clear();
            self.pending_center_scroll = None;
            self.pending_scroll = (None, None);
            // Drum tracks open in DrumKit rows (still manually switchable).
            if let Some((tid, _)) = clip_key
                && project
                    .track(tid)
                    .and_then(|track| track.clap_instrument.as_ref())
                    .is_some_and(|cfg| {
                        cfg.plugin_id == "org.overdaw.drums"
                            || cfg.plugin_id == daw_plugins::DRUM_RACK_ID
                            || (cfg.plugin_id == daw_plugins::GM_PLAYER_ID
                                && daw_plugins::gm_state_params(&cfg.state_blob).1)
                    })
            {
                self.pitch_view_mode = PitchViewMode::DrumKit;
            }
        }

        let Some((track_id, clip_id)) = clip_key else {
            ui.centered_and_justified(|ui| {
                ui.label(
                    egui::RichText::new(
                        "Select or double-click a clip in the Arrangement view to edit MIDI notes.",
                    )
                    .color(theme::palette::text_dim()),
                );
            });
            return out;
        };

        let Some(track_name) = project.track(track_id).map(|t| t.name.clone()) else {
            return out;
        };
        let Some((clip_name, clip_start_tick, clip_length_ticks, clip_editable_ticks, has_notes)) =
            project.clip(track_id, clip_id).map(|c| {
                (
                    c.name.clone(),
                    c.start_tick,
                    c.length_ticks,
                    editable_clip_ticks(c),
                    !c.notes.is_empty(),
                )
            })
        else {
            ui.centered_and_justified(|ui| {
                ui.label("Selected clip no longer exists.");
            });
            return out;
        };

        // Refresh visible rows for this clip/mode before any pointer math.
        // Not while notes are being dragged: in the folded views the rows
        // follow the notes, and would shift under the pointer.
        if !matches!(self.drag, PianoDrag::Moving { .. }) {
            self.visible_pitches = self.compute_visible_pitches(project, track_id, clip_id);
        }

        // Live chord-name sources (Feature 2): selected notes, else notes
        // sounding at the playhead during playback, else flashed pitches.
        let chord_pitches: Vec<u8> = {
            let mut pitches: Vec<u8> = Vec::new();
            if let Some(clip) = project.clip(track_id, clip_id) {
                let selected: Vec<u8> = clip
                    .notes
                    .iter()
                    .filter(|n| self.selected_notes.contains(&n.id))
                    .map(|n| n.pitch)
                    .collect();
                if selected.len() >= 2 {
                    pitches = selected;
                } else if project.transport.playing {
                    let local = playhead_tick.saturating_sub(clip_start_tick);
                    pitches = clip
                        .notes
                        .iter()
                        .filter(|n| {
                            n.start_tick <= local && local < n.start_tick + n.duration_ticks
                        })
                        .map(|n| n.pitch)
                        .collect();
                }
            }
            if pitches.len() < 2 {
                pitches = (0..128_u8)
                    .filter(|&p| self.pitch_flash[usize::from(p)] > 0.35)
                    .collect();
            }
            pitches
        };

        // On narrow editors (small windows, large display scaling) drop the captions so the
        // toolbar stays on one row and the grid keeps its height.
        let compact = ui.available_width() < 940.;
        let narrow = ui.available_width() < 1150.0;
        let mut zoom_factor = None;
        // Groups: tools · grid · zoom · harmony, then the Notes menu and view options
        // at the far end (the same shape as the Arrangement toolbar).
        let group_gap = |ui: &mut egui::Ui| {
            if narrow {
                ui.add_space(6.0);
            } else {
                ui.add_space(8.0);
                theme::divider_v(ui, 16.0);
                ui.add_space(8.0);
            }
        };
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            if !compact {
                if theme::editor_heading(ui, &clip_name, *editor_focus == EditorFocus::PianoRoll)
                    .on_hover_text(format!("{track_name} / {clip_name}"))
                    .clicked()
                {
                    *editor_focus = EditorFocus::PianoRoll;
                }
                ui.add_space(6.0);
                if let Some(chord) = crate::chord_detect::detect_chord(
                    &chord_pitches,
                    self.scale.is_some_and(|(_, k)| scale_uses_flats(k)),
                ) {
                    theme::badge(ui, &chord, role::accent());
                    ui.add_space(6.0);
                }
            }
            if theme::segmented_with_tips(
                ui,
                "piano_roll_tool",
                &mut self.tool,
                &[
                    (NoteTool::Edit, "Edit"),
                    (NoteTool::Draw, "Draw"),
                    (NoteTool::Erase, "Erase"),
                ],
                &[
                    &Id::EditTool.hint(ui.ctx(), "Edit: click adds a note, drag empty grid to select, drag notes to move"),
                    &Id::DrawTool.hint(ui.ctx(), "Draw: click or drag on empty grid draws a note; the drag sets its length"),
                    &Id::EraseTool.hint(ui.ctx(), "Erase: click or drag across notes to delete them"),
                ],
                theme::Size::Small,
            ) {
                *editor_focus = EditorFocus::PianoRoll;
            }
            group_gap(ui);
            let snap_text = if narrow {
                self.snap.label().to_owned()
            } else {
                format!("Snap: {}", self.snap.label())
            };
            theme::Dropdown::new("piano_roll_snap", snap_text)
                .small()
                .width(if narrow { 72.0 } else { 104.0 })
                .tooltip("Snap notes to the grid")
                .show(ui, |ui| {
                    for div in [
                        GridDivision::Beat,
                        GridDivision::Eighth,
                        GridDivision::EighthTriplet,
                        GridDivision::Sixteenth,
                        GridDivision::SixteenthTriplet,
                        GridDivision::ThirtySecond,
                        GridDivision::Off,
                    ] {
                        let resp = ui.selectable_value(&mut self.snap, div, div.label());
                        if resp.changed() {
                            *editor_focus = EditorFocus::PianoRoll;
                        }
                        if resp.clicked() {
                            ui.close();
                        }
                    }
                });
            let mut extra = |ui: &mut egui::Ui| {
                theme::Dropdown::new("piano_roll_pitch_view", self.pitch_view_mode.label())
                    .small()
                    .width(92.0)
                    .tooltip("Pitch rows: full piano, folded to scale/used notes, or the GM drum kit")
                    .show(ui, |ui| {
                        for mode in PitchViewMode::ALL {
                            let resp =
                                ui.selectable_value(&mut self.pitch_view_mode, mode, mode.label());
                            if resp.changed() {
                                *editor_focus = EditorFocus::PianoRoll;
                            }
                            if resp.clicked() {
                                ui.close();
                            }
                        }
                    });
                group_gap(ui);
                if ui
                    .add(Button::icon(Icon::Minus).small().kind(Kind::Ghost).tooltip("Zoom out (Ctrl+scroll; add Shift for pitch)"))
                    .clicked()
                {
                    zoom_factor = Some(1. / 1.25);
                }
                if ui
                    .add(Button::icon(Icon::Plus).small().kind(Kind::Ghost).tooltip("Zoom in (Ctrl+scroll; add Shift for pitch)"))
                    .clicked()
                {
                    zoom_factor = Some(1.25);
                }
                if ui
                    .add(Button::icon(Icon::Fit)
                        .small()
                        .kind(Kind::Ghost)
                        .toggled(self.fit_time, theme::role::accent(), theme::OnStyle::Tint)
                        .tooltip("Fit clip to width · click again to reset zoom"))
                    .clicked()
                {
                    self.fit_time = !self.fit_time;
                    self.pending_scroll.0 = Some(0.);
                    self.pixels_per_beat = 88.0;
                }
                group_gap(ui);
                if ui
                    .add(
                        Button::new("Link")
                            .small()
                            .toggled(self.link_seeks, role::accent(), OnStyle::Tint)
                            .tooltip(
                                "Reveal the playhead in this clip when seeking in the arrangement or Cue Desk",
                            ),
                    )
                    .clicked()
                {
                    self.link_seeks = !self.link_seeks;
                }
                let scale_text = self.scale.map_or_else(
                    || "Scale: Off".to_owned(),
                    |(root, kind)| format!("{} {}", KEY_NAMES[usize::from(root % 12)], kind.label()),
                );
                theme::Dropdown::new("piano_roll_scale", scale_text)
                    .small()
                    .width(if narrow { 92.0 } else { 132.0 })
                    .tooltip("Highlight the rows of a scale; the root is marked on the keys")
                    .show(ui, |ui| {
                        ui.set_min_width(220.0);
                        if ui.selectable_label(self.scale.is_none(), "Off").clicked() {
                            self.scale = None;
                            ui.close();
                        }
                        ui.separator();
                        let (root, kind) = self.scale.unwrap_or((0, ScaleKind::Major));
                        theme::caption(ui, "Root");
                        egui::Grid::new("piano_roll_scale_roots")
                            .spacing([2.0, 2.0])
                            .show(ui, |ui| {
                                for (index, name) in KEY_NAMES.iter().enumerate() {
                                    let pitch_class = index as u8;
                                    let on = self.scale.is_some() && root == pitch_class;
                                    if ui
                                        .add_sized([30.0, 22.0], egui::Button::selectable(on, *name))
                                        .clicked()
                                    {
                                        self.scale = Some((pitch_class, kind));
                                    }
                                    if index == 5 {
                                        ui.end_row();
                                    }
                                }
                            });
                        ui.separator();
                        for option in ScaleKind::ALL {
                            let on = self.scale.is_some_and(|(_, current)| current == option);
                            if ui.selectable_label(on, option.label()).clicked() {
                                self.scale = Some((root, option));
                            }
                        }
                    });
                if ui
                    .add(
                        Button::new("Lock")
                            .small()
                            .toggled(self.scale_lock && self.scale.is_some(), role::accent(), OnStyle::Tint)
                            .tooltip("Scale Lock: snap new, moved, and nudged notes into the highlighted scale"),
                    )
                    .clicked()
                {
                    self.scale_lock = !self.scale_lock;
                }
            };
            if compact {
                theme::menu_button(ui, Button::new("More").small(), |ui| {
                    ui.set_min_width(180.);
                    extra(ui);
                });
            } else {
                extra(ui);
            }
            theme::Dropdown::new("piano_roll_chord", if narrow { "Chord" } else { "Insert Chord" })
                .small()
                .tooltip("Insert a chord at the playhead")
                .show(ui, |ui| {
                    ui.set_min_width(220.0);
                    theme::caption(ui, "Root");
                    egui::Grid::new("piano_roll_chord_roots")
                        .spacing([2.0, 2.0])
                        .show(ui, |ui| {
                            for (index, name) in KEY_NAMES.iter().enumerate() {
                                let pitch_class = index as u8;
                                let on = self.chord_root % 12 == pitch_class;
                                if ui
                                    .add_sized([30.0, 22.0], egui::Button::selectable(on, *name))
                                    .clicked()
                                {
                                    self.chord_root = pitch_class;
                                }
                                if index == 5 {
                                    ui.end_row();
                                }
                            }
                        });
                    ui.separator();
                    for option in ChordKind::ALL {
                        let on = self.chord_kind == option;
                        if ui.selectable_label(on, option.label()).clicked() {
                            self.chord_kind = option;
                            let root_pc = self.chord_root % 12;
                            let local_tick = playhead_tick.saturating_sub(clip_start_tick);
                            if local_tick >= clip_editable_ticks {
                                out.status = Some(
                                    "Playhead is past the editable area (loop cycle)"
                                        .to_owned(),
                                );
                            } else {
                                let start_tick = if self.snap == GridDivision::Off {
                                    local_tick
                                } else {
                                    meter.floor(playhead_tick,self.snap).saturating_sub(clip_start_tick)
                                };
                                let channel = self.draw_channel(project, track_id, clip_id);
                                let ids = insert_chord(
                                    project,
                                    (track_id, clip_id),
                                    channel,
                                    root_pc,
                                    option,
                                    start_tick,
                                    ticks_per_bar,
                                );
                                if ids.is_empty() {
                                    out.status = Some(
                                        "Could not insert chord (clip is frozen or missing)"
                                            .to_owned(),
                                    );
                                } else {
                                    let count = ids.len();
                                    self.selected_notes = ids;
                                    out.sequence_dirty = true;
                                    out.discrete_edited = true;
                                    out.status = Some(format!(
                                        "Inserted {} {} ({count} notes)",
                                        KEY_NAMES[usize::from(root_pc)],
                                        option.label()
                                    ));
                                }
                            }
                            *editor_focus = EditorFocus::PianoRoll;
                            ui.close();
                        }
                    }
                });
            if self.pitch_view_mode == PitchViewMode::DrumKit
                && ui
                    .add(
                        Button::new("Steps")
                            .small()
                            .toggled(self.drum_step_mode, role::accent(), OnStyle::Tint)
                            .tooltip("Drum step mode: click toggles a hit, drag vertically for velocity"),
                    )
                    .clicked()
            {
                self.drum_step_mode = !self.drum_step_mode;
            }
            ui.horizontal(|ui| {
                let options = ui.add(
                    Button::icon(Icon::MoreVert)
                        .small()
                        .kind(Kind::Ghost)
                        .toggled(self.show_ghosts || self.show_note_editor, role::accent(), OnStyle::Tint)
                        .accessible_label("Piano roll view options")
                        .tooltip("View options: ghost notes and the numeric note editor"),
                );
                egui::Popup::menu(&options)
                    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                    .show(|ui| {
                        ui.set_min_width(220.0);
                        ui.checkbox(&mut self.show_ghosts, "Ghost notes").on_hover_text(
                            "Show notes from other clips that play at the same time as faint outlines",
                        );
                        ui.checkbox(&mut self.show_note_editor, "Note editor").on_hover_text(
                            "Edit the selected note's pitch, position, length, and velocity as numbers",
                        );
                    });
                if ui
                    .add_enabled(
                        has_notes,
                        Button::new("Shape")
                            .small()
                            .toggled(self.show_shape, role::accent(), OnStyle::Tint)
                            .tooltip("Voice, strum, flam and loosen notes. Play the song to hear it as you drag"),
                    )
                    .clicked()
                {
                    self.show_shape = !self.show_shape;
                }
                theme::menu_button(ui, Button::new("Notes").small(), |ui| {
                    self.draw_notes_menu(
                        ui, project, track_id, clip_id, editor_focus, playhead_tick, snap_step,
                        &mut out,
                    );
                });
            });
        });

        if self.show_note_editor {
            self.draw_note_editor(ui, project, track_id, clip_id, editor_focus, &mut out);
        }
        if self.show_shape && has_notes {
            self.draw_shape_row(ui, project, (track_id, clip_id), editor_focus, &mut out);
        } else {
            self.shape = None;
        }
        ui.add_space(4.0);

        // 2. Grid Dimensions & Layout.
        let gutter_width = if self.pitch_view_mode == PitchViewMode::DrumKit {
            86.0
        } else {
            52.0
        };
        // Leave space for the scrollbar. Fit must include the end even on
        // clips with more beats than the viewport has points.
        let view_width = (ui.available_width() - gutter_width - 14.).max(1.);
        let fit_zoom =
            (view_width * ticks_per_beat as f32 / clip_length_ticks.max(1) as f32).min(240.);
        if let Some(factor) = zoom_factor {
            self.zoom_time(factor, fit_zoom);
        }
        self.apply_wheel_zoom(ui, ticks_per_beat, fit_zoom);
        self.apply_edge_autoscroll(ui);
        if self.fit_time {
            self.pixels_per_beat = fit_zoom;
            self.pending_scroll.0 = Some(0.);
        }
        if let Some((_, local)) = self
            .reveal
            .take()
            .filter(|(key, _)| Some(*key) == clip_key && !self.fit_time)
        {
            self.pending_scroll.0 = Some(
                (local as f32 * self.pixels_per_beat / ticks_per_beat as f32 - view_width * 0.2)
                    .max(0.),
            );
        } else if clip_changed {
            self.pending_scroll.0 = Some(0.);
        }
        let px_per_tick = self.pixels_per_beat / (ticks_per_beat as f32);
        // Fill the visible width even for short clips; the shading past the clip end
        // shows where it stops.
        let view_ticks = ((ui.available_width() - 64.0).max(0.0) / px_per_tick) as u64;
        let display_ticks = clip_length_ticks
            .max(ticks_per_bar)
            .saturating_add(ticks_per_beat)
            .max(view_ticks);
        let canvas_width = ((display_ticks as f32) * px_per_tick).max(400.0);

        let avail_h = ui.available_height();
        let velocity_height = (avail_h * 0.18).clamp(20.0, 64.0);
        let (ruler, _) =
            ui.allocate_exact_size(egui::vec2(ui.available_width(), 20.0), egui::Sense::hover());
        let mut active_ruler = ruler;
        active_ruler.min.x = (active_ruler.min.x + gutter_width).min(active_ruler.max.x);
        let ruler_resp = ui
            .interact(
                active_ruler,
                ui.scope_id().with("piano_time_ruler"),
                egui::Sense::click_and_drag(),
            )
            .on_hover_text("Click or drag to move the playhead · Shift+drag to draw a loop");
        let grid_viewport_h = (ui.available_height() - velocity_height - 9.0).max(48.0);

        let editing_view = ui.input(|input| {
            let over_editor = input
                .pointer
                .hover_pos()
                .is_some_and(|p| ui.max_rect().contains(p));
            over_editor
                && (input.pointer.any_pressed()
                    || input
                        .events
                        .iter()
                        .any(|e| matches!(e, egui::Event::MouseWheel { .. })))
                || *editor_focus == EditorFocus::PianoRoll
                    && input
                        .events
                        .iter()
                        .any(|e| matches!(e, egui::Event::Key { pressed: true, .. }))
        });
        if !clip_changed && editing_view {
            self.fitted_height = None;
        }
        let resize_before_edit = self
            .fitted_height
            .is_some_and(|height| (height - grid_viewport_h).abs() > 0.5);
        if (clip_changed || resize_before_edit)
            && let Some(clip) = project.clip(track_id, clip_id)
        {
            self.fitted_height = Some(grid_viewport_h);
            let mut pitches = clip.notes.iter().map(|note| note.pitch);
            let first = pitches.next().unwrap_or(60);
            let (low, high) = pitches.fold((first, first), |(lo, hi), p| (lo.min(p), hi.max(p)));
            let padded_rows = f32::from(high - low) + 3.0;
            self.row_height = 15.0_f32.min(grid_viewport_h / padded_rows);
            // Centre in *visible row* space on the mean pitch of the clip's
            // notes (C4 when empty): fold/drum views have far fewer rows
            // than the full piano range, so MAX_PITCH-based math scrolled
            // drum clips far past their canvas.
            let mid_row = center_scroll_row(&clip.notes, &self.visible_pitches);
            self.pending_center_scroll = Some(mid_row * self.row_height);
        }
        let canvas_height = (self.visible_pitches.len().max(1) as f32) * self.row_height;

        let mut note_has_focus = false;
        let mut gutter_rect = egui::Rect::NOTHING;
        let mut gutter_resp_opt = None;
        let mut scroll_offset = egui::Vec2::ZERO;
        let mut grid_viewport_rect = egui::Rect::NOTHING;

        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            let (g_rect, g_resp) = ui.allocate_exact_size(
                egui::vec2(gutter_width, grid_viewport_h),
                egui::Sense::click_and_drag(),
            );
            gutter_rect = g_rect;
            gutter_resp_opt = Some(g_resp);

            ui.vertical(|ui| {
                ui.set_height(grid_viewport_h);
                let mut scroll_area = egui::ScrollArea::both()
                    .id_salt("piano_roll_grid_scroll")
                    .auto_shrink([false, false]);
                if let Some(target_y) = self.pending_center_scroll.take() {
                    scroll_area = scroll_area
                        .vertical_scroll_offset((target_y - grid_viewport_h * 0.5).max(0.0));
                }
                let (scroll_x, scroll_y) = std::mem::take(&mut self.pending_scroll);
                if let Some(x) = scroll_x {
                    scroll_area = scroll_area.horizontal_scroll_offset(x.max(0.0));
                }
                if let Some(y) = scroll_y {
                    scroll_area = scroll_area.vertical_scroll_offset(y.max(0.0));
                }

                let scroll_out = scroll_area.show(ui, |ui| {
                    let (grid_rect, grid_resp) = ui.allocate_exact_size(
                        egui::vec2(canvas_width, canvas_height),
                        egui::Sense::click_and_drag(),
                    );
                    let cue = match self.tool {
                        NoteTool::Draw => "Click or drag to draw notes",
                        NoteTool::Erase => "Click a note to erase it",
                        NoteTool::Edit if self.selected_notes.is_empty() => {
                            "Click to add a note · Drag to move · Edges resize"
                        }
                        NoteTool::Edit => "Click empty space to clear selection",
                    };
                    if grid_resp.hovered() {
                        self.hover_hint = Some(cue);
                    }

                    self.handle_grid_interactions(
                        ui,
                        project,
                        track_id,
                        clip_id,
                        editor_focus,
                        grid_rect,
                        &grid_resp,
                        px_per_tick,
                        snap_step,
                        playhead_tick,
                        ui_time,
                        &mut out,
                    );

                    note_has_focus = self.paint_grid(
                        ui,
                        project,
                        track_id,
                        clip_id,
                        grid_rect,
                        px_per_tick,
                        clip_start_tick,
                        clip_length_ticks,
                        display_ticks,
                        playhead_tick,
                        &meter,
                    );
                    if !has_notes && !self.drum_step_mode {
                        let area = grid_rect.intersect(ui.clip_rect());
                        if area.width() > 280. && area.height() > 32. {
                            ui.painter().with_clip_rect(area).text(
                                area.center(),
                                egui::Align2::CENTER_CENTER,
                                cue,
                                egui::FontId::proportional(12.0),
                                theme::palette::text(),
                            );
                        }
                    }
                    if note_has_focus {
                        *editor_focus = EditorFocus::PianoRoll;
                    }
                });

                scroll_offset = scroll_out.state.clamped_offset();
                grid_viewport_rect = scroll_out.inner_rect;
                self.last_viewport = Some((grid_viewport_rect, scroll_offset));
            });
        });
        let loop_preview = self.handle_ruler(
            ui,
            &ruler_resp,
            project,
            grid_viewport_rect,
            scroll_offset.x,
            px_per_tick,
            clip_start_tick,
            display_ticks,
            &mut out,
        );
        let region = project.transport.loop_region;
        let loop_band = loop_preview.or_else(|| {
            (region.enabled && region.is_valid()).then_some((region.start_tick, region.end_tick))
        });
        paint_piano_ruler(
            ui,
            ruler,
            grid_viewport_rect,
            scroll_offset.x,
            px_per_tick,
            &meter,
            clip_start_tick,
            loop_band.map(|(start, end)| {
                (
                    start as f32 - clip_start_tick as f32,
                    end as f32 - clip_start_tick as f32,
                )
            }),
        );

        if finish_grid_drag {
            match self.drag {
                PianoDrag::Moving { .. } | PianoDrag::Resizing { .. } => {
                    if let Some((track, pitch)) = self.cancel_active_drag() {
                        out.audition_events.push((track, false, pitch, 0));
                    }
                }
                // The velocity and controller lanes draw below; they let go
                // once they have applied the release position.
                PianoDrag::EditingVelocity | PianoDrag::EditingController { .. } => {}
                _ => self.release_drag(&mut out),
            }
        }
        // Reset `handled_press_as_drag` AFTER `handle_grid_interactions` ran for this frame.
        if !ui.input(|i| i.pointer.primary_down()) {
            self.handled_press_as_drag = false;
        }

        if let Some(gutter_resp) = gutter_resp_opt {
            let drum_names: Vec<String> = if self.pitch_view_mode == PitchViewMode::DrumKit {
                project
                    .track(track_id)
                    .and_then(|track| track.clap_instrument.as_ref())
                    .filter(|cfg| cfg.plugin_id == daw_plugins::DRUM_RACK_ID)
                    .map(|cfg| {
                        daw_engine::sample_refs::pad_metas(&cfg.state_blob)
                            .iter()
                            .map(|meta| meta.name.clone())
                            .collect()
                    })
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            self.paint_and_handle_pitch_gutter(
                ui,
                track_id,
                editor_focus,
                gutter_rect,
                &gutter_resp,
                scroll_offset.y,
                &drum_names,
                project
                    .clip(track_id, clip_id)
                    .map_or(&[], |c| c.notes.as_slice()),
                &mut out,
            );
            // The gutter painted over the left half of hits on the first beat.
            let mut reach = gutter_rect;
            reach.min.x = reach.max.x - paint::EDGE_HIT_REACH;
            ui.painter_at(reach).extend(self.edge_hits.drain(..));
        }

        ui.add_space(4.0);

        // 3. Bottom lane (velocity stems or a MIDI controller lane) aligned
        // horizontally with `grid_viewport_rect` & `scroll_offset.x`.
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            let label_rect = egui::Rect::from_min_size(
                ui.cursor().min,
                egui::vec2(gutter_width, velocity_height),
            );
            let lp = ui.painter_at(label_rect);
            lp.rect_filled(label_rect, 0.0, theme::palette::sunken());
            ui.allocate_ui_with_layout(
                egui::vec2(gutter_width, velocity_height),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    theme::Dropdown::new(
                        "piano_roll_controller_lane",
                        self.controller_lane.short(),
                    )
                    .small()
                    .width(gutter_width)
                    .tooltip("Bottom lane: velocity stems or an editable MIDI controller lane")
                    .show(ui, |ui| {
                        ui.set_min_width(190.0);
                        ui.checkbox(&mut self.follow_note_channel,"Follow selected note channel").on_hover_text("Draw and edit only this note’s MIDI channel. MPE tracks always follow the selected note.");
                        for lane in ControllerLane::ALL {
                            if ui
                                .selectable_label(self.controller_lane == lane, lane.label())
                                .clicked()
                            {
                                self.controller_lane = lane;
                                *editor_focus = EditorFocus::PianoRoll;
                                ui.close();
                            }
                        }
                    });
                },
            );

            let vel_w = grid_viewport_rect
                .width()
                .max(ui.available_width())
                .max(100.0);
            let (vel_rect, vel_resp) = ui.allocate_exact_size(
                egui::vec2(vel_w, velocity_height),
                egui::Sense::click_and_drag(),
            );
            if self.controller_lane == ControllerLane::Velocity {
                self.paint_and_handle_velocity_lane(
                    ui,
                    project,
                    track_id,
                    clip_id,
                    editor_focus,
                    vel_rect,
                    &vel_resp,
                    scroll_offset.x,
                    px_per_tick,
                    clip_length_ticks,
                    &mut out,
                );
            } else {
                self.paint_and_handle_controller_lane(
                    ui,
                    project,
                    track_id,
                    clip_id,
                    editor_focus,
                    vel_rect,
                    &vel_resp,
                    scroll_offset.x,
                    px_per_tick,
                    snap_step,
                    &mut out,
                );
            }
            if finish_grid_drag {
                self.release_drag(&mut out);
            }
        });

        if let Some(id) = command {
            let paste_at = paste_anchor(
                playhead_tick,
                clip_start_tick,
                clip_editable_ticks,
                &meter,
                self.snap,
            );
            self.apply_command(
                id,
                ui.ctx(),
                project,
                track_id,
                clip_id,
                paste_at,
                snap_step,
                &mut out,
            );
        }
        // Editing shortcuts when the piano roll has exclusive keyboard focus.
        if editor_focus.owns_shortcuts(EditorFocus::PianoRoll, ui.ctx(), note_has_focus) {
            {
                for (id, tool) in [
                    (Id::EditTool, NoteTool::Edit),
                    (Id::DrawTool, NoteTool::Draw),
                    (Id::EraseTool, NoteTool::Erase),
                ] {
                    if id.pressed(ui) {
                        self.tool = tool;
                    }
                }
            }
            let modifiers = ui.input(|i| i.modifiers);
            if !self.selected_notes.is_empty()
                && (modifiers.is_none() || modifiers == egui::Modifiers::SHIFT)
                && !theme::slider_has_focus(ui.ctx())
                && let Some(key) = [
                    egui::Key::ArrowUp,
                    egui::Key::ArrowDown,
                    egui::Key::ArrowLeft,
                    egui::Key::ArrowRight,
                ]
                .into_iter()
                .find(|&key| ui.input_mut(|i| i.consume_key(modifiers, key)))
                && let Some(track_channel) = project.track(track_id).map(|t| t.midi_output_channel)
                && let Some(clip) = project.clip_mut(track_id, clip_id)
            {
                self.flush_pending_click_audition(&mut out);
                let editable_len = editable_clip_ticks(clip);
                // A phrase is a rigid selection. Only move as far as its
                // first/last member can go without changing the rhythm.
                let mut delta = snap_step.max(1);
                if matches!(key, egui::Key::ArrowLeft | egui::Key::ArrowRight) {
                    for n in clip
                        .notes
                        .iter()
                        .filter(|n| self.selected_notes.contains(&n.id))
                    {
                        let limit = if n.duration_ticks >= editable_len {
                            editable_len.saturating_sub(1)
                        } else {
                            editable_len.saturating_sub(n.duration_ticks)
                        };
                        delta = delta.min(if key == egui::Key::ArrowLeft {
                            n.start_tick
                        } else {
                            limit.saturating_sub(n.start_tick)
                        });
                    }
                }
                let mut moves = Vec::new();
                let mut preview = None;
                for note in clip
                    .notes
                    .iter_mut()
                    .filter(|n| self.selected_notes.contains(&n.id))
                {
                    let old = *note;
                    let step = if modifiers.shift { 12 } else { 1 };
                    match key {
                        egui::Key::ArrowUp => {
                            note.pitch = if self.scale_lock && step == 1 {
                                match self.scale {
                                    Some((root, kind)) => {
                                        next_scale_pitch(note.pitch, root, kind, true)
                                    }
                                    None => note.pitch.saturating_add(step).min(127),
                                }
                            } else {
                                self.locked_pitch(note.pitch.saturating_add(step).min(127))
                            };
                        }
                        egui::Key::ArrowDown => {
                            note.pitch = if self.scale_lock && step == 1 {
                                match self.scale {
                                    Some((root, kind)) => {
                                        next_scale_pitch(note.pitch, root, kind, false)
                                    }
                                    None => note.pitch.saturating_sub(step),
                                }
                            } else {
                                self.locked_pitch(note.pitch.saturating_sub(step))
                            };
                        }
                        egui::Key::ArrowLeft => {
                            note.start_tick = note.start_tick.saturating_sub(delta)
                        }
                        _ => note.start_tick = note.start_tick.saturating_add(delta),
                    }
                    if old.pitch != note.pitch {
                        // Arrow-stepped pitches under Scale Lock stay on
                        // visible rows in folded/drum views.
                        note.pitch = self.constrain_visible_pitch(note.pitch);
                    }
                    if old.pitch != note.pitch {
                        preview = Some((note.pitch, note.velocity));
                    }
                    out.sequence_dirty |= old != *note;
                    if old != *note && !clip.control_events.is_empty() {
                        moves.push((old, *note));
                    }
                }
                move_poly_pressure(clip, &moves, track_channel);
                if let Some((pitch, vel)) = preview {
                    out.audition_events.push((track_id, true, pitch, vel));
                    self.pending_click_audition = Some((track_id, pitch, ui_time + 0.15));
                    ui.ctx().request_repaint_after(Duration::from_millis(150));
                }
                out.discrete_edited |= out.sequence_dirty;
            }
            let edit = clipboard::edit_shortcuts(ui);
            let delete = Id::Delete.pressed(ui);
            let action = if edit.select_all {
                Some(NoteAction::SelectAll)
            } else if edit.cut {
                Some(NoteAction::Cut)
            } else if edit.copy {
                Some(NoteAction::Copy)
            } else if delete {
                Some(NoteAction::Delete)
            } else if edit.duplicate {
                Some(NoteAction::Duplicate)
            } else if Id::Quantize.pressed(ui) {
                Some(NoteAction::Quantize)
            } else if Id::Chop.consume(ui.ctx()) {
                Some(NoteAction::Chop)
            } else {
                edit.paste.map(NoteAction::Paste)
            };
            if let Some(action) = action {
                let paste_at = paste_anchor(
                    playhead_tick,
                    clip_start_tick,
                    clip_editable_ticks,
                    &meter,
                    self.snap,
                );
                self.apply_note_action(
                    ui.ctx(),
                    project,
                    track_id,
                    clip_id,
                    action,
                    paste_at,
                    snap_step,
                    &mut out,
                );
            }
        }

        out.gesture_active |= matches!(
            self.drag,
            PianoDrag::Creating { .. }
                | PianoDrag::Moving { .. }
                | PianoDrag::Resizing { .. }
                | PianoDrag::EditingVelocity
                | PianoDrag::EditingController { .. }
                | PianoDrag::Erasing { .. }
                | PianoDrag::DrumPaint { .. }
                | PianoDrag::StepVelocity { .. }
        );

        theme::pane_focus_frame(ui, pane_top, *editor_focus == EditorFocus::PianoRoll);
        out
    }

    /// Ends the drag once the button is up: stops its audition note and
    /// marks a paint or erase stroke as one edit.
    fn release_drag(&mut self, out: &mut PianoRollOutput) {
        match std::mem::replace(&mut self.drag, PianoDrag::None) {
            PianoDrag::AuditioningKey { track_id, pitch }
            | PianoDrag::Creating {
                track_id, pitch, ..
            }
            | PianoDrag::Moving {
                track_id,
                auditioned_pitch: pitch,
                ..
            }
            | PianoDrag::StepVelocity {
                track_id, pitch, ..
            } => {
                out.audition_events.push((track_id, false, pitch, 0));
            }
            PianoDrag::DrumPaint {
                track_id,
                pitch,
                erase,
                changed,
                ..
            } => {
                if !erase {
                    out.audition_events.push((track_id, false, pitch, 0));
                }
                out.discrete_edited |= changed;
            }
            PianoDrag::Erasing { erased } => out.discrete_edited |= erased,
            // The velocity/controller lanes apply their ramps on release.
            line @ PianoDrag::VelocityLine { .. } => self.drag = line,
            ramp @ PianoDrag::ControllerRamp { .. } => self.drag = ramp,
            PianoDrag::None
            | PianoDrag::Resizing { .. }
            | PianoDrag::EditingVelocity
            | PianoDrag::EditingController { .. }
            | PianoDrag::Marquee { .. } => {}
        }
    }
}
