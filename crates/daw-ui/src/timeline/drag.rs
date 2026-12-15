use super::*;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum TimelineDrag {
    None,
    ScrubbingRuler,
    LoopEdge {
        start: bool,
    },
    /// Shift+drag on the ruler: draws a new loop from `anchor` (snapped tick).
    LoopNew {
        anchor: u64,
    },
    Moving {
        track_id: u64,
        clip: SelectedClip,
        grab_offset_ticks: i64,
    },
    Trimming {
        track_id: u64,
        clip: SelectedClip,
        start: bool,
    },
    /// Dragging a marker flag along the ruler.
    Marker {
        id: u64,
    },
    /// Dragging an audio clip's fade-in (or fade-out) handle.
    Fade {
        track_id: u64,
        clip_id: u64,
        fade_out: bool,
    },
    /// Alt+drag inside an audio clip: slip the source window without moving the clip.
    Slip {
        track_id: u64,
        clip_id: u64,
        start_x: f32,
        start_offset_secs: f64,
    },
    /// Rubber-band selection across lanes (screen-space origin/current).
    Marquee {
        origin: egui::Pos2,
        current: egui::Pos2,
    },
}

impl TimelineView {
    pub(super) fn handle_lane_drag(
        &mut self,
        ui: &egui::Ui,
        frame: &mut TimelineFrame<'_>,
        grid: Grid<'_>,
        tempo: &daw_core::TempoMap,
        audio_cache: &AudioBufferCache,
        lane_rects: &[(u64, egui::Rect, egui::Rect)],
    ) {
        let Grid {
            meter,
            px_per_tick,
            release,
            ..
        } = grid;

        let project = &mut *frame.project;
        let selected_track_id = &mut *frame.selected_track_id;
        let selected_clip = &mut *frame.selected_clip;
        let out = &mut *frame.out;
        let pointer = ui.input(|input| {
            input
                .pointer
                .interact_pos()
                .or_else(|| input.pointer.latest_pos())
        });
        let drop_lane = pointer.and_then(|pos| {
            lane_rects
                .iter()
                .find(|(track, _, visible)| {
                    visible.contains(pos)
                        && project
                            .track(*track)
                            .is_some_and(daw_core::Track::accepts_clips)
                })
                .map(|&(track, rect, _)| (track, rect, pos))
        });
        if let Some((track, rect, pos)) = drop_lane {
            let tick = meter.floor(pointer_tick(pos, rect, px_per_tick), self.snap);
            self.file_drop_target = Some((track, tick));
            if self.browser_file_dragging || ui.input(|input| !input.raw.hovered_files.is_empty()) {
                ui.painter()
                    .rect_filled(rect, 2.0, theme::role::ACCENT.gamma_multiply(0.18));
                let x = rect.left() + tick as f32 * px_per_tick;
                ui.painter().vline(
                    x,
                    rect.y_range(),
                    egui::Stroke::new(2.0, theme::role::DROP_TARGET),
                );
                ui.painter().text(
                    egui::pos2(x + 5.0, rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    format!(
                        "Drop on {} · {}",
                        project.track(track).unwrap().name,
                        meter.position(tick)
                    ),
                    egui::FontId::proportional(12.0),
                    theme::role::DROP_TARGET,
                );
            }
        } else if project.tracks.len() < MAX_TRACKS
            && let Some(pos) = pointer
            && let Some((_, last_rect, _)) = lane_rects.last()
            && pos.y > last_rect.bottom()
            && last_rect.contains(egui::pos2(pos.x, last_rect.center().y))
        {
            // Below the last lane: dropping creates a new
            // track with the imported clip.
            let tick = meter.floor(pointer_tick(pos, *last_rect, px_per_tick), self.snap);
            self.file_drop_new_track_tick = Some(tick);
            if self.browser_file_dragging || ui.input(|input| !input.raw.hovered_files.is_empty()) {
                let zone = egui::Rect::from_min_max(
                    egui::pos2(last_rect.left(), last_rect.bottom()),
                    egui::pos2(last_rect.right(), last_rect.bottom() + 28.0),
                );
                ui.painter()
                    .rect_filled(zone, 2.0, theme::role::ACCENT.gamma_multiply(0.18));
                ui.painter().text(
                    egui::pos2(zone.left() + 6.0, zone.center().y),
                    egui::Align2::LEFT_CENTER,
                    format!("Drop to create a new track · {}", meter.position(tick)),
                    egui::FontId::proportional(12.0),
                    theme::role::DROP_TARGET,
                );
            }
        }
        match self.drag {
            TimelineDrag::Moving {
                track_id,
                clip,
                grab_offset_ticks,
            } => {
                // Off the lanes (above, below, or over the headers) the
                // clip follows the nearest lane rather than cancelling.
                let move_lane = drop_lane.or_else(|| {
                    let pos = pointer?;
                    lane_rects
                        .iter()
                        .min_by(|a, b| {
                            let d =
                                |r: &egui::Rect| (pos.y.clamp(r.top(), r.bottom()) - pos.y).abs();
                            d(&a.2).total_cmp(&d(&b.2))
                        })
                        .map(|&(track, rect, _)| (track, rect, pos))
                });
                if let Some((target, rect, pos)) = move_lane
                    && let Some((old_start, length)) = clip.bounds(project, track_id)
                {
                    let relative = (pointer_tick(pos, rect, px_per_tick) as i64 - grab_offset_ticks)
                        .max(0) as u64;
                    let tick = meter.snap(relative, self.snap);
                    let mut group =
                        if self.selection.len() > 1 && self.selection.contains(&(track_id, clip)) {
                            self.selection.clone()
                        } else {
                            vec![(track_id, clip)]
                        };
                    let linked_ok = link_selection(project, &mut group);
                    if !linked_ok && release {
                        out.status = Some(LINK_WARNING.into());
                    }
                    // Track delta is in project.tracks index space
                    // (what `move_clips` expects), NOT lane-rect
                    // space: collapsed-group members have no lane,
                    // so lane indices diverge from track indices.
                    let proj_index_of = |id: u64| project.tracks.iter().position(|t| t.id == id);
                    let track_delta = proj_index_of(target).unwrap_or(0) as i64
                        - proj_index_of(track_id).unwrap_or(0) as i64;
                    let earliest =
                        clipboard::group_span(project, &group).map_or(0, |(start, _)| start);
                    let tick_delta = (tick as i64 - old_start as i64).max(-(earliest as i64));
                    // Drops must land on visible, clip-accepting tracks.
                    let linked = group.iter().any(|(t, c)| {
                        matches!(c, SelectedClip::Audio(_))
                            && project.track(*t).is_some_and(|t| t.edit_group != 0)
                    });
                    let fits = linked_ok
                        && (!linked || track_delta == 0)
                        && group.iter().all(|&(t, _)| {
                            proj_index_of(t).is_some_and(|i| {
                                let to = i as i64 + track_delta;
                                (0..project.tracks.len() as i64).contains(&to)
                                    && project.tracks[to as usize].accepts_clips()
                                    && (track_delta == 0
                                        || !self.track_hidden(project, to as usize)
                                            && lane_rects.iter().any(|(lane_track, _, _)| {
                                                *lane_track == project.tracks[to as usize].id
                                            }))
                            })
                        });
                    if fits {
                        for &(member_track, member) in &group {
                            let Some((start, len)) = member.bounds(project, member_track) else {
                                continue;
                            };
                            let Some(dest_idx) = proj_index_of(member_track)
                                .and_then(|i| usize::try_from(i as i64 + track_delta).ok())
                            else {
                                continue;
                            };
                            let dest_track_id = project.tracks[dest_idx].id;
                            let Some(lane) =
                                lane_rects.iter().position(|(t, _, _)| *t == dest_track_id)
                            else {
                                continue;
                            };
                            let at = (start as i64 + tick_delta) as u64;
                            let label = if member == clip {
                                format!(
                                    "{} · {}",
                                    project
                                        .track(lane_rects[lane].0)
                                        .map_or("", |t| t.name.as_str()),
                                    meter.position(at)
                                )
                            } else {
                                String::new()
                            };
                            paint_placement(
                                ui,
                                clip_rect(lane_rects[lane].1, at, len, px_per_tick),
                                &label,
                            );
                        }
                        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                    } else {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::NotAllowed);
                    }
                    if release && fits {
                        if group.len() == 1 {
                            if clip.move_to(project, track_id, target, tick) {
                                if self.auto_follow {
                                    project.carry_automation_on_move(
                                        track_id,
                                        target,
                                        old_start,
                                        old_start + length,
                                        tick as i64 - old_start as i64,
                                    );
                                }
                                self.selection = vec![(target, clip)];
                                *selected_track_id = Some(target);
                                *selected_clip = Some(clip);
                                mark_clip_edit(out, clip);
                            }
                        } else if (tick_delta, track_delta) != (0, 0)
                            && let Some(moved) = clipboard::move_clips(
                                project,
                                &group,
                                tick_delta,
                                track_delta,
                                self.auto_follow,
                            )
                        {
                            mark_group_edit(out, &moved);
                            if let Some(&(t, c)) = moved.iter().find(|(_, c)| *c == clip) {
                                *selected_track_id = Some(t);
                                *selected_clip = Some(c);
                            }
                            self.selection = moved;
                        }
                    }
                    let _ = length;
                } else {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::NotAllowed);
                }
            }
            TimelineDrag::Trimming {
                track_id,
                clip,
                start,
            } => {
                if let Some(pos) = pointer
                    && let Some((_, rect, _)) = lane_rects.iter().find(|(id, _, _)| *id == track_id)
                    && let Some((old_start, length)) = clip.bounds(project, track_id)
                {
                    let tick = meter.snap(pointer_tick(pos, *rect, px_per_tick), self.snap);
                    let end = old_start.saturating_add(length);
                    let min_len = self.snap.ticks(meter.at(old_start)).max(60);
                    let (next_start, next_length) = if start {
                        let next = clip
                            .trim_start_tick(
                                project,
                                track_id,
                                tick.min(end.saturating_sub(min_len.min(length))),
                            )
                            .unwrap_or(old_start);
                        (next, end.saturating_sub(next).max(1))
                    } else {
                        (old_start, tick.saturating_sub(old_start).max(min_len))
                    };
                    paint_placement(
                        ui,
                        clip_rect(*rect, next_start, next_length, px_per_tick),
                        &format_clip_length(
                            next_length,
                            meter.at(next_start).ticks_per_bar(),
                            meter.at(next_start).ticks_per_beat(),
                        ),
                    );
                    ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                    if release {
                        let changed = match clip {
                            SelectedClip::Audio(id) => linked_trim(
                                project,
                                track_id,
                                id,
                                start,
                                next_start,
                                next_length,
                                out,
                            ),
                            SelectedClip::Midi(_) if start => {
                                clip.trim_start(project, track_id, next_start)
                            }
                            SelectedClip::Midi(id) => {
                                project.resize_clip(track_id, id, next_length)
                            }
                        };
                        if changed {
                            mark_clip_edit(out, clip);
                        }
                    }
                }
            }
            TimelineDrag::Fade {
                track_id,
                clip_id,
                fade_out,
            } => {
                if let Some(pos) = pointer
                    && let Some((_, rect, _)) = lane_rects.iter().find(|(id, _, _)| *id == track_id)
                    && let Some(ac) = project.audio_clip(track_id, clip_id)
                {
                    let tick = pointer_tick(pos, *rect, px_per_tick);
                    let end = ac.start_tick.saturating_add(ac.length_ticks);
                    let begin = ac.start_tick;
                    let Some(ids) = members(project, track_id, clip_id) else {
                        out.status = Some(LINK_WARNING.into());
                        return;
                    };
                    let requested = if fade_out {
                        end.saturating_sub(tick)
                    } else {
                        tick.saturating_sub(begin)
                    };
                    let amount = ids
                        .iter()
                        .filter_map(|&(t, id)| project.audio_clip(t, id))
                        .fold(requested, |n, c| {
                            n.min(c.length_ticks.saturating_sub(if fade_out {
                                c.fade_in_ticks
                            } else {
                                c.fade_out_ticks
                            }))
                        });
                    for (t, id) in ids {
                        let c = project.audio_clip_mut(t, id).unwrap();
                        let value = if fade_out {
                            &mut c.fade_out_ticks
                        } else {
                            &mut c.fade_in_ticks
                        };
                        out.audio_clips_dirty |= *value != amount;
                        *value = amount;
                    }
                    let (from, to) = if fade_out {
                        (end.saturating_sub(amount), end)
                    } else {
                        (begin, begin.saturating_add(amount))
                    };
                    let secs = tempo.tick_to_seconds(to) - tempo.tick_to_seconds(from);
                    ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                    egui::Tooltip::always_open(
                        ui.ctx().clone(),
                        ui.layer_id(),
                        egui::Id::unique("fade_drag_tip"),
                        egui::PopupAnchor::Pointer,
                    )
                    .show(|ui| {
                        ui.label(format!(
                            "Fade {}: {}",
                            if fade_out { "out" } else { "in" },
                            theme::format_unit(secs, theme::Unit::Seconds)
                        ));
                    });
                    if release {
                        mark_clip_edit(out, SelectedClip::Audio(clip_id));
                    } else {
                        out.gesture_active = true;
                    }
                }
            }
            TimelineDrag::Slip {
                track_id,
                clip_id,
                start_x,
                start_offset_secs,
            } => {
                let source_path = project
                    .audio_clip(track_id, clip_id)
                    .map(|ac| (ac.file_path.clone(), ac.start_tick));
                if let Some(pos) = pointer
                    && let Some((path, clip_start)) = source_path
                    && let Some(buf) = audio_cache.get_cached(std::path::Path::new(&path))
                {
                    let full_secs = buf.duration_secs();
                    if let Some(ac) = project.audio_clip_mut(track_id, clip_id) {
                        let window_secs = ac.source_duration_secs(tempo);
                        let max_offset = (full_secs - window_secs).max(0.0);
                        let dtick = ((pos.x - start_x) / px_per_tick.max(1e-4)).round() as i64;
                        let delta_secs = tempo
                            .tick_to_seconds(clip_start.saturating_add_signed(dtick))
                            - tempo.tick_to_seconds(clip_start);
                        let new_offset = (start_offset_secs - delta_secs).clamp(0.0, max_offset);
                        if (ac.offset_secs - new_offset).abs() > f64::EPSILON {
                            ac.offset_secs = new_offset;
                            ac.warp_markers = daw_core::shifted_warp_markers(
                                &self.slip_start_warp_markers,
                                new_offset - start_offset_secs,
                            );
                            out.audio_clips_dirty = true;
                        }
                        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                        if release {
                            mark_clip_edit(out, SelectedClip::Audio(clip_id));
                        } else {
                            out.gesture_active = true;
                        }
                    }
                }
            }
            TimelineDrag::Marquee { origin, current } => {
                let current = pointer.unwrap_or(current);
                let band = egui::Rect::from_two_pos(origin, current);
                let mut selection = self.marquee_base.clone();
                for &(lane_track, rect, _) in lane_rects {
                    let Some(track) = project.track(lane_track) else {
                        continue;
                    };
                    for clip in &track.clips {
                        let entry = (lane_track, SelectedClip::Midi(clip.id));
                        if !selection.contains(&entry)
                            && clip_rect(rect, clip.start_tick, clip.length_ticks, px_per_tick)
                                .intersects(band)
                        {
                            selection.push(entry);
                        }
                    }
                    for clip in &track.audio_clips {
                        let entry = (lane_track, SelectedClip::Audio(clip.id));
                        if !selection.contains(&entry)
                            && clip_rect(rect, clip.start_tick, clip.length_ticks, px_per_tick)
                                .intersects(band)
                        {
                            selection.push(entry);
                        }
                    }
                }
                if let Some(&(track, clip)) = selection.last() {
                    *selected_track_id = Some(track);
                    *selected_clip = Some(clip);
                }
                self.selection = selection;
                ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
                // Overlay the band, clipped to the lanes area.
                if let (Some(first), Some(last)) = (lane_rects.first(), lane_rects.last()) {
                    let lanes_area = egui::Rect::from_min_max(
                        egui::pos2(first.1.left(), first.1.top()),
                        egui::pos2(last.1.right(), last.1.bottom()),
                    );
                    let shown = band.intersect(lanes_area);
                    if shown.is_positive() {
                        let painter = ui.painter_at(shown);
                        painter.rect_filled(
                            shown,
                            1.0,
                            egui::Color32::from_rgba_unmultiplied(122, 224, 255, 28),
                        );
                        painter.rect_stroke(
                            shown,
                            1.0,
                            egui::Stroke::new(1.0, egui::Color32::from_rgb(122, 224, 255)),
                            egui::StrokeKind::Inside,
                        );
                    }
                }
            }
            _ => {}
        }
    }
}
