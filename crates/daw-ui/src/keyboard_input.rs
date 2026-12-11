//! Computer-keyboard shortcuts and note input, and the on-screen piano keyboard.

use daw_core::{Command, monotonic_ns};
use eframe::egui;

use crate::{BottomTab, DawApp, append_track, editor_shortcuts_allowed};

impl DawApp {
    pub(crate) fn handle_keyboard_input(&mut self, ctx: &egui::Context, ui_time: f64) {
        if !editor_shortcuts_allowed(ctx)
            || ctx.text_edit_focused()
            || crate::modal_focus::any_dialog_blocks_shortcuts(self, ctx)
        {
            self.release_all_live_inputs();
            return;
        }

        // Without a target (e.g. the selected track is frozen) keys play no notes, but the
        // global shortcuts below still work.
        let target = self.live_input_target();

        let mut pending_cmds: Vec<Command> = Vec::new();
        let mut recorded_on: Vec<(u8, u8)> = Vec::new();
        let mut recorded_off: Vec<u8> = Vec::new();
        let mut toggle_play = false;
        let mut panic_all = false;
        let mut escape_cancel_recording = false;
        let mut undo_requested = false;
        let mut redo_requested = false;
        let mut save_requested = false;
        let mut learn_toggle_requested = false;
        let mut learn_exit_requested = false;
        let mut octave_delta: i8 = 0;
        // Not mid-drag: the drag's undo step must not be split around the new track.
        if self.bottom_tab == BottomTab::Mixer
            && !self.gesture_in_progress
            && self.project.tracks.len() < daw_core::MAX_TRACKS
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::T))
        {
            self.edit(crate::edit::Sync::NONE, |app| {
                let (id, cmd) = append_track(&mut app.project);
                app.send_command(cmd);
                app.selected_track_id = Some(id);
                app.selected_clip = None;
            });
        }
        // Ctrl+Shift+D duplicates in the Mixer too (its context menu advertises
        // the shortcut; the timeline only handles it when it owns focus).
        if self.bottom_tab == BottomTab::Mixer
            && !self.gesture_in_progress
            && ctx.input_mut(|i| {
                i.consume_key(
                    egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
                    egui::Key::D,
                )
            })
            && let Some(id) = self.active_track_id()
        {
            self.edit(crate::edit::Sync::NONE, |app| {
                app.duplicate_track(id, ui_time)
            });
        }

        // Shift+Tab toggles the bottom pane between Clip Editor and Device Chain.
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::SHIFT, egui::Key::Tab)) {
            self.bottom_tab = match self.bottom_tab {
                BottomTab::Devices => BottomTab::PianoRoll,
                BottomTab::PianoRoll => BottomTab::Devices,
                BottomTab::Mixer => BottomTab::Mixer,
            };
        }

        // An open egui popup/context menu owns the first Escape: closing
        // the menu must never also cancel a live recording take.
        let popup_open = ctx.any_popup_open();
        ctx.input_mut(|input| {
            // Check Ctrl/Cmd chords FIRST so Z/Y/S shortcuts never trigger QWERTY piano or octave shifts.
            if input.consume_key(
                egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
                egui::Key::Z,
            ) || input.consume_key(egui::Modifiers::COMMAND, egui::Key::Y)
            {
                redo_requested = true;
            } else if input.consume_key(egui::Modifiers::COMMAND, egui::Key::Z) {
                undo_requested = true;
            } else if input.consume_key(egui::Modifiers::COMMAND, egui::Key::S) {
                save_requested = true;
            } else if input.consume_key(egui::Modifiers::COMMAND, egui::Key::M) {
                learn_toggle_requested = true;
            }

            let no_cmd_mod = !input.modifiers.command
                && !input.modifiers.ctrl
                && !input.modifiers.alt
                && !input.modifiers.mac_cmd;

            if no_cmd_mod && input.consume_key(egui::Modifiers::NONE, egui::Key::Space) {
                toggle_play = true;
            }
            if input.key_pressed(egui::Key::Escape) {
                // A dialog that owns Escape (shortcuts window, title rename,
                // inline track/clip renames) receives it first. Next, an
                // active count-in or take is cancelled without saving.
                // Anything else just releases stuck notes.
                let dialog_owns_escape = popup_open
                    || self.popup_open_last_frame
                    || self.show_shortcuts
                    || self.show_audio_settings
                    || self.clap.editor_slot.is_some()
                    || self.project_title_draft.is_some()
                    || self.timeline.is_renaming()
                    || self.mixer.is_renaming();
                if self.midi_learn_mode && !dialog_owns_escape {
                    // Escape leaves MIDI Learn mode before any panic/take cancel.
                    learn_exit_requested = true;
                } else if self.recording.session.is_some() && !dialog_owns_escape {
                    escape_cancel_recording = true;
                } else if !dialog_owns_escape {
                    panic_all = true;
                }
            }
            if self.computer_keyboard_enabled && no_cmd_mod {
                if input.key_pressed(egui::Key::Z) {
                    octave_delta -= 1;
                }
                if input.key_pressed(egui::Key::X) {
                    octave_delta += 1;
                }
            }

            for &(key, semitone_offset) in QWERTY_PIANO_KEYS {
                if let Some((active_tid, monitor_input)) = target
                    && self.computer_keyboard_enabled
                    && no_cmd_mod
                    && input.key_pressed(key)
                    && !self.qwerty_held.contains_key(&key)
                {
                    let pitch = ((i16::from(self.base_octave) + 1) * 12
                        + i16::from(semitone_offset))
                    .clamp(0, 127) as u8;
                    self.qwerty_held.insert(key, (active_tid, pitch));
                    recorded_on.push((pitch, 105));
                    if monitor_input {
                        pending_cmds.push(Command::NoteOn {
                            track_id: active_tid,
                            pitch,
                            velocity: 105,
                        });
                    }
                }
                if input.key_released(key)
                    && let Some((tid, pitch)) = self.qwerty_held.remove(&key)
                {
                    recorded_off.push(pitch);
                    pending_cmds.push(Command::NoteOff {
                        track_id: tid,
                        pitch,
                    });
                }
            }
        });

        let now_ns = monotonic_ns();
        for (pitch, vel) in recorded_on {
            self.record_note_on(pitch, vel, now_ns);
        }
        for pitch in recorded_off {
            self.record_note_off(pitch, now_ns);
        }
        if octave_delta != 0 {
            self.base_octave = (self.base_octave + octave_delta).clamp(1, 7);
        }
        if toggle_play {
            self.toggle_play_or_finish_recording(ui_time);
        }
        if escape_cancel_recording {
            self.finish_recording(ui_time, false);
            self.panic_all_notes();
        } else if panic_all {
            self.panic_all_notes();
        } else {
            for cmd in pending_cmds {
                self.send_command(cmd);
            }
        }
        if undo_requested {
            self.perform_undo(ui_time);
        } else if redo_requested {
            self.perform_redo(ui_time);
        }
        if save_requested {
            self.save_project_or_pick(false, ui_time);
        }
        if learn_toggle_requested {
            self.midi_learn_mode = !self.midi_learn_mode;
            if !self.midi_learn_mode {
                self.midi_learn_target = None;
            }
            self.set_status(
                if self.midi_learn_mode {
                    "MIDI Learn on — click a highlighted control, then move a knob or key (Esc/Ctrl+M to exit)"
                } else {
                    "MIDI Learn off"
                },
                false,
                ui_time,
            );
        }
        if learn_exit_requested {
            self.midi_learn_mode = false;
            self.midi_learn_target = None;
            self.set_status("MIDI Learn off", false, ui_time);
        }
    }

    pub(crate) fn draw_piano_keyboard(&mut self, ui: &mut egui::Ui) {
        let Some((active_tid, monitor_input)) = self.live_input_target() else {
            return;
        };
        // Same octave the QWERTY keys play; 25 keys from C8 still end below MIDI 127.
        let start_midi = ((i16::from(self.base_octave) + 1) * 12).clamp(0, 127 - 24) as u8;
        let num_semitones = 25_u8;
        let end_midi = start_midi + num_semitones - 1;

        let white_notes: Vec<u8> = (start_midi..=end_midi)
            .filter(|&n| !is_black_key(n))
            .collect();
        let black_notes: Vec<u8> = (start_midi..=end_midi)
            .filter(|&n| is_black_key(n))
            .collect();

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.label(crate::theme::micro_heading("Keyboard"));
            if ui
                .add_enabled(
                    self.base_octave > 1,
                    crate::theme::Button::new("Oct −")
                        .small()
                        .tooltip("Shift down one octave (Z)"),
                )
                .clicked()
            {
                self.base_octave = (self.base_octave - 1).clamp(1, 7);
            }
            ui.label(
                egui::RichText::new(format!(
                    "C{}–C{}",
                    self.base_octave,
                    (self.base_octave + 2).min(9)
                ))
                .small()
                .monospace()
                .color(crate::theme::palette::TEXT_MUTED),
            );
            if ui
                .add_enabled(
                    self.base_octave < 7,
                    crate::theme::Button::new("Oct +")
                        .small()
                        .tooltip("Shift up one octave (X)"),
                )
                .clicked()
            {
                self.base_octave = (self.base_octave + 1).clamp(1, 7);
            }
            ui.separator();
            if ui
        .add(
            crate::theme::Button::new("QWERTY Input")
                .small()
                .toggled(
                    self.computer_keyboard_enabled,
                    crate::theme::role::ACCENT,
                    crate::theme::OnStyle::Tint,
                )
                .tooltip("Play notes with your computer keyboard (A–L white keys, W–P black keys)"),
        )
        .clicked()
    {
        self.computer_keyboard_enabled = !self.computer_keyboard_enabled;
        if !self.computer_keyboard_enabled {
            self.release_all_live_inputs();
        }
    }
        });
        ui.add_space(2.0);
        let available = ui.available_size();
        let kb_size = egui::vec2(available.x.max(240.0), available.y.clamp(48.0, 138.0));
        let (rect, response) = ui.allocate_exact_size(kb_size, egui::Sense::click_and_drag());
        response
            .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Group, true, "Piano keyboard"));
        let painter = ui.painter_at(rect);

        let white_w = rect.width() / (white_notes.len() as f32);
        let black_w = white_w * 0.62;
        let black_h = rect.height() * 0.62;

        let mut white_rects = Vec::with_capacity(white_notes.len());
        for (i, &midi) in white_notes.iter().enumerate() {
            let x0 = rect.left() + (i as f32) * white_w;
            let key_rect = egui::Rect::from_min_max(
                egui::pos2(x0, rect.top()),
                egui::pos2(x0 + white_w - 1.0, rect.bottom()),
            );
            white_rects.push((midi, key_rect));
        }

        let mut black_rects = Vec::with_capacity(black_notes.len());
        for &midi in &black_notes {
            let prev_white_idx = white_notes.iter().position(|&w| w == midi - 1).unwrap_or(0);
            let center_x = rect.left() + ((prev_white_idx + 1) as f32) * white_w;
            let key_rect = egui::Rect::from_min_max(
                egui::pos2(center_x - black_w * 0.5, rect.top()),
                egui::pos2(center_x + black_w * 0.5, rect.top() + black_h),
            );
            black_rects.push((midi, key_rect));
        }

        let pointer_down = response.is_pointer_button_down_on()
            || (response.dragged() && ui.input(|i| i.pointer.primary_down()));
        let hovered_pitch = if pointer_down {
            ui.input(|i| i.pointer.interact_pos()).and_then(|pos| {
                black_rects
                    .iter()
                    .find(|(_, r)| r.contains(pos))
                    .or_else(|| white_rects.iter().find(|(_, r)| r.contains(pos)))
                    .map(|(midi, _)| *midi)
            })
        } else {
            None
        };

        let next_note = hovered_pitch.map(|p| (active_tid, p));
        if next_note != self.mouse_held_note {
            if let Some((old_tid, old_pitch)) = self.mouse_held_note {
                self.record_note_off(old_pitch, monotonic_ns());
                self.send_command(Command::NoteOff {
                    track_id: old_tid,
                    pitch: old_pitch,
                });
            }
            if let Some((new_tid, new_pitch)) = next_note {
                self.record_note_on(new_pitch, 108, monotonic_ns());
                if monitor_input {
                    self.send_command(Command::NoteOn {
                        track_id: new_tid,
                        pitch: new_pitch,
                        velocity: 108,
                    });
                }
            }
            self.mouse_held_note = next_note;
        }

        let is_pitch_active = |midi: u8| -> bool {
            self.mouse_held_note.is_some_and(|(_, p)| p == midi)
                || self.qwerty_held.values().any(|&(_, p)| p == midi)
        };
        // Sequenced selected-track notes light keys via pitch_flash too.
        let flash_of = |midi: u8| {
            self.pitch_flash
                .get(usize::from(midi))
                .copied()
                .unwrap_or(0.0)
                .clamp(0.0, 1.0)
        };

        for &(midi, key_rect) in &white_rects {
            let active = is_pitch_active(midi);
            let fill = if active {
                egui::Color32::from_rgb(104, 212, 255)
            } else {
                crate::theme::mix(
                    egui::Color32::from_rgb(238, 241, 246),
                    egui::Color32::from_rgb(104, 212, 255),
                    flash_of(midi) * 0.8,
                )
            };
            painter.rect_filled(key_rect, 3.0, fill);
            painter.rect_stroke(
                key_rect,
                3.0,
                egui::Stroke::new(1.0, egui::Color32::from_rgb(70, 78, 92)),
                egui::StrokeKind::Inside,
            );

            if midi % 12 == 0 {
                let oct = (midi / 12) as i8 - 1;
                painter.text(
                    egui::pos2(key_rect.center().x, key_rect.bottom() - 10.0),
                    egui::Align2::CENTER_CENTER,
                    format!("C{oct}"),
                    egui::FontId::proportional(11.0),
                    egui::Color32::from_rgb(48, 56, 68),
                );
            }
            if let Some(hint) = qwerty_hint_for_offset(midi.saturating_sub(start_midi)) {
                painter.text(
                    egui::pos2(key_rect.center().x, key_rect.bottom() - 25.0),
                    egui::Align2::CENTER_CENTER,
                    hint,
                    egui::FontId::monospace(11.0),
                    egui::Color32::from_rgb(110, 120, 136),
                );
            }
        }

        for &(midi, key_rect) in &black_rects {
            let active = is_pitch_active(midi);
            let fill = if active {
                egui::Color32::from_rgb(66, 178, 238)
            } else {
                crate::theme::mix(
                    egui::Color32::from_rgb(28, 32, 40),
                    egui::Color32::from_rgb(66, 178, 238),
                    flash_of(midi) * 0.8,
                )
            };
            painter.rect_filled(key_rect, 3.0, fill);
            painter.rect_stroke(
                key_rect,
                3.0,
                egui::Stroke::new(1.0, egui::Color32::from_rgb(12, 15, 20)),
                egui::StrokeKind::Inside,
            );
            if let Some(hint) = qwerty_hint_for_offset(midi.saturating_sub(start_midi)) {
                painter.text(
                    egui::pos2(key_rect.center().x, key_rect.bottom() - 12.0),
                    egui::Align2::CENTER_CENTER,
                    hint,
                    egui::FontId::monospace(11.0),
                    egui::Color32::from_rgb(200, 210, 224),
                );
            }
        }
    }
}

const fn is_black_key(midi: u8) -> bool {
    matches!(midi % 12, 1 | 3 | 6 | 8 | 10)
}

const QWERTY_PIANO_KEYS: &[(egui::Key, u8)] = &[
    (egui::Key::A, 0),
    (egui::Key::W, 1),
    (egui::Key::S, 2),
    (egui::Key::E, 3),
    (egui::Key::D, 4),
    (egui::Key::F, 5),
    (egui::Key::T, 6),
    (egui::Key::G, 7),
    (egui::Key::Y, 8),
    (egui::Key::H, 9),
    (egui::Key::U, 10),
    (egui::Key::J, 11),
    (egui::Key::K, 12),
    (egui::Key::O, 13),
    (egui::Key::L, 14),
    (egui::Key::P, 15),
    (egui::Key::Semicolon, 16),
];

const fn qwerty_hint_for_offset(offset: u8) -> Option<&'static str> {
    match offset {
        0 => Some("A"),
        1 => Some("W"),
        2 => Some("S"),
        3 => Some("E"),
        4 => Some("D"),
        5 => Some("F"),
        6 => Some("T"),
        7 => Some("G"),
        8 => Some("Y"),
        9 => Some("H"),
        10 => Some("U"),
        11 => Some("J"),
        12 => Some("K"),
        13 => Some("O"),
        14 => Some("L"),
        15 => Some("P"),
        16 => Some(";"),
        _ => None,
    }
}
