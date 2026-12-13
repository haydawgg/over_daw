use super::*;

#[derive(Default)]
pub(super) struct Palette {
    query: Option<String>,
    selected: usize,
    pub(super) edit: Option<(EditorFocus, CommandId)>,
}

impl Palette {
    pub fn is_open(&self) -> bool {
        self.query.is_some()
    }

    pub fn open(&mut self) {
        self.query = Some(String::new());
        self.selected = 0;
    }
}

impl DawApp {
    pub(super) fn draw_command_palette(&mut self, ctx: &egui::Context, time: f64) {
        if self.palette.query.is_none() {
            return;
        }
        let entries = self.palette_entries(ctx);
        let mut chosen = None;
        let modal = egui::Modal::new(egui::Id::unique("command_palette")).show(ctx, |ui| {
            ui.set_width(360.0);
            ui.heading("Commands");
            let query = self.palette.query.as_mut().expect("palette is open");
            let search = ui.add(
                egui::TextEdit::singleline(query)
                    .desired_width(f32::INFINITY)
                    .hint_text("Find a command"),
            );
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
            let previous = *selected;
            if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown))
                && let Some(next) = (*selected + 1..matches.len()).find(|&i| matches[i].enabled)
            {
                *selected = next;
            }
            if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp))
                && let Some(prev) = (0..*selected).rev().find(|&i| matches[i].enabled)
            {
                *selected = prev;
            }
            // Leave wheel scrolling alone until keyboard navigation resumes.
            let reveal = search.changed() || search.gained_focus() || previous != *selected;
            if matches[*selected].enabled && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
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
                                let resp = ui.add_enabled(
                                    entry.enabled,
                                    egui::Button::new(&entry.label)
                                        .truncate()
                                        .selected(idx == *selected),
                                );
                                if !entry.shortcut.is_empty() {
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            crate::theme::keycap(ui, &entry.shortcut);
                                        },
                                    );
                                }
                                resp
                            })
                            .inner;
                        if response.clicked() {
                            chosen = Some(entry.action.clone());
                        }
                        if reveal && idx == *selected {
                            response.scroll_to_me(None);
                        }
                    }
                });
        });
        if chosen.is_some()
            || self
                .focus
                .modal_should_close(&modal, crate::modal_focus::Modal::Palette)
        {
            self.palette.query = None;
            ctx.memory_mut(|m| m.stop_text_input());
        }
        let Some(action) = chosen else { return };
        let track = self.active_track_id();
        match action {
            PaletteAction::Command(id) => self.run_command(id, ctx, time),
            PaletteAction::Recent(path) => {
                self.request_project_action(ProjectAction::Open(path), time)
            }
            PaletteAction::History(steps) => self.jump_history(steps, time),
            PaletteAction::SelectTrack(id) => {
                if self.selected_track_id != Some(id) {
                    self.selected_track_id = Some(id);
                    self.selected_clip = first_selected_clip(&self.project, Some(id));
                }
                self.focus.editor = EditorFocus::Timeline;
            }
            PaletteAction::JumpMarker(tick) => {
                if self.recording.session.is_none() {
                    let cmd_tx = self
                        .audio
                        .engine
                        .as_mut()
                        .map(|channels| &mut channels.cmd_tx);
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
    /// A built-in command, independent of its display label.
    Command(CommandId),
    Recent(PathBuf),
    History(isize),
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
    shortcut: String,
    enabled: bool,
    action: PaletteAction,
}

impl PaletteEntry {
    fn history(label: &str, steps: isize) -> Self {
        let direction = if steps < 0 { "Undo to" } else { "Redo to" };
        Self {
            label: format!("{direction}: {label}"),
            badge: "HIST",
            shortcut: String::new(),
            enabled: true,
            action: PaletteAction::History(steps),
        }
    }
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
    fn palette_entries(&self, ctx: &egui::Context) -> Vec<PaletteEntry> {
        let mut entries: Vec<PaletteEntry> = CommandId::ALL
            .iter()
            .map(|&id| PaletteEntry {
                label: id.spec().label.to_owned(),
                badge: "CMD",
                shortcut: id.shortcut(ctx),
                enabled: self.command_enabled(id, ctx),
                action: PaletteAction::Command(id),
            })
            .collect();
        for path in &self.doc.recent {
            entries.push(PaletteEntry {
                label: format!("Open recent: {}", path.display()),
                badge: "FILE",
                shortcut: String::new(),
                enabled: true,
                action: PaletteAction::Recent(path.clone()),
            });
        }
        let undo = self.undo.history.undo_labels(&self.project);
        for (age, label) in undo.iter().rev().take(40).enumerate().skip(1) {
            entries.push(PaletteEntry::history(label, -(age as isize)));
        }
        if !undo.is_empty() {
            entries.push(PaletteEntry::history(
                "Start of history",
                -(undo.len() as isize),
            ));
        }
        for (index, label) in self
            .undo
            .history
            .redo_labels(&self.project)
            .iter()
            .take(40)
            .enumerate()
        {
            entries.push(PaletteEntry::history(label, index as isize + 1));
        }
        for track in &self.project.tracks {
            entries.push(PaletteEntry {
                label: format!("Track: {}", track.name),
                badge: "TRK",
                shortcut: String::new(),
                enabled: true,
                action: PaletteAction::SelectTrack(track.id),
            });
        }
        let meter = self.project.signature_map();
        for marker in &self.project.markers {
            entries.push(PaletteEntry {
                label: format!("Marker: {} ({})", marker.name, meter.position(marker.tick)),
                badge: "MRK",
                shortcut: String::new(),
                enabled: self.recording.session.is_none(),
                action: PaletteAction::JumpMarker(marker.tick),
            });
        }
        let track = self.active_track_id().and_then(|id| self.project.track(id));
        for (index, plugin) in self.clap.discovered.iter().enumerate() {
            if plugin.is_instrument {
                entries.push(PaletteEntry {
                    label: format!("Insert instrument: {}", plugin.name),
                    badge: "INST",
                    shortcut: String::new(),
                    enabled: track.is_some_and(|t| t.accepts_clips()),
                    action: PaletteAction::AddPlugin(index, true),
                });
            }
            if plugin.is_effect {
                entries.push(PaletteEntry {
                    label: format!("Insert effect: {}", plugin.name),
                    badge: "FX",
                    shortcut: String::new(),
                    enabled: track.is_some_and(|t| {
                        !t.is_frozen() && t.clap_effects.len() < daw_core::MAX_TRACK_EFFECTS
                    }),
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

    #[test]
    fn palette_lists_every_command_once_with_its_current_state() {
        let app = DawApp::new();
        let ctx = egui::Context::default();
        let entries = app.palette_entries(&ctx);
        // A short query must never put track deletion ahead of selection deletion,
        // even if there is no selection.
        assert_eq!(
            rank_palette_entries(&entries, "delete")[0].action,
            PaletteAction::Command(CommandId::Delete)
        );
        for &id in CommandId::ALL {
            let mut rows = entries
                .iter()
                .filter(|e| e.action == PaletteAction::Command(id));
            let row = rows.next().unwrap();
            assert!(rows.next().is_none(), "{id:?}");
            assert_eq!(row.label, id.spec().label);
            assert_eq!(row.shortcut, id.shortcut(&ctx));
            assert_eq!(row.enabled, app.command_enabled(id, &ctx));
        }
    }

    fn entry(label: &str, badge: &'static str) -> PaletteEntry {
        PaletteEntry {
            label: label.to_owned(),
            badge,
            shortcut: String::new(),
            enabled: true,
            action: PaletteAction::Command(CommandId::Play),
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
        let entries = app.palette_entries(&egui::Context::default());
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
