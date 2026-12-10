//! Bottom horizontal device chain: the selected track's signal flow as a
//! row of cards ([Instrument] → [Track Filter] → [Insert 1] → … → [+ Add FX]),
//! with bespoke egui faces for the built-in plug-ins and compact parameter
//! sliders for everything else.

use std::collections::HashMap;

use daw_core::{ClapPluginConfig, Command, MAX_TRACK_EFFECTS};
use daw_engine::ClapParamInfo;
use daw_engine::clap_host::{ClapPluginRole, ClapTrackCommand, DrumPadMeta};
use eframe::egui;

use crate::DawApp;
use crate::clap_ui::plugin_label;
use crate::theme::{self, Button, Icon, Kind, OnStyle, role};

#[derive(Default)]
pub(crate) struct DeviceChainState {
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
    /// EQ handle being dragged: `(track_id, effect role, handle_index)`,
    /// locked at grab time so the band cannot switch mid-drag and two EQs
    /// on one track cannot cross-drag.
    eq_drag: Option<(u64, ClapPluginRole, usize)>,
    /// A Device Chain parameter slider is held. Separate from the floating
    /// editor's flag so the two surfaces never clobber each other.
    pub(crate) chain_param_gesture: bool,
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

enum ChainRequest {
    RemoveEffect(usize),
    MoveEffect(usize, i32),
    ToggleBypass(Option<usize>),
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
    fn chain_params(&mut self, instance_id: u64, ui_time: f64) -> Vec<ClapParamInfo> {
        // Pause refresh mid-drag: a stale engine listing would snap the
        // dragged slider back to its pre-drag value.
        let stale = !self.device_chain.chain_param_gesture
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

    /// Queues a Touch/Latch live-write for a plug-in parameter drag, mirroring
    /// the floating editor window (`clap_ui.rs`). `note_auto_write` ignores
    /// the request unless a write mode is active and the transport plays.
    fn queue_param_auto_write(
        &mut self,
        track_id: u64,
        role_slot: ClapPluginRole,
        info: &ClapParamInfo,
        value: f64,
    ) {
        let slot = match role_slot {
            ClapPluginRole::Instrument => 0,
            ClapPluginRole::Effect(i) => i + 1,
        };
        let norm = if info.max_value > info.min_value {
            ((value - info.min_value) / (info.max_value - info.min_value)).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };
        self.auto_write_request = Some((
            track_id,
            crate::auto_write::AutoLaneKind::Param {
                slot,
                param_id: info.id,
                min: info.min_value,
                max: info.max_value,
                stepped: info.is_stepped,
                name: info.name.clone(),
            },
            norm,
        ));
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
        let writing = self.project.transport.playing
            && self.timeline.auto_write_mode != crate::timeline::AutoWriteMode::Read;
        if (param_held || !edited_params.is_empty()) && !self.device_chain.chain_param_gesture {
            self.snapshot_clap_states_into_project();
            self.history.record_snapshot(&self.project);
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
                self.sync_sequence_to_engine();
            }
        }
    }

    /// Returns `(gesture_active, discrete_edited)` for the frame undo
    /// framework, like the other editors: slider drags report gesture
    /// (one undo step on release), clicks/toggles report discrete.
    pub(super) fn draw_device_chain(&mut self, ui: &mut egui::Ui, ui_time: f64) -> (bool, bool) {
        let Some(track_id) = self.active_track_id() else {
            ui.label("Select a track to view its device chain.");
            return (false, false);
        };
        let track_name = self
            .project
            .track(track_id)
            .map(|t| t.name.clone())
            .unwrap_or_default();
        ui.horizontal(|ui| {
            ui.label(theme::heading(format!("Devices — {track_name}")));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(Button::new("Clip Editor").small().tooltip("Shift+Tab"))
                    .clicked()
                {
                    self.bottom_tab = crate::BottomTab::PianoRoll;
                }
            });
        });
        ui.add_space(4.0);

        let mut request: Option<ChainRequest> = None;
        let mut edited_params: Vec<(ClapPluginRole, u32, f64)> = Vec::new();
        let mut param_held = false;

        let mut gesture_active = false;
        let mut discrete_edited = false;
        egui::ScrollArea::horizontal()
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
                                theme::card(ui, |ui| {
                                    ui.set_width(190.0);
                                    ui.label(theme::micro_heading("Instrument"));
                                    ui.label("Built-in Synth");
                                    ui.weak("Oscillator patch lives in the inspector.");
                                });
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
                            }
                        }
                    }

                    // Track filter card (frozen renders carry it baked in).
                    if !frozen {
                        let track = self.project.track(track_id).unwrap();
                        let mut filter = track.filter;
                        let mut changed = false;
                        theme::card(ui, |ui| {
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
                                let resp = ui.add(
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
                        theme::card(ui, |ui| {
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
        // Gesture finished: fold the final plug-in state into the project
        // WITHOUT a second undo step, so a later unrelated Undo cannot
        // revert this parameter edit.
        if self.device_chain.chain_param_gesture && !param_held {
            self.snapshot_clap_states_into_project();
            self.update_dirty_state();
        }
        self.device_chain.chain_param_gesture = param_held;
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
            if let Some(ch) = &mut self.channels {
                for (role_slot, param_id, value) in edited_params {
                    ch.clap_cmd_tx.send(ClapTrackCommand::SetParam {
                        track_id,
                        role: role_slot,
                        param_id,
                        value,
                    });
                }
            }
            self.is_dirty = true;
        }

        if let Some(req) = request {
            self.apply_chain_request(track_id, req, ui_time);
        }
        (gesture_active, discrete_edited)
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
        theme::card(ui, |ui| {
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
                    let resp = ui.add(egui::Slider::new(&mut depth, -1.0..=1.0).text("Depth"));
                    crate::track_slider_undo(&resp, &mut gesture, &mut discrete);
                    if (resp.changed() || chosen.is_some())
                        && let Some(track) = self.project.track_mut(track_id)
                        && let Some(m) = track.modulators.get_mut(idx)
                        && let Some(t) = m.targets.first_mut()
                    {
                        t.depth = depth;
                        if let Some((slot, id)) = chosen {
                            t.slot = slot;
                            t.param_id = id;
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
                        slot,
                        param_id,
                        depth: 0.5,
                    });
                    changed = true;
                    discrete = true;
                }
            }
            if let Some(idx) = remove_idx
                && let Some(track) = self.project.track_mut(track_id)
                && idx < track.modulators.len()
            {
                track.modulators.remove(idx);
                changed = true;
            }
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
                    if ui.add(Button::new(label).small()).clicked()
                        && let Some(track) = self.project.track_mut(track_id)
                        && track.modulators.len() < daw_core::MAX_MODULATORS
                    {
                        track.modulators.push(daw_core::TrackModulator {
                            source,
                            targets: vec![daw_core::ModTarget {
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
        theme::card(ui, |ui| {
            ui.set_width(190.0);
            ui.label(theme::micro_heading("Note FX"));
            let toggle = |selff: &mut Self,
                          ui: &mut egui::Ui,
                          label: &str,
                          on: bool,
                          make: &dyn Fn(bool) -> daw_core::NoteFxConfig|
             -> bool {
                if ui
                    .add(
                        Button::new(label)
                            .small()
                            .toggled(on, role::ACCENT, OnStyle::Tint),
                    )
                    .clicked()
                    && let Some(track) = selff.project.track_mut(track_id)
                {
                    let probe = make(true);
                    let fx_len = track.note_fx.len();
                    match track
                        .note_fx
                        .iter_mut()
                        .find(|c| std::mem::discriminant(*c) == std::mem::discriminant(&probe))
                    {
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
            // Toggles/mode above are discrete edits; the probability slider
            // below tracks gesture vs discrete separately.
            discrete |= changed;
            if chance_on {
                let mut p = probability;
                let resp = ui.add(egui::Slider::new(&mut p, 0.0..=1.0).text("Probability"));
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
        theme::card(ui, |ui| {
            // The drum rack needs the pad grid plus the pad inspector.
            ui.set_width(match crate::clap_ui::builtin_kind(&cfg.plugin_id) {
                crate::clap_ui::BuiltinKind::DrumRack => 520.0,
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
                });
            });
            ui.label(plugin_label(cfg).to_owned());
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

            let Some(instance_id) = instance_id else {
                ui.weak("Not mounted (frozen track?)");
                return;
            };
            let params = self.chain_params(instance_id, ui_time);
            let by_id = |id: u32, fallback: f64| {
                params
                    .iter()
                    .find(|p| p.id == id)
                    .map_or(fallback, |p| p.value)
            };
            match crate::clap_ui::builtin_kind(&cfg.plugin_id) {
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
                    self.compact_sliders(ui, track_id, &params, edited, param_held, role_slot);
                }
                crate::clap_ui::BuiltinKind::Other => {
                    let _ = by_id;
                    self.compact_sliders(ui, track_id, &params, edited, param_held, role_slot);
                }
            }
        });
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
            let mut value = param.value;
            let resp = ui.add(
                egui::Slider::new(&mut value, param.min_value..=param.max_value).text(&param.name),
            );
            let primary_held =
                resp.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_down());
            *param_held |= resp.dragged() || primary_held;
            if resp.dragged() || primary_held {
                self.queue_param_auto_write(track_id, role_slot, param, value);
            }
            if resp.changed() {
                edited.push((role_slot, param.id, value));
            }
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
        let sr = 48_000.0_f32;
        let (rect, resp) =
            ui.allocate_exact_size(egui::vec2(210.0, 92.0), egui::Sense::click_and_drag());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 3.0, egui::Color32::from_rgb(18, 22, 28));
        const POINTS: usize = 64;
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
            egui::Stroke::new(0.75, egui::Color32::from_rgb(64, 72, 86)),
        );
        // Draggable peaking handles (low-mid ids 4/5/6, high-mid ids 7/8/9);
        // mouse wheel over a handle adjusts its Q.
        let handles: [(u32, u32, u32, f64, f64); 2] =
            [(4, 5, 6, 400.0, 1.0), (7, 8, 9, 2500.0, 1.0)];
        let handle_pos = |freq: f32, gain: f32| {
            let x = rect.left()
                + ((freq.max(20.0).ln() - 20.0_f32.ln()) / (20_000.0_f32.ln() - 20.0_f32.ln()))
                    * rect.width();
            let y = rect.center().y - (gain / 18.0).clamp(-1.0, 1.0) * rect.height() * 0.45;
            egui::pos2(x, y)
        };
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
                        self.queue_param_auto_write(track_id, role_slot, info, new_q);
                    }
                    *held = true;
                }
            }
        }
        // Lock onto the grabbed handle for the whole drag: re-picking the
        // nearest handle per frame lets the band switch (and edits stop)
        // when the pointer outruns the handle's current position.
        if resp.drag_started()
            && let Some(pos) = resp.interact_pointer_pos()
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
                let frac_x = ((pos.x - rect.left()) / rect.width()).clamp(0.0, 1.0);
                let freq = 20.0 * (1000.0_f32).powf(frac_x);
                let gain =
                    ((rect.center().y - pos.y) / (rect.height() * 0.45)).clamp(-1.0, 1.0) * 18.0;
                edited.push((role_slot, freq_id, f64::from(freq)));
                edited.push((role_slot, gain_id, f64::from(gain)));
                // One live-write session at a time: the drag writes the gain
                // lane; the freq edit still lands via SetParam and its lane
                // switch-off is handled with the other edited params.
                if let Some(info) = params.iter().find(|p| p.id == gain_id) {
                    self.queue_param_auto_write(track_id, role_slot, info, f64::from(gain));
                }
            }
        }
        if resp.drag_stopped() {
            self.device_chain.eq_drag = None;
        }
        ui.weak("Drag a band handle: freq/gain · wheel on a handle: Q");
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
        painter.rect_filled(rect, 3.0, egui::Color32::from_rgb(18, 22, 28));
        let mut line_points: Vec<egui::Pos2> = Vec::with_capacity(33);
        for i in 0..=32 {
            let in_db = -60.0 + (i as f32) * (60.0 / 32.0);
            let out_db = if limiter {
                let drive = by_id(0, 0.0) as f32;
                let ceiling = by_id(1, -0.3) as f32;
                (in_db + drive).min(ceiling) - drive
            } else {
                let threshold = by_id(0, -18.0) as f32;
                let ratio = by_id(1, 4.0) as f32;
                let knee = by_id(4, 6.0) as f32;
                let makeup = by_id(5, 0.0) as f32;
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
        painter.rect_filled(bar, 2.0, egui::Color32::from_rgb(42, 48, 60));
        if frac > 0.0 {
            painter.rect_filled(
                egui::Rect::from_min_size(bar.min, egui::vec2(bar.width() * frac, bar.height())),
                2.0,
                role::RECORD,
            );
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
        painter.rect_filled(rect, 3.0, egui::Color32::from_rgb(18, 22, 28));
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
        let peaks = decode_sampler_peaks(blob, 128);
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
        let metas = daw_engine::clap_host::parse_pad_metas(blob);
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
        let peaks = daw_engine::clap_host::decode_pad_peaks(blob.as_ref(), pad, 96);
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
                            let painter = ui.painter_at(rect);
                            painter.rect_filled(
                                rect,
                                3.0,
                                if active {
                                    theme::role::RECORD.gamma_multiply(0.55)
                                } else if pad == selected {
                                    theme::role::ACCENT.gamma_multiply(0.28)
                                } else {
                                    egui::Color32::from_rgb(30, 35, 44)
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
                                egui::FontId::monospace(9.0),
                                theme::palette::TEXT_FAINT,
                            );
                            if meta.muted || meta.solo {
                                painter.text(
                                    rect.right_top() + egui::vec2(-4.0, 3.0),
                                    egui::Align2::RIGHT_TOP,
                                    if meta.muted { "M" } else { "S" },
                                    egui::FontId::proportional(9.0),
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
                painter.rect_filled(rect, 3.0, egui::Color32::from_rgb(18, 22, 28));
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
                let resp = ui.add(
                    egui::Slider::new(&mut value, param.min_value..=param.max_value)
                        .text(&param.name),
                );
                let primary_held =
                    resp.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_down());
                *param_held |= resp.dragged() || primary_held;
                if resp.dragged() || primary_held {
                    self.queue_param_auto_write(track_id, role_slot, param, value);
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

    fn commit_drum_pad_meta(&mut self, track_id: u64, pad: usize, meta: DrumPadMeta, ui_time: f64) {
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
            daw_engine::clap_host::update_pad_in_state(&cfg.state_blob, pad, &meta, None).into();
        self.history.record_snapshot(&before);
        self.sync_clap_plugins_to_engine(Some(ui_time));
        self.sync_sequence_to_engine();
        self.update_dirty_state();
    }

    fn commit_drum_pad_clear(&mut self, track_id: u64, pad: usize, ui_time: f64) {
        self.snapshot_clap_states_into_project();
        let before = self.project.clone();
        let Some(cfg) = self
            .project
            .track_mut(track_id)
            .and_then(|track| track.clap_instrument.as_mut())
        else {
            return;
        };
        cfg.state_blob = daw_engine::clap_host::clear_pad_in_state(&cfg.state_blob, pad).into();
        self.history.record_snapshot(&before);
        self.sync_clap_plugins_to_engine(Some(ui_time));
        self.sync_sequence_to_engine();
        self.update_dirty_state();
    }

    /// Decodes `path` and loads it onto one drum-rack pad as one undo step.
    pub(crate) fn load_drum_pad_sample(
        &mut self,
        track_id: u64,
        pad: usize,
        path: std::path::PathBuf,
        ui_time: f64,
    ) {
        match daw_engine::decode_audio_file(&path) {
            Ok(decoded) => {
                let frames = decoded.left.len().min(decoded.right.len());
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
                    let metas = daw_engine::clap_host::parse_pad_metas(&cfg.state_blob);
                    metas
                        .iter()
                        .enumerate()
                        .filter(|(index, _)| *index != pad)
                        .map(|(_, meta)| meta.frame_count as usize)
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
                let name = crate::project_files::media_name(&path);
                self.snapshot_clap_states_into_project();
                let before = self.project.clone();
                let Some(cfg) = self
                    .project
                    .track_mut(track_id)
                    .and_then(|track| track.clap_instrument.as_mut())
                else {
                    return;
                };
                let metas = daw_engine::clap_host::parse_pad_metas(&cfg.state_blob);
                let mut meta = metas[pad].clone();
                meta.name = name;
                cfg.state_blob = daw_engine::clap_host::update_pad_in_state(
                    &cfg.state_blob,
                    pad,
                    &meta,
                    Some((decoded.sample_rate, &decoded.left, &decoded.right)),
                )
                .into();
                self.history.record_snapshot(&before);
                self.sync_clap_plugins_to_engine(Some(ui_time));
                self.sync_sequence_to_engine();
                self.update_dirty_state();
                self.set_status(
                    format!("Loaded sample onto drum pad {}", pad + 1),
                    false,
                    ui_time,
                );
            }
            Err(err) => self.set_status(format!("Couldn't load the sample: {err}"), true, ui_time),
        }
    }

    fn apply_chain_request(&mut self, track_id: u64, request: ChainRequest, ui_time: f64) {
        match request {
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
                self.history.record_snapshot(&before);
                self.update_dirty_state();
                self.sync_clap_plugins_to_engine(Some(ui_time));
                self.sync_sequence_to_engine();
            }
            ChainRequest::RemoveEffect(index) => {
                // Capture live plug-in state before the chain mutates, so
                // undo restores the removed effect's settings too.
                self.snapshot_clap_states_into_project();
                let before = self.project.clone();
                let removed = index as u8;
                let remove_map = |s: u8| {
                    if s == removed + 1 {
                        None
                    } else if s > removed + 1 {
                        Some(s - 1)
                    } else {
                        Some(s)
                    }
                };
                if self
                    .project
                    .track(track_id)
                    .is_some_and(|track| index < track.clap_effects.len())
                {
                    self.project.remap_midi_param_slots(track_id, remove_map);
                }
                if let Some(track) = self.project.track_mut(track_id)
                    && index < track.clap_effects.len()
                {
                    track.clap_effects.remove(index);
                    track.remap_param_slots(remove_map);
                    track.remap_modulator_slots(remove_map);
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
                self.history.record_snapshot(&before);
                self.update_dirty_state();
                self.sync_clap_plugins_to_engine(Some(ui_time));
                self.sync_sequence_to_engine();
            }
            ChainRequest::MoveEffect(index, dir) => {
                self.snapshot_clap_states_into_project();
                let before = self.project.clone();
                let move_len = self
                    .project
                    .track(track_id)
                    .map_or(0, |track| track.clap_effects.len());
                let can_move_early = (dir < 0 && index > 0) || (dir > 0 && index + 1 < move_len);
                if can_move_early {
                    let a = index as u8 + 1;
                    let b = (index as i32 + dir) as u8 + 1;
                    self.project.remap_midi_param_slots(track_id, |s| {
                        Some(if s == a {
                            b
                        } else if s == b {
                            a
                        } else {
                            s
                        })
                    });
                }
                if let Some(track) = self.project.track_mut(track_id) {
                    let len = track.clap_effects.len();
                    let can_move = (dir < 0 && index > 0) || (dir > 0 && index + 1 < len);
                    if dir < 0 && index > 0 {
                        track.clap_effects.swap(index, index - 1);
                    } else if dir > 0 && index + 1 < len {
                        track.clap_effects.swap(index, index + 1);
                    }
                    if can_move {
                        // Automation slot s belongs to effect s-1 (0 = instrument).
                        let a = index as u8 + 1;
                        let b = (index as i32 + dir) as u8 + 1;
                        track.remap_param_slots(|s| {
                            Some(if s == a {
                                b
                            } else if s == b {
                                a
                            } else {
                                s
                            })
                        });
                        track.remap_modulator_slots(|s| {
                            Some(if s == a {
                                b
                            } else if s == b {
                                a
                            } else {
                                s
                            })
                        });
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
                self.history.record_snapshot(&before);
                self.update_dirty_state();
                self.sync_clap_plugins_to_engine(Some(ui_time));
                self.sync_sequence_to_engine();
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
                        bundle_path: plugin.path.to_string_lossy().into_owned(),
                        plugin_id: plugin.id,
                        plugin_name: plugin.name,
                        ..Default::default()
                    });
                }
                self.history.record_snapshot(&before);
                self.update_dirty_state();
                self.sync_clap_plugins_to_engine(Some(ui_time));
                self.sync_sequence_to_engine();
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
                self.commit_drum_pad_meta(track_id, pad, meta, ui_time);
            }
            ChainRequest::DrumPadClear(pad) => {
                self.commit_drum_pad_clear(track_id, pad, ui_time);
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
    use daw_plugins::dsp;
    let by_id = |id: u32, fallback: f64| {
        params
            .iter()
            .find(|p| p.id == id)
            .map_or(fallback, |p| p.value) as f32
    };
    let mut bands: Vec<(f64, f64, f64, f64, f64)> = Vec::new();
    if by_id(0, 0.0) >= 0.5 {
        bands.push(dsp::highpass_coeffs(
            by_id(1, 80.0),
            core::f32::consts::FRAC_1_SQRT_2,
            sample_rate,
        ));
    }
    bands.push(dsp::low_shelf_coeffs(
        by_id(2, 100.0),
        by_id(3, 0.0),
        core::f32::consts::FRAC_1_SQRT_2,
        sample_rate,
    ));
    bands.push(dsp::peaking_coeffs(
        by_id(4, 400.0),
        by_id(5, 0.0),
        by_id(6, 1.0),
        sample_rate,
    ));
    bands.push(dsp::peaking_coeffs(
        by_id(7, 2500.0),
        by_id(8, 0.0),
        by_id(9, 1.0),
        sample_rate,
    ));
    bands.push(dsp::high_shelf_coeffs(
        by_id(10, 8000.0),
        by_id(11, 0.0),
        core::f32::consts::FRAC_1_SQRT_2,
        sample_rate,
    ));
    if by_id(12, 0.0) >= 0.5 {
        bands.push(dsp::lowpass_coeffs(
            by_id(13, 16_000.0),
            core::f32::consts::FRAC_1_SQRT_2,
            sample_rate,
        ));
    }
    let w = 2.0 * core::f64::consts::PI * f64::from(freq_hz.max(1.0)) / f64::from(sample_rate);
    let (s1, c1) = (w.sin(), w.cos());
    let (s2, c2) = ((2.0 * w).sin(), (2.0 * w).cos());
    let mut total_db = f64::from(by_id(14, 0.0));
    for (b0, b1, b2, a1, a2) in bands {
        let num_re = b0 + b1 * c1 + b2 * c2;
        let num_im = -(b1 * s1 + b2 * s2);
        let den_re = 1.0 + a1 * c1 + a2 * c2;
        let den_im = -(a1 * s1 + a2 * s2);
        let mag = (num_re * num_re + num_im * num_im).sqrt()
            / (den_re * den_re + den_im * den_im).sqrt().max(1e-12);
        total_db += 20.0 * mag.log10();
    }
    total_db
}

/// Min/max peaks per bucket from a sampler state blob (finds the `ODS1`
/// payload): `sr u32, frames u32, interleaved f32 (L,R)`.
fn decode_sampler_peaks(blob: &[u8], buckets: usize) -> Vec<(f32, f32)> {
    let Some(pos) = blob.windows(4).position(|w| w == b"ODS1") else {
        return Vec::new();
    };
    let data = &blob[pos + 4..];
    if data.len() < 8 {
        return Vec::new();
    }
    let frames = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
    let pcm = &data[8..];
    let usable = frames.min(pcm.len() / 8);
    if usable == 0 {
        return Vec::new();
    }
    let read = |frame: usize| -> (f32, f32) {
        let off = frame * 8;
        (
            f32::from_le_bytes([pcm[off], pcm[off + 1], pcm[off + 2], pcm[off + 3]]),
            f32::from_le_bytes([pcm[off + 4], pcm[off + 5], pcm[off + 6], pcm[off + 7]]),
        )
    };
    let mut out = Vec::with_capacity(buckets);
    for i in 0..buckets {
        let from = usable * i / buckets;
        let to = (usable * (i + 1) / buckets).max(from + 1).min(usable);
        let (mut lo, mut hi) = (f32::INFINITY, f32::NEG_INFINITY);
        for frame in from..to {
            let (l, _) = read(frame);
            lo = lo.min(l);
            hi = hi.max(l);
        }
        out.push((lo.clamp(-1.0, 1.0), hi.clamp(-1.0, 1.0)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(app.history.undo_len(), 1, "keyboard edit is undoable");
        let restored = app.history.undo(&app.project).unwrap();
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
        app.auto_session = Some(crate::auto_write::AutoWriteSession {
            track_id,
            kind: crate::auto_write::AutoLaneKind::Param {
                slot: 1,
                param_id: 5,
                min: 0.0,
                max: 24.0,
                stepped: false,
                name: "Makeup".to_owned(),
            },
            start_tick: 0,
            last_write_tick: 0,
            last_value: 0.0,
            last_call: 0.0,
            before: app.project.clone(),
        });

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
        app.auto_session = None;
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
}
