use super::*;

#[derive(Debug, Clone)]
pub(super) enum PianoDrag {
    None,
    AuditioningKey {
        track_id: u64,
        pitch: u8,
    },
    Creating {
        track_id: u64,
        note_id: u64,
        anchor_tick: u64,
        pitch: u8,
    },
    Moving {
        track_id: u64,
        anchor_tick: u64,
        anchor_pitch: u8,
        initial_positions: Vec<(u64, u64, u8)>,
        min_start: u64,
        last_delta_ticks: i64,
        last_delta_pitch: i16,
        auditioned_pitch: u8,
    },
    /// Resizes every selected note by the grabbed note's length change.
    Resizing {
        note_id: u64,
        anchor_tick: u64,
        /// `(note_id, start_tick, original duration)` for each selected note.
        initial: Vec<(u64, u64, u64)>,
    },
    EditingVelocity,
    /// Dragging (or pressing) a point in a controller lane.
    EditingController {
        point_id: u64,
    },
    /// Rubber-band selection; positions are relative to the grid's top-left corner.
    Marquee {
        origin: egui::Vec2,
        current: egui::Vec2,
        base: Vec<u64>,
    },
    /// Erase tool held down; `erased` is set once a note was deleted.
    Erasing {
        erased: bool,
    },
    /// Shift+drag in the velocity lane: a straight ramp between two lane points.
    VelocityLine {
        from: egui::Pos2,
        to: egui::Pos2,
    },
    /// Shift+drag in a smooth controller lane: draw a linear ramp of points.
    ControllerRamp {
        from: egui::Pos2,
        to: egui::Pos2,
    },
    /// DrumKit Draw-mode paint drag: horizontal drag paints new hits
    /// (`erase == false`) or erases existing ones along one pitch row.
    DrumPaint {
        track_id: u64,
        pitch: u8,
        channel: Option<u8>,
        erase: bool,
        last_tick: u64,
        changed: bool,
    },
    /// DrumKit step mode: vertical drag adjusts a hit's velocity.
    /// `track_id`/`pitch` identify the auditioned note released on pointer-up.
    StepVelocity {
        track_id: u64,
        pitch: u8,
        note_id: u64,
        origin_y: f32,
        start_vel: u8,
    },
}

impl PianoRollView {
    /// Ctrl+wheel zooms time and Ctrl+Shift+wheel zooms pitch rows, keeping the
    /// point under the mouse fixed.
    pub(super) fn apply_wheel_zoom(&mut self, ui: &egui::Ui, ticks_per_beat: u64) {
        let Some((viewport, offset)) = self.last_viewport else {
            return;
        };
        let (zoom, pointer, shift) =
            ui.input(|i| (i.zoom_delta(), i.pointer.hover_pos(), i.modifiers.shift));
        let Some(pointer) = pointer.filter(|p| viewport.contains(*p)) else {
            return;
        };
        if (zoom - 1.0).abs() < 1e-4 {
            return;
        }
        let local = pointer - viewport.min;
        if shift {
            let row = (offset.y + local.y) / self.row_height;
            self.row_height = (self.row_height * zoom).clamp(10.0, 26.0);
            self.pending_scroll.1 = Some(row * self.row_height - local.y);
        } else {
            let tick = (offset.x + local.x) / (self.pixels_per_beat / ticks_per_beat as f32);
            self.pixels_per_beat = (self.pixels_per_beat * zoom).clamp(32.0, 240.0);
            let px_per_tick = self.pixels_per_beat / ticks_per_beat as f32;
            self.pending_scroll.0 = Some(tick * px_per_tick - local.x);
        }
    }

    /// Scrolls the grid while a selection box or note drag is held near its edges.
    pub(super) fn apply_edge_autoscroll(&mut self, ui: &egui::Ui) {
        let dragging = matches!(
            self.drag,
            PianoDrag::Marquee { .. }
                | PianoDrag::Moving { .. }
                | PianoDrag::Creating { .. }
                | PianoDrag::Resizing { .. }
        );
        let Some((viewport, offset)) = self.last_viewport.filter(|_| dragging) else {
            return;
        };
        let Some(pointer) = ui.input(|i| i.pointer.interact_pos()) else {
            return;
        };
        let dt = ui.input(|i| i.stable_dt).clamp(0.0, 0.05);
        const EDGE: f32 = 28.0;
        const SPEED: f32 = 900.0; // points per second at (and beyond) the edge
        let push = |pos: f32, low: f32, high: f32| -> f32 {
            if pos < low + EDGE {
                -((low + EDGE - pos) / EDGE).min(2.0)
            } else if pos > high - EDGE {
                ((pos - (high - EDGE)) / EDGE).min(2.0)
            } else {
                0.0
            }
        };
        let dx = push(pointer.x, viewport.left(), viewport.right()) * SPEED * dt;
        let dy = push(pointer.y, viewport.top(), viewport.bottom()) * SPEED * dt;
        if dx != 0.0 {
            self.pending_scroll.0 = Some((offset.x + dx).max(0.0));
        }
        if dy != 0.0 {
            self.pending_scroll.1 = Some((offset.y + dy).max(0.0));
        }
        if dx != 0.0 || dy != 0.0 {
            ui.ctx().request_repaint();
        }
    }
}

impl PianoRollView {
    pub(super) fn flush_pending_click_audition(&mut self, out: &mut PianoRollOutput) {
        if let Some((tid, pitch, _)) = self.pending_click_audition.take() {
            out.audition_events.push((tid, false, pitch, 0));
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn handle_grid_interactions(
        &mut self,
        ui: &egui::Ui,
        project: &mut Project,
        track_id: u64,
        clip_id: u64,
        editor_focus: &mut EditorFocus,
        grid_rect: egui::Rect,
        grid_resp: &egui::Response,
        px_per_tick: f32,
        snap_step: u64,
        playhead_tick: u64,
        ui_time: f64,
        out: &mut PianoRollOutput,
    ) {
        let meter = project.signature_map();
        let origin = project.clip(track_id, clip_id).map_or(0, |c| c.start_tick);
        let division = self.snap;
        let floor = |tick: u64| {
            meter
                .floor(origin.saturating_add(tick), division)
                .saturating_sub(origin)
        };
        let snap = |tick: u64| {
            meter
                .snap(origin.saturating_add(tick), division)
                .saturating_sub(origin)
        };
        let min_note_len = |local: u64| {
            let tick = origin.saturating_add(local);
            meter.next(tick, division).saturating_sub(tick).max(60)
        };
        // All creation/move/resize clamps below use the editable bound:
        // on looped clips that is the first cycle, not the full length.
        let clip_len = project
            .clip(track_id, clip_id)
            .map_or(0, editable_clip_ticks);

        // Hover feedback: the tool's cursor, and the note's name and velocity after a short rest.
        if let Some(hover_pos) = grid_resp.hover_pos()
            && let Some(clip) = project.clip(track_id, clip_id)
        {
            let hit = find_note_hit(
                &clip.notes,
                grid_rect,
                px_per_tick,
                self.row_height,
                &self.visible_pitches,
                self.pitch_view_mode == PitchViewMode::DrumKit,
                hover_pos,
            );
            let cursor = match (self.tool, hit) {
                (NoteTool::Erase, _) => Some(egui::CursorIcon::NotAllowed),
                (_, Some((_, true))) => Some(egui::CursorIcon::ResizeHorizontal),
                (_, Some((_, false))) => Some(egui::CursorIcon::Grab),
                (NoteTool::Draw, None) => Some(egui::CursorIcon::Crosshair),
                (NoteTool::Edit, None) => None,
            };
            if let Some(cursor) = cursor {
                ui.ctx().set_cursor_icon(cursor);
            }
            if let Some((note, _)) = hit
                && matches!(self.drag, PianoDrag::None)
                && !ui.input(|i| i.pointer.any_down())
            {
                if ui.input(|i| i.pointer.time_since_last_movement()) >= NOTE_TIP_DELAY {
                    egui::Tooltip::always_open(
                        ui.ctx().clone(),
                        ui.layer_id(),
                        egui::Id::unique("piano_note_hover_tip"),
                        egui::PopupAnchor::Pointer,
                    )
                    .show(|ui| {
                        ui.label(format!(
                            "{}  ·  velocity {}",
                            pitch_name(note.pitch),
                            note.velocity
                        ));
                    });
                } else {
                    ui.ctx()
                        .request_repaint_after(Duration::from_secs_f32(NOTE_TIP_DELAY));
                }
            }
        }

        // Right-click selects the note and opens its editing menu.
        if grid_resp.secondary_clicked()
            && let Some(pos) = grid_resp.interact_pointer_pos()
        {
            focus_piano_roll(ui, editor_focus);
            if let Some(note_id) = project
                .clip(track_id, clip_id)
                .and_then(|c| {
                    find_note_hit(
                        &c.notes,
                        grid_rect,
                        px_per_tick,
                        self.row_height,
                        &self.visible_pitches,
                        self.pitch_view_mode == PitchViewMode::DrumKit,
                        pos,
                    )
                })
                .map(|(n, _)| n.id)
                && !self.selected_notes.contains(&note_id)
            {
                self.selected_notes.clear();
                self.selected_notes.push(note_id);
            }
        }
        grid_resp.context_menu(|ui| {
            self.draw_notes_menu(
                ui,
                project,
                track_id,
                clip_id,
                editor_focus,
                playhead_tick,
                snap_step,
                out,
            );
        });

        // Erase tool: every note the pointer touches while the button is held is deleted.
        if self.tool == NoteTool::Erase {
            let erasing = matches!(self.drag, PianoDrag::Erasing { .. });
            let held = ui.input(|i| i.pointer.primary_down())
                && (erasing || grid_resp.is_pointer_button_down_on());
            if held && let Some(pos) = ui.input(|i| i.pointer.interact_pos()) {
                focus_piano_roll(ui, editor_focus);
                if !erasing {
                    self.flush_pending_click_audition(out);
                    self.selected_notes.clear();
                    self.drag = PianoDrag::Erasing { erased: false };
                }
                let hit = project
                    .clip(track_id, clip_id)
                    .and_then(|c| {
                        find_note_hit(
                            &c.notes,
                            grid_rect,
                            px_per_tick,
                            self.row_height,
                            &self.visible_pitches,
                            self.pitch_view_mode == PitchViewMode::DrumKit,
                            pos,
                        )
                    })
                    .map(|(note, _)| note.id);
                if let Some(id) = hit
                    && project.delete_notes(track_id, clip_id, &[id]) > 0
                {
                    out.sequence_dirty = true;
                    self.drag = PianoDrag::Erasing { erased: true };
                }
            }
            return;
        }

        // Start click/drag gesture on drag start (skip subsequent clicked() on same press).
        if grid_resp.drag_started()
            && let Some(pos) = ui
                .input(|i| i.pointer.press_origin())
                .or_else(|| grid_resp.interact_pointer_pos())
        {
            self.handled_press_as_drag = true;
            self.deselected_channel = None;
            let draw_channel = self.draw_channel(project, track_id, clip_id);
            focus_piano_roll(ui, editor_focus);
            self.flush_pending_click_audition(out);

            let shift = ui.input(|i| i.modifiers.shift);
            let hit = project.clip(track_id, clip_id).and_then(|c| {
                find_note_hit(
                    &c.notes,
                    grid_rect,
                    px_per_tick,
                    self.row_height,
                    &self.visible_pitches,
                    self.pitch_view_mode == PitchViewMode::DrumKit,
                    pos,
                )
                .map(|(n, is_resize)| (*n, is_resize))
            });

            if let Some((note, is_resize)) = hit {
                let drum_draw =
                    self.tool == NoteTool::Draw && self.pitch_view_mode == PitchViewMode::DrumKit;
                let mut drum_handled = false;
                if drum_draw && shift && !is_resize {
                    // Drum-mode Shift+click cycles velocity 61→104→125,
                    // with an audio preview of the new velocity.
                    let next = cycle_drum_velocity(note.velocity);
                    if project.set_note_velocity(track_id, clip_id, note.id, next) {
                        out.sequence_dirty = true;
                        out.discrete_edited = true;
                        out.audition_events.push((track_id, true, note.pitch, next));
                        self.pending_click_audition =
                            Some((track_id, note.pitch, ui_time + CLICK_AUDITION_SECS));
                        ui.ctx().request_repaint_after(Duration::from_millis(16));
                        self.selected_notes = vec![note.id];
                    }
                    drum_handled = true;
                } else if drum_draw && !self.drum_step_mode && !is_resize {
                    // Drum Draw paint drag starting on a hit erases along
                    // the row as one undo gesture (discrete on release).
                    if project.delete_notes(track_id, clip_id, &[note.id]) > 0 {
                        out.sequence_dirty = true;
                    }
                    self.selected_notes.clear();
                    self.drag = PianoDrag::DrumPaint {
                        track_id,
                        pitch: note.pitch,
                        channel: note.channel,
                        erase: true,
                        last_tick: note.start_tick,
                        changed: true,
                    };
                    drum_handled = true;
                } else if self.drum_step_mode
                    && self.pitch_view_mode == PitchViewMode::DrumKit
                    && !is_resize
                {
                    self.selected_notes = vec![note.id];
                    self.drag = PianoDrag::StepVelocity {
                        track_id,
                        pitch: note.pitch,
                        note_id: note.id,
                        origin_y: pos.y,
                        start_vel: note.velocity,
                    };
                } else if shift {
                    if let Some(idx) = self.selected_notes.iter().position(|&id| id == note.id) {
                        self.selected_notes.remove(idx);
                    } else {
                        self.selected_notes.push(note.id);
                    }
                } else if !self.selected_notes.contains(&note.id) {
                    self.selected_notes.clear();
                    self.selected_notes.push(note.id);
                }

                // Step-velocity / drum paint-cycle own this press: never fall
                // through to the resize/move setup below (it would overwrite
                // the drag).
                let step_velocity_active =
                    drum_handled || matches!(self.drag, PianoDrag::StepVelocity { .. });
                if !step_velocity_active && is_resize && self.selected_notes.contains(&note.id) {
                    let initial = project
                        .clip(track_id, clip_id)
                        .map(|c| {
                            c.notes
                                .iter()
                                .filter(|n| self.selected_notes.contains(&n.id))
                                .map(|n| (n.id, n.start_tick, n.duration_ticks))
                                .collect()
                        })
                        .unwrap_or_default();
                    self.drag = PianoDrag::Resizing {
                        note_id: note.id,
                        anchor_tick: x_to_tick(grid_rect.left(), pos.x, px_per_tick),
                        initial,
                    };
                } else if !step_velocity_active && self.selected_notes.contains(&note.id) {
                    let initial_positions: Vec<(u64, u64, u8)> = project
                        .clip(track_id, clip_id)
                        .map(|c| {
                            c.notes
                                .iter()
                                .filter(|n| self.selected_notes.contains(&n.id))
                                .map(|n| (n.id, n.start_tick, n.pitch))
                                .collect()
                        })
                        .unwrap_or_default();

                    if !initial_positions.is_empty() {
                        let min_start = initial_positions.iter().map(|p| p.1).min().unwrap_or(0);
                        let anchor_tick = x_to_tick(grid_rect.left(), pos.x, px_per_tick);
                        let anchor_pitch = y_to_pitch(
                            grid_rect.top(),
                            pos.y,
                            self.row_height,
                            &self.visible_pitches,
                        );
                        out.audition_events
                            .push((track_id, true, note.pitch, note.velocity));
                        self.drag = PianoDrag::Moving {
                            track_id,
                            anchor_tick,
                            anchor_pitch,
                            initial_positions,
                            min_start,
                            last_delta_ticks: 0,
                            last_delta_pitch: 0,
                            auditioned_pitch: note.pitch,
                        };
                    }
                }
            } else if self.drum_step_mode && self.pitch_view_mode == PitchViewMode::DrumKit {
                // Step mode: a press on an empty cell inserts a hit at once;
                // dragging vertically then adjusts its velocity.
                self.selected_notes.clear();
                let raw_tick = x_to_tick(grid_rect.left(), pos.x, px_per_tick);
                if raw_tick < clip_len {
                    let start_tick = floor(raw_tick);
                    let pitch = y_to_pitch(
                        grid_rect.top(),
                        pos.y,
                        self.row_height,
                        &self.visible_pitches,
                    );
                    let dur = self
                        .last_duration_ticks
                        .max(min_note_len(start_tick))
                        .min(clip_len - start_tick);
                    if let Some(new_id) = project.add_note_with_channel(
                        track_id,
                        clip_id,
                        pitch,
                        100,
                        start_tick,
                        dur,
                        draw_channel,
                    ) {
                        self.selected_notes.push(new_id);
                        out.sequence_dirty = true;
                        // No discrete snapshot here: StepVelocity reports
                        // gesture_active, so creation + velocity drags
                        // coalesce into one undo step on release.
                        out.audition_events.push((track_id, true, pitch, 100));
                        self.drag = PianoDrag::StepVelocity {
                            track_id,
                            pitch,
                            note_id: new_id,
                            origin_y: pos.y,
                            start_vel: 100,
                        };
                    }
                }
            } else if self.tool == NoteTool::Draw
                && self.pitch_view_mode == PitchViewMode::DrumKit
                && !self.drum_step_mode
            {
                // Drum Draw paint: a press on an empty cell paints a hit;
                // dragging horizontally paints more along the same row.
                self.selected_notes.clear();
                let raw_tick = x_to_tick(grid_rect.left(), pos.x, px_per_tick);
                if raw_tick < clip_len {
                    let start_tick = floor(raw_tick);
                    let pitch = y_to_pitch(
                        grid_rect.top(),
                        pos.y,
                        self.row_height,
                        &self.visible_pitches,
                    );
                    let dur = self
                        .last_duration_ticks
                        .max(min_note_len(start_tick))
                        .min(clip_len - start_tick);
                    if let Some(new_id) = project.add_note_with_channel(
                        track_id,
                        clip_id,
                        pitch,
                        100,
                        start_tick,
                        dur,
                        draw_channel,
                    ) {
                        self.selected_notes.push(new_id);
                        out.sequence_dirty = true;
                        out.audition_events.push((track_id, true, pitch, 100));
                        self.drag = PianoDrag::DrumPaint {
                            track_id,
                            pitch,
                            channel: draw_channel,
                            erase: false,
                            last_tick: start_tick,
                            changed: true,
                        };
                    }
                }
            } else if !ui.input(|i| i.modifiers.alt) && self.tool != NoteTool::Draw {
                // Drag on empty space draws a selection box (Shift adds to the selection).
                let base = if shift {
                    self.selected_notes.clone()
                } else {
                    self.selected_notes.clear();
                    Vec::new()
                };
                let origin = pos - grid_rect.min;
                self.drag = PianoDrag::Marquee {
                    origin,
                    current: origin,
                    base,
                };
            } else {
                // Alt+drag (or the Draw tool) on empty space draws a snapped note with its length.
                self.selected_notes.clear();
                let raw_tick = x_to_tick(grid_rect.left(), pos.x, px_per_tick);
                if raw_tick >= clip_len {
                    return;
                }
                let start_tick = floor(raw_tick);
                let pitch = self.locked_pitch(y_to_pitch(
                    grid_rect.top(),
                    pos.y,
                    self.row_height,
                    &self.visible_pitches,
                ));
                let default_dur = self
                    .last_duration_ticks
                    .max(min_note_len(start_tick))
                    .min(clip_len - start_tick);
                if let Some(new_id) = project.add_note_with_channel(
                    track_id,
                    clip_id,
                    pitch,
                    100,
                    start_tick,
                    default_dur,
                    draw_channel,
                ) {
                    self.selected_notes.push(new_id);
                    out.sequence_dirty = true;
                    out.audition_events.push((track_id, true, pitch, 100));
                    self.drag = PianoDrag::Creating {
                        track_id,
                        note_id: new_id,
                        anchor_tick: start_tick,
                        pitch,
                    };
                }
            }
            return;
        }

        // Pure single click without drag (guard against drag_started double-fire).
        if grid_resp.clicked()
            && !self.handled_press_as_drag
            && let Some(pos) = grid_resp.interact_pointer_pos()
        {
            focus_piano_roll(ui, editor_focus);
            self.flush_pending_click_audition(out);
            let previous = self.deselected_channel.take();
            let draw_channel = if grid_resp.double_clicked()
                && self.selected_notes.is_empty()
                && self.follows_channel(project, track_id)
            {
                previous
            } else {
                self.draw_channel(project, track_id, clip_id)
            };
            let shift = ui.input(|i| i.modifiers.shift);
            let hit = project.clip(track_id, clip_id).and_then(|c| {
                find_note_hit(
                    &c.notes,
                    grid_rect,
                    px_per_tick,
                    self.row_height,
                    &self.visible_pitches,
                    self.pitch_view_mode == PitchViewMode::DrumKit,
                    pos,
                )
                .map(|(n, _)| *n)
            });

            if hit.is_none()
                && self.show_ghosts
                && grid_resp.double_clicked()
                && let Some(active) = project.clip(track_id, clip_id)
            {
                // No active-clip note hit: a double-click on a ghost note
                // switches editing to that clip.
                let abs_tick = active.start_tick + x_to_tick(grid_rect.left(), pos.x, px_per_tick);
                let pitch = y_to_pitch(
                    grid_rect.top(),
                    pos.y,
                    self.row_height,
                    &self.visible_pitches,
                );
                for track in &project.tracks {
                    if track.is_frozen() {
                        continue;
                    }
                    for clip in &track.clips {
                        if track.id == track_id && clip.id == clip_id || clip.muted {
                            continue;
                        }
                        if clip.effective_note_occurrences().iter().any(
                            |(n, occ_start, occ_end)| {
                                n.pitch == pitch
                                    && clip.start_tick + occ_start <= abs_tick
                                    && abs_tick < clip.start_tick + occ_end
                            },
                        ) {
                            out.switch_clip = Some((track.id, clip.id));
                            // Handled: don't fall through to draw a note here.
                            return;
                        }
                    }
                }
            }
            if let Some(note) = hit {
                if shift
                    && self.tool == NoteTool::Draw
                    && self.pitch_view_mode == PitchViewMode::DrumKit
                {
                    // Drum-mode Shift+click cycles velocity with preview.
                    let next = cycle_drum_velocity(note.velocity);
                    if project.set_note_velocity(track_id, clip_id, note.id, next) {
                        out.sequence_dirty = true;
                        out.discrete_edited = true;
                        out.audition_events.push((track_id, true, note.pitch, next));
                        self.pending_click_audition =
                            Some((track_id, note.pitch, ui_time + CLICK_AUDITION_SECS));
                        ui.ctx().request_repaint_after(Duration::from_millis(16));
                        self.selected_notes = vec![note.id];
                    }
                } else if self.drum_step_mode && self.pitch_view_mode == PitchViewMode::DrumKit {
                    // Step mode: a plain click on a hit removes it.
                    if project.delete_notes(track_id, clip_id, &[note.id]) > 0 {
                        out.sequence_dirty = true;
                        out.discrete_edited = true;
                        self.selected_notes.retain(|&id| id != note.id);
                    }
                } else if shift {
                    if let Some(idx) = self.selected_notes.iter().position(|&id| id == note.id) {
                        self.selected_notes.remove(idx);
                    } else {
                        self.selected_notes.push(note.id);
                    }
                } else {
                    self.selected_notes.clear();
                    self.selected_notes.push(note.id);
                }
            } else if shift {
                // Shift-click on empty grid deselects without drawing.
                self.selected_notes.clear();
            } else if self.drum_step_mode && self.pitch_view_mode == PitchViewMode::DrumKit {
                // Plain single-click on an empty drum cell adds a hit.
                self.selected_notes.clear();
                let raw_tick = x_to_tick(grid_rect.left(), pos.x, px_per_tick);
                if raw_tick < clip_len {
                    let start_tick = floor(raw_tick);
                    let pitch = y_to_pitch(
                        grid_rect.top(),
                        pos.y,
                        self.row_height,
                        &self.visible_pitches,
                    );
                    let dur = self
                        .last_duration_ticks
                        .max(min_note_len(start_tick))
                        .min(clip_len - start_tick);
                    if let Some(new_id) = project.add_note_with_channel(
                        track_id,
                        clip_id,
                        pitch,
                        100,
                        start_tick,
                        dur,
                        draw_channel,
                    ) {
                        self.selected_notes.push(new_id);
                        out.sequence_dirty = true;
                        out.discrete_edited = true;
                        out.audition_events.push((track_id, true, pitch, 100));
                        self.drag = PianoDrag::StepVelocity {
                            track_id,
                            pitch,
                            note_id: new_id,
                            origin_y: pos.y,
                            start_vel: 100,
                        };
                    }
                }
            } else if self.tool == NoteTool::Draw
                || grid_resp.double_clicked()
                || self.selected_notes.is_empty()
            {
                // The Draw tool draws on a plain click. In Edit a plain click
                // draws when nothing is selected (else it only deselects,
                // below), and a double-click always draws. Drag on empty grid
                // to box-select.
                let keep_selected = self.tool == NoteTool::Draw || grid_resp.double_clicked();
                self.selected_notes.clear();
                let raw_tick = x_to_tick(grid_rect.left(), pos.x, px_per_tick);
                if raw_tick >= clip_len {
                    return;
                }
                let start_tick = floor(raw_tick);
                let pitch = self.locked_pitch(y_to_pitch(
                    grid_rect.top(),
                    pos.y,
                    self.row_height,
                    &self.visible_pitches,
                ));
                let default_dur = self
                    .last_duration_ticks
                    .max(min_note_len(start_tick))
                    .min(clip_len - start_tick);
                if let Some(new_id) = project.add_note_with_channel(
                    track_id,
                    clip_id,
                    pitch,
                    100,
                    start_tick,
                    default_dur,
                    draw_channel,
                ) {
                    // A single Edit-tool click leaves the new note unselected,
                    // so the next click places another note instead of
                    // deselecting this one.
                    if keep_selected {
                        self.selected_notes.push(new_id);
                    }
                    out.sequence_dirty = true;
                    out.discrete_edited = true;
                    out.audition_events.push((track_id, true, pitch, 100));
                    self.pending_click_audition =
                        Some((track_id, pitch, ui_time + CLICK_AUDITION_SECS));
                    ui.ctx().request_repaint_after(Duration::from_millis(16));
                }
            } else {
                // Edit tool: a plain click on empty grid deselects.
                self.deselected_channel = draw_channel;
                self.selected_notes.clear();
            }
            return;
        }

        // Active drag updates.
        if (grid_resp.dragged()
            || (grid_resp.drag_stopped()
                && matches!(
                    self.drag,
                    PianoDrag::Moving { .. }
                        | PianoDrag::Resizing { .. }
                        | PianoDrag::Creating { .. }
                        | PianoDrag::StepVelocity { .. }
                        | PianoDrag::DrumPaint { .. }
                )))
            && let Some(pos) = grid_resp.interact_pointer_pos()
        {
            let pointer_tick = x_to_tick(grid_rect.left(), pos.x, px_per_tick);
            let pointer_pitch = self.locked_pitch(y_to_pitch(
                grid_rect.top(),
                pos.y,
                self.row_height,
                &self.visible_pitches,
            ));
            // Captured before the drag borrow: Scale Lock snapping for
            // moved notes inside the `Moving` arm below.
            let scale_lock = if self.scale_lock { self.scale } else { None };
            // The release frame applies its position but ends the gesture.
            let still_down = ui.input(|i| i.pointer.primary_down());

            match &mut self.drag {
                PianoDrag::Creating {
                    note_id,
                    anchor_tick,
                    ..
                } => {
                    let raw_dur = pointer_tick.saturating_sub(*anchor_tick);
                    // Alt held while sizing bypasses snap entirely (step 1), so
                    // the minimum length follows the effective step as well.
                    let bypass = ui.input(|i| i.modifiers.alt);
                    let min_len = if bypass {
                        1
                    } else {
                        min_note_len(*anchor_tick)
                    };
                    let new_dur = (if bypass {
                        raw_dur
                    } else {
                        snap(pointer_tick).saturating_sub(*anchor_tick)
                    })
                    .max(min_len)
                    .min(clip_len.saturating_sub(*anchor_tick).max(1));
                    if project.resize_note(track_id, clip_id, *note_id, new_dur) {
                        self.last_duration_ticks = new_dur;
                        out.sequence_dirty = true;
                    }
                }
                PianoDrag::DrumPaint {
                    pitch,
                    channel,
                    erase,
                    last_tick,
                    changed,
                    ..
                } => {
                    // Horizontal paint along the press row: every snapped
                    // cell between the last painted tick and the pointer
                    // gets a hit (or loses its hit when erasing).
                    let target = floor(pointer_tick).min(clip_len.saturating_sub(1));
                    if division == GridDivision::Off && *erase {
                        // With no grid, erase only actual hits in the swept
                        // range instead of scanning the clip at every tick.
                        let swept = (*last_tick).min(target)..=(*last_tick).max(target);
                        let ids: Vec<_> = project
                            .clip(track_id, clip_id)
                            .into_iter()
                            .flat_map(|clip| &clip.notes)
                            .filter(|note| note.pitch == *pitch && swept.contains(&note.start_tick))
                            .map(|note| note.id)
                            .collect();
                        if project.delete_notes(track_id, clip_id, &ids) > 0 {
                            out.sequence_dirty = true;
                            *changed = true;
                            self.selected_notes.retain(|id| !ids.contains(id));
                        }
                        *last_tick = target;
                        out.gesture_active |= *changed && still_down;
                        return;
                    }
                    let dur = self.last_duration_ticks.max(min_note_len(target));
                    let mut tick = *last_tick;
                    loop {
                        if *erase {
                            let existing = project.clip(track_id, clip_id).and_then(|clip| {
                                clip.notes
                                    .iter()
                                    .find(|note| note.pitch == *pitch && note.start_tick == tick)
                                    .map(|note| note.id)
                            });
                            if let Some(id) = existing
                                && project.delete_notes(track_id, clip_id, &[id]) > 0
                            {
                                out.sequence_dirty = true;
                                *changed = true;
                                self.selected_notes.retain(|&selected| selected != id);
                            }
                        } else {
                            let occupied = project.clip(track_id, clip_id).is_some_and(|clip| {
                                clip.notes
                                    .iter()
                                    .any(|note| note.pitch == *pitch && note.start_tick == tick)
                            });
                            if !occupied && tick < clip_len {
                                let dur = dur.min(clip_len - tick);
                                if let Some(new_id) = project.add_note_with_channel(
                                    track_id, clip_id, *pitch, 100, tick, dur, *channel,
                                ) {
                                    out.sequence_dirty = true;
                                    *changed = true;
                                    out.audition_events.push((track_id, true, *pitch, 100));
                                    self.selected_notes.push(new_id);
                                }
                            }
                        }
                        if tick == target {
                            break;
                        }
                        tick = if division == GridDivision::Off {
                            // Keep the unsnapped onset, but paint subsequent
                            // hits a sixteenth apart, never one per PPQ tick.
                            let step =
                                GridDivision::Sixteenth.ticks(project.transport.time_signature);
                            if tick.abs_diff(target) < step {
                                break;
                            }
                            if tick < target {
                                tick + step
                            } else {
                                tick - step
                            }
                        } else if tick < target {
                            meter
                                .next(origin.saturating_add(tick), division)
                                .saturating_sub(origin)
                                .min(target)
                        } else {
                            floor(tick.saturating_sub(1)).max(target)
                        };
                    }
                    // Retain the last hit, not any fraction of a paint
                    // step covered by this frame's pointer movement.
                    *last_tick = tick;
                    if *changed && still_down {
                        out.gesture_active = true;
                    }
                }
                PianoDrag::StepVelocity {
                    note_id,
                    origin_y,
                    start_vel,
                    ..
                } => {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
                    let vel = (*start_vel as i32 + ((*origin_y - pos.y) * 0.5) as i32).clamp(1, 127)
                        as u8;
                    if project.set_note_velocity(track_id, clip_id, *note_id, vel) {
                        out.sequence_dirty = true;
                        out.gesture_active |= still_down;
                    }
                }
                PianoDrag::Resizing {
                    note_id,
                    anchor_tick,
                    initial,
                } => {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                    if let Some(&(_, note_start, original)) =
                        initial.iter().find(|(id, _, _)| id == note_id)
                    {
                        // Move the original edge by the pointer delta. The handle
                        // spans several pixels, worth more ticks when zoomed out.
                        let end = note_start.saturating_add(original);
                        let target = if pointer_tick >= *anchor_tick {
                            end.saturating_add(pointer_tick - *anchor_tick)
                        } else {
                            end.saturating_sub(*anchor_tick - pointer_tick)
                        };
                        let bypass = ui.input(|i| i.modifiers.alt);
                        let min_note_len = |tick| if bypass { 1 } else { min_note_len(tick) };
                        let new_dur = (if bypass { target } else { snap(target) })
                            .saturating_sub(note_start)
                            .max(min_note_len(note_start))
                            .min(clip_len.saturating_sub(note_start).max(1));
                        let delta = new_dur as i64 - original as i64;
                        for &(id, start, duration) in initial.iter() {
                            let resized =
                                (duration as i64 + delta).max(min_note_len(start) as i64) as u64;
                            let resized = resized.min(clip_len.saturating_sub(start).max(1));
                            if project.resize_note(track_id, clip_id, id, resized) {
                                out.sequence_dirty = true;
                            }
                        }
                        self.last_duration_ticks = new_dur;
                    }
                }
                PianoDrag::Moving {
                    track_id: drag_tid,
                    anchor_tick,
                    anchor_pitch,
                    initial_positions,
                    min_start,
                    last_delta_ticks,
                    last_delta_pitch,
                    auditioned_pitch,
                } => {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                    let raw_delta_ticks = pointer_tick as i64 - *anchor_tick as i64;
                    let rightmost = initial_positions
                        .iter()
                        .map(|(_, start, _)| *start)
                        .max()
                        .unwrap_or(*min_start);
                    let max_start = clip_len
                        .saturating_sub(rightmost.saturating_sub(*min_start))
                        .saturating_sub(1);
                    let raw_target = (*min_start as i64 + raw_delta_ticks).max(0) as u64;
                    let target_min_start = if ui.input(|i| i.modifiers.alt) {
                        raw_target
                    } else {
                        snap(raw_target)
                    }
                    .min(max_start);

                    let delta_ticks =
                        (target_min_start as i64 - *min_start as i64).max(-(*min_start as i64));

                    // Vertical movement is in visible-row space: in Fold /
                    // DrumKit views a semitone delta could land a note on an
                    // invisible pitch (it would vanish mid-drag). Row deltas
                    // step through `visible_pitches`, which keeps its rows for
                    // the whole drag. In the full piano view this is identical
                    // to pitch deltas. The notes stop together when the first
                    // one reaches the edge, so a chord keeps its shape.
                    let anchor_row = pitch_row(*anchor_pitch, &self.visible_pitches) as i32;
                    let pointer_row = pitch_row(pointer_pitch, &self.visible_pitches) as i32;
                    let row_count = self.visible_pitches.len().max(1);
                    let row_of = |pitch: u8| {
                        self.visible_pitches
                            .iter()
                            .position(|&p| p == pitch)
                            .map(|row| row as i32)
                    };
                    let rows = || initial_positions.iter().filter_map(|&(_, _, p)| row_of(p));
                    let top = rows().min().unwrap_or(0);
                    let bottom = rows().max().unwrap_or(0);
                    let delta_rows =
                        (anchor_row - pointer_row).clamp(bottom - (row_count as i32 - 1), top);
                    let delta_pitch =
                        delta_rows.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;

                    if delta_ticks != *last_delta_ticks || delta_pitch != *last_delta_pitch {
                        *last_delta_ticks = delta_ticks;
                        *last_delta_pitch = delta_pitch;

                        let audition_row =
                            (anchor_row - delta_rows).clamp(0, row_count as i32 - 1) as usize;
                        let next_audition_pitch = self.visible_pitches[audition_row];
                        if next_audition_pitch != *auditioned_pitch {
                            out.audition_events
                                .push((*drag_tid, false, *auditioned_pitch, 0));
                            out.audition_events
                                .push((*drag_tid, true, next_audition_pitch, 100));
                            *auditioned_pitch = next_audition_pitch;
                        }

                        let mut moves = Vec::new();
                        for &(nid, orig_start, orig_pitch) in initial_positions.iter() {
                            let new_start = (orig_start as i64 + delta_ticks).max(0) as u64;
                            // A note with no row here only moves in time.
                            let Some(orig_row) = row_of(orig_pitch) else {
                                if project.move_note(track_id, clip_id, nid, new_start, orig_pitch)
                                {
                                    out.sequence_dirty = true;
                                }
                                continue;
                            };
                            let target_row =
                                (orig_row - delta_rows).clamp(0, row_count as i32 - 1) as usize;
                            // Scale Lock snaps every moved note, not just
                            // the pointer's row (identity when unlocked).
                            let raw_pitch = self.visible_pitches[target_row];
                            let new_pitch = match scale_lock {
                                Some((root, kind)) => {
                                    let snapped = nearest_scale_pitch(raw_pitch, root, kind);
                                    if matches!(
                                        self.pitch_view_mode,
                                        PitchViewMode::FoldUsed | PitchViewMode::DrumKit
                                    ) {
                                        constrain_to_visible(snapped, &self.visible_pitches)
                                    } else {
                                        snapped
                                    }
                                }
                                None => raw_pitch,
                            };
                            let old = project
                                .clip(track_id, clip_id)
                                .filter(|c| !c.control_events.is_empty())
                                .and_then(|c| c.notes.iter().find(|n| n.id == nid))
                                .copied();
                            if project.move_note(track_id, clip_id, nid, new_start, new_pitch) {
                                out.sequence_dirty = true;
                                if let Some(note) = old {
                                    moves.push((
                                        note,
                                        MidiNote {
                                            start_tick: new_start,
                                            pitch: new_pitch,
                                            ..note
                                        },
                                    ));
                                }
                            }
                        }
                        if let Some(clip) = project.clip_mut(track_id, clip_id) {
                            move_poly_pressure(clip, &moves);
                        }
                    }
                }
                PianoDrag::ControllerRamp { .. } => {
                    // Handled by the controller lane, not the grid.
                }
                PianoDrag::Marquee {
                    origin,
                    current,
                    base,
                } => {
                    *current = pos - grid_rect.min;
                    let band =
                        egui::Rect::from_two_pos(grid_rect.min + *origin, grid_rect.min + *current);
                    let mut selection = base.clone();
                    if let Some(clip) = project.clip(track_id, clip_id) {
                        for note in &clip.notes {
                            let hit = note_rect(
                                note,
                                grid_rect,
                                px_per_tick,
                                self.row_height,
                                &self.visible_pitches,
                            )
                            .intersects(band);
                            if hit && !selection.contains(&note.id) {
                                selection.push(note.id);
                            }
                        }
                    }
                    self.selected_notes = selection;
                }
                PianoDrag::None
                | PianoDrag::AuditioningKey { .. }
                | PianoDrag::EditingVelocity
                | PianoDrag::EditingController { .. }
                | PianoDrag::Erasing { .. }
                | PianoDrag::VelocityLine { .. } => {}
            }
        }
    }

    /// Ruler input: click or drag moves the playhead; Shift+drag draws a new loop.
    /// Returns the in-progress loop (song ticks) to preview. It never takes editor
    /// focus, so note shortcuts keep working after a seek.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn handle_ruler(
        &mut self,
        ui: &egui::Ui,
        resp: &egui::Response,
        project: &mut Project,
        viewport: egui::Rect,
        scroll_x: f32,
        px_per_tick: f32,
        clip_start_tick: u64,
        display_ticks: u64,
        out: &mut PianoRollOutput,
    ) -> Option<(u64, u64)> {
        if self.timing_locked {
            self.ruler_loop_anchor = None;
            return None;
        }
        let meter = project.signature_map();
        let song_tick = |x: f32| {
            let local = ((x - viewport.left() + scroll_x).max(0.0) / px_per_tick).round() as u64;
            clip_start_tick + local.min(display_ticks)
        };
        if resp.hovered() || resp.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if resp.drag_started() && ui.input(|i| i.modifiers.shift) {
            self.ruler_loop_anchor = ui
                .input(|i| i.pointer.press_origin())
                .map(|pos| meter.snap(song_tick(pos.x), self.snap));
        }
        if let Some(anchor) = self.ruler_loop_anchor {
            let pos = ui.input(|i| i.pointer.interact_pos())?;
            let tick = meter.snap(song_tick(pos.x), self.snap);
            let (start, mut end) = (anchor.min(tick), anchor.max(tick));
            if end == start {
                end = meter.next(start, self.snap);
            }
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
            if resp.drag_stopped() || !ui.input(|i| i.pointer.primary_down()) {
                self.ruler_loop_anchor = None;
                let region = &mut project.transport.loop_region;
                if (region.start_tick, region.end_tick, region.enabled) != (start, end, true) {
                    region.start_tick = start;
                    region.end_tick = end;
                    region.enabled = true;
                    out.loop_changed = true;
                    out.discrete_edited = true;
                }
                return None;
            }
            return Some((start, end));
        }
        if (resp.clicked() || resp.dragged())
            && let Some(pos) = resp.interact_pointer_pos()
        {
            out.seek_tick = Some(song_tick(pos.x));
        }
        None
    }
}

/// Next velocity in the drum-mode Shift+click cycle `61 → 104 → 125 → 61`
/// (a velocity below a step advances to that step).
pub(super) fn cycle_drum_velocity(velocity: u8) -> u8 {
    if velocity < 61 {
        61
    } else if velocity < 104 {
        104
    } else if velocity < 125 {
        125
    } else {
        61
    }
}
