use super::*;

fn drum_diamond(rect: egui::Rect, row_height: f32) -> Vec<egui::Pos2> {
    let center = rect.left_center();
    let half_w = 7.;
    let half_h = (row_height * 0.38).max(2.5);
    vec![
        egui::pos2(center.x, center.y - half_h),
        egui::pos2(center.x + half_w, center.y),
        egui::pos2(center.x, center.y + half_h),
        egui::pos2(center.x - half_w, center.y),
    ]
}

/// How far a drum hit centred on the grid's left edge reaches into the gutter.
pub(super) const EDGE_HIT_REACH: f32 = 9.0;

/// A hit starting on (or just right of) the visible left edge, which the grid
/// would cut in half.
fn on_left_edge(rect: egui::Rect, vis: egui::Rect) -> bool {
    (vis.left() - 0.5..vis.left() + EDGE_HIT_REACH).contains(&rect.left())
}

impl PianoRollView {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn paint_grid(
        &mut self,
        ui: &egui::Ui,
        project: &Project,
        track_id: u64,
        clip_id: u64,
        grid_rect: egui::Rect,
        px_per_tick: f32,
        clip_start_tick: u64,
        clip_length_ticks: u64,
        display_ticks: u64,
        playhead_tick: u64,
        meter: &daw_core::SignatureMap,
    ) -> bool {
        let vis = ui.clip_rect().intersect(grid_rect);
        self.edge_hits.clear();
        if !vis.is_positive() {
            return false;
        }

        let mut note_has_focus = false;
        let painter = ui.painter_at(grid_rect);
        // Looped clips: only the first cycle is editable/sounding; the
        // repeats past it are shaded below and notes there are tinted
        // out-of-bounds.
        let (editable_ticks, loop_cycle) =
            project
                .clip(track_id, clip_id)
                .map_or((clip_length_ticks, None), |c| {
                    let editable = editable_clip_ticks(c);
                    (editable, c.looped.then_some(editable))
                });

        // Viewport-culled visible rows (piano / folded / drum kit).
        let row_count = self.visible_pitches.len();
        let vis_first_row = y_to_row(grid_rect.top(), vis.top(), self.row_height, row_count);
        let vis_last_row = y_to_row(
            grid_rect.top(),
            (vis.bottom() - 0.5).max(vis.top()),
            self.row_height,
            row_count,
        );
        for row in vis_first_row..=vis_last_row {
            let Some(&pitch) = self.visible_pitches.get(row) else {
                break;
            };
            let y0 = grid_rect.top() + row as f32 * self.row_height;
            let row_rect = egui::Rect::from_min_max(
                egui::pos2(vis.left(), y0),
                egui::pos2(vis.right(), y0 + self.row_height),
            );
            let is_black = matches!(pitch % 12, 1 | 3 | 6 | 8 | 10);
            let row_color = match self
                .scale
                .map(|(root, kind)| scale_degree(pitch, root, kind))
            {
                Some(Some(true)) => theme::grid::row_root(),
                Some(Some(false)) => theme::grid::row_in_scale(),
                Some(None) => theme::grid::row_off_scale(),
                None if is_black => theme::grid::row_black(),
                None if pitch % 12 == 0 => theme::grid::row_c(),
                None => theme::grid::row(),
            };
            painter.rect_filled(row_rect, 0.0, row_color);
            painter.line_segment(
                [
                    egui::pos2(row_rect.left(), row_rect.bottom()),
                    egui::pos2(row_rect.right(), row_rect.bottom()),
                ],
                egui::Stroke::new(
                    0.5,
                    if pitch % 12 == 0 {
                        theme::grid::major_line()
                    } else {
                        theme::grid::minor_line()
                    },
                ),
            );
        }

        // Viewport-culled vertical grid lines (bar, beat, snap subdivision).
        let division = if self.snap == GridDivision::Off {
            GridDivision::Beat
        } else {
            self.snap
        };
        let first =
            clip_start_tick.saturating_add(x_to_tick(grid_rect.left(), vis.left(), px_per_tick));
        let last = clip_start_tick.saturating_add(
            x_to_tick(grid_rect.left(), vis.right(), px_per_tick).min(display_ticks),
        );
        let mut tick = meter.floor(first, GridDivision::Bar);
        // Fit can put thousands of beats in a single pixel. Thin the painted
        // grid without changing the snap division used for editing.
        let min_bar_spacing = (8. / px_per_tick).ceil() as u64;
        while tick <= last {
            let x =
                grid_rect.left() + (tick as i128 - clip_start_tick as i128) as f32 * px_per_tick;
            let bar_idx = meter.bar_index(tick);
            let is_bar = meter.bar_tick(bar_idx) == tick;
            let sig = meter.at(tick);
            let dense = GridDivision::Bar.ticks(sig) < min_bar_spacing;
            if is_bar && !dense {
                let x1 = x + meter.bar_tick(bar_idx + 1).saturating_sub(tick) as f32 * px_per_tick;
                painter.rect_filled(
                    egui::Rect::from_min_max(
                        egui::pos2(x, vis.top()),
                        egui::pos2(x1.min(vis.right()), vis.bottom()),
                    ),
                    0.0,
                    if bar_idx.is_multiple_of(2) {
                        theme::palette::canvas().gamma_multiply(0.45)
                    } else {
                        theme::palette::canvas_alt().gamma_multiply(0.45)
                    },
                );
            }
            let (width, color) = if is_bar {
                (1.0, theme::grid::bar_line())
            } else if meter.position(tick).tick == 0 {
                (1.0, theme::grid::beat_line())
            } else {
                (0.7, theme::grid::sub_line())
            };
            painter.line_segment(
                [egui::pos2(x, vis.top()), egui::pos2(x, vis.bottom())],
                egui::Stroke::new(width, color),
            );
            let next = if dense {
                meter.next(tick.saturating_add(min_bar_spacing - 1), GridDivision::Bar)
            } else if sig.ticks_per_beat() as f32 * px_per_tick < 2. {
                meter.next(tick, GridDivision::Bar)
            } else if division.ticks(sig) as f32 * px_per_tick < 2. {
                meter.next(tick, GridDivision::Beat)
            } else {
                meter
                    .next(tick, division)
                    .min(meter.next(tick, GridDivision::Beat))
            };
            if next <= tick {
                break;
            }
            tick = next;
        }

        // Shade out-of-bounds area past `clip_length_ticks`.
        let clip_end_x = grid_rect.left() + (clip_length_ticks as f32) * px_per_tick;
        if clip_end_x < vis.right() {
            let oob_rect = egui::Rect::from_min_max(
                egui::pos2(clip_end_x.max(vis.left()), vis.top()),
                vis.max,
            );
            if oob_rect.is_positive() {
                painter.rect_filled(oob_rect, 0.0, theme::alpha(theme::palette::SCRIM, 130));
            }
            if clip_end_x >= vis.left() {
                painter.line_segment(
                    [
                        egui::pos2(clip_end_x, vis.top()),
                        egui::pos2(clip_end_x, vis.bottom()),
                    ],
                    egui::Stroke::new(1.5, theme::grid::CLIP_END),
                );
            }
        }

        // Shade the looped-repeat zone (first cycle .. clip end): those
        // ticks are playback copies of the editable cycle, so authoring
        // there would create notes that never sound.
        if let Some(cycle) = loop_cycle
            && cycle < clip_length_ticks
        {
            let cycle_x = grid_rect.left() + (cycle as f32) * px_per_tick;
            let repeat_rect = egui::Rect::from_min_max(
                egui::pos2(cycle_x.max(vis.left()), vis.top()),
                egui::pos2(clip_end_x.min(vis.right()), vis.bottom()),
            );
            if repeat_rect.is_positive() {
                painter.rect_filled(repeat_rect, 0.0, theme::alpha(theme::grid::CLIP_END, 36));
                let mut boundary = cycle;
                while boundary < clip_length_ticks {
                    let x = grid_rect.left() + boundary as f32 * px_per_tick;
                    if x >= vis.left() && x <= vis.right() {
                        painter.line_segment(
                            [egui::pos2(x, vis.top()), egui::pos2(x, vis.bottom())],
                            egui::Stroke::new(1.0, theme::alpha(theme::grid::CLIP_END, 120)),
                        );
                    }
                    boundary = boundary.saturating_add(cycle);
                }
            }
        }

        if self.show_ghosts {
            paint_ghost_notes(
                &painter,
                project,
                (track_id, clip_id),
                grid_rect,
                vis,
                px_per_tick,
                self.row_height,
                &self.visible_pitches,
                clip_start_tick,
                display_ticks,
            );
        }

        // Paint visible MIDI notes, tinted with the track's color.
        let note_accent = project
            .track(track_id)
            .map_or(theme::role::accent_hover(), crate::track_accent_color);
        if let Some(clip) = project.clip(track_id, clip_id) {
            // Pitch-bend ribbon source points (Feature 2), sorted once.
            let mut bend_points: Vec<&daw_core::MidiControlPoint> = clip
                .control_events
                .iter()
                .filter(|e| e.kind == MidiControlKind::PitchBend)
                .collect();
            bend_points.sort_by_key(|e| e.tick);
            let has_bend = bend_points.iter().any(|e| e.value.abs() > 120);
            for note in &clip.notes {
                let Some(row) = self.row_of_pitch(note.pitch) else {
                    continue;
                };
                if row < vis_first_row || row > vis_last_row {
                    continue;
                }
                let nr = note_rect(
                    note,
                    grid_rect,
                    px_per_tick,
                    self.row_height,
                    &self.visible_pitches,
                );
                if nr.right() < vis.left() || nr.left() > vis.right() {
                    continue;
                }
                let id = ui.scope_id().with(("piano_note", note.id));
                let note_response = ui.interact(
                    nr.intersect(vis),
                    id,
                    egui::Sense::focusable_noninteractive(),
                );
                note_has_focus |= note_response.has_focus();
                if note_response.gained_focus()
                    || ui.input(|input| {
                        input.has_accesskit_action_request(id, egui::accesskit::Action::Click)
                    })
                {
                    note_has_focus = true;
                    if !self.selected_notes.contains(&note.id) {
                        self.selected_notes.clear();
                        self.selected_notes.push(note.id);
                    }
                    self.show_note_editor = true;
                }
                let selected = self.selected_notes.contains(&note.id);
                note_response.widget_info(|| {
                    egui::WidgetInfo::selected(
                        egui::Role::Button,
                        true,
                        selected,
                        format!(
                            "{} at tick {}, length {}, velocity {}",
                            pitch_name(note.pitch),
                            note.start_tick,
                            note.duration_ticks,
                            note.velocity
                        ),
                    )
                });
                ui.ctx().accesskit_node_builder(id, |node| {
                    node.add_action(egui::accesskit::Action::Click)
                });
                let out_of_bounds = note.start_tick >= editable_ticks;

                let vel_t = (f32::from(note.velocity) / 127.0).clamp(0.15, 1.0);
                let fill = if out_of_bounds {
                    theme::palette::disabled()
                } else if selected {
                    note_accent.lerp_to_gamma(theme::palette::HIGHLIGHT, 0.55)
                } else {
                    theme::mix(note_accent.gamma_multiply(0.55), note_accent, vel_t)
                };

                if self.pitch_view_mode == PitchViewMode::DrumKit {
                    // Drum hits are diamonds centered on the start tick,
                    // colored by velocity; the bar rect above still hit-tests.
                    let hit = egui::Shape::convex_polygon(
                        drum_diamond(nr, self.row_height),
                        fill,
                        egui::Stroke::new(
                            if selected { 1.5 } else { 1.0 },
                            if selected {
                                theme::palette::HIGHLIGHT
                            } else {
                                theme::grid::NOTE_EDGE
                            },
                        ),
                    );
                    if on_left_edge(nr, vis) {
                        self.edge_hits.push(hit.clone());
                    }
                    painter.add(hit);
                    if selected {
                        let grip_x = nr.right() - 3.0;
                        painter.line_segment(
                            [
                                egui::pos2(grip_x, nr.top() + 3.0),
                                egui::pos2(grip_x, nr.bottom() - 3.0),
                            ],
                            egui::Stroke::new(1.0, theme::grid::NOTE_EDGE),
                        );
                    }
                    continue;
                }

                if nr.height() < 5.0 {
                    painter.rect_filled(nr, 0.0, fill);
                    continue;
                }
                painter.rect_filled(nr, 2.5, fill);
                if nr.width() > 8. && nr.height() >= 8. {
                    // A legible onset, even between adjacent notes of the same pitch.
                    painter.vline(
                        nr.left() + 1.5,
                        nr.top() + 1.5..=nr.bottom() - 1.5,
                        egui::Stroke::new(2., theme::mix(fill, theme::palette::HIGHLIGHT, 0.65)),
                    );
                }
                painter.rect_stroke(
                    nr,
                    2.5,
                    egui::Stroke::new(
                        if selected { 1.5 } else { 1.0 },
                        if selected {
                            theme::palette::HIGHLIGHT
                        } else {
                            theme::grid::NOTE_EDGE
                        },
                    ),
                    egui::StrokeKind::Inside,
                );
                if nr.height() >= 13.0 && nr.width() >= 26.0 {
                    painter
                        .with_clip_rect(nr.shrink2(egui::vec2(3.0, 0.0)).intersect(vis))
                        .text(
                            egui::pos2(nr.left() + 3.0, nr.center().y),
                            egui::Align2::LEFT_CENTER,
                            pitch_name_for_scale(note.pitch, self.scale),
                            theme::typography::micro(),
                            theme::text_on(fill),
                        );
                }
                // Pitch-bend ribbon curving across the note when the clip
                // carries bends beyond a deadband (Feature 2).
                if has_bend {
                    let end_tick = note.start_tick + note.duration_ticks;
                    let bend_at = |tick: u64| {
                        bend_points
                            .iter()
                            .rev()
                            .find(|e| e.tick <= tick)
                            .map_or(0, |e| e.value)
                    };
                    let mut samples: Vec<(u64, i16)> =
                        vec![(note.start_tick, bend_at(note.start_tick))];
                    for e in &bend_points {
                        if e.tick > note.start_tick && e.tick < end_tick {
                            samples.push((e.tick, e.value));
                        }
                    }
                    samples.push((end_tick, bend_at(end_tick)));
                    if samples.iter().any(|&(_, b)| b.abs() > 120) {
                        let pts: Vec<egui::Pos2> = samples
                            .iter()
                            .map(|&(tick, bend)| {
                                let x = (nr.left()
                                    + ((tick - note.start_tick) as f32) * px_per_tick)
                                    .clamp(nr.left(), nr.right());
                                let y = (nr.center().y
                                    - (f32::from(bend) / 8192.0) * 2.0 * self.row_height)
                                    .clamp(nr.top() + 1.0, nr.bottom() - 1.0);
                                egui::pos2(x, y)
                            })
                            .collect();
                        painter.add(egui::Shape::line(
                            pts.clone(),
                            egui::Stroke::new(3.5, role::PLAYHEAD.gamma_multiply(0.35)),
                        ));
                        painter.add(egui::Shape::line(
                            pts,
                            egui::Stroke::new(1.5, role::PLAYHEAD),
                        ));
                    }
                }
                if selected {
                    let grip_x = nr.right() - 3.0;
                    painter.line_segment(
                        [
                            egui::pos2(grip_x, nr.top() + 3.0),
                            egui::pos2(grip_x, nr.bottom() - 3.0),
                        ],
                        egui::Stroke::new(1.0, theme::grid::NOTE_EDGE),
                    );
                }
            }
        }

        if self.review.clip == Some((track_id, clip_id)) {
            #[derive(Clone, Copy)]
            enum Mark {
                Removed,
                Changed,
                Proposed,
            }
            for (notes, color, mark) in [
                (&self.review.removed, role::DANGER, Mark::Removed),
                (&self.review.changed, role::SOLO, Mark::Changed),
                (&self.review.proposed, role::ONLINE, Mark::Proposed),
            ] {
                for note in notes {
                    if self.row_of_pitch(note.pitch).is_none() {
                        continue;
                    }
                    let rect = note_rect(
                        note,
                        grid_rect,
                        px_per_tick,
                        self.row_height,
                        &self.visible_pitches,
                    );
                    if !vis.intersects(rect) {
                        continue;
                    }
                    let drum = self.pitch_view_mode == PitchViewMode::DrumKit;
                    let ghost = matches!(mark, Mark::Proposed);
                    if drum {
                        let hit = egui::Shape::convex_polygon(
                            drum_diamond(rect, self.row_height),
                            theme::alpha(color, if ghost { 130 } else { 40 }),
                            egui::Stroke::new(2., color),
                        );
                        if on_left_edge(rect, vis) {
                            self.edge_hits.push(hit.clone());
                        }
                        painter.add(hit);
                    } else {
                        if ghost {
                            painter.rect_filled(rect, 2., theme::alpha(color, 75));
                        }
                        painter.rect_stroke(rect, 2., (2., color), egui::StrokeKind::Inside);
                    }
                    // Shape cues survive monochrome displays and small drum diamonds.
                    match mark {
                        Mark::Removed => {
                            let center = if drum {
                                rect.left_center()
                            } else {
                                rect.center()
                            };
                            let cross = egui::Rect::from_center_size(center, egui::Vec2::splat(9.));
                            painter
                                .line_segment([cross.min, cross.max], (2., theme::palette::text()));
                            painter.line_segment(
                                [cross.left_bottom(), cross.right_top()],
                                (2., theme::palette::text()),
                            );
                        }
                        Mark::Changed if drum => {
                            let mut outline = drum_diamond(rect, self.row_height);
                            for p in &mut outline {
                                *p = rect.left_center() + (*p - rect.left_center()) * 0.5;
                            }
                            painter.add(egui::Shape::closed_line(
                                outline,
                                (1., theme::palette::text()),
                            ));
                        }
                        Mark::Changed => {
                            painter.rect_stroke(
                                rect.expand(1.),
                                2.,
                                (1., theme::palette::text()),
                                egui::StrokeKind::Outside,
                            );
                        }
                        Mark::Proposed => {}
                    }
                }
            }
        }

        if let PianoDrag::Marquee {
            origin, current, ..
        } = &self.drag
        {
            let band = egui::Rect::from_two_pos(grid_rect.min + *origin, grid_rect.min + *current);
            painter.rect_filled(band, 1.0, theme::alpha(theme::grid::MARQUEE, 28));
            painter.rect_stroke(
                band,
                1.0,
                egui::Stroke::new(1.0, theme::grid::MARQUEE),
                egui::StrokeKind::Inside,
            );
        }

        // Live playhead needle when inside clip range.
        let clip_end_abs = clip_start_tick.saturating_add(clip_length_ticks);
        if playhead_tick >= clip_start_tick && playhead_tick <= clip_end_abs {
            let local_tick = playhead_tick - clip_start_tick;
            let px = grid_rect.left() + (local_tick as f32) * px_per_tick;
            if px >= vis.left() && px <= vis.right() {
                painter.line_segment(
                    [egui::pos2(px, vis.top()), egui::pos2(px, vis.bottom())],
                    egui::Stroke::new(1.8, theme::role::PLAYHEAD_LINE),
                );
            }
        }
        note_has_focus
    }
}

/// Seconds the pointer must rest on a note before its name and velocity appear.
pub(super) const NOTE_TIP_DELAY: f32 = 0.35;

/// Draws notes of every other clip that overlaps the open clip's visible span as faint
/// outlines in their track colors.
#[allow(clippy::too_many_arguments)]
fn paint_ghost_notes(
    painter: &egui::Painter,
    project: &Project,
    (track_id, clip_id): (u64, u64),
    grid_rect: egui::Rect,
    vis: egui::Rect,
    px_per_tick: f32,
    row_height: f32,
    visible: &[u8],
    clip_start_tick: u64,
    display_ticks: u64,
) {
    let window_end = clip_start_tick.saturating_add(display_ticks);
    let x_at = |tick: u64| grid_rect.left() + (tick as f32 - clip_start_tick as f32) * px_per_tick;
    for track in &project.tracks {
        if track.is_frozen() {
            continue;
        }
        let color = crate::track_accent_color(track);
        for clip in &track.clips {
            if clip.muted {
                continue;
            }
            let clip_end = clip.start_tick.saturating_add(clip.length_ticks);
            if (track.id == track_id && clip.id == clip_id)
                || clip_end <= clip_start_tick
                || clip.start_tick >= window_end
            {
                continue;
            }
            for (note, occ_start, occ_end) in clip.effective_note_occurrences() {
                let start = clip.start_tick.saturating_add(occ_start);
                let end = clip.start_tick.saturating_add(occ_end).min(clip_end);
                if end <= clip_start_tick || start >= window_end {
                    continue;
                }
                let Some(row) = visible.iter().position(|&p| p == note.pitch) else {
                    continue;
                };
                let y0 = grid_rect.top() + row as f32 * row_height;
                let rect = egui::Rect::from_min_max(
                    egui::pos2(x_at(start).max(grid_rect.left()), y0 + 1.0),
                    egui::pos2(
                        x_at(end).max(x_at(start) + 4.0),
                        y0 + (row_height - 1.0).max(row_height * 0.8),
                    ),
                );
                if !rect.intersects(vis) {
                    continue;
                }
                painter.rect_filled(rect, 2.0, color.gamma_multiply(0.14));
                painter.rect_stroke(
                    rect,
                    2.0,
                    egui::Stroke::new(1.0, color.gamma_multiply(0.6)),
                    egui::StrokeKind::Inside,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn paint_piano_ruler(
    ui: &egui::Ui,
    ruler: egui::Rect,
    viewport: egui::Rect,
    scroll_x: f32,
    px_per_tick: f32,
    meter: &daw_core::SignatureMap,
    clip_start_tick: u64,
    // Loop range in clip-local ticks (may start before the clip).
    loop_band: Option<(f32, f32)>,
) {
    if !viewport.is_positive() {
        return;
    }
    let ruler = egui::Rect::from_min_max(
        egui::pos2(viewport.left(), ruler.top()),
        egui::pos2(viewport.right(), ruler.bottom()),
    );
    let painter = ui.painter_at(ruler);
    painter.rect_filled(ruler, 3.0, theme::grid::ruler());
    if let Some((start, end)) = loop_band {
        let x0 = ruler.left() + start * px_per_tick - scroll_x;
        let x1 = ruler.left() + end * px_per_tick - scroll_x;
        // Same thin band as the arrangement ruler (see `theme::LOOP_BAND_H`).
        painter.rect_filled(
            egui::Rect::from_x_y_ranges(x0..=x1, ruler.top()..=ruler.top() + theme::LOOP_BAND_H),
            0.0,
            theme::role::LOOP.gamma_multiply(0.85),
        );
        for x in [x0, x1] {
            painter.vline(
                x,
                ruler.top()..=ruler.top() + theme::LOOP_BRACKET_H,
                egui::Stroke::new(2.0, theme::role::LOOP),
            );
        }
    }
    let left_tick = (scroll_x / px_per_tick) as u64;
    let right_tick = ((scroll_x + ruler.width()) / px_per_tick).ceil() as u64;
    let label_ticks = (36. / px_per_tick).ceil() as u64;
    let mut bar = meter.bar_index(clip_start_tick.saturating_add(left_tick));
    let last = meter.bar_index(clip_start_tick.saturating_add(right_tick));
    while bar <= last {
        let tick = meter.bar_tick(bar);
        let x =
            ruler.left() + (tick as i128 - clip_start_tick as i128) as f32 * px_per_tick - scroll_x;
        painter.text(
            egui::pos2(x + 4.0, ruler.center().y),
            egui::Align2::LEFT_CENTER,
            (bar + 1).to_string(),
            egui::FontId::monospace(12.0),
            theme::grid::ruler_text(),
        );
        painter.vline(
            x,
            ruler.y_range(),
            egui::Stroke::new(1.0, theme::grid::ruler_bar()),
        );
        // Jump directly to the first bar with room for another label.
        bar = meter.bar_index(tick.saturating_add(label_ticks - 1)) + 1;
    }
}
