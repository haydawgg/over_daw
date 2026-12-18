use super::*;

#[derive(Default)]
pub(super) struct Palette {
    query: Option<String>,
    selected: usize,
    scope: Scope,
    last_space: egui::Vec2,
    pub(super) edit: Option<(EditorFocus, CommandId)>,
}

impl Palette {
    pub fn is_open(&self) -> bool {
        self.query.is_some()
    }

    pub(super) fn open_tracks(&mut self) {
        self.open();
        self.scope = Scope::Tracks;
    }

    pub fn open(&mut self) {
        self.query = Some(String::new());
        self.selected = 0;
        self.scope = Scope::All;
        self.last_space = egui::Vec2::ZERO;
    }
}

const ROW_HEIGHT: f32 = 30.;
const GAP: f32 = 6.;

#[derive(Clone, Copy, Default, PartialEq)]
enum Scope {
    #[default]
    All,
    Commands,
    Tracks,
    Markers,
    Plugins,
    Recent,
    History,
}

impl Scope {
    const FILTERS: [(Self, &'static str); 7] = [
        (Self::All, "All"),
        (Self::Commands, "Commands"),
        (Self::Tracks, "Tracks"),
        (Self::Markers, "Markers"),
        (Self::Plugins, "Plug-ins"),
        (Self::Recent, "Recent"),
        (Self::History, "History"),
    ];

    fn includes(self, entry: &PaletteEntry) -> bool {
        match self {
            Self::All => true,
            Self::Commands => matches!(entry.action, PaletteAction::Command(_)),
            Self::Tracks => matches!(entry.action, PaletteAction::SelectTrack(_)),
            Self::Markers => matches!(entry.action, PaletteAction::JumpMarker(_)),
            Self::Plugins => matches!(entry.action, PaletteAction::AddPlugin(..)),
            Self::Recent => matches!(entry.action, PaletteAction::Recent(_)),
            Self::History => matches!(entry.action, PaletteAction::History(_)),
        }
    }

    /// Use the same list, order and keyboard controls even when the entire
    /// segmented control no longer fits the zoomed window.
    fn show(&mut self, ui: &mut egui::Ui) {
        use crate::theme::{self, Size};
        let options = Self::FILTERS;
        let index = options.iter().position(|(scope, _)| scope == self).unwrap();
        let next = options[(index + 1) % options.len()].0;
        if ui.input_mut(|i| i.consume_key(egui::Modifiers::SHIFT, egui::Key::Tab)) {
            *self = options[(index + options.len() - 1) % options.len()].0;
        } else if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Tab)) {
            *self = next;
        }
        let width = theme::segmented_width(ui, &options.map(|(_, name)| name), Size::Small);
        ui.horizontal(|ui| {
            if width <= ui.available_width() {
                theme::segmented(ui, "scope", self, &options, Size::Small);
            } else {
                let label = options.iter().find(|(scope, _)| scope == self).unwrap().1;
                if ui
                    .add(
                        theme::Button::new(format!("Filter: {label}"))
                            .small()
                            .tooltip("Cycle filters with Tab or Shift+Tab"),
                    )
                    .clicked()
                {
                    *self = next;
                }
            }
            for key in ["Tab", "Esc"] {
                if ui.available_width() >= 36. {
                    theme::keycap(ui, key);
                }
            }
        });
    }
}

impl DawApp {
    pub(super) fn draw_command_palette(&mut self, ctx: &egui::Context, time: f64) {
        if self.palette.query.is_none() {
            return;
        }
        let mut entries = self.palette_entries(ctx);
        let mut chosen = None;
        let id = egui::Id::unique("command_palette");
        // Anchor independently of result count, including after a live zoom.
        let view = ctx.content_rect();
        let top = ((view.height() - 520.) * 0.4).clamp(8., 88.);
        let frame = crate::theme::dialog_frame().inner_margin(egui::Margin::same(10));
        let space = view.size() - frame.total_margin().sum() - egui::vec2(16., top + 8.);
        let modal = egui::Modal::new(id)
            .area(
                egui::Modal::default_area(id)
                    .constrain_to(view)
                    .anchor(egui::Align2::CENTER_TOP, [0.0, top]),
            )
            .frame(frame)
            .show(ctx, |ui| {
                use crate::theme::{self, palette};
                let width = space.x.clamp(144., PALETTE_WIDTH);
                ui.set_width(width);
                ui.spacing_mut().item_spacing.y = GAP;
                let query = self.palette.query.as_mut().expect("palette is open");
                let search = theme::search_field(
                    ui,
                    "command_palette_query",
                    query,
                    if width >= 360. {
                        "Search commands, shortcuts and project items"
                    } else {
                        "Search or type a shortcut"
                    },
                );
                search.request_focus();
                let old_scope = self.palette.scope;
                if space.y >= 108. {
                    self.palette.scope.show(ui);
                }
                let changed = search.changed() || old_scope != self.palette.scope;
                if changed {
                    self.palette.selected = 0;
                }
                entries.retain(|entry| self.palette.scope.includes(entry));
                let matches = rank_palette_entries(&entries, query);
                if matches.is_empty() {
                    ui.horizontal(|ui| {
                        if ui.add(theme::Button::new("Reset search").small()).clicked() {
                            self.palette.open();
                        }
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new("No results").color(palette::TEXT_MUTED),
                            )
                            .truncate(),
                        );
                    });
                    return;
                }
                let remaining = space.y - ui.min_size().y - GAP;
                let footer = ui.spacing().interact_size.y + GAP;
                let show_footer = remaining >= ROW_HEIGHT + footer;
                let height = if show_footer {
                    remaining - footer
                } else {
                    remaining
                };
                let rows = (height / ROW_HEIGHT).floor().clamp(1., 13.) as usize;
                let previous = self.palette.selected;
                let selected = ui.input_mut(|i| navigate(i, previous, rows, matches.len()));
                self.palette.selected = selected;
                // Leave wheel scrolling alone until the user navigates or resizes.
                let reveal = changed
                    || search.gained_focus()
                    || previous != selected
                    || self.palette.last_space != space;
                self.palette.last_space = space;
                let query = query.clone();
                let current = matches[selected];
                egui::ScrollArea::vertical()
                    .min_scrolled_height(ROW_HEIGHT)
                    .max_height(rows as f32 * ROW_HEIGHT)
                    .animated(false)
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.;
                        for (idx, entry) in matches.iter().enumerate() {
                            let response = palette_row(ui, entry, &query, idx == selected, self);
                            if entry.enabled && response.clicked() {
                                chosen = Some(entry.action.clone());
                            }
                            if reveal && idx == selected {
                                response.scroll_to_me(None);
                            }
                        }
                    });
                let enter =
                    ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter));
                let run = show_footer && self.palette_footer(ui, current, matches.len());
                if (run || enter) && current.enabled {
                    chosen = Some(current.action.clone());
                }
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
                if self.master_selected() {
                    if !instrument {
                        self.insert_master_effect(plugin, time);
                    }
                    return;
                }
                let Some(track_id) = track else {
                    self.set_status("Select a track first", true, time);
                    return;
                };
                let config = daw_core::ClapPluginConfig {
                    isolated: plugin.default_isolation(),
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

// Don't silently promote another action (e.g. Delete Track) when the best
// match (Delete Selection) is unavailable. Let keyboard users inspect why.
fn navigate(input: &mut egui::InputState, index: usize, page: usize, count: usize) -> usize {
    use egui::{Key, Modifiers};
    let mut delta = |key| input.count_and_consume_key(Modifiers::NONE, key);
    let down = delta(Key::ArrowDown) + page * delta(Key::PageDown);
    let up = delta(Key::ArrowUp) + page * delta(Key::PageUp);
    (index + down).saturating_sub(up).min(count - 1)
}

impl DawApp {
    /// Even after manual wheel scrolling, make the exact Enter target explicit.
    fn palette_footer(&self, ui: &mut egui::Ui, current: &PaletteEntry, count: usize) -> bool {
        use crate::theme::{self, palette};
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = GAP;
            if ui.available_width() >= 260. {
                theme::keycap(ui, "↑↓");
            }
            ui.label(
                egui::RichText::new(format!("{}/{}", self.palette.selected + 1, count))
                    .size(12.)
                    .color(palette::TEXT_MUTED),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let run = ui.add_enabled(
                    current.enabled,
                    theme::Button::primary("Run · Enter")
                        .accessible_label(format!("Run {}", current.label)),
                );
                let detail = if current.enabled {
                    &current.label
                } else {
                    current.hint(self)
                };
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(detail)
                            .size(12.)
                            .color(palette::TEXT_MUTED),
                    )
                    .truncate(),
                )
                .on_hover_text(detail);
                run.clicked()
            })
            .inner
        })
        .inner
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
    /// Guidance only: execution stays gated by the same command checks as the menus.
    fn hint(&self, app: &DawApp) -> &'static str {
        use CommandId::*;
        let PaletteAction::Command(id) = self.action else {
            return match self.action {
                PaletteAction::JumpMarker(_) => "Stop recording first",
                PaletteAction::AddPlugin(_, false) if app.master_selected() => {
                    "Master effects full"
                }
                PaletteAction::AddPlugin(_, true) => "Select an instrument track",
                PaletteAction::AddPlugin(_, false) => "Choose a free effect slot",
                _ => "Unavailable",
            };
        };
        match id {
            _ if app.master_selected() && id.requires_track() => "Master selected · Choose a track",
            Capture if app.master_selected() => "Arm a track to capture MIDI",
            EffectParameters if app.master_selected() && app.project.master_effects.is_empty() => {
                "Add a Master effect"
            }
            EffectParameters if app.master_selected() => "First Master effect not loaded",
            ToggleReference | ClearReference => "Choose reference audio",
            ClearSolo => "No solo tracks",
            ClearRecent => "No recent projects",
            Undo => "Nothing to undo",
            Redo => "Nothing to redo",
            ActualSize => "Already at 100%",
            SetTempo | ToggleLoop => "Stop recording first",
            GoToBar => "Wait for the take to finish",
            TogglePunch | PunchSelection | PunchInPlayhead | PunchOutPlayhead
                if app.recording.timing_locked() =>
            {
                crate::punch::LOCKED
            }
            PunchSelection => crate::punch::NO_SELECTION,
            ScanPlugins => "Scan in progress",
            InstrumentParameters => "Select a live instrument",
            EffectParameters => "Select a live effect",
            MasterReverb | MasterDelay => "Master effects full",
            ReverbReturn | DelayReturn => "No free return slots",
            OctaveUp | OctaveDown => "At octave limit",
            NextMarker | PreviousMarker if app.is_recording() => "Stop recording first",
            NextMarker => "No later marker",
            PreviousMarker => "No earlier marker",
            ExtractGuitar if !cfg!(feature = "onnx") => "Requires an ONNX build",
            SplitIntoStems | ExtractGuitar | SliceToDrumRack | ConsolidateClip | StripSilence
            | TranscribeClip | TranscribeDrums | SliceSampler => {
                if app.is_recording() || app.recording.is_finalizing() {
                    "Finish recording first"
                } else if app.audio_to_midi.is_running() || app.clip_process.is_some() {
                    "Wait for processing"
                } else {
                    "Select an unfrozen audio clip"
                }
            }
            DeleteTrack
                if app
                    .selected_track_id
                    .is_some_and(|id| app.recording.protects_track(id)) =>
            {
                "Finish recording first"
            }
            DrumTrack | NewPattern | ConvertPattern if app.is_recording() => "Stop recording first",
            _ if app.undo.gesture_in_progress => "Finish the current edit",
            DrumTrack | AddTrack | NewPattern | GroupBus | AddVca => "Track limit reached",
            ConvertPattern => "Select a step pattern",
            DuplicateTrack => "Check track limits",
            CreateClip | VolumeAutomation => "Select an unfrozen track",
            Freeze | Bounce | BounceInPlace => "Check track type and clips",
            _ if app.bottom_tab == BottomTab::Mixer => "Switch to an editor",
            Copy | Cut | Delete | Duplicate if app.focus.editor == EditorFocus::PianoRoll => {
                "Select notes in Piano Roll"
            }
            Paste => "Copy matching notes or clips",
            _ if id.spec().group == crate::commands::Group::Notes => "Open MIDI in Piano Roll",
            RepeatToLoopEnd if app.recording.session.is_some() || app.recording.is_finalizing() => {
                "Finish recording first"
            }
            RepeatToLoopEnd => app
                .timeline
                .loop_repeat_count(&app.project, app.selected_track_id.zip(app.selected_clip))
                .err()
                .unwrap_or("Select clips in Arrange"),
            InsertSilence | DeleteTime | DuplicateTime => "Enable a loop region",
            Split => "Place playhead inside a clip",
            Join => "Select MIDI clips to join",
            ExpandTakes | FlattenTake => "Select a clip with takes",
            HideAutomation => "No automation shown",
            MoveTrackUp | MoveTrackDown => "Cannot move farther",
            DeleteTrack | RenameTrack | SaveTrackTemplate => "Check track selection",
            ReverseAudio | FollowTempo | NormalizeAudio | PitchUpOctave | PitchUp | PitchDown
            | PitchDownOctave | Stretch50 | Stretch75 | Stretch150 | Stretch200 => {
                "Select audio in Arrange"
            }
            _ => "Select a clip in Arrange",
        }
    }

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

const PALETTE_WIDTH: f32 = 560.0;

/// Human-readable category shown on the right of rows that have no shortcut.
/// Commands stay untagged: they are the common case and the tag would be noise.
fn palette_category(badge: &str) -> Option<&'static str> {
    match badge {
        "TRK" => Some("Track"),
        "MRK" => Some("Marker"),
        "FX" => Some("Effect"),
        "INST" => Some("Instrument"),
        "HIST" => Some("History"),
        "FILE" => Some("Recent"),
        _ => None,
    }
}

/// Character indices of `label` that `query` matched, mirroring [`palette_score`]:
/// a word-start or other contiguous substring when there is one, else the greedy
/// subsequence.
fn palette_match_indices(label: &str, query: &str) -> Vec<usize> {
    let query: Vec<char> = query.trim().to_lowercase().chars().collect();
    let lower: Vec<char> = label.to_lowercase().chars().collect();
    // Lowercasing can change the char count (e.g. 'İ'); skip highlighting then.
    if query.is_empty() || lower.len() != label.chars().count() || query.len() > lower.len() {
        return Vec::new();
    }
    let starts = |at: usize| lower[at..].starts_with(&query);
    let candidates = 0..=lower.len() - query.len();
    let word_start = candidates
        .clone()
        .filter(|&at| at == 0 || lower[at - 1].is_whitespace())
        .find(|&at| starts(at));
    if let Some(at) = word_start.or_else(|| candidates.clone().find(|&at| starts(at))) {
        return (at..at + query.len()).collect();
    }
    let mut wanted = query.iter().peekable();
    let mut hits = Vec::new();
    for (index, c) in lower.iter().enumerate() {
        if wanted.peek() == Some(&c) {
            hits.push(index);
            wanted.next();
        }
    }
    if wanted.peek().is_none() {
        hits
    } else {
        Vec::new()
    }
}

/// One full-width palette row: label with matched characters highlighted, and a
/// shortcut keycap or category tag on the right. The selected row uses the primary
/// container tone, like a menu's keyboard highlight.
fn palette_row(
    ui: &mut egui::Ui,
    entry: &PaletteEntry,
    query: &str,
    selected: bool,
    app: &DawApp,
) -> egui::Response {
    use crate::theme::{palette, role, typography};
    let sense = if entry.enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), ROW_HEIGHT), sense);
    let hint = (!entry.enabled).then(|| entry.hint(app));
    let describe = || match hint {
        Some(text) => format!("{}: {text}", entry.label),
        None if !entry.shortcut.is_empty() => format!("{} ({})", entry.label, entry.shortcut),
        None => entry.label.clone(),
    };
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::Button, entry.enabled, selected, describe())
    });
    if !ui.is_rect_visible(rect) {
        return response;
    }
    let fill = if selected {
        role::PRIMARY_CONTAINER
    } else if response.hovered() && entry.enabled {
        palette::BG3
    } else {
        egui::Color32::TRANSPARENT
    };
    ui.painter().rect_filled(
        rect,
        egui::CornerRadius::same(crate::theme::radius::SM),
        fill,
    );
    let base = if !entry.enabled {
        palette::TEXT_MUTED
    } else if selected {
        role::ON_PRIMARY_CONTAINER
    } else {
        palette::TEXT
    };
    let highlight = if entry.enabled {
        role::ACCENT_HOVER
    } else {
        base
    };
    // Right side first, so the label truncates before it.
    let mut right = rect.right() - 10.0;
    if let Some(tag) = hint.or_else(|| palette_category(entry.badge)) {
        let galley = ui.painter().layout_no_wrap(
            tag.to_owned(),
            typography::label_regular(),
            palette::TEXT_FAINT,
        );
        // On the narrowest windows keep the name, and show the reason in
        // the footer, the hover text and the accessible name instead.
        if galley.size().x <= rect.width() * 0.55 {
            right -= galley.size().x;
            let pos = egui::pos2(right, rect.center().y - galley.size().y / 2.);
            ui.painter().galley(pos, galley, palette::TEXT_FAINT);
            right -= 8.;
        }
    } else if !entry.shortcut.is_empty() {
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(egui::Rect::from_min_max(
                    rect.min,
                    egui::pos2(right, rect.max.y),
                ))
                .layout(egui::Layout::right_to_left(egui::Align::Center)),
        );
        crate::theme::keycap(&mut child, &entry.shortcut);
        right = child.min_rect().left() - 8.0;
    }
    let matched = palette_match_indices(&entry.label, query);
    let mut job = egui::text::LayoutJob::default();
    for (index, c) in entry.label.chars().enumerate() {
        let hit = matched.contains(&index);
        job.append(
            c.encode_utf8(&mut [0; 4]),
            0.0,
            egui::TextFormat {
                font_id: if hit {
                    typography::body_medium()
                } else {
                    typography::body()
                },
                color: if hit { highlight } else { base },
                ..Default::default()
            },
        );
    }
    job.wrap = egui::text::TextWrapping::truncate_at_width((right - rect.left() - 12.0).max(40.0));
    let galley = ui.painter().layout_job(job);
    let elided = galley.elided;
    ui.painter().galley(
        egui::pos2(rect.left() + 12.0, rect.center().y - galley.size().y / 2.0),
        galley,
        base,
    );
    if elided || hint.is_some() {
        response.on_hover_text(describe())
    } else {
        response
    }
}

/// Exact commands and aliases outrank prefixes, words and fuzzy matches.
fn palette_score(entry: &PaletteEntry, query: &str) -> Option<u32> {
    if query.is_empty() {
        return Some(0);
    }
    let label = entry.label.to_lowercase();
    let aliases = match entry.action {
        PaletteAction::Command(id) => id.aliases(),
        _ => &[],
    };
    if label == query {
        return Some(0);
    }
    // A single letter remains a normal text query, not an accidental
    // preference for a transport shortcut.
    if aliases.contains(&query)
        || (query.chars().count() > 1 && entry.shortcut.eq_ignore_ascii_case(query))
    {
        return Some(1);
    }
    if label.starts_with(query) || aliases.iter().any(|a| a.starts_with(query)) {
        return Some(2);
    }
    if label.split_whitespace().any(|word| word.starts_with(query)) {
        return Some(3);
    }
    if label.contains(query) {
        return Some(4);
    }
    let mut chars = label.chars();
    query
        .chars()
        .all(|wanted| chars.any(|c| c == wanted))
        .then_some(5)
}

/// Entries matching `query`, best tier first, stable within a tier.
fn rank_palette_entries<'a>(entries: &'a [PaletteEntry], query: &str) -> Vec<&'a PaletteEntry> {
    let query = query.trim().to_lowercase();
    let mut scored: Vec<(u32, usize, &PaletteEntry)> = entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            palette_score(entry, &query).map(|score| (score, index, entry))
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
                label: if self.master_selected()
                    && matches!(
                        id,
                        CommandId::VolumeAutomation | CommandId::EffectParameters
                    ) {
                    format!("{} · Master", id.spec().label)
                } else {
                    id.spec().label.to_owned()
                },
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
                    label: if self.master_selected() {
                        format!("Insert effect: {} · Master", plugin.name)
                    } else {
                        format!("Insert effect: {}", plugin.name)
                    },
                    badge: "FX",
                    shortcut: String::new(),
                    enabled: if self.master_selected() {
                        self.project.master_effects.len() < daw_core::MAX_TRACK_EFFECTS
                    } else {
                        track.is_some_and(|t| {
                            !t.is_frozen() && t.clap_effects.len() < daw_core::MAX_TRACK_EFFECTS
                        })
                    },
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

    #[test]
    fn master_rejects_track_commands_instruments_and_overflowing_inserts() {
        let mut app = DawApp::new();
        let ctx = egui::Context::default();
        app.bottom_tab = BottomTab::Devices;
        app.selected_track_id = Some(daw_core::MASTER_BUS_ID);
        assert_eq!(app.active_track_id(), None);
        assert!(app.active_track_mut().is_none());
        let tracks = app.project.tracks.clone();
        for id in CommandId::ALL
            .iter()
            .copied()
            .filter(|id| id.requires_track())
        {
            assert!(!app.command_enabled(id, &ctx), "{id:?}");
            app.run_command(id, &ctx, 0.);
        }
        assert_eq!(app.project.tracks, tracks);
        assert!(app.track_render.is_none());
        assert!(app.files.picker.is_none());
        app.run_command(CommandId::MasterDelay, &ctx, 0.);
        let config = app.project.master_effects[0].clone();
        app.project
            .master_effects
            .resize(daw_core::MAX_TRACK_EFFECTS, config.clone());
        for entry in app.palette_entries(&ctx) {
            if matches!(entry.action, PaletteAction::AddPlugin(..)) {
                assert!(!entry.enabled, "{}", entry.label);
            }
        }
        assert!(!app.command_enabled(CommandId::EffectParameters, &ctx));
        let slot = (daw_core::MASTER_BUS_ID, ClapPluginRole::Effect(0));
        app.clap.mounted.insert(
            slot,
            MountedClapRecord {
                instance_id: 1,
                config,
                initial_state: None,
            },
        );
        app.run_command(CommandId::EffectParameters, &ctx, 0.);
        assert_eq!(app.clap.editor_slot, Some(slot));
    }

    #[test]
    fn master_capture_keeps_the_phrase_until_a_track_is_armed() {
        use daw_core::LiveMidiEvent;
        let mut app = DawApp::new();
        app.project = crate::demo::Starter::Song.project();
        app.bottom_tab = BottomTab::Devices;
        app.selected_track_id = Some(daw_core::MASTER_BUS_ID);
        for track in &mut app.project.tracks {
            track.armed = false;
        }
        let ctx = egui::Context::default();
        app.retro.push(
            LiveMidiEvent::NoteOn {
                pitch: 64,
                velocity: 100,
            },
            None,
            0,
            Some(0),
        );
        app.retro.push(
            LiveMidiEvent::NoteOff { pitch: 64 },
            None,
            500_000_000,
            Some(960),
        );
        assert!(!app.command_enabled(CommandId::Capture, &ctx));
        let original = app.project.tracks.clone();
        app.capture_retrospective_midi(0.);
        assert_eq!(app.project.tracks, original);
        assert!(app.retro.has_notes());
        app.project.tracks[1].armed = true;
        assert!(app.command_enabled(CommandId::Capture, &ctx));
        app.run_command(CommandId::Capture, &ctx, 1.);
        assert!(!app.retro.has_notes());
        assert_eq!(app.project.tracks[0], original[0]);
        assert_eq!(
            app.project.tracks[1].clips.len(),
            original[1].clips.len() + 1
        );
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
    fn phrase_repeat_palette_explains_a_tempo_mismatch() {
        let mut app = DawApp::new();
        app.project = crate::empty_project();
        let track = app.project.tracks[0].id;
        let audio = app
            .project
            .add_audio_clip(track, "Mic", "mic.wav", 0, 960)
            .unwrap();
        app.project.tempo_points.push(daw_core::TempoPoint {
            tick: 1920,
            bpm: 60.0,
        });
        app.project.transport.loop_region = daw_core::LoopRegion {
            enabled: true,
            start_tick: 0,
            end_tick: 2880,
        };
        app.selected_track_id = Some(track);
        app.selected_clip = Some(crate::SelectedClip::Audio(audio));
        app.focus.editor = crate::EditorFocus::Timeline;
        let ctx = egui::Context::default();
        let entries = app.palette_entries(&ctx);
        let repeat = entries
            .iter()
            .find(|e| e.action == PaletteAction::Command(CommandId::RepeatToLoopEnd))
            .unwrap();
        assert!(!repeat.enabled);
        assert_eq!(repeat.hint(&app), crate::clipboard::REPEAT_TEMPO_MISMATCH);
    }

    #[test]
    fn studio_terms_find_the_first_enabled_action() {
        let app = DawApp::new();
        let entries = app.palette_entries(&egui::Context::default());
        use CommandId::*;
        for (query, id) in [
            ("mic", InputSettings),
            ("microphone", InputSettings),
            ("library", SampleBrowser),
            ("BPM", SetTempo),
            ("mp3", ShareMp3),
            ("render", ExportAudio),
            ("effects", ShowDevices),
            ("drums", DrumTrack),
            ("piano", OpenPiano),
        ] {
            let first = rank_palette_entries(&entries, query)
                .into_iter()
                .find(|e| e.enabled)
                .unwrap();
            assert_eq!(first.action, PaletteAction::Command(id), "{query}");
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
    fn match_highlight_follows_the_ranking_tiers() {
        // Word start beats an earlier mid-word hit.
        assert_eq!(
            palette_match_indices("Toggle master reverb", "rev"),
            vec![14, 15, 16]
        );
        assert_eq!(palette_match_indices("Reverb plate", "REV"), vec![0, 1, 2]);
        // Mid-word substring, then subsequence.
        assert_eq!(palette_match_indices("Unmute", "mut"), vec![2, 3, 4]);
        assert_eq!(
            palette_match_indices("Prepare a verse", "pav"),
            vec![0, 4, 10]
        );
        assert!(palette_match_indices("Play", "zz").is_empty());
        assert!(palette_match_indices("Play", "").is_empty());
        assert!(palette_match_indices("Pl", "play").is_empty());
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
