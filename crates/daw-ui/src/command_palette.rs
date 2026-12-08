use super::*;

#[derive(Default)]
pub(super) struct Palette {
    query: Option<String>,
    selected: usize,
}

impl Palette {
    pub fn open(&mut self) {
        self.query = Some(String::new());
        self.selected = 0;
    }
}

const COMMANDS: &[(&str, &str)] = &[
    ("Play / Pause", "Space"),
    ("Stop and rewind", ""),
    ("Record MIDI", ""),
    ("Toggle metronome", ""),
    ("Toggle master reverb", ""),
    ("Toggle master delay", ""),
    ("Release all notes", "Esc"),
    ("Add track", "Ctrl+T"),
    ("Duplicate track", "Ctrl+Shift+D"),
    ("Add reverb return", ""),
    ("Add delay return", ""),
    ("Create MIDI clip", ""),
    ("Add marker", "M"),
    ("Toggle volume automation", ""),
    ("Toggle ghost notes", ""),
    ("Open instrument parameters", ""),
    ("Open effect parameters", ""),
    ("Scan CLAP Plug-ins", ""),
    ("Open project", ""),
    ("Save project", "Ctrl+S"),
    ("Open demo", ""),
    ("Import audio", ""),
    ("Import MIDI", ""),
    ("Export WAV", ""),
    ("Export MIDI", ""),
    ("Undo", "Ctrl+Z"),
    ("Redo", "Ctrl+Shift+Z"),
    ("Show mixer", ""),
    ("Show arrangement", ""),
    ("Audio settings", ""),
    ("Keyboard shortcuts", "F1"),
];

impl DawApp {
    pub(super) fn draw_command_palette(&mut self, ctx: &egui::Context, time: f64) {
        if self.files.blocks_editor_keys() || self.show_audio_settings {
            return;
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::K)) {
            self.palette.open();
            self.release_all_live_inputs();
        }
        let Some(query) = self.palette.query.as_mut() else {
            return;
        };
        ctx.data_mut(|d| d.insert_temp(dialog_keyboard_id(), true));
        let mut chosen = None;
        let modal = egui::Modal::new(egui::Id::unique("command_palette")).show(ctx, |ui| {
            ui.set_width(360.0);
            ui.heading("Commands");
            let search = ui.add(egui::TextEdit::singleline(query).hint_text("Find a command"));
            search.request_focus();
            if search.changed() {
                self.palette.selected = 0;
            }
            let matches: Vec<_> = COMMANDS
                .iter()
                .filter(|(label, _)| {
                    let name = label.to_lowercase();
                    let mut chars = name.chars();
                    query
                        .to_lowercase()
                        .chars()
                        .all(|wanted| chars.any(|c| c == wanted))
                })
                .collect();
            if matches.is_empty() {
                ui.label("No matching commands");
                return;
            }
            let selected = &mut self.palette.selected;
            if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown)) {
                *selected = (*selected + 1).min(matches.len() - 1);
            }
            if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp)) {
                *selected = selected.saturating_sub(1);
            }
            if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                chosen = Some(matches[*selected].0);
            }
            egui::ScrollArea::vertical()
                .max_height(320.0)
                .show(ui, |ui| {
                    for (idx, &&(label, keys)) in matches.iter().enumerate() {
                        let response = ui.add(
                            egui::Button::new(label)
                                .shortcut_text(keys)
                                .selected(idx == *selected),
                        );
                        if response.clicked() {
                            chosen = Some(label);
                        }
                        if idx == *selected {
                            response.scroll_to_me(None);
                        }
                    }
                });
        });
        if chosen.is_some() || modal.should_close() {
            self.palette.query = None;
            ctx.memory_mut(|m| m.stop_text_input());
        }
        let Some(action) = chosen else { return };
        let track = self.active_track_id();
        match action {
            "Play / Pause" => self.toggle_play_or_finish_recording(time),
            "Stop and rewind" => {
                let before = self.project.clone();
                if self.finish_recording(time, true) {
                    self.history.record_snapshot(&before);
                    self.update_dirty_state();
                }
                self.transport.stop_and_rewind(
                    &mut self.project.transport,
                    self.channels.as_mut().map(|ch| &mut ch.cmd_tx),
                );
            }
            "Record MIDI" => {
                if self.recording.session.is_some() {
                    let before = self.project.clone();
                    if self.finish_recording(time, true) {
                        self.history.record_snapshot(&before);
                        self.update_dirty_state();
                    }
                } else {
                    self.start_recording(time);
                }
            }
            "Release all notes" => self.panic_all_notes(),
            "Scan CLAP Plug-ins" => {
                if self.clap.scan_rx.is_none() {
                    let (tx, rx) = std::sync::mpsc::channel();
                    self.clap.scan_rx = Some(rx);
                    std::thread::spawn(move || {
                        let _ = tx.send(crate::plugin_worker::scan());
                    });
                    self.set_status("Scanning CLAP plug-ins…", false, time);
                }
            }
            "Toggle metronome" => {
                self.metronome_enabled = !self.metronome_enabled;
                self.send_metronome_params();
            }
            "Toggle master reverb" | "Toggle master delay" => {
                let before = self.project.clone();
                if action == "Toggle master reverb" {
                    let reverb = &mut self.project.master_reverb;
                    reverb.enabled = !reverb.enabled;
                    self.send_command(Command::SetMasterReverb(self.project.master_reverb));
                } else {
                    let delay = &mut self.project.master_delay;
                    delay.enabled = !delay.enabled;
                    self.send_command(Command::SetMasterDelay(self.project.master_delay));
                }
                self.history.record_snapshot(&before);
                self.update_dirty_state();
            }
            "Add reverb return" | "Add delay return" => {
                let before = self.project.clone();
                self.add_return(action == "Add delay return", time);
                if self.project != before {
                    self.history.record_snapshot(&before);
                    self.update_dirty_state();
                }
            }
            "Add track"
            | "Duplicate track"
            | "Add marker"
            | "Create MIDI clip"
            | "Toggle volume automation" => {
                let before = self.project.clone();
                match action {
                    "Duplicate track" => {
                        if let Some(id) = track {
                            self.duplicate_track(id, time);
                        }
                    }
                    "Add track" if self.project.tracks.len() < daw_core::MAX_TRACKS => {
                        let (id, _) = append_track(&mut self.project);
                        self.selected_track_id = Some(id);
                    }
                    "Create MIDI clip" => {
                        if let Some(id) = track {
                            let length = self.project.transport.time_signature.ticks_per_bar();
                            self.selected_clip = self
                                .project
                                .add_clip(id, "MIDI clip", self.transport.playhead_tick, length)
                                .map(SelectedClip::Midi);
                            self.bottom_tab = BottomTab::PianoRoll;
                            self.editor_focus = EditorFocus::PianoRoll;
                        }
                    }
                    "Add marker" => {
                        self.project.add_marker(self.transport.playhead_tick);
                    }
                    "Toggle volume automation" => {
                        let toggled = self.active_track_mut().map(|track| {
                            track.volume_automation.enabled = !track.volume_automation.enabled;
                            (track.id, track.volume_automation.enabled)
                        });
                        if let Some((track_id, true)) = toggled {
                            let lanes = self.timeline.automation_lanes.entry(track_id).or_default();
                            if !lanes.contains(&crate::timeline::AutoParam::Volume) {
                                lanes.push(crate::timeline::AutoParam::Volume);
                            }
                        }
                    }
                    _ => {}
                }
                if self.project != before {
                    self.history.record_snapshot(&before);
                    self.sync_project_to_engine(false, None);
                    self.update_dirty_state();
                }
            }
            "Open instrument parameters" | "Open effect parameters" => {
                if let Some(id) = track {
                    self.clap.editor_slot = Some((
                        id,
                        if action == "Open instrument parameters" {
                            ClapPluginRole::Instrument
                        } else {
                            ClapPluginRole::Effect(0)
                        },
                    ));
                }
            }
            "Toggle ghost notes" => self.piano_roll.show_ghosts = !self.piano_roll.show_ghosts,
            "Open project" => self.files.picker = Some(FilePicker::OpenProject),
            "Save project" => self.save_project_or_pick(false, time),
            "Open demo" => self.request_project_action(ProjectAction::Demo, time),
            "Import audio" => self.files.picker = Some(FilePicker::ImportAudio),
            "Import MIDI" => self.files.picker = Some(FilePicker::ImportMidi),
            "Export MIDI" => self.files.picker = Some(FilePicker::ExportMidi),
            "Export WAV" => self.files.export.open = true,
            "Undo" => self.perform_undo(time),
            "Redo" => self.perform_redo(time),
            "Show mixer" => self.bottom_tab = BottomTab::Mixer,
            "Show arrangement" => self.bottom_tab = BottomTab::PianoRoll,
            "Audio settings" => self.show_audio_settings = true,
            "Keyboard shortcuts" => self.show_shortcuts = true,
            _ => {}
        }
    }
}
