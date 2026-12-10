//! CLAP plug-in lifecycle: mounting the project's plug-ins on the engine, servicing
//! their main-thread requests, saving their state into the project, and retiring
//! instances the engine hands back.

use std::collections::HashMap;
use std::path::Path;

use daw_engine::MAX_BLOCK_FRAMES;
use daw_engine::clap_host::{
    ClapPluginGarbage, ClapPluginRole, ClapTrackCommand, LoadedClapPlugin,
};

use crate::{ClapSlot, DawApp, MountedClapRecord};

impl DawApp {
    pub(crate) fn drain_clap_garbage(&mut self) {
        let mut retired = Vec::new();
        if let Some(ch) = &mut self.channels {
            while ch.monitor_garbage_rx.pop().is_ok() {}
            while let Ok(ClapPluginGarbage::Node(node)) = ch.clap_garbage_rx.pop() {
                retired.push(node);
            }
        }
        for node in retired {
            self.retired_garbage_count += 1;
            let id = node.instance_id();
            let restarting = self.clap.restarting.remove(&id);
            if let Some(mut instance) = self.clap.instances.remove(&id) {
                instance.deactivate_node(node);
                if let Some(slot) = restarting
                    && self
                        .clap
                        .mounted
                        .get(&slot)
                        .is_some_and(|record| record.instance_id == id)
                {
                    self.clap.inactive.push((slot, instance));
                    continue;
                }
            }
            self.clap.mounted.retain(|_, rec| rec.instance_id != id);
        }
    }

    /// Detaches every mounted plug-in while the stream still runs and waits (bounded) for
    /// the engine to hand the nodes back, so each one is stopped and deactivated through
    /// [`LoadedClapPlugin::deactivate_node`] instead of being torn down inside the engine
    /// when the audio host drops. Plug-ins that do not come back in time (a stalled
    /// device) fall back to the old drop path.
    pub(crate) fn retire_all_clap_nodes(&mut self, timeout: std::time::Duration) {
        if self.audio_host.is_none() {
            return;
        }
        let Some(ch) = &mut self.channels else {
            return;
        };
        // Returned nodes should retire, not wait in `inactive` for a restart.
        self.clap.restarting.clear();
        let slots: Vec<ClapSlot> = self.clap.mounted.keys().copied().collect();
        for (track_id, role) in slots {
            ch.clap_cmd_tx.send(ClapTrackCommand::SetNode {
                track_id,
                role,
                node: None,
            });
        }
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if let Some(ch) = &mut self.channels {
                ch.clap_cmd_tx.flush();
            }
            self.drain_clap_garbage();
            if self.clap.instances.is_empty() || std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    pub(crate) fn service_clap_instances(&mut self) {
        let (Some(host), Some(ch)) = (&self.audio_host, &mut self.channels) else {
            return;
        };
        let mut state_dirty = false;
        for loaded in self.clap.instances.values_mut() {
            loaded.poll_main_thread();
            loaded.poll_editor();
            if loaded.take_params_rescan() {
                self.clap.param_cache = None;
                self.device_chain.param_cache.clear();
            }
            state_dirty |= loaded.take_state_dirty();
        }
        for (&(track_id, role), rec) in &self.clap.mounted {
            if ch.clap_cmd_tx.slots() == 0 {
                break;
            }
            if !self.clap.restarting.contains_key(&rec.instance_id)
                && self
                    .clap
                    .instances
                    .get(&rec.instance_id)
                    .is_some_and(|loaded| loaded.take_restart_requested())
            {
                ch.clap_cmd_tx
                    .push(ClapTrackCommand::SetNode {
                        track_id,
                        role,
                        node: None,
                    })
                    .expect("reserved a command slot for the restart");
                self.clap
                    .restarting
                    .insert(rec.instance_id, (track_id, role));
            }
        }

        let mut remaining = Vec::new();
        for (slot, mut loaded) in std::mem::take(&mut self.clap.inactive) {
            let Some(record) = self.clap.mounted.get_mut(&slot) else {
                continue;
            };
            if record.instance_id != loaded.instance_id() {
                continue;
            }
            // Effects need a second slot to re-send their sidechain route.
            let needed = if matches!(slot.1, ClapPluginRole::Effect(_)) {
                2
            } else {
                1
            };
            if ch.clap_cmd_tx.slots() < needed {
                remaining.push((slot, loaded));
                continue;
            }
            match loaded.reactivate(host.sample_rate, MAX_BLOCK_FRAMES) {
                Ok(mut node) => {
                    node.set_bypassed(record.config.bypassed);
                    let id = loaded.instance_id();
                    ch.clap_cmd_tx
                        .push(ClapTrackCommand::SetNode {
                            track_id: slot.0,
                            role: slot.1,
                            node: Some(node),
                        })
                        .expect("reserved a command slot for the reactivated plug-in");
                    if matches!(slot.1, ClapPluginRole::Effect(_)) {
                        ch.clap_cmd_tx
                            .push(ClapTrackCommand::SetSidechain {
                                track_id: slot.0,
                                role: slot.1,
                                source_track_id: record.config.sidechain_track_id,
                            })
                            .expect("reserved a command slot for the sidechain route");
                    }
                    record.instance_id = id;
                    self.clap.instances.insert(id, loaded);
                }
                Err(err) => {
                    self.clap.error =
                        Some(format!("Could not restart {}: {err}", loaded.plugin_name));
                    self.clap.mounted.remove(&slot);
                }
            }
        }
        self.clap.inactive = remaining;
        if state_dirty {
            self.snapshot_clap_states_into_project();
            self.update_dirty_state();
        }
    }

    /// Removes one insert effect, remapping parameter-automation slots.
    /// Callers snapshot live CLAP state first (see `main.rs` handling).
    pub(crate) fn apply_fx_remove(&mut self, track_id: u64, fx_idx: usize) -> bool {
        if !self
            .project
            .track(track_id)
            .is_some_and(|track| !track.is_frozen() && fx_idx < track.clap_effects.len())
        {
            return false;
        }
        let removed = fx_idx as u8;
        let map = |s: u8| {
            if s == removed + 1 {
                None
            } else if s > removed + 1 {
                Some(s - 1)
            } else {
                Some(s)
            }
        };
        self.project.remap_midi_param_slots(track_id, map);
        let Some(track) = self.project.track_mut(track_id) else {
            return false;
        };
        track.clap_effects.remove(fx_idx);
        track.remap_param_slots(map);
        track.remap_modulator_slots(map);
        true
    }

    /// Moves or copies an insert between slots/tracks. Cross-track moves
    /// verify destination capacity BEFORE removing from the source, so a
    /// full destination can never swallow the insert.
    pub(crate) fn apply_fx_drop(
        &mut self,
        src_track: u64,
        src_idx: usize,
        dst_track: u64,
        dst_idx: usize,
        clone: bool,
    ) -> bool {
        // Frozen source/destination tracks reject chain edits outright.
        if self.project.track(src_track).is_some_and(|t| t.is_frozen())
            || self.project.track(dst_track).is_some_and(|t| t.is_frozen())
        {
            return false;
        }
        let Some(mut cfg) = self
            .project
            .track(src_track)
            .and_then(|t| t.clap_effects.get(src_idx).cloned())
        else {
            return false;
        };
        // An effect cannot sidechain from its own destination track.
        if cfg.sidechain_track_id == Some(dst_track) {
            cfg.sidechain_track_id = None;
        }
        if clone {
            let Some(dst_len) = self.project.track(dst_track).map(|t| t.clap_effects.len()) else {
                return false;
            };
            if dst_len >= daw_core::MAX_TRACK_EFFECTS {
                return false;
            }
            let at = dst_idx.min(dst_len);
            let inserted = at as u8;
            let map = |s: u8| Some(if s > inserted { s + 1 } else { s });
            self.project.remap_midi_param_slots(dst_track, map);
            let Some(track) = self.project.track_mut(dst_track) else {
                return false;
            };
            track.clap_effects.insert(at, cfg);
            track.remap_param_slots(map);
            track.remap_modulator_slots(map);
            return true;
        }
        if src_track == dst_track {
            let Some(len) = self.project.track(dst_track).map(|t| t.clap_effects.len()) else {
                return false;
            };
            let to = dst_idx.min(len.saturating_sub(1));
            if to == src_idx {
                return false;
            }
            let (a, b) = (src_idx as u8 + 1, to as u8 + 1);
            let map = |s: u8| {
                Some(if s == a {
                    b
                } else if a < b && s > a && s <= b {
                    s - 1
                } else if b < a && s >= b && s < a {
                    s + 1
                } else {
                    s
                })
            };
            self.project.remap_midi_param_slots(dst_track, map);
            let Some(track) = self.project.track_mut(dst_track) else {
                return false;
            };
            let item = track.clap_effects.remove(src_idx);
            track.clap_effects.insert(to, item);
            track.remap_param_slots(map);
            track.remap_modulator_slots(map);
            return true;
        }
        // Cross-track move: capacity first, then source removal.
        let dst_ok = self
            .project
            .track(dst_track)
            .is_some_and(|t| t.clap_effects.len() < daw_core::MAX_TRACK_EFFECTS);
        if !dst_ok {
            return false;
        }
        let src_removed = self.apply_fx_remove(src_track, src_idx);
        if !src_removed {
            return false;
        }
        let Some(dst_len) = self.project.track(dst_track).map(|t| t.clap_effects.len()) else {
            return false;
        };
        let at = dst_idx.min(dst_len);
        let inserted = at as u8;
        let map = |s: u8| Some(if s > inserted { s + 1 } else { s });
        self.project.remap_midi_param_slots(dst_track, map);
        let Some(track) = self.project.track_mut(dst_track) else {
            return false;
        };
        track.clap_effects.insert(at, cfg);
        track.remap_param_slots(map);
        track.remap_modulator_slots(map);
        true
    }

    pub(crate) fn snapshot_clap_states_into_project(&mut self) {
        // Read every slot first and write back only the blobs that changed, so tracks
        // still shared with undo snapshots are not copied for nothing.
        let mut changes = Vec::new();
        for (track_index, track) in self.project.tracks.iter().enumerate() {
            if track.is_frozen() {
                continue;
            }
            let effects = track
                .clap_effects
                .iter()
                .enumerate()
                .map(|(index, cfg)| (ClapPluginRole::Effect(index as u8), cfg));
            for (role, cfg) in track
                .clap_instrument
                .as_ref()
                .map(|cfg| (ClapPluginRole::Instrument, cfg))
                .into_iter()
                .chain(effects)
            {
                if let Some(rec) = self.clap.mounted.get_mut(&(track.id, role))
                    && rec.config.bundle_path == cfg.bundle_path
                    && rec.config.plugin_id == cfg.plugin_id
                    && rec.config.state_blob == cfg.state_blob
                    && let Some(loaded) = self.clap.instances.get_mut(&rec.instance_id)
                    && let Ok(blob) = loaded.save_state()
                    && cfg.state_blob.as_ref() != blob.as_slice()
                {
                    rec.config.state_blob = blob.into();
                    changes.push((track_index, role, rec.config.state_blob.clone()));
                }
            }
        }
        for (track_index, role, blob) in changes {
            let track = &mut self.project.tracks[track_index];
            let cfg = match role {
                ClapPluginRole::Instrument => track.clap_instrument.as_mut(),
                ClapPluginRole::Effect(index) => track.clap_effects.get_mut(usize::from(index)),
            };
            if let Some(cfg) = cfg {
                cfg.state_blob = blob;
            }
        }
        // Master-bus inserts snapshot into master_effects the same way.
        let mut master_changes = Vec::new();
        for (index, cfg) in self.project.master_effects.iter().enumerate() {
            let role = ClapPluginRole::Effect(index as u8);
            if let Some(rec) = self.clap.mounted.get_mut(&(daw_core::MASTER_BUS_ID, role))
                && rec.config.bundle_path == cfg.bundle_path
                && rec.config.plugin_id == cfg.plugin_id
                && rec.config.state_blob == cfg.state_blob
                && let Some(loaded) = self.clap.instances.get_mut(&rec.instance_id)
                && let Ok(blob) = loaded.save_state()
                && cfg.state_blob.as_ref() != blob.as_slice()
            {
                rec.config.state_blob = blob.into();
                master_changes.push((index, rec.config.state_blob.clone()));
            }
        }
        for (index, blob) in master_changes {
            if let Some(cfg) = self.project.master_effects.get_mut(index) {
                cfg.state_blob = blob;
            }
        }
    }

    pub(crate) fn sync_clap_plugins_to_engine(&mut self, ui_time: Option<f64>) {
        self.drain_clap_garbage();
        self.clap.sync_pending = false;
        let (Some(host), Some(ch)) = (&self.audio_host, &mut self.channels) else {
            return;
        };

        let mut desired = HashMap::new();
        for track in self
            .project
            .tracks
            .iter()
            .filter(|track| !track.is_frozen())
        {
            if let Some(cfg) = &track.clap_instrument {
                desired.insert((track.id, ClapPluginRole::Instrument), cfg);
            }
            for (index, cfg) in track
                .clap_effects
                .iter()
                .take(daw_core::MAX_TRACK_EFFECTS)
                .enumerate()
            {
                desired.insert((track.id, ClapPluginRole::Effect(index as u8)), cfg);
            }
        }
        for (index, cfg) in self
            .project
            .master_effects
            .iter()
            .take(daw_core::MAX_TRACK_EFFECTS)
            .enumerate()
        {
            desired.insert(
                (daw_core::MASTER_BUS_ID, ClapPluginRole::Effect(index as u8)),
                cfg,
            );
        }

        // Each desired slot can need a SetNode reload plus a sidechain
        // route; each mounted slot can need a bypass command. Reserve for
        // the worst case. The audio thread only frees slots.
        if ch.clap_cmd_tx.slots() < self.clap.mounted.len() + desired.len() * 2 {
            self.clap.sync_pending = true;
            return;
        }
        let mut send = |cmd| {
            ch.clap_cmd_tx
                .push(cmd)
                .expect("reserved space for CLAP sync")
        };

        self.clap.mounted.retain(|&(track_id, role), _| {
            if desired.contains_key(&(track_id, role)) {
                return true;
            }
            send(ClapTrackCommand::SetNode {
                track_id,
                role,
                node: None,
            });
            false
        });

        let mut first_err: Option<String> = None;
        let mut state_loaded = false;
        for ((track_id, role), cfg) in desired {
            let key = (track_id, role);
            if let Some(rec) = self.clap.mounted.get_mut(&key)
                && rec.config.bundle_path == cfg.bundle_path
                && rec.config.plugin_id == cfg.plugin_id
                && (rec.config.state_blob == cfg.state_blob || {
                    if cfg.state_blob.is_empty() && !rec.config.state_blob.is_empty() {
                        // Undo restored "no state" (e.g. a sampler back to
                        // no sample): a clean reload below drops any stale
                        // extra the mounted instance still holds.
                        false
                    } else {
                        let target = if cfg.state_blob.is_empty() {
                            rec.initial_state.clone()
                        } else {
                            Some(cfg.state_blob.clone())
                        };
                        let loaded = target.is_some_and(|blob| {
                            self.clap
                                .instances
                                .get_mut(&rec.instance_id)
                                .is_some_and(|instance| instance.load_state(&blob).is_ok())
                        });
                        // Parameter values changed under the editor; re-read them.
                        state_loaded |= loaded;
                        loaded
                    }
                })
            {
                rec.config.state_blob = cfg.state_blob.clone();
                // Keep the mounted record's sidechain routing in sync too —
                // the send loop below routes from rec.config, so live edits
                // to the sidechain source otherwise never reach the engine.
                rec.config.sidechain_track_id = cfg.sidechain_track_id;
                if rec.config.bypassed != cfg.bypassed {
                    send(ClapTrackCommand::SetBypassed {
                        track_id,
                        role,
                        bypassed: cfg.bypassed,
                    });
                    rec.config.bypassed = cfg.bypassed;
                }
                continue;
            }

            let state_opt = (!cfg.state_blob.is_empty()).then_some(cfg.state_blob.as_ref());
            match LoadedClapPlugin::load_from_path(
                Path::new(&cfg.bundle_path),
                &cfg.plugin_id,
                &cfg.plugin_name,
                role,
                host.sample_rate,
                MAX_BLOCK_FRAMES,
                state_opt,
            ) {
                Ok((mut loaded, mut node)) => {
                    node.set_bypassed(cfg.bypassed);
                    let instance_id = loaded.instance_id();
                    let initial_state = loaded.save_state().ok().map(Into::into);
                    send(ClapTrackCommand::SetNode {
                        track_id,
                        role,
                        node: Some(node),
                    });
                    self.clap.instances.insert(instance_id, loaded);
                    self.clap.mounted.insert(
                        key,
                        MountedClapRecord {
                            instance_id,
                            config: cfg.clone(),
                            initial_state,
                        },
                    );
                }
                Err(err) => {
                    first_err
                        .get_or_insert_with(|| format!("Could not load {}: {err}", cfg.plugin_id));
                    if self.clap.mounted.remove(&key).is_some() {
                        send(ClapTrackCommand::SetNode {
                            track_id,
                            role,
                            node: None,
                        });
                    }
                }
            }
        }

        // Route sidechain sources for every mounted effect (idempotent).
        for (&(track_id, role), rec) in &self.clap.mounted {
            if matches!(role, ClapPluginRole::Effect(_)) {
                send(ClapTrackCommand::SetSidechain {
                    track_id,
                    role,
                    source_track_id: rec.config.sidechain_track_id,
                });
            }
        }

        if state_loaded {
            self.clap.param_cache = None;
            self.device_chain.param_cache.clear();
        }
        if let Some(err) = first_err {
            self.clap.error = Some(err.clone());
            if let Some(t) = ui_time {
                self.set_status(err, true, t);
            }
        } else {
            self.clap.error = None;
        }
    }
}
