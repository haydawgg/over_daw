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
        let Some(track) = self.project.track_mut(track_id) else {
            return false;
        };

        let mut retry = false;
        let scanning = self.clap.scan_rx.is_some();
        ui.horizontal_wrapped(|ui| {
            ui.label(theme::micro_heading("Insert FX"));
            if scanning {
                ui.spinner();
                ui.weak("Scanning…");
            } else if ui
                .add(
                    theme::Button::new("Scan")
                        .small()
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
            if self.clap.error.is_some() && ui.add(theme::Button::new("Retry").small()).clicked() {
                retry = true;
            }
        });

        let mut changed = false;
        let mut open_editor: Option<(u64, ClapPluginRole)> = None;
        let mut toggle_window: Option<(u64, String)> = None;
        let track_name = track.name.clone();
        let is_return = track.is_return();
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
        let mut instrument_slot = track.clap_instrument.take();
        let mut chain_edit: Option<(usize, ChainEdit)> = None;
        let instrument = (!is_return).then_some((
            "Instrument".to_owned(),
            ClapPluginRole::Instrument,
            &mut instrument_slot,
            None,
        ));
        let effects = effect_slots.iter_mut().enumerate().map(|(index, slot)| {
            let label = if index < effect_count {
                format!("Insert {}", index + 1)
            } else if effect_count == 0 {
                "Insert Effect".to_owned()
            } else {
                "Add Insert".to_owned()
            };
            (
                label,
                ClapPluginRole::Effect(index as u8),
                slot,
                Some(index),
            )
        });
        for (label, role, slot, effect_index) in instrument.into_iter().chain(effects) {
            let label = label.as_str();
            ui.horizontal(|ui| {
                theme::caption(ui, label);
                if let Some(index) = effect_index.filter(|&index| index < effect_count) {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        use theme::{Button, Icon, Kind};
                        if ui
                            .add(
                                Button::icon(Icon::Close)
                                    .small()
                                    .kind(Kind::Ghost)
                                    .tooltip("Remove this insert"),
                            )
                            .clicked()
                        {
                            chain_edit = Some((index, ChainEdit::Remove));
                        }
                        if ui
                            .add_enabled(
                                index + 1 < effect_count,
                                Button::icon(Icon::ChevronDown)
                                    .small()
                                    .kind(Kind::Ghost)
                                    .tooltip("Move later in the chain"),
                            )
                            .clicked()
                        {
                            chain_edit = Some((index, ChainEdit::MoveDown));
                        }
                        if ui
                            .add_enabled(
                                index > 0,
                                Button::icon(Icon::ChevronUp)
                                    .small()
                                    .kind(Kind::Ghost)
                                    .tooltip("Move earlier in the chain"),
                            )
                            .clicked()
                        {
                            chain_edit = Some((index, ChainEdit::MoveUp));
                        }
                    });
                }
            });
            let current = match (slot.as_ref(), role) {
                (None, ClapPluginRole::Effect(_)) => "Add Insert Effect…",
                (None, _) => "None",
                (Some(cfg), _) => {
                    if cfg.plugin_name.is_empty() {
                        &cfg.plugin_id
                    } else {
                        &cfg.plugin_name
                    }
                }
            };
            let mut replacement = None;
            egui::ComboBox::from_id_salt((track_id, role))
                .selected_text(current)
                .width(ui.available_width())
                .truncate()
                .show_ui(ui, |ui| {
                    if ui.selectable_label(slot.is_none(), "None").clicked() && slot.is_some() {
                        replacement = Some(None);
                    }
                    let mut plugins = self
                        .clap
                        .discovered
                        .iter()
                        .filter(|plugin| match role {
                            ClapPluginRole::Instrument => plugin.is_instrument,
                            ClapPluginRole::Effect(_) => plugin.is_effect,
                        })
                        .peekable();
                    if plugins.peek().is_none() {
                        ui.weak("No plugins listed. Use Scan to search the CLAP folders.");
                    }
                    for plugin in plugins {
                        let selected = slot.as_ref().is_some_and(|cfg| {
                            cfg.plugin_id == plugin.id && Path::new(&cfg.bundle_path) == plugin.path
                        });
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
                        }
                    }
                });
            if let Some(config) = replacement {
                *slot = config;
                changed = true;
            }
            if let Some(cfg) = slot {
                let mounted = self.clap.mounted.contains_key(&(track_id, role));
                let instance_id = self
                    .clap
                    .mounted
                    .get(&(track_id, role))
                    .map(|record| record.instance_id);
                let window = instance_id
                    .and_then(|id| self.clap.instances.get_mut(&id))
                    .map(|loaded| (loaded.has_editor(), loaded.editor_open()));
                ui.horizontal(|ui| {
                    use theme::{Button, Icon, OnStyle, palette};
                    if ui
                        .add(
                            Button::new("Bypass")
                                .small()
                                .toggled(cfg.bypassed, palette::TEXT_MUTED, OnStyle::Tint)
                                .tooltip("Pass audio through without this plug-in"),
                        )
                        .clicked()
                    {
                        cfg.bypassed = !cfg.bypassed;
                        changed = true;
                    }
                    let (has_window, window_open) = window.unwrap_or((false, false));
                    if ui
                        .add_enabled(
                            has_window,
                            Button::new("Plugin Window")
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
                        toggle_window = Some((id, format!("{name} — {track_name} ({label})")));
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
            }
        }

        // Put the edited slots back on the track, then apply any remove / reorder.
        if let Some(track) = self.project.track_mut(track_id) {
            let before = slots_before;
            track.clap_instrument = instrument_slot;
            track.clap_effects = effect_slots.into_iter().flatten().collect();
            // A lane automates one plug-in's parameter: drop it when that plug-in is swapped out.
            let after = slot_plugin_ids(track);
            track
                .param_automation
                .retain(|p| before.get(usize::from(p.slot)) == after.get(usize::from(p.slot)));
        }
        if let Some((index, edit)) = chain_edit {
            self.snapshot_clap_states_into_project();
            if let Some(track) = self.project.track_mut(track_id) {
                let len = track.clap_effects.len();
                // Effect `i` is automation slot `i + 1`.
                let slot = index as u8 + 1;
                match edit {
                    ChainEdit::Remove if index < len => {
                        track.clap_effects.remove(index);
                        track.remap_param_slots(|s| match s.cmp(&slot) {
                            std::cmp::Ordering::Less => Some(s),
                            std::cmp::Ordering::Equal => None,
                            std::cmp::Ordering::Greater => Some(s - 1),
                        });
                    }
                    ChainEdit::MoveUp if index > 0 && index < len => {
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
                    }
                    ChainEdit::MoveDown if index + 1 < len => {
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
                    }
                    _ => {}
                }
                changed = true;
            }
        }
        if let Some(slot) = open_editor {
            self.clap.editor_slot = Some(slot);
        }
        if let Some((id, title)) = toggle_window
            && let Some(loaded) = self.clap.instances.get_mut(&id)
        {
            if loaded.editor_open() {
                loaded.close_editor();
            } else if let Err(err) = loaded.open_editor(&title) {
                let message = format!("{}: {err}", loaded.plugin_name);
                self.clap.error = Some(message.clone());
                self.set_status(message, true, ui_time);
            }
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
        let plugin_name = if rec.config.plugin_name.is_empty() {
            rec.config.plugin_id.clone()
        } else {
            rec.config.plugin_name.clone()
        };
        let track_name = self
            .project
            .track(track_id)
            .map(|t| t.name.clone())
            .unwrap_or_else(|| format!("Track {track_id}"));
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
        let mut edited_params: Vec<(u32, f64)> = Vec::new();
        let mut param_held = false;
        let mut automate: Option<daw_core::ParamLane> = None;
        let automation_slot = match role {
            ClapPluginRole::Instrument => 0,
            ClapPluginRole::Effect(i) => i + 1,
        };
        let automated: Vec<(u32, bool)> = self
            .project
            .track(track_id)
            .map(|t| {
                t.param_automation
                    .iter()
                    .filter(|p| p.slot == automation_slot)
                    .map(|p| (p.param_id, p.lane.is_active()))
                    .collect()
            })
            .unwrap_or_default();

        egui::Window::new(format!("{plugin_name} ({track_name} · {role_label})"))
            .id(egui::Id::NULL.with("clap_plugin_editor_window"))
            .open(&mut open)
            .collapsible(false)
            .default_width(380.0)
            .max_height((ctx.input(|i| i.content_rect().height()) - 100.0).max(200.0))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if let Some(track) = self.project.track_mut(track_id)
                        && let Some(cfg) = plugin_slot_mut(track, role)
                    {
                        bypass_changed = ui.checkbox(&mut cfg.bypassed, "Bypass").changed();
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
                                    if ui.add_enabled(!p.is_readonly, auto_btn).clicked() {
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
                                        let mut slider =
                                            egui::Slider::new(&mut val, p.min_value..=p.max_value)
                                                .show_value(false);
                                        if p.is_stepped {
                                            slider = slider.step_by(1.0);
                                        }
                                        let resp = ui.add_enabled(!p.is_readonly, slider);
                                        param_held |= resp.is_pointer_button_down_on();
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
        if bypass_changed {
            let mut before = self.project.clone();
            if let Some(track) = before.track_mut(track_id)
                && let Some(cfg) = plugin_slot_mut(track, role)
            {
                cfg.bypassed = !cfg.bypassed;
            }
            self.history.record_snapshot(&before);
            self.sync_clap_plugins_to_engine(Some(ui_time));
            self.update_dirty_state();
        }
        if let Some(new_lane) = automate {
            let before = self.project.clone();
            let mut shown = None;
            let mut full = false;
            if let Some(track) = self.project.track_mut(track_id) {
                if let Some(index) = track.param_lane_index(new_lane.slot, new_lane.param_id) {
                    shown = Some(index);
                } else if track.param_automation.len() < daw_core::MAX_PARAM_LANES {
                    track.param_automation.push(new_lane);
                    shown = Some(track.param_automation.len() - 1);
                } else {
                    full = true;
                }
            }
            if let Some(index) = shown {
                self.timeline
                    .automation_view
                    .insert(track_id, timeline::AutoParam::Plugin(index as u8));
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
        self.clap.param_gesture = param_held;
    }
}

/// Plug-in id in each automation slot (instrument, then each insert).
fn slot_plugin_ids(track: &daw_core::Track) -> Vec<Option<String>> {
    std::iter::once(track.clap_instrument.as_ref())
        .chain((0..daw_core::MAX_TRACK_EFFECTS).map(|i| track.clap_effects.get(i)))
        .map(|cfg| cfg.map(|c| c.plugin_id.clone()))
        .collect()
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
