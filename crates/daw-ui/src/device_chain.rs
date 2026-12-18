//! Bottom horizontal device chain: the selected track's signal flow as a
//! row of cards ([Instrument] → [Track Filter] → [Insert 1] → … → [+ Add FX]),
//! with bespoke egui faces for the built-in plug-ins and compact parameter
//! sliders for everything else.

mod delay;

use std::collections::HashMap;

use daw_core::model::{CompareAction, DeviceComparison};
use daw_core::{ClapPluginConfig, Command, MAX_TRACK_EFFECTS};
use daw_engine::ClapParamInfo;
use daw_engine::clap_host::{ClapPluginRole, ClapTrackCommand, DrumPadMeta};
use eframe::egui;

use crate::DawApp;
use crate::clap_ui::plugin_label;
use crate::theme::{self, Button, Icon, Kind, OnStyle, role};

#[derive(Default)]
pub(crate) struct DeviceChainState {
    pub(crate) reveal: Option<(u64, u64)>,
    /// An explicit live isolation switch is provisional until its replacement
    /// is ready. Bind each request to the original (document, instance).
    pub(crate) pending_isolation: HashMap<crate::ClapSlot, (u64, u64)>,
    pub(crate) insert_notice: Option<(u64, u64, f64)>,
    /// `(instance_id, fetched_at, params)` throttled parameter listings.
    pub(crate) param_cache: HashMap<u64, (f64, Vec<ClapParamInfo>)>,
    /// Latest meter reading per instance (gain-reduction dB or drum bitmask).
    meters: HashMap<u64, f32>,
    /// Sampler waveform peaks cache: `(instance_id, blob_len, hash) -> peaks`.
    sampler_peaks: HashMap<u64, SamplerPeakCache>,
    /// Drum-rack pad headers cache, keyed by the state blob allocation.
    drum_rack_metas: HashMap<u64, DrumRackMetaCache>,
    /// Drum-rack pad waveform peaks cache: `(instance_id) -> (weak, blob_len, pad, peaks)`.
    drum_pad_peaks: HashMap<u64, DrumPadPeakCache>,
    /// Currently inspected drum-rack pad (0..16).
    pub(crate) selected_drum_pad: usize,
    /// Pad under a sample-browser drag: `(track_id, pad_index)`.
    pub(crate) drum_rack_pad_drop: Option<(u64, usize)>,
    /// Uncommitted pad edits while a control is dragged.
    drum_pad_draft: Option<(u64, usize, daw_engine::clap_host::DrumPadMeta)>,
    /// Follow the EQ when its insert is reordered.
    pub(crate) expanded_eq: Option<(u64, u64)>,
    /// EQs the user collapsed, so a wide pane stops auto-expanding them.
    collapsed_eq: std::collections::HashSet<(u64, u64)>,
    /// An EQ already auto-expanded in this chain pass (only the first one is).
    auto_eq_claimed: bool,
    /// EQ handle being dragged: `(track_id, effect role, handle_index)`,
    /// locked at grab time so the band cannot switch mid-drag and two EQs
    /// on one track cannot cross-drag.
    eq_drag: Option<(u64, ClapPluginRole, usize)>,
    /// Selected-track spectrum drawn behind EQ curves.
    pub(crate) spectrum: crate::spectrum::SpectrumAnalyzer,
    /// Rolling gain-reduction history per compressor/limiter instance.
    gr_history: HashMap<u64, std::collections::VecDeque<f32>>,
    /// Last GR sample time (UI seconds) per instance, throttling to ~30 Hz.
    gr_last_sample: HashMap<u64, f64>,
    /// Where the Devices strip under the clip editor drew last frame
    /// (`None` while it is hidden).
    pub(crate) strip_rect: Option<egui::Rect>,
    /// Shift+Tab moved the keyboard to the strip: focus its heading next
    /// frame so Tab continues into the device cards.
    pub(crate) strip_focus_request: bool,
    /// Shift+Tab moved the keyboard back to the clip editor. egui still
    /// applies its own Tab traversal at the end of that frame, so the strip
    /// drops whatever widget it focused on the next frame.
    pub(crate) strip_clear_focus: bool,
    /// The egui widget focus seen last frame, so the strip only reacts when
    /// Tab moves focus between the clip editor and the device cards.
    pub(crate) strip_last_focused: Option<egui::Id>,
}

/// `(blob identity, blob_len, peaks)`. Identity is the `Arc` allocation
/// itself, so a cache hit is O(1) (no byte-wise hash of multi-MB sample
/// blobs on every repaint) and never pins an old sample buffer alive.
type SamplerPeakCache = (std::sync::Weak<[u8]>, usize, Vec<(f32, f32)>);
/// `(blob identity, blob_len, pad_index, peaks)`.
type DrumPadPeakCache = (std::sync::Weak<[u8]>, usize, usize, Vec<(f32, f32)>);
type DrumRackMetaCache = (
    std::sync::Weak<[u8]>,
    usize,
    Box<[daw_engine::clap_host::DrumPadMeta; daw_plugins::PAD_COUNT]>,
);

/// One-click built-in synth patch preset (waveform + ADSR + gain + filter).
struct SynthCardPreset {
    name: &'static str,
    waveform: daw_core::Waveform,
    attack_secs: f32,
    decay_secs: f32,
    sustain_level: f32,
    release_secs: f32,
    gain: f32,
    filter: daw_core::FilterParams,
}

const SYNTH_CARD_PRESETS: [SynthCardPreset; 6] = [
    SynthCardPreset {
        name: "Lead Saw",
        waveform: daw_core::Waveform::Saw,
        attack_secs: 0.002,
        decay_secs: 0.08,
        sustain_level: 0.8,
        release_secs: 0.12,
        gain: 0.3,
        filter: daw_core::FilterParams {
            enabled: true,
            cutoff_hz: 9_000.0,
            resonance: 0.2,
        },
    },
    SynthCardPreset {
        name: "Funk Bass",
        waveform: daw_core::Waveform::Square,
        attack_secs: 0.002,
        decay_secs: 0.12,
        sustain_level: 0.35,
        release_secs: 0.08,
        gain: 0.35,
        filter: daw_core::FilterParams {
            enabled: true,
            cutoff_hz: 900.0,
            resonance: 0.45,
        },
    },
    SynthCardPreset {
        name: "Warm Sub",
        waveform: daw_core::Waveform::Sine,
        attack_secs: 0.005,
        decay_secs: 0.2,
        sustain_level: 0.9,
        release_secs: 0.25,
        gain: 0.4,
        filter: daw_core::FilterParams {
            enabled: true,
            cutoff_hz: 400.0,
            resonance: 0.1,
        },
    },
    SynthCardPreset {
        name: "Soft Keys",
        waveform: daw_core::Waveform::Sine,
        attack_secs: 0.01,
        decay_secs: 0.3,
        sustain_level: 0.5,
        release_secs: 0.4,
        gain: 0.3,
        filter: daw_core::FilterParams {
            enabled: true,
            cutoff_hz: 3_000.0,
            resonance: 0.15,
        },
    },
    SynthCardPreset {
        name: "Pluck",
        waveform: daw_core::Waveform::Saw,
        attack_secs: 0.002,
        decay_secs: 0.18,
        sustain_level: 0.05,
        release_secs: 0.09,
        gain: 0.32,
        filter: daw_core::FilterParams {
            enabled: true,
            cutoff_hz: 2_500.0,
            resonance: 0.3,
        },
    },
    SynthCardPreset {
        name: "Warm Pad",
        waveform: daw_core::Waveform::Saw,
        attack_secs: 0.25,
        decay_secs: 0.5,
        sustain_level: 0.75,
        release_secs: 1.2,
        gain: 0.22,
        filter: daw_core::FilterParams {
            enabled: true,
            cutoff_hz: 1_800.0,
            resonance: 0.1,
        },
    },
];

enum ChainRequest {
    Compare(ClapPluginRole, CompareAction),
    /// Built-in synth card preset pill (index into `SYNTH_CARD_PRESETS`).
    SynthPreset(usize),
    /// Built-in CLAP preset pill: curated params from
    /// `daw_plugins::host_api::builtin_presets_for`.
    BuiltinPreset {
        role: ClapPluginRole,
        params: &'static [(u32, f64)],
    },
    RemoveEffect(usize),
    MoveEffect(usize, i32),
    ToggleBypass(Option<usize>),
    ToggleIsolated(Option<usize>),
    AddEffect(usize),
    OpenEditor(ClapPluginRole),
    ToggleWindow(u64, String),
    DrumTap(u8),
    DrumPadCommit {
        pad: usize,
        meta: daw_engine::clap_host::DrumPadMeta,
    },
    DrumPadClear(usize),
    DrumPadLoad(usize),
}

impl DawApp {
    pub(crate) fn toggle_isolation(&mut self, track_id: u64, index: Option<usize>, ui_time: f64) {
        let role = match index {
            Some(index) => ClapPluginRole::Effect(index as u8),
            None => ClapPluginRole::Instrument,
        };
        let key = (track_id, role);
        if self.device_chain.pending_isolation.remove(&key).is_some() {
            self.set_status("Isolation switch cancelled", false, ui_time);
            return;
        }
        let failures = self.snapshot_clap_states_into_project();
        if self.poll_snapshot_failed(&failures) {
            return;
        }
        let before = self.project.clone();
        let Some(cfg) = crate::clap_ui::project_plugin_slot_mut(&mut self.project, track_id, role)
        else {
            return;
        };
        if !cfg.isolated {
            if !daw_engine::child_host::isolation_host_configured() {
                self.set_status(
                    "Isolation unavailable: check OVERDAW_PLUGIN_HOST_PATH or install overdaw-plugin-host beside the DAW",
                    true,
                    ui_time,
                );
                return;
            }
            if let Some(rec) = self.clap.mounted.get(&key)
                && !rec.config.isolated
                && rec.config.uid == cfg.uid
                && rec.config.plugin_id == cfg.plugin_id
                && rec.config.bundle_path == cfg.bundle_path
                && self.clap.instances.contains_key(&rec.instance_id)
            {
                // Recheck a failed proposal only on a new explicit click.
                if let Some(probe) =
                    crate::plugin_probe::probe_key(&cfg.bundle_path, &cfg.plugin_id)
                {
                    let probe = format!("{probe}|isolated=true");
                    if matches!(
                        self.clap.probes.gate(&probe),
                        crate::plugin_probe::Gate::Blocked(_)
                    ) {
                        self.clap.probes.forget(&probe);
                    }
                }
                self.device_chain
                    .pending_isolation
                    .insert(key, (self.doc.generation, rec.instance_id));
                self.sync_clap_plugins_to_engine(Some(ui_time));
                return;
            }
        }
        // No active node to preserve, or explicitly disabling isolation.
        cfg.isolated = !cfg.isolated;
        self.commit_edit(
            &before,
            crate::edit::Sync::CLAP | crate::edit::Sync::SEQUENCE,
        );
    }

    fn compare_device(
        &mut self,
        track_id: u64,
        role: ClapPluginRole,
        action: CompareAction,
        ui_time: f64,
    ) {
        use crate::clap_ui::project_plugin_slot_mut;

        let Some(cfg) = project_plugin_slot_mut(&mut self.project, track_id, role) else {
            return;
        };
        let key = (track_id, cfg.uid);
        if cfg.uid == 0 {
            return;
        }
        // Native GUIs may change parameters without signalling dirty. Force
        // the target's save (including the host's parameter-only fallback)
        // before touching either slot. Never capture a pending engine swap.
        if let Some(rec) = self.clap.mounted.get_mut(&(track_id, role)) {
            if rec.config.uid != cfg.uid
                || rec.config.plugin_id != cfg.plugin_id
                || rec.config.bundle_path != cfg.bundle_path
                || rec.config.state_blob != cfg.state_blob
            {
                self.set_status(
                    "Wait for the plug-in to finish loading before comparing",
                    true,
                    ui_time,
                );
                return;
            }
            let Some(saved) = self
                .clap
                .instances
                .get_mut(&rec.instance_id)
                .and_then(|instance| instance.save_state_clearing_dirty().ok())
                .filter(|blob| !blob.is_empty())
            else {
                self.set_status(
                    "Could not capture plug-in state. A/B unchanged.",
                    true,
                    ui_time,
                );
                return;
            };
            let blob = daw_engine::sample_refs::compact_saved_state(
                &cfg.plugin_id,
                &saved,
                &cfg.state_blob,
            )
            .unwrap_or(saved);
            if blob.as_slice() != cfg.state_blob.as_ref() {
                // Capturing the live sound is part of the before image,
                // not an additional edit in the frame transaction.
                if let Some(frame) = self.undo.frame_before.as_mut()
                    && let Some(old) = project_plugin_slot_mut(frame, track_id, role)
                    && old == cfg
                {
                    old.state_blob = blob.into();
                    cfg.state_blob = old.state_blob.clone();
                } else {
                    cfg.state_blob = blob.into();
                }
                rec.config.state_blob = cfg.state_blob.clone();
            }
        }
        let failures = self.snapshot_clap_states_into_project();
        if self.poll_snapshot_failed(&failures) {
            return;
        }
        let before = self.project.clone();
        let Some(cfg) = project_plugin_slot_mut(&mut self.project, track_id, role) else {
            return;
        };
        let comparison = DeviceComparison::apply(cfg, before.device_comparisons.get(&key), action);
        self.project.device_comparisons.insert(key, comparison);
        self.commit_edit(&before, crate::edit::Sync::CLAP);
    }

    fn chain_params(&mut self, instance_id: u64, ui_time: f64) -> Vec<ClapParamInfo> {
        // Pause refresh mid-drag: a stale engine listing would snap the
        // dragged slider back to its pre-drag value.
        let stale = !self
            .undo
            .param_gesture_active(crate::edit::ParamGestureKey::DeviceChain)
            && self
                .device_chain
                .param_cache
                .get(&instance_id)
                .is_none_or(|(fetched, _)| ui_time - fetched >= 0.25);
        if stale {
            let fresh = self
                .clap
                .instances
                .get_mut(&instance_id)
                .map(|loaded| loaded.list_params())
                .unwrap_or_default();
            self.device_chain
                .param_cache
                .insert(instance_id, (ui_time, fresh));
        }
        self.device_chain
            .param_cache
            .get(&instance_id)
            .map(|(_, params)| params.clone())
            .unwrap_or_default()
    }

    fn chain_meter(&mut self, instance_id: u64) -> f32 {
        if let Some(loaded) = self.clap.instances.get_mut(&instance_id)
            && let Some(value) = loaded.read_builtin_meter()
        {
            self.device_chain.meters.insert(instance_id, value);
        }
        self.device_chain
            .meters
            .get(&instance_id)
            .copied()
            .unwrap_or(0.0)
    }

    /// Undo bookkeeping for device-chain parameter edits, mirroring the
    /// floating editor window: snapshot the pre-edit project once per
    /// gesture (drag *or* arrow-key edit), switch edited parameters' lanes
    /// Off in the same step (unless Touch/Latch is writing), and push the
    /// recompiled sequence so the engine stops overriding the hand edit.
    fn apply_device_param_edits(
        &mut self,
        track_id: u64,
        edited_params: &[(ClapPluginRole, u32, f64)],
        param_held: bool,
    ) {
        // Frame-1 Touch/Latch must count as writing before any session
        // exists, or the lane is switched Off under the first drag.
        let writing = self.auto_writes_track(track_id);
        if (param_held || !edited_params.is_empty())
            && self.begin_param_gesture(crate::edit::ParamGestureKey::DeviceChain)
        {
            let mut switched_off = false;
            if !writing {
                for (role_slot, param_id, _) in edited_params {
                    let slot = match role_slot {
                        ClapPluginRole::Instrument => 0,
                        ClapPluginRole::Effect(i) => i + 1,
                    };
                    switched_off |= crate::clap_ui::switch_param_lane_off(
                        &mut self.project,
                        track_id,
                        slot,
                        *param_id,
                    );
                }
            }
            if switched_off {
                // The lane switch mutated the project after the gesture's
                // snapshot and rebased frame transaction; re-anchor it so
                // frame end does not record a second undo step.
                self.undo.rebase_frame(&self.project);
                self.sync_sequence_to_engine();
            }
        }
    }

    /// Returns `(gesture_active, discrete_edited)` for the frame undo
    /// framework, like the other editors: slider drags report gesture
    /// (one undo step on release), clicks/toggles report discrete.
    /// The selected track's device chain (in the Devices tab or the strip
    /// under the clip editor). Plug-ins dragged from the browser drop onto
    /// the whole chain. Returns `(gesture, discrete)` for the frame's undo.
    pub(super) fn draw_device_chain(&mut self, ui: &mut egui::Ui, ui_time: f64) -> (bool, bool) {
        let zone = ui.available_rect_before_wrap();
        let edits = self.draw_device_chain_cards(ui, ui_time);
        self.accept_plugin_drop(ui, zone, ui_time);
        edits
    }

    fn draw_device_chain_cards(&mut self, ui: &mut egui::Ui, ui_time: f64) -> (bool, bool) {
        // UX 3.4: the master bus viewed as a device chain (reached from the
        // mixer master's "Open Master in Device Chain" menu item). The
        // generic device_card faces already work on MASTER_BUS_ID.
        if self.selected_track_id == Some(daw_core::MASTER_BUS_ID) {
            return self.draw_master_device_chain(ui, ui_time);
        }
        let Some(track_id) = self.active_track_id() else {
            ui.label("Select a track to view its device chain.");
            return (false, false);
        };
        // Undo only this insertion even if further edits landed since the click.
        if let Some((id, uid, until)) = self.device_chain.insert_notice {
            if ui_time > until || id != track_id {
                self.device_chain.insert_notice = None;
                self.device_chain.reveal = None;
            } else if let Some(t) = self.project.track(id)
                && let Some((i, fx)) = t
                    .clap_effects
                    .iter()
                    .enumerate()
                    .find(|(_, fx)| fx.uid == uid)
            {
                let label = format!("{} · {} · Slot {}", t.name, fx.plugin_name, i + 1);
                if ui
                    .horizontal(|ui| {
                        ui.label(label);
                        ui.add_enabled(!t.is_frozen(), egui::Button::new("Undo insert").small())
                            .on_disabled_hover_text("Unfreeze the track to undo this insert")
                            .clicked()
                    })
                    .inner
                    && !t.is_frozen()
                {
                    self.edit(crate::edit::Sync::PLUGINS, |app| {
                        if let Some(t) = app.project.track_mut(id) {
                            t.clap_effects.retain(|fx| fx.uid != uid);
                        }
                    });
                    self.device_chain.insert_notice = None;
                    self.device_chain.reveal = None;
                }
            } else {
                self.device_chain.insert_notice = None;
                self.device_chain.reveal = None;
            }
        }

        let mut request: Option<ChainRequest> = None;
        let mut edited_params: Vec<(ClapPluginRole, u32, f64)> = Vec::new();
        let mut param_held = false;

        let mut gesture_active = false;
        let mut discrete_edited = false;
        self.device_chain.auto_eq_claimed = false;
        egui::ScrollArea::both()
            .id_salt("device_chain_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.horizontal_top(|ui| {
                    // Return/Group tracks have no instrument, modulators, or
                    // note FX; frozen tracks are read-only renders.
                    let (hide_creative, frozen) =
                        self.project.track(track_id).map_or((true, false), |t| {
                            (t.is_return() || t.is_group(), t.is_frozen())
                        });
                    if frozen {
                        ui.weak("Frozen track — unfreeze to edit its devices.");
                    }
                    if !hide_creative && !frozen {
                        let (mg, md) = self.modulators_card(ui, track_id, ui_time);
                        gesture_active |= mg;
                        discrete_edited |= md;
                        let (fg, fd) = self.note_fx_card(ui, track_id);
                        gesture_active |= fg;
                        discrete_edited |= fd;
                    }
                    // Instrument card.
                    let instrument = self
                        .project
                        .track(track_id)
                        .and_then(|t| t.clap_instrument.clone());
                    if !hide_creative && !frozen {
                        match &instrument {
                            None => {
                                self.builtin_synth_card(
                                    ui,
                                    track_id,
                                    &mut request,
                                    &mut gesture_active,
                                    &mut discrete_edited,
                                );
                            }
                            Some(cfg) => {
                                self.device_card(
                                    ui,
                                    ui_time,
                                    track_id,
                                    ClapPluginRole::Instrument,
                                    cfg,
                                    None,
                                    &mut request,
                                    &mut edited_params,
                                    &mut param_held,
                                );
                                if self.draw_gm_soundfont_controls(
                                    ui,
                                    track_id,
                                    ClapPluginRole::Instrument,
                                    cfg,
                                    ui_time,
                                ) {
                                    discrete_edited = true;
                                }
                            }
                        }
                    }

                    // Track filter card (frozen renders carry it baked in).
                    if !frozen {
                        let track = self.project.track(track_id).unwrap();
                        let mut filter = track.filter;
                        let mut changed = false;
                        rack_card(ui, |ui| {
                            ui.set_width(190.0);
                            ui.label(theme::micro_heading("Track Filter"));
                            if ui
                                .add(Button::new("Low-pass").small().toggled(
                                    filter.enabled,
                                    role::ACCENT,
                                    OnStyle::Tint,
                                ))
                                .clicked()
                            {
                                filter.enabled = !filter.enabled;
                                changed = true;
                                discrete_edited = true;
                            }
                            if filter.enabled {
                                let resp = crate::theme::native_slider(
                                    ui,
                                    egui::Slider::new(&mut filter.cutoff_hz, 40.0..=18_000.0)
                                        .text("Cutoff"),
                                );
                                changed |= resp.changed();
                                crate::track_slider_undo(
                                    &resp,
                                    &mut gesture_active,
                                    &mut discrete_edited,
                                );
                                let resp2 = ui.add(
                                    theme::Slider::new(&mut filter.resonance, 0.0..=0.9)
                                        .label("Resonance"),
                                );
                                changed |= resp2.changed();
                                crate::track_slider_undo(
                                    &resp2,
                                    &mut gesture_active,
                                    &mut discrete_edited,
                                );
                            }
                        });
                        if changed && let Some(track) = self.project.track_mut(track_id) {
                            track.filter = filter;
                            self.send_command(Command::SetTrackFilter { track_id, filter });
                        }
                    }

                    // Insert effect cards.
                    let effects: Vec<ClapPluginConfig> = self
                        .project
                        .track(track_id)
                        .map_or_else(Vec::new, |t| t.clap_effects.clone());
                    let effect_count = effects.len();
                    if !frozen {
                        for (index, cfg) in effects.iter().enumerate() {
                            self.device_card(
                                ui,
                                ui_time,
                                track_id,
                                ClapPluginRole::Effect(index as u8),
                                cfg,
                                Some((index, effect_count)),
                                &mut request,
                                &mut edited_params,
                                &mut param_held,
                            );
                        }
                    }

                    // Add FX slot.
                    if !frozen && effect_count < MAX_TRACK_EFFECTS {
                        rack_card(ui, |ui| {
                            ui.set_width(150.0);
                            ui.label(theme::micro_heading("Insert"));
                            let mut chosen: Option<usize> = None;
                            theme::Dropdown::new("device_chain_add_fx", "+ Add FX")
                                .small()
                                .width(130.0)
                                .show(ui, |ui| {
                                    for (idx, plugin) in self.clap.discovered.iter().enumerate() {
                                        if plugin.is_effect
                                            && ui
                                                .selectable_label(
                                                    false,
                                                    format!("{} ({})", plugin.name, plugin.id),
                                                )
                                                .clicked()
                                        {
                                            chosen = Some(idx);
                                            ui.close();
                                        }
                                    }
                                });
                            if let Some(idx) = chosen {
                                request = Some(ChainRequest::AddEffect(idx));
                            }
                        });
                    } else if !frozen {
                        ui.label(format!("Max {MAX_TRACK_EFFECTS} inserts"));
                    }
                });
            });

        // Depth/Probability/Filter drags report gesture/discrete to the
        // frame undo framework instead of snapshotting per frame here.

        // Parameter edits: one undo step per drag gesture, like the editor
        // window; keyboard (arrow-key) edits snapshot too, not just drags.
        self.apply_device_param_edits(track_id, &edited_params, param_held);
        // Reflect edits in the cached listings immediately so the next
        // frame's sliders show the dragged value, not the engine's stale one.
        for (role_slot, param_id, value) in &edited_params {
            if let Some(rec) = self.clap.mounted.get(&(track_id, *role_slot))
                && let Some((_, params)) = self.device_chain.param_cache.get_mut(&rec.instance_id)
                && let Some(param) = params.iter_mut().find(|p| p.id == *param_id)
            {
                param.value = *value;
            }
        }
        if !edited_params.is_empty() {
            if let Some(ch) = &mut self.audio.engine {
                for (role_slot, param_id, value) in edited_params {
                    ch.clap_cmd_tx.send(ClapTrackCommand::SetParam {
                        track_id,
                        role: role_slot,
                        param_id,
                        value,
                    });
                }
            }
            self.doc.dirty = true;
        }
        // Gesture finished: fold the final plug-in state into the project
        // WITHOUT a second undo step, so a later unrelated Undo cannot
        // revert this parameter edit. This must run after the SetParam
        // sends (matching the floating editor window): ending the
        // gesture first snapshots the plug-in's pre-edit state.
        if !param_held {
            self.end_param_gesture(crate::edit::ParamGestureKey::DeviceChain);
        }

        if let Some(req) = request {
            self.apply_chain_request(track_id, req, ui_time);
        }
        (gesture_active, discrete_edited)
    }

    /// One insertion path for the rack, command palette and plug-in browser.
    pub(super) fn insert_master_effect(
        &mut self,
        plugin: daw_engine::DiscoveredClapPlugin,
        time: f64,
    ) {
        if !plugin.is_effect {
            self.set_status("Choose a track for instruments", true, time);
            return;
        }
        if self.project.master_effects.len() >= MAX_TRACK_EFFECTS {
            self.set_status("Master effects full", true, time);
            return;
        }
        self.edit(
            crate::edit::Sync::CLAP | crate::edit::Sync::SEQUENCE,
            |app| {
                app.project.master_effects.push(ClapPluginConfig {
                    isolated: plugin.default_isolation(),
                    bundle_path: plugin.path.to_string_lossy().into_owned(),
                    plugin_id: plugin.id.clone(),
                    plugin_name: plugin.name.clone(),
                    ..Default::default()
                });
            },
        );
        if !self.undo.last_edit_rejected {
            self.set_status(format!("Added {} to Master", plugin.name), false, time);
        }
    }

    /// Master-bus device chain: the insert effects on `MASTER_BUS_ID`,
    /// edited through the same cards/requests as a track chain but applied
    /// to `project.master_effects` (see [`Self::apply_master_chain_request`]).
    fn draw_master_device_chain(&mut self, ui: &mut egui::Ui, ui_time: f64) -> (bool, bool) {
        let track_id = daw_core::MASTER_BUS_ID;

        let mut request: Option<ChainRequest> = None;
        let mut edited_params: Vec<(ClapPluginRole, u32, f64)> = Vec::new();
        let mut param_held = false;

        self.device_chain.auto_eq_claimed = false;
        egui::ScrollArea::both()
            .id_salt("master_device_chain_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.horizontal_top(|ui| {
                    let effects: Vec<ClapPluginConfig> = self.project.master_effects.clone();
                    let effect_count = effects.len();
                    if effects.is_empty() {
                        ui.weak(
                            "No master inserts yet — add one on the right, or with \
                             Delay/Reverb in the mixer master strip.",
                        );
                    }
                    for (index, cfg) in effects.iter().enumerate() {
                        self.device_card(
                            ui,
                            ui_time,
                            track_id,
                            ClapPluginRole::Effect(index as u8),
                            cfg,
                            Some((index, effect_count)),
                            &mut request,
                            &mut edited_params,
                            &mut param_held,
                        );
                    }
                    if effect_count < MAX_TRACK_EFFECTS {
                        rack_card(ui, |ui| {
                            ui.set_width(150.0);
                            ui.label(theme::micro_heading("Insert"));
                            let mut chosen: Option<usize> = None;
                            theme::Dropdown::new("master_device_chain_add_fx", "+ Add FX")
                                .small()
                                .width(130.0)
                                .show(ui, |ui| {
                                    for (idx, plugin) in self.clap.discovered.iter().enumerate() {
                                        if plugin.is_effect
                                            && ui
                                                .selectable_label(
                                                    false,
                                                    format!("{} ({})", plugin.name, plugin.id),
                                                )
                                                .clicked()
                                        {
                                            chosen = Some(idx);
                                            ui.close();
                                        }
                                    }
                                });
                            if let Some(idx) = chosen {
                                request = Some(ChainRequest::AddEffect(idx));
                            }
                        });
                    } else {
                        ui.label(format!("Max {MAX_TRACK_EFFECTS} inserts"));
                    }
                });
            });

        // Same parameter-edit tail as the track chain (gesture snapshot,
        // cache reflection, SetParam sends, then gesture end), keyed on
        // the master bus.
        self.apply_device_param_edits(track_id, &edited_params, param_held);
        for (role_slot, param_id, value) in &edited_params {
            if let Some(rec) = self.clap.mounted.get(&(track_id, *role_slot))
                && let Some((_, params)) = self.device_chain.param_cache.get_mut(&rec.instance_id)
                && let Some(param) = params.iter_mut().find(|p| p.id == *param_id)
            {
                param.value = *value;
            }
        }
        if !edited_params.is_empty() {
            if let Some(ch) = &mut self.audio.engine {
                for (role_slot, param_id, value) in edited_params {
                    ch.clap_cmd_tx.send(ClapTrackCommand::SetParam {
                        track_id,
                        role: role_slot,
                        param_id,
                        value,
                    });
                }
            }
            self.doc.dirty = true;
        }
        // After the SetParam sends, matching the track chain and the
        // floating editor window (see `draw_device_chain`).
        if !param_held {
            self.end_param_gesture(crate::edit::ParamGestureKey::DeviceChain);
        }
        if let Some(req) = request {
            self.apply_master_chain_request(req, ui_time);
        }
        (false, false)
    }

    /// Applies a [`ChainRequest`] raised by a master-bus device card:
    /// structural edits go through the same snapshot → mutate → commit
    /// funnel as track chains, but against `project.master_effects`.
    fn apply_master_chain_request(&mut self, request: ChainRequest, ui_time: f64) {
        const MASTER: u64 = daw_core::MASTER_BUS_ID;
        match request {
            ChainRequest::Compare(role, action) => {
                self.compare_device(MASTER, role, action, ui_time);
            }
            ChainRequest::BuiltinPreset { role, params } => {
                self.snapshot_clap_states_into_project();
                let before = self.project.clone();
                let plugin_id =
                    crate::clap_ui::project_plugin_slot_mut(&mut self.project, MASTER, role)
                        .map(|cfg| cfg.plugin_id.clone());
                let Some(blob) = plugin_id
                    .as_deref()
                    .and_then(|id| daw_plugins::preset_state(id, params))
                else {
                    return;
                };
                if let Some(cfg) =
                    crate::clap_ui::project_plugin_slot_mut(&mut self.project, MASTER, role)
                {
                    let merged = daw_plugins::merge_preset_state(&cfg.state_blob, &blob);
                    cfg.state_blob = merged.into();
                }
                self.commit_edit(&before, crate::edit::Sync::CLAP);
                if let Some(instance_id) = self
                    .clap
                    .mounted
                    .get(&(MASTER, role))
                    .map(|rec| rec.instance_id)
                {
                    self.device_chain.param_cache.remove(&instance_id);
                }
            }
            ChainRequest::ToggleBypass(slot) => {
                // Master slots are effects only; an instrument-slot toggle
                // (None) has no master equivalent.
                let Some(idx) = slot else { return };
                self.snapshot_clap_states_into_project();
                let before = self.project.clone();
                if let Some(cfg) = self.project.master_effects.get_mut(idx) {
                    cfg.bypassed = !cfg.bypassed;
                }
                self.commit_edit(
                    &before,
                    crate::edit::Sync::CLAP | crate::edit::Sync::SEQUENCE,
                );
            }
            ChainRequest::ToggleIsolated(slot) => {
                if slot.is_some() {
                    self.toggle_isolation(MASTER, slot, ui_time);
                }
            }
            ChainRequest::RemoveEffect(index) => {
                self.snapshot_clap_states_into_project();
                let before = self.project.clone();
                if index < self.project.master_effects.len() {
                    self.project.master_effects.remove(index);
                }
                match self.clap.editor_slot {
                    Some((owner, ClapPluginRole::Effect(i)))
                        if owner == MASTER && usize::from(i) == index =>
                    {
                        self.clap.editor_slot = None;
                    }
                    Some((owner, ClapPluginRole::Effect(i)))
                        if owner == MASTER && usize::from(i) > index =>
                    {
                        self.clap.editor_slot = Some((MASTER, ClapPluginRole::Effect(i - 1)));
                    }
                    _ => {}
                }
                self.commit_edit(
                    &before,
                    crate::edit::Sync::CLAP
                        | crate::edit::Sync::SEQUENCE
                        | crate::edit::Sync::MODULATION,
                );
            }
            ChainRequest::MoveEffect(index, dir) => {
                self.snapshot_clap_states_into_project();
                let before = self.project.clone();
                let len = self.project.master_effects.len();
                let can_move = (dir < 0 && index > 0) || (dir > 0 && index + 1 < len);
                if dir < 0 && index > 0 {
                    self.project.master_effects.swap(index, index - 1);
                } else if dir > 0 && index + 1 < len {
                    self.project.master_effects.swap(index, index + 1);
                }
                if can_move {
                    let other = (index as i32 + dir) as u8;
                    match self.clap.editor_slot {
                        Some((owner, ClapPluginRole::Effect(i)))
                            if owner == MASTER && usize::from(i) == index =>
                        {
                            self.clap.editor_slot = Some((MASTER, ClapPluginRole::Effect(other)));
                        }
                        Some((owner, ClapPluginRole::Effect(i)))
                            if owner == MASTER && i == other =>
                        {
                            self.clap.editor_slot =
                                Some((MASTER, ClapPluginRole::Effect(index as u8)));
                        }
                        _ => {}
                    }
                }
                self.commit_edit(
                    &before,
                    crate::edit::Sync::CLAP
                        | crate::edit::Sync::SEQUENCE
                        | crate::edit::Sync::MODULATION,
                );
            }
            ChainRequest::AddEffect(discovered_idx) => {
                let Some(plugin) = self.clap.discovered.get(discovered_idx).cloned() else {
                    return;
                };
                self.insert_master_effect(plugin, ui_time);
            }
            ChainRequest::OpenEditor(role_slot) => {
                self.clap.editor_slot = Some((MASTER, role_slot));
            }
            ChainRequest::ToggleWindow(instance_id, title) => {
                if let Some(loaded) = self.clap.instances.get_mut(&instance_id) {
                    if loaded.editor_open() {
                        loaded.close_editor();
                    } else if let Err(err) = loaded.open_editor(&title) {
                        self.set_status(format!("Could not open editor: {err}"), true, ui_time);
                    }
                }
            }
            // Synth presets and drum-pad actions only exist on track chains.
            ChainRequest::SynthPreset(_)
            | ChainRequest::DrumTap(_)
            | ChainRequest::DrumPadCommit { .. }
            | ChainRequest::DrumPadClear(_)
            | ChainRequest::DrumPadLoad(_) => {}
        }
    }

    fn bind_mod_target(target: &mut daw_core::ModTarget, slot: u8, param: u32) {
        // A new slot is an explicit choice. Otherwise normalization would
        // follow the previous UID and silently undo the picker selection.
        target.plugin_uid = 0;
        target.slot = slot;
        target.param_id = param;
    }

    fn remove_modulator(&mut self, track_id: u64, index: usize) -> bool {
        let Some(track) = self.project.track_mut(track_id) else {
            return false;
        };
        if index >= track.modulators.len() {
            return false;
        }
        track.modulators.remove(index);
        self.project
            .remap_midi_mod_indices(track_id, |old| match usize::from(old).cmp(&index) {
                std::cmp::Ordering::Equal => None,
                std::cmp::Ordering::Less => Some(old),
                std::cmp::Ordering::Greater => Some(old - 1),
            });
        self.sync_consumed_midi_ccs();
        true
    }

    fn modulators_card(&mut self, ui: &mut egui::Ui, track_id: u64, ui_time: f64) -> (bool, bool) {
        let modulators = self
            .project
            .track(track_id)
            .map_or_else(Vec::new, |t| t.modulators.clone());
        // Instrument params for the target picker.
        let inst_params = self
            .clap
            .mounted
            .get(&(track_id, ClapPluginRole::Instrument))
            .map(|rec| rec.instance_id)
            .map(|id| self.chain_params(id, ui_time))
            .unwrap_or_default();
        // Insert-effect params (slot = effect index + 1) so targets can
        // address inserts as well as the instrument (slot 0).
        let effect_count = self
            .project
            .track(track_id)
            .map_or(0, |t| t.clap_effects.len());
        let mut effect_params: Vec<Vec<ClapParamInfo>> = Vec::new();
        for fx_index in 0..effect_count {
            let role = ClapPluginRole::Effect(fx_index as u8);
            let params = self
                .clap
                .mounted
                .get(&(track_id, role))
                .map(|rec| rec.instance_id)
                .map(|id| self.chain_params(id, ui_time))
                .unwrap_or_default();
            effect_params.push(params);
        }
        let mut changed = false;
        let mut gesture = false;
        let mut discrete = false;
        rack_card(ui, |ui| {
            ui.set_width(220.0);
            ui.label(theme::micro_heading("Modulators"));
            let mut remove_idx: Option<usize> = None;
            for (idx, modulator) in modulators.iter().enumerate() {
                ui.horizontal(|ui| {
                    let label = match modulator.source {
                        daw_core::ModSource::Lfo { rate_hz, .. } => {
                            format!("LFO {:.2} Hz", rate_hz)
                        }
                        daw_core::ModSource::EnvFollower { .. } => "Env Follow".to_owned(),
                        daw_core::ModSource::Macro { value } => format!("Macro {value:.2}"),
                    };
                    ui.label(label);
                    if ui
                        .add(Button::icon(Icon::Close).small().kind(Kind::Ghost))
                        .clicked()
                    {
                        remove_idx = Some(idx);
                        discrete = true;
                    }
                });
                match modulator.source {
                    daw_core::ModSource::Lfo {
                        shape,
                        rate_hz,
                        sync_beats,
                        phase,
                    } => {
                        let mut chosen_shape: Option<daw_core::LfoShape> = None;
                        let mut synced = sync_beats.is_some();
                        let mut beats = sync_beats.unwrap_or(1.0);
                        let mut rate = rate_hz;
                        ui.horizontal(|ui| {
                            let shape_label = match shape {
                                daw_core::LfoShape::Sine => "Sine",
                                daw_core::LfoShape::Triangle => "Triangle",
                                daw_core::LfoShape::Square => "Square",
                                daw_core::LfoShape::Saw => "Saw",
                            };
                            theme::Dropdown::new(format!("lfo_shape_{idx}"), shape_label)
                                .small()
                                .width(90.0)
                                .show(ui, |ui| {
                                    for (candidate, label) in [
                                        (daw_core::LfoShape::Sine, "Sine"),
                                        (daw_core::LfoShape::Triangle, "Triangle"),
                                        (daw_core::LfoShape::Square, "Square"),
                                        (daw_core::LfoShape::Saw, "Saw"),
                                    ] {
                                        if ui.selectable_label(candidate == shape, label).clicked()
                                        {
                                            chosen_shape = Some(candidate);
                                            ui.close();
                                        }
                                    }
                                });
                            if ui.checkbox(&mut synced, "Sync").changed() {
                                discrete = true;
                            }
                        });
                        let slider_resp = if synced {
                            ui.add(theme::Slider::new(&mut beats, 0.25..=8.0).label("Beats"))
                        } else {
                            ui.add(theme::Slider::new(&mut rate, 0.05..=20.0).label("Rate Hz"))
                        };
                        crate::track_slider_undo(&slider_resp, &mut gesture, &mut discrete);
                        let slider_changed = slider_resp.changed();
                        if (slider_changed
                            || chosen_shape.is_some()
                            || synced != sync_beats.is_some())
                            && let Some(track) = self.project.track_mut(track_id)
                            && let Some(m) = track.modulators.get_mut(idx)
                        {
                            m.source = daw_core::ModSource::Lfo {
                                shape: chosen_shape.unwrap_or(shape),
                                rate_hz: rate,
                                sync_beats: synced.then_some(beats),
                                phase,
                            };
                            changed = true;
                            discrete |= chosen_shape.is_some();
                        }
                    }
                    daw_core::ModSource::EnvFollower {
                        attack_ms,
                        release_ms,
                        ..
                    } => {
                        let mut attack = attack_ms;
                        let mut release = release_ms;
                        let ra =
                            ui.add(theme::Slider::new(&mut attack, 0.1..=200.0).label("Attack ms"));
                        crate::track_slider_undo(&ra, &mut gesture, &mut discrete);
                        let rr = ui.add(
                            theme::Slider::new(&mut release, 1.0..=2000.0).label("Release ms"),
                        );
                        crate::track_slider_undo(&rr, &mut gesture, &mut discrete);
                        if (ra.changed() || rr.changed())
                            && let Some(track) = self.project.track_mut(track_id)
                            && let Some(m) = track.modulators.get_mut(idx)
                        {
                            let source_track_id = match &m.source {
                                daw_core::ModSource::EnvFollower {
                                    source_track_id, ..
                                } => *source_track_id,
                                _ => None,
                            };
                            m.source = daw_core::ModSource::EnvFollower {
                                source_track_id,
                                attack_ms: attack,
                                release_ms: release,
                            };
                            changed = true;
                        }
                    }
                    daw_core::ModSource::Macro { value } => {
                        let mut v = value;
                        let resp = ui.add(theme::Slider::new(&mut v, 0.0..=1.0).label("Value"));
                        crate::track_slider_undo(&resp, &mut gesture, &mut discrete);
                        if resp.changed()
                            && let Some(track) = self.project.track_mut(track_id)
                            && let Some(m) = track.modulators.get_mut(idx)
                        {
                            m.source = daw_core::ModSource::Macro { value: v };
                            changed = true;
                        }
                    }
                }
                if let Some(target) = modulator.targets.first() {
                    // Target picker over the instrument's and inserts'
                    // parameters (slot 0 = instrument, slot n+1 = insert n).
                    let all_params: Vec<(u8, &ClapParamInfo)> =
                        inst_params
                            .iter()
                            .map(|p| (0_u8, p))
                            .chain(effect_params.iter().enumerate().flat_map(
                                |(fx_index, params)| {
                                    params.iter().map(move |p| ((fx_index + 1) as u8, p))
                                },
                            ))
                            .collect();
                    let param_name = all_params
                        .iter()
                        .find(|(slot, p)| *slot == target.slot && p.id == target.param_id)
                        .map_or_else(
                            || format!("Param {}", target.param_id),
                            |(_, p)| p.name.clone(),
                        );
                    let mut chosen: Option<(u8, u32)> = None;
                    theme::Dropdown::new(format!("mod_target_{idx}"), param_name)
                        .small()
                        .width(140.0)
                        .show(ui, |ui| {
                            for (slot, param) in &all_params {
                                let label = if *slot == 0 {
                                    param.name.clone()
                                } else {
                                    format!("FX{}: {}", slot, param.name)
                                };
                                if ui
                                    .selectable_label(
                                        *slot == target.slot && param.id == target.param_id,
                                        label,
                                    )
                                    .clicked()
                                {
                                    chosen = Some((*slot, param.id));
                                    ui.close();
                                }
                            }
                        });
                    let mut depth = target.depth;
                    let resp = crate::theme::native_slider(
                        ui,
                        egui::Slider::new(&mut depth, -1.0..=1.0).text("Depth"),
                    );
                    crate::track_slider_undo(&resp, &mut gesture, &mut discrete);
                    if (resp.changed() || chosen.is_some())
                        && let Some(track) = self.project.track_mut(track_id)
                        && let Some(m) = track.modulators.get_mut(idx)
                        && let Some(t) = m.targets.first_mut()
                    {
                        t.depth = depth;
                        if let Some((slot, id)) = chosen {
                            Self::bind_mod_target(t, slot, id);
                        }
                        changed = true;
                        discrete |= chosen.is_some();
                    }
                } else if ui.add(Button::new("+ Add Target").small()).clicked()
                    && let Some(track) = self.project.track_mut(track_id)
                    && let Some(m) = track.modulators.get_mut(idx)
                    && m.targets.len() < daw_core::MAX_MOD_TARGETS
                {
                    let (slot, param_id) = match inst_params.first() {
                        Some(p) => (0_u8, p.id),
                        None => effect_params
                            .iter()
                            .enumerate()
                            .find_map(|(fx_index, params)| {
                                params.first().map(|p| ((fx_index + 1) as u8, p.id))
                            })
                            .unwrap_or((0, 0)),
                    };
                    m.targets.push(daw_core::ModTarget {
                        plugin_uid: 0,
                        slot,
                        param_id,
                        depth: 0.5,
                    });
                    changed = true;
                    discrete = true;
                }
            }
            if let Some(idx) = remove_idx
                && self.remove_modulator(track_id, idx)
            {
                changed = true;
                discrete = true;
            }
            let mods_full = self
                .project
                .track(track_id)
                .is_some_and(|t| t.modulators.len() >= daw_core::MAX_MODULATORS);
            ui.horizontal(|ui| {
                for (label, source) in [
                    (
                        "+ LFO",
                        daw_core::ModSource::Lfo {
                            shape: daw_core::LfoShape::Sine,
                            rate_hz: 2.0,
                            sync_beats: None,
                            phase: 0.0,
                        },
                    ),
                    (
                        "+ Env",
                        daw_core::ModSource::EnvFollower {
                            source_track_id: None,
                            attack_ms: 10.0,
                            release_ms: 100.0,
                        },
                    ),
                    ("+ Macro", daw_core::ModSource::Macro { value: 0.5 }),
                ] {
                    if ui
                        .add_enabled(!mods_full, Button::new(label).small())
                        .on_disabled_hover_text(format!(
                            "Up to {} modulators per track. Remove one to add another",
                            daw_core::MAX_MODULATORS
                        ))
                        .clicked()
                        && let Some(track) = self.project.track_mut(track_id)
                        && track.modulators.len() < daw_core::MAX_MODULATORS
                    {
                        track.modulators.push(daw_core::TrackModulator {
                            source,
                            targets: vec![daw_core::ModTarget {
                                plugin_uid: 0,
                                slot: 0,
                                param_id: inst_params.first().map_or(0, |p| p.id),
                                depth: 0.5,
                            }],
                        });
                        changed = true;
                        discrete = true;
                    }
                }
            });
        });
        if changed {
            self.project.normalize_plugin_refs();
        }
        if changed && let Some(track) = self.project.track(track_id) {
            let mods = track.fixed_modulators();
            self.send_command(daw_core::Command::SetTrackModulators {
                track_id,
                modulators: Box::new(mods),
            });
        }
        (gesture, discrete)
    }

    fn note_fx_card(&mut self, ui: &mut egui::Ui, track_id: u64) -> (bool, bool) {
        let fx: Vec<daw_core::NoteFxConfig> = self
            .project
            .track(track_id)
            .map_or_else(Vec::new, |t| t.note_fx.clone());
        let find = |pred: fn(&daw_core::NoteFxConfig) -> bool| fx.iter().find(|c| pred(c));
        let arp_on =
            find(|c| matches!(c, daw_core::NoteFxConfig::Arpeggiator { enabled: true, .. }))
                .is_some();
        let chord_on =
            find(|c| matches!(c, daw_core::NoteFxConfig::Chord { enabled: true, .. })).is_some();
        let scale_on = find(|c| {
            matches!(
                c,
                daw_core::NoteFxConfig::ScaleEnforcer { enabled: true, .. }
            )
        })
        .is_some();
        let chance_on =
            find(|c| matches!(c, daw_core::NoteFxConfig::NoteChance { enabled: true, .. }))
                .is_some();
        let probability = fx
            .iter()
            .find_map(|c| match c {
                daw_core::NoteFxConfig::NoteChance { probability, .. } => Some(*probability),
                _ => None,
            })
            .unwrap_or(0.8);
        let arp_mode = fx
            .iter()
            .find_map(|c| match c {
                daw_core::NoteFxConfig::Arpeggiator { mode, .. } => Some(*mode),
                _ => None,
            })
            .unwrap_or_default();
        let mut changed = false;
        let mut gesture = false;
        let mut discrete = false;
        rack_card(ui, |ui| {
            ui.set_width(190.0);
            ui.label(theme::micro_heading("Note FX"));
            // Chips flow on their own wrapped rows: inside the horizontal
            // device-chain strip the card's layout is left-to-right, so
            // unwrapped chips (Arp / Mode: Up / Chord / Scale / Chance)
            // overflow the 190px card and clip into each other.
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let toggle =
                    |selff: &mut Self,
                     ui: &mut egui::Ui,
                     label: &str,
                     on: bool,
                     make: &dyn Fn(bool) -> daw_core::NoteFxConfig|
                     -> bool {
                        if ui
                            .add(Button::new(label).small().toggled(
                                on,
                                role::ACCENT,
                                OnStyle::Tint,
                            ))
                            .clicked()
                            && let Some(track) = selff.project.track_mut(track_id)
                        {
                            let probe = make(true);
                            let fx_len = track.note_fx.len();
                            match track.note_fx.iter_mut().find(|c| {
                                std::mem::discriminant(*c) == std::mem::discriminant(&probe)
                            }) {
                                Some(existing) => *existing = make(!on),
                                None if fx_len < daw_core::MAX_NOTE_FX => {
                                    track.note_fx.push(make(true));
                                }
                                None => {}
                            }
                            return true;
                        }
                        false
                    };
                changed |= toggle(self, ui, "Arp", arp_on, &|enabled| {
                    daw_core::NoteFxConfig::Arpeggiator {
                        enabled,
                        rate: daw_core::GridDivision::Sixteenth,
                        mode: arp_mode,
                        octaves: 2,
                        gate: 0.9,
                    }
                });
                if ui
                    .add(
                        Button::new(format!(
                            "Mode: {}",
                            match arp_mode {
                                daw_core::ArpMode::Up => "Up",
                                daw_core::ArpMode::Down => "Down",
                                daw_core::ArpMode::UpDown => "UpDown",
                                daw_core::ArpMode::Random => "Random",
                            }
                        ))
                        .small(),
                    )
                    .clicked()
                    && let Some(track) = self.project.track_mut(track_id)
                {
                    let next = match arp_mode {
                        daw_core::ArpMode::Up => daw_core::ArpMode::Down,
                        daw_core::ArpMode::Down => daw_core::ArpMode::UpDown,
                        daw_core::ArpMode::UpDown => daw_core::ArpMode::Random,
                        daw_core::ArpMode::Random => daw_core::ArpMode::Up,
                    };
                    for cfg in &mut track.note_fx {
                        if let daw_core::NoteFxConfig::Arpeggiator { mode, .. } = cfg {
                            *mode = next;
                        }
                    }
                    changed = true;
                    discrete = true;
                }
                changed |= toggle(self, ui, "Chord", chord_on, &|enabled| {
                    daw_core::NoteFxConfig::Chord {
                        enabled,
                        intervals: [4, 7, 12, 0],
                    }
                });
                changed |= toggle(self, ui, "Scale", scale_on, &|enabled| {
                    daw_core::NoteFxConfig::ScaleEnforcer {
                        enabled,
                        root: 0,
                        kind: 0,
                    }
                });
                changed |= toggle(self, ui, "Chance", chance_on, &|enabled| {
                    daw_core::NoteFxConfig::NoteChance {
                        enabled,
                        probability,
                    }
                });
            });
            // Toggles/mode above are discrete edits; the probability slider
            // below tracks gesture vs discrete separately.
            discrete |= changed;
            if chance_on {
                let mut p = probability;
                let resp = crate::theme::native_slider(
                    ui,
                    egui::Slider::new(&mut p, 0.0..=1.0).text("Probability"),
                );
                crate::track_slider_undo(&resp, &mut gesture, &mut discrete);
                if resp.changed()
                    && let Some(track) = self.project.track_mut(track_id)
                {
                    for cfg in &mut track.note_fx {
                        if let daw_core::NoteFxConfig::NoteChance { probability, .. } = cfg {
                            *probability = p;
                        }
                    }
                    changed = true;
                }
            }
        });
        if changed && let Some(track) = self.project.track(track_id) {
            let fx = track.fixed_note_fx();
            self.send_command(daw_core::Command::SetTrackNoteFx {
                track_id,
                note_fx: fx,
            });
        }
        (gesture, discrete)
    }

    /// Mini live oscilloscope from selected-track telemetry (flat when the
    /// engine is absent or the last publish was torn).
    fn paint_telemetry_scope(&self, ui: &mut egui::Ui) {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(190.0, 36.0), egui::Sense::hover());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 3.0, theme::palette::WELL);
        painter.rect_stroke(
            rect,
            3.0,
            egui::Stroke::new(1.0, theme::palette::LINE),
            egui::StrokeKind::Inside,
        );
        painter.hline(
            rect.x_range(),
            rect.center().y,
            egui::Stroke::new(0.75, theme::palette::LINE_SOFT),
        );
        let mut samples = [0.0_f32; daw_core::SCOPE_SAMPLES];
        let read = self
            .audio
            .engine
            .as_ref()
            .is_some_and(|ch| ch.telemetry.read_scope(&mut samples));
        if !read {
            return;
        }
        let mut points: Vec<egui::Pos2> = Vec::with_capacity(samples.len());
        for (index, value) in samples.iter().enumerate() {
            let x = rect.left() + rect.width() * (index as f32 / (samples.len() - 1) as f32);
            let y = rect.center().y - value.clamp(-1.0, 1.0) * rect.height() * 0.45;
            points.push(egui::pos2(x, y));
        }
        painter.add(egui::Shape::line(
            points,
            egui::Stroke::new(1.5, role::ACCENT),
        ));
    }

    /// Built-in synth (track patch) device card: waveform + ADSR mirrored
    /// through the frame undo funnel, live ADSR/filter graphs, mini scope,
    /// and one-click presets (one undo step each via `ChainRequest`).
    fn builtin_synth_card(
        &mut self,
        ui: &mut egui::Ui,
        track_id: u64,
        request: &mut Option<ChainRequest>,
        gesture: &mut bool,
        discrete: &mut bool,
    ) {
        let Some(track) = self.project.track(track_id) else {
            return;
        };
        let mut patch = track.patch;
        let adsr = patch.adsr;
        let filter = track.filter;
        let mut changed = false;
        rack_card(ui, |ui| {
            ui.set_width(214.0);
            ui.label(theme::micro_heading("Built-in Synth"));
            ui.horizontal(|ui| {
                theme::caption(ui, "Wave");
                let mut wave = patch.waveform;
                if theme::segmented(
                    ui,
                    "device_waveform",
                    &mut wave,
                    &[
                        (daw_core::Waveform::Sine, daw_core::Waveform::Sine.label()),
                        (daw_core::Waveform::Saw, daw_core::Waveform::Saw.label()),
                        (
                            daw_core::Waveform::Square,
                            daw_core::Waveform::Square.label(),
                        ),
                    ],
                    theme::Size::Small,
                ) {
                    patch.waveform = wave;
                    changed = true;
                    *discrete = true;
                }
            });
            // Live ADSR graph.
            {
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(190.0, 52.0), egui::Sense::hover());
                let painter = ui.painter_at(rect);
                painter.rect_filled(rect, 3.0, theme::palette::WELL);
                let points = daw_plugins::host_api::envelope::adsr_curve_points(
                    adsr.attack_secs,
                    adsr.decay_secs,
                    adsr.sustain_level,
                    adsr.release_secs,
                );
                let line: Vec<egui::Pos2> = points
                    .iter()
                    .map(|&(x, y)| {
                        egui::pos2(
                            rect.left() + x * rect.width(),
                            rect.bottom() - y * rect.height(),
                        )
                    })
                    .collect();
                painter.add(egui::Shape::line(
                    line,
                    egui::Stroke::new(1.5, role::ACCENT),
                ));
                for &(x, y) in &points {
                    painter.circle_filled(
                        egui::pos2(
                            rect.left() + x * rect.width(),
                            rect.bottom() - y * rect.height(),
                        ),
                        2.0,
                        role::ACCENT,
                    );
                }
            }
            let mut adsr = patch.adsr;
            for (label, value, range) in [
                ("Attack", &mut adsr.attack_secs, 0.002..=1.0_f32),
                ("Decay", &mut adsr.decay_secs, 0.005..=2.0_f32),
                ("Sustain", &mut adsr.sustain_level, 0.0..=1.0_f32),
                ("Release", &mut adsr.release_secs, 0.005..=2.5_f32),
            ] {
                let resp =
                    crate::theme::native_slider(ui, egui::Slider::new(value, range).text(label));
                changed |= resp.changed();
                crate::track_slider_undo(&resp, &mut *gesture, &mut *discrete);
            }
            patch.adsr = adsr;
            let mut gain = patch.gain;
            let resp = crate::theme::native_slider(
                ui,
                egui::Slider::new(&mut gain, 0.0..=1.0).text("Level"),
            );
            changed |= resp.changed();
            crate::track_slider_undo(&resp, &mut *gesture, &mut *discrete);
            patch.gain = gain;
            // Live track-filter response (flat when bypassed).
            {
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(190.0, 40.0), egui::Sense::hover());
                let painter = ui.painter_at(rect);
                painter.rect_filled(rect, 3.0, theme::palette::WELL);
                painter.hline(
                    rect.x_range(),
                    rect.center().y,
                    egui::Stroke::new(0.75, theme::palette::LINE_SOFT),
                );
                let mut line: Vec<egui::Pos2> = Vec::with_capacity(49);
                for i in 0..=48 {
                    let frac = i as f32 / 48.0;
                    let freq = 20.0_f32 * 1000.0_f32.powf(frac);
                    let db = if filter.enabled {
                        daw_plugins::host_api::filter::response_db(
                            daw_plugins::host_api::filter::FilterMode::LowPass,
                            filter.cutoff_hz,
                            filter.resonance,
                            freq,
                            48_000.0,
                        ) as f32
                    } else {
                        0.0
                    };
                    line.push(egui::pos2(
                        rect.left() + frac * rect.width(),
                        rect.center().y - (db / 24.0).clamp(-1.0, 1.0) * rect.height() * 0.45,
                    ));
                }
                painter.add(egui::Shape::line(
                    line,
                    egui::Stroke::new(
                        1.5,
                        if filter.enabled {
                            role::ACCENT
                        } else {
                            theme::palette::TEXT_FAINT
                        },
                    ),
                ));
            }
            self.paint_telemetry_scope(ui);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for (index, preset) in SYNTH_CARD_PRESETS.iter().enumerate() {
                    if ui.add(Button::new(preset.name).small()).clicked() {
                        *request = Some(ChainRequest::SynthPreset(index));
                    }
                }
            });
        });
        if changed && let Some(track) = self.project.track_mut(track_id) {
            let waveform_changed = track.patch.waveform != patch.waveform;
            track.patch = patch;
            if waveform_changed {
                self.send_command(Command::SetTrackWaveform {
                    track_id,
                    waveform: patch.waveform,
                });
            }
            self.send_command(Command::SetTrackAdsr {
                track_id,
                adsr: patch.adsr,
            });
            self.send_command(Command::SetTrackGain {
                track_id,
                gain: patch.gain,
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn device_card(
        &mut self,
        ui: &mut egui::Ui,
        ui_time: f64,
        track_id: u64,
        role_slot: ClapPluginRole,
        cfg: &ClapPluginConfig,
        slot: Option<(usize, usize)>,
        request: &mut Option<ChainRequest>,
        edited: &mut Vec<(ClapPluginRole, u32, f64)>,
        param_held: &mut bool,
    ) {
        let instance_id = self
            .clap
            .mounted
            .get(&(track_id, role_slot))
            .map(|rec| rec.instance_id);
        let is_eq = crate::clap_ui::builtin_kind(&cfg.plugin_id) == crate::clap_ui::BuiltinKind::Eq;
        let key = (track_id, cfg.uid);
        // A wide pane (a maximized window) opens the chain's first EQ in its
        // detailed view unless the user collapsed it or expanded another one.
        let auto_expand = is_eq
            && ui.clip_rect().width() >= 1300.0
            && self.device_chain.expanded_eq.is_none()
            && !self.device_chain.collapsed_eq.contains(&key)
            && !self.device_chain.auto_eq_claimed;
        if auto_expand {
            self.device_chain.auto_eq_claimed = true;
        }
        let expanded = is_eq && (self.device_chain.expanded_eq == Some(key) || auto_expand);
        let width = (ui.clip_rect().width() - 270.).clamp(360., 1040.);
        let card = rack_card(ui, |ui| {
            // The drum rack needs the pad grid plus the pad inspector.
            ui.set_width(match crate::clap_ui::builtin_kind(&cfg.plugin_id) {
                crate::clap_ui::BuiltinKind::Delay => 364.0,
                crate::clap_ui::BuiltinKind::DrumRack => 520.0,
                crate::clap_ui::BuiltinKind::Eq if expanded => width,
                _ => 230.0,
            });
            ui.horizontal(|ui| {
                ui.label(theme::micro_heading(match role_slot {
                    ClapPluginRole::Instrument => "Instrument",
                    ClapPluginRole::Effect(_) => "Insert",
                }));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if let Some((fx_idx, _)) = slot
                        && ui
                            .add(Button::icon(Icon::Close).small().kind(Kind::Ghost))
                            .clicked()
                    {
                        *request = Some(ChainRequest::RemoveEffect(fx_idx));
                    }
                    if ui
                        .add(
                            Button::new("Bypass")
                                .small()
                                .toggled(cfg.bypassed, role::RECORD, OnStyle::Solid)
                                .tooltip("Bypass this plug-in"),
                        )
                        .clicked()
                    {
                        *request = Some(ChainRequest::ToggleBypass(slot.map(|(i, _)| i)));
                    }
                    let bundle=std::path::Path::new(&cfg.bundle_path);
                    if daw_engine::clap_host::requires_plugin_bridge(bundle) {
                        ui.weak("Isolated").on_hover_text("This format always runs in a separate process.");
                    } else if !daw_engine::clap_host::is_builtin_bundle(bundle)
                        && ui.add(
                                Button::new(if self.device_chain.pending_isolation.contains_key(&(track_id, role_slot)) {
                                        "Cancel isolation"
                                    } else {
                                        "Isolated"
                                    })
                                    .small()
                                    .toggled(cfg.isolated, role::ACCENT, OnStyle::Solid)
                                    .tooltip("Run in a separate process for crash protection. Adds buffering during live playback."),
                            ).clicked()
                    {
                        *request = Some(ChainRequest::ToggleIsolated(slot.map(|(i, _)| i)));
                    }
                });
            });
            ui.label(plugin_label(cfg).to_owned());
            let active_b = self
                .project
                .device_comparisons
                .get(&(track_id, cfg.uid))
                .is_some_and(|state| state.matches(cfg) && state.active_b);
            ui.horizontal(|ui| {
                for (label, selected) in [("A", !active_b), ("B", active_b)] {
                    let button = Button::new(label)
                        .small()
                        .toggled(selected, role::ACCENT, OnStyle::Solid)
                        .tooltip("Switch sounds and keep edits. Only the active sound is saved with the project.");
                    if ui.add(button).clicked() && !selected {
                        *request = Some(ChainRequest::Compare(role_slot, CompareAction::Switch));
                    }
                }
                let copy = Button::new(if active_b { "B → A" } else { "A → B" })
                    .small()
                    .tooltip("Copy the current sound over the other slot without switching");
                if ui.add(copy).clicked() {
                    *request = Some(ChainRequest::Compare(role_slot, CompareAction::Copy));
                }
            });
            ui.horizontal(|ui| {
                if let Some((index, count)) = slot {
                    if ui
                        .add_enabled(index > 0, Button::new("←").small())
                        .clicked()
                    {
                        *request = Some(ChainRequest::MoveEffect(index, -1));
                    }
                    if ui
                        .add_enabled(index + 1 < count, Button::new("→").small())
                        .clicked()
                    {
                        *request = Some(ChainRequest::MoveEffect(index, 1));
                    }
                }
                if is_eq
                    && ui
                        .add(
                            Button::new(if expanded { "Collapse" } else { "Expand" })
                                .small()
                                .tooltip("Toggle detailed EQ view"),
                        )
                        .clicked()
                {
                    if expanded {
                        self.device_chain.expanded_eq = None;
                        self.device_chain.collapsed_eq.insert(key);
                    } else {
                        self.device_chain.expanded_eq = Some(key);
                        self.device_chain.collapsed_eq.remove(&key);
                    }
                    self.device_chain.eq_drag = None;
                }
                if ui.add(Button::new("Params").small()).clicked() {
                    *request = Some(ChainRequest::OpenEditor(role_slot));
                }
                if let Some(instance_id) = instance_id
                    && let Some(loaded) = self.clap.instances.get_mut(&instance_id)
                    && loaded.has_editor()
                {
                    let open = loaded.editor_open();
                    if ui
                        .add(
                            Button::new(if open { "Close GUI" } else { "GUI" })
                                .small()
                                .toggled(open, role::ACCENT, OnStyle::Tint),
                        )
                        .clicked()
                    {
                        *request = Some(ChainRequest::ToggleWindow(
                            instance_id,
                            plugin_label(cfg).to_owned(),
                        ));
                    }
                }
            });

            // The engine reports a mounted plug-in that refused to start
            // processing: it passes audio through (and reports no latency).
            let role_bit = match role_slot {
                ClapPluginRole::Instrument => 0,
                ClapPluginRole::Effect(index) => {
                    u32::from(index) + u32::from(track_id != daw_core::MASTER_BUS_ID)
                }
            };
            if instance_id.is_some()
                && self
                    .audio
                    .engine
                    .as_ref()
                    .is_some_and(|ch| ch.telemetry.plugin_failed(track_id, role_bit))
            {
                ui.label(
                    egui::RichText::new(
                        "This plug-in failed to start processing and is bypassed. \
                         Remove and re-add it, or restart the audio device.",
                    )
                    .color(theme::role::DANGER),
                );
            }
            let Some(instance_id) = instance_id else {
                match self.clap.probe_held.get(&(track_id, role_slot)).cloned() {
                    Some((_, None)) => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.weak("Safety check…");
                        });
                    }
                    Some((probe_key, Some(message))) => {
                        ui.label(
                            egui::RichText::new(format!("This plug-in {message}."))
                                .color(theme::palette::TEXT_MUTED),
                        );
                        ui.horizontal(|ui| {
                            if ui
                                .add(Button::new("Mount anyway").small().tooltip(
                                    "Load it despite the failed check (it could crash OverDAW)",
                                ))
                                .clicked()
                            {
                                self.clap.probes.allow(&probe_key);
                                self.clap.sync_pending = true;
                            }
                            if ui.add(Button::new("Retry check").small()).clicked() {
                                self.clap.probes.forget(&probe_key);
                                self.clap.sync_pending = true;
                            }
                        });
                    }
                    None => {
                        let failed = self.clap.failed_mounts.contains_key(&(track_id, role_slot));
                        if self.audio.requested_output.safe_mode
                            && !daw_engine::clap_host::is_builtin_bundle(std::path::Path::new(
                                &cfg.bundle_path,
                            ))
                        {
                            ui.weak("Skipped in audio safe mode");
                            if ui.button("Audio settings").clicked() {
                                self.layout.show_audio_settings = true;
                            }
                        } else if self.clap.mount_backlog && !failed {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.weak("Loading…");
                            });
                        } else if failed {
                            ui.weak("Couldn't load this plug-in (see the status bar)");
                        } else if self.audio.engine.is_none() {
                            // Plug-ins load into the audio engine; with no device
                            // there is nothing to load them into yet.
                            ui.weak("Loads when audio is on");
                            if ui.button("Audio settings").clicked() {
                                self.layout.show_audio_settings = true;
                            }
                        } else if self.project.track(track_id).is_some_and(|t| t.is_frozen()) {
                            ui.weak("Frozen: unfreeze the track to load it");
                        } else {
                            ui.weak("Not loaded yet");
                        }
                    }
                }
                return;
            };
            let params = self.chain_params(instance_id, ui_time);
            // Curated built-in preset pills (one undo step each).
            let presets = daw_plugins::host_api::builtin_presets_for(&cfg.plugin_id);
            if !presets.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    for preset in &presets {
                        if ui.add(Button::new(preset.name).small()).clicked() {
                            *request = Some(ChainRequest::BuiltinPreset {
                                role: role_slot,
                                params: preset.params,
                            });
                        }
                    }
                });
            }
            let by_id = |id: u32, fallback: f64| {
                params
                    .iter()
                    .find(|p| p.id == id)
                    .map_or(fallback, |p| p.value)
            };
            match crate::clap_ui::builtin_kind(&cfg.plugin_id) {
                crate::clap_ui::BuiltinKind::Delay => {
                    self.delay_face(
                        ui,
                        track_id,
                        instance_id,
                        &params,
                        edited,
                        param_held,
                        role_slot,
                    );
                }
                crate::clap_ui::BuiltinKind::Eq => {
                    self.eq_face(ui, track_id, &params, edited, param_held, role_slot);
                }
                crate::clap_ui::BuiltinKind::Compressor => {
                    self.dynamics_face(ui, &params, instance_id, false);
                }
                crate::clap_ui::BuiltinKind::Limiter => {
                    self.dynamics_face(ui, &params, instance_id, true);
                }
                crate::clap_ui::BuiltinKind::Drums => {
                    let meter = self.chain_meter(instance_id);
                    self.drums_face(ui, meter, request);
                    self.compact_sliders(ui, track_id, &params, edited, param_held, role_slot);
                }
                crate::clap_ui::BuiltinKind::DrumRack => {
                    let meter = self.chain_meter(instance_id);
                    self.drum_rack_face(
                        ui,
                        track_id,
                        instance_id,
                        cfg,
                        &params,
                        meter,
                        request,
                        edited,
                        param_held,
                        role_slot,
                    );
                }
                crate::clap_ui::BuiltinKind::Sampler => {
                    self.sampler_face(ui, instance_id, cfg, &params);
                    self.paint_telemetry_scope(ui);
                    self.compact_sliders(ui, track_id, &params, edited, param_held, role_slot);
                }
                crate::clap_ui::BuiltinKind::Other => {
                    let _ = by_id;
                    self.compact_sliders(ui, track_id, &params, edited, param_held, role_slot);
                }
            }
        });
        if self.device_chain.reveal == Some(key) {
            ui.scroll_to_rect(card.response.rect, Some(egui::Align::Center));
            self.device_chain.reveal = None;
        }
        if self
            .device_chain
            .insert_notice
            .is_some_and(|(id, uid, until)| (id, uid) == key && ui_time < until - 3.)
        {
            ui.painter().rect_stroke(
                card.response.rect,
                4.,
                egui::Stroke::new(2., role::ACCENT),
                egui::StrokeKind::Inside,
            );
        }
        if is_eq && !expanded && self.device_chain.expanded_eq == Some(key) {
            let mut target = card.response.rect;
            target.set_width(width + 24.);
            ui.scroll_to_rect(target, None);
        }
    }

    fn compact_sliders(
        &mut self,
        ui: &mut egui::Ui,
        track_id: u64,
        params: &[ClapParamInfo],
        edited: &mut Vec<(ClapPluginRole, u32, f64)>,
        param_held: &mut bool,
        role_slot: ClapPluginRole,
    ) {
        for param in params.iter().take(6) {
            let slot = match role_slot {
                ClapPluginRole::Instrument => 0,
                ClapPluginRole::Effect(i) => i + 1,
            };
            let live = crate::midi_learn::param_live_value(
                &self.project,
                track_id,
                slot,
                param.id,
                self.transport.playhead_tick,
            );
            let mut value = param.value as f32;
            let mut slider =
                theme::Slider::new(&mut value, param.min_value as f32..=param.max_value as f32)
                    .label(param.name.clone());
            if let Some(live) = live {
                slider = slider
                    .automation(Some(theme::role::AUTO_PARAM))
                    .live_value(Some(live));
            }
            let resp = ui.add(slider);
            self.finish_chain_slider(
                ui, track_id, role_slot, param, resp, value, edited, param_held,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_chain_slider(
        &mut self,
        ui: &mut egui::Ui,
        track_id: u64,
        role_slot: ClapPluginRole,
        param: &ClapParamInfo,
        resp: egui::Response,
        value: f32,
        edited: &mut Vec<(ClapPluginRole, u32, f64)>,
        param_held: &mut bool,
    ) {
        let slot = match role_slot {
            ClapPluginRole::Instrument => 0,
            ClapPluginRole::Effect(i) => i + 1,
        };
        if self.midi_learn.mode {
            let target = daw_core::MidiLearnTarget::ClapParam {
                track_id,
                slot,
                param_id: param.id,
                plugin_uid: 0,
            };
            crate::midi_learn::paint_learn_overlay(
                ui,
                resp.rect,
                self.midi_learn.target.as_ref() == Some(&target),
                crate::midi_learn::mapping_badge_for(&self.project, &target).as_deref(),
            );
            if resp.clicked() {
                let now = ui.input(|i| i.time);
                self.arm_midi_learn(target, now);
            }
        }
        let primary_held =
            resp.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_down());
        *param_held |= resp.dragged() || primary_held;
        if resp.dragged() || primary_held {
            self.auto_write
                .queue_param(track_id, role_slot, param, f64::from(value));
        }
        if resp.changed() {
            edited.push((role_slot, param.id, f64::from(value)));
        }
    }

    fn eq_face(
        &mut self,
        ui: &mut egui::Ui,
        track_id: u64,
        params: &[ClapParamInfo],
        edited: &mut Vec<(ClapPluginRole, u32, f64)>,
        held: &mut bool,
        role_slot: ClapPluginRole,
    ) {
        let by_id = |id: u32, fallback: f64| {
            params
                .iter()
                .find(|p| p.id == id)
                .map_or(fallback, |p| p.value)
        };
        let sr = self
            .audio
            .host
            .as_ref()
            .map_or(48_000., |host| host.sample_rate as f32);
        let expanded = ui.available_width() >= 350.;
        let size = if expanded {
            egui::vec2(
                ui.available_width(),
                (ui.clip_rect().bottom() - ui.cursor().top() - 54.).clamp(105., 520.),
            )
        } else {
            egui::vec2(210., 92.)
        };
        let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click_and_drag());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 3.0, theme::palette::WELL);
        // Live spectrum of this track (the engine analyzes the selected
        // track; the inspector shows the selected track's chain).
        if let Some(channels) = &self.audio.engine {
            let sample_rate = self
                .audio
                .host
                .as_ref()
                .map_or(48_000, |host| host.sample_rate);
            let now = ui.input(|i| i.time);
            self.device_chain
                .spectrum
                .update(&channels.telemetry, sample_rate, now);
        }
        let spectrum = &self.device_chain.spectrum;
        if let Some(levels) = spectrum.levels_for(track_id) {
            crate::spectrum::paint(&painter, rect, levels);
        }
        if let Some(peaks) = spectrum.peak_hold_for(track_id) {
            crate::spectrum::paint_peak_hold(&painter, rect, peaks);
        }
        // Keep animating until the peak-hold line has fallen too, or it freezes
        // mid-air once the live curve reaches the floor.
        if spectrum.levels_for(track_id).is_some() || spectrum.peak_hold_for(track_id).is_some() {
            ui.ctx().request_repaint();
        }
        if expanded {
            let guide = egui::Stroke::new(1., theme::alpha(theme::palette::HIGHLIGHT, 22));
            let font = egui::FontId::monospace(10.);
            for (hz, label) in [
                (50., "50 Hz"),
                (100., "100"),
                (250., "250"),
                (500., "500"),
                (1000., "1k"),
                (2500., "2.5k"),
                (5000., "5k"),
                (10000., "10k"),
            ] {
                let x = eq_position(rect, hz, 0.).x;
                painter.vline(x, rect.y_range(), guide);
                painter.text(
                    egui::pos2(x, rect.bottom() - 3.),
                    egui::Align2::CENTER_BOTTOM,
                    label,
                    font.clone(),
                    theme::palette::TEXT_MUTED,
                );
            }
            for db in [-12.0_f32, -6., 6., 12.] {
                if size.y < 170. && db.abs() == 6. {
                    continue;
                }
                let y = eq_position(rect, 20., db).y;
                painter.hline(rect.x_range(), y, guide);
                painter.text(
                    egui::pos2(rect.left() + 4., y),
                    egui::Align2::LEFT_CENTER,
                    format!("{db:+}"),
                    font.clone(),
                    theme::palette::TEXT_MUTED,
                );
            }
        }
        const POINTS: usize = crate::spectrum::POINTS;
        let mut points: Vec<egui::Pos2> = Vec::with_capacity(POINTS + 1);
        for i in 0..=POINTS {
            let frac = i as f32 / POINTS as f32;
            let freq = 20.0 * (1000.0_f32).powf(frac);
            let db = eq_response_db(params, freq, sr) as f32;
            let x = rect.left() + frac * rect.width();
            let y = rect.center().y - (db / 18.0).clamp(-1.0, 1.0) * rect.height() * 0.45;
            points.push(egui::pos2(x, y));
        }
        painter.add(egui::Shape::line(
            points,
            egui::Stroke::new(1.5, role::ACCENT),
        ));
        painter.hline(
            rect.x_range(),
            rect.center().y,
            egui::Stroke::new(0.75, theme::palette::LINE_SOFT),
        );
        // Draggable peaking handles (low-mid ids 4/5/6, high-mid ids 7/8/9);
        // mouse wheel over a handle adjusts its Q.
        let handles: [(u32, u32, u32, f64, f64); 2] =
            [(4, 5, 6, 400.0, 1.0), (7, 8, 9, 2500.0, 1.0)];
        let handle_pos = |freq, gain| eq_position(rect, freq, gain);
        for (freq_id, gain_id, q_id, freq_fb, q_fb) in handles {
            let center = handle_pos(by_id(freq_id, freq_fb) as f32, by_id(gain_id, 0.0) as f32);
            painter.circle_filled(center, 4.5, role::ACCENT);
            if resp.hovered()
                && let Some(pos) = resp.hover_pos()
                && pos.distance(center) < 9.0
            {
                let scroll = ui.input(|i| i.smooth_scroll_delta.y);
                if scroll != 0.0 {
                    let q = by_id(q_id, q_fb).clamp(0.3, 8.0);
                    let new_q = (q * (1.0 + f64::from(scroll) * 0.02)).clamp(0.3, 8.0);
                    edited.push((role_slot, q_id, new_q));
                    if let Some(info) = params.iter().find(|p| p.id == q_id) {
                        self.auto_write
                            .queue_param(track_id, role_slot, info, new_q);
                    }
                    *held = true;
                }
            }
        }
        // Lock onto the grabbed handle for the whole drag: re-picking the
        // nearest handle per frame lets the band switch (and edits stop)
        // when the pointer outruns the handle's current position.
        if resp.drag_started()
            && let Some(pos) = ui
                .input(|i| i.pointer.press_origin())
                .or_else(|| resp.interact_pointer_pos())
        {
            let mut best: Option<(usize, f32)> = None;
            for (index, (freq_id, gain_id, _, freq_fb, _)) in handles.iter().enumerate() {
                let center = handle_pos(
                    by_id(*freq_id, *freq_fb) as f32,
                    by_id(*gain_id, 0.0) as f32,
                );
                let dist = pos.distance(center);
                if best.is_none_or(|(_, d)| dist < d) {
                    best = Some((index, dist));
                }
            }
            self.device_chain.eq_drag = match best {
                Some((index, dist)) if dist < 26.0 => Some((track_id, role_slot, index)),
                _ => None,
            };
        }
        if !ui.input(|i| i.pointer.primary_down())
            || self
                .device_chain
                .eq_drag
                .is_some_and(|(drag_track, _, _)| drag_track != track_id)
        {
            self.device_chain.eq_drag = None;
        }
        if resp.dragged()
            && let Some(pos) = resp.interact_pointer_pos()
        {
            *held = true;
            let active = eq_drag_active_handle(self.device_chain.eq_drag, track_id, role_slot);
            if let Some(index) = active {
                let (freq_id, gain_id, _, _, _) = handles[index];
                let (freq, gain) = eq_values(rect, pos);
                edited.push((role_slot, freq_id, f64::from(freq)));
                edited.push((role_slot, gain_id, f64::from(gain)));
                // One live-write session at a time: the drag writes the gain
                // lane; the freq edit still lands via SetParam and its lane
                // switch-off is handled with the other edited params.
                if let Some(info) = params.iter().find(|p| p.id == gain_id) {
                    self.auto_write
                        .queue_param(track_id, role_slot, info, f64::from(gain));
                }
            }
        }
        if resp.drag_stopped() {
            self.device_chain.eq_drag = None;
        }
        // Musical-note hover crosshair (Feature 3).
        if let Some(pos) = resp.hover_pos()
            && rect.contains(pos)
        {
            let frac = ((pos.x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0);
            let freq_hz = 20.0 * 1000.0_f32.powf(frac);
            let gain_db = eq_response_db(params, freq_hz, sr) as f32;
            crate::spectrum::paint_eq_crosshair(&painter, rect, pos, freq_hz, gain_db);
        }
        ui.weak("Drag a band handle: freq/gain · wheel on a handle: Q");
    }

    /// Rolling gain-reduction ribbon: filled area + line over the last
    /// [`Self::GR_HISTORY_LEN`] samples (Feature 3).
    const GR_HISTORY_LEN: usize = 96;

    fn paint_gr_ribbon(
        painter: &egui::Painter,
        rect: egui::Rect,
        history: &std::collections::VecDeque<f32>,
        max_db: f32,
    ) {
        painter.rect_filled(rect, 4.0, theme::palette::BG0);
        painter.rect_stroke(
            rect,
            4.0,
            egui::Stroke::new(1.0, theme::palette::BORDER),
            egui::StrokeKind::Inside,
        );
        if history.len() < 2 {
            return;
        }
        let fill = theme::alpha(theme::meter::REDUCTION, 55);
        let line = theme::meter::REDUCTION;
        let n = (Self::GR_HISTORY_LEN - 1).max(1) as f32;
        let offset = Self::GR_HISTORY_LEN.saturating_sub(history.len());
        let mut outline = Vec::with_capacity(history.len());
        for (i, &gr) in history.iter().enumerate() {
            let x = rect.left() + rect.width() * ((offset + i) as f32 / n);
            let frac = (gr / max_db.max(1.0)).clamp(0.0, 1.0);
            let y = rect.top() + rect.height() * frac;
            let pt = egui::pos2(x, y);
            outline.push(pt);
            if i > 0 {
                let prev = outline[i - 1];
                painter.add(egui::Shape::convex_polygon(
                    vec![
                        egui::pos2(prev.x, rect.top()),
                        egui::pos2(pt.x, rect.top()),
                        pt,
                        prev,
                    ],
                    fill,
                    egui::Stroke::NONE,
                ));
            }
        }
        painter.add(egui::Shape::line(outline, egui::Stroke::new(1.5, line)));
    }

    fn dynamics_face(
        &mut self,
        ui: &mut egui::Ui,
        params: &[ClapParamInfo],
        instance_id: u64,
        limiter: bool,
    ) {
        let by_id = |id: u32, fallback: f64| {
            params
                .iter()
                .find(|p| p.id == id)
                .map_or(fallback, |p| p.value)
        };
        let (rect, _) = ui.allocate_exact_size(egui::vec2(210.0, 80.0), egui::Sense::hover());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 3.0, theme::palette::WELL);
        let mut line_points: Vec<egui::Pos2> = Vec::with_capacity(33);
        for i in 0..=32 {
            let in_db = -60.0 + (i as f32) * (60.0 / 32.0);
            let out_db = if limiter {
                let drive = by_id(daw_plugins::host_api::dynamics::LIMITER_DRIVE, 0.0) as f32;
                let ceiling = by_id(daw_plugins::host_api::dynamics::LIMITER_CEILING, -0.3) as f32;
                (in_db + drive).min(ceiling) - drive
            } else {
                let threshold =
                    by_id(daw_plugins::host_api::dynamics::COMPRESSOR_THRESHOLD, -18.0) as f32;
                let ratio = by_id(daw_plugins::host_api::dynamics::COMPRESSOR_RATIO, 4.0) as f32;
                let knee = by_id(daw_plugins::host_api::dynamics::COMPRESSOR_KNEE, 6.0) as f32;
                let makeup = by_id(daw_plugins::host_api::dynamics::COMPRESSOR_MAKEUP, 0.0) as f32;
                in_db - daw_plugins::gain_reduction(in_db, threshold, ratio, knee) + makeup
            };
            let x = rect.left() + ((in_db + 60.0) / 60.0) * rect.width();
            let y = rect.bottom() - ((out_db + 60.0) / 60.0).clamp(0.0, 1.0) * rect.height();
            line_points.push(egui::pos2(x, y));
        }
        painter.add(egui::Shape::line(
            line_points,
            egui::Stroke::new(1.5, role::ACCENT),
        ));
        // Live gain-reduction bar from the meter parameter.
        let gr = self.chain_meter(instance_id);
        let frac = (gr / 24.0).clamp(0.0, 1.0);
        let bar = egui::Rect::from_min_size(
            egui::pos2(rect.left() + 4.0, rect.bottom() - 10.0),
            egui::vec2(rect.width() - 8.0, 5.0),
        );
        painter.rect_filled(bar, 2.0, theme::palette::LINE);
        if frac > 0.0 {
            painter.rect_filled(
                egui::Rect::from_min_size(bar.min, egui::vec2(bar.width() * frac, bar.height())),
                2.0,
                role::RECORD,
            );
        }
        // Rolling GR ribbon, sampled at ~30 Hz (Feature 3).
        let now = ui.input(|i| i.time);
        let sampled = {
            let last = self
                .device_chain
                .gr_last_sample
                .entry(instance_id)
                .or_insert(0.0);
            if now - *last >= 1.0 / 30.0 {
                *last = now;
                true
            } else {
                false
            }
        };
        if sampled {
            let history = self.device_chain.gr_history.entry(instance_id).or_default();
            history.push_back(gr.max(0.0));
            while history.len() > Self::GR_HISTORY_LEN {
                history.pop_front();
            }
        }
        let (ribbon_rect, _) =
            ui.allocate_exact_size(egui::vec2(rect.width(), 26.0), egui::Sense::hover());
        let ribbon_painter = ui.painter_at(ribbon_rect);
        if let Some(history) = self.device_chain.gr_history.get(&instance_id) {
            Self::paint_gr_ribbon(&ribbon_painter, ribbon_rect, history, 24.0);
            let still_active = gr > 0.05 || history.back().is_some_and(|&last| last > 0.05);
            if still_active {
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(33));
            }
        }
        ui.label(format!("GR {gr:.1} dB"));
    }

    fn drums_face(&mut self, ui: &mut egui::Ui, meter: f32, request: &mut Option<ChainRequest>) {
        const PADS: [(u8, &str); 12] = [
            (36, "Kick"),
            (38, "Snare"),
            (39, "Clap"),
            (37, "Rim"),
            (42, "Closed"),
            (46, "Open"),
            (41, "Tom Lo"),
            (45, "Tom Mid"),
            (48, "Tom Hi"),
            (49, "Crash"),
            (51, "Ride"),
            (56, "Cowbell"),
        ];
        let mask = meter as u32;
        for row in PADS.chunks(4) {
            ui.horizontal(|ui| {
                for &(key, name) in row {
                    let piece_idx = drum_piece_index(key);
                    let flashing = mask & (1 << piece_idx) != 0;
                    if ui
                        .add(Button::new(name).small().toggled(
                            flashing,
                            role::RECORD,
                            OnStyle::Solid,
                        ))
                        .clicked()
                    {
                        *request = Some(ChainRequest::DrumTap(key));
                    }
                }
            });
        }
    }

    fn sampler_face(
        &mut self,
        ui: &mut egui::Ui,
        instance_id: u64,
        cfg: &ClapPluginConfig,
        params: &[ClapParamInfo],
    ) {
        let peaks = self.sampler_peaks_for(instance_id, cfg);
        let (rect, _) = ui.allocate_exact_size(egui::vec2(210.0, 64.0), egui::Sense::hover());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 3.0, theme::palette::WELL);
        if peaks.is_empty() {
            ui.weak("No sample loaded");
            return;
        }
        let start = params.iter().find(|p| p.id == 2).map_or(0.0, |p| p.value) as f32;
        let end = params.iter().find(|p| p.id == 3).map_or(1.0, |p| p.value) as f32;
        let mid = rect.center().y;
        for (i, (lo, hi)) in peaks.iter().enumerate() {
            let x = rect.left() + (i as f32 / peaks.len().max(1) as f32) * rect.width();
            painter.vline(
                x,
                (mid - hi * rect.height() * 0.45)..=(mid - lo * rect.height() * 0.45),
                egui::Stroke::new(1.0, role::ACCENT),
            );
        }
        for frac in [start, end] {
            let x = rect.left() + frac.clamp(0.0, 1.0) * rect.width();
            painter.vline(x, rect.y_range(), egui::Stroke::new(1.5, role::RECORD));
        }
    }

    fn sampler_peaks_for(&mut self, instance_id: u64, cfg: &ClapPluginConfig) -> Vec<(f32, f32)> {
        let blob = &cfg.state_blob;
        if let Some((weak, len, peaks)) = self.device_chain.sampler_peaks.get(&instance_id)
            && *len == blob.len()
            && weak.strong_count() > 0
            && std::sync::Weak::ptr_eq(weak, &std::sync::Arc::downgrade(blob))
        {
            return peaks.clone();
        }
        let peaks = match daw_engine::sample_refs::sampler_sample_ref(blob) {
            // Reference form: draw from the decoded file (cached at load).
            Some(sample) => {
                // Not decoded yet (e.g. a bypassed mount): do not cache an
                // empty waveform under this blob, or unbypassing would show
                // a blank peak display forever.
                let Some(audio) = self
                    .audio_cache
                    .get_cached(std::path::Path::new(&sample.path))
                else {
                    return Vec::new();
                };
                let peaks = daw_engine::sample_refs::window_peaks(audio, &sample, 128);
                if peaks.is_empty() {
                    return peaks;
                }
                peaks
            }
            None => decode_sampler_peaks(blob, 128),
        };
        self.device_chain.sampler_peaks.insert(
            instance_id,
            (std::sync::Arc::downgrade(blob), blob.len(), peaks.clone()),
        );
        peaks
    }

    fn drum_rack_metas_for(
        &mut self,
        instance_id: u64,
        cfg: &ClapPluginConfig,
    ) -> [DrumPadMeta; daw_plugins::PAD_COUNT] {
        let blob = &cfg.state_blob;
        if let Some((weak, len, metas)) = self.device_chain.drum_rack_metas.get(&instance_id)
            && *len == blob.len()
            && weak.strong_count() > 0
            && std::sync::Weak::ptr_eq(weak, &std::sync::Arc::downgrade(blob))
        {
            return (**metas).clone();
        }
        let metas = daw_engine::sample_refs::pad_metas(blob);
        self.device_chain.drum_rack_metas.insert(
            instance_id,
            (
                std::sync::Arc::downgrade(blob),
                blob.len(),
                Box::new(metas.clone()),
            ),
        );
        metas
    }

    fn drum_pad_peaks_for(
        &mut self,
        instance_id: u64,
        cfg: &ClapPluginConfig,
        pad: usize,
    ) -> Vec<(f32, f32)> {
        let blob = &cfg.state_blob;
        if let Some((weak, len, cached_pad, peaks)) =
            self.device_chain.drum_pad_peaks.get(&instance_id)
            && *len == blob.len()
            && *cached_pad == pad
            && weak.strong_count() > 0
            && std::sync::Weak::ptr_eq(weak, &std::sync::Arc::downgrade(blob))
        {
            return peaks.clone();
        }
        let peaks = match daw_engine::sample_refs::pad_sample_ref(blob, pad) {
            Some(sample) => {
                let Some(audio) = self
                    .audio_cache
                    .get_cached(std::path::Path::new(&sample.path))
                else {
                    return Vec::new();
                };
                let peaks = daw_engine::sample_refs::window_peaks(audio, &sample, 96);
                if peaks.is_empty() {
                    return peaks;
                }
                peaks
            }
            None => daw_engine::clap_host::decode_pad_peaks(blob.as_ref(), pad, 96),
        };
        self.device_chain.drum_pad_peaks.insert(
            instance_id,
            (
                std::sync::Arc::downgrade(blob),
                blob.len(),
                pad,
                peaks.clone(),
            ),
        );
        peaks
    }

    #[allow(clippy::too_many_arguments)]
    fn drum_rack_face(
        &mut self,
        ui: &mut egui::Ui,
        track_id: u64,
        instance_id: u64,
        cfg: &ClapPluginConfig,
        params: &[ClapParamInfo],
        meter: f32,
        request: &mut Option<ChainRequest>,
        edited: &mut Vec<(ClapPluginRole, u32, f64)>,
        param_held: &mut bool,
        role_slot: ClapPluginRole,
    ) {
        let metas = self.drum_rack_metas_for(instance_id, cfg);
        if self.samples.dragging {
            self.device_chain.drum_rack_pad_drop = None;
        }
        let mask = meter as u32;
        let selected = self
            .device_chain
            .selected_drum_pad
            .min(daw_plugins::PAD_COUNT - 1);
        let mut selected_now = selected;
        let mut commit: Option<(usize, DrumPadMeta)> = None;
        let mut discrete = false;
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                for row in [
                    [12_usize, 13, 14, 15],
                    [8, 9, 10, 11],
                    [4, 5, 6, 7],
                    [0, 1, 2, 3],
                ] {
                    ui.horizontal(|ui| {
                        for pad in row {
                            let meta = &metas[pad];
                            let (rect, resp) = ui
                                .allocate_exact_size(egui::vec2(58.0, 44.0), egui::Sense::click());
                            let active = mask & (1 << pad) != 0;
                            let pad_flash = self
                                .meters
                                .pitch_flash
                                .get(usize::from(daw_plugins::RACK_BASE_KEY) + pad)
                                .copied()
                                .unwrap_or(0.0)
                                .clamp(0.0, 1.0);
                            let painter = ui.painter_at(rect);
                            painter.rect_filled(
                                rect,
                                3.0,
                                if active {
                                    theme::role::RECORD.gamma_multiply(0.55)
                                } else if pad_flash > 0.0 {
                                    theme::mix(
                                        theme::palette::HEADER,
                                        theme::role::ACCENT,
                                        pad_flash * 0.8,
                                    )
                                } else if pad == selected {
                                    theme::role::ACCENT.gamma_multiply(0.28)
                                } else {
                                    theme::palette::HEADER
                                },
                            );
                            let hovering_drop = self.samples.dragging
                                && ui
                                    .ctx()
                                    .pointer_latest_pos()
                                    .is_some_and(|pos| rect.contains(pos));
                            if hovering_drop {
                                self.device_chain.drum_rack_pad_drop = Some((track_id, pad));
                                painter.rect_stroke(
                                    rect,
                                    3.0,
                                    egui::Stroke::new(2.0, theme::role::DROP_TARGET),
                                    egui::StrokeKind::Inside,
                                );
                            }
                            let name = if meta.name.is_empty() {
                                format!("Pad {}", pad + 1)
                            } else {
                                meta.name.clone()
                            };
                            let name: String = name.chars().take(8).collect();
                            painter.text(
                                rect.left_top() + egui::vec2(4.0, 3.0),
                                egui::Align2::LEFT_TOP,
                                name,
                                egui::FontId::proportional(10.0),
                                theme::palette::TEXT,
                            );
                            painter.text(
                                rect.left_bottom() + egui::vec2(4.0, -3.0),
                                egui::Align2::LEFT_BOTTOM,
                                drum_pad_key_label(pad),
                                egui::FontId::monospace(10.0),
                                theme::palette::TEXT_FAINT,
                            );
                            if meta.muted || meta.solo {
                                painter.text(
                                    rect.right_top() + egui::vec2(-4.0, 3.0),
                                    egui::Align2::RIGHT_TOP,
                                    if meta.muted { "M" } else { "S" },
                                    egui::FontId::proportional(10.0),
                                    if meta.muted {
                                        theme::role::MUTE
                                    } else {
                                        theme::role::SOLO
                                    },
                                );
                            }
                            if resp.clicked() {
                                selected_now = pad;
                                *request = Some(ChainRequest::DrumTap(
                                    daw_plugins::RACK_BASE_KEY + pad as u8,
                                ));
                            }
                            resp.context_menu(|ui| {
                                if ui.button("Load Sample…").clicked() {
                                    *request = Some(ChainRequest::DrumPadLoad(pad));
                                    ui.close();
                                }
                                if ui.button("Clear Pad").clicked() {
                                    *request = Some(ChainRequest::DrumPadClear(pad));
                                    ui.close();
                                }
                                let mut changed_meta = meta.clone();
                                if ui.checkbox(&mut changed_meta.muted, "Mute").changed() {
                                    *request = Some(ChainRequest::DrumPadCommit {
                                        pad,
                                        meta: changed_meta.clone(),
                                    });
                                    ui.close();
                                }
                                if ui.checkbox(&mut changed_meta.solo, "Solo").changed() {
                                    *request = Some(ChainRequest::DrumPadCommit {
                                        pad,
                                        meta: changed_meta,
                                    });
                                    ui.close();
                                }
                            });
                        }
                    });
                }
            });
            ui.separator();
            ui.vertical(|ui| {
                ui.set_width(230.0);
                // Flush an uncommitted draft when switching pads or when
                // the pointer is released with no text field focused, so
                // edits are never stranded or silently orphaned.
                if let Some((draft_instance, draft_pad, draft_meta)) =
                    self.device_chain.drum_pad_draft.clone()
                    && draft_instance == instance_id
                    && (selected_now != draft_pad
                        || (!ui.input(|i| i.pointer.primary_down())
                            && !ui.ctx().text_edit_focused()))
                {
                    commit = Some((draft_pad, draft_meta));
                    self.device_chain.drum_pad_draft = None;
                }
                let mut meta = match &self.device_chain.drum_pad_draft {
                    Some((draft_instance, draft_pad, meta))
                        if *draft_instance == instance_id && *draft_pad == selected =>
                    {
                        meta.clone()
                    }
                    _ => metas[selected].clone(),
                };
                ui.strong(format!(
                    "Pad {} · {}",
                    selected + 1,
                    drum_pad_key_label(selected)
                ));
                let peaks = self.drum_pad_peaks_for(instance_id, cfg, selected);
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(220.0, 48.0), egui::Sense::hover());
                let painter = ui.painter_at(rect);
                painter.rect_filled(rect, 3.0, theme::palette::WELL);
                if peaks.is_empty() {
                    ui.weak("Drop a sample on a pad, or Load Sample…");
                } else {
                    let mid = rect.center().y;
                    for (index, (lo, hi)) in peaks.iter().enumerate() {
                        let x =
                            rect.left() + (index as f32 / peaks.len().max(1) as f32) * rect.width();
                        painter.vline(
                            x,
                            (mid - hi * rect.height() * 0.45)..=(mid - lo * rect.height() * 0.45),
                            egui::Stroke::new(1.0, theme::role::ACCENT),
                        );
                    }
                    for frac in [meta.start_frac, meta.end_frac] {
                        let x = rect.left() + frac.clamp(0.0, 1.0) * rect.width();
                        painter.vline(
                            x,
                            rect.y_range(),
                            egui::Stroke::new(1.5, theme::role::RECORD),
                        );
                    }
                }
                let mut changed = false;
                let mut row = |ui: &mut egui::Ui,
                               label: &str,
                               value: &mut f32,
                               range: std::ops::RangeInclusive<f32>,
                               suffix: &'static str| {
                    ui.horizontal(|ui| {
                        theme::caption_fixed(ui, label);
                        let resp = ui.add(
                            egui::DragValue::new(value)
                                .range(range)
                                .speed(0.05)
                                .custom_formatter(move |v, _| format!("{v:.2}{suffix}")),
                        );
                        changed |= resp.changed();
                        discrete |= resp.drag_stopped();
                    });
                };
                row(ui, "Gain", &mut meta.gain_db, -24.0..=6.0, " dB");
                row(ui, "Pan", &mut meta.pan, -1.0..=1.0, "");
                row(ui, "Pitch", &mut meta.pitch_semitones, -24.0..=24.0, " st");
                row(ui, "Start", &mut meta.start_frac, 0.0..=1.0, "");
                row(ui, "End", &mut meta.end_frac, 0.0..=1.0, "");
                row(ui, "Decay", &mut meta.decay_secs, 0.0..=10.0, " s");
                discrete |= ui.checkbox(&mut meta.one_shot, "One-Shot").changed();
                discrete |= ui.checkbox(&mut meta.reverse, "Reverse").changed();
                let mut choke = i32::from(meta.choke_group);
                let choke_resp = ui.add(
                    egui::DragValue::new(&mut choke)
                        .range(0..=4)
                        .prefix("Choke "),
                );
                discrete |= choke_resp.drag_stopped();
                if choke_resp.changed() {
                    meta.choke_group = u8::try_from(choke).unwrap_or(0);
                    changed = true;
                }
                if meta.end_frac <= meta.start_frac {
                    meta.end_frac = (meta.start_frac + 0.01).min(1.0);
                }
                if changed {
                    self.device_chain.drum_pad_draft = Some((instance_id, selected, meta.clone()));
                }
                if discrete || (changed && !ui.input(|i| i.pointer.primary_down())) {
                    commit = Some((selected, meta.clone()));
                    self.device_chain.drum_pad_draft = None;
                }
                ui.horizontal(|ui| {
                    if ui.add(Button::new("Load Sample…").small()).clicked() {
                        *request = Some(ChainRequest::DrumPadLoad(selected));
                    }
                    if ui.add(Button::danger("Clear Pad").small()).clicked() {
                        *request = Some(ChainRequest::DrumPadClear(selected));
                    }
                });
            });
        });
        ui.horizontal_wrapped(|ui| {
            for id in [16_u32, 17, 18, 19] {
                let Some(param) = params.iter().find(|p| p.id == id) else {
                    continue;
                };
                let mut value = param.value;
                let resp = crate::theme::native_slider(
                    ui,
                    egui::Slider::new(&mut value, param.min_value..=param.max_value)
                        .text(&param.name),
                );
                let primary_held =
                    resp.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_down());
                *param_held |= resp.dragged() || primary_held;
                if resp.dragged() || primary_held {
                    self.auto_write
                        .queue_param(track_id, role_slot, param, value);
                }
                if resp.changed() {
                    edited.push((role_slot, id, value));
                }
            }
        });
        if let Some((pad, meta)) = commit {
            *request = Some(ChainRequest::DrumPadCommit { pad, meta });
        }
        self.device_chain.selected_drum_pad = selected_now;
    }

    fn commit_drum_pad_meta(&mut self, track_id: u64, pad: usize, meta: DrumPadMeta) {
        self.snapshot_clap_states_into_project();
        let before = self.project.clone();
        let Some(cfg) = self
            .project
            .track_mut(track_id)
            .and_then(|track| track.clap_instrument.as_mut())
        else {
            return;
        };
        cfg.state_blob =
            daw_engine::sample_refs::update_pad_meta(&cfg.state_blob, pad, &meta).into();
        self.commit_edit(
            &before,
            crate::edit::Sync::CLAP | crate::edit::Sync::SEQUENCE,
        );
    }

    fn commit_drum_pad_clear(&mut self, track_id: u64, pad: usize) {
        self.media_loader
            .cancel_sample_load(crate::media::SampleTarget::DrumPad(track_id, pad));
        self.snapshot_clap_states_into_project();
        let before = self.project.clone();
        let Some(cfg) = self
            .project
            .track_mut(track_id)
            .and_then(|track| track.clap_instrument.as_mut())
        else {
            return;
        };
        cfg.state_blob = daw_engine::sample_refs::clear_pad(&cfg.state_blob, pad).into();
        self.commit_edit(
            &before,
            crate::edit::Sync::CLAP | crate::edit::Sync::SEQUENCE,
        );
    }

    /// Decodes `path` and loads it onto one drum-rack pad as one undo step.
    /// Loads `path` onto drum rack `pad`: applied at once when the file is
    /// already decoded, otherwise decoded on the media thread and applied by
    /// `poll_media` when it lands (no UI freeze on long files).
    pub(crate) fn load_drum_pad_sample(
        &mut self,
        track_id: u64,
        pad: usize,
        path: std::path::PathBuf,
        ui_time: f64,
    ) {
        let target = crate::media::SampleTarget::DrumPad(track_id, pad);
        self.media_loader.cancel_sample_load(target);
        if let Some(decoded) = self.audio_cache.get_cached(&path).cloned() {
            self.apply_drum_pad_sample(track_id, pad, &path, &decoded, ui_time);
        } else if self
            .media_loader
            .request_sample(&self.project, target, path.clone())
        {
            self.set_status(
                format!("Loading {}…", crate::project_files::media_name(&path)),
                false,
                ui_time,
            );
        }
    }

    /// Points drum rack `pad` at a decoded sample file (one undo step).
    pub(crate) fn apply_drum_pad_sample(
        &mut self,
        track_id: u64,
        pad: usize,
        path: &std::path::Path,
        decoded: &daw_core::DecodedAudio,
        ui_time: f64,
    ) {
        let is_drum_rack = self
            .project
            .track(track_id)
            .and_then(|track| track.clap_instrument.as_ref())
            .is_some_and(|cfg| cfg.plugin_id == daw_plugins::DRUM_RACK_ID);
        if !is_drum_rack {
            self.set_status("Drum Rack slot no longer exists", true, ui_time);
            return;
        }
        let frames = decoded.left_slice().len().min(decoded.right_slice().len());
        if frames > daw_plugins::MAX_PAD_FRAMES {
            self.set_status(
                format!(
                    "Sample is too long for a drum pad ({} frames, max {})",
                    frames,
                    daw_plugins::MAX_PAD_FRAMES
                ),
                true,
                ui_time,
            );
            return;
        }
        // Reject up front (instead of a silent no-op in replace_pad
        // plus a false "Loaded" status) when the rack would exceed
        // its total-frame memory cap.
        let other_frames = {
            let Some(cfg) = self
                .project
                .track_mut(track_id)
                .and_then(|track| track.clap_instrument.as_mut())
            else {
                return;
            };
            daw_engine::sample_refs::pad_sample_frames(&cfg.state_blob)
                .iter()
                .enumerate()
                .filter(|(index, _)| *index != pad)
                .map(|(_, frames)| *frames)
                .sum::<usize>()
        };
        if other_frames.saturating_add(frames) > daw_plugins::MAX_RACK_TOTAL_FRAMES {
            self.set_status(
                "Drum rack sample memory limit reached; clear another pad first",
                true,
                ui_time,
            );
            return;
        }
        let name = crate::project_files::media_name(path);
        self.snapshot_clap_states_into_project();
        let before = self.project.clone();
        let Some(cfg) = self
            .project
            .track_mut(track_id)
            .and_then(|track| track.clap_instrument.as_mut())
        else {
            return;
        };
        let metas = daw_engine::sample_refs::pad_metas(&cfg.state_blob);
        let mut meta = metas[pad].clone();
        meta.name = name;
        // The project references the file; the host expands it to
        // PCM when loading the rack.
        cfg.state_blob = daw_engine::sample_refs::set_pad_sample_ref(
            &cfg.state_blob,
            pad,
            &meta,
            daw_engine::sample_refs::SampleRef {
                path: path.to_string_lossy().into_owned(),
                start_frame: 0,
                frames: u32::try_from(frames).unwrap_or(u32::MAX),
            },
        )
        .into();
        self.commit_edit(
            &before,
            crate::edit::Sync::CLAP | crate::edit::Sync::SEQUENCE,
        );
        self.set_status(
            format!("Loaded sample onto drum pad {}", pad + 1),
            false,
            ui_time,
        );
    }

    fn apply_chain_request(&mut self, track_id: u64, request: ChainRequest, ui_time: f64) {
        match request {
            ChainRequest::Compare(role, action) => {
                self.compare_device(track_id, role, action, ui_time);
            }
            ChainRequest::BuiltinPreset { role, params } => {
                // Same semantics as the floating editor's preset bar:
                // blob = defaults + curated overrides, one undo step.
                self.snapshot_clap_states_into_project();
                let before = self.project.clone();
                let plugin_id =
                    crate::clap_ui::project_plugin_slot_mut(&mut self.project, track_id, role)
                        .map(|cfg| cfg.plugin_id.clone());
                let Some(blob) = plugin_id.as_deref().and_then(|id| {
                    if id == daw_plugins::DELAY_ID
                        && self.project.track(track_id).is_some_and(|t| t.is_return())
                    {
                        crate::clap_ui::delay_return_preset(params)
                    } else {
                        daw_plugins::preset_state(id, params)
                    }
                }) else {
                    return;
                };
                if let Some(cfg) =
                    crate::clap_ui::project_plugin_slot_mut(&mut self.project, track_id, role)
                {
                    // Same merge as the floating editor: a factory preset
                    // changes parameters, never the loaded sample.
                    let merged = daw_plugins::merge_preset_state(&cfg.state_blob, &blob);
                    cfg.state_blob = merged.into();
                }
                self.commit_edit(&before, crate::edit::Sync::CLAP);
                // Refresh the cached parameter listing for this instance.
                if let Some(instance_id) = self
                    .clap
                    .mounted
                    .get(&(track_id, role))
                    .map(|rec| rec.instance_id)
                {
                    self.device_chain.param_cache.remove(&instance_id);
                }
            }
            ChainRequest::SynthPreset(index) => {
                // One preset pill = exactly one undo step (single commit).
                let Some(preset) = SYNTH_CARD_PRESETS.get(index) else {
                    return;
                };
                let before = self.project.clone();
                let Some(track) = self.project.track_mut(track_id) else {
                    return;
                };
                track.patch.waveform = preset.waveform;
                track.patch.adsr = daw_core::AdsrParams {
                    attack_secs: preset.attack_secs,
                    decay_secs: preset.decay_secs,
                    sustain_level: preset.sustain_level,
                    release_secs: preset.release_secs,
                }
                .sanitized();
                track.patch.gain = preset.gain.clamp(0.0, 1.0);
                track.filter = preset.filter.sanitized();
                let (waveform, adsr, gain, filter) = (
                    track.patch.waveform,
                    track.patch.adsr,
                    track.patch.gain,
                    track.filter,
                );
                self.send_command(Command::SetTrackWaveform { track_id, waveform });
                self.send_command(Command::SetTrackAdsr { track_id, adsr });
                self.send_command(Command::SetTrackGain { track_id, gain });
                self.send_command(Command::SetTrackFilter { track_id, filter });
                self.commit_edit(&before, crate::edit::Sync::TRACKS);
            }
            ChainRequest::ToggleBypass(slot) => {
                self.snapshot_clap_states_into_project();
                let before = self.project.clone();
                if let Some(track) = self.project.track_mut(track_id) {
                    match slot {
                        Some(idx) => {
                            if let Some(cfg) = track.clap_effects.get_mut(idx) {
                                cfg.bypassed = !cfg.bypassed;
                            }
                        }
                        None => {
                            if let Some(cfg) = track.clap_instrument.as_mut() {
                                cfg.bypassed = !cfg.bypassed;
                            }
                        }
                    }
                }
                self.commit_edit(
                    &before,
                    crate::edit::Sync::CLAP | crate::edit::Sync::SEQUENCE,
                );
            }
            ChainRequest::ToggleIsolated(slot) => {
                self.toggle_isolation(track_id, slot, ui_time);
            }
            ChainRequest::RemoveEffect(index) => {
                // Capture live plug-in state before the chain mutates, so
                // undo restores the removed effect's settings too.
                self.snapshot_clap_states_into_project();
                let before = self.project.clone();
                if let Some(track) = self.project.track_mut(track_id)
                    && index < track.clap_effects.len()
                {
                    track.clap_effects.remove(index);
                }
                // Keep the floating editor attached to its plug-in (or
                // close it when that plug-in was removed).
                match self.clap.editor_slot {
                    Some((owner, ClapPluginRole::Effect(i)))
                        if owner == track_id && usize::from(i) == index =>
                    {
                        self.clap.editor_slot = None;
                    }
                    Some((owner, ClapPluginRole::Effect(i)))
                        if owner == track_id && usize::from(i) > index =>
                    {
                        self.clap.editor_slot = Some((track_id, ClapPluginRole::Effect(i - 1)));
                    }
                    _ => {}
                }
                self.commit_edit(
                    &before,
                    crate::edit::Sync::CLAP
                        | crate::edit::Sync::SEQUENCE
                        | crate::edit::Sync::MODULATION,
                );
            }
            ChainRequest::MoveEffect(index, dir) => {
                self.snapshot_clap_states_into_project();
                let before = self.project.clone();
                if let Some(track) = self.project.track_mut(track_id) {
                    let len = track.clap_effects.len();
                    let can_move = (dir < 0 && index > 0) || (dir > 0 && index + 1 < len);
                    if dir < 0 && index > 0 {
                        track.clap_effects.swap(index, index - 1);
                    } else if dir > 0 && index + 1 < len {
                        track.clap_effects.swap(index, index + 1);
                    }
                    if can_move {
                        // Follow the moved plug-in in the floating editor.
                        let other = (index as i32 + dir) as u8;
                        match self.clap.editor_slot {
                            Some((owner, ClapPluginRole::Effect(i)))
                                if owner == track_id && usize::from(i) == index =>
                            {
                                self.clap.editor_slot =
                                    Some((track_id, ClapPluginRole::Effect(other)));
                            }
                            Some((owner, ClapPluginRole::Effect(i)))
                                if owner == track_id && i == other =>
                            {
                                self.clap.editor_slot =
                                    Some((track_id, ClapPluginRole::Effect(index as u8)));
                            }
                            _ => {}
                        }
                    }
                }
                self.commit_edit(
                    &before,
                    crate::edit::Sync::CLAP
                        | crate::edit::Sync::SEQUENCE
                        | crate::edit::Sync::MODULATION,
                );
            }
            ChainRequest::AddEffect(discovered_idx) => {
                let Some(plugin) = self.clap.discovered.get(discovered_idx).cloned() else {
                    return;
                };
                self.snapshot_clap_states_into_project();
                let before = self.project.clone();
                if let Some(track) = self.project.track_mut(track_id)
                    && track.clap_effects.len() < MAX_TRACK_EFFECTS
                {
                    track.clap_effects.push(ClapPluginConfig {
                        isolated: plugin.default_isolation(),
                        bundle_path: plugin.path.to_string_lossy().into_owned(),
                        plugin_id: plugin.id,
                        plugin_name: plugin.name,
                        ..Default::default()
                    });
                }
                self.commit_edit(
                    &before,
                    crate::edit::Sync::CLAP | crate::edit::Sync::SEQUENCE,
                );
            }
            ChainRequest::OpenEditor(role_slot) => {
                self.clap.editor_slot = Some((track_id, role_slot));
            }
            ChainRequest::ToggleWindow(instance_id, title) => {
                if let Some(loaded) = self.clap.instances.get_mut(&instance_id) {
                    if loaded.editor_open() {
                        loaded.close_editor();
                    } else if let Err(err) = loaded.open_editor(&title) {
                        self.set_status(format!("Could not open editor: {err}"), true, ui_time);
                    }
                }
            }
            ChainRequest::DrumTap(key) => {
                self.send_command(Command::NoteOn {
                    track_id,
                    pitch: key,
                    velocity: 100,
                });
                self.send_command(Command::NoteOff {
                    track_id,
                    pitch: key,
                });
            }
            ChainRequest::DrumPadCommit { pad, meta } => {
                self.commit_drum_pad_meta(track_id, pad, meta);
            }
            ChainRequest::DrumPadClear(pad) => {
                self.commit_drum_pad_clear(track_id, pad);
            }
            ChainRequest::DrumPadLoad(pad) => {
                self.files.picker = Some(crate::project_files::FilePicker::LoadDrumPadSample(
                    track_id, pad,
                ));
            }
        }
    }
}

/// Pad label matching the rack's `C1..D#2` range (pad 0 = C1).
fn drum_pad_key_label(pad: usize) -> String {
    const NOTES: [&str; 12] = [
        "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
    ];
    let octave = 1 + pad / 12;
    format!("{}{octave}", NOTES[pad % 12])
}

/// GM drum key → PIECES index (mirrors `daw_plugins::drums::Piece::index`).
fn drum_piece_index(key: u8) -> usize {
    match key {
        36 => 0,      // Kick
        38 => 1,      // Snare
        39 => 2,      // Clap
        37 => 3,      // Rim
        42 => 4,      // ClosedHat
        46 => 5,      // OpenHat
        41 | 43 => 6, // TomLow
        45 => 7,      // TomMid (key 45 is low-mid tom in the map; pads use sequential slots)
        48 | 50 => 8, // TomHigh
        49 => 9,      // Crash
        51 => 10,     // Ride
        56 => 11,     // Cowbell
        _ => 0,
    }
}

fn eq_position(rect: egui::Rect, hz: f32, db: f32) -> egui::Pos2 {
    let fraction = (hz.clamp(20., 20000.) / 20.).log10() / 3.;
    egui::pos2(
        rect.left() + fraction * rect.width(),
        rect.center().y - db.clamp(-18., 18.) * rect.height() / 40.,
    )
}

fn eq_values(rect: egui::Rect, pos: egui::Pos2) -> (f32, f32) {
    let t = ((pos.x - rect.left()) / rect.width()).clamp(0., 1.);
    let db = ((rect.center().y - pos.y) * 40. / rect.height()).clamp(-18., 18.);
    (20. * 1000_f32.powf(t), db)
}

/// Cascaded biquad magnitude response (dB) of the OverDAW EQ at `freq_hz`.
/// The handle actively dragged for `(track_id, role)`, if any. Keyed by
/// role as well as track so two EQs on one track never cross-drag, while
/// rendering the non-dragged EQ leaves the other EQ's drag intact.
pub(crate) fn eq_drag_active_handle(
    drag: Option<(u64, ClapPluginRole, usize)>,
    track_id: u64,
    role: ClapPluginRole,
) -> Option<usize> {
    drag.filter(|(drag_track, drag_role, _)| *drag_track == track_id && *drag_role == role)
        .map(|(_, _, index)| index)
}

pub(crate) fn eq_response_db(params: &[ClapParamInfo], freq_hz: f32, sample_rate: f32) -> f64 {
    let values: Vec<(u32, f64)> = params.iter().map(|param| (param.id, param.value)).collect();
    daw_plugins::host_api::eq::response_db(&values, freq_hz, sample_rate)
}

/// Min/max peaks per bucket from a sampler state blob.
fn decode_sampler_peaks(blob: &[u8], buckets: usize) -> Vec<(f32, f32)> {
    daw_plugins::host_api::sampler::peaks(blob, buckets)
}

/// A device-chain card. Every card in a chain pass is stretched to the tallest
/// card's natural height from the previous pass, so the chain reads as one rack
/// instead of a ragged row of boxes.
fn rack_card<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> egui::InnerResponse<R> {
    #[derive(Clone, Copy, Default)]
    struct Rack {
        pass: u64,
        tallest: f32,
        previous: f32,
    }
    let id = egui::Id::unique("device_chain_rack");
    let pass = ui.ctx().cumulative_pass_nr();
    let target = ui.ctx().data_mut(|data| {
        let rack = data.get_temp_mut_or_default::<Rack>(id);
        if rack.pass != pass {
            *rack = Rack {
                pass,
                tallest: 0.0,
                previous: rack.tallest,
            };
        }
        rack.previous
    });
    theme::card(ui, |ui| {
        let inner = add(ui);
        let natural = ui.min_rect().height();
        let grew = ui.ctx().data_mut(|data| {
            let rack = data.get_temp_mut_or_default::<Rack>(id);
            rack.tallest = rack.tallest.max(natural);
            rack.tallest > rack.previous + 0.5
        });
        if grew {
            ui.ctx().request_repaint();
        }
        // Pad by the difference: `set_min_height` here measures from the cursor,
        // which would double the tallest card.
        if target > natural + 0.5 {
            ui.add_space(target - natural - ui.spacing().item_spacing.y);
        }
        inner
    })
}

#[cfg(test)]
mod drum_pad_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rack_cards_share_the_tallest_cards_height() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut heights = Vec::new();
        for _ in 0..3 {
            heights.clear();
            ctx.run_ui(egui::RawInput::default(), |ui| {
                ui.horizontal_top(|ui| {
                    for lines in [1, 6, 2] {
                        let card = rack_card(ui, |ui| {
                            for line in 0..lines {
                                ui.label(format!("row {line}"));
                            }
                        });
                        heights.push(card.response.rect.height());
                    }
                });
            })
            .textures_delta
            .clear();
        }
        // Settled: every card matches the six-row card, which keeps its own height.
        assert!(
            heights.iter().all(|h| (h - heights[1]).abs() < 0.5),
            "{heights:?}"
        );
        assert!(heights[1] > 100.0, "{heights:?}");
    }

    fn compare_config(uid: u64, value: u8) -> ClapPluginConfig {
        ClapPluginConfig {
            uid,
            plugin_id: daw_plugins::COMPRESSOR_ID.to_owned(),
            state_blob: vec![value].into(),
            ..Default::default()
        }
    }

    #[test]
    fn compare_captures_native_changes_before_switching_in_one_step() {
        use daw_engine::clap_host::{BUILTIN_BUNDLE_PATH, LoadedClapPlugin};
        let mut app = DawApp::new();
        let track = app.project.tracks[0].id;
        let role = ClapPluginRole::Effect(0);
        let cfg = ClapPluginConfig {
            bundle_path: BUILTIN_BUNDLE_PATH.to_owned(),
            plugin_id: daw_plugins::COMPRESSOR_ID.to_owned(),
            uid: 80,
            ..Default::default()
        };
        app.project.tracks[0].clap_effects = vec![cfg.clone()];
        app.project.normalize_derived_state();
        let (mut loaded, node) = LoadedClapPlugin::load_from_path(
            std::path::Path::new(BUILTIN_BUNDLE_PATH),
            &cfg.plugin_id,
            "Compressor",
            role,
            48_000,
            256,
            None,
        )
        .unwrap();
        loaded.deactivate_node(node);
        let preset = daw_plugins::host_api::builtin_presets_for(&cfg.plugin_id);
        loaded
            .load_state(&daw_plugins::preset_state(&cfg.plugin_id, preset[0].params).unwrap())
            .unwrap();
        let live = loaded.save_state_clearing_dirty().unwrap();
        let instance_id = loaded.instance_id();
        app.clap.instances.insert(instance_id, loaded);
        app.clap.mounted.insert(
            (track, role),
            crate::MountedClapRecord {
                instance_id,
                config: cfg,
                initial_state: None,
            },
        );
        app.undo.frame_before = Some(app.project.clone());
        app.compare_device(track, role, CompareAction::Switch, 0.0);
        assert_eq!(
            &*app.project.device_comparisons[&(track, 80)].inactive,
            live
        );
        assert_eq!(app.undo.history.undo_len(), 1);
        let restored = app.undo.history.undo(&app.project).unwrap();
        assert_eq!(&*restored.tracks[0].clap_effects[0].state_blob, live);
        assert!(restored.device_comparisons.is_empty());
    }

    #[test]
    fn compare_swaps_live_edits_and_undo_restores_both_sides() {
        let mut app = DawApp::new();
        app.project = daw_core::Project::demo_4bar();
        let track = app.project.tracks[0].id;
        app.project.tracks[0].clap_instrument = Some(compare_config(80, 1));
        app.project.normalize_derived_state();
        let original = app.project.clone();
        let switch = |app: &mut DawApp| {
            app.apply_chain_request(
                track,
                ChainRequest::Compare(ClapPluginRole::Instrument, CompareAction::Switch),
                0.0,
            );
        };
        switch(&mut app);
        assert!(!crate::projects_differ_ignoring_runtime(
            &original,
            &app.project
        ));
        assert!(app.project.device_comparisons[&(track, 80)].active_b);
        app.project.tracks[0]
            .clap_instrument
            .as_mut()
            .unwrap()
            .state_blob = vec![2].into();
        let edited_b = app.project.clone();
        switch(&mut app);
        assert_eq!(app.undo.history.undo_len(), 2);
        assert_eq!(
            app.project.tracks[0].clap_instrument,
            original.tracks[0].clap_instrument
        );
        assert_eq!(app.undo.history.undo(&app.project).unwrap(), edited_b);
        app.project = app.undo.history.redo(&edited_b).unwrap();
        app.project.tracks[0]
            .clap_instrument
            .as_mut()
            .unwrap()
            .state_blob = vec![3].into();
        switch(&mut app);
        assert_eq!(
            app.project.tracks[0].clap_instrument,
            edited_b.tracks[0].clap_instrument
        );
        assert_eq!(
            &*app.project.device_comparisons[&(track, 80)].inactive,
            &[3]
        );
    }

    #[test]
    fn compare_copy_is_undoable_and_only_active_sound_serializes() {
        let mut app = DawApp::new();
        app.project = daw_core::Project::demo_4bar();
        app.project.master_effects = vec![compare_config(80, 1)];
        let key = (daw_core::MASTER_BUS_ID, 80);
        let compare = |app: &mut DawApp, action| {
            app.apply_master_chain_request(
                ChainRequest::Compare(ClapPluginRole::Effect(0), action),
                0.0,
            );
        };
        compare(&mut app, CompareAction::Copy);
        app.project.master_effects[0].state_blob = vec![2].into();
        compare(&mut app, CompareAction::Switch);
        assert_eq!(&*app.project.master_effects[0].state_blob, &[1]);
        let before_copy = app.project.clone();
        compare(&mut app, CompareAction::Copy);
        assert!(app.project.device_comparisons[&key].active_b);
        assert_eq!(&*app.project.device_comparisons[&key].inactive, &[1]);
        assert_eq!(app.undo.history.undo(&app.project).unwrap(), before_copy);
        let loaded: daw_core::Project =
            serde_json::from_slice(&serde_json::to_vec(&before_copy).unwrap()).unwrap();
        assert!(loaded.device_comparisons.is_empty());
        assert_eq!(loaded.master_effects, before_copy.master_effects);
    }

    #[test]
    fn compare_follows_uid_through_reorder_and_rejects_stale_mount() {
        let mut app = DawApp::new();
        app.project = daw_core::Project::demo_4bar();
        let track = app.project.tracks[0].id;
        app.project.tracks[0].clap_effects = vec![compare_config(80, 1), compare_config(81, 2)];
        app.compare_device(track, ClapPluginRole::Effect(0), CompareAction::Switch, 0.0);
        app.project.tracks[0].clap_effects.swap(0, 1);
        app.project.tracks[0].clap_effects[1].state_blob = vec![3].into();
        app.project.normalize_plugin_refs();
        app.compare_device(track, ClapPluginRole::Effect(1), CompareAction::Switch, 0.0);
        assert_eq!(
            app.project.tracks[0].clap_effects,
            [compare_config(81, 2), compare_config(80, 1)]
        );
        let slot = ClapPluginRole::Effect(1);
        app.clap.mounted.insert(
            (track, slot),
            crate::MountedClapRecord {
                instance_id: 888,
                config: compare_config(81, 1),
                initial_state: None,
            },
        );
        let before = app.project.clone();
        app.compare_device(track, slot, CompareAction::Copy, 0.0);
        assert_eq!(app.project, before);
        app.project.tracks[0].clap_effects[1].plugin_id = "replacement".into();
        app.project.normalize_plugin_refs();
        assert!(app.project.device_comparisons.is_empty());
    }

    #[test]
    fn synth_preset_applies_in_exactly_one_undo_step() {
        let mut app = DawApp::new();
        app.project = daw_core::Project::demo_4bar();
        let track_id = app.project.tracks[0].id;
        let before_wave = app.project.track(track_id).unwrap().patch.waveform;
        let before_len = app.undo.history.undo_len();

        app.apply_chain_request(track_id, ChainRequest::SynthPreset(1), 0.0);

        assert_eq!(
            app.undo.history.undo_len(),
            before_len + 1,
            "one preset pill is exactly one undo step"
        );
        let track = app.project.track(track_id).unwrap();
        assert_eq!(track.patch.waveform, daw_core::Waveform::Square);
        assert_eq!(track.patch.adsr.sustain_level, 0.35);
        assert!(track.filter.enabled);
        assert_eq!(track.filter.cutoff_hz, 900.0);
        let restored = app.undo.history.undo(&app.project).unwrap();
        assert_eq!(
            restored.track(track_id).unwrap().patch.waveform,
            before_wave,
            "one Undo restores the pre-preset patch"
        );
    }

    #[test]
    fn builtin_clap_preset_applies_in_exactly_one_undo_step() {
        let mut app = DawApp::new();
        app.project = daw_core::Project::demo_4bar();
        let track_id = app.project.tracks[0].id;
        let plugin_id = daw_plugins::COMPRESSOR_ID;
        app.project
            .track_mut(track_id)
            .unwrap()
            .clap_effects
            .push(daw_core::ClapPluginConfig {
                plugin_id: plugin_id.to_owned(),
                ..Default::default()
            });
        let presets = daw_plugins::host_api::builtin_presets_for(plugin_id);
        let preset = &presets[0];
        let expected_blob = daw_plugins::preset_state(plugin_id, preset.params).unwrap();
        let before_len = app.undo.history.undo_len();

        app.apply_chain_request(
            track_id,
            ChainRequest::BuiltinPreset {
                role: ClapPluginRole::Effect(0),
                params: preset.params,
            },
            0.0,
        );

        assert_eq!(app.undo.history.undo_len(), before_len + 1);
        let cfg = &app.project.track(track_id).unwrap().clap_effects[0];
        assert_eq!(&cfg.state_blob[..], &expected_blob[..]);
        let restored = app.undo.history.undo(&app.project).unwrap();
        assert!(
            restored.track(track_id).unwrap().clap_effects[0]
                .state_blob
                .is_empty(),
            "one Undo restores the pre-preset state"
        );
    }

    #[test]
    fn eq_handles_round_trip_at_both_sizes() {
        for size in [egui::vec2(210., 92.), egui::vec2(650., 360.)] {
            let rect = egui::Rect::from_min_size(egui::pos2(456., 221.), size);
            for (hz, db) in [(20., -18.), (400., 6.), (2500., -7.), (20000., 18.)] {
                let (x, y) = eq_values(rect, eq_position(rect, hz, db));
                assert!((x / hz - 1.).abs() < 0.00001 && (y - db).abs() < 0.0001);
            }
        }
    }
    #[test]
    fn eq_response_matches_gain_at_band_centers() {
        // Flat EQ is transparent (0 dB everywhere).
        let flat: Vec<ClapParamInfo> = Vec::new();
        for freq in [50.0_f32, 1_000.0, 8_000.0] {
            let db = eq_response_db(&flat, freq, 48_000.0);
            assert!(db.abs() < 0.5, "flat EQ at {freq} Hz: {db} dB");
        }
        // A +6 dB low-mid peak at 400 Hz reads ~+6 dB at its center and
        // ~0 dB far away.
        let param = |id: u32, value: f64| ClapParamInfo {
            id,
            name: String::new(),
            module: String::new(),
            min_value: 0.0,
            max_value: 1.0,
            default_value: 0.0,
            value,
            display: String::new(),
            is_stepped: false,
            is_readonly: false,
        };
        let boosted = vec![param(5, 6.0)];
        let at_center = eq_response_db(&boosted, 400.0, 48_000.0);
        assert!(
            (at_center - 6.0).abs() < 0.5,
            "peak center reads {at_center} dB, want ~6"
        );
        let far = eq_response_db(&boosted, 12_000.0, 48_000.0);
        assert!(far.abs() < 1.5, "far from band reads {far} dB, want ~0");
    }

    fn app_with_read_param_lane() -> (DawApp, u64) {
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
    fn device_param_edit_switches_lane_off_and_snapshots_even_without_drag() {
        // Arrow-key edits never set `param_held`; they must still snapshot
        // (undoable) and switch the lane Off in the same step.
        let (mut app, track_id) = app_with_read_param_lane();

        app.apply_device_param_edits(track_id, &[(ClapPluginRole::Effect(0), 5, 12.0)], false);

        let track = app.project.track(track_id).unwrap();
        assert!(
            !track.param_automation[0].lane.enabled,
            "hand edit switches the lane Off"
        );
        assert_eq!(app.undo.history.undo_len(), 1, "keyboard edit is undoable");
        let restored = app.undo.history.undo(&app.project).unwrap();
        assert!(
            restored.track(track_id).unwrap().param_automation[0]
                .lane
                .enabled,
            "one Undo restores Read"
        );
    }

    #[test]
    fn device_param_edit_keeps_lane_read_while_touch_writing() {
        let (mut app, track_id) = app_with_read_param_lane();
        app.project.transport.playing = true;
        app.timeline.auto_write_mode = crate::timeline::AutoWriteMode::Touch;
        app.note_auto_write(
            track_id,
            crate::auto_write::AutoLaneKind::Param {
                slot: 1,
                param_id: 5,
                min: 0.0,
                max: 24.0,
                stepped: false,
                name: "Makeup".to_owned(),
            },
            0.0,
            0.0,
        );
        assert!(app.auto_write.writing());

        app.apply_device_param_edits(track_id, &[(ClapPluginRole::Effect(0), 5, 12.0)], true);

        assert!(
            app.project.track(track_id).unwrap().param_automation[0]
                .lane
                .enabled,
            "lane stays Read while Touch writes it"
        );

        // Frame-1 Touch: no session exists yet, but mode + playing must
        // still count as writing (the lane must not switch Off under the
        // first drag).
        app.auto_write.discard();
        app.apply_device_param_edits(track_id, &[(ClapPluginRole::Effect(0), 5, 12.0)], true);
        assert!(
            app.project.track(track_id).unwrap().param_automation[0]
                .lane
                .enabled,
            "frame-1 Touch keeps the lane Read before any session exists"
        );
    }
    #[test]
    fn editor_slot_follows_chain_remove_and_move() {
        let mut app = DawApp::new();
        let track_id = app.project.tracks[0].id;
        app.project.track_mut(track_id).unwrap().clap_effects = vec![
            ClapPluginConfig::default(),
            ClapPluginConfig::default(),
            ClapPluginConfig::default(),
        ];
        // Removing effect 0 shifts the editor from effect 2 to effect 1.
        app.clap.editor_slot = Some((track_id, ClapPluginRole::Effect(2)));
        app.apply_chain_request(track_id, ChainRequest::RemoveEffect(0), 0.0);
        assert_eq!(
            app.clap.editor_slot,
            Some((track_id, ClapPluginRole::Effect(1)))
        );
        // Removing the edited effect itself closes the editor.
        app.apply_chain_request(track_id, ChainRequest::RemoveEffect(1), 0.0);
        assert_eq!(app.clap.editor_slot, None);
        // Moving an effect carries the editor with it.
        app.project.track_mut(track_id).unwrap().clap_effects =
            vec![ClapPluginConfig::default(), ClapPluginConfig::default()];
        app.clap.editor_slot = Some((track_id, ClapPluginRole::Effect(0)));
        app.apply_chain_request(track_id, ChainRequest::MoveEffect(0, 1), 0.0);
        assert_eq!(
            app.clap.editor_slot,
            Some((track_id, ClapPluginRole::Effect(1)))
        );
    }
    #[test]
    fn eq_drag_survives_rendering_second_eq_on_same_track() {
        let drag = Some((7, ClapPluginRole::Effect(0), 1));
        assert_eq!(
            eq_drag_active_handle(drag, 7, ClapPluginRole::Effect(0)),
            Some(1),
            "dragged EQ keeps its handle"
        );
        assert_eq!(
            eq_drag_active_handle(drag, 7, ClapPluginRole::Effect(1)),
            None,
            "second EQ on the same track does not steal the drag"
        );
        assert_eq!(
            eq_drag_active_handle(drag, 8, ClapPluginRole::Effect(0)),
            None,
            "another track never inherits the drag"
        );
    }
    #[test]
    fn mixer_move_preserves_controls_or_refuses_before_removing() {
        use daw_core::{
            ClapPluginConfig, MidiControlSource, MidiLearnSourceKind, MidiLearnTarget, MidiMapping,
            ModSource, ModTarget, ParamLane, TrackModulator,
        };
        let mut app = DawApp::new();
        let src = app.project.tracks[0].id;
        let dst = app.project.add_track("Dest").unwrap();
        let t = app.project.track_mut(src).unwrap();
        t.clap_effects = vec![ClapPluginConfig {
            bundle_path: daw_engine::clap_host::BUILTIN_BUNDLE_PATH.into(),
            plugin_id: "org.overdaw.eq".to_string(),
            plugin_name: "OverDAW EQ".into(),
            ..Default::default()
        }];
        t.param_automation = vec![ParamLane {
            slot: 1,
            param_id: 1,
            name: "gain".into(),
            min: -12.,
            max: 12.,
            ..Default::default()
        }];
        t.param_automation[0].lane.enabled = true;
        t.param_automation[0].lane.insert_point(0, 0.0);
        t.param_automation[0].lane.insert_point(960, 1.0);
        t.modulators.push(TrackModulator {
            source: ModSource::Macro { value: 0.5 },
            targets: vec![ModTarget {
                slot: 1,
                param_id: 1,
                depth: 0.5,
                plugin_uid: 0,
            }],
        });
        app.project
            .track_mut(dst)
            .unwrap()
            .clap_effects
            .push(daw_engine::clap_host::builtin_return_effect(false));
        app.project.midi_mappings.push(MidiMapping {
            source: MidiControlSource {
                channel: 0,
                kind: MidiLearnSourceKind::Cc(20),
            },
            target: MidiLearnTarget::ClapParam {
                track_id: src,
                slot: 1,
                param_id: 1,
                plugin_uid: 0,
            },
            min: 0.,
            max: 1.,
            invert: false,
        });
        app.project.normalize_plugin_refs();
        let counters = |p: &daw_core::Project| {
            let lanes = p
                .tracks
                .iter()
                .map(|t| t.param_automation.len())
                .sum::<usize>();
            let targets = p
                .tracks
                .iter()
                .flat_map(|t| t.modulators.iter())
                .map(|m| m.targets.len())
                .sum::<usize>();
            (lanes, targets, p.midi_mappings.len())
        };
        assert_eq!(counters(&app.project), (1, 1, 1));
        let original = app.project.clone();
        assert!(!app.apply_fx_drop(src, 0, dst, 0, false));
        assert_eq!(app.project, original);
        assert!(app.apply_fx_drop(src, 0, dst, 0, true));
        assert_eq!(counters(&app.project), (1, 1, 1));
        let source = app.project.track_mut(src).unwrap();
        source.modulators.clear();
        let uid = source.clap_effects[0].uid;
        app.edit(crate::edit::Sync::PLUGINS, |a| {
            a.apply_fx_drop(src, 0, dst, 1, false)
        });
        let p = daw_core::Project::from_json(&app.project.to_json_pretty().unwrap()).unwrap();
        assert_eq!(counters(&p), (1, 0, 1));
        assert!(p.track(src).unwrap().clap_effects.is_empty());
        let moved = &p.track(dst).unwrap().param_automation[0];
        assert_eq!((moved.plugin_uid, moved.slot), (uid, 2));
        assert!(
            matches!(p.midi_mappings[0].target,MidiLearnTarget::ClapParam{track_id,slot:2,plugin_uid,..} if track_id==dst && plugin_uid==uid)
        );
        app.perform_undo(0.1);
        assert_eq!(app.project.track(src).unwrap().clap_effects[0].uid, uid);
    }
    #[test]
    fn mixer_editor_tracks_uid_across_move_undo_and_removal() {
        use crate::ClapPluginRole;
        let mut app = DawApp::new();
        let id = app.project.tracks[0].id;
        let t = app.project.track_mut(id).unwrap();
        t.clap_effects = vec![
            daw_engine::clap_host::builtin_return_effect(false),
            daw_engine::clap_host::builtin_return_effect(true),
        ];
        app.project.normalize_plugin_refs();
        app.clap.editor_slot = Some((id, ClapPluginRole::Effect(0)));
        let first = app.project.track(id).unwrap().clap_effects[0].uid;
        app.edit(crate::edit::Sync::PLUGINS, |a| {
            a.apply_fx_drop(id, 0, id, 1, false)
        });
        assert_eq!(app.clap.editor_slot, Some((id, ClapPluginRole::Effect(1))));
        assert_eq!(first, app.project.track(id).unwrap().clap_effects[1].uid);
        app.perform_undo(0.1);
        assert_eq!(app.clap.editor_slot, Some((id, ClapPluginRole::Effect(0))));
        app.perform_redo(0.2);
        assert_eq!(app.clap.editor_slot, Some((id, ClapPluginRole::Effect(1))));
        assert!(app.apply_fx_remove(id, 0));
        assert_eq!(app.clap.editor_slot, Some((id, ClapPluginRole::Effect(0))));
        assert!(app.apply_fx_remove(id, 0));
        assert!(app.clap.editor_slot.is_none());
    }

    #[test]
    fn macro_bindings_follow_picker_and_removal_after_reload() {
        use daw_core::{
            MidiControlSource, MidiLearnSourceKind, MidiLearnTarget, MidiMapping, ModSource,
            ModTarget, TrackModulator,
        };
        let mut app = DawApp::new();
        let id = app.project.tracks[0].id;
        let t = app.project.track_mut(id).unwrap();
        t.clap_effects = vec![
            daw_engine::clap_host::builtin_return_effect(false),
            daw_engine::clap_host::builtin_return_effect(true),
        ];
        for value in [0.33, 0.66] {
            t.modulators.push(TrackModulator {
                source: ModSource::Macro { value },
                targets: vec![ModTarget {
                    slot: 1,
                    param_id: 1,
                    depth: 0.5,
                    plugin_uid: 0,
                }],
            });
        }
        for mod_index in 0..2 {
            app.project.midi_mappings.push(MidiMapping {
                source: MidiControlSource {
                    channel: 0,
                    kind: MidiLearnSourceKind::Cc(20 + mod_index),
                },
                target: MidiLearnTarget::TrackMacro {
                    track_id: id,
                    mod_index,
                },
                min: 0.,
                max: 1.,
                invert: false,
            });
        }
        app.project.normalize_plugin_refs();
        let t = app.project.track_mut(id).unwrap();
        let uid = t.clap_effects[1].uid;
        DawApp::bind_mod_target(&mut t.modulators[1].targets[0], 2, 2);
        app.project.normalize_plugin_refs();
        app.edit(crate::edit::Sync::MODULATION, |app| {
            app.remove_modulator(id, 0)
        });
        let p = daw_core::Project::from_json(&app.project.to_json_pretty().unwrap()).unwrap();
        let target = &p.track(id).unwrap().modulators[0].targets[0];
        assert_eq!(
            (target.slot, target.param_id, target.plugin_uid),
            (2, 2, uid)
        );
        assert_eq!(p.midi_mappings.len(), 1);
        assert_eq!(p.midi_mappings[0].source.kind, MidiLearnSourceKind::Cc(21));
        assert!(matches!(
            p.midi_mappings[0].target,
            MidiLearnTarget::TrackMacro { mod_index: 0, .. }
        ));
        app.perform_undo(0.1);
        assert_eq!(app.project.midi_mappings.len(), 2);
    }
}
