//! Docked sample browser: browse configured folders, audition files through
//! the engine preview path, insert at the playhead, or drag onto the timeline.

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
    /// Audition gain for sample previews (0.5 = -6 dB), sent to the engine
    /// as [`Command::SetPreviewGain`].
    pub(crate) preview_gain: f32,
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
}

impl Default for SampleBrowser {
    fn default() -> Self {
        Self {
            tab: BrowserTab::default(),
            preview_gain: 0.5,
            open: false,
            folders: Vec::new(),
            files: Vec::new(),
            filter: String::new(),
            selected: None,
            previewing: None,
            preview_pending: None,
            drop_candidate: None,
            favorites: Vec::new(),
            show_favorites_only: false,
            dragging: false,
            has_focus: false,
            panel_rect: egui::Rect::NOTHING,
            is_scanning: false,
            scan_session: Arc::new(AtomicU64::new(0)),
            scan_rx: None,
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
        std::thread::spawn(move || {
            let mut files = Vec::new();
            for folder in &folders {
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
                self.is_scanning = false;
            }
        }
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

    fn filtered(&self) -> Vec<PathBuf> {
        let needle = self.filter.trim().to_lowercase();
        self.files
            .iter()
            .filter(|path| {
                if self.show_favorites_only && !self.favorites.contains(path) {
                    return false;
                }
                needle.is_empty()
                    || path
                        .file_name()
                        .is_some_and(|name| name.to_string_lossy().to_lowercase().contains(&needle))
            })
            .cloned()
            .collect()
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
            .filter(|p| {
                needle.is_empty()
                    || p.name.to_ascii_lowercase().contains(&needle)
                    || p.vendor
                        .as_deref()
                        .is_some_and(|v| v.to_ascii_lowercase().contains(&needle))
                    || p.features
                        .iter()
                        .any(|f| f.to_ascii_lowercase().contains(&needle))
            })
            .cloned()
            .collect();

        let mut preset_params = None;
        let mut apply_to_selected: Option<daw_engine::DiscoveredClapPlugin> = None;
        let mut add_on_new_track: Option<daw_engine::DiscoveredClapPlugin> = None;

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
                for (group_title, is_builtin) in
                    [("OverDAW Built-in", true), ("Third-Party", false)]
                {
                    let items: Vec<&daw_engine::DiscoveredClapPlugin> = plugins
                        .iter()
                        .filter(|p| daw_engine::clap_host::is_builtin_bundle(&p.path) == is_builtin)
                        .collect();
                    if items.is_empty() {
                        continue;
                    }
                    ui.label(theme::micro_heading(group_title));
                    ui.add_space(2.0);
                    for plugin in items {
                        if want_inst {
                            ui.push_id((&plugin.path, &plugin.id), |ui| {
                                ui.label(theme::heading(&plugin.name));
                                let presets = if is_builtin {
                                    daw_plugins::host_api::builtin_presets_for(&plugin.id)
                                } else {
                                    vec![]
                                };
                                let key = ui.scope_id().with("preset");
                                let mut index = ui
                                    .data(|d| d.get_temp::<usize>(key).unwrap_or(0))
                                    .min(presets.len());
                                if !presets.is_empty() {
                                    egui::ComboBox::from_id_salt("preset_choice")
                                        .selected_text(
                                            index
                                                .checked_sub(1)
                                                .map_or("Default", |i| presets[i].name),
                                        )
                                        .show_ui(ui, |ui| {
                                            ui.selectable_value(&mut index, 0, "Default");
                                            for (i, p) in presets.iter().enumerate() {
                                                ui.selectable_value(&mut index, i + 1, p.name);
                                            }
                                        });
                                    ui.data_mut(|d| d.insert_temp(key, index));
                                }
                                let params = index.checked_sub(1).map(|i| presets[i].params);
                                ui.horizontal_wrapped(|ui| {
                                    if is_builtin
                                        && matches!(
                                            plugin.id.as_str(),
                                            "org.overdaw.fm-keys" | daw_plugins::DRUMS_ID
                                        )
                                        && ui.small_button("Preview").clicked()
                                    {
                                        let audio = if plugin.id == daw_plugins::DRUMS_ID {
                                            patch_preview::<daw_plugins::Drums>(
                                                36,
                                                params.unwrap_or_default(),
                                            )
                                        } else {
                                            patch_preview::<daw_plugins::FmKeys>(
                                                60,
                                                params.unwrap_or_default(),
                                            )
                                        };
                                        self.stop_sample_preview();
                                        self.send_command(Command::PreviewAudio(Some(Arc::new(
                                            audio,
                                        ))));
                                    }
                                    if let Some(t) =
                                        self.active_track_id().and_then(|id| self.project.track(id))
                                        && t.accepts_clips()
                                        && ui
                                            .small_button(format!("Replace on {}", t.name))
                                            .clicked()
                                    {
                                        preset_params = params;
                                        apply_to_selected = Some(plugin.clone());
                                    }
                                    if ui.small_button("New track").clicked() {
                                        preset_params = params;
                                        add_on_new_track = Some(plugin.clone());
                                    }
                                });
                                ui.separator();
                            });
                            continue;
                        }
                        ui.horizontal(|ui| {
                            let resp = ui
                                .add(
                                    egui::Button::new(if is_builtin {
                                        plugin.name.clone()
                                    } else {
                                        format!("{}  [{}]", plugin.name, plugin.format_name())
                                    })
                                    .min_size(egui::vec2(
                                        (ui.available_width() - 32.0).max(80.0),
                                        22.0,
                                    )),
                                )
                                .on_hover_text(
                                    plugin
                                        .description
                                        .as_deref()
                                        .unwrap_or("Click to insert on the selected channel"),
                                );
                            if resp.clicked() {
                                apply_to_selected = Some(plugin.clone());
                            }
                        });
                    }
                    ui.add_space(6.0);
                }
            });

        if let Some(plugin) = add_on_new_track {
            if self.project.tracks.len() < daw_core::MAX_TRACKS {
                let cfg = daw_core::ClapPluginConfig {
                    state_blob: preset_params
                        .and_then(|params| daw_plugins::preset_state(&plugin.id, params))
                        .unwrap_or_default()
                        .into(),
                    isolated: plugin.default_isolation(),
                    bundle_path: plugin.path.to_string_lossy().into_owned(),
                    plugin_id: plugin.id.clone(),
                    plugin_name: plugin.name.clone(),
                    ..Default::default()
                };
                self.edit(crate::edit::Sync::TRACKS, |app| {
                    if let Some(tid) = app.project.add_track(&plugin.name) {
                        if let Some(t) = app.project.track_mut(tid) {
                            t.clap_instrument = Some(cfg);
                        }
                        app.selected_track_id = Some(tid);
                        app.selected_clip = None;
                    }
                });
                self.bottom_tab = crate::BottomTab::Devices;
                self.set_status(
                    format!("Created track with {}", plugin.name),
                    false,
                    ui_time,
                );
            } else {
                self.set_status("Maximum tracks reached", true, ui_time);
            }
        } else if let Some(plugin) = apply_to_selected {
            if self.master_selected() && !want_inst {
                self.insert_master_effect(plugin, ui_time);
                return;
            }
            let Some(tid) = self.active_track_id() else {
                let message = if self.master_selected() {
                    format!("Select a track to load {}", plugin.name)
                } else {
                    format!("Add a track to load {}", plugin.name)
                };
                self.set_status(message, true, ui_time);
                return;
            };
            let cfg = daw_core::ClapPluginConfig {
                state_blob: preset_params
                    .and_then(|params| daw_plugins::preset_state(&plugin.id, params))
                    .unwrap_or_default()
                    .into(),
                isolated: plugin.default_isolation(),
                bundle_path: plugin.path.to_string_lossy().into_owned(),
                plugin_id: plugin.id.clone(),
                plugin_name: plugin.name.clone(),
                ..Default::default()
            };
            let mut mounted = false;
            self.edit(crate::edit::Sync::PLUGINS, |app| {
                if let Some(track) = app.project.track_mut(tid) {
                    if want_inst && track.accepts_clips() {
                        track.clap_instrument = Some(cfg);
                        mounted = true;
                    } else if !want_inst
                        && !track.is_frozen()
                        && track.clap_effects.len() < daw_core::MAX_TRACK_EFFECTS
                    {
                        track.clap_effects.push(cfg);
                        mounted = true;
                    }
                }
            });
            if mounted && !self.undo.last_edit_rejected {
                self.bottom_tab = crate::BottomTab::Devices;
                if !want_inst
                    && let Some(t) = self.project.track(tid)
                    && let Some(fx) = t.clap_effects.last()
                {
                    self.device_chain.reveal = Some((tid, fx.uid));
                    self.device_chain.insert_notice = Some((tid, fx.uid, ui_time + 5.));
                    self.set_status(
                        format!(
                            "{} on {} · Slot {}",
                            plugin.name,
                            t.name,
                            t.clap_effects.len()
                        ),
                        false,
                        ui_time,
                    );
                } else {
                    self.set_status(format!("Loaded {}", plugin.name), false, ui_time);
                }
            } else {
                self.set_status("Selected track cannot accept that plug-in", true, ui_time);
            }
        }
    }

    /// Stops any browser audition (engine preview) and clears preview state.
    pub(crate) fn stop_sample_preview(&mut self) {
        if self.samples.previewing.is_some() || self.samples.preview_pending.is_some() {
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
        if self
            .media_loader
            .request(path.clone(), crate::media::MediaUse::Preview)
        {
            self.samples.preview_pending = Some(path);
        }
    }

    /// Inserts `path` as a new audio clip at the playhead on the active track.
    fn insert_sample(&mut self, path: PathBuf, ui_time: f64) {
        self.stop_sample_preview();
        self.import_audio(path, ui_time);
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
                theme::segmented(
                    ui,
                    "library_browser_tab",
                    &mut self.samples.tab,
                    &[
                        (BrowserTab::Samples, "Samples"),
                        (BrowserTab::Instruments, "Inst"),
                        (BrowserTab::Effects, "FX"),
                        (BrowserTab::Templates, "Tmpl"),
                    ],
                    theme::Size::Small,
                );
                if matches!(self.samples.tab, BrowserTab::Samples) {
                    ui.add_space(2.0);
                    ui.label(
                        egui::RichText::new("Click to audition · double-click inserts at the playhead · drag onto a track")
                            .small()
                            .color(theme::palette::TEXT_MUTED),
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
                                    theme::Button::new("×")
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
                });

                ui.add_space(4.0);
                }
ui.horizontal(|ui| {
    let filter_resp = ui.add(
        egui::TextEdit::singleline(&mut self.samples.filter)
            .hint_text(match self.samples.tab {
                BrowserTab::Samples => "Search samples…",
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
                if matches!(self.samples.tab, BrowserTab::Samples) {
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
        .on_hover_text("Audition volume for sample previews (double-click = -6 dB)");
    if resp.changed() {
        self.samples.preview_gain = gain;
        self.send_command(Command::SetPreviewGain(gain));
    }
    ui.label(
        egui::RichText::new(crate::mixer::format_db(self.samples.preview_gain))
            .small()
            .monospace()
            .color(theme::palette::TEXT_FAINT),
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
                                    theme::role::ACCENT,
                                    theme::OnStyle::Tint,
                                )
                                .tooltip("Show only starred samples"),
                        )
                        .clicked()
                    {
                        self.samples.show_favorites_only = !self.samples.show_favorites_only;
                    }
                    if self.samples.is_scanning {
                        ui.spinner();
                        ui.label(
                            egui::RichText::new("Scanning…")
                                .small()
                                .color(theme::palette::TEXT_MUTED),
                        );
                    }
                });

                }
                match self.samples.tab {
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
                if ui
                    .add(egui::Button::new(&entry.name).min_size(egui::vec2(ui.available_width(), 22.0)))
                    .clicked()
                {
                    load_path = Some(entry.path.clone());
                }
            }
        });
    if let Some(path) = load_path {
        edited = self.add_track_from_template(&path, ui_time);
    }
}
                BrowserTab::Samples => {
                let files = self.samples.filtered();
                self.samples.dragging = false;
                // Up/Down steps the selection and auditions immediately,
                // scoped to when this browser actually owns focus (a press
                // inside the panel) so arrows elsewhere keep their meaning.
                if self.samples.has_focus
                    && crate::modal_focus::shortcuts_allowed(ui.ctx())
                    && !theme::slider_has_focus(ui.ctx())
                {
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
                egui::ScrollArea::vertical()
                    .id_salt("sample_browser_files")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if files.is_empty() {
                            ui.label(
                                egui::RichText::new(if self.samples.folders.is_empty() {
                                    "No folders yet — add one above."
                                } else {
                                    "No audio files found."
                                })
                                .small()
                                .color(theme::palette::TEXT_MUTED),
                            );
                            return;
                        }
                        for path in files {
                            let is_previewing = self.samples.previewing.as_deref()
                                == Some(path.as_path())
                                || self.samples.preview_pending.as_deref() == Some(path.as_path());
                            let is_selected = self.samples.selected.as_deref() == Some(path.as_path());
                            let marker = if is_previewing { "■ " } else { "  " };
                            let label = format!(
                                "{marker}{}",
                                path.file_name()
                                    .map(|name| name.to_string_lossy().into_owned())
                                    .unwrap_or_else(|| path.display().to_string())
                            );
                            let is_favorite = self.samples.favorites.contains(&path);
                            let resp = ui.horizontal(|ui| {
                                if ui
                                    .add(
                                        egui::Button::new(if is_favorite { "★" } else { "☆" })
                                    )
                                    .on_hover_text(if is_favorite {
                                        "Remove from favorites"
                                    } else {
                                        "Add to favorites"
                                    })
                                    .clicked()
                                {
                                    self.samples.toggle_favorite(&path);
                                }
                                ui.add(
                                    egui::Button::new(label)
                                        .selected(is_selected)
                                        .sense(egui::Sense::click_and_drag()),
                                )
                                .on_hover_text(path.display().to_string())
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
                }
                }
            });
        if let Some(resp) = panel_resp {
            self.samples.panel_rect = resp.response.rect;
        }
        if !open {
            self.set_sample_browser_open(false);
        }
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
        assert_eq!(browser.filtered(), vec![kick.clone()]);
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
