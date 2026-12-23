//! CLAP plug-in rack, discovery, and parameter editor.

use std::collections::HashMap;
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

use daw_core::ClapPluginConfig;
use daw_engine::DiscoveredClapPlugin;
use daw_engine::clap_host::{ClapPluginRole, ClapTrackCommand, LoadedClapPlugin};
use eframe::egui;

use crate::{ClapSlot, DawApp, MountedClapRecord, plugin_worker, theme, timeline};

/// A structural edit to a track's insert chain, applied after plug-in states are saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChainEdit {
    Remove,
    MoveUp,
    MoveDown,
}

/// Everything the app tracks about hosted CLAP plug-ins: the scanned catalog, live
/// instances and the track slots they are mounted in, and the open editor's state.
pub(crate) struct ClapHosting {
    /// One-shot jump from a Mixer strip's + FX action to its add slot.
    pub(crate) focus_add_insert: Option<u64>,
    pub(crate) last_editor_capture: f64,
    pub(crate) discovered: Vec<DiscoveredClapPlugin>,
    pub(crate) scan_rx: Option<mpsc::Receiver<Vec<DiscoveredClapPlugin>>>,
    /// A background scan already ran to relink foreign plug-in paths.
    pub(crate) auto_scanned: bool,
    /// A scan of the plug-in folders finished this session. Until then
    /// `discovered` holds only the built-ins.
    pub(crate) scanned: bool,
    pub(crate) editor_slot: Option<(u64, ClapPluginRole)>,
    pub(crate) param_filter: String,
    /// `(instance_id, fetched_at, params)` for the open CLAP editor. Listing parameters
    /// crosses the plugin ABI and allocates per parameter, so it is refreshed a few times
    /// a second instead of every frame.
    pub(crate) param_cache: Option<(u64, f64, Vec<daw_engine::ClapParamInfo>)>,
    pub(crate) instances: HashMap<u64, LoadedClapPlugin>,
    pub(crate) mounted: HashMap<ClapSlot, MountedClapRecord>,
    pub(crate) restarting: HashMap<u64, ClapSlot>,
    /// The last reload of each slot whose plug-in asked for one.
    pub(crate) retimed: HashMap<ClapSlot, Retimed>,
    pub(crate) inactive: Vec<(ClapSlot, LoadedClapPlugin)>,
    pub(crate) error: Option<String>,
    pub(crate) sync_pending: bool,
    /// Slots still waiting to mount: `sync_clap_plugins_to_engine` mounts
    /// within a per-frame time budget and `logic` continues the rest on
    /// the following frames, so opening a heavy project never freezes the
    /// window for every plug-in at once.
    pub(crate) mount_backlog: bool,
    /// Slots whose mount failed, with the `(bundle_path, plugin_id)` that
    /// failed. Backlog continuations skip them (no retry every frame);
    /// every normal sync clears this and retries, as before.
    pub(crate) failed_mounts: HashMap<ClapSlot, (String, String)>,
    /// Pre-mount safety checks of third-party plug-ins.
    pub(crate) probes: crate::plugin_probe::PluginProbes,
    /// Slots held back by a safety check: `(probe key, failure message)`;
    /// no message = the check is still running. Rebuilt on every sync.
    pub(crate) probe_held: HashMap<ClapSlot, (String, Option<String>)>,
    /// Factory presets for the open editor's plug-in (loaded on open).
    pub(crate) factory_presets: Vec<daw_engine::clap_host::FactoryPresetInfo>,
    /// User presets for the open editor's plug-in.
    pub(crate) user_presets: Vec<(String, Vec<u8>)>,
    /// Plug-in id the cached preset lists belong to.
    pub(crate) presets_for: Option<String>,
    /// Selected preset index in the combined factory+user list.
    pub(crate) preset_index: Option<usize>,
    /// Inline "save preset" name draft.
    pub(crate) preset_draft: String,
    pub(crate) preset_saving: bool,
}

/// A slot reloaded because its plug-in asked for new timing.
pub(crate) struct Retimed {
    pub(crate) plugin_id: String,
    /// The state it was reloaded with.
    pub(crate) state: std::sync::Arc<[u8]>,
    /// When, in UI time.
    pub(crate) at: f64,
    /// Reloads so far without a calm spell between them.
    pub(crate) reloads: u32,
    /// Its own window was open, and opens again once it is mounted.
    pub(crate) reopen_editor: bool,
    /// It asked again too soon; reload when the wait is over.
    pub(crate) waiting: bool,
}

impl Retimed {
    /// A request this long after the last reload stands on its own.
    pub(crate) const CALM_SECS: f64 = 60.0;

    /// How long after a reload the next one may come.
    pub(crate) fn wait_secs(&self) -> f64 {
        f64::from(1_u32 << self.reloads.clamp(1, 5)) / 2.0
    }
}

impl Default for ClapHosting {
    fn default() -> Self {
        Self {
            discovered: daw_engine::clap_host::builtin_clap_plugins(),
            scan_rx: None,
            auto_scanned: false,
            scanned: false,
            focus_add_insert: None,
            last_editor_capture: 0.,
            editor_slot: None,
            param_filter: String::new(),
            param_cache: None,
            instances: HashMap::new(),
            mounted: HashMap::new(),
            restarting: HashMap::new(),
            retimed: HashMap::new(),
            inactive: Vec::new(),
            error: None,
            sync_pending: false,
            mount_backlog: false,
            failed_mounts: HashMap::new(),
            probes: crate::plugin_probe::PluginProbes::load(
                crate::plugin_probe::PluginProbes::default_path(),
            ),
            probe_held: HashMap::new(),
            factory_presets: Vec::new(),
            user_presets: Vec::new(),
            presets_for: None,
            preset_index: None,
            preset_draft: String::new(),
            preset_saving: false,
        }
    }
}

impl DawApp {
    /// Scans the plug-in folders in the background unless a scan is already
    /// running; `poll_clap_scan` picks up the result. Returns whether it
    /// started one.
    pub(crate) fn start_plugin_scan(&mut self) -> bool {
        if self.clap.scan_rx.is_some() {
            return false;
        }
        let (tx, rx) = mpsc::channel();
        self.clap.scan_rx = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send(plugin_worker::scan());
        });
        true
    }

    pub(super) fn poll_clap_scan(&mut self, ctx: &egui::Context, ui_time: f64) {
        let Some(rx) = &self.clap.scan_rx else {
            return;
        };
        match rx.try_recv() {
            Ok(found) => {
                let count = found.len();
                self.clap.discovered = found;
                self.clap.scan_rx = None;
                self.clap.scanned = true;
                self.set_status(format!("Found {count} plug-ins"), false, ui_time);
                // Plug-ins that failed to load from a foreign path may now
                // resolve by ID; remount them.
                if self.relink_plugins_to_local_installs(ui_time) > 0 {
                    self.sync_clap_plugins_to_engine(Some(ui_time));
                }
            }
            Err(mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(50));
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.clap.scan_rx = None;
            }
        }
    }

    pub(super) fn draw_clap_rack_section(&mut self, ui: &mut egui::Ui, ui_time: f64) -> bool {
        let Some(track_id) = self.active_track_id() else {
            return false;
        };
        let sc_tracks: Vec<(u64, String)> = self
            .project
            .tracks
            .iter()
            .filter(|t| t.id != track_id && !t.is_return())
            .map(|t| (t.id, t.name.clone()))
            .collect();
        // Capture live insert states before draining `clap_effects` into the
        // local slot model: otherwise the project track appears empty and a
        // same-frame Replace/Remove snapshots the stale pre-drain blob.
        self.snapshot_clap_states_into_project();
        let Some(track) = self.project.track_mut(track_id) else {
            return false;
        };

        let mut retry = false;
        let scanning = self.clap.scan_rx.is_some();
        ui.horizontal(|ui| {
            ui.label(theme::micro_heading("Insert FX"));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if scanning {
                    ui.spinner();
                    ui.weak("Scanning…");
                } else if ui
                    .add(
                        theme::Button::new("Scan")
                            .small()
                            .kind(theme::Kind::Ghost)
                            .tooltip("Search the standard plug-in folders"),
                    )
                    .clicked()
                {
                    let (tx, rx) = mpsc::channel();
                    self.clap.scan_rx = Some(rx);
                    std::thread::spawn(move || {
                        let _ = tx.send(plugin_worker::scan());
                    });
                }
                if self.clap.error.is_some()
                    && ui.add(theme::Button::new("Retry").small()).clicked()
                {
                    retry = true;
                }
            });
        });

        let mut changed = false;
        let mut open_editor: Option<(u64, ClapPluginRole)> = None;
        let mut toggle_window: Option<(u64, String)> = None;
        let track_name = track.name.clone();
        // The chain is edited as a list of optional slots: each existing effect, plus an
        // empty "add" slot while there is room. Removing or reordering is applied after the
        // loop so plug-in states can be saved first (their slot indices change).
        let effect_count = track.clap_effects.len();
        // Which plug-in sits in each automation slot before this frame's edits.
        let mut effect_slots: Vec<Option<ClapPluginConfig>> =
            track.clap_effects.drain(..).map(Some).collect();
        if effect_slots.len() < daw_core::MAX_TRACK_EFFECTS {
            effect_slots.push(None);
        }
        let mut chain_edit: Option<(usize, ChainEdit)> = None;
        for (index, slot) in effect_slots.iter_mut().enumerate() {
            let role = ClapPluginRole::Effect(index as u8);
            if index < effect_count {
                let Some(cfg) = slot.as_mut() else {
                    continue;
                };
                let mounted = self.clap.mounted.contains_key(&(track_id, role));
                let instance_id = self
                    .clap
                    .mounted
                    .get(&(track_id, role))
                    .map(|record| record.instance_id);
                let window = instance_id
                    .and_then(|id| self.clap.instances.get_mut(&id))
                    .map(|loaded| (loaded.has_editor(), loaded.editor_open()));
                let mut replacement = None;
                egui::Frame::new()
                    .fill(theme::palette::BG0)
                    .corner_radius(egui::CornerRadius::same(8))
                    .inner_margin(egui::Margin::symmetric(8, 6))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let mut active = !cfg.bypassed;
                            let active_label = if active { "Active" } else { "Bypassed" };
                            if ui
                                .add(
                                    theme::Switch::new(&mut active)
                                        .text(active_label)
                                        .tooltip("Insert effect active"),
                                )
                                .changed()
                            {
                                cfg.bypassed = !active;
                                changed = true;
                            }
                            let plugin_name = if cfg.plugin_name.is_empty() {
                                cfg.plugin_id.clone()
                            } else {
                                cfg.plugin_name.clone()
                            };
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(plugin_name)
                                        .family(theme::semibold())
                                        .size(13.0)
                                        .color(theme::palette::TEXT),
                                )
                                .truncate(),
                            );
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let menu_resp = ui.add(
                                    theme::Button::icon(theme::Icon::MoreVert)
                                        .small()
                                        .kind(theme::Kind::Ghost)
                                        .accessible_label("Insert effect controls")
                                        .tooltip("Insert effect controls"),
                                );
                                egui::Popup::menu(&menu_resp).show(|ui| {
                                    ui.set_min_width(210.0);
                                    theme::menu_button(
                                        ui,
                                        theme::Button::new("Replace…").small(),
                                        |ui| {
                                            let mut any = false;
                                            for plugin in self
                                                .clap
                                                .discovered
                                                .iter()
                                                .filter(|plugin| plugin.is_effect)
                                            {
                                                any = true;
                                                let selected = cfg.plugin_id == plugin.id
                                                    && Path::new(&cfg.bundle_path) == plugin.path;
                                                if ui
                                                    .selectable_label(selected, &plugin.name)
                                                    .on_hover_text(
                                                        if daw_engine::clap_host::is_builtin_bundle(&plugin.path) {
                                                            format!(
                                                                "Built into OverDAW. {}",
                                                                plugin.description.as_deref().unwrap_or_default()
                                                            )
                                                        } else {
                                                            plugin.path.display().to_string()
                                                        },
                                                    )
                                                    .clicked()
                                                    && !selected
                                                {
                                                    replacement = Some(Some(ClapPluginConfig {
                                                        isolated: plugin.default_isolation(),
                                                        bundle_path: plugin.path.to_string_lossy().into_owned(),
                                                        plugin_id: plugin.id.clone(),
                                                        plugin_name: plugin.name.clone(),
                                                        ..ClapPluginConfig::default()
                                                    }));
                                                    ui.close();
                                                }
                                            }
                                            if !any {
                                                ui.weak("No effects listed. Use Scan to search the plug-in folders.");
                                            }
                                        },
                                    );
                                    let has_sidechain = cfg.plugin_id == "org.overdaw.compressor"
                                        || self.clap.discovered.iter().any(|plugin| {
                                            plugin.id == cfg.plugin_id
                                                && plugin.has_sidechain
                                        })
                                        || instance_id.is_some_and(|id| {
                                            self.clap
                                                .instances
                                                .get(&id)
                                                .is_some_and(|loaded| loaded.has_sidechain())
                                        });
                                    if has_sidechain {
                                        let current_name = cfg
                                            .sidechain_track_id
                                            .and_then(|sid| {
                                                sc_tracks
                                                    .iter()
                                                    .find(|(id, _)| *id == sid)
                                                    .map(|(_, name)| name.clone())
                                            })
                                            .unwrap_or_else(|| "None".to_owned());
                                        theme::menu_button(
                                            ui,
                                            theme::Button::new(format!(
                                                "Sidechain Input ▸ {current_name}"
                                            ))
                                            .small(),
                                            |ui| {
                                                ui.set_min_width(190.0);
                                                if ui
                                                    .selectable_label(
                                                        cfg.sidechain_track_id.is_none(),
                                                        "None",
                                                    )
                                                    .clicked()
                                                {
                                                    cfg.sidechain_track_id = None;
                                                    changed = true;
                                                    ui.close();
                                                }
                                                for (sid, sname) in &sc_tracks {
                                                    if ui
                                                        .selectable_label(
                                                            cfg.sidechain_track_id == Some(*sid),
                                                            sname,
                                                        )
                                                        .clicked()
                                                    {
                                                        cfg.sidechain_track_id = Some(*sid);
                                                        changed = true;
                                                        ui.close();
                                                    }
                                                }
                                            },
                                        );
                                    }
                                    if ui
                                        .add_enabled(
                                            index > 0,
                                            egui::Button::new(
                                                egui::RichText::new("Move Earlier").color(
                                                    if index > 0 {
                                                        theme::palette::TEXT
                                                    } else {
                                                        theme::palette::TEXT_FAINT
                                                    },
                                                ),
                                            ),
                                        )
                                        .clicked()
                                    {
                                        chain_edit = Some((index, ChainEdit::MoveUp));
                                        ui.close();
                                    }
                                    if ui
                                        .add_enabled(
                                            index + 1 < effect_count,
                                            egui::Button::new(
                                                egui::RichText::new("Move Later").color(
                                                    if index + 1 < effect_count {
                                                        theme::palette::TEXT
                                                    } else {
                                                        theme::palette::TEXT_FAINT
                                                    },
                                                ),
                                            ),
                                        )
                                        .clicked()
                                    {
                                        chain_edit = Some((index, ChainEdit::MoveDown));
                                        ui.close();
                                    }
                                    ui.separator();
                                    if ui
                                        .add(egui::Button::new(
                                            egui::RichText::new("Remove Insert")
                                                .color(theme::role::ON_DANGER_CONTAINER),
                                        ))
                                        .clicked()
                                    {
                                        chain_edit = Some((index, ChainEdit::Remove));
                                        ui.close();
                                    }
                                });
                            });
                        });
                        ui.horizontal_wrapped(|ui| {
                            use theme::{Button, Icon, OnStyle};
                            let (has_window, window_open) = window.unwrap_or((false, false));
                            if ui
                                .add_enabled(
                                    has_window,
                                    Button::new("Window")
                                        .with_icon(Icon::Window)
                                        .small()
                                        .toggled(window_open, theme::role::ACCENT, OnStyle::Tint),
                                )
                                .on_hover_text("Show or hide the plug-in's own editor window")
                                .on_disabled_hover_text(if mounted {
                                    "Native window unavailable. Use Parameters…"
                                } else {
                                    "Audio output must be active to open the plug-in"
                                })
                                .clicked()
                                && let Some(id) = instance_id
                            {
                                let name = if cfg.plugin_name.is_empty() {
                                    &cfg.plugin_id
                                } else {
                                    &cfg.plugin_name
                                };
                                toggle_window = Some((
                                    id,
                                    format!("{name} — {track_name} (Insert {})", index + 1),
                                ));
                            }
                            if ui
                                .add_enabled(mounted, Button::new("Parameters…").small())
                                .on_hover_text("Edit this plug-in's parameters as sliders")
                                .on_disabled_hover_text("Audio output must be active to edit plugin")
                                .clicked()
                            {
                                open_editor = Some((track_id, role));
                            }

                        });
                    });
                if let Some(config) = replacement {
                    *slot = config;
                    changed = true;
                }
            } else {
                // The empty add slot: one full-width dashed button.
                let resp = theme::dashed_button(ui, "Add Insert Effect…");
                if self.clap.focus_add_insert.take() == Some(track_id) {
                    resp.request_focus();
                    resp.scroll_to_me(Some(egui::Align::Center));
                }
                let mut replacement = None;
                egui::Popup::menu(&resp).show(|ui| {
                    ui.set_min_width(220.0);
                    let mut any = false;
                    for plugin in self
                        .clap
                        .discovered
                        .iter()
                        .filter(|plugin| plugin.is_effect)
                    {
                        any = true;
                        if ui
                            .selectable_label(false, &plugin.name)
                            .on_hover_text(
                                if daw_engine::clap_host::is_builtin_bundle(&plugin.path) {
                                    format!(
                                        "Built into OverDAW. {}",
                                        plugin.description.as_deref().unwrap_or_default()
                                    )
                                } else {
                                    plugin.path.display().to_string()
                                },
                            )
                            .clicked()
                        {
                            replacement = Some(Some(ClapPluginConfig {
                                isolated: plugin.default_isolation(),
                                bundle_path: plugin.path.to_string_lossy().into_owned(),
                                plugin_id: plugin.id.clone(),
                                plugin_name: plugin.name.clone(),
                                ..ClapPluginConfig::default()
                            }));
                            ui.close();
                        }
                    }
                    if !any {
                        ui.weak("No effects listed. Use Scan to search the plug-in folders.");
                    }
                });
                if let Some(config) = replacement {
                    *slot = config;
                    changed = true;
                }
            }
        }

        // Put the edited slots back on the track, then apply any remove / reorder.
        // Snapshot live state first so a same-frame replacement's undo
        // restores the replaced plug-in's settings, not stale blobs.
        self.snapshot_clap_states_into_project();
        if let Some(track) = self.project.track_mut(track_id) {
            track.clap_effects = effect_slots.into_iter().flatten().collect();
        }
        // A replaced plug-in is a new instance (uid 0): lanes, modulator
        // targets and MIDI mappings of the old one are dropped by uid.
        self.project.normalize_plugin_refs();
        if let Some((index, edit)) = chain_edit {
            self.snapshot_clap_states_into_project();
            if let Some(track) = self.project.track_mut(track_id) {
                let len = track.clap_effects.len();
                match edit {
                    ChainEdit::Remove if index < len => {
                        match self.clap.editor_slot {
                            Some((owner, daw_engine::clap_host::ClapPluginRole::Effect(i)))
                                if owner == track_id && usize::from(i) == index =>
                            {
                                self.clap.editor_slot = None;
                            }
                            Some((owner, daw_engine::clap_host::ClapPluginRole::Effect(i)))
                                if owner == track_id && usize::from(i) > index =>
                            {
                                self.clap.editor_slot = Some((
                                    track_id,
                                    daw_engine::clap_host::ClapPluginRole::Effect(i - 1),
                                ));
                            }
                            _ => {}
                        }
                        track.clap_effects.remove(index);
                    }
                    ChainEdit::MoveUp if index > 0 && index < len => {
                        match self.clap.editor_slot {
                            Some((owner, daw_engine::clap_host::ClapPluginRole::Effect(i)))
                                if owner == track_id && usize::from(i) == index =>
                            {
                                self.clap.editor_slot = Some((
                                    track_id,
                                    daw_engine::clap_host::ClapPluginRole::Effect(
                                        (index - 1) as u8,
                                    ),
                                ));
                            }
                            Some((owner, daw_engine::clap_host::ClapPluginRole::Effect(i)))
                                if owner == track_id && usize::from(i) == index - 1 =>
                            {
                                self.clap.editor_slot = Some((
                                    track_id,
                                    daw_engine::clap_host::ClapPluginRole::Effect(index as u8),
                                ));
                            }
                            _ => {}
                        }
                        track.clap_effects.swap(index - 1, index);
                    }
                    ChainEdit::MoveDown if index + 1 < len => {
                        match self.clap.editor_slot {
                            Some((owner, daw_engine::clap_host::ClapPluginRole::Effect(i)))
                                if owner == track_id && usize::from(i) == index =>
                            {
                                self.clap.editor_slot = Some((
                                    track_id,
                                    daw_engine::clap_host::ClapPluginRole::Effect(
                                        (index + 1) as u8,
                                    ),
                                ));
                            }
                            Some((owner, daw_engine::clap_host::ClapPluginRole::Effect(i)))
                                if owner == track_id && usize::from(i) == index + 1 =>
                            {
                                self.clap.editor_slot = Some((
                                    track_id,
                                    daw_engine::clap_host::ClapPluginRole::Effect(index as u8),
                                ));
                            }
                            _ => {}
                        }
                        track.clap_effects.swap(index, index + 1);
                    }
                    _ => {}
                }
                changed = true;
            }
            // References follow their plug-in by uid through the reorder;
            // the removed insert's references are dropped.
            self.project.normalize_plugin_refs();
        }
        if let Some(slot) = open_editor {
            self.clap.editor_slot = Some(slot);
        }
        if let Some((id, title)) = toggle_window {
            self.toggle_clap_window(id, &title, ui_time);
        }
        if changed || retry {
            self.sync_clap_plugins_to_engine(Some(ui_time));
        }
        if changed {
            // Parameter lanes follow their plug-ins through the chain.
            self.sync_sequence_to_engine();
            // Modulators target plug-in slots too; without this they keep
            // pointing at the pre-reorder slot until an unrelated edit.
            self.sync_modulators_to_engine();
        }
        if let Some(err) = &self.clap.error {
            ui.colored_label(ui.visuals().error_fg_color, err);
        }
        changed
    }

    /// Shows or hides a mounted plug-in's native editor window by instance id.
    pub(super) fn toggle_clap_window(&mut self, id: u64, title: &str, ui_time: f64) {
        if let Some(loaded) = self.clap.instances.get_mut(&id) {
            if loaded.editor_open() {
                loaded.close_editor();
            } else if let Err(err) = loaded.open_editor(title) {
                let message = format!("{}: {err}", loaded.plugin_name);
                self.clap.error = Some(message.clone());
                self.set_status(message, true, ui_time);
            }
        }
    }

    /// "Load SoundFont…" row for the GM Player, shown in both the device
    /// chain and the floating Parameters window. Swapping the file keeps
    /// every other GM setting (program, bank, mix) from the current blob.
    pub(super) fn draw_gm_soundfont_controls(
        &mut self,
        ui: &mut egui::Ui,
        track_id: u64,
        role: ClapPluginRole,
        cfg: &daw_core::ClapPluginConfig,
        _ui_time: f64,
    ) -> bool {
        if cfg.plugin_id != daw_plugins::GM_PLAYER_ID {
            return false;
        }
        let mut pick_requested = false;
        ui.horizontal(|ui| {
            let stored = daw_plugins::gm_soundfont_path(&cfg.state_blob);
            let label = stored.as_deref().unwrap_or("No SoundFont stored");
            ui.label(
                egui::RichText::new(label)
                    .small()
                    .color(ui.visuals().weak_text_color()),
            )
            .on_hover_text(
                stored
                    .as_deref()
                    .unwrap_or("Automatic discovery will load a SoundFont when one is installed"),
            );
            if ui
                .button("Load SoundFont…")
                .on_hover_text("Choose a .sf2 file for this GM Player")
                .clicked()
            {
                // Non-blocking: the synchronous dialog froze the UI
                // (and the audio thread's UI-state updates) until it
                // closed. The async picker applies via
                // `load_gm_soundfont` when it returns.
                pick_requested = true;
            }
        });
        if pick_requested {
            self.files.picker = Some(crate::project_files::FilePicker::LoadGmSoundFont(
                track_id, role,
            ));
        }
        false
    }

    /// Applies a SoundFont picked asynchronously for the GM Player at
    /// (`track_id`, `role`): preserves the slot's current GM settings
    /// from its live blob (re-read here, since the picker may have been
    /// open while the slot changed) and swaps only the file path.
    pub(super) fn load_gm_soundfont(
        &mut self,
        track_id: u64,
        role: ClapPluginRole,
        path: &std::path::Path,
        ui_time: f64,
    ) {
        let slot = match role {
            ClapPluginRole::Instrument => None,
            ClapPluginRole::Effect(index) => Some(usize::from(index)),
        };
        let current_blob: Option<std::sync::Arc<[u8]>> = if track_id == daw_core::MASTER_BUS_ID {
            slot.and_then(|index| self.project.master_effects.get(index))
                .filter(|cfg| cfg.plugin_id == daw_plugins::GM_PLAYER_ID)
                .map(|cfg| cfg.state_blob.clone())
        } else {
            self.project.track(track_id).and_then(|track| match slot {
                None => track
                    .clap_instrument
                    .as_ref()
                    .filter(|cfg| cfg.plugin_id == daw_plugins::GM_PLAYER_ID)
                    .map(|cfg| cfg.state_blob.clone()),
                Some(index) => track
                    .clap_effects
                    .get(index)
                    .filter(|cfg| cfg.plugin_id == daw_plugins::GM_PLAYER_ID)
                    .map(|cfg| cfg.state_blob.clone()),
            })
        };
        let Some(current_blob) = current_blob else {
            self.set_status(
                "SoundFont not loaded: the GM Player slot changed while the \
                 picker was open",
                true,
                ui_time,
            );
            return;
        };
        if let Err(error) = daw_plugins::gm_player::validate_soundfont(path) {
            self.set_status(format!("SoundFont not loaded: {error}"), true, ui_time);
            return;
        }
        let (program, drum_mode, bank, reverb, chorus, level) =
            daw_plugins::gm_state_params(&current_blob);
        let blob: Vec<u8> = daw_plugins::pack_gm_state(
            &path.to_string_lossy(),
            program,
            drum_mode,
            bank,
            reverb,
            chorus,
            level,
        );
        self.edit(crate::edit::Sync::PLUGINS, |app| {
            let slot = match role {
                ClapPluginRole::Instrument => None,
                ClapPluginRole::Effect(index) => Some(usize::from(index)),
            };
            if track_id == daw_core::MASTER_BUS_ID {
                if let Some(index) = slot
                    && let Some(master_cfg) = app.project.master_effects.get_mut(index)
                {
                    master_cfg.state_blob = blob.clone().into();
                }
            } else if let Some(track) = app.project.track_mut(track_id) {
                match slot {
                    None => {
                        if let Some(inst) = &mut track.clap_instrument {
                            inst.state_blob = blob.clone().into();
                        }
                    }
                    Some(index) => {
                        if let Some(fx) = track.clap_effects.get_mut(index) {
                            fx.state_blob = blob.clone().into();
                        }
                    }
                }
            }
        });
        self.set_status(
            format!("SoundFont loaded: {}", path.display()),
            false,
            ui_time,
        );
    }

    pub(super) fn draw_clap_editor_window(&mut self, ctx: &egui::Context, ui_time: f64) {
        let Some((track_id, role)) = self.clap.editor_slot else {
            return;
        };
        if self
            .project
            .track(track_id)
            .is_some_and(daw_core::Track::is_frozen)
        {
            self.clap.editor_slot = None;
            return;
        }
        let Some(rec) = self.clap.mounted.get(&(track_id, role)) else {
            self.clap.editor_slot = None;
            return;
        };
        let instance_id = rec.instance_id;
        let plugin_id = rec.config.plugin_id.clone();
        let child_exited = self
            .clap
            .instances
            .get(&instance_id)
            .is_some_and(|loaded| loaded.child_exited());
        // Lazily load factory + user presets when the editor opens on a plug-in.
        if self.clap.presets_for.as_deref() != Some(plugin_id.as_str()) {
            self.clap.factory_presets = daw_engine::clap_host::factory_presets(&plugin_id);
            self.clap.user_presets = load_user_presets(&plugin_id);
            self.clap.presets_for = Some(plugin_id.clone());
            self.clap.preset_index = None;
            self.clap.preset_saving = false;
        }
        let plugin_name = if rec.config.plugin_name.is_empty() {
            rec.config.plugin_id.clone()
        } else {
            rec.config.plugin_name.clone()
        };
        let track_name = if track_id == daw_core::MASTER_BUS_ID {
            "Master".to_owned()
        } else {
            self.project
                .track(track_id)
                .map(|t| t.name.clone())
                .unwrap_or_else(|| format!("Track {track_id}"))
        };
        let role_label = match role {
            ClapPluginRole::Instrument => "Instrument",
            ClapPluginRole::Effect(_) => "Insert Effect",
        };
        const PARAM_REFRESH_SECS: f64 = 0.25;
        let stale = self
            .clap
            .param_cache
            .as_ref()
            .is_none_or(|(id, fetched, _)| {
                // Mid-drag, a fresh read could return the value before the audio thread
                // applied the edit and make the slider jump back.
                *id != instance_id
                    || (!self
                        .edits
                        .param_gesture_active(crate::edit::ParamGestureKey::ClapWindow.key())
                        && ui_time - fetched >= PARAM_REFRESH_SECS)
            });
        if stale {
            let fresh = self
                .clap
                .instances
                .get_mut(&instance_id)
                .map(|loaded| loaded.list_params())
                .unwrap_or_default();
            self.clap.param_cache = Some((instance_id, ui_time, fresh));
        }
        let (fetched_at, mut params) = self
            .clap
            .param_cache
            .take()
            .map_or((ui_time, Vec::new()), |(_, fetched, params)| {
                (fetched, params)
            });

        let mut open = true;
        let mut bypass_changed = false;
        let mut preset_apply_index: Option<usize> = None;
        let mut save_preset_requested = false;
        let mut edited_params: Vec<(u32, f64)> = Vec::new();
        let mut midi_learn_param: Option<u32> = None;
        let mut reset_param: Option<(u32, f64)> = None;
        let mut param_held = false;
        let mut automate: Option<daw_core::ParamLane> = None;
        let automation_slot = match role {
            ClapPluginRole::Instrument => 0,
            ClapPluginRole::Effect(i) => i + 1,
        };
        let automated: Vec<(u32, bool)> = if track_id == daw_core::MASTER_BUS_ID {
            self.project
                .master_param_automation
                .iter()
                .filter(|p| p.slot == automation_slot)
                .map(|p| (p.param_id, p.lane.is_active()))
                .collect()
        } else {
            self.project
                .track(track_id)
                .map(|t| {
                    t.param_automation
                        .iter()
                        .filter(|p| p.slot == automation_slot)
                        .map(|p| (p.param_id, p.lane.is_active()))
                        .collect()
                })
                .unwrap_or_default()
        };

        egui::Window::new(format!("{plugin_name} ({track_name} · {role_label})"))
            .id(crate::modal_focus::Window::Plugin.id())
            .open(&mut open)
            .collapsible(false)
            .default_width(380.0)
            .max_height((ctx.input(|i| i.content_rect().height()) - 100.0).max(200.0))
            .show(ctx, |ui| {
                if child_exited {
                    ui.colored_label(theme::role::DANGER,
                        "The isolated plug-in exited or stopped responding. Reloading discards edits made since the last successful snapshot.");
                    if ui.button("Reload last captured state").clicked()
                        && let Some(ch) = &mut self.audio.engine
                    {
                        ch.clap_cmd_tx.send(daw_engine::clap_host::ClapTrackCommand::SetNode {
                            track_id, role, node: None,
                        });
                        self.clap.mounted.remove(&(track_id, role));
                        self.clap.param_cache = None;
                        self.sync_clap_plugins_to_engine(Some(ui_time));
                    }
                    return;
                }
                if plugin_id == daw_plugins::GM_PLAYER_ID {
                    let gm_cfg = if track_id == daw_core::MASTER_BUS_ID {
                        match role {
                            ClapPluginRole::Effect(index) => self
                                .project
                                .master_effects
                                .get(usize::from(index))
                                .cloned(),
                            ClapPluginRole::Instrument => None,
                        }
                    } else {
                        self.project.track(track_id).and_then(|track| match role {
                            ClapPluginRole::Instrument => track.clap_instrument.clone(),
                            ClapPluginRole::Effect(index) => {
                                track.clap_effects.get(usize::from(index)).cloned()
                            }
                        })
                    };
                    if let Some(gm_cfg) = gm_cfg {
                        self.draw_gm_soundfont_controls(ui, track_id, role, &gm_cfg, ui_time);
                        ui.separator();
                    }
                }
                // Preset bar: factory + user presets, prev/next, save, and
                // (for the sampler) loading an audio file as the sample.
                {
                    let factory_count = self.clap.factory_presets.len();
                    let total = factory_count + self.clap.user_presets.len();
                    let current_name = self
                        .clap
                        .preset_index
                        .filter(|&index| index < total)
                        .map_or_else(
                            || "Preset…".to_owned(),
                            |index| {
                                if index < factory_count {
                                    self.clap.factory_presets[index].name.clone()
                                } else {
                                    self.clap.user_presets[index - factory_count].0.clone()
                                }
                            },
                        );
                    ui.horizontal(|ui| {
                        ui.label("Preset:");
                        let mut chosen: Option<usize> = None;
                        theme::Dropdown::new("clap_preset", current_name)
                            .small()
                            .width(150.0)
                            .tooltip("Factory and user presets for this plug-in")
                            .show(ui, |ui| {
                                for (index, preset) in
                                    self.clap.factory_presets.iter().enumerate()
                                {
                                    if ui
                                        .selectable_label(
                                            self.clap.preset_index == Some(index),
                                            &preset.name,
                                        )
                                        .clicked()
                                    {
                                        chosen = Some(index);
                                        ui.close();
                                    }
                                }
                                if !self.clap.user_presets.is_empty() {
                                    ui.separator();
                                    ui.label("User");
                                }
                                for (offset, (name, _)) in
                                    self.clap.user_presets.iter().enumerate()
                                {
                                    let index = factory_count + offset;
                                    if ui
                                        .selectable_label(
                                            self.clap.preset_index == Some(index),
                                            name,
                                        )
                                        .clicked()
                                    {
                                        chosen = Some(index);
                                        ui.close();
                                    }
                                }
                                if total == 0 {
                                    ui.weak("No presets available for this plug-in.");
                                }
                            });
                        if let Some(index) = chosen {
                            self.clap.preset_index = Some(index);
                            preset_apply_index = Some(index);
                        }
                        if total > 0 {
                            if ui
                                .add(theme::Button::new("<").small().tooltip("Previous preset"))
                                .clicked()
                            {
                                let next = match self.clap.preset_index {
                                    Some(index) if index > 0 => index - 1,
                                    _ => total - 1,
                                };
                                self.clap.preset_index = Some(next);
                                preset_apply_index = Some(next);
                            }
                            if ui
                                .add(theme::Button::new(">").small().tooltip("Next preset"))
                                .clicked()
                            {
                                let next = match self.clap.preset_index {
                                    Some(index) => (index + 1) % total,
                                    None => 0,
                                };
                                self.clap.preset_index = Some(next);
                                preset_apply_index = Some(next);
                            }
                        }
                        if plugin_id == "org.overdaw.sampler"
                            && ui
                                .add(
                                    theme::Button::new("Load Sample…")
                                        .small()
                                        .tooltip("Replace the sampler's audio with a WAV/FLAC/MP3/OGG file"),
                                )
                                .clicked()
                        {
                            self.files.picker = Some(
                                crate::project_files::FilePicker::LoadSampleAudio(track_id, role),
                            );
                        }
                        if ui
                            .add(
                                theme::Button::new("Save Preset…")
                                    .small()
                                    .tooltip("Save the plug-in's current state as a user preset"),
                            )
                            .clicked()
                        {
                            self.clap.preset_saving = !self.clap.preset_saving;
                        }
                    });
                    if self.clap.preset_saving {
                        ui.horizontal(|ui| {
                            ui.label("Name:");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.clap.preset_draft)
                                    .desired_width(160.0)
                                    .hint_text("Preset name"),
                            );
                            if ui.add(theme::Button::primary("Save").small()).clicked() {
                                save_preset_requested = true;
                            }
                        });
                    }
                    ui.separator();
                }
                ui.horizontal(|ui| {
                    if let Some(cfg) =
                        project_plugin_slot_mut(&mut self.project, track_id, role)
                    {
                        bypass_changed = ui
                            .add(theme::Switch::new(&mut cfg.bypassed).text("Bypass"))
                            .changed();
                    }
                    ui.separator();
                    ui.label("Filter:");
                    ui.text_edit_singleline(&mut self.clap.param_filter);
                });
                ui.separator();

                if params.is_empty() {
                    ui.weak("This plug-in exposes no editable parameters.");
                } else {
                    let needle = self.clap.param_filter.trim().to_ascii_lowercase();
                    egui::ScrollArea::vertical()
                        .id_salt("clap_param_editor_scroll")
                        .show(ui, |ui| {
                            for p in &mut params {
                                if !needle.is_empty()
                                    && !p.name.to_ascii_lowercase().contains(&needle)
                                    && !p.module.to_ascii_lowercase().contains(&needle)
                                {
                                    continue;
                                }
                                let title = if p.module.is_empty() {
                                    p.name.clone()
                                } else {
                                    format!("{} / {}", p.module, p.name)
                                };
                                ui.horizontal(|ui| {
                                    let lane = automated.iter().find(|(id, _)| *id == p.id).map(|(_, active)| *active);
                                    let tip = match lane {
                                        Some(true) => "Automated (Read): show its lane in the arrangement",
                                        Some(false) => "Has an automation lane (Off): show it in the arrangement",
                                        None => "Automate this parameter: adds a lane to the track in the arrangement",
                                    };
                                    let mut auto_btn = theme::Button::icon(theme::Icon::Automation).small().tooltip(tip);
                                    if let Some(active) = lane {
                                        auto_btn = auto_btn.toggled(
                                            true,
                                            theme::role::AUTO_PARAM,
                                            if active { theme::OnStyle::Solid } else { theme::OnStyle::Tint },
                                        );
                                    }
                                    let auto_enabled = !p.is_readonly;
                                    if ui.add_enabled(auto_enabled, auto_btn).clicked() {
                                        let mut lane = daw_core::ParamLane { plugin_uid: 0,
                                            slot: automation_slot,
                                            param_id: p.id,
                                            name: p.name.clone(),
                                            min: p.min_value,
                                            max: p.max_value,
                                            stepped: p.is_stepped,
                                            lane: daw_core::AutomationLane { enabled: true, points: Vec::new() },
                                        };
                                        let start = lane.normalize(p.value);
                                        lane.lane.insert_point(0, start);
                                        automate = Some(lane);
                                    }
                                    ui.add_sized([140.0, 20.0], egui::Label::new(title).truncate());
                                    let mut val = p.value;
                                    let changed = if p.is_stepped
                                        && (p.min_value - 0.0).abs() < 1e-6
                                        && (p.max_value - 1.0).abs() < 1e-6
                                    {
                                        let mut on = val >= 0.5;
                                        let resp = ui.add_enabled(
                                            !p.is_readonly,
                                            egui::Checkbox::without_text(&mut on),
                                        );
                                        if self.midi_learn.mode {
                                            let target = daw_core::MidiLearnTarget::ClapParam {
                                                track_id,
                                                slot: automation_slot,
                                                param_id: p.id,
                                                plugin_uid: 0,
                                            };
                                            crate::midi_learn::paint_learn_overlay(
                                                ui,
                                                resp.rect,
                                                self.midi_learn.target.as_ref() == Some(&target),
                                                crate::midi_learn::mapping_badge_for(
                                                    &self.project,
                                                    &target,
                                                )
                                                .as_deref(),
                                            );
                                            if resp.clicked() {
                                                midi_learn_param = Some(p.id);
                                            }
                                        }
                                        if resp.changed() {
                                            val = if on { 1.0 } else { 0.0 };
                                            true
                                        } else {
                                            false
                                        }
                                    } else {
                                        let mut val_f = val as f32;
                                        let live = crate::midi_learn::param_live_value(
                                            &self.project,
                                            track_id,
                                            automation_slot,
                                            p.id,
                                            self.transport.playhead_tick,
                                        );
                                        let mut slider = theme::Slider::new(
                                            &mut val_f,
                                            (p.min_value as f32)..=(p.max_value as f32),
                                        )
                                        .reset(p.default_value as f32)
                                        .width((ui.available_width() - 90.0).max(60.0))
                                        .label(p.name.clone());
                                        if p.is_stepped {
                                            slider = slider.step_by(1.0);
                                        }
                                        if let Some(live) = live {
                                            slider = slider
                                                .automation(Some(theme::role::AUTO_PARAM))
                                                .live_value(Some(live));
                                        }
                                        let resp = ui.add_enabled(!p.is_readonly, slider);
                                        if !p.is_readonly {
                                            let param_id = p.id;
                                            let default_value = p.default_value;
                                            resp.context_menu(|ui| {
                                                if ui.button("MIDI Learn Parameter").clicked() {
                                                    midi_learn_param = Some(param_id);
                                                    ui.close();
                                                }
                                                if ui.button("Reset to Default").clicked() {
                                                    reset_param = Some((param_id, default_value));
                                                    ui.close();
                                                }
                                            });
                                        }
                                        if self.midi_learn.mode {
                                            let target = daw_core::MidiLearnTarget::ClapParam {
                                                track_id,
                                                slot: automation_slot,
                                                param_id: p.id,
                                                plugin_uid: 0,
                                            };
                                            crate::midi_learn::paint_learn_overlay(
                                                ui,
                                                resp.rect,
                                                self.midi_learn.target.as_ref() == Some(&target),
                                                crate::midi_learn::mapping_badge_for(
                                                    &self.project,
                                                    &target,
                                                )
                                                .as_deref(),
                                            );
                                            if resp.clicked() {
                                                midi_learn_param = Some(p.id);
                                            }
                                        }
                                        let primary_held = resp.is_pointer_button_down_on()
                                            && ui.input(|i| i.pointer.primary_down());
                                        param_held |= primary_held || resp.dragged();
                                        if resp.changed() {
                                            val = f64::from(val_f);
                                        }
                                        if resp.dragged() || primary_held {
                                            let normalize = |value: f64| {
                                                if p.max_value > p.min_value {
                                                    ((value - p.min_value)
                                                        / (p.max_value - p.min_value))
                                                        .clamp(0.0, 1.0)
                                                        as f32
                                                } else {
                                                    0.0
                                                }
                                            };
                                            let kind = crate::auto_write::AutoLaneKind::Param {
                                                slot: automation_slot,
                                                param_id: p.id,
                                                min: p.min_value,
                                                max: p.max_value,
                                                stepped: p.is_stepped,
                                                name: p.name.clone(),
                                            };
                                            // `p.value` is still the pre-edit
                                            // value: Touch's return target.
                                            self.auto_write.pending_origins.push((
                                                track_id,
                                                kind.clone(),
                                                normalize(p.value),
                                            ));
                                            self.auto_write
                                                .requests
                                                .push((track_id, kind, normalize(val)));
                                        }
                                        resp.changed()
                                    };
                                    if changed {
                                        p.value = val;
                                        edited_params.push((p.id, val));
                                    }
                                    ui.label(egui::RichText::new(&p.display).small().monospace());
                                });
                            }
                        });
                }
            });

        if open {
            self.clap.param_cache = Some((instance_id, fetched_at, params));
        } else {
            self.clap.editor_slot = None;
        }
        // Right-click MIDI Learn / Reset from a parameter slider (UX 1.2).
        // The reset rides the normal edited-params path below (gesture
        // snapshot, lane switch-off, SetParam) like a slider edit.
        if let Some(pid) = midi_learn_param {
            self.midi_learn.mode = true;
            self.arm_midi_learn(
                daw_core::MidiLearnTarget::ClapParam {
                    track_id,
                    slot: automation_slot,
                    param_id: pid,
                    plugin_uid: 0,
                },
                ui_time,
            );
        }
        if let Some(reset) = reset_param {
            edited_params.push(reset);
        }
        // This window draws after the frame's undo bookkeeping, so it records its own steps.
        if let Some(index) = preset_apply_index {
            let factory_count = self.clap.factory_presets.len();
            let blob = if index < factory_count {
                if plugin_id == daw_plugins::DELAY_ID
                    && self.project.track(track_id).is_some_and(|t| t.is_return())
                {
                    daw_plugins::host_api::builtin_presets_for(&plugin_id)
                        .get(index)
                        .and_then(|p| delay_return_preset(p.params))
                } else {
                    self.clap
                        .factory_presets
                        .get(index)
                        .map(|preset| preset.state_blob.clone())
                }
            } else {
                self.clap
                    .user_presets
                    .get(index - factory_count)
                    .map(|(_, state)| state.clone())
            };
            if let Some(blob) = blob {
                let before = self.project.clone();
                if let Some(cfg) = project_plugin_slot_mut(&mut self.project, track_id, role) {
                    // Parameter-only factory presets must not wipe a
                    // loaded sample: keep the current extra payload.
                    let merged = daw_plugins::merge_preset_state(&cfg.state_blob, &blob);
                    cfg.state_blob = merged.into();
                }
                self.commit_edit(&before, crate::edit::Sync::CLAP);
            }
        }
        if save_preset_requested {
            let name = self.clap.preset_draft.trim().to_owned();
            let state = self
                .clap
                .instances
                .get_mut(&instance_id)
                .and_then(|loaded| loaded.save_state().ok());
            match (name.is_empty(), state) {
                (true, _) => {
                    self.set_status("Name the preset first", true, ui_time);
                }
                (false, Some(state)) => match save_user_preset(&plugin_id, &name, &state) {
                    Ok(_) => {
                        self.clap.user_presets = load_user_presets(&plugin_id);
                        self.clap.preset_saving = false;
                        self.clap.preset_draft.clear();
                        self.set_status(format!("Saved preset “{name}”"), false, ui_time);
                    }
                    Err(err) => {
                        self.set_status(
                            format!("Couldn't save preset “{name}”: {err}"),
                            true,
                            ui_time,
                        );
                    }
                },
                (false, None) => {
                    self.set_status("Couldn't read the plug-in's current state", true, ui_time);
                }
            }
        }
        if bypass_changed {
            let mut before = self.project.clone();
            if let Some(cfg) = project_plugin_slot_mut(&mut before, track_id, role) {
                cfg.bypassed = !cfg.bypassed;
            }
            self.commit_edit(&before, crate::edit::Sync::CLAP);
        }
        if let Some(new_lane) = automate {
            let (new_slot, new_param_id) = (new_lane.slot, new_lane.param_id);
            let before = self.project.clone();
            let mut added = false;
            let mut full = false;
            if track_id == daw_core::MASTER_BUS_ID {
                if self
                    .project
                    .master_param_automation
                    .iter()
                    .any(|p| p.slot == new_lane.slot && p.param_id == new_lane.param_id)
                {
                    added = true;
                } else if self.project.master_param_automation.len() < daw_core::MAX_PARAM_LANES {
                    self.project.master_param_automation.push(new_lane);
                    added = true;
                } else {
                    full = true;
                }
            } else if let Some(track) = self.project.track_mut(track_id) {
                if track
                    .param_lane_index(new_lane.slot, new_lane.param_id)
                    .is_some()
                {
                    added = true;
                } else if track.param_automation.len() < daw_core::MAX_PARAM_LANES {
                    track.param_automation.push(new_lane);
                    added = true;
                } else {
                    full = true;
                }
            }
            if added {
                let param = timeline::AutoParam::Plugin {
                    slot: new_slot,
                    param_id: new_param_id,
                };
                if track_id == daw_core::MASTER_BUS_ID {
                    self.timeline.show_master_automation = true;
                    if !self.timeline.master_auto_lanes.contains(&param) {
                        self.timeline.master_auto_lanes.push(param);
                    }
                } else {
                    let lanes = self.timeline.automation_lanes.entry(track_id).or_default();
                    if !lanes.contains(&param) {
                        lanes.push(param);
                    }
                }
                if self.project != before {
                    self.commit_edit(&before, crate::edit::Sync::SEQUENCE);
                    self.set_status(
                        "Automation lane added: click in the lane to add points",
                        false,
                        ui_time,
                    );
                }
            } else if full {
                self.set_status(
                    format!(
                        "A track can automate at most {} plug-in parameters",
                        daw_core::MAX_PARAM_LANES
                    ),
                    true,
                    ui_time,
                );
            }
        }
        if (param_held || !edited_params.is_empty())
            && self.begin_param_gesture(crate::edit::ParamGestureKey::ClapWindow)
        {
            // The snapshot holds the pre-edit state (lane still Read); switching
            // the lane Off now folds into the same single undo step.
            // While Touch/Latch writing is active the lane stays enabled
            // (the write itself drives it); switching it Off mid-gesture
            // would fight the live write.
            let writing = self.auto_writes_track(track_id);
            let mut switched_off = false;
            if !writing {
                for (param_id, _) in &edited_params {
                    switched_off |= switch_param_lane_off(
                        &mut self.project,
                        track_id,
                        automation_slot,
                        *param_id,
                    );
                }
            }
            if switched_off {
                // The lane switch mutated the project after the gesture's
                // snapshot and after `begin_param_gesture` rebased the frame
                // transaction; re-anchor it so the frame end does not record
                // this as a second undo step.
                self.edits.rebase_frame(&self.project);
                // The engine still compiles the lane as Read until the next
                // sequence sync, and would override this hand edit within a
                // chunk. Push the recompiled sequence now (the SetParam
                // sends below then land on a lane the engine no longer
                // drives). This window draws after the frame's sync points,
                // so relying on the next frame's `timeline_dirty` is too late.
                self.sync_sequence_to_engine();
                self.set_status(
                    "Parameter edited by hand; its automation lane is Off (Read) — \
                     re-enable Read in the lane to let automation drive it again",
                    false,
                    ui_time,
                );
            }
        }
        if !edited_params.is_empty() {
            if let Some(ch) = &mut self.audio.engine {
                for (param_id, value) in edited_params {
                    ch.clap_cmd_tx.send(ClapTrackCommand::SetParam {
                        track_id,
                        role,
                        param_id,
                        value,
                    });
                }
            }
            self.edits.mark_unsaved();
        }
        // Gesture finished: snapshot final plug-in state into the project
        // without recording another undo step (P1-9).
        if !param_held {
            self.end_param_gesture(crate::edit::ParamGestureKey::ClapWindow);
        }
    }
}

/// OS-safe preset directory/file component: illegal characters become `_`.
fn preset_component(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .map(|c| {
            if c.is_control() || "<>:\"/\\|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned.trim_end_matches(['.', ' ']);
    if cleaned.is_empty() {
        "preset".to_owned()
    } else {
        cleaned.to_owned()
    }
}

fn user_preset_dir(plugin_id: &str) -> Option<std::path::PathBuf> {
    crate::app_settings::data_dir()?
        .join("Presets")
        .join(preset_component(plugin_id))
        .into()
}

/// Short stable hash of a preset name (FNV-1a), used only to
/// disambiguate sanitized filenames that collide between distinct names.
fn preset_name_hash(name: &str) -> u32 {
    let mut hash = 0x811c_9dc5_u32;
    for byte in name.as_bytes() {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

#[derive(serde::Deserialize)]
struct UserPreset {
    plugin_id: String,
    name: String,
    state: Vec<u8>,
}

// Distinct plug-in IDs can share a sanitized directory. Validate the
// complete record before offering it for restore or replacing it on disk.
fn read_user_preset(path: &Path, plugin_id: &str) -> Option<UserPreset> {
    let bytes = std::fs::read(path).ok()?;
    let preset: UserPreset = serde_json::from_slice(&bytes).ok()?;
    (preset.plugin_id == plugin_id).then_some(preset)
}

/// Saves a user preset JSON (`{name, plugin_id, state}`) under `dir`.
fn save_user_preset_at(
    dir: &Path,
    plugin_id: &str,
    name: &str,
    state: &[u8],
) -> std::io::Result<std::path::PathBuf> {
    std::fs::create_dir_all(dir)?;
    // Distinct names can sanitize to the same filename ("Lead/1" and
    // "Lead:1" both become "Lead_1"): never clobber another preset's
    // file — disambiguate with a hash suffix when the file at the
    // sanitized path already stores a different name.
    let sanitized = preset_component(name);
    let mut path = dir.join(format!("{sanitized}.json"));
    if path.exists() && read_user_preset(&path, plugin_id).is_none_or(|preset| preset.name != name)
    {
        let hash = preset_name_hash(name);
        path = dir.join(format!("{sanitized}-{hash:08x}.json"));
        let mut suffix = 2_u32;
        while path.exists()
            && read_user_preset(&path, plugin_id).is_none_or(|preset| preset.name != name)
        {
            path = dir.join(format!("{sanitized}-{hash:08x} ({suffix}).json"));
            suffix += 1;
        }
    }
    let json = serde_json::json!({
        "name": name,
        "plugin_id": plugin_id,
        "state": state,
    })
    .to_string();
    daw_core::file_io::write_atomically(&path, json.as_bytes(), true)?;
    Ok(path)
}

/// Saves a user preset under the app data directory's `Presets/<plug-in>/`.
fn save_user_preset(
    plugin_id: &str,
    name: &str,
    state: &[u8],
) -> std::io::Result<std::path::PathBuf> {
    let dir = user_preset_dir(plugin_id)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no data directory"))?;
    save_user_preset_at(&dir, plugin_id, name, state)
}

/// Loads user presets (`(name, state)` sorted by name) from `dir`.
fn load_user_presets_at(dir: &Path, plugin_id: &str) -> Vec<(String, Vec<u8>)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut presets = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        {
            continue;
        }
        if let Some(preset) = read_user_preset(&path, plugin_id) {
            presets.push((preset.name, preset.state));
        }
    }
    presets.sort_by(|a, b| a.0.cmp(&b.0));
    presets
}

fn load_user_presets(plugin_id: &str) -> Vec<(String, Vec<u8>)> {
    user_preset_dir(plugin_id).map_or_else(Vec::new, |dir| load_user_presets_at(&dir, plugin_id))
}

/// Hand-editing a parameter overrides its automation: switch the lane Off
/// (points are kept) so the ear wins over Read. Returns whether a lane was
/// switched. Callers must snapshot the pre-edit project *before* calling
/// this, so one Undo restores both the value and Read.
pub(crate) fn switch_param_lane_off(
    project: &mut daw_core::Project,
    track_id: u64,
    slot: u8,
    param_id: u32,
) -> bool {
    let lane = if track_id == daw_core::MASTER_BUS_ID {
        project
            .master_param_automation
            .iter_mut()
            .find(|lane| lane.slot == slot && lane.param_id == param_id)
    } else {
        project.track_mut(track_id).and_then(|track| {
            track
                .param_automation
                .iter_mut()
                .find(|lane| lane.slot == slot && lane.param_id == param_id)
        })
    };
    let Some(lane) = lane else {
        return false;
    };
    if lane.lane.is_active() {
        lane.lane.enabled = false;
        true
    } else {
        false
    }
}

/// Which built-in face (if any) a plug-in id gets in the device chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BuiltinKind {
    Delay,
    Eq,
    Compressor,
    Limiter,
    Drums,
    DrumRack,
    Sampler,
    Other,
}

pub(crate) fn builtin_kind(plugin_id: &str) -> BuiltinKind {
    match plugin_id {
        daw_plugins::EQ_ID => BuiltinKind::Eq,
        daw_plugins::DELAY_ID => BuiltinKind::Delay,
        daw_plugins::COMPRESSOR_ID => BuiltinKind::Compressor,
        daw_plugins::LIMITER_ID => BuiltinKind::Limiter,
        daw_plugins::DRUMS_ID => BuiltinKind::Drums,
        daw_plugins::DRUM_RACK_ID => BuiltinKind::DrumRack,
        daw_plugins::SAMPLER_ID => BuiltinKind::Sampler,
        _ => BuiltinKind::Other,
    }
}

/// A Delay factory sound on a send should never double the original dry signal.
/// User-saved presets and manual Mix changes still recall exactly as authored.
pub(super) fn delay_return_preset(params: &[(u32, f64)]) -> Option<Vec<u8>> {
    let mut wet = params.to_vec();
    for (id, value) in &mut wet {
        if *id == daw_plugins::host_api::delay::MIX {
            *value = 1.;
        }
    }
    daw_plugins::preset_state(daw_plugins::DELAY_ID, &wet)
}

/// Display name of a CLAP plug-in (its name, else its id).
pub(crate) fn plugin_label(cfg: &daw_core::ClapPluginConfig) -> &str {
    if cfg.plugin_name.is_empty() {
        &cfg.plugin_id
    } else {
        &cfg.plugin_name
    }
}

/// The plug-in config mounted in `role` on `track`, if any.
fn plugin_slot_mut(
    track: &mut daw_core::Track,
    role: ClapPluginRole,
) -> Option<&mut ClapPluginConfig> {
    match role {
        ClapPluginRole::Instrument => track.clap_instrument.as_mut(),
        ClapPluginRole::Effect(index) => track.clap_effects.get_mut(usize::from(index)),
    }
}

/// Like [`plugin_slot_mut`] but project-wide, routing the master bus to
/// `master_effects`.
pub(crate) fn project_plugin_slot_mut(
    project: &mut daw_core::Project,
    track_id: u64,
    role: ClapPluginRole,
) -> Option<&mut ClapPluginConfig> {
    if track_id == daw_core::MASTER_BUS_ID {
        return match role {
            ClapPluginRole::Effect(index) => project.master_effects.get_mut(usize::from(index)),
            ClapPluginRole::Instrument => None,
        };
    }
    let track = project.track_mut(track_id)?;
    plugin_slot_mut(track, role)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_preset_save_load_round_trips_in_a_temp_dir() {
        let dir = std::env::temp_dir().join(format!(
            "overdaw-presets-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let state = vec![1_u8, 2, 3, 250, 0, 99];
        let path = save_user_preset_at(&dir, "org.overdaw.compressor", "My Glue: Live?", &state)
            .expect("save preset");
        assert!(path.exists());
        let loaded = load_user_presets_at(&dir, "org.overdaw.compressor");
        assert_eq!(loaded, vec![("My Glue: Live?".to_owned(), state)]);
        // Illegal filename characters are sanitized on disk.
        assert!(
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .contains("My Glue_ Live_")
        );
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(preset_component("..."), "preset");
        assert_eq!(preset_component("  "), "preset");
    }

    #[test]
    fn presets_reject_foreign_plugins_and_invalid_bytes_without_overwriting_them() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let malformed = br#"{"plugin_id":"a/b","name":"Lead","state":[1,256,3]}"#;
        let path = dir.join("Lead.json");
        std::fs::write(&path, malformed).unwrap();
        assert_eq!(preset_component("a/b"), preset_component("a:b"));
        save_user_preset_at(dir, "a:b", "Lead", &[7]).unwrap();
        assert!(load_user_presets_at(dir, "a/b").is_empty());
        save_user_preset_at(dir, "a/b", "Lead", &[9]).unwrap();
        assert_eq!(std::fs::read(path).unwrap(), malformed);
        assert_eq!(
            load_user_presets_at(dir, "a/b"),
            vec![("Lead".into(), vec![9])]
        );
        assert_eq!(
            load_user_presets_at(dir, "a:b"),
            vec![("Lead".into(), vec![7])]
        );
    }

    #[test]
    fn preset_names_that_sanitize_to_the_same_file_do_not_clobber() {
        // "Lead/1" and "Lead:1" both sanitize to "Lead_1.json": the
        // second save must land in a disambiguated file instead of
        // overwriting the first preset, and re-saving a name must
        // still overwrite its own file.
        let dir = tempfile::tempdir().unwrap();
        let first = save_user_preset_at(dir.path(), "org.overdaw.compressor", "Lead/1", &[1])
            .expect("save first");
        let second = save_user_preset_at(dir.path(), "org.overdaw.compressor", "Lead:1", &[2])
            .expect("save second");
        assert_ne!(first, second, "colliding names get distinct files");
        let loaded = load_user_presets_at(dir.path(), "org.overdaw.compressor");
        assert!(
            loaded.contains(&("Lead/1".to_owned(), vec![1_u8])),
            "first preset intact: {loaded:?}"
        );
        assert!(
            loaded.contains(&("Lead:1".to_owned(), vec![2_u8])),
            "second preset intact: {loaded:?}"
        );
        let again = save_user_preset_at(dir.path(), "org.overdaw.compressor", "Lead/1", &[3])
            .expect("re-save first");
        assert_eq!(again, first, "re-saving a name overwrites its own file");
        let loaded = load_user_presets_at(dir.path(), "org.overdaw.compressor");
        assert!(loaded.contains(&("Lead/1".to_owned(), vec![3_u8])));
        assert!(loaded.contains(&("Lead:1".to_owned(), vec![2_u8])));
    }

    #[test]
    fn drawing_the_rack_keeps_plugin_automation_lanes() {
        let mut app = DawApp::new();
        app.project = daw_core::Project::demo_4bar();
        let track_id = app.project.tracks[0].id;
        app.selected_track_id = Some(track_id);
        let track = app.project.track_mut(track_id).unwrap();
        track.clap_instrument = Some(ClapPluginConfig {
            bundle_path: "/nowhere/test.clap".to_owned(),
            plugin_id: "test.instrument".to_owned(),
            ..Default::default()
        });
        track.param_automation.push(daw_core::ParamLane {
            slot: 0,
            param_id: 7,
            name: "Cutoff".to_owned(),
            max: 1.0,
            ..Default::default()
        });

        let ctx = egui::Context::default();
        for _ in 0..2 {
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                app.draw_clap_rack_section(ui, 0.0);
            });
            output.textures_delta.clear();
        }
        let track = app.project.track(track_id).unwrap();
        assert_eq!(track.param_automation.len(), 1, "lane survives a redraw");
        assert!(track.clap_instrument.is_some());
    }

    fn app_with_read_lane() -> (DawApp, u64) {
        let mut app = DawApp::new();
        app.project = daw_core::Project::demo_4bar();
        let track_id = app.project.tracks[0].id;
        let mut lane = daw_core::AutomationLane {
            enabled: true,
            points: Vec::new(),
        };
        lane.insert_point(0, 0.25);
        app.project
            .track_mut(track_id)
            .unwrap()
            .param_automation
            .push(daw_core::ParamLane {
                plugin_uid: 0,
                slot: 1,
                param_id: 5,
                name: "Makeup".to_owned(),
                min: 0.0,
                max: 24.0,
                stepped: false,
                lane,
            });
        (app, track_id)
    }

    #[test]
    fn master_param_hand_edit_switches_lane_off_and_undo_restores_it() {
        let mut app = DawApp::new();
        app.project = daw_core::Project::demo_4bar();
        let mut lane = daw_core::AutomationLane {
            enabled: true,
            points: Vec::new(),
        };
        lane.insert_point(0, 0.25);
        app.project
            .master_param_automation
            .push(daw_core::ParamLane {
                plugin_uid: 0,
                slot: 1,
                param_id: 5,
                name: "Makeup".to_owned(),
                min: 0.0,
                max: 24.0,
                stepped: false,
                lane,
            });

        let before = app.project.clone();
        app.edits.record_pending_change(&before, None);
        assert!(switch_param_lane_off(
            &mut app.project,
            daw_core::MASTER_BUS_ID,
            1,
            5
        ));
        assert!(!app.project.master_param_automation[0].lane.enabled);

        let restored = app.edits.undo_project(&app.project).unwrap();
        assert!(
            restored.master_param_automation[0].lane.enabled,
            "one Undo restores the master lane to Read"
        );
    }

    #[test]
    fn floating_param_edit_switches_lane_off_in_the_same_undo_step() {
        // The floating Parameters… window records its snapshot first (pre-edit
        // state, lane still Read), then switches the lane Off.
        let (mut app, track_id) = app_with_read_lane();
        let before = app.project.clone();
        app.edits.record_pending_change(&before, None);
        assert!(switch_param_lane_off(&mut app.project, track_id, 1, 5));
        assert!(
            !app.project.track(track_id).unwrap().param_automation[0]
                .lane
                .enabled
        );
        assert_eq!(app.edits.undo_len(), 1);

        let restored = app.edits.undo_project(&app.project).unwrap();
        assert!(
            restored.track(track_id).unwrap().param_automation[0]
                .lane
                .enabled,
            "one Undo restores the lane to Read"
        );
        assert_eq!(app.edits.undo_len(), 0);
    }

    #[test]
    fn in_frame_param_edit_switches_lane_off_without_double_recording() {
        // The in-frame (inline) ordering: the frame clone is the pre-edit
        // snapshot, so the frame commit must record exactly one step.
        let (mut app, track_id) = app_with_read_lane();
        let frame_before = app.project.clone();
        assert!(switch_param_lane_off(&mut app.project, track_id, 1, 5));
        app.edits.begin_frame(Some(frame_before));
        app.commit_frame_edits(false, true);
        assert_eq!(app.edits.undo_len(), 1);
        let restored = app.edits.undo_project(&app.project).unwrap();
        assert!(
            restored.track(track_id).unwrap().param_automation[0]
                .lane
                .enabled,
            "one Undo restores the lane to Read"
        );
    }
}
