use super::*;

#[derive(Copy, Clone)]
struct Block<'a> {
    sel: SelectedClip,
    name: &'a str,
    start: u64,
    end: u64,
}

fn blocks(track: &Track) -> impl Iterator<Item = Block<'_>> {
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
    fn desk_next_bar(&self) -> u64 {
        let meter = self.project.signature_map();
        let end = self
            .selected_track_id
            .zip(self.selected_clip)
            .and_then(|(tid, c)| c.bounds(&self.project, tid))
            .map_or(self.transport.playhead_tick, |(start, len)| {
                start.saturating_add(len)
            });
        let floor = meter.bar_index(end);
        floor + u64::from(meter.bar_tick(floor) < end)
    }
    pub(super) fn desk_place_plan(
        &self,
        bar: u64,
    ) -> Result<(u64, SelectedClip, u64), &'static str> {
        if let Some(reason) = self.desk_edit_lock() {
            return Err(reason);
        }
        let (tid, clip) = self
            .selected_track_id
            .zip(self.selected_clip)
            .ok_or("Select a MIDI phrase or step pattern in Channels first.")?;
        let SelectedClip::Midi(id) = clip else {
            return Err("Audio clips stay in the native editor. Select a MIDI phrase to place.");
        };
        let track = self
            .project
            .track(tid)
            .filter(|t| t.accepts_clips())
            .ok_or("Choose an unfrozen instrument channel.")?;
        let length = self
            .project
            .clip(tid, id)
            .ok_or("The source clip is no longer in this song.")?
            .length_ticks;
        let tick = self.project.signature_map().bar_tick(bar);
        let end = tick
            .checked_add(length)
            .ok_or("That position is beyond the end of the timeline.")?;
        if length == 0 || blocks(track).any(|c| c.start < end && tick < c.end) {
            return Err("That span is occupied. Choose a free bar on the source channel.");
        }
        Ok((tid, clip, tick))
    }
    pub(super) fn desk_place(&mut self, bar: u64) -> Result<(), &'static str> {
        let (tid, clip, tick) = self.desk_place_plan(bar)?;
        self.edit(edit::Sync::SEQUENCE, |app| {
            // Independent copy, not a new relationship or a mutation of the OS clipboard.
            let placed =
                clipboard::drag_copy_clips(&mut app.project, &[(tid, clip)], tick, 0, false)?;
            let Some(&(row, c)) = placed.first() else {
                return Err("No clip was placed.");
            };
            app.desk_select(row, Some(c));
            Ok(())
        })?;
        if self.edits.last_edit_rejected() {
            return Err("The project size limit prevented placement.");
        }
        Ok(())
    }
    pub(super) fn desk_playlist(&mut self, ui: &mut Ui, time: f64) {
        let meter = self.project.signature_map();
        let dest = self.desk.target_bar.unwrap_or_else(|| self.desk_next_bar());
        let mut select = None;
        let mut set_dest = None;
        let mut place = false;
        let mut notice = None;
        region().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            caption(ui, "03  /  SONG MAP");
            ui.horizontal_wrapped(|ui| {
                heading(ui, "Playlist");
                self.pattern_actions(ui, time);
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
                    .add_enabled(first > 0, egui::Button::new("‹ Bars"))
                    .clicked()
                {
                    self.desk.first_bar = first.saturating_sub(columns);
                }
                caption(
                    ui,
                    format!("BARS {:02} — {:02}", first + 1, first + columns),
                );
                if ui.button("Bars ›").clicked() {
                    self.desk.first_bar =
                        first.saturating_add(columns).min(u64::from(u32::MAX) - 16);
                }
                if ui
                    .add(crate::theme::Button::new("To source").small())
                    .clicked()
                {
                    self.desk.first_bar = self
                        .selected_track_id
                        .zip(self.selected_clip)
                        .and_then(|(t, c)| c.bounds(&self.project, t))
                        .map_or(0, |(t, _)| meter.bar_index(t) / columns * columns);
                }
                if ui
                    .add(crate::theme::Button::new("To target").small())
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
                    egui::Label::new(RichText::new("CHANNEL").size(12.0).color(SOFT)).truncate(),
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
                                    select = Some((
                                        t.id,
                                        first_selected_clip(&self.project, Some(t.id)),
                                    ));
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
                                        MINT
                                    } else if b.is_some() {
                                        track_accent_color(t)
                                    } else if active_target {
                                        BRASS
                                    } else {
                                        SLATE
                                    };
                                    let txt = if b.is_some() || active_target {
                                        INK
                                    } else {
                                        SOFT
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
                                            .fill(color)
                                            .truncate()
                                            .corner_radius(3),
                                        )
                                        .on_hover_text(&hint);
                                    response.widget_info(|| {
                                        egui::WidgetInfo::labeled(egui::Role::Button, true, &hint)
                                    });
                                    if response.clicked() {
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
            ui.add_space(7.);
            ui.separator();
            caption(ui, "04  /  PLACE AN INDEPENDENT COPY");
            let name = self
                .selected_track_id
                .and_then(|tid| {
                    if let Some(SelectedClip::Midi(id)) = self.selected_clip {
                        self.project.clip(tid, id)
                    } else {
                        None
                    }
                })
                .map_or("No MIDI phrase selected", |c| c.name.as_str());
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(name).strong().color(PAPER));
                ui.label(format!("→  bar {}", dest.saturating_add(1)));
            });
            let plan = self.desk_place_plan(dest);
            if ui
                .add_enabled(
                    plan.is_ok(),
                    egui::Button::new(RichText::new("Place copy").strong()),
                )
                .on_hover_text(
                    "Keep the source and its routing. Undo removes only the new independent copy.",
                )
                .clicked()
            {
                place = true;
            }
            if let Err(reason) = plan {
                ui.colored_label(CORAL, reason);
            } else {
                ui.weak(
                    "Pick an empty bar on this channel, then place. The source will not change.",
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
        if let Some((tid, clip)) = select {
            self.desk_select(tid, clip);
        }
        if let Some(bar) = set_dest {
            self.desk.target_bar = Some(bar);
        }
        if let Some(message) = notice {
            self.set_status(message, false, time);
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
