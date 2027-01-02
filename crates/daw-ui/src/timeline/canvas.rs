use super::*;

impl TimelineView {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_canvas(
        &mut self,
        ui: &mut egui::Ui,
        frame: &mut TimelineFrame<'_>,
        grid: Grid<'_>,
        tempo: &daw_core::TempoMap,
        audio_cache: &AudioBufferCache,
        recording_preview: Option<&crate::recording::RecordSession>,
        canvas_width: f32,
        lane_height: f32,
    ) {
        let Grid {
            meter,
            ticks_per_beat,
            px_per_tick,
            playhead_tick,
            ..
        } = grid;

        let project = &mut *frame.project;
        let selected_track_id = &mut *frame.selected_track_id;
        let selected_clip = &mut *frame.selected_clip;
        let out = &mut *frame.out;
        let editor_focus = &mut *frame.editor_focus;
        let actions = &mut *frame.actions;
        let mut lane_rects = Vec::with_capacity(project.tracks.len());
        ui.spacing_mut().item_spacing.y = 0.0;

        let mut lanes_top = None;
        let mut lanes_bottom = 0.0_f32;
        let mut lanes_left = 0.0_f32;
        let mut lanes_right = 0.0_f32;

        for track_idx in 0..project.tracks.len() {
            if self.track_hidden(project, track_idx) {
                continue;
            }
            let track_id = project.tracks[track_idx].id;
            let is_track_selected = *selected_track_id == Some(track_id);
            // Muted, or silent because another track is soloed.
            let track_muted = project.tracks[track_idx].muted
                || (!project.tracks[track_idx].solo
                    && !project.tracks[track_idx].is_return()
                    && project.tracks.iter().any(|t| t.solo && !t.is_return())
                    && !daw_core::Track::solo_audible(&project.tracks[track_idx], &project.tracks));

            let (lane_rect, lane_resp) = ui.allocate_exact_size(
                egui::vec2(canvas_width, self.track_height(&project.tracks[track_idx])),
                egui::Sense::click_and_drag(),
            );
            let lane_label = format!("{} lane", project.tracks[track_idx].name);
            lane_resp
                .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Group, true, &lane_label));
            if lanes_top.is_none() {
                lanes_top = Some(lane_rect.top());
                lanes_left = lane_rect.left();
                lanes_right = lane_rect.right();
            }
            lanes_bottom = lane_rect.bottom();
            lane_rects.push((track_id, lane_rect, lane_rect.intersect(ui.clip_rect())));
            #[cfg(test)]
            self.last_lane_rects.push((track_id, lane_rect));

            // An open automation lane takes the lane's mouse input.
            let frozen = project.tracks[track_idx].is_frozen();
            // Hover cursor over MIDI & audio clip bodies / resize edges.
            let hovered_clip = lane_resp.hover_pos().filter(|_| !frozen).and_then(|pos| {
                find_any_clip_hit(&project.tracks[track_idx], lane_rect, px_per_tick, pos)
            });
            if let Some((hit, _, _)) = hovered_clip {
                self.hover_hint = Some(match hit {
                    SelectedClip::Audio(_) => {
                        "Ctrl/Cmd+drag: Copy · Add Shift: Repeat · Alt+drag: Slip · Edges: Trim · Dots: Fade"
                    }
                    SelectedClip::Midi(_) => {
                        "Ctrl/Cmd+drag: Copy · Add Shift: Repeat · Edges: Trim · Double-click: Edit · 0: Mute"
                    }
                });
            }
            if let Some((_, _, edge)) = hovered_clip {
                ui.ctx().set_cursor_icon(if edge.is_some() {
                    egui::CursorIcon::ResizeHorizontal
                } else {
                    egui::CursorIcon::Grab
                });
            }

            // Clip click / double-click / drag / right-click.
            // Ctrl/Cmd or Shift adds to / removes from the selection.
            let additive = ui.input(|i| i.modifiers.command || i.modifiers.shift);
            if frozen {
                if lane_resp.clicked() || lane_resp.secondary_clicked() {
                    *selected_track_id = Some(track_id);
                    *selected_clip = None;
                    *editor_focus = EditorFocus::Timeline;
                    self.selection.clear();
                }
                if lane_resp.double_clicked() {
                    out.status = Some("Unfreeze the track to edit its clips".to_owned());
                }
                lane_resp
                    .clone()
                    .on_hover_text("Unfreeze the track to edit its clips");
                lane_resp.context_menu(|ui| {
                    if ui.button("Unfreeze Track").clicked() {
                        out.track_render_action =
                            Some(crate::track_render::TrackRenderAction::Unfreeze(track_id));
                        ui.close();
                    }
                });
            } else if lane_resp.secondary_clicked()
                && let Some(pos) = lane_resp.hover_pos()
                && let Some(&(pill_track, pill_clip, _)) = self
                    .take_pill_rects
                    .iter()
                    .find(|(_, _, rect)| rect.contains(pos))
            {
                *selected_track_id = Some(pill_track);
                *selected_clip = Some(pill_clip);
                self.selection = vec![(pill_track, pill_clip)];
                self.take_menu = Some((pill_track, pill_clip));
            } else if lane_resp.clicked()
                && let Some(pos) = lane_resp.interact_pointer_pos()
                && let Some(&(pill_track, pill_clip, _)) = self
                    .take_pill_rects
                    .iter()
                    .find(|(_, _, rect)| rect.contains(pos))
            {
                *editor_focus = EditorFocus::Timeline;
                ui.ctx().memory_mut(|m| m.stop_text_input());
                *selected_track_id = Some(pill_track);
                *selected_clip = Some(pill_clip);
                self.selection = vec![(pill_track, pill_clip)];
                // The second click of a double-click would close them again.
                if !lane_resp.double_clicked() {
                    self.toggle_take_lanes(pill_track);
                }
            } else if self.edit_mode == EditMode::Range
                && lane_resp.drag_started()
                && let Some(pos) = ui
                    .input(|i| i.pointer.press_origin())
                    .or_else(|| lane_resp.interact_pointer_pos())
            {
                // Range tool: any drag on a lane selects time, over clips too.
                *editor_focus = EditorFocus::Timeline;
                ui.ctx().memory_mut(|m| m.stop_text_input());
                *selected_track_id = Some(track_id);
                *selected_clip = None;
                let tick = meter.snap(pointer_tick(pos, lane_rect, px_per_tick), self.snap);
                self.begin_range(track_id, tick);
            } else if self.edit_mode == EditMode::Range && lane_resp.clicked() {
                // A click drops the range and selects the track.
                *editor_focus = EditorFocus::Timeline;
                *selected_track_id = Some(track_id);
                self.clear_range_selection();
            } else if lane_resp.drag_started()
                && let Some(pos) = ui
                    .input(|i| i.pointer.press_origin())
                    .or_else(|| lane_resp.interact_pointer_pos())
            {
                *editor_focus = EditorFocus::Timeline;
                ui.ctx().memory_mut(|m| m.stop_text_input());
                *selected_track_id = Some(track_id);
                if let Some(&(pill_track, pill_clip, _)) = self
                    .take_pill_rects
                    .iter()
                    .find(|(_, _, rect)| rect.contains(pos))
                {
                    *selected_track_id = Some(pill_track);
                    *selected_clip = Some(pill_clip);
                    self.selection = vec![(pill_track, pill_clip)];
                    // A click with a shaky hand. Right-click opens the quick
                    // switcher.
                    self.toggle_take_lanes(pill_track);
                } else if let Some((clip_id, fade_out)) =
                    fade_handle_hit(&project.tracks[track_idx], lane_rect, px_per_tick, pos)
                {
                    let hit = SelectedClip::Audio(clip_id);
                    self.selection = vec![(track_id, hit)];
                    *selected_clip = Some(hit);
                    self.drag = TimelineDrag::Fade {
                        track_id,
                        clip_id,
                        fade_out,
                    };
                } else if let Some((hit, cstart, is_resize)) =
                    find_any_clip_hit(&project.tracks[track_idx], lane_rect, px_per_tick, pos)
                {
                    if !self.selection.contains(&(track_id, hit)) {
                        // Ctrl/Cmd-click still toggles selection. On a body drag the
                        // same modifier means copy, not "include the old selection".
                        let copying = is_resize.is_none()
                            && ui.input(|i| {
                                i.modifiers.command
                                    && !(i.modifiers.alt && matches!(hit, SelectedClip::Audio(_)))
                            });
                        if additive && !copying {
                            self.selection.push((track_id, hit));
                        } else {
                            self.selection = vec![(track_id, hit)];
                        }
                    }
                    *selected_clip = Some(hit);
                    let pointer_tick = pointer_tick(pos, lane_rect, px_per_tick);
                    let slip = match hit {
                        SelectedClip::Audio(cid)
                            if ui.input(|i| i.modifiers.alt) && is_resize.is_none() =>
                        {
                            project
                                .audio_clip(track_id, cid)
                                .map(|_| TimelineDrag::Slip {
                                    track_id,
                                    clip_id: cid,
                                    start_x: pos.x,
                                })
                        }
                        _ => None,
                    };
                    self.drag = slip.unwrap_or(match is_resize {
                        Some(start) => TimelineDrag::Trimming {
                            track_id,
                            clip: hit,
                            start,
                        },
                        None => TimelineDrag::Moving {
                            track_id,
                            clip: hit,
                            repeating: false,
                            grab_offset_ticks: pointer_tick as i64 - cstart as i64,
                        },
                    });
                    if let TimelineDrag::Slip {
                        track_id: slip_track,
                        clip_id: slip_clip,
                        ..
                    } = self.drag
                    {
                        // Linked takes slip together; a group that no longer
                        // lines up slips only the grabbed clip, with a warning.
                        let (members, aligned) = slip_members(project, slip_track, slip_clip);
                        if !aligned {
                            out.status = Some(LINK_WARNING.into());
                        }
                        self.slip_members = members;
                    }
                } else {
                    // Empty-lane drag: rubber-band (marquee)
                    // selection across lanes. Shift/Ctrl
                    // adds to the pre-drag selection.
                    self.marquee_base = if additive {
                        self.selection.clone()
                    } else {
                        Vec::new()
                    };
                    if !additive {
                        self.selection.clear();
                    }
                    self.drag = TimelineDrag::Marquee {
                        origin: pos,
                        current: pos,
                    };
                }
            } else if lane_resp.double_clicked()
                && let Some(pos) = lane_resp.interact_pointer_pos()
            {
                *editor_focus = EditorFocus::Timeline;
                ui.ctx().memory_mut(|m| m.stop_text_input());
                *selected_track_id = Some(track_id);
                if let Some((hit, _, _)) =
                    find_any_clip_hit(&project.tracks[track_idx], lane_rect, px_per_tick, pos)
                {
                    *selected_clip = Some(hit);
                    // Double-click the name strip to rename; the body opens
                    // the editor.
                    let on_header = hit.bounds(project, track_id).is_some_and(|(start, len)| {
                        let r = clip_rect(lane_rect, start, len, px_per_tick);
                        pos.y <= r.top() + CLIP_HEADER_HEIGHT
                    });
                    if on_header {
                        self.start_clip_rename(project, track_id, hit);
                    } else {
                        out.edit_tick =
                            Some(((pos.x - lane_rect.left()).max(0.) / px_per_tick).floor() as u64);
                        out.open_clip_editor = true;
                    }
                } else {
                    let raw_tick =
                        ((pos.x - lane_rect.left()).max(0.0) / px_per_tick).round() as u64;
                    let start_tick = meter.floor(raw_tick, self.snap);
                    let clip_num = project.tracks[track_idx].clips.len() + 1;
                    let len = project.new_clip_length(
                        start_tick,
                        meter.shift_bars(start_tick, 2).saturating_sub(start_tick),
                    );
                    if let Some(cid) =
                        project.add_clip(track_id, format!("Clip {clip_num}"), start_tick, len)
                    {
                        *selected_clip = Some(SelectedClip::Midi(cid));
                        out.sequence_dirty = true;
                        out.discrete_edited = true;
                        out.open_clip_editor = true;
                    }
                }
            } else if lane_resp.clicked()
                && let Some(pos) = lane_resp.interact_pointer_pos()
            {
                *editor_focus = EditorFocus::Timeline;
                ui.ctx().memory_mut(|m| m.stop_text_input());
                let hit =
                    find_any_clip_hit(&project.tracks[track_idx], lane_rect, px_per_tick, pos)
                        .map(|(hit, _, _)| (track_id, hit));
                // Alt-click splits the clip under the mouse at the snapped
                // position (Alt-drag stays slip, Alt+arrows stay nudge).
                let split_at = ui
                    .input(|i| i.modifiers.alt && !i.modifiers.command && !i.modifiers.shift)
                    .then(|| meter.snap(pointer_tick(pos, lane_rect, px_per_tick), self.snap));
                match hit {
                    Some(entry) if split_at.is_some() => {
                        self.selection = vec![entry];
                        *selected_track_id = Some(track_id);
                        *selected_clip = Some(entry.1);
                        if let Some(tick) = split_at {
                            actions.push(ClipAction::SplitAt(tick));
                        }
                    }
                    Some(entry) if additive => {
                        if let Some(index) = self.selection.iter().position(|e| *e == entry) {
                            self.selection.remove(index);
                            let primary = self.selection.last().copied();
                            *selected_track_id = Some(primary.map_or(track_id, |e| e.0));
                            *selected_clip = primary.map(|e| e.1);
                        } else {
                            self.selection.push(entry);
                            *selected_track_id = Some(track_id);
                            *selected_clip = Some(entry.1);
                        }
                    }
                    Some(entry) => {
                        self.selection = vec![entry];
                        *selected_track_id = Some(track_id);
                        *selected_clip = Some(entry.1);
                    }
                    None => {
                        *selected_track_id = Some(track_id);
                        if !additive {
                            self.selection.clear();
                            *selected_clip = None;
                        }
                    }
                }
            } else if lane_resp.secondary_clicked()
                && let Some(pos) = lane_resp.interact_pointer_pos()
            {
                *editor_focus = EditorFocus::Timeline;
                ui.ctx().memory_mut(|m| m.stop_text_input());
                *selected_track_id = Some(track_id);
                self.menu_clip =
                    find_any_clip_hit(&project.tracks[track_idx], lane_rect, px_per_tick, pos)
                        .map(|(hit, _, _)| (track_id, hit));
                self.menu_lane = None;
                if let Some((_, clip)) = self.menu_clip {
                    if !self.selection.contains(&(track_id, clip)) {
                        self.selection = vec![(track_id, clip)];
                    }
                    *selected_clip = Some(clip);
                } else {
                    let tick = meter.floor(pointer_tick(pos, lane_rect, px_per_tick), self.snap);
                    self.menu_lane = Some((track_id, tick));
                }
            }

            if let Some((owner, clip)) = self.menu_clip
                && owner == track_id
                && project.tracks[track_idx].accepts_clips()
                && !frozen
            {
                let group = self.selection.clone();
                let version = self.versions.playing(project, track_id);
                lane_resp.context_menu(|ui| {
                    if let Some(action) = clip_menu(
                        ui,
                        project,
                        audio_cache,
                        track_id,
                        clip,
                        playhead_tick,
                        self.snap,
                        self.range_paste_destination(project),
                        &group,
                        frame.section_time_locked,
                        version,
                    ) {
                        actions.push(action);
                    }
                });
            } else if let Some((owner, tick)) = self.menu_lane
                && owner == track_id
                && project.tracks[track_idx].accepts_clips()
                && !frozen
            {
                lane_resp.context_menu(|ui| {
                    if ui.button("New MIDI Clip Here").clicked() {
                        actions.push(ClipAction::NewClip {
                            track: track_id,
                            tick,
                        });
                        ui.close();
                    }
                    let range_destination = self.range_paste_destination(project);
                    let (paste_track, paste_tick) = range_destination.unwrap_or((track_id, tick));
                    if let Some(action) = paste_menu_item(
                        ui,
                        paste_track,
                        paste_tick,
                        if range_destination.is_some() {
                            "Paste at Range Start"
                        } else {
                            "Paste Here"
                        },
                    ) {
                        actions.push(action);
                        ui.close();
                    }
                });
            }

            // Paint lane background & bar/beat lines.
            let lp = ui.painter_at(lane_rect);
            // Lanes sit below the panel surface so clips, not chrome, stand out.
            let lane_bg = if is_track_selected {
                theme::grid::lane_selected()
            } else if track_idx % 2 == 1 {
                // Subtle zebra striping on odd lanes.
                theme::grid::lane_alt()
            } else {
                lane_bg()
            };
            lp.rect_filled(lane_rect, 0.0, lane_bg);
            // Zebra bar shading (theme tokens).
            for (x, bar_idx, is_bar) in visible_beats(lane_rect.left(), lp.clip_rect(), grid) {
                if is_bar {
                    let x1 = (lane_rect.left() + meter.bar_tick(bar_idx + 1) as f32 * px_per_tick)
                        .min(lane_rect.right());
                    lp.rect_filled(
                        egui::Rect::from_min_max(
                            egui::pos2(x, lane_rect.top()),
                            egui::pos2(x1, lane_rect.bottom()),
                        ),
                        0.0,
                        if bar_idx.is_multiple_of(2) {
                            theme::palette::canvas().gamma_multiply(0.55)
                        } else {
                            theme::palette::canvas_alt().gamma_multiply(0.55)
                        },
                    );
                }
                lp.line_segment(
                    [
                        egui::pos2(x, lane_rect.top()),
                        egui::pos2(x, lane_rect.bottom()),
                    ],
                    egui::Stroke::new(
                        1.0,
                        if is_bar {
                            theme::grid::major_line()
                        } else {
                            theme::grid::minor_line()
                        },
                    ),
                );
            }
            lp.line_segment(
                [
                    egui::pos2(lane_rect.left(), lane_rect.bottom()),
                    egui::pos2(lane_rect.right(), lane_rect.bottom()),
                ],
                egui::Stroke::new(1.0, theme::palette::lane_divider()),
            );

            let track_accent = crate::track_accent_color(&project.tracks[track_idx]);
            if let Some(clip) = &project.tracks[track_idx].frozen {
                let cr = clip_rect(lane_rect, clip.start_tick, clip.length_ticks, px_per_tick);
                let decoded = audio_cache.get_cached(Path::new(&clip.file_path));
                let fill = if decoded.is_some() {
                    clip_fill(track_accent, is_track_selected)
                } else {
                    theme::role::MISSING
                };
                lp.rect_filled(cr, 4.0, fill);
                let label = if decoded.is_some() {
                    "Frozen"
                } else {
                    "Frozen · audio unavailable"
                };
                lp.text(
                    cr.min + egui::vec2(6.0, 3.0),
                    egui::Align2::LEFT_TOP,
                    label,
                    egui::FontId::proportional(12.0),
                    theme::palette::HIGHLIGHT,
                );
                if let Some(buffer) = decoded {
                    let mut waveform = cr.shrink(4.0);
                    waveform.min.y += 12.0;
                    draw_arranged_waveform(&lp, waveform, buffer, clip, tempo, track_accent);
                }
                continue;
            }
            // Collapsed group: translucent silhouettes of member clips.
            if project.tracks[track_idx].is_group() && self.collapsed_groups.contains(&track_id) {
                for member in project
                    .tracks
                    .iter()
                    .filter(|t| t.output_bus == Some(track_id))
                {
                    let member_accent = crate::track_accent_color(member);
                    for clip in member
                        .clips
                        .iter()
                        .map(|c| (c.start_tick, c.length_ticks))
                        .chain(
                            member
                                .audio_clips
                                .iter()
                                .map(|c| (c.start_tick, c.length_ticks)),
                        )
                    {
                        let cr = clip_rect(lane_rect, clip.0, clip.1, px_per_tick);
                        lp.rect_filled(cr.shrink(1.0), 3.0, member_accent.gamma_multiply(0.32));
                    }
                }
            }
            // Paint MIDI clips in this track.
            for clip in &project.tracks[track_idx].clips {
                let copies = project.linked_copies(clip.id);
                let cr = clip_rect(lane_rect, clip.start_tick, clip.length_ticks, px_per_tick);
                let selected = self
                    .selection
                    .contains(&(track_id, SelectedClip::Midi(clip.id)));
                let (_, focused) = register_clip(
                    ui,
                    cr,
                    track_id,
                    SelectedClip::Midi(clip.id),
                    &linked_name(&clip.name, copies.len()),
                    selected_track_id,
                    selected_clip,
                    editor_focus,
                    &mut frame.clip_has_focus,
                );
                // Off-screen clips stay registered (keyboard focus, screen
                // readers) but are not painted.
                if !cr.intersects(lp.clip_rect())
                    && !self
                        .clip_renaming
                        .as_ref()
                        .is_some_and(|r| (r.0, r.1) == (track_id, SelectedClip::Midi(clip.id)))
                {
                    continue;
                }
                let clip_accent = crate::clip_accent_color(&project.tracks[track_idx], clip.color);
                let fill = if track_muted || clip.muted {
                    theme::palette::muted_fill()
                } else {
                    clip_fill(clip_accent, selected)
                };
                lp.rect_filled(cr, 4.0, fill);
                if clip.muted {
                    // Diagonal hatch marks muted clips.
                    let mut x = cr.left() + 6.0;
                    while x < cr.right() - 4.0 {
                        lp.line_segment(
                            [
                                egui::pos2(x, cr.bottom() - 3.0),
                                egui::pos2(x + 8.0, cr.top() + 3.0),
                            ],
                            egui::Stroke::new(1.0, theme::alpha(theme::grid::CLIP_LINE, 70)),
                        );
                        x += 14.0;
                    }
                }
                // Track identity left accent bar.
                lp.rect_filled(
                    egui::Rect::from_min_max(
                        cr.min,
                        egui::pos2((cr.left() + 3.0).min(cr.right()), cr.bottom()),
                    ),
                    1.0,
                    clip_accent.gamma_multiply(if clip.muted { 0.4 } else { 1.0 }),
                );
                lp.rect_stroke(
                    cr,
                    4.0,
                    egui::Stroke::new(
                        if focused {
                            2.5
                        } else if selected {
                            2.0
                        } else {
                            1.0
                        },
                        if focused {
                            theme::role::focus()
                        } else {
                            clip_outline(clip_accent, selected)
                        },
                    ),
                    egui::StrokeKind::Inside,
                );

                let header_h = CLIP_HEADER_HEIGHT;
                let header_rect = egui::Rect::from_min_max(
                    cr.min,
                    egui::pos2(cr.right(), (cr.top() + header_h).min(cr.bottom())),
                );
                lp.rect_filled(
                    header_rect,
                    CLIP_HEADER_RADIUS,
                    theme::alpha(theme::palette::SHADOW, 56),
                );
                if self.review_clips.contains(&(track_id, clip.id)) {
                    lp.hline(
                        header_rect.x_range(),
                        header_rect.bottom() - 2.,
                        (4., theme::role::SOLO),
                    );
                }
                if self
                    .clip_renaming
                    .as_ref()
                    .is_some_and(|r| (r.0, r.1) == (track_id, SelectedClip::Midi(clip.id)))
                {
                    frame.rename_rect = Some(header_rect.intersect(lp.clip_rect()));
                }
                // The copies of the selected clip's phrase stand out.
                let title_rect = if copies.is_empty() {
                    header_rect
                } else {
                    let same = matches!(*selected_clip, Some(SelectedClip::Midi(id)) if copies.contains(&id));
                    paint_link_mark(&lp, header_rect, same)
                };
                // The note preview already says "MIDI"; the header is for the name.
                let title = format!("{}{}", if clip.muted { "[Muted] " } else { "" }, clip.name);
                if !short_clip(cr) {
                    paint_clip_title(&lp, title_rect, title.clone(), None);
                }
                if clip.takes.len() > 1 {
                    let rect = paint_take_pill(&lp, cr, clip.takes.len(), clip.active_take);
                    self.take_pill_rects_next
                        .push((track_id, SelectedClip::Midi(clip.id), rect));
                }

                let preview_rect = clip_preview_rect(cr);
                draw_midi_preview(
                    &lp,
                    preview_rect,
                    clip,
                    lerp_color(track_accent, theme::palette::HIGHLIGHT, 0.72),
                );
                if short_clip(cr) {
                    paint_clip_title(&lp, title_rect, title, Some(fill));
                }
                if clip.looped {
                    paint_loop_dividers(&lp, cr, clip.length_ticks, clip.loop_cycle_ticks());
                }
                if selected
                    || hovered_clip.is_some_and(|(hit, _, _)| hit == SelectedClip::Midi(clip.id))
                {
                    paint_clip_trim_handle(&lp, cr);
                }
            }

            // Paint Audio clips in this track (with downsampled peak waveforms).
            for ac in &project.tracks[track_idx].audio_clips {
                let cr = clip_rect(lane_rect, ac.start_tick, ac.length_ticks, px_per_tick);
                let selected = self
                    .selection
                    .contains(&(track_id, SelectedClip::Audio(ac.id)));
                let (_, focused) = register_clip(
                    ui,
                    cr,
                    track_id,
                    SelectedClip::Audio(ac.id),
                    &ac.name,
                    selected_track_id,
                    selected_clip,
                    editor_focus,
                    &mut frame.clip_has_focus,
                );
                // Off-screen clips stay registered (keyboard focus, screen
                // readers) but are not painted.
                if !cr.intersects(lp.clip_rect())
                    && !self
                        .clip_renaming
                        .as_ref()
                        .is_some_and(|r| (r.0, r.1) == (track_id, SelectedClip::Audio(ac.id)))
                {
                    continue;
                }
                let decoded = audio_cache.get_cached(Path::new(&ac.file_path));
                let missing = decoded.is_none();

                let clip_accent = crate::clip_accent_color(&project.tracks[track_idx], ac.color);
                let fill = if missing {
                    theme::role::MISSING
                } else if track_muted || ac.muted {
                    theme::palette::muted_fill()
                } else {
                    clip_fill(clip_accent, selected)
                };
                lp.rect_filled(cr, 4.0, fill);
                if ac.muted {
                    let mut x = cr.left() + 6.0;
                    while x < cr.right() - 4.0 {
                        lp.line_segment(
                            [
                                egui::pos2(x, cr.bottom() - 3.0),
                                egui::pos2(x + 8.0, cr.top() + 3.0),
                            ],
                            egui::Stroke::new(1.0, theme::alpha(theme::grid::CLIP_LINE, 70)),
                        );
                        x += 14.0;
                    }
                }
                lp.rect_filled(
                    egui::Rect::from_min_max(
                        cr.min,
                        egui::pos2((cr.left() + 3.0).min(cr.right()), cr.bottom()),
                    ),
                    1.0,
                    track_accent,
                );
                lp.rect_stroke(
                    cr,
                    4.0,
                    egui::Stroke::new(
                        if focused {
                            2.5
                        } else if selected {
                            2.0
                        } else {
                            1.0
                        },
                        if focused {
                            theme::role::focus()
                        } else if missing {
                            theme::role::MISSING_EDGE
                        } else {
                            clip_outline(clip_accent, selected)
                        },
                    ),
                    egui::StrokeKind::Inside,
                );

                let header_h = CLIP_HEADER_HEIGHT;
                let header_rect = egui::Rect::from_min_max(
                    cr.min,
                    egui::pos2(cr.right(), (cr.top() + header_h).min(cr.bottom())),
                );
                lp.rect_filled(
                    header_rect,
                    CLIP_HEADER_RADIUS,
                    theme::alpha(theme::palette::SHADOW, 56),
                );
                if self.review_clips.contains(&(track_id, ac.id)) {
                    lp.hline(
                        header_rect.x_range(),
                        header_rect.bottom() - 2.,
                        (4., theme::role::SOLO),
                    );
                }
                if self
                    .clip_renaming
                    .as_ref()
                    .is_some_and(|r| (r.0, r.1) == (track_id, SelectedClip::Audio(ac.id)))
                {
                    frame.rename_rect = Some(header_rect.intersect(lp.clip_rect()));
                }
                let mut title_label = if missing {
                    format!("{} (missing)", ac.name)
                } else if ac.muted {
                    format!("[Muted] {}", ac.name)
                } else {
                    ac.name.clone()
                };
                if ac.has_pitch_shift() {
                    let semis = i32::from(ac.pitch_semitones);
                    let cents = ac.detune_cents.round() as i32;
                    title_label.push_str(&match (semis, cents) {
                        (0, c) => format!(" ({c:+} ct)"),
                        (s, 0) => format!(" ({s:+} st)"),
                        (s, c) => format!(" ({s:+} st {c:+} ct)"),
                    });
                }
                if !short_clip(cr) {
                    paint_clip_title(&lp, header_rect, title_label.clone(), None);
                }
                if ac.takes.len() > 1 {
                    let rect = paint_take_pill(&lp, cr, ac.takes.len(), ac.active_take);
                    self.take_pill_rects_next
                        .push((track_id, SelectedClip::Audio(ac.id), rect));
                }

                let preview_rect = clip_preview_rect(cr);
                if let Some(buf) = decoded
                    && preview_rect.height() > 4.0
                    && !buf.peaks.is_empty()
                {
                    draw_arranged_waveform(
                        &lp.with_clip_rect(preview_rect),
                        preview_rect,
                        buf,
                        ac,
                        tempo,
                        lerp_color(
                            clip_accent,
                            theme::palette::HIGHLIGHT,
                            if selected { 0.68 } else { 0.42 },
                        ),
                    );
                }
                if short_clip(cr) {
                    paint_clip_title(&lp, header_rect, title_label, Some(fill));
                }
                paint_fades(&lp, cr, ac, px_per_tick);
                if !ac.recording_gaps.is_empty() {
                    let visible = lp.clip_rect();
                    for (a, b) in ac.gap_ticks(
                        tempo,
                        pointer_tick(visible.min, lane_rect, px_per_tick),
                        pointer_tick(visible.max, lane_rect, px_per_tick).saturating_add(1),
                    ) {
                        let x = lane_rect.left() + a as f32 * px_per_tick;
                        let width = ((b - a) as f32 * px_per_tick).max(3.);
                        let gap = egui::Rect::from_min_size(
                            egui::pos2(x, cr.top()),
                            egui::vec2(width, cr.height()),
                        );
                        lp.rect_filled(
                            gap.intersect(cr),
                            0.,
                            theme::alpha(theme::role::DROPOUT, 190),
                        );
                    }
                }
                if let Some(preview) = self
                    .strip_preview
                    .as_ref()
                    .filter(|p| p.track_id == track_id && p.clip_id == ac.id)
                {
                    paint_strip_preview(
                        &lp,
                        cr,
                        header_h,
                        lane_rect,
                        px_per_tick,
                        &preview.removed,
                    );
                }
                if ac.looped {
                    paint_loop_dividers(&lp, cr, ac.length_ticks, ac.loop_cycle_ticks());
                }
                if selected
                    || hovered_clip.is_some_and(|(hit, _, _)| hit == SelectedClip::Audio(ac.id))
                {
                    paint_clip_trim_handle(&lp, cr);
                    if cr.width() >= 24.0 {
                        for (_, center) in fade_handle_centers(cr, ac, px_per_tick) {
                            lp.circle(
                                center,
                                4.0,
                                theme::palette::HIGHLIGHT,
                                egui::Stroke::new(1.0, theme::alpha(theme::palette::SHADOW, 160)),
                            );
                        }
                    }
                }
            }
            // Automatic crossfade X-zones for overlapping neighbors.
            {
                let mut sorted: Vec<&daw_core::AudioClip> =
                    project.tracks[track_idx].audio_clips.iter().collect();
                sorted.sort_by_key(|ac| (ac.start_tick, ac.id));
                for pair in sorted.windows(2) {
                    let (a, b) = (pair[0], pair[1]);
                    let a_end = a.start_tick.saturating_add(a.length_ticks);
                    let b_end = b.start_tick.saturating_add(b.length_ticks);
                    if a_end <= b.start_tick || b.start_tick <= a.start_tick || a_end >= b_end {
                        continue;
                    }
                    let x0 = lane_rect.left() + b.start_tick as f32 * px_per_tick;
                    let x1 = lane_rect.left() + a_end as f32 * px_per_tick;
                    let zone = egui::Rect::from_min_max(
                        egui::pos2(x0, lane_rect.top()),
                        egui::pos2(x1, lane_rect.bottom()),
                    );
                    if x1 <= x0 || !lp.clip_rect().intersects(zone) {
                        continue;
                    }
                    let stroke =
                        egui::Stroke::new(1.0, theme::alpha(theme::palette::HIGHLIGHT, 90));
                    lp.line_segment(
                        [
                            egui::pos2(x0, lane_rect.top()),
                            egui::pos2(x1, lane_rect.bottom()),
                        ],
                        stroke,
                    );
                    lp.line_segment(
                        [
                            egui::pos2(x0, lane_rect.bottom()),
                            egui::pos2(x1, lane_rect.top()),
                        ],
                        stroke,
                    );
                }
            }
            // Draw every destination in the pass, with its own captured peaks.
            if let Some(session) = recording_preview
                && let Some(rec_start) = session.preview_start(track_id)
            {
                let rec_len = playhead_tick.saturating_sub(rec_start).max(ticks_per_beat);
                let rec_rect = clip_rect(lane_rect, rec_start, rec_len, px_per_tick);
                lp.rect_filled(rec_rect, 4.0, theme::role::REC_FILL);
                lp.rect_stroke(
                    rec_rect,
                    4.0,
                    egui::Stroke::new(2.0, theme::role::REC_EDGE),
                    egui::StrokeKind::Inside,
                );
                if let Some((peaks, rate)) = session.waveform(track_id) {
                    let wave = lp.with_clip_rect(rec_rect.shrink(2.0));
                    let mid = rec_rect.center().y + 6.0;
                    let half = (rec_rect.height() - 20.0).max(4.0) * 0.5;
                    let rate = rate.max(1);
                    let start_sample = tempo.tick_to_sample(rec_start, rate);
                    let bucket_frames = crate::recording::RECORDING_PEAK_FRAMES as u64;
                    let step_ticks = tempo.sample_to_tick_f64(start_sample + bucket_frames, rate)
                        - rec_start as f64;
                    let step_px = step_ticks as f32 * px_per_tick;
                    // Merge peaks so each drawn column is at least a pixel wide.
                    let per_px = (1.0 / step_px.max(1e-3)).ceil().max(1.0) as usize;
                    for (column, chunk) in peaks.chunks(per_px).enumerate() {
                        let peak = chunk.iter().fold(0.0_f32, |a, &b| a.max(b)).min(1.0);
                        let sample =
                            start_sample.saturating_add((column * per_px) as u64 * bucket_frames);
                        let tick = tempo.sample_to_tick_f64(sample, rate);
                        let x = rec_rect.left()
                            + (tick - rec_start as f64).max(0.0) as f32 * px_per_tick;
                        if x > rec_rect.right() {
                            break;
                        }
                        let h = (peak * half).max(0.5);
                        wave.vline(
                            x,
                            (mid - h)..=(mid + h),
                            egui::Stroke::new(1.0, theme::role::REC_WAVE),
                        );
                    }
                }
                lp.with_clip_rect(rec_rect).text(
                    egui::pos2(rec_rect.left() + 6.0, rec_rect.top() + 3.0),
                    egui::Align2::LEFT_TOP,
                    "● Recording…",
                    egui::FontId::proportional(12.0),
                    theme::palette::HIGHLIGHT,
                );
            }
            if !frozen {
                let params: Vec<AutoParam> = self
                    .automation_lanes
                    .get(&track_id)
                    .cloned()
                    .unwrap_or_default();
                for param in params {
                    let (sub_rect, sub_resp) = ui.allocate_exact_size(
                        egui::vec2(canvas_width, AUTO_LANE_HEIGHT),
                        egui::Sense::click_and_drag(),
                    );
                    lanes_bottom = sub_rect.bottom();
                    self.automation_lane(
                        ui,
                        project,
                        LaneTarget::Track(track_id),
                        param,
                        sub_rect,
                        &sub_resp,
                        px_per_tick,
                        meter,
                        out,
                    );
                }
                // Vertical take lanes (swipe-comping): one
                // row per take; dragging across a row comps
                // that take into the clip over the range.
                if self.expanded_takes.contains(&track_id) {
                    let track = &project.tracks[track_idx];
                    if versions::has_row(track) {
                        let (row, action) = self.version_canvas_row(
                            ui,
                            project,
                            track,
                            canvas_width,
                            audio_cache,
                            frame.section_time_locked,
                        );
                        lanes_bottom = row.bottom();
                        actions.extend(action.map(|a| ClipAction::Version(track_id, a)));
                    }
                    let take_count = track
                        .clips
                        .iter()
                        .map(|c| c.takes.len())
                        .max()
                        .into_iter()
                        .chain(track.audio_clips.iter().map(|c| c.takes.len()))
                        .max()
                        .unwrap_or(0);
                    if take_count > 1 {
                        // Snapshot take structure before lending `project` mutably on swipe.
                        let midi_takes: Vec<(u64, usize, usize)> = track
                            .clips
                            .iter()
                            .filter(|c| c.takes.len() > 1)
                            .map(|c| (c.id, c.active_take, c.takes.len()))
                            .collect();
                        let audio_takes: Vec<(u64, usize, usize)> = track
                            .audio_clips
                            .iter()
                            .filter(|c| c.takes.len() > 1)
                            .map(|c| (c.id, c.active_take, c.takes.len()))
                            .collect();
                        let accent = crate::track_accent_color(track);
                        for take_idx in 0..take_count {
                            let (sub_rect, sub_resp) = ui.allocate_exact_size(
                                egui::vec2(canvas_width, TAKE_LANE_HEIGHT),
                                egui::Sense::click_and_drag(),
                            );
                            lanes_bottom = sub_rect.bottom();
                            let lp = ui.painter();
                            lp.rect_filled(
                                sub_rect,
                                2.0,
                                if take_idx % 2 == 0 {
                                    theme::grid::lane_selected()
                                } else {
                                    theme::grid::take_alt()
                                },
                            );
                            // Mini previews per clip on this take row.
                            for clip in project.tracks[track_idx].clips.iter() {
                                let Some(take) = clip.takes.get(take_idx) else {
                                    continue;
                                };
                                let cr = clip_rect(
                                    sub_rect,
                                    clip.start_tick,
                                    clip.length_ticks,
                                    px_per_tick,
                                );
                                if clip.active_take == take_idx {
                                    lp.rect_stroke(
                                        cr,
                                        2.0,
                                        egui::Stroke::new(1.5, accent),
                                        egui::StrokeKind::Inside,
                                    );
                                }
                                for note in &take.notes {
                                    let nx = cr.left() + note.start_tick as f32 * px_per_tick;
                                    let nw = (note.duration_ticks as f32 * px_per_tick).max(2.0);
                                    lp.rect_filled(
                                        egui::Rect::from_min_size(
                                            egui::pos2(nx, cr.top() + 4.0),
                                            egui::vec2(nw, (cr.height() - 8.0).max(3.0)),
                                        ),
                                        1.0,
                                        accent.gamma_multiply(0.7),
                                    );
                                }
                            }
                            for ac in project.tracks[track_idx].audio_clips.iter() {
                                let Some(take) = ac.takes.get(take_idx) else {
                                    continue;
                                };
                                let cr = clip_rect(
                                    sub_rect,
                                    ac.start_tick,
                                    ac.length_ticks,
                                    px_per_tick,
                                );
                                if ac.active_take == take_idx {
                                    lp.rect_stroke(
                                        cr,
                                        2.0,
                                        egui::Stroke::new(1.5, accent),
                                        egui::StrokeKind::Inside,
                                    );
                                }
                                if let Some(buf) =
                                    audio_cache.get_cached(Path::new(&take.file_path))
                                {
                                    let mut view = ac.clone();
                                    view.offset_secs = take.offset_secs;
                                    draw_arranged_waveform(
                                        &lp.with_clip_rect(cr),
                                        cr.shrink(1.0),
                                        buf,
                                        &view,
                                        tempo,
                                        accent.gamma_multiply(0.8),
                                    );
                                }
                            }
                            // Swipe-comp on drag release; plain click activates the take.
                            // The pointer forgets where it was pressed on release, so
                            // the swipe remembers it.
                            if sub_resp.drag_started() {
                                self.take_swipe = ui
                                    .input(|i| i.pointer.press_origin())
                                    .map(|at| (track_id, pointer_tick(at, sub_rect, px_per_tick)));
                            }
                            let drag_range = self
                                .take_swipe
                                .filter(|(track, _)| {
                                    *track == track_id
                                        && (sub_resp.dragged() || sub_resp.drag_stopped())
                                })
                                .zip(sub_resp.interact_pointer_pos())
                                .map(|((_, from), at)| {
                                    let from = meter.snap(from, self.snap);
                                    let to = meter
                                        .snap(pointer_tick(at, sub_rect, px_per_tick), self.snap);
                                    (from.min(to), from.max(to))
                                });
                            if let Some((t0, t1)) = drag_range {
                                let x = |tick: u64| sub_rect.left() + tick as f32 * px_per_tick;
                                let swiped = egui::Rect::from_x_y_ranges(
                                    x(t0)..=x(t1).max(x(t0) + 1.0),
                                    sub_rect.y_range(),
                                );
                                lp.rect_filled(
                                    swiped,
                                    0.0,
                                    theme::role::accent().gamma_multiply(0.18),
                                );
                                lp.rect_stroke(
                                    swiped,
                                    0.0,
                                    egui::Stroke::new(1.0, theme::role::accent()),
                                    egui::StrokeKind::Inside,
                                );
                            }
                            if sub_resp.drag_stopped() {
                                self.take_swipe = None;
                            }
                            if sub_resp.drag_stopped()
                                && let Some((t0, t1)) = drag_range
                                && t1 > t0
                            {
                                // Validate the entire swipe across adjacent clips
                                // before changing any lane, including mixed MIDI.
                                if !swipe_ready(project, track_id, &audio_takes, take_idx, t0, t1) {
                                    out.status = Some(LINK_WARNING.into());
                                    continue;
                                }
                                let mut comped = false;
                                // No early exit: a swipe spanning
                                // several clips comps them all.
                                for &(cid, _, tc) in &midi_takes {
                                    if take_idx < tc
                                        && project
                                            .comp_midi_take_range(track_id, cid, take_idx, t0, t1)
                                    {
                                        comped = true;
                                        out.sequence_dirty = true;
                                    }
                                }
                                // Mixed swipes comp both: audio takes
                                // comp even when MIDI already comped.
                                for &(cid, _, tc) in &audio_takes {
                                    if take_idx < tc
                                        && project
                                            .audio_clip(track_id, cid)
                                            .is_some_and(|c| c.start_tick < t1 && c.end_tick() > t0)
                                        && linked_take(
                                            project,
                                            track_id,
                                            cid,
                                            take_idx,
                                            Some((t0, t1)),
                                            out,
                                        )
                                    {
                                        comped = true;
                                        out.audio_clips_dirty = true;
                                    }
                                }
                                if comped {
                                    out.discrete_edited = true;
                                    out.status =
                                        Some(format!("Comped Take {} into the clip", take_idx + 1));
                                }
                            } else if sub_resp.clicked() {
                                let pos = sub_resp
                                    .interact_pointer_pos()
                                    .or_else(|| ui.input(|i| i.pointer.latest_pos()));
                                if let Some(pos) = pos {
                                    let tick = pointer_tick(pos, sub_rect, px_per_tick);
                                    // Only the clip covering the clicked tick switches.
                                    for &(cid, active, tc) in &midi_takes {
                                        let covers = project.clip(track_id, cid).is_some_and(|c| {
                                            c.start_tick <= tick
                                                && tick
                                                    < c.start_tick.saturating_add(c.length_ticks)
                                        });
                                        if covers
                                            && take_idx < tc
                                            && take_idx != active
                                            && project.set_midi_clip_take(track_id, cid, take_idx)
                                        {
                                            out.sequence_dirty = true;
                                            out.discrete_edited = true;
                                            break;
                                        }
                                    }
                                    for &(cid, _active, tc) in &audio_takes {
                                        let covers =
                                            project.audio_clip(track_id, cid).is_some_and(|c| {
                                                c.start_tick <= tick && tick < c.end_tick()
                                            });
                                        if covers
                                            && take_idx < tc
                                            && linked_take(
                                                project, track_id, cid, take_idx, None, out,
                                            )
                                        {
                                            out.audio_clips_dirty = true;
                                            out.discrete_edited = true;
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        if self.show_master_automation {
            let (header_rect, _) =
                ui.allocate_exact_size(egui::vec2(canvas_width, lane_height), egui::Sense::hover());
            lanes_bottom = header_rect.bottom();
            let lp = ui.painter_at(header_rect);
            lp.rect_filled(header_rect, 0.0, theme::palette::well_raised());
            lp.text(
                header_rect.left_center() + egui::vec2(8.0, 0.0),
                egui::Align2::LEFT_CENTER,
                "MASTER BUS · fader & insert automation",
                egui::FontId::proportional(12.0),
                theme::palette::text_muted(),
            );
            let master_lanes = self.master_auto_lanes.clone();
            for param in master_lanes {
                let (sub_rect, sub_resp) = ui.allocate_exact_size(
                    egui::vec2(canvas_width, AUTO_LANE_HEIGHT),
                    egui::Sense::click_and_drag(),
                );
                lanes_bottom = sub_rect.bottom();
                self.automation_lane(
                    ui,
                    project,
                    LaneTarget::Master,
                    param,
                    sub_rect,
                    &sub_resp,
                    px_per_tick,
                    meter,
                    out,
                );
            }
        }

        self.handle_lane_drag(ui, frame, grid, tempo, audio_cache, &lane_rects);
        self.update_range_drag(ui, frame.project, &lane_rects, px_per_tick, frame.out);
        self.paint_range(ui, &lane_rects, px_per_tick);
        let project = &*frame.project;
        // Loop boundaries across all lanes: dashed amber edges only. The
        // ruler carries the filled band; a wash over the lanes tinted every
        // clip inside the loop.
        if let Some(top_y) = lanes_top {
            let loop_region = project.transport.loop_region;
            if loop_region.enabled && loop_region.is_valid() {
                let lx0 = lanes_left + (loop_region.start_tick as f32) * px_per_tick;
                let lx1 = lanes_left + (loop_region.end_tick as f32) * px_per_tick;
                let wash_rect = egui::Rect::from_min_max(
                    egui::pos2(lx0.max(lanes_left), top_y),
                    egui::pos2(lx1.min(lanes_right), lanes_bottom),
                );
                if wash_rect.is_positive() {
                    let overlay = ui.painter_at(wash_rect.expand2(egui::vec2(1.0, 0.0)));
                    for x in [lx0, lx1] {
                        paint_dashed_vline(
                            &overlay,
                            x,
                            top_y,
                            lanes_bottom,
                            theme::role::LOOP.gamma_multiply(0.7),
                        );
                    }
                }
            }
        }

        // Vertical playhead line across all track lanes.
        if let Some(top_y) = lanes_top {
            let playhead_x = lanes_left + (playhead_tick as f32) * px_per_tick;
            if playhead_x >= lanes_left && playhead_x <= lanes_right {
                let overlay = ui.painter_at(egui::Rect::from_min_max(
                    egui::pos2(lanes_left, top_y),
                    egui::pos2(lanes_right, lanes_bottom),
                ));
                overlay.line_segment(
                    [
                        egui::pos2(playhead_x, top_y),
                        egui::pos2(playhead_x, lanes_bottom),
                    ],
                    egui::Stroke::new(1.8, theme::role::PLAYHEAD_LINE),
                );
            }
        }
    }
}

/// Shades the stretches Strip Silence would remove and marks where each
/// kept part begins and ends, so the edit reads before it is applied.
fn paint_strip_preview(
    lp: &egui::Painter,
    cr: egui::Rect,
    header_h: f32,
    lane_rect: egui::Rect,
    px_per_tick: f32,
    removed: &[std::ops::Range<u64>],
) {
    // Leave the clip's name strip readable.
    let body = egui::Rect::from_x_y_ranges(cr.x_range(), (cr.top() + header_h)..=cr.bottom());
    let edge = egui::Stroke::new(1.5, theme::role::accent());
    for range in removed {
        let left = lane_rect.left() + range.start as f32 * px_per_tick;
        let right = lane_rect.left() + range.end as f32 * px_per_tick;
        let gap = egui::Rect::from_x_y_ranges(left..=right.max(left + 1.0), body.y_range())
            .intersect(body);
        if !gap.is_positive() {
            continue;
        }
        lp.rect_filled(gap, 0.0, theme::alpha(theme::palette::SHADOW, 190));
        for x in [left, right] {
            if x > cr.left() + 0.5 && x < cr.right() - 0.5 {
                lp.vline(x, body.y_range(), edge);
            }
        }
    }
}
