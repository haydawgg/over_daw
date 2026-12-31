use super::*;

impl PianoRollView {
    pub(super) fn draw_note_editor(
        &mut self,
        ui: &mut egui::Ui,
        project: &mut Project,
        track_id: u64,
        clip_id: u64,
        editor_focus: &mut EditorFocus,
        out: &mut PianoRollOutput,
    ) {
        let meter = project.signature_map();
        let Some(clip) = project.clip(track_id, clip_id) else {
            return;
        };
        // Edits clamp to the loop cycle on looped clips (see
        // `editable_clip_ticks`): positions/lengths past it never sound.
        let length = editable_clip_ticks(clip);
        let mut index = clip
            .notes
            .iter()
            .position(|note| self.selected_notes.contains(&note.id))
            .unwrap_or(0);
        let mut edit = None;
        let mut remove = None;
        let mut add = false;
        ui.horizontal_wrapped(|ui| {
            crate::theme::checkbox(ui, &mut self.show_raw_values, "Raw ticks/MIDI");
            if !clip.notes.is_empty() {
                let label_of = |index: usize| {
                    let note = &clip.notes[index];
                    if self.show_raw_values {
                        format!(
                            "{} · MIDI {} · tick {}",
                            index + 1,
                            note.pitch,
                            note.start_tick
                        )
                    } else {
                        format!(
                            "{} · {} · {}",
                            index + 1,
                            pitch_name(note.pitch),
                            meter.position(clip.start_tick.saturating_add(note.start_tick))
                        )
                    }
                };
                let selected_label = label_of(index);
                let mut note_changed = false;
                theme::Dropdown::new("note_editor_note", selected_label)
                    .small()
                    .width(156.0)
                    .accessible_label("Note")
                    .show(ui, |ui| {
                        ui.set_min_width(220.0);
                        for i in 0..clip.notes.len() {
                            if ui.selectable_label(i == index, label_of(i)).clicked() {
                                if i != index {
                                    index = i;
                                    note_changed = true;
                                }
                                ui.close();
                            }
                        }
                    });
                let note = clip.notes[index];
                if note_changed {
                    focus_piano_roll(ui, editor_focus);
                    self.selected_notes.clear();
                    self.selected_notes.push(note.id);
                    self.pending_center_scroll = Some(pitch_to_y(
                        0.0,
                        note.pitch,
                        self.row_height,
                        &self.visible_pitches,
                    ));
                }
                let mut value = note;
                let mut responses = Vec::with_capacity(6);
                if self.show_raw_values {
                    let pitch = ui.label("Pitch (MIDI)");
                    responses.push(
                        ui.add(crate::theme::boxed(egui::DragValue::new(&mut value.pitch).range(0..=127)))
                            .labelled_by(pitch.id),
                    );
                    let start = ui.label("Start (ticks)");
                    responses.push(
                        ui.add(
                            crate::theme::boxed(egui::DragValue::new(&mut value.start_tick)
                                .range(0..=length.saturating_sub(1))),
                        )
                        .labelled_by(start.id),
                    );
                    let duration = ui.label("Length (ticks)");
                    responses.push(
                        ui.add(
                            crate::theme::boxed(egui::DragValue::new(&mut value.duration_ticks)
                                .range(1..=length.saturating_sub(value.start_tick).max(1))),
                        )
                        .labelled_by(duration.id),
                    );
                } else {
                    let pitch = ui.label("Pitch");
                    let scale = self.scale;
                    responses.push(
                        ui.add(
                            crate::theme::boxed(egui::DragValue::new(&mut value.pitch)
                                .range(0..=127)
                                .custom_formatter(move |v, _| {
                                    pitch_name_for_scale(v.round().clamp(0.0, 127.0) as u8, scale)
                                })
                                .custom_parser(|text| parse_pitch_name(text).map(f64::from))),
                        )
                        .labelled_by(pitch.id),
                    );
                    let pos = meter.position(clip.start_tick.saturating_add(value.start_tick));
                    let first_bar = meter.position(clip.start_tick).bar;
                    let max_bars = meter
                        .position(clip.start_tick.saturating_add(length.saturating_sub(1)))
                        .bar;
                    let mut bar = pos.bar;
                    let mut beat = pos.beat;
                    let mut sub = pos.tick;
                    let bar_lbl = ui.label("Bar");
                    let bar_resp = ui
                        .add(crate::theme::boxed(egui::DragValue::new(&mut bar).range(first_bar..=max_bars)))
                        .labelled_by(bar_lbl.id);
                    let base = meter.bar_tick(u64::from(bar - 1));
                    let next = meter.bar_tick(u64::from(bar));
                    let ticks_per_beat = meter.at(base).ticks_per_beat();
                    let beat_lbl = ui.label("Beat");
                    let beat_resp = ui
                        .add(
                            crate::theme::boxed(egui::DragValue::new(&mut beat)
                                .range(1..=(next - base).div_ceil(ticks_per_beat) as u32)),
                        )
                        .labelled_by(beat_lbl.id);
                    let sub_lbl = ui.label("Tick");
                    let sub_resp = ui
                        .add(
                            crate::theme::boxed(egui::DragValue::new(&mut sub)
                                .range(0..=(ticks_per_beat.saturating_sub(1) as u32))),
                        )
                        .labelled_by(sub_lbl.id);
                    if bar_resp.changed() || beat_resp.changed() || sub_resp.changed() {
                        let new_tick = base
                            + u64::from(beat.saturating_sub(1)) * ticks_per_beat
                            + u64::from(sub);
                        value.start_tick = new_tick
                            .min(next - 1)
                            .saturating_sub(clip.start_tick)
                            .min(length.saturating_sub(1));
                    }
                    responses.push(bar_resp);
                    responses.push(beat_resp);
                    responses.push(sub_resp);

                    let max_dur = length.saturating_sub(value.start_tick).max(1);
                    let mut beats = value.duration_ticks as f64 / ticks_per_beat as f64;
                    let max_beats = max_dur as f64 / ticks_per_beat as f64;
                    let len_lbl = ui.label("Length (beats)");
                    let len_resp = ui
                        .add(
                            crate::theme::boxed(egui::DragValue::new(&mut beats)
                                .range((1.0 / ticks_per_beat as f64)..=max_beats)
                                .speed(0.05)
                                .fixed_decimals(2)),
                        )
                        .labelled_by(len_lbl.id);
                    if len_resp.changed() {
                        value.duration_ticks =
                            ((beats * ticks_per_beat as f64).round() as u64).clamp(1, max_dur);
                    }
                    responses.push(len_resp);
                }
                let mut channel=value.channel.map_or(0,|ch|ch+1);
                let response=ui.add(crate::theme::boxed(egui::DragValue::new(&mut channel).range(0..=16).prefix("Ch "))).on_hover_text("MIDI channel (0 uses the track default). Give overlapping MPE notes separate member channels.");
                if response.changed(){value.channel=channel.checked_sub(1);}
                responses.push(response);
                let velocity = ui.label("Velocity");
                responses.push(
                    ui.add(crate::theme::boxed(egui::DragValue::new(&mut value.velocity).range(1..=127)))
                        .labelled_by(velocity.id),
                );
                for response in responses {
                    crate::track_slider_undo(&response, &mut out.gesture_active, &mut out.discrete_edited);
                    if response.changed() {
                        edit = Some(value);
                    }
                }
                if ui.add(Button::danger("Delete Note").small()).clicked() {
                    remove = Some(note.id);
                }
            }
            add = ui
                .add(Button::new("Add Note").with_icon(Icon::Plus).small())
                .clicked();
        });
        if let Some(value) = edit {
            let original = project
                .clip(track_id, clip_id)
                .and_then(|c| c.notes.iter().find(|n| n.id == value.id))
                .copied();
            *editor_focus = EditorFocus::PianoRoll;
            self.selected_notes.clear();
            self.selected_notes.push(value.id);
            if let Some(n) = project
                .clip_mut(track_id, clip_id)
                .and_then(|c| c.notes.iter_mut().find(|n| n.id == value.id))
                && (n.channel, n.start_tick, n.pitch)
                    != (value.channel, value.start_tick, value.pitch)
            {
                n.channel = value.channel;
                n.start_tick = value.start_tick;
                n.pitch = value.pitch.min(127);
                out.sequence_dirty = true;
            }
            out.sequence_dirty |= project.resize_note(
                track_id,
                clip_id,
                value.id,
                value
                    .duration_ticks
                    .min(length.saturating_sub(value.start_tick).max(1)),
            );
            out.sequence_dirty |=
                project.set_note_velocity(track_id, clip_id, value.id, value.velocity);
            if let Some(old) = original
                && let Some(track_channel) = project.track(track_id).map(|t| t.midi_output_channel)
                && let Some(clip) = project.clip_mut(track_id, clip_id)
                && let Some(new) = clip.notes.iter().find(|n| n.id == value.id).copied()
                && old != new
            {
                move_poly_pressure(clip, &[(old, new)], track_channel);
            }
        }
        if let Some(id) = remove {
            focus_piano_roll(ui, editor_focus);
            out.sequence_dirty |= project.delete_notes(track_id, clip_id, &[id]) > 0;
            self.selected_notes.clear();
            out.discrete_edited = true;
        }
        let pitch = if self.pitch_view_mode == PitchViewMode::DrumKit {
            36
        } else {
            self.locked_pitch(60)
        };
        if add
            && let Some(id) = project.add_note_with_channel(
                track_id,
                clip_id,
                pitch,
                100,
                0,
                self.last_duration_ticks.min(length),
                self.draw_channel(project, track_id, clip_id),
            )
        {
            focus_piano_roll(ui, editor_focus);
            self.selected_notes.clear();
            self.selected_notes.push(id);
            self.pending_center_scroll = Some(pitch_to_y(
                0.0,
                pitch,
                self.row_height,
                &self.visible_pitches,
            ));
            out.sequence_dirty = true;
            out.discrete_edited = true;
        }
    }
}

impl PianoRollView {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_notes_menu(
        &mut self,
        ui: &mut egui::Ui,
        project: &mut Project,
        track_id: u64,
        clip_id: u64,
        editor_focus: &mut EditorFocus,
        playhead_tick: u64,
        snap_step: u64,
        out: &mut PianoRollOutput,
    ) {
        let (clip_start_tick, clip_editable_ticks, has_notes) =
            project.clip(track_id, clip_id).map_or((0, 0, false), |c| {
                (c.start_tick, editable_clip_ticks(c), !c.notes.is_empty())
            });
        // Room for the longest row beside the scroll bar of a small window.
        ui.set_min_width(256.0);
        let has_selection = !self.selected_notes.is_empty();
        ui.horizontal(|ui|{
            if ui.add_enabled(has_notes,egui::Button::new("Capture groove")).on_hover_text(Id::Quantize.hint(ui.ctx(), "Use the selection or clip as a 1/16 timing template across tracks. Quantize on the 1/16 grid")).clicked(){
                self.capture_groove(project,track_id,clip_id);
                out.status=Some("Groove captured. Quantize any clip on a 1/16 grid.".into());
            }
            if !self.groove.is_empty() && ui.button("Clear groove").clicked(){self.groove.clear();}
        });
        if !self.groove.is_empty() {
            ui.add(
                crate::theme::ValueSlider::new(&mut self.groove_strength, 0.0..=1.0).text("Groove"),
            )
            .on_hover_text("Overrides swing for 1/16 quantization when above zero");
        }
        self.saved_grooves_menu(ui, out);
        // Swing amount for Quantize on straight 1/8 and 1/16 grids.
        if !self.swing.is_finite() {
            self.swing = 0.0;
        }
        self.swing = self.swing.clamp(0.0, 1.0);
        ui.horizontal(|ui| {
            theme::caption_fixed(ui, "Swing");
            let percent = (self.swing * 100.0).round();
            let resp = ui
                .add(
                    theme::Slider::new(&mut self.swing, 0.0..=1.0)
                        .width(120.0)
                        .label("Swing")
                        .reset(0.0),
                )
                .on_hover_text(
                    Id::Quantize.hint(ui.ctx(), "Swing applied by Quantize on 1/8 and 1/16 grids"),
                );
            if resp.changed() {
                *editor_focus = EditorFocus::PianoRoll;
            }
            ui.weak(format!("{percent:.0}%"));
        });
        let ctx = ui.ctx().clone();
        for id in [
            Id::TransposeSelectedDown,
            Id::TransposeSelectedUp,
            Id::TransposeClipDown,
            Id::TransposeClipUp,
            Id::Chop,
            Id::StrumDown,
            Id::StrumUp,
            Id::DoubleSpeed,
            Id::HalfSpeed,
            Id::ReverseNotes,
            Id::Invert,
            Id::SelectAll,
            Id::Copy,
            Id::Cut,
            Id::Paste,
            Id::Duplicate,
            Id::Quantize,
            Id::Legato,
            Id::Humanize,
            Id::Delete,
            Id::ClearClip,
        ] {
            match id {
                Id::TransposeSelectedDown | Id::TransposeSelectedUp if !has_selection => continue,
                Id::TransposeSelectedDown => {
                    ui.weak(format!(
                        "Selection ({} selected)",
                        self.selected_notes.len()
                    ));
                }
                Id::TransposeClipDown if has_selection => {
                    ui.separator();
                    ui.weak("Whole Clip");
                }
                Id::Chop => {
                    ui.separator();
                }
                _ => {}
            }
            let label = match id {
                Id::Quantize => {
                    if has_selection {
                        "Quantize Selected"
                    } else {
                        "Quantize Clip"
                    }
                }
                Id::Legato => {
                    if has_selection {
                        "Legato Selected"
                    } else {
                        "Legato Clip"
                    }
                }
                Id::Humanize => {
                    if has_selection {
                        "Humanize Selected"
                    } else {
                        "Humanize Clip"
                    }
                }
                Id::Delete => "Delete Selected",
                _ => id.menu_label(),
            };
            let enabled = self.command_enabled(id, &ctx, has_notes);
            if ui
                .add_enabled(
                    enabled,
                    egui::Button::new(label).shortcut_text(id.shortcut(&ctx)),
                )
                .clicked()
            {
                *editor_focus = EditorFocus::PianoRoll;
                let paste_at = paste_anchor(
                    playhead_tick,
                    clip_start_tick,
                    clip_editable_ticks,
                    &project.signature_map(),
                    self.snap,
                );
                self.apply_command(
                    id, &ctx, project, track_id, clip_id, paste_at, snap_step, out,
                );
                ui.close();
            }
        }
    }
}

impl PianoRollView {
    /// A fresh editor with the grooves saved on this computer.
    pub(crate) fn with_saved_grooves(
        saved_grooves: std::collections::BTreeMap<String, Vec<i64>>,
    ) -> Self {
        Self {
            saved_grooves,
            ..Self::default()
        }
    }

    /// Save the captured groove under a name, or load a saved one, in any
    /// project on this computer.
    fn saved_grooves_menu(&mut self, ui: &mut egui::Ui, out: &mut PianoRollOutput) {
        let name = self.groove_name.trim().to_owned();
        let can_save = !self.groove.is_empty();
        if !can_save && self.saved_grooves.is_empty() {
            return;
        }
        ui.menu_button("Saved grooves", |ui| {
            ui.set_min_width(220.0);
            ui.add_enabled_ui(can_save, |ui| {
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.groove_name)
                            .char_limit(48)
                            .desired_width(130.0)
                            .hint_text("Groove name"),
                    );
                    if ui
                        .add_enabled(!name.is_empty(), egui::Button::new("Save"))
                        .on_hover_text("Keep this groove on this computer for any project")
                        .clicked()
                    {
                        self.saved_grooves.insert(name.clone(), self.groove.clone());
                        self.groove_name.clear();
                        out.status = Some(format!("Saved groove “{name}”"));
                    }
                });
            })
            .response
            .on_disabled_hover_text("Capture a groove first");
            let mut load = None;
            let mut remove = None;
            for key in self.saved_grooves.keys() {
                ui.horizontal(|ui| {
                    if ui.button(key).on_hover_text("Use this groove").clicked() {
                        load = Some(key.clone());
                    }
                    if ui
                        .add(crate::theme::Button::new("Remove").small())
                        .clicked()
                    {
                        remove = Some(key.clone());
                    }
                });
            }
            if let Some(key) = remove {
                self.saved_grooves.remove(&key);
            }
            if let Some(groove) = load.and_then(|key| self.saved_grooves.get(&key).cloned()) {
                self.groove = groove
                    .into_iter()
                    .take(256)
                    .map(|v| v.clamp(-120, 120))
                    .collect();
                self.groove_strength = 1.;
                ui.close();
            }
        });
    }
}
