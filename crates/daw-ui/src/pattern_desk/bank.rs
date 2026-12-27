use super::*;

impl DawApp {
    pub(super) fn desk_bank(&mut self, ui: &mut Ui, time: f64) {
        let mut select = None;
        let mut drag = None;
        region().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            caption(ui, "01  /  PROJECT BANK");
            heading(ui, "Channels");
            let can_add =
                self.desk_edit_lock().is_none() && self.project.tracks.len() < daw_core::MAX_TRACKS;
            if ui
                .add_enabled(can_add, egui::Button::new("+ Drum channel"))
                .on_hover_text("Add built-in Drums and a playable step pattern on a new channel")
                .clicked()
            {
                self.run_command(CommandId::DrumTrack, ui.ctx(), time);
            }
            ui.add_space(6.);
            // `show_rows` trusts this height: a guess smaller than a real button
            // row lets the last channels spill over "Clips on this channel".
            let row_h = (ui.text_style_height(&egui::TextStyle::Button)
                + 2.0 * ui.spacing().button_padding.y)
                .max(ui.spacing().interact_size.y)
                .max(19.0);
            egui::ScrollArea::vertical()
                .id_salt("desk_channels")
                // Whole rows only, so the list never ends on half a channel.
                .max_height({
                    let step = row_h + ui.spacing().item_spacing.y;
                    let h = (ui.available_height() * 0.46).clamp(80., 300.);
                    (h / step).floor().max(2.0) * step
                })
                .auto_shrink([false, true])
                .show_rows(ui, row_h, self.project.tracks.len(), |ui, range| {
                    for i in range {
                        let track = &self.project.tracks[i];
                        ui.push_id(("channel", track.id), |ui| {
                            let active = self.selected_track_id == Some(track.id);
                            ui.horizontal(|ui| {
                                let (r, _) = ui
                                    .allocate_exact_size(egui::vec2(4., 19.), egui::Sense::hover());
                                ui.painter().rect_filled(r, 2., track_accent_color(track));
                                ui.label(
                                    RichText::new(format!("{:02}", i + 1))
                                        .monospace()
                                        .size(12.0)
                                        .color(SOFT),
                                );
                                let name = if track.is_frozen() {
                                    format!("{} · frozen", track.name)
                                } else {
                                    track.name.clone()
                                };
                                if ui
                                    .add_enabled(
                                        track.accepts_clips(),
                                        egui::Button::new(name).truncate().selected(active),
                                    )
                                    .on_hover_text(&track.name)
                                    .clicked()
                                {
                                    let first = track
                                        .clips
                                        .first()
                                        .map(|c| SelectedClip::Midi(c.id))
                                        .or_else(|| {
                                            track
                                                .audio_clips
                                                .first()
                                                .map(|c| SelectedClip::Audio(c.id))
                                        });
                                    select = Some((track.id, first));
                                }
                            });
                        });
                    }
                });
            ui.separator();
            caption(ui, "CLIPS ON THIS CHANNEL");
            if let Some(track) = self.selected_track_id.and_then(|id| self.project.track(id)) {
                let nm = track.clips.len();
                let count = nm + track.audio_clips.len();
                if count == 0 {
                    ui.weak("No clips. Add a drum channel or record into this channel.");
                }
                egui::ScrollArea::vertical()
                    .id_salt(("desk_clips", track.id))
                    .max_height(250.)
                    .auto_shrink([false, true])
                    .show_rows(ui, row_h, count, |ui, range| {
                        let signatures = self.project.signature_map();
                        for i in range {
                            let (clip, name, kind, start) = if i < nm {
                                let c = &track.clips[i];
                                (
                                    SelectedClip::Midi(c.id),
                                    &c.name,
                                    if c.pattern.is_some() { "STEP" } else { "MIDI" },
                                    c.start_tick,
                                )
                            } else {
                                let c = &track.audio_clips[i - nm];
                                (SelectedClip::Audio(c.id), &c.name, "AUDIO", c.start_tick)
                            };
                            ui.push_id(("bank_clip", clip), |ui| {
                                // The bar tells a copy from its original:
                                // both keep the same name.
                                let bar = signatures.position(start).bar;
                                let label = format!("{kind}  /  {name}  ·  bar {bar}");
                                let response = ui
                                    .add(
                                        egui::Button::new(&label)
                                            .sense(egui::Sense::click_and_drag())
                                            .truncate()
                                            .selected(self.selected_clip == Some(clip)),
                                    )
                                    .on_hover_text(label);
                                if response.drag_started_by(egui::PointerButton::Primary)
                                    && self.desk.board == Some(Board::Playlist)
                                    && matches!(clip, SelectedClip::Midi(_))
                                {
                                    drag = Some((track.id, clip));
                                }
                                if response.clicked() {
                                    select = Some((track.id, Some(clip)));
                                }
                            });
                        }
                    });
            }
        });
        if let Some(src) = drag {
            self.desk.tool = gesture::Tool::Select;
            self.begin_stroke(gesture::Stroke::Copy(src));
        }
        if let Some((tid, clip)) = select {
            self.desk_select(tid, clip);
        }
    }
}
