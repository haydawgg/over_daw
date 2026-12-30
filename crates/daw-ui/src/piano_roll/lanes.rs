use super::*;

impl PianoRollView {
    /// Shift completes a partial row, or removes the row if it is already
    /// fully selected. Rebuild in clip order, without duplicate or stale IDs.
    fn select_pitch_row(&mut self, notes: &[MidiNote], pitch: u8, toggle: bool) {
        let selected: std::collections::HashSet<_> = self.selected_notes.iter().copied().collect();
        let include_row = !toggle
            || notes
                .iter()
                .any(|n| n.pitch == pitch && !selected.contains(&n.id));
        self.selected_notes = notes
            .iter()
            .filter(|n| {
                if n.pitch == pitch {
                    include_row
                } else {
                    toggle && selected.contains(&n.id)
                }
            })
            .map(|n| n.id)
            .collect();
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn paint_and_handle_pitch_gutter(
        &mut self,
        ui: &egui::Ui,
        track_id: u64,
        editor_focus: &mut EditorFocus,
        gutter_rect: egui::Rect,
        gutter_resp: &egui::Response,
        scroll_y: f32,
        drum_names: &[String],
        notes: &[MidiNote],
        out: &mut PianoRollOutput,
    ) {
        let gp = ui.painter_at(gutter_rect);
        gp.rect_filled(gutter_rect, 0.0, theme::palette::sunken());

        let grid_top = gutter_rect.top() - scroll_y;

        // Unlike audition glissandos, row picks must not clamp a click on
        // blank space below a folded keyboard to its last pitch.
        let pitch_at = |pos: egui::Pos2| {
            let row = ((pos.y - grid_top) / self.row_height) as usize;
            self.visible_pitches.get(row).copied()
        };
        if let Some(pitch) = gutter_resp.hover_pos().and_then(pitch_at) {
            let hint = if ui.ctx().os().is_mac() {
                "Click to audition · ⌘+click to select the row · Shift+⌘+click to toggle it"
            } else {
                "Click to audition · Ctrl+click to select the row · Ctrl+Shift+click to toggle it"
            };
            self.hover_hint = Some(hint);
            gutter_resp.clone().on_hover_ui_at_pointer(|ui| {
                let count = notes.iter().filter(|n| n.pitch == pitch).count();
                ui.strong(format!(
                    "{} · {} in clip",
                    pitch_name_for_scale(pitch, self.scale),
                    clipboard::count_label(count, "note")
                ));
                ui.label(hint);
            });
        }

        // Read modifiers from the press itself, even if button-up arrived
        // in the same frame. Never turn a held row selection into an audition.
        let press = if gutter_resp.is_pointer_button_down_on() || gutter_resp.clicked() {
            ui.input(|i| {
                i.events.iter().find_map(|event| match event {
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers,
                    } if gutter_rect.contains(*pos) => Some((*pos, *modifiers)),
                    _ => None,
                })
            })
        } else {
            None
        };
        if let Some((pos, modifiers)) = press
            && modifiers.command
            && !modifiers.alt
        {
            if let Some(pitch) = pitch_at(pos) {
                focus_piano_roll(ui, editor_focus);
                self.flush_pending_click_audition(out);
                self.select_pitch_row(notes, pitch, modifiers.shift);
                out.status = Some(format!(
                    "{} selected",
                    clipboard::count_label(self.selected_notes.len(), "note")
                ));
                ui.ctx().request_repaint();
            }
        } else if (press.is_some() || matches!(self.drag, PianoDrag::AuditioningKey { .. }))
            && (gutter_resp.is_pointer_button_down_on() || gutter_resp.dragged())
            && ui.input(|i| i.pointer.primary_down())
            && let Some(pos) = ui.input(|i| i.pointer.interact_pos())
        {
            focus_piano_roll(ui, editor_focus);
            self.flush_pending_click_audition(out);
            let pitch = y_to_pitch(grid_top, pos.y, self.row_height, &self.visible_pitches);
            match self.drag {
                PianoDrag::AuditioningKey {
                    track_id: prev_tid,
                    pitch: prev,
                } if prev_tid == track_id && prev == pitch => {}
                PianoDrag::AuditioningKey {
                    track_id: prev_tid,
                    pitch: prev,
                } => {
                    out.audition_events.push((prev_tid, false, prev, 0));
                    out.audition_events.push((track_id, true, pitch, 105));
                    self.drag = PianoDrag::AuditioningKey { track_id, pitch };
                }
                _ => {
                    out.audition_events.push((track_id, true, pitch, 105));
                    self.drag = PianoDrag::AuditioningKey { track_id, pitch };
                }
            }
        }

        let active_key = match self.drag {
            PianoDrag::AuditioningKey { pitch, .. }
            | PianoDrag::Creating { pitch, .. }
            | PianoDrag::Moving {
                auditioned_pitch: pitch,
                ..
            } => Some(pitch),
            _ => self.pending_click_audition.map(|(_, p, _)| p),
        };

        for (row, &pitch) in self.visible_pitches.iter().enumerate() {
            let y0 = grid_top + row as f32 * self.row_height;
            let y1 = y0 + self.row_height;
            if y1 < gutter_rect.top() || y0 > gutter_rect.bottom() {
                continue;
            }
            let key_rect = egui::Rect::from_min_max(
                egui::pos2(gutter_rect.left(), y0),
                egui::pos2(gutter_rect.right() - 1.0, y1),
            );
            let is_black = matches!(pitch % 12, 1 | 3 | 6 | 8 | 10);
            let is_active = active_key == Some(pitch);
            let mut fill = if is_active {
                theme::role::accent()
            } else if self.pitch_view_mode == PitchViewMode::DrumKit {
                theme::keys::DRUM
            } else if is_black {
                theme::keys::BLACK
            } else if self.pitch_view_mode == PitchViewMode::Piano {
                theme::keys::WHITE
            } else {
                theme::keys::WHITE_ALT
            };
            if !is_active {
                let flash = self
                    .pitch_flash
                    .get(usize::from(pitch))
                    .copied()
                    .unwrap_or(0.0)
                    .clamp(0.0, 1.0);
                if flash > 0.0 {
                    fill = theme::mix(fill, theme::role::accent(), flash * 0.75);
                }
            }
            if self.pitch_view_mode == PitchViewMode::Piano {
                // A real keyboard: a white key bed with short black keys laid over
                // it, dividers between adjacent white keys, and the white key
                // continuing to the right of each black key.
                let white = theme::keys::WHITE;
                let divider = egui::Stroke::new(1.0, theme::keys::DIVIDER);
                if is_black {
                    gp.rect_filled(key_rect, 0.0, white);
                    let black_right = key_rect.left() + key_rect.width() * 0.62;
                    let black = egui::Rect::from_min_max(
                        egui::pos2(key_rect.left(), key_rect.top() + 0.5),
                        egui::pos2(black_right, key_rect.bottom() - 0.5),
                    );
                    gp.rect_filled(
                        black,
                        egui::CornerRadius {
                            ne: 2,
                            se: 2,
                            ..Default::default()
                        },
                        fill,
                    );
                    if !is_active && black.height() >= 6.0 {
                        // Top bevel so the key reads as raised.
                        gp.line_segment(
                            [
                                egui::pos2(black.left(), black.top() + 1.0),
                                egui::pos2(black.right() - 2.0, black.top() + 1.0),
                            ],
                            egui::Stroke::new(1.0, theme::keys::BLACK_TOP),
                        );
                    }
                    gp.line_segment(
                        [
                            egui::pos2(black_right, key_rect.center().y),
                            egui::pos2(key_rect.right(), key_rect.center().y),
                        ],
                        divider,
                    );
                } else {
                    gp.rect_filled(key_rect, 0.0, fill);
                    if matches!(pitch % 12, 0 | 5) {
                        // C sits on B and F on E: two white keys touch.
                        gp.line_segment(
                            [
                                egui::pos2(key_rect.left(), key_rect.bottom()),
                                egui::pos2(key_rect.right(), key_rect.bottom()),
                            ],
                            divider,
                        );
                    }
                }
            } else {
                gp.rect_filled(key_rect, 1.0, fill);
            }
            if self.pitch_view_mode == PitchViewMode::DrumKit {
                let rack_pad = pitch
                    .checked_sub(daw_plugins::RACK_BASE_KEY)
                    .filter(|pad| usize::from(*pad) < drum_names.len());
                let loaded = rack_pad
                    .and_then(|pad| drum_names.get(usize::from(pad)))
                    .filter(|name| !name.is_empty());
                let name = drum_pad_name(pitch);
                let label = if let Some(name) = loaded {
                    name.clone()
                } else if name.is_empty() {
                    pitch_name(pitch)
                } else {
                    name.to_owned()
                };
                gp.with_clip_rect(key_rect).text(
                    egui::pos2(key_rect.left() + 5.0, key_rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    label,
                    egui::FontId::proportional(12.0),
                    if is_active {
                        theme::palette::HIGHLIGHT
                    } else {
                        theme::keys::WHITE_ALT
                    },
                );
            }
            if self.pitch_view_mode != PitchViewMode::Piano {
                gp.line_segment(
                    [
                        egui::pos2(key_rect.left(), key_rect.bottom()),
                        egui::pos2(key_rect.right(), key_rect.bottom()),
                    ],
                    egui::Stroke::new(0.6, theme::keys::ROW_EDGE),
                );
            }
            if let Some((root, kind)) = self.scale
                && let Some(is_root) = scale_degree(pitch, root, kind)
            {
                let width = if is_root { 5.0 } else { 3.0 };
                gp.rect_filled(
                    egui::Rect::from_min_max(
                        key_rect.left_top(),
                        egui::pos2(key_rect.left() + width, key_rect.bottom()),
                    ),
                    0.0,
                    if is_root {
                        theme::role::accent()
                    } else {
                        theme::role::accent().gamma_multiply(0.45)
                    },
                );
                // Scale-key dot on the bar (larger/brighter on the root).
                gp.circle_filled(
                    egui::pos2(key_rect.left() + width * 0.5, key_rect.center().y),
                    if is_root { 2.2 } else { 1.4 },
                    if is_root {
                        theme::palette::HIGHLIGHT
                    } else {
                        theme::palette::bg0()
                    },
                );
            }
            // Only C octaves carry a badge (drawn below); other rows stay clean.
        }
        // Keep octave labels readable even when several pitch rows fit under one label.
        // DrumKit rows carry pad names instead of octave badges.
        if self.pitch_view_mode != PitchViewMode::DrumKit {
            for (row, &pitch) in self.visible_pitches.iter().enumerate() {
                if !pitch.is_multiple_of(12) {
                    continue;
                }
                let y = grid_top + row as f32 * self.row_height + self.row_height * 0.5;
                if y < gutter_rect.top()
                    || y > gutter_rect.bottom()
                    || self.row_height * 12.0 < 13.0
                {
                    continue;
                }
                let center = egui::pos2(gutter_rect.right() - 15.0, y);
                gp.rect_filled(
                    egui::Rect::from_center_size(center, egui::vec2(27.0, 13.0)),
                    2.0,
                    theme::palette::bg2(),
                );
                gp.text(
                    center,
                    egui::Align2::CENTER_CENTER,
                    format!("C{}", pitch as i8 / 12 - 1),
                    egui::FontId::monospace(12.0),
                    theme::palette::text(),
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn paint_and_handle_velocity_lane(
        &mut self,
        ui: &egui::Ui,
        project: &mut Project,
        track_id: u64,
        clip_id: u64,
        editor_focus: &mut EditorFocus,
        vel_rect: egui::Rect,
        vel_resp: &egui::Response,
        scroll_x: f32,
        px_per_tick: f32,
        clip_length_ticks: u64,
        out: &mut PianoRollOutput,
    ) {
        let vp = ui.painter_at(vel_rect);
        vp.rect_filled(vel_rect, 2.0, theme::palette::well());
        vp.rect_stroke(
            vel_rect,
            2.0,
            egui::Stroke::new(1.0, theme::palette::line()),
            egui::StrokeKind::Inside,
        );

        let origin_x = vel_rect.left() - scroll_x;

        if vel_resp.drag_started() {
            self.handled_vel_press_as_drag = true;
            focus_piano_roll(ui, editor_focus);
            self.drag = match ui.input(|i| (i.modifiers.shift, i.pointer.press_origin())) {
                (true, Some(from)) => PianoDrag::VelocityLine { from, to: from },
                _ => PianoDrag::EditingVelocity,
            };
        }
        if let PianoDrag::VelocityLine { from, to } = &mut self.drag {
            if let Some(pos) = ui.input(|i| i.pointer.interact_pos()) {
                *to = egui::pos2(pos.x, pos.y.clamp(vel_rect.top(), vel_rect.bottom()));
            }
            if !ui.input(|i| i.pointer.primary_down()) {
                let (from, to) = (*from, *to);
                self.drag = PianoDrag::None;
                let ramp = velocity_ramp(
                    project
                        .clip(track_id, clip_id)
                        .map_or(&[][..], |c| &c.notes[..]),
                    &self.selected_notes,
                    origin_x,
                    px_per_tick,
                    vel_rect,
                    from,
                    to,
                );
                for (id, velocity) in ramp {
                    if project.set_note_velocity(track_id, clip_id, id, velocity) {
                        out.sequence_dirty = true;
                        out.discrete_edited = true;
                    }
                }
            }
        }
        let pure_vel_click = vel_resp.clicked() && !self.handled_vel_press_as_drag;
        if (pure_vel_click
            || ((vel_resp.dragged() || vel_resp.drag_stopped())
                && matches!(self.drag, PianoDrag::EditingVelocity)))
            && let Some(pos) = vel_resp.interact_pointer_pos()
        {
            focus_piano_roll(ui, editor_focus);
            let norm =
                (1.0 - (pos.y - vel_rect.top()) / vel_rect.height().max(1.0)).clamp(0.0, 1.0);
            let target_vel = (norm * 126.0).round() as u8 + 1;

            if let Some(clip) = project.clip(track_id, clip_id) {
                let mut best: Option<(f32, u64)> = None;
                for n in &clip.notes {
                    let nx = origin_x + (n.start_tick as f32) * px_per_tick;
                    let dist = (nx - pos.x).abs();
                    if dist <= 14.0 && best.is_none_or(|(bd, _)| dist < bd) {
                        best = Some((dist, n.start_tick));
                    }
                }

                if let Some((_, target_tick)) = best {
                    let selected_at_tick: Vec<u64> = clip
                        .notes
                        .iter()
                        .filter(|n| {
                            n.start_tick == target_tick && self.selected_notes.contains(&n.id)
                        })
                        .map(|n| n.id)
                        .collect();
                    let ids_to_edit: Vec<u64> = if selected_at_tick.is_empty() {
                        clip.notes
                            .iter()
                            .filter(|n| n.start_tick == target_tick)
                            .map(|n| n.id)
                            .collect()
                    } else {
                        selected_at_tick
                    };

                    for nid in ids_to_edit {
                        if project.set_note_velocity(track_id, clip_id, nid, target_vel) {
                            out.sequence_dirty = true;
                            if pure_vel_click {
                                out.discrete_edited = true;
                            }
                        }
                    }
                }
            }
        }
        if !ui.input(|i| i.pointer.primary_down()) {
            self.handled_vel_press_as_drag = false;
        }

        let accent = project
            .track(track_id)
            .map_or(theme::role::accent_hover(), crate::track_accent_color);
        if let Some(clip) = project.clip(track_id, clip_id) {
            for note in &clip.notes {
                let x = origin_x + (note.start_tick as f32) * px_per_tick;
                if x < vel_rect.left() - 8.0 || x > vel_rect.right() + 8.0 {
                    continue;
                }
                // A stem on the first beat may reach over the label, so its
                // handle shows whole; one scrolled off the edge may not.
                let stem = if x >= vel_rect.left() - 0.5 {
                    let mut reach = vel_rect;
                    reach.min.x -= 4.0;
                    ui.painter_at(reach)
                } else {
                    vp.clone()
                };
                let norm = f32::from(note.velocity.clamp(1, 127)) / 127.0;
                let top_y = vel_rect.bottom() - 4.0 - norm * (vel_rect.height() - 10.0);
                let selected = self.selected_notes.contains(&note.id);
                let out_of_bounds = note.start_tick >= clip_length_ticks;
                let color = if out_of_bounds {
                    theme::palette::disabled()
                } else if selected {
                    accent.lerp_to_gamma(theme::palette::HIGHLIGHT, 0.55)
                } else {
                    accent
                };

                stem.line_segment(
                    [egui::pos2(x, vel_rect.bottom() - 2.0), egui::pos2(x, top_y)],
                    egui::Stroke::new(2.0, color),
                );
                stem.circle_filled(egui::pos2(x, top_y), 3.5, color);
            }
        }
        if self.review.clip == Some((track_id, clip_id)) {
            for (notes, color) in [
                (&self.review.changed, theme::role::SOLO),
                (&self.review.proposed, theme::role::ONLINE),
            ] {
                for note in notes {
                    let x = origin_x + note.start_tick as f32 * px_per_tick;
                    if !vel_rect.x_range().contains(x) {
                        continue;
                    }
                    let norm = f32::from(note.velocity.clamp(1, 127)) / 127.;
                    let y = vel_rect.bottom() - 4. - norm * (vel_rect.height() - 10.);
                    vp.hline(x - 5.0..=x + 5.0, y, (2., color));
                }
            }
        }
        if let PianoDrag::VelocityLine { from, to } = self.drag {
            vp.line_segment(
                [from, to],
                egui::Stroke::new(2.0, theme::palette::HIGHLIGHT),
            );
            for point in [from, to] {
                vp.circle_filled(point, 3.0, theme::palette::HIGHLIGHT);
            }
        }
    }

    /// Editable controller lane: sustain steps, mod/expression breakpoints, or
    /// a bipolar pitch-bend curve. Click empty lane to add a point, drag a
    /// point to move it, right-click a point to delete it.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn paint_and_handle_controller_lane(
        &mut self,
        ui: &egui::Ui,
        project: &mut Project,
        track_id: u64,
        clip_id: u64,
        editor_focus: &mut EditorFocus,
        lane_rect: egui::Rect,
        lane_resp: &egui::Response,
        scroll_x: f32,
        px_per_tick: f32,
        snap_step: u64,
        out: &mut PianoRollOutput,
    ) {
        let lane = self.controller_lane;
        let Some(mut kind) = lane.kind() else {
            return;
        };
        let isolate =
            self.follows_channel(project, track_id) || lane == ControllerLane::KeyPressure;
        let mut channel = None;
        if isolate {
            let Some(note) = self.expression_note(project, track_id, clip_id) else {
                ui.painter_at(lane_rect).text(
                    lane_rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "Select a note to edit its expression",
                    egui::FontId::proportional(12.0),
                    ui.visuals().text_color(),
                );
                return;
            };
            channel = note.channel;
            if lane == ControllerLane::KeyPressure {
                kind = MidiControlKind::PolyPressure(note.pitch);
            }
        }
        let vp = ui.painter_at(lane_rect);
        vp.rect_filled(lane_rect, 2.0, theme::palette::well());
        vp.rect_stroke(
            lane_rect,
            2.0,
            egui::Stroke::new(1.0, theme::palette::line()),
            egui::StrokeKind::Inside,
        );

        let origin_x = lane_rect.left() - scroll_x;
        let y_of = |value: i16| {
            lane_rect.bottom()
                - 4.0
                - lane.fraction_of(value) * (lane_rect.height() - 10.0).max(1.0)
        };
        let value_at = |pos: egui::Pos2| {
            let fraction =
                (lane_rect.bottom() - 4.0 - pos.y) / (lane_rect.height() - 10.0).max(1.0);
            lane.value_at_fraction(fraction)
        };
        let Some(clip) = project.clip(track_id, clip_id) else {
            return;
        };
        let origin = clip.start_tick;
        let end = clip.editable_midi_ticks();
        if end == 0 {
            return;
        }
        let meter = project.signature_map();
        let raw_tick = |pos: egui::Pos2| x_to_tick(origin_x, pos.x, px_per_tick);
        let tick_at = |pos: egui::Pos2| {
            meter
                .floor(origin.saturating_add(raw_tick(pos).min(end - 1)), self.snap)
                .saturating_sub(origin)
        };
        let x_of = |tick: u64| origin_x + tick as f32 * px_per_tick;
        let nearest_point = |project: &Project, pos: egui::Pos2| -> Option<u64> {
            let clip = project.clip(track_id, clip_id)?;
            clip.control_events
                .iter()
                .filter(|p| p.kind == kind && (!isolate || p.channel == channel))
                .map(|p| {
                    (
                        egui::pos2(x_of(p.tick), y_of(p.value)).distance_sq(pos),
                        p.id,
                    )
                })
                .filter(|(dist_sq, _)| *dist_sq <= 100.0)
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .map(|(_, id)| id)
        };

        // `drag_started` misses pure clicks (press+release without moving),
        // so pressed-or-clicked both count as a press, mirroring the velocity lane.
        let press_pos = if lane_resp.drag_started()
            || (lane_resp.clicked() && !matches!(self.drag, PianoDrag::EditingController { .. }))
        {
            lane_resp.interact_pointer_pos()
        } else {
            None
        };
        if let Some(pos) = press_pos.filter(|&pos| raw_tick(pos) < end) {
            focus_piano_roll(ui, editor_focus);
            let smooth_lane = matches!(
                lane,
                ControllerLane::ModWheel
                    | ControllerLane::PitchBend
                    | ControllerLane::Expression
                    | ControllerLane::Aftertouch
                    | ControllerLane::Slide
                    | ControllerLane::KeyPressure
            );
            if smooth_lane && ui.input(|i| i.modifiers.shift) {
                self.drag = PianoDrag::ControllerRamp { from: pos, to: pos };
            } else if let Some(point_id) = nearest_point(project, pos) {
                self.drag = PianoDrag::EditingController { point_id };
            } else if let Some(point_id) = project.add_control_point_with_channel(
                track_id,
                clip_id,
                kind,
                tick_at(pos),
                value_at(pos),
                channel,
            ) {
                self.drag = PianoDrag::EditingController { point_id };
                out.sequence_dirty = true;
                out.discrete_edited = true;
            }
        }
        if let PianoDrag::ControllerRamp { from, to } = &mut self.drag {
            if let Some(pos) = lane_resp.interact_pointer_pos() {
                *to = pos;
            }
            if ui.input(|i| i.pointer.primary_down()) {
                // Live preview of the ramp being drawn.
                vp.line_segment(
                    [*from, *to],
                    egui::Stroke::new(2.0, theme::palette::HIGHLIGHT),
                );
                for point in [*from, *to] {
                    vp.circle_filled(point, 3.0, theme::palette::HIGHLIGHT);
                }
            }
            if !ui.input(|i| i.pointer.primary_down()) {
                let (from, to) = (*from, *to);
                self.drag = PianoDrag::None;
                let (t0, t1) = (tick_at(from), tick_at(to));
                let (v0, v1) = (value_at(from), value_at(to));
                let (lo, hi) = (t0.min(t1), t0.max(t1));
                // Minimum 30-tick spacing: with GridDivision::Off the snap
                // step is 1 tick and per-tick inserts would freeze the UI
                // on long drags. Batch-insert, then sort once.
                let step = snap_step.max(30);
                let doomed: Vec<u64> = project
                    .clip(track_id, clip_id)
                    .map(|clip| {
                        clip.control_events
                            .iter()
                            .filter(|p| {
                                p.kind == kind
                                    && p.channel == channel
                                    && p.tick >= lo
                                    && p.tick <= hi
                            })
                            .map(|p| p.id)
                            .collect()
                    })
                    .unwrap_or_default();
                if !doomed.is_empty() {
                    project.delete_control_points(track_id, clip_id, &doomed);
                }
                let mut batch: Vec<daw_core::MidiControlPoint> = Vec::new();
                let mut tick = lo;
                loop {
                    let frac = if hi > lo {
                        (tick - lo) as f32 / (hi - lo) as f32
                    } else {
                        0.0
                    };
                    let value = if t0 <= t1 {
                        v0 + ((v1 - v0) as f32 * frac) as i16
                    } else {
                        // Right-to-left: frac runs lo(=t1) -> hi(=t0), so
                        // the value travels v1 -> v0 along it.
                        v1 + ((v0 - v1) as f32 * frac) as i16
                    };
                    batch.push(daw_core::MidiControlPoint {
                        id: project.allocate_id(),
                        tick,
                        kind,
                        value: kind.clamp_value(value),
                        channel,
                    });
                    if tick >= hi {
                        break;
                    }
                    tick = tick.saturating_add(step).min(hi);
                }
                let inserted = batch.len();
                if let Some(clip) = project.clip_mut(track_id, clip_id) {
                    clip.control_events.extend(batch);
                    clip.control_events.sort_by_key(|p| p.dispatch_key());
                }
                if inserted > 0 || !doomed.is_empty() {
                    out.sequence_dirty = true;
                    out.discrete_edited = true;
                }
            }
        }
        if lane_resp.secondary_clicked()
            && let Some(pos) = lane_resp.interact_pointer_pos()
            && let Some(point_id) = nearest_point(project, pos)
            && project.delete_control_points(track_id, clip_id, &[point_id]) > 0
        {
            out.sequence_dirty = true;
            out.discrete_edited = true;
        }
        if matches!(self.drag, PianoDrag::EditingController { .. })
            && (lane_resp.dragged() || lane_resp.drag_stopped())
            && let Some(pos) = lane_resp.interact_pointer_pos()
            && let PianoDrag::EditingController { point_id } = self.drag
            && project.move_control_point(track_id, clip_id, point_id, tick_at(pos), value_at(pos))
        {
            out.sequence_dirty = true;
            out.gesture_active = true;
        }

        let accent = project
            .track(track_id)
            .map_or(theme::role::accent_hover(), crate::track_accent_color);
        if lane == ControllerLane::PitchBend {
            // Center-zero line.
            let center_y = y_of(0);
            vp.line_segment(
                [
                    egui::pos2(lane_rect.left(), center_y),
                    egui::pos2(lane_rect.right(), center_y),
                ],
                egui::Stroke::new(1.0, theme::palette::line_soft()),
            );
        }
        if let Some(clip) = project.clip(track_id, clip_id) {
            let points: Vec<&daw_core::MidiControlPoint> = clip
                .control_events
                .iter()
                .filter(|p| p.kind == kind && (!isolate || p.channel == channel))
                .collect();
            // Sustain draws step blocks; smooth lanes (mod wheel, pitch bend,
            // expression) draw diagonal linear ramps between points.
            let smooth_lane = matches!(
                lane,
                ControllerLane::ModWheel
                    | ControllerLane::PitchBend
                    | ControllerLane::Expression
                    | ControllerLane::Aftertouch
                    | ControllerLane::Slide
                    | ControllerLane::KeyPressure
            );
            // Interleaved controller messages are independent streams. Drawing
            // one ramp from channel 2's bend into channel 7's bend is misleading.
            for (a, b) in controller_segments(points.iter().copied()) {
                let (ax, bx, ay) = (x_of(a.tick), x_of(b.tick), y_of(a.value));
                if bx < lane_rect.left() - 8.0 || ax > lane_rect.right() + 8.0 {
                    continue;
                }
                if smooth_lane {
                    let by = y_of(b.value);
                    vp.line_segment(
                        [egui::pos2(ax, ay), egui::pos2(bx.max(ax), by)],
                        egui::Stroke::new(1.5, accent.gamma_multiply(0.55)),
                    );
                } else {
                    vp.line_segment(
                        [egui::pos2(ax, ay), egui::pos2(bx.max(ax), ay)],
                        egui::Stroke::new(1.5, accent.gamma_multiply(0.55)),
                    );
                }
            }
            if let Some(pos) = lane_resp.hover_pos() {
                let hits = points
                    .iter()
                    .copied()
                    .filter(|p| egui::pos2(x_of(p.tick), y_of(p.value)).distance_sq(pos) <= 49.0)
                    .take(5)
                    .collect::<Vec<_>>();
                if !hits.is_empty() {
                    lane_resp.clone().on_hover_ui(|ui| {
                        for p in hits.iter().take(4) {
                            let ch = p.channel.map_or_else(
                                || "track channel".to_string(),
                                |n| format!("channel {}", n + 1),
                            );
                            ui.label(format!(
                                "{} · {} · {} · tick {} · #{}",
                                lane.short(),
                                ch,
                                p.value,
                                p.tick,
                                p.id
                            ));
                        }
                        if hits.len() > 4 {
                            ui.weak("More points at this position");
                        }
                    });
                }
            }
            let baseline = if lane == ControllerLane::PitchBend {
                y_of(0)
            } else {
                lane_rect.bottom() - 2.0
            };
            for point in points {
                let x = x_of(point.tick);
                if x < lane_rect.left() - 8.0 || x > lane_rect.right() + 8.0 {
                    continue;
                }
                let y = y_of(point.value);
                let grabbed = matches!(
                    self.drag,
                    PianoDrag::EditingController { point_id } if point_id == point.id
                );
                let color = if grabbed {
                    accent.lerp_to_gamma(theme::palette::HIGHLIGHT, 0.55)
                } else {
                    accent
                };
                vp.line_segment(
                    [egui::pos2(x, baseline), egui::pos2(x, y)],
                    egui::Stroke::new(2.0, color),
                );
                vp.circle_filled(egui::pos2(x, y), 3.5, color);
            }
        }
    }
}

/// New velocities for a ramp drawn in the velocity lane from `from` to `to` (screen points).
/// Only selected notes change when any selected note lies under the ramp.
pub(super) fn velocity_ramp(
    notes: &[MidiNote],
    selected: &[u64],
    origin_x: f32,
    px_per_tick: f32,
    lane: egui::Rect,
    from: egui::Pos2,
    to: egui::Pos2,
) -> Vec<(u64, u8)> {
    let (a, b) = if from.x <= to.x {
        (from, to)
    } else {
        (to, from)
    };
    let x_of = |note: &MidiNote| origin_x + note.start_tick as f32 * px_per_tick;
    let under: Vec<&MidiNote> = notes
        .iter()
        .filter(|note| (a.x - 0.5..=b.x + 0.5).contains(&x_of(note)))
        .collect();
    let only_selected = under.iter().any(|note| selected.contains(&note.id));
    under
        .into_iter()
        .filter(|note| !only_selected || selected.contains(&note.id))
        .map(|note| {
            let t = if b.x - a.x < 1.0 {
                1.0
            } else {
                ((x_of(note) - a.x) / (b.x - a.x)).clamp(0.0, 1.0)
            };
            let y = a.y + (b.y - a.y) * t;
            let norm = (1.0 - (y - lane.top()) / lane.height().max(1.0)).clamp(0.0, 1.0);
            (note.id, (norm * 126.0).round() as u8 + 1)
        })
        .collect()
}

/// Connect a drawn curve only within the same persisted channel (None follows the track).
fn controller_segments<'a>(
    points: impl IntoIterator<Item = &'a daw_core::MidiControlPoint>,
) -> impl Iterator<
    Item = (
        &'a daw_core::MidiControlPoint,
        &'a daw_core::MidiControlPoint,
    ),
> {
    let mut previous = [None; 17];
    points.into_iter().filter_map(move |p| {
        let key = p.channel.map_or(16, |n| usize::from(n.min(15)));
        previous[key].replace(p).map(|last| (last, p))
    })
}

#[cfg(test)]
mod expression_lane_tests {
    use super::*;
    #[test]
    fn expression_segments_can_never_cross_channels_in_the_piano_roll() {
        let points = [Some(0), Some(6), None, Some(6), Some(0), None].map(|channel| {
            daw_core::MidiControlPoint {
                id: 0,
                tick: 0,
                kind: MidiControlKind::PitchBend,
                value: 0,
                channel,
            }
        });
        let pts = points
            .into_iter()
            .enumerate()
            .map(|(i, mut p)| {
                p.id = i as u64;
                p
            })
            .collect::<Vec<_>>();
        let segments = controller_segments(&pts)
            .map(|(a, b)| (a.id, b.id))
            .collect::<Vec<_>>();
        assert_eq!(segments, [(1, 3), (0, 4), (2, 5)]);
    }
}
