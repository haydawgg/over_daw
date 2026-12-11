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
    ("Capture Recent MIDI", ""),
    ("Toggle metronome", ""),
    ("Add master reverb", ""),
    ("Add master delay", ""),
    ("Release all notes", "Esc"),
    ("Add track", "Ctrl+T"),
    ("Duplicate track", "Ctrl+Shift+D"),
    ("Add reverb return", ""),
    ("Add delay return", ""),
    ("Add group bus", ""),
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
    ("Export Audio", ""),
    ("Export stems", ""),
    ("Export MIDI", ""),
    ("Undo", "Ctrl+Z"),
    ("Redo", "Ctrl+Shift+Z"),
    ("Show mixer", ""),
    ("Show arrangement", ""),
    ("Audio settings", ""),
    ("Keyboard shortcuts", "F1"),
    ("Toggle sample browser", ""),
    ("Collect all media…", ""),
    ("Import Audio / YouTube to MIDI…", ""),
    ("Freeze / Unfreeze track", ""),
    ("Bounce track to audio", ""),
    ("Toggle devices / piano roll", "Shift+Tab"),
    ("Toggle track inspector", ""),
    ("Toggle tempo lane", ""),
    ("Toggle chromatic tuner", ""),
    ("Toggle MIDI learn mode", ""),
    ("Toggle piano keyboard", ""),
    ("Slice audio clip to sampler", ""),
    ("Workspace: Arrange", "F2"),
    ("Workspace: Edit", "F3"),
    ("Workspace: Mix", "F4"),
    ("Workspace: Focus", "F5"),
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
        if self.palette.query.is_none() {
            return;
        }
        ctx.data_mut(|d| d.insert_temp(dialog_keyboard_id(), true));
        let entries = self.palette_entries();
        let mut chosen = None;
        let modal = egui::Modal::new(egui::Id::unique("command_palette")).show(ctx, |ui| {
            ui.set_width(360.0);
            ui.heading("Commands");
            let query = self.palette.query.as_mut().expect("palette is open");
            let search = ui.add(egui::TextEdit::singleline(query).hint_text("Find a command"));
            search.request_focus();
            if search.changed() {
                self.palette.selected = 0;
            }
            let matches = rank_palette_entries(&entries, query);
            if matches.is_empty() {
                ui.label("No matching commands");
                return;
            }
            let selected = &mut self.palette.selected;
            *selected = (*selected).min(matches.len() - 1);
            if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown)) {
                *selected = (*selected + 1).min(matches.len() - 1);
            }
            if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp)) {
                *selected = selected.saturating_sub(1);
            }
            if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                chosen = Some(matches[*selected].action.clone());
            }
            egui::ScrollArea::vertical()
                .max_height(320.0)
                .show(ui, |ui| {
                    for (idx, entry) in matches.iter().enumerate() {
                        let response = ui
                            .horizontal(|ui| {
                                crate::theme::badge(
                                    ui,
                                    entry.badge,
                                    palette_badge_color(entry.badge),
                                );
                                let resp = ui.add(
                                    egui::Button::new(&entry.label).selected(idx == *selected),
                                );
                                if !entry.shortcut.is_empty() {
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            crate::theme::keycap(ui, entry.shortcut);
                                        },
                                    );
                                }
                                resp
                            })
                            .inner;
                        if response.clicked() {
                            chosen = Some(entry.action.clone());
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
            PaletteAction::Command(action) => match action {
                "Play / Pause" => self.toggle_play_or_finish_recording(time),
                "Stop and rewind" => {
                    self.finish_recording_as_edit(time);
                    self.transport.stop_and_rewind(
                        &mut self.project.transport,
                        self.channels.as_mut().map(|ch| &mut ch.cmd_tx),
                    );
                }
                "Record MIDI" => {
                    if self.recording.session.is_some() {
                        self.finish_recording_as_edit(time);
                    } else {
                        self.start_recording(time);
                    }
                }
                "Capture Recent MIDI" => self.capture_retrospective_midi(time),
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
                "Add master reverb" | "Add master delay" => {
                    let reverb = action == "Add master reverb";
                    let (plugin_id, name) = if reverb {
                        (daw_core::BUILTIN_REVERB_ID, "OverDAW Reverb")
                    } else {
                        (daw_core::BUILTIN_DELAY_ID, "OverDAW Delay")
                    };
                    if self.project.master_effects.len() < daw_core::MAX_TRACK_EFFECTS {
                        self.edit(crate::edit::Sync::PLUGINS, |app| {
                            app.project.master_effects.push(daw_core::ClapPluginConfig {
                                bundle_path: daw_core::BUILTIN_CLAP_BUNDLE.to_owned(),
                                plugin_id: plugin_id.to_owned(),
                                plugin_name: name.to_owned(),
                                ..Default::default()
                            });
                        });
                        self.set_status(format!("Added {name} to the master bus"), false, time);
                    } else {
                        self.set_status("The master rack is full", true, time);
                    }
                }
                "Add reverb return" | "Add delay return" => {
                    let before = self.project.clone();
                    self.add_return(action == "Add delay return", time);
                    self.commit_edit(&before, crate::edit::Sync::NONE);
                }
                "Add track"
                | "Duplicate track"
                | "Add marker"
                | "Add group bus"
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
                        "Add group bus" => {
                            self.add_group(time);
                        }
                        "Toggle volume automation" => {
                            let toggled = self.active_track_mut().map(|track| {
                                track.volume_automation.enabled = !track.volume_automation.enabled;
                                (track.id, track.volume_automation.enabled)
                            });
                            if let Some((track_id, true)) = toggled {
                                let lanes =
                                    self.timeline.automation_lanes.entry(track_id).or_default();
                                if !lanes.contains(&crate::timeline::AutoParam::Volume) {
                                    lanes.push(crate::timeline::AutoParam::Volume);
                                }
                            }
                        }
                        _ => {}
                    }
                    self.commit_edit(&before, crate::edit::Sync::TRACKS);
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
                "Export Audio" => {
                    if !self.files.export.is_running() {
                        if self.files.export.mode != crate::project_files::ExportMode::MasterMix {
                            // Switching modes invalidates the old destination/state.
                            self.files.export.destination = None;
                            self.files.export.state = crate::project_files::ExportState::Idle;
                        }
                        self.files.export.mode = crate::project_files::ExportMode::MasterMix;
                    }
                    self.files.export.open = true;
                }
                "Export stems" => {
                    if !self.files.export.is_running() {
                        if self.files.export.mode != crate::project_files::ExportMode::Stems {
                            // Switching modes invalidates the old destination/state.
                            self.files.export.destination = None;
                            self.files.export.state = crate::project_files::ExportState::Idle;
                        }
                        self.files.export.mode = crate::project_files::ExportMode::Stems;
                    }
                    self.files.export.open = true;
                }
                "Undo" => self.perform_undo(time),
                "Redo" => self.perform_redo(time),
                "Show mixer" => self.bottom_tab = BottomTab::Mixer,
                "Show arrangement" => self.bottom_tab = BottomTab::PianoRoll,
                "Audio settings" => self.show_audio_settings = true,
                "Keyboard shortcuts" => self.show_shortcuts = true,
                "Toggle sample browser" => {
                    let open = !self.samples.open;
                    self.set_sample_browser_open(open);
                }
                "Collect all media…" => self.collect_all_media(time),
                "Import Audio / YouTube to MIDI…" => {
                    self.audio_to_midi.open = true;
                }
                "Freeze / Unfreeze track" => {
                    if let Some(id) = track {
                        let state = self.project.track(id).map(|t| {
                            (
                                t.is_frozen(),
                                !t.clips.is_empty() || !t.audio_clips.is_empty(),
                                t.is_return() || t.is_group(),
                            )
                        });
                        match state {
                            Some((true, _, false)) => {
                                let _ = self.request_track_render(
                                    crate::track_render::TrackRenderAction::Unfreeze(id),
                                    time,
                                );
                            }
                            Some((false, true, false)) => {
                                let _ = self.request_track_render(
                                    crate::track_render::TrackRenderAction::Render(
                                        id,
                                        crate::track_render::TrackRenderMode::Freeze,
                                    ),
                                    time,
                                );
                            }
                            Some(_) => {
                                self.set_status("Nothing to freeze on this track", true, time)
                            }
                            None => self.set_status("Select a track first", true, time),
                        }
                    } else {
                        self.set_status("Select a track first", true, time);
                    }
                }
                "Bounce track to audio" => {
                    if let Some(id) = track {
                        let bouncible = self.project.track(id).is_some_and(|t| {
                            (!t.clips.is_empty() || !t.audio_clips.is_empty())
                                && !t.is_return()
                                && !t.is_group()
                                && self.project.tracks.len() < daw_core::MAX_TRACKS
                        });
                        if bouncible {
                            let _ = self.request_track_render(
                                crate::track_render::TrackRenderAction::Render(
                                    id,
                                    crate::track_render::TrackRenderMode::Bounce,
                                ),
                                time,
                            );
                        } else {
                            self.set_status("Nothing to bounce on this track", true, time);
                        }
                    } else {
                        self.set_status("Select a track first", true, time);
                    }
                }
                "Toggle devices / piano roll" => {
                    self.bottom_tab = match self.bottom_tab {
                        BottomTab::Devices => BottomTab::PianoRoll,
                        _ => BottomTab::Devices,
                    };
                }
                "Toggle track inspector" => {
                    self.show_synth_panel = !self.show_synth_panel;
                }
                "Toggle tempo lane" => {
                    self.timeline.tempo_lane.visible = !self.timeline.tempo_lane.visible;
                }
                "Toggle chromatic tuner" => {
                    self.tuner.enabled = !self.tuner.enabled;
                }
                "Toggle MIDI learn mode" => {
                    self.midi_learn_mode = !self.midi_learn_mode;
                    if !self.midi_learn_mode {
                        self.midi_learn_target = None;
                    }
                }
                "Toggle piano keyboard" => {
                    self.show_keyboard_panel = !self.show_keyboard_panel;
                }
                "Workspace: Arrange" | "Workspace: Edit" | "Workspace: Mix"
                | "Workspace: Focus" => {
                    let preset = match action {
                        "Workspace: Arrange" => crate::workspace_layout::WorkspacePreset::Arrange,
                        "Workspace: Edit" => crate::workspace_layout::WorkspacePreset::Edit,
                        "Workspace: Mix" => crate::workspace_layout::WorkspacePreset::Mix,
                        _ => crate::workspace_layout::WorkspacePreset::Focus,
                    };
                    let content_height = ctx.input(|i| i.content_rect().height());
                    self.apply_workspace_preset(preset, content_height, time);
                }
                "Slice audio clip to sampler" => {
                    if let (Some(tid), Some(SelectedClip::Audio(ac_id))) =
                        (self.selected_track_id, self.selected_clip)
                    {
                        self.slice_clip_to_sampler(tid, ac_id, time);
                    } else {
                        self.set_status("Select an audio clip first", true, time);
                    }
                }
                _ => {}
            },
            PaletteAction::SelectTrack(id) => {
                self.selected_track_id = Some(id);
                self.editor_focus = EditorFocus::Timeline;
            }
            PaletteAction::JumpMarker(tick) => {
                if self.recording.session.is_none() {
                    let cmd_tx = self.channels.as_mut().map(|channels| &mut channels.cmd_tx);
                    self.transport
                        .issue_seek_tick(tick, &mut self.project.transport, cmd_tx);
                }
            }
            PaletteAction::AddPlugin(index, instrument) => {
                let Some(plugin) = self.clap.discovered.get(index).cloned() else {
                    return;
                };
                let Some(track_id) = track else {
                    self.set_status("Select a track first", true, time);
                    return;
                };
                let config = daw_core::ClapPluginConfig {
                    bundle_path: plugin.path.to_string_lossy().into_owned(),
                    plugin_id: plugin.id.clone(),
                    plugin_name: plugin.name.clone(),
                    ..daw_core::ClapPluginConfig::default()
                };
                let before = self.project.clone();
                let mut mounted = false;
                if let Some(track) = self.project.track_mut(track_id) {
                    if instrument {
                        // Instruments mount only on clip-accepting tracks;
                        // mounting over an existing instrument replaces it
                        // cleanly (its slot-0 automation lanes go with it).
                        if track.accepts_clips() {
                            // A new instance (uid 0): normalizing drops the
                            // old instrument's lanes, targets and mappings.
                            track.clap_instrument = Some(config);
                            mounted = true;
                        }
                    } else if !track.is_frozen()
                        && track.clap_effects.len() < daw_core::MAX_TRACK_EFFECTS
                    {
                        track.clap_effects.push(config);
                        mounted = true;
                    }
                }
                if mounted {
                    self.project.normalize_plugin_refs();
                    let track_label = self
                        .project
                        .track(track_id)
                        .map_or_else(String::new, |track| track.name.clone());
                    self.commit_edit(&before, crate::edit::Sync::PLUGINS);
                    self.set_status(
                        format!("Added {} to {track_label}", plugin.name),
                        false,
                        time,
                    );
                } else {
                    self.set_status(
                        format!(
                            "No free {} slot on the selected track",
                            if instrument { "instrument" } else { "effect" }
                        ),
                        true,
                        time,
                    );
                }
            }
        }
    }
}

/// What choosing a palette entry does.
#[derive(Debug, Clone, PartialEq)]
enum PaletteAction {
    /// A built-in command, dispatched by its static label.
    Command(&'static str),
    /// Select the track with this id.
    SelectTrack(u64),
    /// Move the playhead to this marker tick.
    JumpMarker(u64),
    /// Mount `discovered[index]` (as instrument or effect) on the active track.
    AddPlugin(usize, bool),
}

/// One searchable palette row: a command, track, marker, or plug-in.
#[derive(Debug, Clone)]
struct PaletteEntry {
    label: String,
    /// Category badge: `CMD`, `TRK`, `MRK`, `FX`, or `INST`.
    badge: &'static str,
    shortcut: &'static str,
    action: PaletteAction,
}

fn palette_badge_color(badge: &str) -> egui::Color32 {
    match badge {
        "TRK" => crate::theme::role::PLAY,
        "MRK" => crate::theme::role::MARKER,
        "FX" => crate::theme::role::AUTO_PARAM,
        "INST" => crate::theme::role::PLAYHEAD,
        _ => crate::theme::role::ACCENT,
    }
}

/// Match tier for `query` against `label` (lower is better, `None` no match):
/// 0 = label prefix, 1 = word prefix, 2 = subsequence (or empty query).
fn palette_score(label: &str, query: &str) -> Option<u32> {
    let label = label.to_lowercase();
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return Some(2);
    }
    if label.starts_with(&query) {
        return Some(0);
    }
    if label
        .split_whitespace()
        .any(|word| word.starts_with(&query))
    {
        return Some(1);
    }
    let mut chars = label.chars();
    if query.chars().all(|wanted| chars.any(|c| c == wanted)) {
        return Some(2);
    }
    None
}

/// Entries matching `query`, best tier first, stable within a tier.
fn rank_palette_entries<'a>(entries: &'a [PaletteEntry], query: &str) -> Vec<&'a PaletteEntry> {
    let mut scored: Vec<(u32, usize, &PaletteEntry)> = entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            palette_score(&entry.label, query).map(|score| (score, index, entry))
        })
        .collect();
    scored.sort_by_key(|(score, index, _)| (*score, *index));
    scored.into_iter().map(|(_, _, entry)| entry).collect()
}

impl DawApp {
    /// Every palette entry for the current project: static commands, tracks,
    /// markers, and discovered plug-ins.
    fn palette_entries(&self) -> Vec<PaletteEntry> {
        let mut entries: Vec<PaletteEntry> = COMMANDS
            .iter()
            .map(|(label, keys)| PaletteEntry {
                label: (*label).to_owned(),
                badge: "CMD",
                shortcut: keys,
                action: PaletteAction::Command(label),
            })
            .collect();
        for track in &self.project.tracks {
            entries.push(PaletteEntry {
                label: format!("Track: {}", track.name),
                badge: "TRK",
                shortcut: "",
                action: PaletteAction::SelectTrack(track.id),
            });
        }
        let signature = self.project.transport.time_signature;
        for marker in &self.project.markers {
            entries.push(PaletteEntry {
                label: format!(
                    "Marker: {} ({})",
                    marker.name,
                    daw_core::tick_to_musical_position(marker.tick, signature)
                ),
                badge: "MRK",
                shortcut: "",
                action: PaletteAction::JumpMarker(marker.tick),
            });
        }
        for (index, plugin) in self.clap.discovered.iter().enumerate() {
            if plugin.is_instrument {
                entries.push(PaletteEntry {
                    label: format!("Insert instrument: {}", plugin.name),
                    badge: "INST",
                    shortcut: "",
                    action: PaletteAction::AddPlugin(index, true),
                });
            }
            if plugin.is_effect {
                entries.push(PaletteEntry {
                    label: format!("Insert effect: {}", plugin.name),
                    badge: "FX",
                    shortcut: "",
                    action: PaletteAction::AddPlugin(index, false),
                });
            }
        }
        entries
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(label: &str, badge: &'static str) -> PaletteEntry {
        PaletteEntry {
            label: label.to_owned(),
            badge,
            shortcut: "",
            action: PaletteAction::Command("Play / Pause"),
        }
    }

    #[test]
    fn prefix_matches_rank_above_word_and_subsequence_matches() {
        let entries = vec![
            entry("Toggle master reverb", "CMD"),
            entry("Reverb plate", "CMD"),
            entry("Prepare a verse", "CMD"),
            entry("Play", "CMD"),
        ];
        let ranked: Vec<&str> = rank_palette_entries(&entries, "rev")
            .iter()
            .map(|entry| entry.label.as_str())
            .collect();
        assert_eq!(
            ranked,
            vec!["Reverb plate", "Toggle master reverb", "Prepare a verse"]
        );
        // Empty query keeps declaration order and matches everything.
        let all: Vec<&str> = rank_palette_entries(&entries, "")
            .iter()
            .map(|entry| entry.label.as_str())
            .collect();
        assert_eq!(all.len(), 4);
        assert_eq!(all[0], "Toggle master reverb");
    }

    #[test]
    fn entries_include_tracks_markers_and_plugins() {
        let mut app = DawApp::new();
        app.project = daw_core::Project::demo_4bar();
        app.project.add_marker(960);
        let entries = app.palette_entries();
        assert!(
            entries
                .iter()
                .any(|entry| { entry.badge == "TRK" && entry.label.starts_with("Track: ") })
        );
        assert!(entries.iter().any(|entry| {
            entry.badge == "MRK" && matches!(entry.action, PaletteAction::JumpMarker(960))
        }));
        assert!(entries.iter().any(|entry| entry.badge == "FX"));
        assert!(entries.iter().any(|entry| entry.badge == "INST"));
        // Typing a track name finds it ahead of command noise.
        let first = &app.project.tracks[0];
        let ranked = rank_palette_entries(&entries, &first.name.to_lowercase());
        assert!(matches!(
            ranked.first().map(|entry| &entry.action),
            Some(PaletteAction::SelectTrack(id)) if *id == first.id
        ));
    }
}
