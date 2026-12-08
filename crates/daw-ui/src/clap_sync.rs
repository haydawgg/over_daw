//! CLAP plug-in lifecycle: mounting the project's plug-ins on the engine, servicing
//! their main-thread requests, saving their state into the project, and retiring
//! instances the engine hands back.

use std::collections::HashMap;
use std::path::Path;

use daw_engine::MAX_BLOCK_FRAMES;
use daw_engine::clap_host::{
    ClapPluginGarbage, ClapPluginRole, ClapTrackCommand, LoadedClapPlugin,
};

use crate::{DawApp, MountedClapRecord};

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
            if ch.clap_cmd_tx.slots() == 0 {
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
