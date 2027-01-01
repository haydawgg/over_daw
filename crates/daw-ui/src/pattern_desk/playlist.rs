use super::*;
use gesture::{Stroke, Tool};

#[derive(Copy, Clone)]
pub(super) struct Block<'a> {
    pub(super) sel: SelectedClip,
    name: &'a str,
    pub(super) start: u64,
    pub(super) end: u64,
}

pub(super) fn blocks(track: &Track) -> impl Iterator<Item = Block<'_>> {
    track
        .clips
        .iter()
        .map(|c| Block {
            sel: SelectedClip::Midi(c.id),
            name: &c.name,
            start: c.start_tick,
            end: c.start_tick.saturating_add(c.length_ticks),
        })
        .chain(track.audio_clips.iter().map(|c| Block {
            sel: SelectedClip::Audio(c.id),
            name: &c.name,
            start: c.start_tick,
            end: c.start_tick.saturating_add(c.length_ticks),
        }))
}
impl DawApp {
    pub(super) fn desk_playlist(&mut self, ui: &mut Ui, time: f64) {
        let meter = self.project.signature_map();
        let dest = self.desk.target_bar.unwrap_or_else(|| self.desk_next_bar());
        let mut cells_on_screen = Vec::new();
        let mut stroke = None;
        let mut select = None;
        let mut set_dest = None;
        let mut place = false;
        let mut link = None;
        let mut vary = None;
        let mut notice = None;
        region().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                heading(ui, "Playlist");
                self.pattern_actions(ui, time);
                ui.separator();
                if theme::segmented_with_tips(
                    ui,
                    "desk_tool",
                    &mut self.desk.tool,
                    &[
                        (Tool::Select, "Select"),
                        (Tool::Paint, "Paint"),
                        (Tool::Erase, "Erase"),
                    ],
                    &[
                        "Click to select or drag a pattern to copy it",
                        "Drag across free bars to repeat the selected phrase",
                        "Remove whole MIDI clips touching these bars. Undo restores the stroke",
                    ],
                    theme::Size::Medium,
                ) {
                    self.desk.gesture = None;
                }
            });
            let columns = if ui.available_width() < 380. {
                2
            } else if ui.available_width() < 690. {
                4
            } else {
                8
            };
            let first = self.desk.first_bar;
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(first > 0, theme::Button::icon(theme::Icon::ChevronLeft).tooltip("Earlier bars"))
                    .clicked()
                {
                    self.desk.first_bar = first.saturating_sub(columns);
                }
                caption(
                    ui,
                    format!("BARS {:02} — {:02}", first + 1, first + columns),
                );
                if ui.add(theme::Button::icon(theme::Icon::ChevronRight).tooltip("Later bars")).clicked() {
                    self.desk.first_bar =
                        first.saturating_add(columns).min(u64::from(u32::MAX) - 16);
                }
                if ui
                    .add(crate::theme::Button::new("To Source").small())
                    .clicked()
                {
                    self.desk.first_bar = self
                        .selected_track_id
                        .zip(self.selected_clip)
                        .and_then(|(t, c)| c.bounds(&self.project, t))
                        .map_or(0, |(t, _)| meter.bar_index(t) / columns * columns);
                }
                if ui
                    .add(crate::theme::Button::new("To Target").small())
                    .clicked()
                {
                    self.desk.first_bar = dest / columns * columns;
                }
            });
            let ticks: Vec<_> = (first..=first + columns)
                .map(|bar| meter.bar_tick(bar))
                .collect();
            let width = ui.available_width() - 12.;
            let label_w = (width * 0.2).clamp(62., 128.);
            let gap = 3.;
            let cell_w = ((width - label_w - gap * (columns + 2) as f32) / columns as f32).max(18.);
            ui.spacing_mut().item_spacing = egui::vec2(gap, 4.);
            ui.horizontal(|ui| {
                ui.add_sized(
                    [label_w, 17.],
                    egui::Label::new(RichText::new("CHANNEL").size(12.0).color(soft())).truncate(),
                );
                for bar in first..first + columns {
                    if ui
                        .add_sized([cell_w, 22.], {
                            let region = self.project.transport.loop_region;
                            let looping = region.enabled
                                && meter.bar_tick(bar) < region.end_tick
                                && meter.bar_tick(bar + 1) > region.start_tick;
                            let header =
                                egui::Button::new(format!("{:02}", bar + 1)).selected(bar == dest);
                            if looping {
                                header.stroke(egui::Stroke::new(1.5, BRASS))
                            } else {
                                header
                            }
                        })
                        .on_hover_text(format!("Choose bar {} for placement", bar + 1))
                        .clicked()
                    {
                        set_dest = Some(bar);
                    }
                }
            });
            let selected_row = self.selected_track_id;
            egui::ScrollArea::vertical()
                .id_salt("desk_song_rows")
                .max_height((ui.available_height() * 0.65).clamp(75., 370.))
                .auto_shrink([false, true])
                .show_rows(ui, 27., self.project.tracks.len(), |ui, range| {
                    for i in range {
                        let t = &self.project.tracks[i];
                        // Bin just the visible bars and rows. Existing clip lengths, offsets and the song's
                        // actual time signatures define occupancy, not an invented fixed pattern grid.
                        let mut cells = [None::<Block>; 8];
                        let mut counts = [0u32; 8];
                        for b in blocks(t)
                            .filter(|b| b.start < ticks[columns as usize] && b.end > ticks[0])
                        {
                            for (col, pair) in ticks.windows(2).enumerate() {
                                if b.start < pair[1] && b.end > pair[0] {
                                    if cells[col].is_none() || self.selected_clip == Some(b.sel) {
                                        cells[col] = Some(b);
                                    }
                                    counts[col] += 1;
                                }
                            }
                        }
                        ui.push_id(("song_row", t.id), |ui| {
                            ui.horizontal(|ui| {
                                if ui
                                    .add_sized(
                                        [label_w, 25.],
                                        egui::Button::new(&t.name)
                                            .truncate()
                                            .selected(selected_row == Some(t.id)),
                                    )
                                    .on_hover_text(&t.name)
                                    .clicked()
                                {
                                    select = Some((t.id, None));
                                }
                                for col in 0..columns as usize {
                                    let bar = first + col as u64;
                                    let active_target = bar == dest && selected_row == Some(t.id);
                                    let b = cells[col];
                                    let label = b.map_or_else(
                                        || {
                                            if active_target {
                                                "Target".into()
                                            } else {
                                                "·".into()
                                            }
                                        },
                                        |c| {
                                            if counts[col] > 1 {
                                                format!("{} +{}", c.name, counts[col] - 1)
                                            } else if c.start < ticks[col] {
                                                "—".to_owned()
                                            } else {
                                                c.name.to_owned()
                                            }
                                        },
                                    );
                                    let selected = b.is_some_and(|b| {
                                        self.selected_clip == Some(b.sel)
                                            && selected_row == Some(t.id)
                                    });
                                    let color = if selected {
                                        mint()
                                    } else if b.is_some() {
                                        track_accent_color(t)
                                    } else if active_target {
                                        BRASS
                                    } else {
                                        slate()
                                    };
                                    let txt = if b.is_some() || active_target {
                                        ink()
                                    } else {
                                        soft()
                                    };
                                    let hint = if let Some(c) = b {
                                        format!("Select {} · {} · bar {}", c.name, t.name, bar + 1)
                                    } else if selected_row == Some(t.id) {
                                        format!("Set target to bar {} · {}", bar + 1, t.name)
                                    } else {
                                        format!("Pick a source on {} before placing here.", t.name)
                                    };
                                    let response = ui
                                        .add_sized(
                                            [cell_w, 25.],
                                            egui::Button::new(
                                                RichText::new(label).size(12.0).color(txt),
                                            )
                                            .sense(egui::Sense::click_and_drag())
                                            .fill(color)
                                            .truncate()
                                            .corner_radius(crate::theme::radius::XS),
                                        )
                                        .on_hover_text(&hint);
                                    response.widget_info(|| {
                                        egui::WidgetInfo::labeled(egui::Role::Button, true, &hint)
                                    });
                                    if let Some(Block {
                                        sel: clip @ SelectedClip::Midi(_),
                                        ..
                                    }) = b
                                    {
                                        response.context_menu(|ui| {
                                            if ui
                                                .add_enabled(
                                                    t.accepts_clips()
                                                        && self.desk_edit_lock().is_none(),
                                                    CommandId::MakeVariation.button(ui.ctx()),
                                                )
                                                .clicked()
                                            {
                                                vary = Some((t.id, clip));
                                                ui.close();
                                            }
                                        });
                                    }
                                    cells_on_screen.push(gesture::Cell {
                                        row: t.id,
                                        bar,
                                        rect: response.rect.intersect(ui.clip_rect()),
                                    });
                                    let primary = egui::PointerButton::Primary;
                                    let stamp = response.clicked_by(primary)
                                        && self.desk.tool != Tool::Select;
                                    if response.drag_started_by(primary) || stamp {
                                        stroke = match self.desk.tool {
                                            Tool::Select => b.map(|clip| Stroke::Copy((t.id, clip.sel))),
                                            Tool::Paint => match self.desk_source() {
                                                Ok(source) if source.0 == t.id => {
                                                    Some(Stroke::Paint(source, bar))
                                                }
                                                _ => {
                                                    notice = Some("Select a source on this channel first.".into());
                                                    None
                                                }
                                            },
                                            Tool::Erase => Some(Stroke::Erase(t.id, bar)),
                                        };
                                    } else if response.clicked() {
                                        if let Some(c) = b {
                                            select = Some((t.id, Some(c.sel)));
                                        } else if selected_row == Some(t.id) {
                                            set_dest = Some(bar);
                                        } else {
                                            notice = Some(hint);
                                        }
                                    }
                                }
                            })
                        });
                    }
                });
            if let Some(stroke) = stroke {
                self.begin_stroke(stroke);
            }
            self.draw_stroke(ui, &cells_on_screen, time);
            ui.add_space(7.);
            ui.separator();
            caption(ui, "04  /  PLACE A PHRASE");
            let name = self
                .selected_track_id
                .and_then(|tid| {
                    if let Some(SelectedClip::Midi(id)) = self.selected_clip {
                        self.project.clip(tid, id)
                    } else {
                        None
                    }
                })
                .map_or_else(
                    || "No MIDI phrase selected".to_owned(),
                    |c| source_label(&c.name, meter.position(c.start_tick)),
                );
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(name).strong().color(paper()));
                ui.label(format!("→  bar {}", dest.saturating_add(1)));
            });
            let plan = self.desk_place_plan(dest);
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(
                        plan.is_ok(),
                        egui::Button::new(RichText::new("Place Copy").strong()),
                    )
                    .on_hover_text(
                        "Keep the source and its routing. Undo removes only the new independent copy.",
                    )
                    .clicked()
                {
                    place = true;
                }
                if let Ok((t, SelectedClip::Midi(c))) = self.desk_source() {
                    if ui
                        .add_enabled(plan.is_ok(), egui::Button::new("Place linked"))
                        .on_hover_text("Change the notes in one copy and the others follow.")
                        .clicked()
                    {
                        link = Some(((t, c), Some(dest)));
                    }
                    let copies = self.project.linked_copies(c).len();
                    if copies > 0 {
                        ui.colored_label(mint(), format!("Linked × {copies}"));
                        if ui
                            .add_enabled(self.desk_edit_lock().is_none(), egui::Button::new("Make Independent"))
                            .clicked()
                        {
                            link = Some(((t, c), None));
                        }
                    }
                }
            });
            if let Err(reason) = plan {
                ui.colored_label(CORAL, reason);
            } else {
                ui.weak(
                    "Place Copy edits independently. Linked placements share note edits.",
                );
            }
            if ui.ctx().input(|i| i.content_rect().height() >= 600.)
                && let (Some(tid), Some(SelectedClip::Midi(id))) =
                    (self.selected_track_id, self.selected_clip)
                && let Some(clip) = self.project.clip(tid, id)
            {
                ui.add_space(9.);
                caption(
                    ui,
                    format!(
                        "SOURCE NOTES  /  {} EVENTS{}",
                        clip.notes.len(),
                        if clip.looped {
                            "  /  ONE SOURCE CYCLE"
                        } else {
                            ""
                        }
                    ),
                );
                super::rack::note_strip(ui, clip, 61.);
            }
        });
        if let Some((tid, clip)) = vary {
            if self.desk_source() != Ok((tid, clip)) {
                self.desk_select(tid, Some(clip));
            }
            self.run_command(CommandId::MakeVariation, ui.ctx(), time);
            return;
        }
        if let Some((tid, clip)) = select {
            self.desk_select(tid, clip);
        }
        if let Some(bar) = set_dest {
            self.desk.target_bar = Some(bar);
        }
        if let Some(message) = notice {
            self.set_status(message, false, time);
        }
        if let Some((source, bar)) = link {
            match self.lab_placement(source, bar) {
                Ok(msg) => self.set_undoable_status(msg.to_owned(), time),
                Err(e) => self.set_status(e, true, time),
            }
        }
        if place {
            match self.desk_place(dest) {
                Ok(()) => self.set_undoable_status(
                    format!("Placed independent copy at bar {}", dest + 1),
                    time,
                ),
                Err(e) => self.set_status(e, true, time),
            }
        }
    }
}
