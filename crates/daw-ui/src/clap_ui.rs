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
    pub(crate) discovered: Vec<DiscoveredClapPlugin>,
    pub(crate) scan_rx: Option<mpsc::Receiver<Vec<DiscoveredClapPlugin>>>,
    pub(crate) editor_slot: Option<(u64, ClapPluginRole)>,
    pub(crate) param_filter: String,
    /// A CLAP editor parameter slider is held; one drag is one undo step.
    pub(crate) param_gesture: bool,
    /// `(instance_id, fetched_at, params)` for the open CLAP editor. Listing parameters
    /// crosses the plugin ABI and allocates per parameter, so it is refreshed a few times
    /// a second instead of every frame.
    pub(crate) param_cache: Option<(u64, f64, Vec<daw_engine::ClapParamInfo>)>,
    pub(crate) instances: HashMap<u64, LoadedClapPlugin>,
    pub(crate) mounted: HashMap<ClapSlot, MountedClapRecord>,
    pub(crate) restarting: HashMap<u64, ClapSlot>,
    pub(crate) inactive: Vec<(ClapSlot, LoadedClapPlugin)>,
    pub(crate) error: Option<String>,
    pub(crate) sync_pending: bool,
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

impl Default for ClapHosting {
    fn default() -> Self {
        Self {
            discovered: daw_engine::clap_host::builtin_clap_plugins(),
            scan_rx: None,
            editor_slot: None,
            param_filter: String::new(),
            param_gesture: false,
            param_cache: None,
            instances: HashMap::new(),
            mounted: HashMap::new(),
            restarting: HashMap::new(),
            inactive: Vec::new(),
            error: None,
            sync_pending: false,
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
    pub(super) fn poll_clap_scan(&mut self, ctx: &egui::Context, ui_time: f64) {
        let Some(rx) = &self.clap.scan_rx else {
            return;
        };
        match rx.try_recv() {
            Ok(found) => {
                let count = found.len();
                self.clap.discovered = found;
                self.clap.scan_rx = None;
                self.set_status(
                    format!("Scanned CLAP plugins: found {count}"),
                    false,
                    ui_time,
                );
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
                            .tooltip("Search the standard CLAP folders for plug-ins"),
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
        let slots_before = slot_plugin_ids(track);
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
                                                        bundle_path: plugin.path.to_string_lossy().into_owned(),
                                                        plugin_id: plugin.id.clone(),
                                                        plugin_name: plugin.name.clone(),
                                                        ..ClapPluginConfig::default()
                                                    }));
                                                    ui.close();
                                                }
                                            }
                                            if !any {
                                                ui.weak("No effects listed. Use Scan to search the CLAP folders.");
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
                                    "This plug-in has no editor window; use Parameters… instead"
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
                            theme::menu_button(ui, Button::new("Controls").small(), |ui| {
                                ui.set_min_width(190.0);
                                if ui
                                    .add_enabled(mounted, egui::Button::new("Parameters…"))
                                    .clicked()
                                {
                                    open_editor = Some((track_id, role));
                                    ui.close();
                                }
                                if ui
                                    .add_enabled(has_window, egui::Button::new("Plugin Window"))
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
                                    ui.close();
                                }
                            });
                        });
                    });
                if let Some(config) = replacement {
                    *slot = config;
                    changed = true;
                }
            } else {
                // The empty add slot: one full-width dashed button.
                let resp = theme::dashed_button(ui, "Add Insert Effect…");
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
                                bundle_path: plugin.path.to_string_lossy().into_owned(),
                                plugin_id: plugin.id.clone(),
                                plugin_name: plugin.name.clone(),
                                ..ClapPluginConfig::default()
                            }));
                            ui.close();
                        }
                    }
                    if !any {
                        ui.weak("No effects listed. Use Scan to search the CLAP folders.");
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
        // Learned CLAP-param mappings on slots whose plug-in is being
        // replaced die with the old plug-in, like param lanes do.
        let replaced_slots: Vec<u8> = {
            let after = self
                .project
                .track(track_id)
                .map(slot_plugin_ids)
                .unwrap_or_default();
            (0..after.len() as u8)
                .filter(|slot| {
                    slots_before.get(usize::from(*slot)) != after.get(usize::from(*slot))
                })
                .collect()
        };
        if !replaced_slots.is_empty() {
            self.project
                .remap_midi_param_slots(track_id, |s| (!replaced_slots.contains(&s)).then_some(s));
        }
        if let Some(track) = self.project.track_mut(track_id) {
            let before = slots_before;
            track.clap_effects = effect_slots.into_iter().flatten().collect();
            // A lane automates one plug-in's parameter: drop it when that plug-in is swapped out.
            let after = slot_plugin_ids(track);
            track
                .param_automation
                .retain(|p| before.get(usize::from(p.slot)) == after.get(usize::from(p.slot)));
            // Modulator targets on a replaced slot die with the old plug-in.
            let replaced: Vec<u8> = (0..after.len() as u8)
                .filter(|slot| before.get(usize::from(*slot)) != after.get(usize::from(*slot)))
                .collect();
            if !replaced.is_empty() {
                track.remap_modulator_slots(|s| (!replaced.contains(&s)).then_some(s));
            }
        }
        if let Some((index, edit)) = chain_edit {
            self.snapshot_clap_states_into_project();
            // Learned mappings follow the same slot arithmetic as lanes.
            let edit_len = self
                .project
                .track(track_id)
                .map_or(0, |track| track.clap_effects.len());
            let edit_slot = index as u8 + 1;
            match edit {
                ChainEdit::Remove if index < edit_len => {
                    self.project
                        .remap_midi_param_slots(track_id, |s| match s.cmp(&edit_slot) {
                            std::cmp::Ordering::Less => Some(s),
                            std::cmp::Ordering::Equal => None,
                            std::cmp::Ordering::Greater => Some(s - 1),
                        });
                }
                ChainEdit::MoveUp if index > 0 && index < edit_len => {
                    self.project.remap_midi_param_slots(track_id, |s| {
                        Some(if s == edit_slot {
                            s - 1
                        } else if s == edit_slot - 1 {
                            edit_slot
                        } else {
                            s
                        })
                    });
                }
                ChainEdit::MoveDown if index + 1 < edit_len => {
                    self.project.remap_midi_param_slots(track_id, |s| {
                        Some(if s == edit_slot {
                            s + 1
                        } else if s == edit_slot + 1 {
                            edit_slot
                        } else {
                            s
                        })
                    });
                }
                _ => {}
            }
            if let Some(track) = self.project.track_mut(track_id) {
                let len = track.clap_effects.len();
                // Effect `i` is automation slot `i + 1`.
                let slot = index as u8 + 1;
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
                        track.remap_param_slots(|s| match s.cmp(&slot) {
                            std::cmp::Ordering::Less => Some(s),
                            std::cmp::Ordering::Equal => None,
                            std::cmp::Ordering::Greater => Some(s - 1),
                        });
                        track.remap_modulator_slots(|s| match s.cmp(&slot) {
                            std::cmp::Ordering::Less => Some(s),
                            std::cmp::Ordering::Equal => None,
                            std::cmp::Ordering::Greater => Some(s - 1),
                        });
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
                        track.remap_param_slots(|s| {
                            Some(if s == slot {
                                s - 1
                            } else if s == slot - 1 {
                                slot
                            } else {
                                s
                            })
                        });
                        track.remap_modulator_slots(|s| {
                            Some(if s == slot {
                                s - 1
                            } else if s == slot - 1 {
                                slot
                            } else {
                                s
                            })
                        });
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
                        track.remap_param_slots(|s| {
                            Some(if s == slot {
                                s + 1
                            } else if s == slot + 1 {
                                slot
                            } else {
                                s
                            })
                        });
                        track.remap_modulator_slots(|s| {
                            Some(if s == slot {
                                s + 1
                            } else if s == slot + 1 {
                                slot
                            } else {
                                s
                            })
                        });
                    }
                    _ => {}
                }
                changed = true;
            }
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
                    || (!self.clap.param_gesture && ui_time - fetched >= PARAM_REFRESH_SECS)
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
            .id(egui::Id::NULL.with("clap_plugin_editor_window"))
            .open(&mut open)
            .collapsible(false)
            .default_width(380.0)
            .max_height((ctx.input(|i| i.content_rect().height()) - 100.0).max(200.0))
            .show(ctx, |ui| {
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
                    ui.weak("This CLAP plugin exposes no editable parameters.");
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
                                            egui::Color32::from_rgb(196, 150, 255),
                                            if active { theme::OnStyle::Solid } else { theme::OnStyle::Tint },
                                        );
                                    }
                                    let auto_enabled = !p.is_readonly;
                                    if ui.add_enabled(auto_enabled, auto_btn).clicked() {
                                        let mut lane = daw_core::ParamLane {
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
                                        if resp.changed() {
                                            val = if on { 1.0 } else { 0.0 };
                                            true
                                        } else {
                                            false
                                        }
                                    } else {
                                        let mut val_f = val as f32;
                                        let mut slider = theme::Slider::new(
                                            &mut val_f,
                                            (p.min_value as f32)..=(p.max_value as f32),
                                        )
                                        .width((ui.available_width() - 90.0).max(60.0))
                                        .label(p.name.clone());
                                        if p.is_stepped {
                                            slider = slider.step_by(1.0);
                                        }
                                        let resp = ui.add_enabled(!p.is_readonly, slider);
                                        let primary_held = resp.is_pointer_button_down_on()
                                            && ui.input(|i| i.pointer.primary_down());
                                        param_held |= primary_held || resp.dragged();
                                        if resp.changed() {
                                            val = f64::from(val_f);
                                        }
                                        if resp.dragged() || primary_held {
                                            let norm = if p.max_value > p.min_value {
                                                ((val - p.min_value)
                                                    / (p.max_value - p.min_value))
                                                    .clamp(0.0, 1.0) as f32
                                            } else {
                                                0.0
                                            };
                                            self.auto_write_request = Some((
                                                track_id,
                                                crate::auto_write::AutoLaneKind::Param {
                                                    slot: automation_slot,
                                                    param_id: p.id,
                                                    min: p.min_value,
                                                    max: p.max_value,
                                                    stepped: p.is_stepped,
                                                    name: p.name.clone(),
                                                },
                                                norm,
                                            ));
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
        // This window draws after the frame's undo bookkeeping, so it records its own steps.
        if let Some(index) = preset_apply_index {
            let factory_count = self.clap.factory_presets.len();
            let blob = if index < factory_count {
                self.clap
                    .factory_presets
                    .get(index)
                    .map(|preset| preset.state_blob.clone())
            } else {
                self.clap
                    .user_presets
                    .get(index - factory_count)
                    .map(|(_, state)| state.clone())
            };
            if let Some(blob) = blob {
                let before = self.project.clone();
                if let Some(cfg) = project_plugin_slot_mut(&mut self.project, track_id, role) {
                    cfg.state_blob = blob.into();
                }
                self.history.record_snapshot(&before);
                self.sync_clap_plugins_to_engine(Some(ui_time));
                self.update_dirty_state();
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
            self.history.record_snapshot(&before);
            self.sync_clap_plugins_to_engine(Some(ui_time));
            self.update_dirty_state();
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
                    self.history.record_snapshot(&before);
                    self.sync_sequence_to_engine();
                    self.update_dirty_state();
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
        if (param_held || !edited_params.is_empty()) && !self.clap.param_gesture {
            // The project still holds the pre-edit state; refresh it from the plugin
            // first so undo returns to exactly what was heard.
            self.snapshot_clap_states_into_project();
            self.history.record_snapshot(&self.project);
            // The snapshot holds the pre-edit state (lane still Read); switching
            // the lane Off now folds into the same single undo step.
            // While Touch/Latch writing is active the lane stays enabled
            // (the write itself drives it); switching it Off mid-gesture
            // would fight the live write.
            let writing = self.project.transport.playing
                && self.timeline.auto_write_mode != crate::timeline::AutoWriteMode::Read;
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
            if let Some(ch) = &mut self.channels {
                for (param_id, value) in edited_params {
                    ch.clap_cmd_tx.send(ClapTrackCommand::SetParam {
                        track_id,
                        role,
                        param_id,
                        value,
                    });
                }
            }
            self.is_dirty = true;
        }
        // Gesture finished: snapshot final plug-in state into the project
        // without recording another undo step (P1-9).
        if self.clap.param_gesture && !param_held {
            self.snapshot_clap_states_into_project();
            self.update_dirty_state();
        }
        self.clap.param_gesture = param_held;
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

/// Saves a user preset JSON (`{name, plugin_id, state}`) under `dir`.
fn save_user_preset_at(
    dir: &Path,
    plugin_id: &str,
    name: &str,
    state: &[u8],
) -> std::io::Result<std::path::PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(format!("{}.json", preset_component(name)));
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
fn load_user_presets_at(dir: &Path) -> Vec<(String, Vec<u8>)> {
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
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        let Some(state) = value
            .get("state")
            .and_then(serde_json::Value::as_array)
            .map(|numbers| {
                numbers
                    .iter()
                    .filter_map(|n| n.as_u64().and_then(|v| u8::try_from(v).ok()))
                    .collect::<Vec<u8>>()
            })
        else {
            continue;
        };
        let name = value
            .get("name")
            .and_then(serde_json::Value::as_str)
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| {
                path.file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "Preset".to_owned())
            });
        presets.push((name, state));
    }
    presets.sort_by(|a, b| a.0.cmp(&b.0));
    presets
}

fn load_user_presets(plugin_id: &str) -> Vec<(String, Vec<u8>)> {
    user_preset_dir(plugin_id).map_or_else(Vec::new, |dir| load_user_presets_at(&dir))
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

/// Plug-in id in each automation slot (instrument, then each insert).
fn slot_plugin_ids(track: &daw_core::Track) -> Vec<Option<String>> {
    std::iter::once(track.clap_instrument.as_ref())
        .chain((0..daw_core::MAX_TRACK_EFFECTS).map(|i| track.clap_effects.get(i)))
        .map(|cfg| cfg.map(|c| c.plugin_id.clone()))
        .collect()
}

/// Which built-in face (if any) a plug-in id gets in the device chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BuiltinKind {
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
        daw_plugins::COMPRESSOR_ID => BuiltinKind::Compressor,
        daw_plugins::LIMITER_ID => BuiltinKind::Limiter,
        daw_plugins::DRUMS_ID => BuiltinKind::Drums,
        daw_plugins::DRUM_RACK_ID => BuiltinKind::DrumRack,
        daw_plugins::SAMPLER_ID => BuiltinKind::Sampler,
        _ => BuiltinKind::Other,
    }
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
        let loaded = load_user_presets_at(&dir);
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
                slot: 1,
                param_id: 5,
                name: "Makeup".to_owned(),
                min: 0.0,
                max: 24.0,
                stepped: false,
                lane,
            });

        let before = app.project.clone();
        app.history.record_snapshot(&before);
        assert!(switch_param_lane_off(
            &mut app.project,
            daw_core::MASTER_BUS_ID,
            1,
            5
        ));
        assert!(!app.project.master_param_automation[0].lane.enabled);

        let restored = app.history.undo(&app.project).unwrap();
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
        app.history.record_snapshot(&before);
        assert!(switch_param_lane_off(&mut app.project, track_id, 1, 5));
        assert!(
            !app.project.track(track_id).unwrap().param_automation[0]
                .lane
                .enabled
        );
        assert_eq!(app.history.undo_len(), 1);

        let restored = app.history.undo(&app.project).unwrap();
        assert!(
            restored.track(track_id).unwrap().param_automation[0]
                .lane
                .enabled,
            "one Undo restores the lane to Read"
        );
        assert_eq!(app.history.undo_len(), 0);
    }

    #[test]
    fn in_frame_param_edit_switches_lane_off_without_double_recording() {
        // The in-frame (inline) ordering: the frame clone is the pre-edit
        // snapshot, so commit_frame_undo must record exactly one step.
        let (mut app, track_id) = app_with_read_lane();
        let frame_before = app.project.clone();
        assert!(switch_param_lane_off(&mut app.project, track_id, 1, 5));
        let mut gesture = false;
        crate::commit_frame_undo(
            &mut app.history,
            &mut gesture,
            &app.project,
            Some(&frame_before),
            false,
            true,
        );
        assert_eq!(app.history.undo_len(), 1);
        let restored = app.history.undo(&app.project).unwrap();
        assert!(
            restored.track(track_id).unwrap().param_automation[0]
                .lane
                .enabled,
            "one Undo restores the lane to Read"
        );
    }
}
