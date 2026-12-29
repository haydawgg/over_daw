//! Computer-keyboard shortcuts and note input, and the on-screen piano keyboard.

use daw_core::{Command, monotonic_ns};
use eframe::egui;

use crate::modal_focus::Escape;
use crate::{CommandId as Id, DawApp, theme};

impl DawApp {
    pub(crate) fn handle_keyboard_input(&mut self, ctx: &egui::Context, ui_time: f64) {
        let escape = self.route_keyboard(ctx, ui_time);
        if !crate::modal_focus::shortcuts_allowed(ctx) {
            self.release_all_live_inputs();
            return;
        }

        if escape.is_none()
            && let Some(id) = self.extra_shortcut(ctx)
        {
            self.run_command(id, ctx, ui_time);
            self.capture_new_dialogs(ctx);
        }
        let map = crate::shortcuts::Keymap::get(ctx);
        // Without a target (e.g. the selected track is frozen) keys play no notes, but the
        // global shortcuts below still work.
        let target = self.live_input_targets();

        let mut pending_cmds: Vec<Command> = Vec::new();
        let mut recorded_on: Vec<(u8, u8)> = Vec::new();
        let mut recorded_off: Vec<u8> = Vec::new();
        let mut toggle_play = false;
        let mut command = None;
        let mut octave_delta: i8 = 0;
        // The visible timeline handles Add in its own edit transaction.
        if !self.timeline_visible(crate::modal_focus::compact(ctx)) && Id::AddTrack.consume(ctx) {
            self.run_command(Id::AddTrack, ctx, ui_time);
        }
        // Duplicate Track targets the selected track, not the editor that
        // owns clip/note shortcuts. Consume once before either editor draws.
        if Id::DuplicateTrack.consume(ctx) {
            self.run_command(Id::DuplicateTrack, ctx, ui_time);
        }
        // Shift+Tab belongs to backward focus traversal while a widget
        // has focus. Leave customized non-Tab shortcuts alone.
        let traversing =
            ctx.memory(|m| m.focused().is_some()) && ctx.input(|i| i.key_pressed(egui::Key::Tab));
        if !traversing && Id::ToggleDevices.consume(ctx) {
            self.run_command(Id::ToggleDevices, ctx, ui_time);
        }
        // Transport keys work in every view, like Space.
        for id in [
            Id::Stop,
            Id::Record,
            Id::Metronome,
            Id::ToggleLoop,
            Id::SaveAs,
            Id::ExportAudio,
            Id::Arrangement,
            Id::Mixer,
            Id::SampleBrowser,
            Id::AddAudioTrack,
            Id::MuteTrack,
            Id::SoloTrack,
            Id::ArmTrack,
            Id::MakeVariation,
        ] {
            if id.consume(ctx) {
                self.run_command(id, ctx, ui_time);
            }
        }

        ctx.input_mut(|input| {
            // More specific chords must be consumed before their unshifted variants.
            command = [
                Id::Redo,
                Id::Undo,
                Id::NewProject,
                Id::Quit,
                Id::OpenProject,
                Id::Save,
                Id::MidiLearn,
            ]
            .into_iter()
            .find(|id| map.consume(*id, input));

            let no_cmd_mod = !input.modifiers.command
                && !input.modifiers.ctrl
                && !input.modifiers.alt
                && !input.modifiers.mac_cmd;

            if map.consume(Id::Play, input) {
                toggle_play = true;
            }
            if self.keys.computer_keyboard_enabled {
                if map.consume(Id::OctaveDown, input) {
                    octave_delta -= 1;
                }
                if map.consume(Id::OctaveUp, input) {
                    octave_delta += 1;
                }
            }

            for &(key, semitone_offset) in QWERTY_PIANO_KEYS {
                if let Some(targets) = &target
                    && self.keys.computer_keyboard_enabled
                    && no_cmd_mod
                    && input.key_pressed(key)
                    && !self.keys.qwerty_held.contains_key(&key)
                {
                    let pitch = ((i16::from(self.keys.base_octave) + 1) * 12
                        + i16::from(semitone_offset))
                    .clamp(0, 127) as u8;
                    self.keys.qwerty_held.insert(key, (targets.clone(), pitch));
                    recorded_on.push((pitch, 105));
                    for &active_tid in targets {
                        pending_cmds.push(Command::NoteOn {
                            track_id: active_tid,
                            pitch,
                            velocity: 105,
                        });
                    }
                }
                if input.key_released(key)
                    && let Some((targets, pitch)) = self.keys.qwerty_held.remove(&key)
                {
                    recorded_off.push(pitch);
                    for track_id in targets {
                        pending_cmds.push(Command::NoteOff { track_id, pitch });
                    }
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
            self.keys.base_octave = (self.keys.base_octave + octave_delta).clamp(1, 7);
        }
        if toggle_play {
            self.run_command(Id::Play, ctx, ui_time);
        }
        if escape == Some(Escape::CancelRecording) {
            self.finish_recording(ui_time, false);
            self.run_command(Id::ReleaseNotes, ctx, ui_time);
        } else if escape == Some(Escape::ReleaseNotes) {
            self.run_command(Id::ReleaseNotes, ctx, ui_time);
        } else {
            for cmd in pending_cmds {
                self.send_command(cmd);
            }
        }
        if let Some(id) = command {
            self.run_command(id, ctx, ui_time);
        }
        if escape == Some(Escape::ExitLearn) {
            self.midi_learn.mode = false;
            self.midi_learn.target = None;
            self.set_status("MIDI Learn off", false, ui_time);
        }
    }

    fn release_mouse_note(&mut self) {
        if let Some((targets, pitch)) = self.keys.mouse_held_note.take() {
            self.record_note_off(pitch, monotonic_ns());
            for track_id in targets {
                self.send_command(Command::NoteOff { track_id, pitch });
            }
        }
    }

    pub(crate) fn draw_piano_keyboard(&mut self, ui: &mut egui::Ui) {
        let Some(targets) = self.live_input_targets() else {
            self.release_mouse_note();
            return;
        };
        // Same octave the QWERTY keys play; 25 keys from C8 still end below MIDI 127.
        let start_midi = ((i16::from(self.keys.base_octave) + 1) * 12).clamp(0, 127 - 24) as u8;
        let num_semitones = 25_u8;
        let end_midi = start_midi + num_semitones - 1;

        let white_notes: Vec<u8> = (start_midi..=end_midi)
            .filter(|&n| !is_black_key(n))
            .collect();
        let black_notes: Vec<u8> = (start_midi..=end_midi)
            .filter(|&n| is_black_key(n))
            .collect();

        // The panel header above owns Computer Keys and the octave controls.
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

        // A fast press and release may arrive together. Consume the tap
        // once even if egui reruns layout in the same frame.
        let tap = ui.ctx().current_pass_index() == 0
            && response.clicked_by(egui::PointerButton::Primary)
            && ui.input(|i| i.pointer.primary_pressed() && !i.pointer.primary_down());
        let pointer_down = ui.input(|i| i.pointer.primary_down())
            && (self.keys.mouse_held_note.is_some()
                || (response.is_pointer_button_down_on()
                    && ui.input(|i| i.pointer.primary_pressed()))
                || response.dragged_by(egui::PointerButton::Primary));
        let hovered_pitch = if pointer_down || tap {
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

        if hovered_pitch != self.keys.mouse_held_note.as_ref().map(|(_, pitch)| *pitch) {
            self.release_mouse_note();
            if let Some(pitch) = hovered_pitch {
                self.record_note_on(pitch, 108, monotonic_ns());
                for &track_id in &targets {
                    self.send_command(Command::NoteOn {
                        track_id,
                        pitch,
                        velocity: 108,
                    });
                }
                self.keys.mouse_held_note = Some((targets, pitch));
            }
        }

        if tap {
            self.release_mouse_note();
        }
        let is_pitch_active = |midi: u8| -> bool {
            self.keys
                .mouse_held_note
                .as_ref()
                .is_some_and(|(_, p)| *p == midi)
                || self.keys.qwerty_held.values().any(|(_, p)| *p == midi)
        };
        // Sequenced selected-track notes light keys via pitch_flash too.
        let flash_of = |midi: u8| {
            self.meters
                .pitch_flash
                .get(usize::from(midi))
                .copied()
                .unwrap_or(0.0)
                .clamp(0.0, 1.0)
        };

        for &(midi, key_rect) in &white_rects {
            let active = is_pitch_active(midi);
            let fill = if active {
                theme::keys::TYPING_WHITE_ACTIVE
            } else {
                theme::mix(
                    theme::keys::TYPING_WHITE,
                    theme::keys::TYPING_WHITE_ACTIVE,
                    flash_of(midi) * 0.8,
                )
            };
            painter.rect_filled(key_rect, 3.0, fill);
            painter.rect_stroke(
                key_rect,
                3.0,
                egui::Stroke::new(1.0, theme::keys::TYPING_EDGE),
                egui::StrokeKind::Inside,
            );

            if midi % 12 == 0 {
                let oct = (midi / 12) as i8 - 1;
                painter.text(
                    egui::pos2(key_rect.center().x, key_rect.bottom() - 10.0),
                    egui::Align2::CENTER_CENTER,
                    format!("C{oct}"),
                    egui::FontId::proportional(12.0),
                    theme::keys::TYPING_LABEL,
                );
            }
            if let Some(hint) = qwerty_hint_for_offset(midi.saturating_sub(start_midi)) {
                painter.text(
                    egui::pos2(key_rect.center().x, key_rect.bottom() - 25.0),
                    egui::Align2::CENTER_CENTER,
                    hint,
                    egui::FontId::monospace(12.0),
                    theme::keys::TYPING_HINT,
                );
            }
        }

        for &(midi, key_rect) in &black_rects {
            let active = is_pitch_active(midi);
            let fill = if active {
                theme::keys::TYPING_BLACK_ACTIVE
            } else {
                theme::mix(
                    theme::keys::TYPING_BLACK,
                    theme::keys::TYPING_BLACK_ACTIVE,
                    flash_of(midi) * 0.8,
                )
            };
            painter.rect_filled(key_rect, 3.0, fill);
            painter.rect_stroke(
                key_rect,
                3.0,
                egui::Stroke::new(1.0, theme::keys::TYPING_BLACK_EDGE),
                egui::StrokeKind::Inside,
            );
            if let Some(hint) = qwerty_hint_for_offset(midi.saturating_sub(start_midi)) {
                painter.text(
                    egui::pos2(key_rect.center().x, key_rect.bottom() - 12.0),
                    egui::Align2::CENTER_CENTER,
                    hint,
                    egui::FontId::monospace(12.0),
                    theme::keys::TYPING_BLACK_HINT,
                );
            }
        }
    }
}

const fn is_black_key(midi: u8) -> bool {
    matches!(midi % 12, 1 | 3 | 6 | 8 | 10)
}

pub(super) const QWERTY_PIANO_KEYS: &[(egui::Key, u8)] = &[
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

impl DawApp {
    fn switch_keyboard_target(&mut self, id: u64) {
        if self.is_recording()
            || self.recording.is_finalizing()
            || !self.project.track(id).is_some_and(|t| {
                t.accepts_clips() && t.input_source == daw_core::TrackInputSource::Midi
            })
        {
            return;
        }
        self.release_all_live_inputs();
        self.edit(crate::edit::Sync::NONE, |app| {
            for t in &mut app.project.tracks {
                if t.input_source == daw_core::TrackInputSource::Midi && t.accepts_clips() {
                    t.armed = t.id == id;
                    if t.armed {
                        t.monitor_input = true;
                    }
                }
            }
        });
        self.sync_armed_track();
    }
    pub(super) fn draw_keyboard_panel(&mut self, ui: &mut egui::Ui, compact: bool) {
        let mut show_keyboard_panel = self.layout.show_keyboard_panel;
        egui::Panel::bottom("keyboard_panel")
            .resizable(true)
            .default_size(if compact { 74.0 } else { 102.0 })
            .min_size(68.0)
            .max_size(184.0)
            .frame(
                egui::Frame::side_top_panel(ui.style())
                    .inner_margin(egui::Margin::symmetric(12, 8)),
            )
            .show_collapsible(ui, &mut show_keyboard_panel, |ui| {
                ui.horizontal_wrapped(|ui| {
                    use theme::{Button, Icon, OnStyle, role};
                    ui.label(theme::heading("Keyboard"));
                    ui.add_space(8.0);
                    if ui
                        .add(
                            Button::new("Computer Keys")
                                .small()
                                .toggled(
                                    self.keys.computer_keyboard_enabled,
                                    role::ACCENT,
                                    OnStyle::Solid,
                                )
                                .tooltip(format!(
                                    "Play notes with A–; on your keyboard.\n{} · {}",
                                    Id::OctaveDown.hint(ui.ctx(), "Octave down"),
                                    Id::OctaveUp.hint(ui.ctx(), "Octave up"),
                                )),
                        )
                        .clicked()
                    {
                        self.keys.computer_keyboard_enabled = !self.keys.computer_keyboard_enabled;
                        if !self.keys.computer_keyboard_enabled {
                            self.release_all_live_inputs();
                        }
                    }
                    ui.add_space(8.0);
                    let targets = self.live_input_targets().unwrap_or_default();
                    let names = targets
                        .iter()
                        .filter_map(|id| self.project.track(*id))
                        .map(|t| t.name.as_str())
                        .collect::<Vec<_>>();
                    let label = match names.as_slice() {
                        [] => "No live MIDI".to_string(),
                        [name] => format!("Playing {name}"),
                        _ => format!("Playing {} tracks", names.len()),
                    };
                    ui.label(label).on_hover_text(names.join(", "));
                    // Keep the rescue action beside the instrument the player is
                    // touching. Reserve its width even when the buffer is empty.
                    if ui
                        .add_enabled(
                            self.command_enabled(Id::Capture, ui.ctx()),
                            Button::new("Capture MIDI")
                                .small()
                                .tooltip(Id::Capture.hint(
                                    ui.ctx(),
                                    "Keep the phrase you just played on its original instruments",
                                )),
                        )
                        .on_disabled_hover_text(
                            "Play notes outside an active take to capture them here",
                        )
                        .clicked()
                    {
                        let time = ui.input(|i| i.time);
                        self.run_command(Id::Capture, ui.ctx(), time);
                    }
                    if ui
                        .add(
                            Button::new("Ideas")
                                .small()
                                .kind(theme::Kind::Ghost)
                                .tooltip(
                                    Id::IdeaHistory
                                        .hint(ui.ctx(), "Hear and add earlier phrases you played"),
                                ),
                        )
                        .clicked()
                    {
                        self.toggle_ideas();
                    }

                    if let Some(t) = self.active_track_id().and_then(|id| self.project.track(id))
                        && t.accepts_clips()
                        && t.input_source == daw_core::TrackInputSource::Midi
                        && !targets.contains(&t.id)
                        && !self.is_recording()
                        && !self.recording.is_finalizing()
                    {
                        let id = t.id;
                        ui.menu_button(format!("Switch to {}", t.name), |ui| {
                            ui.label(
                                "This disarms other MIDI tracks. Audio arming stays unchanged.",
                            );
                            if ui.button("Arm and monitor this instrument").clicked() {
                                self.switch_keyboard_target(id);
                                ui.close();
                            }
                        });
                    }
                    theme::caption(ui, "Octave");
                    if ui
                        .add_enabled(
                            self.keys.base_octave > 1,
                            Button::icon(Icon::ChevronDown)
                                .small()
                                .tooltip(Id::OctaveDown.hint(ui.ctx(), "Octave down")),
                        )
                        .clicked()
                    {
                        self.keys.base_octave = (self.keys.base_octave - 1).clamp(1, 7);
                    }
                    theme::readout(
                        ui,
                        &format!(
                            "C{}–C{}",
                            self.keys.base_octave,
                            (self.keys.base_octave + 2).min(9)
                        ),
                        64.0,
                    );
                    if ui
                        .add_enabled(
                            self.keys.base_octave < 7,
                            Button::icon(Icon::ChevronUp)
                                .small()
                                .tooltip(Id::OctaveUp.hint(ui.ctx(), "Octave up")),
                        )
                        .clicked()
                    {
                        self.keys.base_octave = (self.keys.base_octave + 1).clamp(1, 7);
                    }
                });
                ui.add_space(4.0);
                self.draw_piano_keyboard(ui);
            });
        self.layout.show_keyboard_panel = show_keyboard_panel;
        if !show_keyboard_panel && self.keys.computer_keyboard_enabled {
            self.keys.computer_keyboard_enabled = false;
            self.release_all_live_inputs();
        }
    }

    /// Every shortcut, grouped by where it applies (Help ▸ Keyboard Shortcuts, F1).
    pub(super) fn draw_shortcuts_window(&mut self, ctx: &egui::Context) {
        if !self.layout.show_shortcuts {
            self.shortcuts.cancel();
            return;
        }
        use crate::commands::Group;
        let map = crate::shortcuts::Keymap::get(ctx);
        let rows = |group| {
            Id::ALL
                .iter()
                .filter_map(|id| {
                    let spec = id.spec();
                    (spec.group == group && !map.keys(*id).is_empty()).then(|| {
                        let keys = map
                            .keys(*id)
                            .iter()
                            .map(|key| crate::shortcuts::display(ctx, key))
                            .collect::<Vec<_>>()
                            .join(" / ");
                        (keys, map.reference_label(*id))
                    })
                })
                .collect::<Vec<_>>()
        };
        let mut arrange = rows(Group::Arrangement);
        arrange.extend([
            ("← / →".into(), "Previous / next clip"),
            ("↑ / ↓".into(), "Previous / next track"),
            ("Alt+← / →".into(), "Nudge clips"),
        ]);
        let mut computer = rows(Group::Computer);
        computer.insert(0, ("A W S E D…".into(), "Play notes (Computer Keys on)"));
        let groups = [
            ("General", rows(Group::General)),
            ("Arrangement", arrange),
            ("Editing (both editors)", rows(Group::Editing)),
            ("Piano Roll", rows(Group::Notes)),
            (
                "Mouse",
                vec![
                    ("Double-click lane".into(), "New MIDI clip"),
                    ("Shift+drag ruler".into(), "Draw a loop"),
                    ("Alt-click clip".into(), "Split at the mouse"),
                    ("Alt+drag grid".into(), "Draw a note with its length"),
                    ("Shift+drag velocity".into(), "Draw a velocity ramp"),
                    ("Alt+drag automation".into(), "Bend an automation segment"),
                    ("Alt-click S".into(), "Solo only this track"),
                    ("Alt-click M".into(), "Unmute every track"),
                    ("Double-click fader".into(), "Reset to 0 dB / center"),
                    ("Ctrl+wheel".into(), "Zoom time"),
                    ("Ctrl+Shift+wheel".into(), "Zoom pitch (piano roll)"),
                ],
            ),
            ("Computer keyboard", computer),
        ];
        let mut open = true;
        // Fixed-width window (clamped to the screen) with capped grid columns
        // and wrapping labels: the long zoom shortcut used to overflow the
        // 1/3-width General column and collide with the Arrangement column,
        // and the Computer-keyboard group could clip off the bottom.
        let window_width = (ctx.content_rect().width() - 48.0).clamp(360.0, 920.0);
        let window_height = (ctx.content_rect().height() - 80.0).max(300.0);
        let (count, columns) = if window_width >= 780.0 {
            (3, [0, 1, 1, 2, 2, 2])
        } else if window_width >= 540.0 {
            (2, [0, 1, 1, 0, 1, 0])
        } else {
            (1, [0; 6])
        };
        egui::Window::new("Keyboard Shortcuts")
            .id(crate::modal_focus::Window::Shortcuts.id())
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_size([window_width, window_height])
            .max_width(window_width)
            .max_height(window_height)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if ui
                        .selectable_label(!self.shortcuts.customize, "Reference")
                        .clicked()
                    {
                        self.shortcuts.customize = false;
                        self.shortcuts.cancel();
                    }
                    if ui
                        .selectable_label(self.shortcuts.customize, "Customize")
                        .clicked()
                    {
                        self.shortcuts.customize = true;
                    }
                });
                ui.separator();
                if self.shortcuts.customize {
                    self.draw_binding_editor(ui, window_height);
                    return;
                }
                egui::ScrollArea::vertical()
                    .max_height((window_height - 102.0).max(180.0))
                    .show(ui, |ui| {
                        ui.columns(count, |cols| {
                            for (index, (title, rows)) in groups.iter().enumerate() {
                                let ui = &mut cols[columns[index]];
                                ui.label(theme::heading(*title));
                                egui::Grid::new(("shortcuts", index))
                                    .num_columns(2)
                                    .spacing(egui::vec2(12.0, 5.0))
                                    .min_col_width(60.0)
                                    .max_col_width(135.0)
                                    .show(ui, |ui| {
                                        for (keys, action) in rows {
                                            ui.add(
                                                egui::Label::new(
                                                    egui::RichText::new(keys)
                                                        .monospace()
                                                        .size(12.0)
                                                        .color(theme::palette::TEXT),
                                                )
                                                .wrap(),
                                            );
                                            ui.add(
                                                egui::Label::new(
                                                    egui::RichText::new(*action)
                                                        .size(12.0)
                                                        .color(theme::palette::TEXT_MUTED),
                                                )
                                                .wrap(),
                                            );
                                            ui.end_row();
                                        }
                                    });
                                ui.add_space(10.0);
                            }
                        });
                    });
            });
        if !open {
            self.layout.show_shortcuts = false;
        }
    }
}

#[test]
fn switch_target_preserves_armed_audio() {
    let mut app = DawApp::new();
    app.project = crate::demo::Starter::Song.project();
    let audio = app.project.add_track("Mic").unwrap();
    let t = app.project.track_mut(audio).unwrap();
    t.input_source = daw_core::TrackInputSource::AudioMono(0);
    t.armed = true;
    let target = app.project.add_track("Keys 2").unwrap();
    app.switch_keyboard_target(target);
    assert_eq!(app.live_input_targets(), Some(vec![target]));
    assert!(app.project.track(audio).unwrap().armed);
}
