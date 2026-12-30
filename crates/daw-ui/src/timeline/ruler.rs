use super::*;

impl TimelineView {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_ruler(
        &mut self,
        ui: &mut egui::Ui,
        frame: &mut TimelineFrame<'_>,
        grid: Grid<'_>,
        ruler_viewport_rect: egui::Rect,
        ruler_resp_opt: Option<egui::Response>,
        tempo_response: Option<egui::Response>,
        h_scroll_x: f32,
        lanes_viewport: egui::Rect,
        canvas_ticks: u64,
        meter_response: Option<egui::Response>,
    ) {
        let Grid {
            meter,
            px_per_tick,
            playhead_tick,
            release,
            ..
        } = grid;
        let project = &mut *frame.project;
        let actions = &mut *frame.actions;
        let out = &mut *frame.out;
        let editor_focus = &mut *frame.editor_focus;
        // 3. Paint & handle interaction on the pinned Bar/Beat Ruler synced to `h_scroll_x`.
        if let Some(response) = tempo_response {
            let changed = self.tempo_lane.draw(
                ui,
                &response,
                tempo_lane::LaneLayout {
                    locked: frame.section_time_locked,
                    origin_x: ruler_viewport_rect.left() - h_scroll_x,
                    px_per_tick,
                    snap: self.snap,
                    end_tick: canvas_ticks,
                },
                project,
                &mut out.status,
            );
            out.tempo_changed |= changed;
            out.discrete_edited |= changed;
        }
        if let Some(response) = meter_response {
            let origin = ruler_viewport_rect.left() - h_scroll_x;
            let changed = draw_meter_lane(
                ui,
                response,
                origin,
                px_per_tick,
                project,
                meter,
                frame.section_time_locked,
            );
            out.meter_changed |= changed;
            out.discrete_edited |= changed;
        }
        if let Some(ruler_resp) = ruler_resp_opt {
            let ruler_origin_x = ruler_viewport_rect.left() - h_scroll_x;
            self.zoom_anchor = Some((
                ruler_viewport_rect.union(lanes_viewport),
                ruler_viewport_rect.left(),
                h_scroll_x,
            ));
            let first_tick = (h_scroll_x / px_per_tick).round() as u64;
            self.viewport_ticks = Some((
                first_tick,
                first_tick
                    .saturating_add((ruler_viewport_rect.width() / px_per_tick).ceil() as u64),
            ));
            ruler_resp.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::Role::Button,
                    true,
                    format!("Arrangement ruler · {}", meter.position(playhead_tick)),
                )
            });
            if ruler_resp.has_focus() && crate::modal_focus::editors_enabled(ui.ctx()) {
                let interval = if self.snap == GridDivision::Bar {
                    GridDivision::Bar
                } else {
                    GridDivision::Beat
                };
                if crate::key_pressed_once(ui, egui::Key::ArrowLeft) {
                    out.seek_tick = Some(meter.floor(playhead_tick.saturating_sub(1), interval));
                }
                if crate::key_pressed_once(ui, egui::Key::ArrowRight) {
                    out.seek_tick = Some(meter.next(playhead_tick, interval).min(canvas_ticks));
                }
            }
            if ruler_resp.hovered() || ruler_resp.dragged() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            let snap = self.snap;
            let ruler_tick_at = |x: f32| {
                meter
                    .snap(((x - ruler_origin_x).max(0.0) / px_per_tick) as u64, snap)
                    .min(canvas_ticks)
            };
            // Marker flags along the ruler's bottom edge.
            let marker_flags: Vec<(u64, egui::Rect)> = project
                .markers
                .iter()
                .map(|m| {
                    let x = ruler_origin_x + m.tick as f32 * px_per_tick;
                    (
                        m.id,
                        egui::Rect::from_min_size(
                            egui::pos2(x, ruler_viewport_rect.bottom() - 7.0),
                            egui::vec2(10.0, 7.0),
                        ),
                    )
                })
                .collect();
            let marker_at = |pos: egui::Pos2| {
                marker_flags
                    .iter()
                    .rev()
                    .find(|(_, r)| r.expand2(egui::vec2(3.0, 1.0)).contains(pos))
                    .map(|(id, _)| *id)
            };
            if ruler_resp.secondary_clicked()
                && let Some(pos) = ruler_resp.interact_pointer_pos()
            {
                self.ruler_menu = (marker_at(pos), ruler_tick_at(pos.x));
            }
            egui::Popup::context_menu(&ruler_resp).show(|ui| {
                let (target, tick) = self.ruler_menu;
                if let Some(id) = target {
                    if ui.button("Rename Marker").clicked() {
                        let name = project
                            .markers
                            .iter()
                            .find(|m| m.id == id)
                            .map(|m| m.name.clone());
                        self.marker_renaming = name.map(|n| (id, n, false));
                        ui.close();
                    }
                    if ui.button("Delete Marker").clicked() {
                        out.discrete_edited |= project.delete_marker(id);
                        ui.close();
                    }
                } else if ui.button("Add Marker Here").clicked() {
                    project.add_marker(tick);
                    out.discrete_edited = true;
                    ui.close();
                }
                if ui
                    .add(
                        egui::Button::new("Add Marker at Playhead")
                            .shortcut_text(Id::AddMarker.shortcut(ui.ctx())),
                    )
                    .clicked()
                {
                    project.add_marker(playhead_tick);
                    out.discrete_edited = true;
                    ui.close();
                }
                ui.separator();
                for (edge, label) in [
                    (crate::punch::Edge::In, "Set Punch In Here"),
                    (crate::punch::Edge::Out, "Set Punch Out Here"),
                ] {
                    if ui
                        .add_enabled(!frame.section_time_locked, egui::Button::new(label))
                        .on_disabled_hover_text(crate::punch::LOCKED)
                        .clicked()
                    {
                        match crate::punch::at(project.transport.punch_region, edge, tick, meter) {
                            Ok(next) => punch::commit(project, out, next, meter),
                            Err(reason) => out.status = Some(reason.to_owned()),
                        }
                        ui.close();
                    }
                }
                let loop_region = project.transport.loop_region;
                if loop_region.enabled && loop_region.is_valid() {
                    ui.separator();
                    for (id, section) in section_commands() {
                        let label = id.menu_label();
                        if sections::menu_entry(ui, !frame.section_time_locked, label, "")
                            .on_disabled_hover_text(sections::LOCK_HINT)
                            .clicked()
                        {
                            actions.push(section);
                            ui.close();
                        }
                    }
                }
            });
            let punch_modifiers =
                ui.input(|i| i.modifiers.command && i.modifiers.shift && !i.modifiers.alt);
            let punch_range = project.transport.punch_region;
            let punch_layout = punch::Layout {
                rect: ruler_viewport_rect,
                origin: ruler_origin_x,
                px_per_tick,
            };
            let punch_edge = |pos| punch_layout.hit(punch_range, pos);
            let press_marker = ui
                .input(|i| i.pointer.press_origin())
                .and_then(marker_at)
                .filter(|_| !ui.input(|i| i.modifiers.shift));
            if frame.section_time_locked
                && matches!(
                    self.drag,
                    TimelineDrag::LoopNew { .. } | TimelineDrag::LoopEdge { .. }
                )
            {
                self.drag = TimelineDrag::None;
            }
            if (frame.section_time_locked || ui.input(|i| i.key_pressed(egui::Key::Escape)))
                && self.cancel_punch_drag()
            {
                out.status = Some(
                    if frame.section_time_locked {
                        crate::punch::LOCKED
                    } else {
                        "Punch edit cancelled"
                    }
                    .to_owned(),
                );
            }
            let punch_hit = ui.input(|i| i.pointer.press_origin()).and_then(punch_edge);
            if ruler_resp.drag_started() && (punch_modifiers || punch_hit.is_some()) {
                if frame.section_time_locked {
                    out.status = Some(crate::punch::LOCKED.to_owned());
                } else if let Some(pos) = ui.input(|i| i.pointer.press_origin()) {
                    self.drag = if punch_modifiers {
                        TimelineDrag::PunchNew {
                            anchor: ruler_tick_at(pos.x),
                        }
                    } else {
                        TimelineDrag::PunchEdge(punch_hit.expect("punch handle hit"))
                    };
                    *editor_focus = EditorFocus::Timeline;
                }
            } else if ruler_resp.drag_started()
                && let Some(id) = press_marker
            {
                self.drag = TimelineDrag::Marker { id };
                *editor_focus = EditorFocus::Timeline;
            } else if ruler_resp.drag_started()
                && !frame.section_time_locked
                && ui.input(|i| i.modifiers.shift)
            {
                if let Some(pos) = ui.input(|input| input.pointer.press_origin()) {
                    self.drag = TimelineDrag::LoopNew {
                        anchor: ruler_tick_at(pos.x),
                    };
                }
                *editor_focus = EditorFocus::Timeline;
            } else if ruler_resp.drag_started() && !frame.section_time_locked {
                self.drag = ui
                    .input(|input| input.pointer.press_origin())
                    .and_then(|pos| {
                        let region = project.transport.loop_region;
                        if !region.enabled {
                            return None;
                        }
                        [region.start_tick, region.end_tick]
                            .into_iter()
                            .enumerate()
                            .map(|(index, tick)| {
                                (
                                    index,
                                    (ruler_origin_x + tick as f32 * px_per_tick - pos.x).abs(),
                                )
                            })
                            .min_by(|a, b| a.1.total_cmp(&b.1))
                            .filter(|&(_, distance)| distance <= 7.0)
                            .map(|(index, _)| TimelineDrag::LoopEdge { start: index == 0 })
                    })
                    .unwrap_or(TimelineDrag::ScrubbingRuler);
                *editor_focus = EditorFocus::Timeline;
            }
            let mut loop_edge_preview_x: Option<f32> = None;
            if let TimelineDrag::LoopEdge { start } = self.drag
                && let Some(pos) = ui.input(|input| input.pointer.interact_pos())
            {
                let tick = meter
                    .snap(
                        ((pos.x - ruler_origin_x).max(0.0) / px_per_tick) as u64,
                        self.snap,
                    )
                    .min(canvas_ticks);
                let region = &mut project.transport.loop_region;
                let next = if start {
                    tick.min(region.end_tick.saturating_sub(1))
                } else {
                    tick.max(region.start_tick.saturating_add(1))
                };
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                if release {
                    let endpoint = if start {
                        &mut region.start_tick
                    } else {
                        &mut region.end_tick
                    };
                    if *endpoint != next {
                        *endpoint = next;
                        out.loop_changed = true;
                        out.discrete_edited = true;
                    }
                } else {
                    // Painted after the ruler background below, or it would be covered.
                    loop_edge_preview_x = Some(ruler_origin_x + next as f32 * px_per_tick);
                }
            }
            let mut loop_new_preview: Option<(f32, f32)> = None;
            if let TimelineDrag::LoopNew { anchor } = self.drag
                && let Some(pos) = ui.input(|input| input.pointer.interact_pos())
            {
                let tick = ruler_tick_at(pos.x);
                let min_len = meter
                    .next(anchor.min(tick), self.snap)
                    .saturating_sub(anchor.min(tick))
                    .max(1);
                let (mut start, mut end) = (anchor.min(tick), anchor.max(tick));
                if end - start < min_len {
                    end = (start + min_len).min(canvas_ticks.max(min_len));
                    start = end.saturating_sub(min_len);
                }
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                if release {
                    let region = &mut project.transport.loop_region;
                    if (region.start_tick, region.end_tick, region.enabled) != (start, end, true) {
                        region.start_tick = start;
                        region.end_tick = end;
                        region.enabled = true;
                        out.loop_changed = true;
                        out.discrete_edited = true;
                    }
                } else {
                    loop_new_preview = Some((
                        ruler_origin_x + start as f32 * px_per_tick,
                        ruler_origin_x + end as f32 * px_per_tick,
                    ));
                }
            }
            if let TimelineDrag::Marker { id } = self.drag
                && let Some(pos) = ui.input(|input| input.pointer.interact_pos())
            {
                project.move_marker(id, ruler_tick_at(pos.x));
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                if release {
                    out.discrete_edited = true;
                } else {
                    out.gesture_active = true;
                }
            }
            let punch_preview = ui
                .input(|i| i.pointer.interact_pos())
                .and_then(|pos| punch::preview(self.drag, punch_range, ruler_tick_at(pos.x)));
            let next_punch = punch_preview.and_then(Result::ok);
            if let Some(preview) = punch_preview {
                match preview {
                    Ok(next) => {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                        if release {
                            punch::commit(project, out, next, meter);
                        }
                    }
                    Err(reason) => {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::NotAllowed);
                        if release {
                            out.status = Some(reason.to_owned());
                        }
                    }
                }
            } else if !frame.section_time_locked
                && ruler_resp.hovered()
                && ui
                    .input(|i| i.pointer.hover_pos())
                    .and_then(punch_edge)
                    .is_some()
            {
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
            }
            let clicked_marker = ruler_resp
                .interact_pointer_pos()
                .filter(|_| ruler_resp.clicked() || ruler_resp.double_clicked())
                .and_then(marker_at);
            if (ruler_resp.clicked()
                || (ruler_resp.dragged() && self.drag == TimelineDrag::ScrubbingRuler))
                && let Some(pos) = ruler_resp.interact_pointer_pos()
                && !punch_modifiers
                && punch_edge(pos).is_none()
            {
                *editor_focus = EditorFocus::Timeline;
                let tick = (((pos.x - ruler_origin_x).max(0.0) / px_per_tick).round() as u64)
                    .min(canvas_ticks);
                if ruler_resp.clicked()
                    || ruler_resp.drag_started()
                    || self.last_ruler_seek != Some(tick)
                {
                    self.last_ruler_seek = Some(tick);
                    out.seek_tick = Some(tick);
                }
            }

            // A click on a flag jumps exactly to its marker; a double-click renames it.
            if let Some(id) = clicked_marker
                && let Some(marker) = project.markers.iter().find(|m| m.id == id)
            {
                out.seek_tick = Some(marker.tick);
                self.last_ruler_seek = Some(marker.tick);
                if ruler_resp.double_clicked() {
                    self.marker_renaming = Some((id, marker.name.clone(), false));
                }
            }

            let rp = ui.painter_at(ruler_viewport_rect);
            rp.rect_filled(ruler_viewport_rect, 0.0, theme::palette::sunken());
            if ruler_resp.has_focus() {
                rp.rect_stroke(
                    ruler_viewport_rect,
                    2.0,
                    egui::Stroke::new(2.0, theme::role::focus()),
                    egui::StrokeKind::Inside,
                );
            }

            let loop_region = project.transport.loop_region;
            if loop_region.enabled && loop_region.is_valid() {
                let lx0 = ruler_origin_x + (loop_region.start_tick as f32) * px_per_tick;
                let lx1 = ruler_origin_x + (loop_region.end_tick as f32) * px_per_tick;
                // A thin band along the top with short end brackets, so bar
                // numbers and the playhead stay readable inside the loop.
                let band = egui::Rect::from_min_max(
                    egui::pos2(lx0, ruler_viewport_rect.top()),
                    egui::pos2(lx1, ruler_viewport_rect.top() + theme::LOOP_BAND_H),
                );
                rp.rect_filled(band, 0.0, theme::role::LOOP.gamma_multiply(0.85));
                for x in [lx0, lx1] {
                    rp.vline(
                        x,
                        ruler_viewport_rect.top()
                            ..=ruler_viewport_rect.top() + theme::LOOP_BRACKET_H,
                        egui::Stroke::new(2.0, theme::role::LOOP),
                    );
                }
            }

            // The Range tool's span, along the ruler's bottom edge.
            if let Some(range) = self.active_range() {
                let band = egui::Rect::from_min_max(
                    egui::pos2(
                        ruler_origin_x + range.start as f32 * px_per_tick,
                        ruler_viewport_rect.bottom() - 4.0,
                    ),
                    egui::pos2(
                        ruler_origin_x + range.end as f32 * px_per_tick,
                        ruler_viewport_rect.bottom(),
                    ),
                );
                rp.rect_filled(band, 0.0, theme::role::accent());
            }

            if let Some((x0, x1)) = loop_new_preview {
                let band = egui::Rect::from_x_y_ranges(x0..=x1, ruler_viewport_rect.y_range());
                rp.rect_filled(band, 0.0, theme::alpha(theme::role::LOOP, 60));
                for x in [x0, x1] {
                    rp.vline(
                        x,
                        ruler_viewport_rect.y_range(),
                        egui::Stroke::new(2.0, theme::role::LOOP),
                    );
                }
            }
            if let Some(x) = loop_edge_preview_x {
                rp.vline(
                    x,
                    ruler_viewport_rect.y_range(),
                    egui::Stroke::new(2.0, theme::role::LOOP),
                );
            }

            let mut next_label = f32::NEG_INFINITY;
            for (x, bar, is_bar) in visible_beats(ruler_origin_x, ruler_viewport_rect, grid) {
                let tick_top = if is_bar {
                    ruler_viewport_rect.top()
                } else {
                    ruler_viewport_rect.center().y
                };
                rp.line_segment(
                    [
                        egui::pos2(x, tick_top),
                        egui::pos2(x, ruler_viewport_rect.bottom()),
                    ],
                    egui::Stroke::new(
                        if is_bar { 1.5 } else { 1.0 },
                        if is_bar {
                            theme::grid::ruler_bar()
                        } else {
                            theme::grid::ruler_beat()
                        },
                    ),
                );
                if is_bar && meter.bar_tick(bar) < canvas_ticks && x >= next_label {
                    next_label = x + 44.0;
                    let bar_num = bar + 1;
                    rp.text(
                        egui::pos2(x + 4.0, ruler_viewport_rect.top() + 4.0),
                        egui::Align2::LEFT_TOP,
                        format!("{bar_num}"),
                        egui::FontId::monospace(12.0),
                        theme::grid::ruler_text(),
                    );
                }
            }

            for (_, flag) in &marker_flags {
                let x = flag.left();
                rp.vline(
                    x,
                    ruler_viewport_rect.y_range(),
                    egui::Stroke::new(1.5, MARKER_COLOR),
                );
                rp.rect_filled(
                    *flag,
                    egui::CornerRadius {
                        nw: 0,
                        ne: 3,
                        sw: 0,
                        se: 3,
                    },
                    MARKER_COLOR,
                );
                ui.painter().with_clip_rect(lanes_viewport).vline(
                    x,
                    lanes_viewport.y_range(),
                    egui::Stroke::new(1.0, MARKER_COLOR.gamma_multiply(0.35)),
                );
            }

            tempo_lane::ruler_marks(
                &rp,
                ruler_viewport_rect,
                ruler_origin_x,
                px_per_tick,
                &project.tempo_points,
            );
            punch_layout.paint(
                &rp,
                ui.painter().with_clip_rect(lanes_viewport),
                lanes_viewport,
                next_punch.unwrap_or(project.transport.punch_region),
                next_punch.is_some() && !release,
            );
            let ruler_playhead_x = ruler_origin_x + (playhead_tick as f32) * px_per_tick;
            if ruler_playhead_x >= ruler_viewport_rect.left()
                && ruler_playhead_x <= ruler_viewport_rect.right()
            {
                rp.line_segment(
                    [
                        egui::pos2(ruler_playhead_x, ruler_viewport_rect.top()),
                        egui::pos2(ruler_playhead_x, ruler_viewport_rect.bottom()),
                    ],
                    egui::Stroke::new(2.0, theme::role::PLAYHEAD_LINE),
                );
            }
        }
    }
}

fn draw_meter_lane(
    ui: &mut egui::Ui,
    response: egui::Response,
    origin: f32,
    px: f32,
    project: &mut Project,
    meter: &daw_core::SignatureMap,
    locked: bool,
) -> bool {
    let rect = response.rect;
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 0.0, theme::palette::bg0());
    let points = std::iter::once(daw_core::SignaturePoint {
        tick: 0,
        signature: project.transport.time_signature,
    })
    .chain(project.signature_points.iter().copied());
    for point in points {
        let x = origin + point.tick as f32 * px;
        if x > rect.right() {
            break;
        }
        if x + 50.0 < rect.left() {
            continue;
        }
        painter.vline(
            x,
            rect.y_range(),
            egui::Stroke::new(1.5, theme::role::accent()),
        );
        painter.text(
            egui::pos2(x + 5.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            format!(
                "{}/{}",
                point.signature.numerator, point.signature.denominator
            ),
            egui::FontId::monospace(12.0),
            theme::role::accent(),
        );
    }
    if locked {
        return false;
    }
    let key = response.id.with("meter_target");
    if response.secondary_clicked()
        && let Some(pos) = response.interact_pointer_pos()
    {
        let tick = meter.floor(((pos.x - origin) / px).round() as u64, GridDivision::Bar);
        ui.data_mut(|data| data.insert_temp(key, tick));
    }
    let mut changed = false;
    response.context_menu(|ui| {
        let Some(tick) = ui.data(|data| data.get_temp::<u64>(key)) else {
            return;
        };
        ui.label(format!("Meter at bar {}", meter.position(tick).bar));
        for (numerator, denominator) in crate::transport::TIME_SIGNATURES {
            let signature = daw_core::TimeSignature {
                numerator,
                denominator,
            };
            if ui
                .selectable_label(
                    signature == meter.at(tick),
                    format!("{numerator}/{denominator}"),
                )
                .clicked()
            {
                if signature != meter.at(tick) {
                    if tick == 0 {
                        project.transport.time_signature = signature;
                    } else {
                        project
                            .signature_points
                            .push(daw_core::SignaturePoint { tick, signature });
                        daw_core::normalize_signature_points(&mut project.signature_points);
                    }
                    changed = true;
                }
                ui.close();
            }
        }
        if project.signature_points.iter().any(|p| p.tick == tick)
            && ui.button("Remove meter change").clicked()
        {
            project.signature_points.retain(|p| p.tick != tick);
            changed = true;
            ui.close();
        }
    });
    changed
}
