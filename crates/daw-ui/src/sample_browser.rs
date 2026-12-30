//! Docked sample browser: browse configured folders, audition files through
//! the engine preview path, insert at the playhead, or drag onto the timeline.

pub(crate) mod facts;
mod presets;
pub(crate) use presets::PresetSettings;

use crate::theme::PickerExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;

use daw_core::Command;
use eframe::egui;

use crate::project_files::FilePicker;
use crate::{DawApp, theme};

const AUDIO_EXTENSIONS: &[&str] = &["wav", "flac", "mp3", "ogg"];
const MAX_WALK_DEPTH: usize = 6;

/// Library browser tab (UX Batch 2.2): samples, CLAP instruments/effects,
/// or on-disk track templates, all behind one shared search field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum BrowserTab {
    #[default]
    Samples,
    Instruments,
    Effects,
    Templates,
}

pub(crate) struct SampleBrowser {
    pub(crate) tab: BrowserTab,
    pub(crate) preset_settings: PresetSettings,
    presets: presets::Presets,
    /// Audition gain for sample previews (0.5 = -6 dB), sent to the engine
    /// as [`Command::SetPreviewGain`].
    pub(crate) preview_gain: f32,
    /// Audition and add loops at the song's tempo.
    pub(crate) match_tempo: bool,
    facts: facts::FactReader,
    pub(crate) open: bool,
    pub(crate) folders: Vec<PathBuf>,
    /// Audio files found under `folders` by the last refresh (sorted).
    pub(crate) files: Vec<PathBuf>,
    pub(crate) filter: String,
    pub(crate) selected: Option<PathBuf>,
    /// Path currently auditioning through the engine preview path.
    pub(crate) previewing: Option<PathBuf>,
    /// Preview decode in flight with the media loader.
    pub(crate) preview_pending: Option<PathBuf>,
    /// A browser drag just ended; the app shell drops it on the timeline
    /// target computed this frame.
    pub(crate) drop_candidate: Option<PathBuf>,
    /// Starred files (persisted in `AppSettings::favorite_samples`).
    pub(crate) favorites: Vec<PathBuf>,
    /// Starred plug-in ids (persisted in `AppSettings::favorite_plugins`).
    pub(crate) favorite_plugins: Vec<String>,
    /// Plug-in ids loaded from the browser, newest first (persisted in
    /// `AppSettings::recent_plugins`).
    pub(crate) recent_plugins: Vec<String>,
    pub(crate) show_favorites_only: bool,
    /// A file row is being dragged right now (drives the timeline's
    /// drop-target highlight while the drag is in flight).
    pub(crate) dragging: bool,
    /// The browser panel last received a pointer press (scoped arrow-key
    /// audition; cleared on outside press or when closed).
    pub(crate) has_focus: bool,
    /// Last frame's panel rect, for next frame's press hit-test.
    pub(crate) panel_rect: egui::Rect,
    /// A background folder scan is in flight.
    pub(crate) is_scanning: bool,
    scan_session: Arc<AtomicU64>,
    scan_rx: Option<mpsc::Receiver<(u64, Vec<PathBuf>)>>,
    /// The files the filter lets through, kept until something they depend
    /// on changes: a big library is far too long to filter every frame.
    shown: Option<(ShownKey, Arc<[PathBuf]>)>,
}

/// What [`SampleBrowser::filtered`] was computed from.
#[derive(PartialEq)]
struct ShownKey {
    /// The scanned list itself: a new scan replaces it.
    files: (*const PathBuf, usize),
    needle: String,
    /// The favorites, while only they are shown.
    favorites: Option<Vec<PathBuf>>,
}

impl Default for SampleBrowser {
    fn default() -> Self {
        Self {
            tab: BrowserTab::default(),
            preset_settings: Default::default(),
            presets: Default::default(),
            preview_gain: 0.5,
            match_tempo: true,
            facts: Default::default(),
            open: false,
            folders: Vec::new(),
            files: Vec::new(),
            filter: String::new(),
            selected: None,
            previewing: None,
            preview_pending: None,
            drop_candidate: None,
            favorites: Vec::new(),
            favorite_plugins: Vec::new(),
            recent_plugins: Vec::new(),
            show_favorites_only: false,
            dragging: false,
            has_focus: false,
            panel_rect: egui::Rect::NOTHING,
            is_scanning: false,
            scan_session: Arc::new(AtomicU64::new(0)),
            scan_rx: None,
            shown: None,
        }
    }
}

impl SampleBrowser {
    pub(crate) fn from_settings(
        folders: Vec<PathBuf>,
        open: bool,
        favorites: Vec<PathBuf>,
    ) -> Self {
        let mut browser = Self {
            open,
            folders,
            favorites,
            ..Self::default()
        };
        if open {
            browser.refresh();
        }
        browser
    }

    /// Lists the Starter Sounds folder once, for a browser that never had it.
    pub(crate) fn offer_starter_sounds(mut self, already: bool) -> Self {
        if !already && let Some(folder) = crate::starter_sounds::folder() {
            if self.open {
                self.add_folder(folder);
            } else if !self.folders.contains(&folder) {
                self.folders.push(folder);
            }
        }
        self
    }

    /// Rescans every configured folder for audio files on a background
    /// thread (session-tagged, mirroring `MediaLoader`) so `refresh()` never
    /// stalls the UI thread. Call [`Self::poll_scans`] each frame; replies
    /// from superseded sessions are dropped.
    pub(crate) fn refresh(&mut self) {
        let session = self.scan_session.fetch_add(1, Ordering::Relaxed) + 1;
        let folders = self.folders.clone();
        let (tx, rx) = mpsc::channel::<(u64, Vec<PathBuf>)>();
        self.scan_rx = Some(rx);
        self.is_scanning = true;
        self.facts.clear();
        std::thread::spawn(move || {
            let mut files = Vec::new();
            let starter = crate::starter_sounds::folder();
            for folder in &folders {
                if starter.as_ref() == Some(folder)
                    && let Err(err) = crate::starter_sounds::write_missing(folder)
                {
                    eprintln!("Could not write the starter sounds: {err}");
                }
                collect_audio_files(folder, 0, &mut files);
            }
            files.sort();
            files.dedup();
            let _ = tx.send((session, files));
        });
    }

    /// Drains finished scans; stale sessions are discarded.
    pub(crate) fn poll_scans(&mut self) {
        let Some(rx) = &self.scan_rx else {
            return;
        };
        while let Ok((session, files)) = rx.try_recv() {
            if session == self.scan_session.load(Ordering::Relaxed) {
                self.files = files;
                self.shown = None;
                self.is_scanning = false;
            }
        }
    }

    /// Restores the plug-in favorites and recents saved in app settings.
    pub(crate) fn with_plugin_lists(mut self, favorites: Vec<String>, recent: Vec<String>) -> Self {
        self.favorite_plugins = favorites;
        self.recent_plugins = recent;
        self
    }

    pub(crate) fn toggle_favorite_plugin(&mut self, id: &str) {
        if let Some(pos) = self.favorite_plugins.iter().position(|fav| fav == id) {
            self.favorite_plugins.remove(pos);
        } else {
            self.favorite_plugins.push(id.to_owned());
            self.favorite_plugins.sort();
            self.favorite_plugins.dedup();
        }
    }

    /// Moves `id` to the front of the Recent group.
    pub(crate) fn note_recent_plugin(&mut self, id: &str) {
        self.recent_plugins.retain(|recent| recent != id);
        self.recent_plugins.insert(0, id.to_owned());
        self.recent_plugins
            .truncate(crate::app_settings::MAX_RECENT_PLUGINS);
    }

    pub(crate) fn toggle_favorite(&mut self, path: &Path) {
        if let Some(pos) = self.favorites.iter().position(|fav| fav == path) {
            self.favorites.remove(pos);
        } else {
            self.favorites.push(path.to_path_buf());
            self.favorites.sort();
            self.favorites.dedup();
        }
    }

    pub(crate) fn add_folder(&mut self, folder: PathBuf) {
        if !folder.as_os_str().is_empty() && !self.folders.contains(&folder) {
            self.folders.push(folder);
            self.refresh();
        }
    }

    pub(crate) fn remove_folder(&mut self, folder: &Path) {
        self.folders.retain(|existing| existing != folder);
        self.refresh();
    }

    /// What fits `path` to the song when it is added, if asked to.
    pub(crate) fn fit_for(&self, path: &Path) -> Option<daw_transcribe::sample_facts::SampleFacts> {
        self.match_tempo
            .then(|| self.facts.get(path).copied())
            .flatten()
    }

    fn filtered(&mut self) -> Arc<[PathBuf]> {
        let key = ShownKey {
            files: (self.files.as_ptr(), self.files.len()),
            needle: self.filter.trim().to_lowercase(),
            favorites: self.show_favorites_only.then(|| self.favorites.clone()),
        };
        if let Some((shown_for, files)) = &self.shown
            && *shown_for == key
        {
            return files.clone();
        }
        let files: Arc<[PathBuf]> = self
            .files
            .iter()
            .filter(|path| {
                if let Some(favorites) = &key.favorites
                    && !favorites.contains(path)
                {
                    return false;
                }
                key.needle.is_empty()
                    || path.file_name().is_some_and(|name| {
                        name.to_string_lossy().to_lowercase().contains(&key.needle)
                    })
            })
            .cloned()
            .collect();
        self.shown = Some((key, files.clone()));
        files
    }
}

fn collect_audio_files(folder: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > MAX_WALK_DEPTH {
        return;
    }
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_audio_files(&path, depth + 1, out);
        } else if path.extension().is_some_and(|ext| {
            AUDIO_EXTENSIONS
                .iter()
                .any(|expected| ext.eq_ignore_ascii_case(expected))
        }) {
            out.push(path);
        }
    }
}

/// Render a short, independent factory patch without mounting it in the project.
fn patch_preview<K: daw_plugins::Kernel>(
    pitch: u8,
    overrides: &[(u32, f64)],
) -> daw_core::DecodedAudio {
    let params = K::INFO
        .params
        .iter()
        .map(|p| {
            overrides
                .iter()
                .find(|v| v.0 == p.id)
                .map_or(p.default, |v| v.1) as f32
        })
        .collect::<Vec<_>>();
    let mut voice = K::new(48000., 256);
    voice.sync_params(&params);
    voice.note_on(pitch, 0.7);
    let mut left = vec![0.; 48000];
    let mut right = left.clone();
    for (i, (l, r)) in left.chunks_mut(256).zip(right.chunks_mut(256)).enumerate() {
        if i == 90 {
            voice.note_off(pitch);
        }
        voice.render(&params, l, r);
    }
    for channel in [&mut left, &mut right] {
        for (i, v) in channel.iter_mut().rev().take(960).enumerate() {
            *v *= i as f32 / 960.;
        }
    }
    daw_core::DecodedAudio::from_channels(48000, left, right, vec![])
}

#[test]
fn factory_previews_sound_and_end_at_zero() {
    for audio in [
        patch_preview::<daw_plugins::FmKeys>(60, &[]),
        patch_preview::<daw_plugins::Drums>(36, &[]),
    ] {
        assert!(audio.left_slice().iter().any(|s| s.abs() > 0.001));
        assert_eq!(audio.left_slice().last(), Some(&0.));
    }
}

/// A plug-in, with an optional factory preset, dragged out of the browser.
///
/// Drop targets read it through [`egui::DragAndDrop`]. The Devices chain
/// accepts it today; track headers and mixer strips can take the same
/// payload later without the browser changing.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PluginDragPayload {
    pub(crate) plugin: daw_engine::DiscoveredClapPlugin,
    /// Dragged from the Instruments tab: it replaces the track's instrument
    /// instead of adding an insert effect.
    pub(crate) instrument: bool,
    /// `(name, parameter overrides)` of the chosen factory preset.
    pub(crate) preset: Option<(&'static str, &'static [(u32, f64)])>,
}

impl PluginDragPayload {
    /// The plug-in name, with the preset when one is chosen.
    pub(crate) fn label(&self) -> String {
        match self.preset {
            Some((preset, _)) => format!("{} · {preset}", self.plugin.name),
            None => self.plugin.name.clone(),
        }
    }

    /// The project slot config this payload mounts.
    pub(crate) fn config(&self) -> daw_core::ClapPluginConfig {
        daw_core::ClapPluginConfig {
            state_blob: self
                .preset
                .and_then(|(_, params)| daw_plugins::preset_state(&self.plugin.id, params))
                .unwrap_or_default()
                .into(),
            isolated: self.plugin.default_isolation(),
            bundle_path: self.plugin.path.to_string_lossy().into_owned(),
            plugin_id: self.plugin.id.clone(),
            plugin_name: self.plugin.name.clone(),
            ..Default::default()
        }
    }
}

/// What a plug-in row asked for this frame.
enum PluginRowAction {
    Load(PluginDragPayload),
    NewTrack(PluginDragPayload),
    ToggleFavorite(String),
}

/// A star that toggles a plug-in's favorite state. Returns whether it was clicked.
fn plugin_star(ui: &mut egui::Ui, favorite: bool, name: &str) -> bool {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(18.0, 20.0), egui::Sense::click());
    let label = if favorite {
        format!("Unfavorite {name}")
    } else {
        format!("Favorite {name}")
    };
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, favorite, &label));
    let response = response.on_hover_text(if favorite {
        "Remove from favorites"
    } else {
        "Add to favorites"
    });
    let color = if favorite {
        theme::role::accent()
    } else if response.hovered() {
        theme::palette::text()
    } else {
        theme::palette::text_faint()
    };
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        if favorite { "★" } else { "☆" },
        egui::FontId::proportional(13.0),
        color,
    );
    response.clicked()
}

/// Keep Library and contextual effect search in agreement. Individual words can
/// match different metadata fields (e.g. "acme eq vst3").
fn plugin_matches(plugin: &daw_engine::DiscoveredClapPlugin, query: &str) -> bool {
    let fields = [
        plugin.name.to_lowercase(),
        plugin.vendor.as_deref().unwrap_or_default().to_lowercase(),
        plugin.format_name().to_lowercase(),
        plugin.features.join(" ").to_lowercase(),
    ];
    query
        .to_lowercase()
        .split_whitespace()
        .all(|word| fields.iter().any(|field| field.contains(word)))
}

type PluginHit<'a> = (usize, &'a daw_engine::DiscoveredClapPlugin);

/// Favorites and recent picks are shortcuts; every result is also in its
/// built-in or third-party group. Keep all formats of an ID.
fn plugin_groups<'a>(
    matches: &[PluginHit<'a>],
    browser: &SampleBrowser,
) -> [(&'static str, Vec<PluginHit<'a>>); 4] {
    [
        (
            "Favorites",
            matches
                .iter()
                .copied()
                .filter(|(_, p)| browser.favorite_plugins.contains(&p.id))
                .collect(),
        ),
        (
            "Recent",
            browser
                .recent_plugins
                .iter()
                .flat_map(|id| matches.iter().copied().filter(move |(_, p)| &p.id == id))
                .collect(),
        ),
        (
            "OverDAW Built-in",
            matches
                .iter()
                .copied()
                .filter(|(_, p)| daw_engine::clap_host::is_builtin_bundle(&p.path))
                .collect(),
        ),
        (
            "Third-Party",
            matches
                .iter()
                .copied()
                .filter(|(_, p)| !daw_engine::clap_host::is_builtin_bundle(&p.path))
                .collect(),
        ),
    ]
}

/// Shared searchable menu for the Mixer, Devices and Inspector add buttons.
/// This temporary search is scoped to each opener and resets on reopening.
/// Preferences are the same ones used in the Library, not a second catalog.
pub(crate) fn effect_picker(
    ui: &mut egui::Ui,
    discovered: &[daw_engine::DiscoveredClapPlugin],
    browser: &mut SampleBrowser,
    destination: &str,
) -> Option<usize> {
    ui.set_width(320.0);
    ui.label(theme::micro_heading(format!("Insert on {destination}")));
    let key = ui.scope_id().with("effect_picker_query");
    let frame = ui.ctx().cumulative_frame_nr();
    let (last_frame, mut query) = ui.data(|d| d.get_temp::<(u64, String)>(key).unwrap_or_default());
    let fresh = last_frame == 0 || frame > last_frame + 1;
    if fresh {
        query.clear();
    }
    let search = ui.add(
        egui::TextEdit::singleline(&mut query)
            .id(key.with("field"))
            .hint_text("Search effects by name, vendor or format")
            .desired_width(300.0),
    );
    if fresh {
        search.request_focus();
    }
    ui.data_mut(|d| d.insert_temp(key, (frame, query.clone())));
    // Escape never accepts a result or touches the project.
    if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
        search.surrender_focus();
        ui.close();
        return None;
    }
    let matches: Vec<_> = discovered
        .iter()
        .enumerate()
        .filter(|(_, p)| p.is_effect && plugin_matches(p, &query))
        .collect();
    let groups = plugin_groups(&matches, browser);
    let mut chosen = None;
    let mut favorite = None;
    egui::ScrollArea::vertical()
        .id_salt(("effect_picker", &query))
        .max_height(330.0)
        .show(ui, |ui| {
            if matches.is_empty() {
                ui.weak("No matching effects. Try another search or Scan in the Library.");
            }
            for (heading, items) in &groups {
                if items.is_empty() {
                    continue;
                }
                ui.label(theme::micro_heading(*heading));
                for (index, p) in items {
                    ui.push_id((heading, index), |ui| {
                        ui.horizontal(|ui| {
                            if plugin_star(ui, browser.favorite_plugins.contains(&p.id), &p.name) {
                                favorite = Some(p.id.clone());
                            }
                            let vendor = p.vendor.as_deref().unwrap_or("Unknown vendor");
                            let label = format!("{} · {} [{}]", p.name, vendor, p.format_name());
                            if ui
                                .add(
                                    egui::Button::new(label)
                                        .wrap()
                                        .min_size(egui::vec2(ui.available_width(), 22.0)),
                                )
                                .on_hover_text(p.path.display().to_string())
                                .clicked()
                            {
                                chosen = Some(*index);
                                search.surrender_focus();
                                ui.close();
                            }
                        });
                    });
                }
            }
        });
    if let Some(id) = favorite {
        browser.toggle_favorite_plugin(&id);
    }
    chosen
}

impl DawApp {
    fn draw_plugin_library(&mut self, ui: &mut egui::Ui, ui_time: f64) {
        let want_inst = self.samples.tab == BrowserTab::Instruments;
        let needle = self.samples.filter.trim().to_ascii_lowercase();
        let plugins: Vec<daw_engine::DiscoveredClapPlugin> = self
            .clap
            .discovered
            .iter()
            .filter(|p| {
                if want_inst {
                    p.is_instrument
                } else {
                    p.is_effect
                }
            })
            .filter(|p| plugin_matches(p, &needle))
            .cloned()
            .collect();
        let matches: Vec<_> = plugins.iter().enumerate().collect();
        let mut groups = plugin_groups(&matches, &self.samples);
        // Each plug-in is listed once, in the first group that has it.
        let mut listed = std::collections::HashSet::new();
        for (_, items) in &mut groups {
            items.retain(|(index, _)| listed.insert(*index));
        }

        let mut action = None;
        egui::ScrollArea::vertical()
            .id_salt(("library_plugins_scroll", want_inst))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if plugins.is_empty() {
                    ui.weak("No matching plug-ins. Click Scan to search plug-in folders.");
                    return;
                }
                if !want_inst && self.master_selected() {
                    ui.label("Insert on Master");
                }
                ui.label(
                    egui::RichText::new(if want_inst {
                        "Click a name for its sounds, or drag it onto a track"
                    } else {
                        "Drag onto Devices to add · ☆ keeps it at the top"
                    })
                    .small()
                    .color(theme::palette::text_muted()),
                );
                ui.add_space(4.0);
                for (group_title, items) in &groups {
                    if items.is_empty() {
                        continue;
                    }
                    ui.label(theme::micro_heading(*group_title));
                    ui.add_space(2.0);
                    for (_, plugin) in items {
                        ui.push_id((&plugin.path, &plugin.id), |ui| {
                            if let Some(row) = self.plugin_row(ui, plugin, want_inst) {
                                action = Some(row);
                            }
                        });
                    }
                    ui.add_space(6.0);
                }
            });

        match action {
            Some(PluginRowAction::ToggleFavorite(id)) => self.samples.toggle_favorite_plugin(&id),
            Some(PluginRowAction::NewTrack(payload)) => {
                self.add_browser_plugin_track(&payload, ui_time);
            }
            Some(PluginRowAction::Load(payload)) => {
                self.load_browser_plugin(&payload, ui_time);
            }
            None => {}
        }
    }

    /// One plug-in in the library: a star, then either an instrument or an effect
    /// button. An instrument is one line until its name is clicked, which opens its
    /// preset, Preview, Replace and New track. The name drags a
    /// [`PluginDragPayload`].
    fn plugin_row(
        &mut self,
        ui: &mut egui::Ui,
        plugin: &daw_engine::DiscoveredClapPlugin,
        want_inst: bool,
    ) -> Option<PluginRowAction> {
        let is_builtin = daw_engine::clap_host::is_builtin_bundle(&plugin.path);
        let favorite = self.samples.favorite_plugins.contains(&plugin.id);
        let mut action = None;
        if !want_inst {
            let payload = PluginDragPayload {
                plugin: plugin.clone(),
                instrument: false,
                preset: None,
            };
            ui.horizontal(|ui| {
                if plugin_star(ui, favorite, &plugin.name) {
                    action = Some(PluginRowAction::ToggleFavorite(plugin.id.clone()));
                }
                let resp = ui
                    .add(
                        egui::Button::new(if is_builtin {
                            plugin.name.clone()
                        } else {
                            format!("{}  [{}]", plugin.name, plugin.format_name())
                        })
                        .sense(egui::Sense::click_and_drag())
                        .min_size(egui::vec2((ui.available_width() - 8.0).max(80.0), 22.0)),
                    )
                    .on_hover_text(plugin.description.as_deref().unwrap_or(
                        "Click to insert on the selected channel, or drag onto a track or Devices",
                    ));
                if resp.clicked() {
                    action = Some(PluginRowAction::Load(payload.clone()));
                }
                resp.dnd_set_drag_payload(payload);
            });
            return action;
        }

        let presets = if is_builtin {
            daw_plugins::host_api::builtin_presets_for(&plugin.id)
        } else {
            vec![]
        };
        let key = ui.scope_id().with("preset");
        let mut index = ui
            .data(|d| d.get_temp::<usize>(key).unwrap_or(0))
            .min(presets.len());
        let preset = |index: usize| {
            index
                .checked_sub(1)
                .map(|i| (presets[i].name, presets[i].params))
        };
        let open_key = egui::Id::unique("library_open_instrument");
        let me = (plugin.path.clone(), plugin.id.clone());
        let mut open = ui.data(|d| d.get_temp(open_key)).as_ref() == Some(&me);
        ui.horizontal(|ui| {
            if plugin_star(ui, favorite, &plugin.name) {
                action = Some(PluginRowAction::ToggleFavorite(plugin.id.clone()));
            }
            let title = ui
                .add(
                    egui::Button::selectable(
                        open,
                        (theme::heading(&plugin.name), egui::Atom::grow()),
                    )
                        .truncate()
                        .sense(egui::Sense::click_and_drag())
                        .min_size(egui::vec2(ui.available_width(), 24.0)),
                )
                .on_hover_text(
                    "Click for its sounds, Replace and + Track\nDrag onto a track, a mixer strip, + Add Track or Devices",
                );
            if title.clicked() {
                open = !open;
                ui.data_mut(|d| {
                    if open {
                        d.insert_temp(open_key, me.clone());
                    } else {
                        d.remove_temp::<(PathBuf, String)>(open_key);
                    }
                });
            }
            if title.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
            }
            title.dnd_set_drag_payload(PluginDragPayload {
                plugin: plugin.clone(),
                instrument: true,
                preset: preset(index),
            });
        });
        if !open {
            return action;
        }
        if !presets.is_empty() {
            egui::ComboBox::from_id_salt("preset_choice")
                .width(ui.available_width())
                .selected_text(index.checked_sub(1).map_or("Default", |i| presets[i].name))
                .show_picker(ui, |ui| {
                    ui.selectable_value(&mut index, 0, "Default");
                    for (i, p) in presets.iter().enumerate() {
                        ui.selectable_value(&mut index, i + 1, p.name);
                    }
                });
            ui.data_mut(|d| d.insert_temp(key, index));
        }
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let payload = PluginDragPayload {
                plugin: plugin.clone(),
                instrument: true,
                preset: preset(index),
            };

            if is_builtin
                && matches!(
                    plugin.id.as_str(),
                    "org.overdaw.fm-keys" | daw_plugins::DRUMS_ID
                )
                && ui
                    .add_enabled(
                        !self.recording.timing_locked(),
                        crate::theme::Button::new("Preview").small(),
                    )
                    .on_hover_text("Hear this instrument and preset")
                    .clicked()
            {
                self.request_preset(payload.clone());
            }
            if let Some(t) = self.active_track_id().and_then(|id| self.project.track(id))
                && t.accepts_clips()
                && ui
                    .add(crate::theme::Button::new("Replace").small())
                    .on_hover_text(format!("Replace the instrument on {}", t.name))
                    .clicked()
            {
                action = Some(PluginRowAction::Load(payload.clone()));
            }
            if ui
                .add(
                    crate::theme::Button::new("Track")
                        .with_icon(crate::theme::Icon::Plus)
                        .accessible_label("+ Track")
                        .small(),
                )
                .on_hover_text("Add a new track playing this instrument")
                .clicked()
            {
                action = Some(PluginRowAction::NewTrack(payload.clone()));
            }
        });
        ui.add_space(6.0);
        action
    }

    /// Creates a track playing a browser instrument (one undo step).
    pub(crate) fn add_browser_plugin_track(
        &mut self,
        payload: &PluginDragPayload,
        ui_time: f64,
    ) -> bool {
        self.stop_sample_preview();
        let plugin = &payload.plugin;
        if self.project.tracks.len() >= daw_core::MAX_TRACKS {
            self.set_status("Maximum tracks reached", true, ui_time);
            return false;
        }
        let cfg = payload.config();
        self.edit(crate::edit::Sync::TRACKS, |app| {
            if let Some(tid) = app.project.add_track(&plugin.name) {
                if let Some(t) = app.project.track_mut(tid) {
                    t.clap_instrument = Some(cfg);
                }
                app.selected_track_id = Some(tid);
                app.selected_clip = None;
            }
        });
        if self.edits.last_edit_rejected() {
            return false;
        }
        self.samples.loaded_plugin(payload);
        self.reveal_devices();
        self.set_status(
            format!("Created track with {}", plugin.name),
            false,
            ui_time,
        );
        true
    }

    /// Loads a browser plug-in on the selected channel in one undo step: an
    /// instrument replaces the track's instrument, an effect adds an insert
    /// (on Master when Master is selected). Returns whether it mounted.
    pub(crate) fn load_browser_plugin(
        &mut self,
        payload: &PluginDragPayload,
        ui_time: f64,
    ) -> bool {
        self.stop_sample_preview();
        let plugin = &payload.plugin;
        if self.master_selected() && !payload.instrument {
            let before = self.project.master_effects.len();
            self.insert_master_effect(plugin.clone(), ui_time);
            let mounted = self.project.master_effects.len() > before;
            if mounted {
                self.samples.loaded_plugin(payload);
            }
            return mounted;
        }
        let Some(tid) = self.active_track_id() else {
            let message = if self.master_selected() {
                format!("Select a track to load {}", plugin.name)
            } else {
                format!("Add a track to load {}", plugin.name)
            };
            self.set_status(message, true, ui_time);
            return false;
        };
        let cfg = payload.config();
        let instrument = payload.instrument;
        let mut mounted = false;
        self.edit(crate::edit::Sync::PLUGINS, |app| {
            if let Some(track) = app.project.track_mut(tid) {
                if instrument && track.accepts_clips() {
                    track.clap_instrument = Some(cfg);
                    mounted = true;
                } else if !instrument
                    && !track.is_frozen()
                    && track.clap_effects.len() < daw_core::MAX_TRACK_EFFECTS
                {
                    track.clap_effects.push(cfg);
                    mounted = true;
                }
            }
        });
        if !mounted || self.edits.last_edit_rejected() {
            self.set_status("Selected track cannot accept that plug-in", true, ui_time);
            return false;
        }
        self.samples.loaded_plugin(payload);
        self.reveal_devices();
        if !instrument
            && let Some(t) = self.project.track(tid)
            && let Some(fx) = t.clap_effects.last()
        {
            self.device_chain.reveal = Some((tid, fx.uid));
            self.device_chain.insert_notice = Some((tid, fx.uid, ui_time + 5.));
            self.set_status(
                format!(
                    "{} on {} · Slot {}",
                    payload.label(),
                    t.name,
                    t.clap_effects.len()
                ),
                false,
                ui_time,
            );
        } else {
            self.set_status(format!("Loaded {}", payload.label()), false, ui_time);
        }
        true
    }

    /// Drop target for browser plug-ins over `zone` (the Devices chain):
    /// highlights while one is dragged over it and loads it on release.
    pub(crate) fn accept_plugin_drop(&mut self, ui: &egui::Ui, zone: egui::Rect, ui_time: f64) {
        let Some(payload) = egui::DragAndDrop::payload::<PluginDragPayload>(ui.ctx()) else {
            return;
        };
        let zone = zone.intersect(ui.clip_rect());
        let over = ui
            .ctx()
            .pointer_latest_pos()
            .is_some_and(|pos| zone.contains(pos));
        let target = if self.master_selected() {
            "Master".to_owned()
        } else {
            self.active_track_id()
                .and_then(|id| self.project.track(id))
                .map_or_else(|| "a track".to_owned(), |t| t.name.clone())
        };
        let painter = ui.painter_at(zone);
        let stroke = if over {
            egui::Stroke::new(2.0, theme::role::accent())
        } else {
            egui::Stroke::new(1.0, theme::role::accent().gamma_multiply(0.5))
        };
        painter.rect_stroke(zone.shrink(2.0), 4.0, stroke, egui::StrokeKind::Inside);
        if over {
            let verb = if payload.instrument { "Load" } else { "Add" };
            painter.text(
                zone.center_bottom() - egui::vec2(0.0, 14.0),
                egui::Align2::CENTER_CENTER,
                format!("{verb} {} on {target}", payload.label()),
                theme::typography::label(),
                theme::palette::text(),
            );
        }
        if over
            && ui.input(|i| i.pointer.any_released())
            && let Some(payload) = egui::DragAndDrop::take_payload::<PluginDragPayload>(ui.ctx())
        {
            self.load_browser_plugin(&payload, ui_time);
        }
    }

    /// The plug-in name follows the pointer while it is dragged.
    fn draw_plugin_drag_preview(&self, ctx: &egui::Context) {
        let Some(payload) = egui::DragAndDrop::payload::<PluginDragPayload>(ctx) else {
            return;
        };
        let Some(pos) = ctx.pointer_latest_pos() else {
            return;
        };
        egui::Area::new(egui::Id::unique("browser_plugin_drag_preview"))
            .order(egui::Order::Tooltip)
            .interactable(false)
            .fixed_pos(pos + egui::vec2(14.0, 10.0))
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.label(payload.label());
                });
            });
    }

    /// Stops any browser audition (engine preview) and clears preview state.
    pub(crate) fn stop_sample_preview(&mut self) {
        if self.samples.preview_active() {
            self.samples.presets.cancel();
            self.send_command(Command::PreviewAudio(None));
        }
        self.samples.previewing = None;
        self.samples.preview_pending = None;
    }

    /// Toggles auditioning `path`: clicking the playing file stops it.
    fn toggle_sample_preview(&mut self, path: &Path) {
        let path = path.to_path_buf();
        if self.samples.previewing.as_deref() == Some(path.as_path())
            || self.samples.preview_pending.as_deref() == Some(path.as_path())
        {
            self.stop_sample_preview();
            return;
        }
        self.stop_sample_preview();
        self.samples.selected = Some(path.clone());
        let tick = self.transport.playhead_tick;
        let fit = self.samples.match_tempo.then(|| {
            let bpm = self.project.tempo_map().bpm_at_tick(tick);
            (bpm, self.samples.fit_for(&path))
        });
        if self.media_loader.request(
            path.clone(),
            crate::media::MediaUse::Preview { fit, on_bar: false },
        ) {
            self.samples.preview_pending = Some(path);
        }
    }

    /// Inserts `path` as a new audio clip at the playhead on the active track.
    fn insert_sample(&mut self, path: PathBuf, ui_time: f64) {
        self.stop_sample_preview();
        let fit = self.samples.fit_for(&path);
        self.import_sample(path, fit, ui_time);
    }

    /// Opens or closes the docked browser, rescanning folders when it opens.
    pub(crate) fn set_sample_browser_open(&mut self, open: bool) {
        self.samples.open = open;
        if open {
            self.samples.refresh();
        } else {
            self.stop_sample_preview();
        }
    }

    /// Return whether the browser made a discrete frame edit (loading a track template).
    pub(super) fn draw_sample_browser(&mut self, ui: &mut egui::Ui, ui_time: f64) -> bool {
        if !self.samples.open {
            self.samples.has_focus = false;
            self.timeline.browser_file_dragging = false;
            return false;
        }
        let mut edited = false;
        // Focus follows pointer presses against last frame's panel rect.
        if let Some(origin) = ui.input(|i| i.pointer.press_origin()) {
            self.samples.has_focus = self.samples.panel_rect.contains(origin);
        }
        self.samples.poll_scans();
        if self.samples.is_scanning {
            // Scan results arrive from a worker thread; poll at 10 Hz rather
            // than repainting every frame flat out.
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
        }
        let mut open = true;
        let panel_resp = egui::Panel::right("sample_browser_panel")
            .resizable(true)
            .default_size(260.0)
            .min_size(180.0)
            .max_size(440.0)
            .show_collapsible(ui, &mut open, |ui| {
                ui.horizontal(|ui| {
                    ui.label(theme::heading("Library"));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if matches!(self.samples.tab, BrowserTab::Instruments | BrowserTab::Effects) {
                            let scanning = self.clap.scan_rx.is_some();
                            if scanning {
                                ui.spinner();
                            } else if ui
                                .add(
                                    theme::Button::new("Scan")
                                        .small()
                                        .kind(theme::Kind::Ghost)
                                        .tooltip("Rescan plug-in folders"),
                                )
                                .clicked()
                            {
                                let (tx, rx) = mpsc::channel();
                                self.clap.scan_rx = Some(rx);
                                std::thread::spawn(move || {
                                    let _ = tx.send(crate::plugin_worker::scan());
                                });
                            }
                        }
                    });
                });
                ui.add_space(2.0);
                let old_tab = self.samples.tab;
                theme::tabs(
                    ui,
                    "library_browser_tab",
                    &mut self.samples.tab,
                    &[
                        (BrowserTab::Samples, "Samples"),
                        (BrowserTab::Instruments, "Instruments"),
                        (BrowserTab::Effects, "FX"),
                        (BrowserTab::Templates, "Templates"),
                    ],
                    &[], theme::Size::Small,
                );
                let instruments = self.samples.tab == BrowserTab::Instruments;
                let view_changed = instruments && theme::tabs(
                    ui,
                    "inst_view",
                    &mut self.samples.presets.show,
                    &[(false, "Plug-ins"), (true, "Presets")],
                    &[], theme::Size::Small,
                );
                if old_tab != self.samples.tab || view_changed {
                    self.stop_sample_preview();
                }
                let presets = instruments && self.samples.presets.show;
                if matches!(self.samples.tab, BrowserTab::Samples) {
                    ui.add_space(2.0);
                    ui.label(
                        egui::RichText::new("Click to audition · double-click inserts at the playhead · drag onto a track")
                            .small()
                            .color(theme::palette::text_muted()),
                    );
                }
                ui.add_space(4.0);

                if matches!(self.samples.tab, BrowserTab::Samples) {
                // Configured folders, with per-folder remove and an add picker.
                let mut remove_folder: Option<PathBuf> = None;
                for folder in self.samples.folders.clone() {
                    ui.horizontal(|ui| {
                        let name = folder
                            .file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_else(|| folder.display().to_string());
                        ui.label(egui::RichText::new(name).small())
                            .on_hover_text(folder.display().to_string());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add(
                                    theme::Button::icon(theme::Icon::Close)
                                        .small()
                                        .tooltip("Remove this folder from the browser"),
                                )
                                .clicked()
                            {
                                remove_folder = Some(folder.clone());
                            }
                        });
                    });
                }
                if let Some(folder) = remove_folder {
                    self.samples.remove_folder(&folder);
                }
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            theme::Button::new("Add Folder…")
                                .small()
                                .tooltip("Browse a folder of audio files"),
                        )
                        .clicked()
                    {
                        self.files.picker = Some(FilePicker::SampleBrowserFolder);
                    }
                    if ui
                        .add(theme::Button::new("Refresh").small().tooltip("Rescan folders"))
                        .clicked()
                    {
                        self.samples.refresh();
                    }
                    if let Some(folder) = crate::starter_sounds::folder()
                        .filter(|folder| !self.samples.folders.contains(folder))
                        && ui
                            .add(
                                theme::Button::new("Starter Sounds")
                                    .small()
                                    .tooltip("Add OverDAW's own drum one-shots"),
                            )
                            .clicked()
                    {
                        self.samples.add_folder(folder);
                    }
                });

                ui.add_space(4.0);
                }
ui.horizontal(|ui| {
    let filter_resp = ui.add(
        egui::TextEdit::singleline(&mut self.samples.filter)
            .hint_text(match self.samples.tab {
                BrowserTab::Samples => "Search samples…",
                BrowserTab::Instruments if presets => "Search presets…",
                BrowserTab::Instruments => "Search instruments…",
                BrowserTab::Effects => "Search effects…",
                BrowserTab::Templates => "Search templates…",
            })
            .desired_width((ui.available_width() - 24.0).max(80.0)),
    );
    if filter_resp.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        self.samples.filter.clear();
    }
    if !self.samples.filter.is_empty()
        && ui
            .add(
                theme::Button::icon(theme::Icon::Close)
                    .small()
                    .kind(theme::Kind::Ghost)
                    .tooltip("Clear search"),
            )
            .clicked()
    {
        self.samples.filter.clear();
    }
});
ui.add_space(4.0);
                if presets || matches!(self.samples.tab, BrowserTab::Samples) {
ui.horizontal(|ui| {
    theme::caption(ui, "Vol");
    let mut gain = self.samples.preview_gain;
    let resp = ui
        .add(
            theme::Slider::new(&mut gain, 0.0..=1.2)
                .reset(0.5)
                .width(100.0)
                .label("Preview volume"),
        )
        .on_hover_text("Audition volume for previews (double-click = -6 dB)");
    if resp.changed() {
        self.samples.preview_gain = gain;
        self.send_command(Command::SetPreviewGain(gain));
    }
    ui.label(
        egui::RichText::new(crate::mixer::format_db(self.samples.preview_gain))
            .small()
            .monospace()
            .color(theme::palette::text_faint()),
    );
});
                }
                if matches!(self.samples.tab, BrowserTab::Samples) {
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            theme::Button::new("★ Favorites")
                                .small()
                                .toggled(
                                    self.samples.show_favorites_only,
                                    theme::role::accent(),
                                    theme::OnStyle::Tint,
                                )
                                .tooltip("Show only starred samples"),
                        )
                        .clicked()
                    {
                        self.samples.show_favorites_only = !self.samples.show_favorites_only;
                    }
                    if ui
                        .add(
                            theme::Button::new("Match tempo")
                                .small()
                                .toggled(
                                    self.samples.match_tempo,
                                    theme::role::accent(),
                                    theme::OnStyle::Tint,
                                )
                                .tooltip(
                                    "Play and add loops at the song's tempo. While the song \
                                     plays, a loop starts on the next bar",
                                ),
                        )
                        .clicked()
                    {
                        self.samples.match_tempo = !self.samples.match_tempo;
                        self.stop_sample_preview();
                    }
                    if self.samples.is_scanning {
                        ui.spinner();
                        ui.label(
                            egui::RichText::new("Scanning…")
                                .small()
                                .color(theme::palette::text_muted()),
                        );
                    }
                });

                }
                match self.samples.tab {
BrowserTab::Instruments if presets => self.draw_presets(ui, ui_time),
BrowserTab::Instruments | BrowserTab::Effects => {
self.draw_plugin_library(ui,ui_time);
}
BrowserTab::Templates => {
    ui.horizontal(|ui| {
        if let Some(tid) = self.active_track_id()
            && ui
                .add(theme::Button::new("Save Track…").small())
                .on_hover_text("Save the selected track's instrument, FX & settings as a template")
                .clicked()
        {
            self.save_track_template(tid, ui_time);
        }
        if ui.add(theme::Button::new("Refresh").small()).clicked() {
            self.refresh_track_templates();
        }
    });
    ui.add_space(4.0);
    let needle = self.samples.filter.trim().to_ascii_lowercase();
    let entries: Vec<crate::track_templates::TemplateEntry> = self
        .timeline
        .track_templates
        .iter()
        .filter(|e| needle.is_empty() || e.name.to_ascii_lowercase().contains(&needle))
        .cloned()
        .collect();
    let mut load_path: Option<PathBuf> = None;
    egui::ScrollArea::vertical()
        .id_salt("library_templates_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            if entries.is_empty() {
                ui.weak("No track templates yet — save your favorite channel strips above.");
                return;
            }
            for entry in &entries {
                let resp = ui
                    .add(
                        egui::Button::new(&entry.name)
                            .sense(egui::Sense::click_and_drag())
                            .min_size(egui::vec2(ui.available_width(), 22.0)),
                    )
                    .on_hover_text("Click to add below the selected track, or drag onto a track or + Add Track");
                if resp.clicked() {
                    load_path = Some(entry.path.clone());
                }
                resp.dnd_set_drag_payload(crate::browser_drop::TemplateDragPayload {
                    name: entry.name.clone(),
                    path: entry.path.clone(),
                });
            }
        });
    if let Some(path) = load_path {
        edited = self.add_track_from_template(&path, ui_time);
    }
}
                BrowserTab::Samples => {
                let files = self.samples.filtered();
                let was_dragging = std::mem::take(&mut self.samples.dragging);
                // Up/Down steps the selection and auditions immediately,
                // scoped to when this browser actually owns focus (a press
                // inside the panel) so arrows elsewhere keep their meaning.
                if self.samples.has_focus
                    && crate::modal_focus::shortcuts_allowed(ui.ctx())
                    && !theme::slider_has_focus(ui.ctx())
                {
                    if crate::key_pressed_once(ui,egui::Key::Enter)
                        && let Some(path)=self.samples.selected.clone().filter(|p|files.contains(p))
                    {
                        self.insert_sample(path,ui_time);
                    }
                    // Consume every arrow, including repeats and empty lists.
                    // Horizontal arrows must not nudge notes behind the browser.
                    let down = crate::key_pressed_once(ui, egui::Key::ArrowDown);
                    let up = crate::key_pressed_once(ui, egui::Key::ArrowUp);
                    ui.input_mut(|input| {
                        input.events.retain(|event| !matches!(event,
                            egui::Event::Key {
                                key: egui::Key::ArrowUp | egui::Key::ArrowDown | egui::Key::ArrowLeft | egui::Key::ArrowRight,
                                pressed: true, modifiers, ..
                            } if !modifiers.ctrl && !modifiers.command
                        ));
                    });
                    // Holding an arrow must not queue a decode on every repeat.
                    if (down || up) && !files.is_empty() {
                        let current = self
                            .samples
                            .selected
                            .as_ref()
                            .and_then(|sel| files.iter().position(|path| path == sel));
                        let next_idx = match current {
                            Some(idx) if down => (idx + 1).min(files.len() - 1),
                            Some(idx) => idx.saturating_sub(1),
                            None if down => 0,
                            None => files.len() - 1,
                        };
                        let next = files[next_idx].clone();
                        self.samples.selected = Some(next.clone());
                        self.toggle_sample_preview(&next);
                    }
                }
                // Only the rows in view are laid out, so a library of any
                // size costs the same.
                let row_height = ui.spacing().interact_size.y;
                let mut drawn = 0..0;
                egui::ScrollArea::vertical()
                    .id_salt("sample_browser_files")
                    .auto_shrink([false, false])
                    .show_rows(ui, row_height, files.len().max(1), |ui, rows| {
                        if files.is_empty() {
                            ui.label(
                                egui::RichText::new(if self.samples.folders.is_empty() {
                                    "No folders yet — add one above."
                                } else {
                                    "No audio files found."
                                })
                                .small()
                                .color(theme::palette::text_muted()),
                            );
                            return;
                        }
                        drawn = rows.start..rows.end.min(files.len());
                        if self.samples.facts.poll(&files[drawn.clone()]) {
                            ui.ctx()
                                .request_repaint_after(std::time::Duration::from_millis(60));
                        }
                        for path in &files[drawn.clone()] {
                            let is_previewing = self.samples.previewing.as_deref()
                                == Some(path.as_path())
                                || self.samples.preview_pending.as_deref() == Some(path.as_path());
                            let is_selected = self.samples.selected.as_deref() == Some(path.as_path());
                            let marker = if is_previewing { "■ " } else { "" };
                            let label = format!(
                                "{marker}{}",
                                path.file_name()
                                    .map(|name| name.to_string_lossy().into_owned())
                                    .unwrap_or_else(|| path.display().to_string())
                            );
                            let is_favorite = self.samples.favorites.contains(path);
                            let row = egui::vec2(ui.available_width(), row_height);
                            let layout = egui::Layout::left_to_right(egui::Align::Center);
                            let resp = ui.allocate_ui_with_layout(row, layout, |ui| {
                                ui.set_min_height(row_height);
                                if ui
                                    .add(
                                        theme::Button::new(if is_favorite { "★" } else { "☆" })
                                            .small()
                                            .kind(theme::Kind::Ghost)
                                    )
                                    .on_hover_text(if is_favorite {
                                        "Remove from favorites"
                                    } else {
                                        "Add to favorites"
                                    })
                                    .clicked()
                                {
                                    self.samples.toggle_favorite(path);
                                }
                                let facts = self.samples.facts.get(path);
                                let known = facts
                                    .map(|f| facts::label(f.bpm, f.key))
                                    .unwrap_or_default();
                                let mut room = ui.available_width();
                                if !known.is_empty() {
                                    // Right-aligned, with the name in what is left.
                                    let font = egui::FontId::monospace(10.5);
                                    let text = ui.painter().layout_no_wrap(
                                        known,
                                        font,
                                        theme::palette::text_muted(),
                                    );
                                    let right = ui.max_rect().right() - 4.0;
                                    let at = egui::pos2(
                                        right - text.size().x,
                                        ui.max_rect().center().y - text.size().y / 2.0,
                                    );
                                    ui.painter().galley(at, text, theme::palette::text_muted());
                                    room = at.x - 8.0 - ui.cursor().left();
                                }
                                let mut hover = path.display().to_string();
                                if let Some(facts) = facts {
                                    if let Some(bpm) = facts.bpm {
                                        hover += &format!("\n{bpm:.1} BPM");
                                    }
                                    if let Some(key) = facts.key {
                                        hover += &format!("\nKey: {}", key.long());
                                    }
                                }
                                ui.scope(|ui| {
                                    ui.set_max_width(room);
                                    ui.add(
                                        egui::Button::selectable(is_selected, label)
                                            .truncate()
                                            .sense(egui::Sense::click_and_drag()),
                                    )
                                })
                                .inner
                                .on_hover_text(hover)
                            }).inner;
                            if resp.drag_started() || resp.dragged() {
                                self.samples.selected = Some(path.clone());
                                self.samples.dragging = true;
                            }
                            if resp.drag_stopped() {
                                self.samples.drop_candidate = Some(path.clone());
                            }
                            if resp.double_clicked() {
                                let path = path.clone();
                                self.insert_sample(path, ui_time);
                            } else if resp.clicked() {
                                let path = path.clone();
                                self.toggle_sample_preview(&path);
                            }
                        }
                    });
                // Scrolling can take the dragged row out of view, and with it
                // the widget that reports the drag. The drag goes on.
                if was_dragging
                    && let Some(selected) = &self.samples.selected
                    && !files[drawn].contains(selected)
                {
                    if ui.input(|input| input.pointer.primary_down()) {
                        self.samples.dragging = true;
                    } else if self.samples.drop_candidate.is_none() {
                        self.samples.drop_candidate = Some(selected.clone());
                    }
                }
                }
                }
            });
        if let Some(resp) = panel_resp {
            self.samples.panel_rect = resp.response.rect;
        }
        if !open {
            self.set_sample_browser_open(false);
        }
        self.poll_preset(ui.ctx(), ui_time);
        self.draw_plugin_drag_preview(ui.ctx());
        self.draw_template_drag_preview(ui.ctx());
        // The timeline (drawn later this frame) highlights its drop lane
        // while a browser drag is in flight.
        self.timeline.browser_file_dragging = self.samples.dragging;
        edited
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_scan_finds_audio_files_recursively_and_ignores_the_rest() {
        let root = std::env::temp_dir().join(format!(
            "overdaw-browser-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let sub = root.join("drums");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(root.join("kick.wav"), b"x").unwrap();
        std::fs::write(sub.join("snare.mp3"), b"x").unwrap();
        std::fs::write(root.join("notes.txt"), b"x").unwrap();

        let mut browser = SampleBrowser::from_settings(vec![root.clone()], true, Vec::new());
        // Async scan: poll until the background worker replies (stale
        // sessions from the re-refresh below must not clobber this result).
        for _ in 0..200 {
            browser.poll_scans();
            if !browser.is_scanning {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!browser.is_scanning, "scan worker never replied");
        assert_eq!(browser.files.len(), 2, "found files: {:?}", browser.files);
        assert!(browser.files.iter().any(|p| p.ends_with("kick.wav")));
        assert!(browser.files.iter().any(|p| p.ends_with("snare.mp3")));

        browser.filter = "待".to_owned(); // non-matching filter hides everything
        assert!(browser.filtered().is_empty());
        browser.filter = "KICK".to_owned(); // case-insensitive name match
        assert_eq!(browser.filtered().len(), 1);
        browser.filter.clear();

        // Favorites toggle + filter pill state.
        let kick = root.join("kick.wav");
        browser.toggle_favorite(&kick);
        assert!(browser.favorites.contains(&kick));
        browser.show_favorites_only = true;
        assert_eq!(browser.filtered().to_vec(), vec![kick.clone()]);
        browser.toggle_favorite(&kick);
        assert!(browser.filtered().is_empty());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn arrow_down_without_browser_focus_does_not_audition() {
        // Regression test (audit #12 / test #4): with the browser open
        // but unfocused, ArrowDown must not change selection or preview.
        let root = std::env::temp_dir().join(format!(
            "overdaw-browser-arrows-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.wav"), b"x").unwrap();
        std::fs::write(root.join("b.wav"), b"x").unwrap();

        let mut app = DawApp::new();
        app.samples.open = true;
        app.samples.folders = vec![root.clone()];
        app.samples.refresh();
        // Folder scans are async now; seed the file list directly.
        app.samples.files = vec![root.join("a.wav"), root.join("b.wav")];
        let first = app.samples.files[0].clone();
        app.samples.selected = Some(first.clone());
        assert!(!app.samples.has_focus);

        let ctx = egui::Context::default();
        let mut frame = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 500.0),
                )),
                focused: true,
                events: vec![egui::Event::Key {
                    key: egui::Key::ArrowDown,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            },
            |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    app.draw_sample_browser(ui, 0.0);
                });
            },
        );
        frame.textures_delta.clear();
        assert_eq!(app.samples.selected.as_deref(), Some(first.as_path()));
        assert!(app.samples.previewing.is_none());
        assert!(app.samples.preview_pending.is_none());
        let _ = std::fs::remove_dir_all(&root);
    }
}
