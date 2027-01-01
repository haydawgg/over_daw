//! CLAP plug-in lifecycle: mounting the project's plug-ins on the engine, servicing
//! their main-thread requests, saving their state into the project, and retiring
//! instances the engine hands back.

use std::collections::HashMap;
use std::path::Path;

use daw_engine::MAX_BLOCK_FRAMES;
use daw_engine::clap_host::{
    ClapPluginGarbage, ClapPluginRole, ClapTrackCommand, LoadedClapPlugin,
};

use crate::clap_ui::Retimed;
use crate::{ClapSlot, DawApp, MountedClapRecord};

impl DawApp {
    pub(crate) fn drain_clap_garbage(&mut self) {
        let mut retired = Vec::new();
        if let Some(ch) = &mut self.audio.engine {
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
        if self.audio.host.is_none() {
            return;
        }
        let Some(ch) = &mut self.audio.engine else {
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
            if let Some(ch) = &mut self.audio.engine {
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
        let Some(sample_rate) = self.audio.host.as_ref().map(|host| host.sample_rate) else {
            return;
        };
        self.service_clap_instances_at_rate_with(
            sample_rate,
            &mut daw_engine::clap_host::ClapAudioNode::isolate,
        );
    }

    pub(crate) fn service_clap_instances_at_rate_with(
        &mut self,
        sample_rate: u32,
        isolate_fn: &mut impl FnMut(
            &mut daw_engine::clap_host::ClapAudioNode,
            &Path,
            u32,
            Option<Vec<u8>>,
        ) -> Result<(), String>,
    ) {
        let Some(ch) = &mut self.audio.engine else {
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
            state_dirty |= loaded.poll_dirty();
        }
        for (&(track_id, role), rec) in &self.clap.mounted {
            if ch.clap_cmd_tx.slots() == 0 {
                break;
            }
            // A shadow restart must never replace an isolated child with
            // an in-process audio node. Isolated slots restart by remount.
            if !rec.config.isolated
                && !self.clap.restarting.contains_key(&rec.instance_id)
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
        let mut restart_error: Option<String> = None;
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
            let bypassed = record.config.bypassed;
            let isolated = record.config.isolated;
            let bundle_path = record.config.bundle_path.clone();
            let plugin_id = record.config.plugin_id.clone();
            let plugin_name = record.config.plugin_name.clone();
            let sidechain_track_id = record.config.sidechain_track_id;
            match loaded.reactivate(sample_rate, MAX_BLOCK_FRAMES) {
                Ok(mut node) => {
                    node.set_bypassed(bypassed);
                    if isolated {
                        let child_state = loaded.save_state().ok();
                        if let Err(msg) = isolate_node_with(
                            &mut node,
                            &bundle_path,
                            &plugin_name,
                            sample_rate,
                            child_state,
                            isolate_fn,
                        ) {
                            // Fail closed just like initial mount: never drop an
                            // isolated plug-in back onto the audio thread.
                            loaded.deactivate_node(node);
                            self.clap
                                .failed_mounts
                                .insert(slot, (bundle_path, plugin_id));
                            let msg = format!("{msg}; plug-in not mounted");
                            self.clap.error = Some(msg.clone());
                            restart_error.get_or_insert(msg);
                            self.clap.mounted.remove(&slot);
                            continue;
                        }
                    }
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
                                source_track_id: sidechain_track_id,
                            })
                            .expect("reserved a command slot for the sidechain route");
                    }
                    record.instance_id = id;
                    self.clap.instances.insert(id, loaded);
                }
                Err(err) => {
                    let msg = format!("Could not restart {}: {err}", loaded.plugin_name);
                    self.clap.error = Some(msg.clone());
                    restart_error.get_or_insert(msg);
                    self.clap.mounted.remove(&slot);
                }
            }
        }
        self.clap.inactive = remaining;
        if let Some(err) = restart_error {
            self.set_status(err, true, self.last_ui_time);
        }
        self.reload_retimed_plugins();
        // Some native editors change parameters without mark_dirty. The
        // normal snapshot path skips children with unacknowledged edits.
        if self.last_ui_time - self.clap.last_editor_capture >= 5.0
            && self.clap.instances.values().any(|p| p.editor_open())
        {
            self.clap.last_editor_capture = self.last_ui_time;
            state_dirty = true;
        }
        if state_dirty {
            let failures = self.snapshot_clap_states_into_project();
            if !self.poll_snapshot_failed(&failures) {
                self.update_dirty_state();
            }
        }
    }

    /// Some out-of-process plug-ins can't be reactivated in place. When one
    /// announces a new latency or asks for a restart, capture its state and
    /// remount the slot, so delay compensation follows the plug-in.
    ///
    /// A reload starts the plug-in from scratch, so one that announces its
    /// latency only once it runs asks again right after. Reloading it from
    /// the state it was just reloaded with can't end any differently: stop
    /// there, and space out the others.
    fn reload_retimed_plugins(&mut self) {
        let now = self.last_ui_time;
        let mut retimed = Vec::new();
        for (&slot, rec) in &self.clap.mounted {
            let Some(loaded) = self.clap.instances.get_mut(&rec.instance_id) else {
                continue;
            };
            let asked = loaded.take_reload_requested();
            let last = self
                .clap
                .retimed
                .get_mut(&slot)
                .filter(|last| last.plugin_id == rec.config.plugin_id);
            let Some(last) = last else {
                if asked {
                    retimed.push(slot);
                }
                continue;
            };
            if std::mem::take(&mut last.reopen_editor) {
                // The window it had before the reload. One that won't open
                // again leaves the generic controls.
                let _ = loaded.open_editor(&rec.config.plugin_name);
            }
            last.waiting |= asked;
            if last.waiting && now - last.at >= last.wait_secs() {
                last.waiting = false;
                retimed.push(slot);
            }
        }
        if retimed.is_empty() {
            return;
        }
        let tracks: Vec<u64> = retimed.iter().map(|&(track_id, _)| track_id).collect();
        // A failed capture still reloads from the last captured state, the
        // same as a crash reload: the old latency would misalign the mix.
        let _ = self.capture_track_states(&tracks);
        let mut stuck = None;
        retimed.retain(|slot| {
            let Some(rec) = self.clap.mounted.get(slot) else {
                return false;
            };
            let reloads = match self.clap.retimed.get(slot) {
                Some(last)
                    if last.plugin_id == rec.config.plugin_id
                        && now - last.at < Retimed::CALM_SECS =>
                {
                    if last.state == rec.config.state_blob {
                        stuck = Some(rec.config.plugin_name.clone());
                        return false;
                    }
                    last.reloads + 1
                }
                _ => 1,
            };
            let reopen_editor = self
                .clap
                .instances
                .get(&rec.instance_id)
                .is_some_and(LoadedClapPlugin::editor_open);
            self.clap.retimed.insert(
                *slot,
                Retimed {
                    plugin_id: rec.config.plugin_id.clone(),
                    state: rec.config.state_blob.clone(),
                    at: now,
                    reloads,
                    reopen_editor,
                    waiting: false,
                },
            );
            true
        });
        if let Some(name) = stuck {
            self.set_status(
                format!("{name} changes its delay each time it starts, so it may play out of time"),
                true,
                now,
            );
        }
        if retimed.is_empty() {
            return;
        }
        let Some(ch) = &mut self.audio.engine else {
            return;
        };
        for (track_id, role) in retimed {
            ch.clap_cmd_tx.send(ClapTrackCommand::SetNode {
                track_id,
                role,
                node: None,
            });
            self.clap.mounted.remove(&(track_id, role));
        }
        self.clap.param_cache = None;
        self.sync_clap_plugins_to_engine(Some(self.last_ui_time));
    }

    /// Handles failures from the background (poll-driven) CLAP snapshot.
    /// A plug-in whose `state.save` keeps failing stays dirty and retries
    /// every frame; dropping the failures and recomputing dirty state
    /// would compare the project's stale blob with the saved project and
    /// wrongly clear the dirty flag (and recovery), losing the edits on
    /// close/crash with no warning. Surface the error and keep the
    /// project dirty instead. Returns whether the snapshot failed, in
    /// which case the caller must skip the dirty recompute.
    pub(crate) fn poll_snapshot_failed(&mut self, failures: &[ClapStateSaveFailure]) -> bool {
        let Some(message) = snapshot_abort_message(failures) else {
            return false;
        };
        if self.clap.error.as_deref() != Some(message.as_str()) {
            self.clap.error = Some(message.clone());
            self.set_status(message, true, self.last_ui_time);
        }
        self.edits.mark_unsaved();
        true
    }

    /// The floating editor is drawn by position. Carry its instance
    /// identity through each structural edit instead of retargeting knobs
    /// to the next plug-in at that position.
    pub(crate) fn editing_insert(&self) -> Option<(u64, u64)> {
        let (track_id, ClapPluginRole::Effect(index)) = self.clap.editor_slot? else {
            return None;
        };
        let chain = if track_id == daw_core::MASTER_BUS_ID {
            &self.project.master_effects
        } else {
            &self.project.track(track_id)?.clap_effects
        };
        Some((track_id, chain.get(usize::from(index))?.uid))
    }

    pub(crate) fn restore_insert_editor(&mut self, editor: Option<(u64, u64)>) {
        let Some((track_id, uid)) = editor else {
            return;
        };
        let chain = if track_id == daw_core::MASTER_BUS_ID {
            Some(&self.project.master_effects)
        } else {
            self.project.track(track_id).map(|t| &t.clap_effects)
        };
        self.clap.editor_slot = chain
            .and_then(|chain| chain.iter().position(|cfg| cfg.uid == uid && uid != 0))
            .map(|idx| (track_id, ClapPluginRole::Effect(idx as u8)));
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
        let editor = self.editing_insert();
        let Some(track) = self.project.track_mut(track_id) else {
            return false;
        };
        track.clap_effects.remove(fx_idx);
        // Lanes, modulator targets and MIDI mappings follow their plug-in
        // by uid; the removed insert's references are dropped.
        self.project.normalize_plugin_refs();
        self.restore_insert_editor(editor);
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
        // Bind legacy slot-only references before changing either chain.
        self.project.normalize_plugin_refs();
        let mut editor = self.editing_insert();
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
        if src_track == dst_track && !clone {
            let Some(len) = self.project.track(dst_track).map(|t| t.clap_effects.len()) else {
                return false;
            };
            let to = dst_idx.min(len.saturating_sub(1));
            if to == src_idx {
                return false;
            }
            let Some(track) = self.project.track_mut(dst_track) else {
                return false;
            };
            // A reorder keeps the instance's identity, so its references
            // follow it to the new position.
            let item = track.clap_effects.remove(src_idx);
            track.clap_effects.insert(to, item);
            self.project.normalize_plugin_refs();
            self.restore_insert_editor(editor);
            return true;
        }
        let Some(dst_len) = self.project.track(dst_track).map(|t| t.clap_effects.len()) else {
            return false;
        };
        if dst_len >= daw_core::MAX_TRACK_EFFECTS {
            return false;
        }
        let mut lanes = Vec::new();
        if clone {
            // Copies never steal a source instance's editor or its controls.
            cfg.uid = 0;
        } else {
            let src = self.project.track(src_track).unwrap();
            let dst = self.project.track(dst_track).unwrap();
            // Modulators belong to their track and may also drive other
            // inserts. Refuse rather than deleting or splitting those links.
            let local_control = src
                .modulators
                .iter()
                .flat_map(|m| &m.targets)
                .any(|target| target.plugin_uid == cfg.uid);
            if local_control {
                self.set_status("This insert has track modulation. Alt-drag to copy it, or unlink its modulation before moving.",true,self.last_ui_time);
                return false;
            }
            let lane_count = src
                .param_automation
                .iter()
                .filter(|lane| lane.plugin_uid == cfg.uid)
                .count();
            if dst.param_automation.len() + lane_count > daw_core::MAX_PARAM_LANES
                || dst
                    .clap_instrument
                    .iter()
                    .chain(&dst.clap_effects)
                    .any(|other| other.uid == cfg.uid)
            {
                self.set_status("Cannot preserve this insert's controls on the destination. Alt-drag to copy instead.",true,self.last_ui_time);
                return false;
            }
            let src = self.project.track_mut(src_track).unwrap();
            src.clap_effects.remove(src_idx);
            src.param_automation.retain(|lane| {
                if lane.plugin_uid == cfg.uid {
                    lanes.push(lane.clone());
                    false
                } else {
                    true
                }
            });
            for mapping in &mut self.project.midi_mappings {
                if let daw_core::MidiLearnTarget::ClapParam {
                    track_id,
                    plugin_uid,
                    ..
                } = &mut mapping.target
                    && *track_id == src_track
                    && *plugin_uid == cfg.uid
                {
                    *track_id = dst_track;
                }
            }
            if editor == Some((src_track, cfg.uid)) {
                editor = Some((dst_track, cfg.uid));
            }
        }
        let track = self.project.track_mut(dst_track).unwrap();
        let at = dst_idx.min(track.clap_effects.len());
        track.clap_effects.insert(at, cfg);
        track.param_automation.extend(lanes);
        self.project.normalize_plugin_refs();
        self.restore_insert_editor(editor);
        true
    }

    /// Folds the live state of every plug-in whose state may have changed
    /// (see `LoadedClapPlugin::save_state_if_dirty`) into the project. Cheap
    /// when nothing changed: no `save_state` call, no blob copy.
    pub(crate) fn snapshot_clap_states_into_project(&mut self) -> Vec<ClapStateSaveFailure> {
        self.snapshot_clap_states(false, None)
    }

    /// Like [`Self::snapshot_clap_states_into_project`] but saves every
    /// mounted plug-in, for durable writes (save, recovery, export, render)
    /// that must not trust plug-ins to report `mark_dirty`.
    pub(crate) fn snapshot_all_clap_states_into_project(&mut self) -> Vec<ClapStateSaveFailure> {
        self.snapshot_clap_states(true, None)
    }

    /// Plug-ins whose helper process ended while they were in use.
    pub(crate) fn exited_plugins(&self) -> Vec<String> {
        self.clap
            .mounted
            .values()
            .filter(|rec| {
                let instance = self.clap.instances.get(&rec.instance_id);
                instance.is_some_and(daw_engine::clap_host::LoadedClapPlugin::child_exited)
            })
            .map(|rec| rec.config.plugin_id.clone())
            .collect()
    }

    /// Capture every participating slot, including plug-ins that never signal dirty.
    /// Track renders and copies bypass the master and unrelated tracks.
    pub(crate) fn capture_track_states(&mut self, ids: &[u64]) -> bool {
        let failures = self.snapshot_clap_states(true, Some(ids));
        !self.poll_snapshot_failed(&failures)
    }

    fn snapshot_clap_states(
        &mut self,
        force: bool,
        tracks: Option<&[u64]>,
    ) -> Vec<ClapStateSaveFailure> {
        let mut failures = Vec::new();
        self.clap
            .pending_param_state
            .retain(|id, _| self.clap.instances.contains_key(id));
        let queued = self
            .audio
            .engine
            .as_ref()
            .is_some_and(|engine| engine.clap_cmd_tx.pending_count() > 0);
        // Read every slot first and write back only the blobs that changed, so tracks
        // still shared with undo snapshots are not copied for nothing.
        let mut changes = Vec::new();
        for (track_index, track) in self.project.tracks.iter().enumerate() {
            if track.is_frozen() || tracks.is_some_and(|ids| !ids.contains(&track.id)) {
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
                let Some(rec) = self.clap.mounted.get_mut(&(track.id, role)) else {
                    continue;
                };
                if !same_device(&rec.config, cfg) || rec.config.state_blob != cfg.state_blob {
                    continue;
                }
                let Some(loaded) = self.clap.instances.get_mut(&rec.instance_id) else {
                    // A mounted instance may be between deactivation and
                    // restart. Its current sound cannot be captured yet.
                    if force {
                        failures.push(ClapStateSaveFailure {
                            plugin_id: cfg.plugin_id.clone(),
                            error: "plug-in unavailable during state capture".to_owned(),
                        });
                    }
                    continue;
                };
                let Some(blob) = capture_instance(
                    loaded,
                    rec,
                    &mut self.clap.pending_param_state,
                    queued,
                    force,
                    &mut failures,
                    || match role {
                        ClapPluginRole::Instrument => format!("{} instrument", track.name),
                        ClapPluginRole::Effect(index) => {
                            format!("{} insert {}", track.name, usize::from(index) + 1)
                        }
                    },
                ) else {
                    continue;
                };
                if cfg.state_blob.as_ref() != blob.as_slice() {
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
        if tracks.is_some() {
            return failures;
        }
        // Master-bus inserts snapshot into master_effects the same way.
        let mut master_changes = Vec::new();
        for (index, cfg) in self.project.master_effects.iter().enumerate() {
            let role = ClapPluginRole::Effect(index as u8);
            let Some(rec) = self.clap.mounted.get_mut(&(daw_core::MASTER_BUS_ID, role)) else {
                continue;
            };
            if !same_device(&rec.config, cfg) || rec.config.state_blob != cfg.state_blob {
                continue;
            }
            let Some(loaded) = self.clap.instances.get_mut(&rec.instance_id) else {
                if force {
                    failures.push(ClapStateSaveFailure {
                        plugin_id: cfg.plugin_id.clone(),
                        error: "master plug-in unavailable during state capture".to_owned(),
                    });
                }
                continue;
            };
            let Some(blob) = capture_instance(
                loaded,
                rec,
                &mut self.clap.pending_param_state,
                queued,
                force,
                &mut failures,
                || format!("Master insert {}", index + 1),
            ) else {
                continue;
            };
            if cfg.state_blob.as_ref() != blob.as_slice() {
                rec.config.state_blob = blob.into();
                master_changes.push((index, rec.config.state_blob.clone()));
            }
        }
        for (index, blob) in master_changes {
            if let Some(cfg) = self.project.master_effects.get_mut(index) {
                cfg.state_blob = blob;
            }
        }
        failures
    }

    /// Collects finished plug-in safety checks; re-syncs so passed
    /// plug-ins mount and failed ones report. Called once per frame.
    pub(crate) fn poll_plugin_probes(&mut self, ui_time: f64) {
        let (finished, failures) = self.clap.probes.poll();
        if finished > 0 {
            self.sync_clap_plugins_to_engine(Some(ui_time));
        }
        if let Some(first) = failures.into_iter().next() {
            self.set_status(first, true, ui_time);
        }
    }

    pub(crate) fn sync_clap_plugins_to_engine(&mut self, ui_time: Option<f64>) {
        if self.playback_blocked_over_budget() {
            return;
        }
        self.clap.failed_mounts.clear();
        self.sync_clap_plugins(ui_time, false);
    }

    /// Mounts more of the backlog left by a budgeted sync (see
    /// [`ClapHosting::mount_backlog`]); called once per frame.
    pub(crate) fn continue_clap_mount_backlog(&mut self) {
        self.sync_clap_plugins(Some(self.last_ui_time), true);
    }

    fn sync_clap_plugins(&mut self, ui_time: Option<f64>, continuation: bool) {
        let Some(sample_rate) = self.audio.host.as_ref().map(|host| host.sample_rate) else {
            return;
        };
        self.sync_clap_plugins_at_rate(sample_rate, ui_time, continuation);
    }

    pub(crate) fn sync_clap_plugins_at_rate(
        &mut self,
        sample_rate: u32,
        ui_time: Option<f64>,
        continuation: bool,
    ) {
        self.sync_clap_plugins_at_rate_with(
            sample_rate,
            ui_time,
            continuation,
            &mut daw_engine::clap_host::ClapAudioNode::isolate,
        );
    }

    fn sync_clap_plugins_at_rate_with(
        &mut self,
        sample_rate: u32,
        ui_time: Option<f64>,
        continuation: bool,
        isolate_fn: &mut impl FnMut(
            &mut daw_engine::clap_host::ClapAudioNode,
            &Path,
            u32,
            Option<Vec<u8>>,
        ) -> Result<(), String>,
    ) {
        let mut budget = MountBudget::start(std::time::Instant::now());
        self.drain_clap_garbage();
        self.clap.sync_pending = false;
        self.clap.mount_backlog = false;
        let Some(ch) = &mut self.audio.engine else {
            return;
        };

        // Insertion order = project order (instrument before its inserts,
        // tracks top to bottom, master last), so mounts land predictably.
        let mut order: Vec<ClapSlot> = Vec::new();
        let mut desired = HashMap::new();
        for track in self
            .project
            .tracks
            .iter()
            .filter(|track| !track.is_frozen())
        {
            if let Some(cfg) = &track.clap_instrument {
                desired.insert((track.id, ClapPluginRole::Instrument), cfg);
                order.push((track.id, ClapPluginRole::Instrument));
            }
            for (index, cfg) in track
                .clap_effects
                .iter()
                .take(daw_core::MAX_TRACK_EFFECTS)
                .enumerate()
            {
                desired.insert((track.id, ClapPluginRole::Effect(index as u8)), cfg);
                order.push((track.id, ClapPluginRole::Effect(index as u8)));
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
            order.push((daw_core::MASTER_BUS_ID, ClapPluginRole::Effect(index as u8)));
        }

        // Audio safe mode only changes live mounting. Keep saved configs
        // and their state intact so the next normal restart can restore them.
        if self.audio.requested_output.safe_mode {
            desired.retain(|_, cfg| {
                daw_engine::clap_host::is_builtin_bundle(Path::new(&cfg.bundle_path))
            });
            order.retain(|slot| desired.contains_key(slot));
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

        self.clap.probe_held.clear();
        let mut first_err: Option<String> = None;
        let mut foreign_path_failed = false;
        let mut state_loaded = false;
        let requests = std::mem::take(&mut self.device_chain.pending_isolation);
        let mut enabled = Vec::new();
        for key in order {
            let (track_id, role) = key;
            let cfg = desired[&key];
            // Only a user-initiated switch of this exact live instance is
            // provisional. A project that already requests isolation must
            // still fail closed, including on undo and session restore.
            let switching = requests.get(&key).copied().filter(|&(generation, id)| {
                generation == self.doc.generation
                    && !cfg.isolated
                    && self.clap.mounted.get(&key).is_some_and(|rec| {
                        rec.instance_id == id
                            && !rec.config.isolated
                            && same_device(&rec.config, cfg)
                    })
                    && self.clap.instances.contains_key(&id)
            });
            if let Some(rec) = self.clap.mounted.get_mut(&key)
                && same_device(&rec.config, cfg)
                && rec.config.isolated == cfg.isolated
            {
                let state_current = rec.config.state_blob == cfg.state_blob || {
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
                        let audio_cache = &mut self.audio_cache;
                        let loaded = target.is_some_and(|blob| {
                            // Sample references expand to inline PCM for the
                            // plug-in; a missing pad loads silently.
                            let expanded = daw_engine::sample_refs::expand_for_plugin_reporting(
                                &cfg.plugin_id,
                                &blob,
                                audio_cache,
                            )
                            .map_or_else(|_| blob.to_vec(), |(state, _)| state.into_owned());
                            self.clap
                                .instances
                                .get_mut(&rec.instance_id)
                                .is_some_and(|instance| instance.load_state(&expanded).is_ok())
                        });
                        // Parameter values changed under the editor; re-read them.
                        state_loaded |= loaded;
                        loaded
                    }
                };
                if state_current {
                    rec.config.state_blob = cfg.state_blob.clone();
                }
                if state_current || switching.is_some() {
                    // A provisional switch can keep this node running even if
                    // it needs a state reload. Apply live controls to it while
                    // the proposed isolated replacement is checked or loaded.
                    rec.config.sidechain_track_id = cfg.sidechain_track_id;
                    if rec.config.bypassed != cfg.bypassed {
                        send(ClapTrackCommand::SetBypassed {
                            track_id,
                            role,
                            bypassed: cfg.bypassed,
                        });
                        rec.config.bypassed = cfg.bypassed;
                    }
                }
                if state_current && switching.is_none() {
                    continue;
                }
            }
            let proposal = switching.map(|_| {
                let mut target = cfg.clone();
                target.isolated = true;
                target
            });
            let cfg = proposal.as_ref().unwrap_or(cfg);

            // A fresh load: skip slots that already failed with this exact
            // plug-in during this backlog, and stop for this frame once the
            // budget is spent (the rest mount on the following frames).
            if continuation
                && self
                    .clap
                    .failed_mounts
                    .get(&key)
                    .is_some_and(|(bundle, id)| *bundle == cfg.bundle_path && *id == cfg.plugin_id)
            {
                continue;
            }
            // A reused slot is not necessarily the same device. If the
            // replacement cannot mount now, only a provisional isolation
            // switch may keep processing through the previous node.
            let mut retire_previous = || {
                if self.clap.mounted.remove(&key).is_some() {
                    send(ClapTrackCommand::SetNode {
                        track_id,
                        role,
                        node: None,
                    });
                }
            };
            let mut defer_mount = || {
                if let Some(request) = switching {
                    self.device_chain.pending_isolation.insert(key, request);
                } else {
                    retire_previous();
                }
            };

            // Third-party plug-ins pass a one-time safety check in a worker
            // process before their first live mount (Plan 7.4 phase A).
            if crate::plugin_probe::needs_probe(&cfg.bundle_path)
                && let Some(probe_key) =
                    crate::plugin_probe::probe_key(&cfg.bundle_path, &cfg.plugin_id)
            {
                let probe_key = format!("{}|isolated={}", probe_key, cfg.isolated);
                use crate::plugin_probe::Gate;
                match self.clap.probes.gate(&probe_key) {
                    Gate::Mount => {}
                    Gate::Checking => {
                        self.clap.probes.start(
                            &probe_key,
                            crate::plugin_worker::ProbeJob {
                                isolated: cfg.isolated,
                                bundle_path: cfg.bundle_path.clone(),
                                plugin_id: cfg.plugin_id.clone(),
                                plugin_name: cfg.plugin_name.clone(),
                                instrument: role == ClapPluginRole::Instrument,
                                sample_rate,
                            },
                        );
                        self.clap.probe_held.insert(key, (probe_key, None));
                        defer_mount();
                        continue;
                    }
                    Gate::Blocked(message) => {
                        let name = if cfg.plugin_name.is_empty() {
                            &cfg.plugin_id
                        } else {
                            &cfg.plugin_name
                        };
                        if switching.is_some() {
                            first_err.get_or_insert_with(|| {
                                format!(
                                    "{name} {message}; isolation not enabled, existing plug-in kept"
                                )
                            });
                            continue;
                        }
                        first_err.get_or_insert_with(|| format!("{name} {message}"));
                        self.clap.probe_held.insert(key, (probe_key, Some(message)));
                        retire_previous();
                        continue;
                    }
                }
            }
            if !budget.allow(std::time::Instant::now()) {
                self.clap.mount_backlog = true;
                defer_mount();
                continue;
            }
            let expanded = match daw_engine::sample_refs::expand_for_plugin_reporting(
                &cfg.plugin_id,
                &cfg.state_blob,
                &mut self.audio_cache,
            ) {
                Ok((expanded, warnings)) => {
                    // A missing drum pad is skipped, not fatal: report it
                    // while still mounting the other pads.
                    if let Some(warning) = warnings.into_iter().next() {
                        first_err.get_or_insert_with(|| format!("{}: {warning}", cfg.plugin_name));
                    }
                    expanded.into_owned()
                }
                Err(err) => {
                    // Like missing timeline media: mount without the sample
                    // (the reference stays in the project for a relink).
                    first_err.get_or_insert_with(|| format!("{}: {err}", cfg.plugin_name));
                    cfg.state_blob.to_vec()
                }
            };
            let state_opt = (!expanded.is_empty()).then_some(expanded.as_slice());
            match LoadedClapPlugin::load_configured(
                cfg,
                role,
                sample_rate,
                MAX_BLOCK_FRAMES,
                state_opt,
                Some(
                    self.latest_telemetry
                        .map(|s| s.block_frames)
                        .filter(|&n| n > 0)
                        .or(self.audio.requested_output.buffer)
                        .unwrap_or(512) as usize,
                ),
            ) {
                Ok((mut loaded, mut node)) => {
                    node.set_bypassed(cfg.bypassed);
                    if cfg.isolated
                        && !node.is_isolated()
                        && let Err(msg) = isolate_node_with(
                            &mut node,
                            &cfg.bundle_path,
                            &cfg.plugin_name,
                            sample_rate,
                            // Pass the very same expanded bytes used to instantiate
                            // the shadow, even when the plug-in rejects state.save.
                            state_opt.map(<[u8]>::to_vec),
                            isolate_fn,
                        )
                    {
                        loaded.deactivate_node(node);
                        if switching.is_some() {
                            first_err.get_or_insert_with(|| {
                                format!("{msg}; isolation not enabled, existing plug-in kept")
                            });
                            continue;
                        }
                        // Isolation was explicitly requested for this
                        // plug-in: fail closed. Silently running it
                        // in-process would put untrusted native code
                        // back on the audio thread — the exact crash
                        // isolation exists to prevent — so record the
                        // failure like a load failure and mount nothing.
                        self.clap
                            .failed_mounts
                            .insert(key, (cfg.bundle_path.clone(), cfg.plugin_id.clone()));
                        first_err.get_or_insert_with(|| format!("{msg}; plug-in not mounted"));
                        retire_previous();
                        continue;
                    }
                    let instance_id = loaded.instance_id();
                    let initial_state = loaded
                        .save_state()
                        .ok()
                        .map(|saved| {
                            daw_engine::sample_refs::compact_saved_state(
                                &cfg.plugin_id,
                                &saved,
                                &cfg.state_blob,
                            )
                            .unwrap_or(saved)
                        })
                        .map(Into::into);
                    send(ClapTrackCommand::SetNode {
                        track_id,
                        role,
                        node: Some(node),
                    });
                    self.clap.instances.insert(instance_id, loaded);
                    if switching.is_some() {
                        enabled.push(key);
                    }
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
                    if switching.is_some() {
                        first_err.get_or_insert_with(|| {
                            format!(
                                "{}: isolation not enabled ({err}); existing plug-in kept",
                                cfg.plugin_id
                            )
                        });
                        continue;
                    }
                    self.clap
                        .failed_mounts
                        .insert(key, (cfg.bundle_path.clone(), cfg.plugin_id.clone()));
                    first_err
                        .get_or_insert_with(|| format!("Could not load {}: {err}", cfg.plugin_id));
                    if !daw_engine::clap_host::bundle_path_loads_here(&cfg.bundle_path) {
                        foreign_path_failed = true;
                    }
                    retire_previous();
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

        if !enabled.is_empty() {
            let before = self.project.clone();
            for (track_id, role) in enabled {
                if let Some(cfg) =
                    crate::clap_ui::project_plugin_slot_mut(&mut self.project, track_id, role)
                {
                    cfg.isolated = true;
                }
            }
            // The replacement is already queued. Do not trigger a second mount.
            self.commit_edit(&before, crate::edit::Sync::SEQUENCE);
            state_loaded = true;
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
        } else if !continuation {
            // A continuation that hit no new error keeps earlier errors.
            self.clap.error = None;
        }
        // A plug-in saved under a path this machine does not have (another
        // OS or install location): scan once in the background so it can be
        // relinked by plug-in ID when the scan lands (`poll_clap_scan`).
        if foreign_path_failed && self.clap.scan_rx.is_none() && !self.clap.auto_scanned {
            self.clap.auto_scanned = true;
            let (tx, rx) = std::sync::mpsc::channel();
            self.clap.scan_rx = Some(rx);
            std::thread::spawn(move || {
                let _ = tx.send(crate::plugin_worker::scan());
            });
        }
    }
}

/// Two slots can contain identical copies, even with byte-identical state. A
/// live native window (and its DSP) belongs to its device, not its position.
fn same_device(a: &daw_core::ClapPluginConfig, b: &daw_core::ClapPluginConfig) -> bool {
    a.uid == b.uid && a.plugin_id == b.plugin_id && a.bundle_path == b.bundle_path
}

#[cfg(all(test, target_os = "linux"))]
mod linux_editor_test;

/// Isolates `node` with `initial_state`, formatting a uniform fail-closed
/// message on error.
fn isolate_node_with(
    node: &mut daw_engine::clap_host::ClapAudioNode,
    bundle_path: &str,
    plugin_name: &str,
    sample_rate: u32,
    initial_state: Option<Vec<u8>>,
    isolate_fn: &mut impl FnMut(
        &mut daw_engine::clap_host::ClapAudioNode,
        &Path,
        u32,
        Option<Vec<u8>>,
    ) -> Result<(), String>,
) -> Result<(), String> {
    isolate_fn(node, Path::new(bundle_path), sample_rate, initial_state)
        .map_err(|err| format!("{plugin_name}: isolation unavailable ({err})"))
}

/// Per-frame time budget for instantiating/activating plug-ins. The first
/// mount always proceeds (so a backlog always drains); later ones only
/// while the frame has spent less than [`MountBudget::LIMIT`].
struct MountBudget {
    started: std::time::Instant,
    mounts: usize,
}

impl MountBudget {
    const LIMIT: std::time::Duration = std::time::Duration::from_millis(12);

    fn start(now: std::time::Instant) -> Self {
        Self {
            started: now,
            mounts: 0,
        }
    }

    /// Whether another mount fits this frame (counts it when it does).
    fn allow(&mut self, now: std::time::Instant) -> bool {
        if self.mounts > 0 && now.duration_since(self.started) >= Self::LIMIT {
            return false;
        }
        self.mounts += 1;
        true
    }
}

/// Re-attaches the sample references of the state the host last loaded
/// (`reference`) to a state read back from the plug-in, so projects and
/// undo steps never hold the plug-in's inline PCM.
fn compact_with(plugin_id: &str, saved: Vec<u8>, reference: &[u8]) -> Vec<u8> {
    daw_engine::sample_refs::compact_saved_state(plugin_id, &saved, reference).unwrap_or(saved)
}

/// A parameter command goes through the audio queue. Its pre-edit
/// snapshot must never be handed to a preview, export or durable save.
fn capture_instance(
    loaded: &mut LoadedClapPlugin,
    rec: &MountedClapRecord,
    pending: &mut HashMap<u64, std::sync::Arc<[u8]>>,
    queued: bool,
    force: bool,
    failures: &mut Vec<ClapStateSaveFailure>,
    label: impl FnOnce() -> String,
) -> Option<Vec<u8>> {
    let id = rec.instance_id;
    let plugin = &rec.config.plugin_id;
    let waiting = pending.contains_key(&id);
    let result = if waiting && queued {
        Some(Err(
            "Parameter change still queued. Retry after audio processing.".to_owned(),
        ))
    } else {
        save_if_needed(loaded, force || waiting).map(|r| r.map_err(|e| format!("{}: {e}", label())))
    };
    let blob = apply_snapshot_result(failures, plugin, result)?;
    let blob = compact_with(plugin, blob, &rec.config.state_blob);
    if pending
        .get(&id)
        .is_some_and(|old| old.as_ref() == blob.as_slice())
    {
        failures.push(ClapStateSaveFailure {
            plugin_id: plugin.clone(),
            error:
                "The plug-in has not captured its new parameter state yet. Retry after processing."
                    .into(),
        });
        return None;
    }
    pending.remove(&id);
    Some(blob)
}

/// Saves a plug-in's state when forced or when it may have changed.
fn save_if_needed(
    loaded: &mut daw_engine::clap_host::LoadedClapPlugin,
    force: bool,
) -> Option<Result<Vec<u8>, daw_engine::clap_host::ClapHostError>> {
    if force {
        Some(loaded.save_state_clearing_dirty())
    } else {
        loaded.save_state_if_dirty()
    }
}

/// A plug-in whose `state.save` failed during a snapshot. Durable-write
/// paths (save, export) surface these instead of silently writing the
/// project's stale state blob and marking the project clean.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ClapStateSaveFailure {
    pub plugin_id: String,
    pub error: String,
}

/// Folds one plug-in save attempt into `failures`: `Ok` yields the blob,
/// `Err` is recorded (never silently dropped), `None` (plug-in not dirty)
/// is skipped without a failure.
fn apply_snapshot_result(
    failures: &mut Vec<ClapStateSaveFailure>,
    plugin_id: &str,
    result: Option<Result<Vec<u8>, String>>,
) -> Option<Vec<u8>> {
    match result {
        Some(Ok(blob)) => Some(blob),
        Some(Err(error)) => {
            failures.push(ClapStateSaveFailure {
                plugin_id: plugin_id.to_owned(),
                error,
            });
            None
        }
        None => None,
    }
}

/// Abort message for durable writes when any plug-in state failed to
/// save. Callers return before writing and before clearing the dirty
/// flag or recovery snapshot.
pub(crate) fn snapshot_abort_message(failures: &[ClapStateSaveFailure]) -> Option<String> {
    failures.first().map(|failure| {
        format!(
            "Couldn't save plug-in state for {}: {} — nothing was written. \
             Fix or reload the plug-in, then save again",
            failure.plugin_id, failure.error
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_mounted_slots_block_save_but_missing_plugins_keep_their_state() {
        let mut app = DawApp::new();
        app.project = daw_core::Project::demo_4bar();
        let track_id = app.project.tracks[0].id;
        let cfg = daw_core::ClapPluginConfig {
            bundle_path: "/missing/test.clap".into(),
            plugin_id: "test.unavailable".into(),
            state_blob: vec![7, 8, 9].into(),
            ..Default::default()
        };
        app.project.tracks[0].clap_instrument = Some(cfg.clone());
        app.project.master_effects = vec![cfg.clone()];
        assert!(app.snapshot_all_clap_states_into_project().is_empty());
        for slot in [
            (track_id, ClapPluginRole::Instrument),
            (daw_core::MASTER_BUS_ID, ClapPluginRole::Effect(0)),
        ] {
            app.clap.mounted.insert(
                slot,
                MountedClapRecord {
                    instance_id: 42,
                    config: cfg.clone(),
                    initial_state: None,
                },
            );
        }
        assert_eq!(app.snapshot_all_clap_states_into_project().len(), 2);
        assert_eq!(app.project.master_effects[0].state_blob, cfg.state_blob);
        assert_eq!(
            app.project.tracks[0]
                .clap_instrument
                .as_ref()
                .unwrap()
                .state_blob,
            cfg.state_blob
        );
    }

    #[test]
    fn snapshot_errors_propagate_and_block_durable_save() {
        let mut failures = Vec::new();
        // Err is recorded with its slot, not silently dropped.
        assert_eq!(
            apply_snapshot_result(
                &mut failures,
                "org.example.bad",
                Some(Err("state.save exploded".to_owned())),
            ),
            None
        );
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].plugin_id, "org.example.bad");
        assert!(
            failures[0].error.contains("exploded"),
            "error text preserved: {}",
            failures[0].error
        );
        // Ok passes the blob through; None (clean plug-in) records nothing.
        assert_eq!(
            apply_snapshot_result(&mut failures, "org.example.good", Some(Ok(vec![1, 2, 3]))),
            Some(vec![1, 2, 3])
        );
        assert_eq!(
            apply_snapshot_result(&mut failures, "org.example.clean", None),
            None
        );
        assert_eq!(failures.len(), 1, "only the real failure is recorded");
        // Durable-save gate: a recorded failure blocks the write (callers
        // return before clearing dirty/recovery); no failure passes.
        let message =
            snapshot_abort_message(&failures).expect("recorded failure must block durable save");
        assert!(
            message.contains("org.example.bad"),
            "names the plug-in: {message}"
        );
        assert!(message.contains("exploded"), "carries the error: {message}");
        assert!(snapshot_abort_message(&[]).is_none());
    }

    #[test]
    fn poll_snapshot_failure_keeps_project_dirty_and_surfaces_error() {
        let mut app = DawApp::new();
        let failures = vec![ClapStateSaveFailure {
            plugin_id: "org.example.bad".to_owned(),
            error: "state.save exploded".to_owned(),
        }];
        assert!(
            app.poll_snapshot_failed(&failures),
            "a failed poll snapshot must abort the dirty recompute"
        );
        assert!(
            app.edits.is_dirty(),
            "project stays dirty while a snapshot fails"
        );
        assert!(
            app.clap
                .error
                .as_deref()
                .is_some_and(|error| error.contains("exploded")),
            "failure is surfaced, not silently dropped: {:?}",
            app.clap.error
        );
        // A clean snapshot pass does not abort and does not force dirty.
        let mut clean = DawApp::new();
        assert!(!clean.poll_snapshot_failed(&[]));
        assert!(!clean.edits.is_dirty());
    }

    #[test]
    fn mount_budget_always_allows_one_then_stops_at_the_limit() {
        let t0 = std::time::Instant::now();
        let mut budget = MountBudget::start(t0);
        let late = t0 + MountBudget::LIMIT * 3;
        assert!(budget.allow(late), "the first mount always proceeds");
        assert!(
            !budget.allow(late),
            "then the spent budget stops further mounts"
        );
        let mut quick = MountBudget::start(t0);
        for _ in 0..5 {
            assert!(quick.allow(t0 + std::time::Duration::from_millis(1)));
        }
        assert!(!quick.allow(t0 + MountBudget::LIMIT));
    }

    fn pump_engine(engine: &mut daw_engine::AudioEngine) {
        let mut buf = vec![0.0_f32; 128];
        engine.render_interleaved_f32(&mut buf, 2);
    }

    fn setup_delay_app(isolated: bool) -> (DawApp, daw_engine::AudioEngine, ClapSlot) {
        let mut app = DawApp::new();
        app.project = daw_core::Project::demo_4bar();
        let track_id = app.project.tracks[0].id;
        app.project
            .track_mut(track_id)
            .unwrap()
            .clap_effects
            .push(daw_core::ClapPluginConfig {
                bundle_path: daw_core::BUILTIN_CLAP_BUNDLE.to_owned(),
                plugin_id: daw_core::BUILTIN_DELAY_ID.to_owned(),
                plugin_name: "OverDAW Delay".to_owned(),
                isolated,
                ..Default::default()
            });
        app.project.normalize_plugin_refs();
        let mut engine = crate::edit::tests::attach_engine(&mut app);
        app.sync_clap_plugins_at_rate(48_000, None, false);
        pump_engine(&mut engine);
        let slot = (track_id, ClapPluginRole::Effect(0));
        assert_eq!(engine.is_clap_node_isolated(slot.0, slot.1), isolated);
        (app, engine, slot)
    }

    // A physical editor belongs to a device instance, never to a numbered slot.
    #[test]
    fn duplicate_inserts_do_not_retarget_existing_editors_after_a_reorder() {
        for master in [false, true] {
            let (mut app, mut engine, (track_id, _)) = setup_delay_app(false);
            let mut duplicate = app.project.tracks[0].clap_effects[0].clone();
            duplicate.uid = 0;
            let owner = if master {
                daw_core::MASTER_BUS_ID
            } else {
                track_id
            };
            if master {
                app.project.master_effects = vec![duplicate.clone(), duplicate];
            } else {
                app.project.tracks[0].clap_effects.push(duplicate);
            }
            app.project.normalize_plugin_refs();
            let [first, second] = [0, 1].map(|i| (owner, ClapPluginRole::Effect(i)));
            let sync = |app: &mut DawApp, engine: &mut daw_engine::AudioEngine| {
                for _ in 0..4 {
                    app.sync_clap_plugins_at_rate(48_000, None, false);
                    pump_engine(engine);
                    app.drain_clap_garbage();
                    if !app.clap.mount_backlog {
                        return;
                    }
                }
                panic!("fixture mounts never completed");
            };
            sync(&mut app, &mut engine);
            let before = [first, second].map(|key| app.clap.mounted[&key].clone());
            assert_ne!(before[0].config.uid, before[1].config.uid);
            assert_eq!(before[0].config.state_blob, before[1].config.state_blob);
            app.clap.editor_slot = Some(first);
            let editing = app.editing_insert();
            if master {
                app.project.master_effects.swap(0, 1);
            } else {
                app.project.tracks[0].clap_effects.swap(0, 1);
            }
            app.restore_insert_editor(editing);
            // A UI frame can snapshot while the project reorder is committed
            // but before the graph has remounted. Do not overwrite a new
            // device's saved state with the old slot's live parameters.
            let live = app
                .clap
                .instances
                .get_mut(&before[0].instance_id)
                .unwrap()
                .save_state()
                .unwrap();
            assert_ne!(live.as_slice(), before[0].config.state_blob.as_ref());
            assert!(app.snapshot_all_clap_states_into_project().is_empty());
            let reordered = if master {
                &app.project.master_effects
            } else {
                &app.project.tracks[0].clap_effects
            };
            assert_eq!(reordered[0].state_blob, before[1].config.state_blob);
            assert_eq!(reordered[1].state_blob, before[0].config.state_blob);
            sync(&mut app, &mut engine);
            assert_eq!(app.clap.editor_slot, Some(second));
            for (index, key) in [first, second].iter().enumerate() {
                let after = &app.clap.mounted[key];
                assert_eq!(after.config.uid, before[1 - index].config.uid);
                assert_ne!(
                    after.instance_id, before[index].instance_id,
                    "an existing native editor would now control the other insert"
                );
            }
        }
    }

    #[test]
    fn committed_replacements_retire_the_old_node_while_checks_are_pending() {
        use crate::plugin_probe::{PluginProbes, probe_key};

        for require_isolation in [false, true] {
            let (mut app, mut engine, slot) = setup_delay_app(false);
            let original = app.clap.mounted[&slot].instance_id;
            let original_config = app.clap.mounted[&slot].config.clone();
            let bundle = tempfile::NamedTempFile::new().unwrap();
            let path = bundle.path().to_str().unwrap();
            let cfg =
                crate::clap_ui::project_plugin_slot_mut(&mut app.project, slot.0, slot.1).unwrap();
            cfg.bundle_path = path.to_owned();
            if require_isolation {
                // Explicit session state, not the provisional "Isolated" button.
                app.clap.mounted.get_mut(&slot).unwrap().config.bundle_path = path.to_owned();
                cfg.isolated = true;
            } else {
                cfg.plugin_id = "replacement-effect".to_owned();
            }
            let probe = format!(
                "{}|isolated={require_isolation}",
                probe_key(path, &cfg.plugin_id).unwrap()
            );
            app.clap.probes = PluginProbes::default();
            let _pending = app.clap.probes.begin_test_probe(probe.clone());
            app.sync_clap_plugins_at_rate(48_000, None, false);
            assert_eq!(app.clap.probe_held.get(&slot), Some(&(probe, None)));
            assert!(!app.clap.mounted.contains_key(&slot));
            pump_engine(&mut engine);
            app.drain_clap_garbage();
            assert!(!app.clap.instances.contains_key(&original));

            // Undo can remount the original even before the other check finishes.
            app.project.tracks[0].clap_effects[0] = original_config;
            app.sync_clap_plugins_at_rate(48_000, None, false);
            pump_engine(&mut engine);
            assert!(!app.clap.probe_held.contains_key(&slot));
            assert_ne!(app.clap.mounted[&slot].instance_id, original);
        }
    }

    #[test]
    fn live_isolation_switch_keeps_original_on_failure_and_commits_only_on_success() {
        let (mut app, mut engine, slot) = setup_delay_app(false);
        let original = app.clap.mounted[&slot].instance_id;
        app.toggle_isolation(slot.0, Some(0), 0.);
        assert!(!app.project.tracks[0].clap_effects[0].isolated);
        assert!(app.device_chain.pending_isolation.contains_key(&slot));
        app.sync_clap_plugins_at_rate_with(48_000, None, false, &mut |_, _, _, _| {
            Err("host unavailable".to_owned())
        });
        pump_engine(&mut engine);
        app.drain_clap_garbage();
        assert_eq!(app.clap.mounted[&slot].instance_id, original);
        assert!(app.clap.instances.contains_key(&original));
        assert!(!app.project.tracks[0].clap_effects[0].isolated);
        assert!(!app.edits.can_undo());
        assert!(app.device_chain.pending_isolation.is_empty());
        assert!(!app.clap.failed_mounts.contains_key(&slot));
        assert!(
            app.clap
                .error
                .as_deref()
                .unwrap()
                .contains("host unavailable")
        );

        app.toggle_isolation(slot.0, Some(0), 0.1);
        app.sync_clap_plugins_at_rate(48_000, None, false);
        pump_engine(&mut engine);
        app.drain_clap_garbage();
        assert!(app.project.tracks[0].clap_effects[0].isolated);
        assert!(app.edits.can_undo());
        assert!(engine.is_clap_node_isolated(slot.0, slot.1));
        assert!(!app.clap.instances.contains_key(&original));
    }

    #[test]
    fn live_controls_follow_edits_during_a_failed_or_cancelled_isolation_probe() {
        use crate::plugin_probe::{PluginProbes, probe_key};
        use crate::plugin_worker::ProbeOutcome;

        for cancel in [false, true] {
            let (mut app, _engine, slot) = setup_delay_app(false);
            let original = app.clap.mounted[&slot].instance_id;
            let sidechain = app.project.add_track("Sidechain source").unwrap();
            // Keep the real in-process instance but gate its isolated
            // replacement as a third-party bundle, with no worker or timing.
            let bundle = tempfile::NamedTempFile::new().unwrap();
            let path = bundle.path().to_str().unwrap();
            let cfg =
                crate::clap_ui::project_plugin_slot_mut(&mut app.project, slot.0, slot.1).unwrap();
            cfg.bundle_path = path.to_owned();
            let probe = format!("{}|isolated=true", probe_key(path, &cfg.plugin_id).unwrap());
            app.clap.mounted.get_mut(&slot).unwrap().config.bundle_path = path.to_owned();
            app.clap.probes = PluginProbes::default();
            let finish = app.clap.probes.begin_test_probe(probe);

            // Observe what the audio thread would receive, not just the UI's
            // config. Neither the pending nor the blocked check can swap nodes.
            let (tx, mut rx) = rtrb::RingBuffer::new(16);
            app.audio.engine.as_mut().unwrap().clap_cmd_tx =
                crate::engine_commands::ClapCommands::new(tx);
            let mut edit_and_sync = |app: &mut DawApp, bypassed, source| {
                let cfg = crate::clap_ui::project_plugin_slot_mut(&mut app.project, slot.0, slot.1)
                    .unwrap();
                cfg.bypassed = bypassed;
                cfg.sidechain_track_id = source;
                app.sync_clap_plugins_at_rate_with(48_000, None, false, &mut |_, _, _, _| {
                    panic!("the safety check never passed")
                });
                assert!(
                    matches!(rx.pop(), Ok(ClapTrackCommand::SetBypassed {
                        track_id, role, bypassed: value
                    }) if (track_id, role) == slot && value == bypassed),
                    "the retained node must receive the bypass edit"
                );
                assert!(
                    matches!(rx.pop(), Ok(ClapTrackCommand::SetSidechain {
                        track_id, role, source_track_id
                    }) if (track_id, role) == slot && source_track_id == source),
                    "the retained node must receive the sidechain edit"
                );
                assert!(rx.is_empty(), "no replacement should be queued");
                assert_eq!(app.clap.mounted[&slot].instance_id, original);
                assert!(!app.project.tracks[0].clap_effects[0].isolated);
            };

            app.toggle_isolation(slot.0, Some(0), 0.);
            edit_and_sync(&mut app, true, Some(sidechain));
            assert!(app.device_chain.pending_isolation.contains_key(&slot));
            if cancel {
                app.toggle_isolation(slot.0, Some(0), 0.1);
            }
            finish
                .send(ProbeOutcome::Failed("test failure".to_owned()))
                .unwrap();
            assert_eq!(app.clap.probes.poll().0, 1);
            edit_and_sync(&mut app, false, None);
            assert!(app.device_chain.pending_isolation.is_empty());
            assert_eq!(app.clap.error.is_some(), !cancel);
        }
    }

    #[test]
    fn live_isolation_switch_cannot_cross_documents_or_replace_explicit_isolation() {
        let (mut app, mut engine, slot) = setup_delay_app(false);
        let original = app.clap.mounted[&slot].instance_id;
        app.toggle_isolation(slot.0, Some(0), 0.);
        app.doc.generation += 1;
        app.sync_clap_plugins_at_rate_with(48_000, None, false, &mut |_, _, _, _| {
            panic!("request from previous project must expire")
        });
        assert!(app.device_chain.pending_isolation.is_empty());
        assert_eq!(app.clap.mounted[&slot].instance_id, original);

        // A session requesting isolation can't fall back to a local node.
        app.toggle_isolation(slot.0, Some(0), 0.1);
        app.project.tracks[0].clap_effects[0].isolated = true;
        app.sync_clap_plugins_at_rate_with(48_000, None, false, &mut |_, _, _, _| {
            Err("host unavailable".to_owned())
        });
        pump_engine(&mut engine);
        app.drain_clap_garbage();
        assert!(app.project.tracks[0].clap_effects[0].isolated);
        assert!(app.clap.failed_mounts.contains_key(&slot));
        assert!(!app.clap.mounted.contains_key(&slot));
        assert!(!app.clap.instances.contains_key(&original));
    }

    fn setup_isolated_restart_app() -> (DawApp, daw_engine::AudioEngine, ClapSlot) {
        let (mut app, mut engine, slot) = setup_delay_app(true);

        // Simulate the plug-in requesting a live restart (e.g. latency/ports change).
        let id = app.clap.mounted[&slot].instance_id;
        app.audio
            .engine
            .as_mut()
            .unwrap()
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: slot.0,
                role: slot.1,
                node: None,
            })
            .unwrap();
        app.clap.restarting.insert(id, slot);
        pump_engine(&mut engine);
        app.drain_clap_garbage();
        assert_eq!(app.clap.inactive.len(), 1);
        (app, engine, slot)
    }

    #[test]
    fn live_restart_preserves_isolation() {
        let (mut app, mut engine, slot) = setup_isolated_restart_app();
        app.service_clap_instances_at_rate_with(
            48_000,
            &mut daw_engine::clap_host::ClapAudioNode::isolate,
        );
        pump_engine(&mut engine);
        assert!(
            engine.is_clap_node_isolated(slot.0, slot.1),
            "reactivated isolated plug-in must stay out-of-process"
        );
        assert!(app.clap.mounted.contains_key(&slot));
        assert!(!app.clap.failed_mounts.contains_key(&slot));
    }

    #[test]
    fn live_restart_fails_closed_when_reisolation_fails() {
        let (mut app, mut engine, slot) = setup_isolated_restart_app();
        app.service_clap_instances_at_rate_with(48_000, &mut |_, _, _, _| {
            Err("host unavailable".to_owned())
        });
        pump_engine(&mut engine);
        assert!(
            !engine.is_clap_node_isolated(slot.0, slot.1),
            "nothing may be mounted in-process when isolation fails"
        );
        assert!(!app.clap.mounted.contains_key(&slot));
        assert!(app.clap.failed_mounts.contains_key(&slot));
        assert!(
            app.clap
                .error
                .as_deref()
                .is_some_and(|e| e.contains("isolation unavailable"))
        );
    }

    /// A plug-in that asks for a reload every time it starts gets one, and
    /// the sound then stays up instead of dropping out for good.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_plugin_that_asks_again_after_every_reload_is_not_reloaded_forever() {
        use crate::plugin_probe::{PluginProbes, probe_key};
        const LATE_PORTS: &str = "org.overdaw.test.late-ports";
        // The helper loads CLAP bundles only from the search folders, so the
        // test runs again in a process with the fixture's folder among them.
        const BUNDLE: &str = "OVERDAW_TEST_LATE_LATENCY_CLAP";
        let Ok(bundle) = std::env::var(BUNDLE) else {
            let source = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../daw-engine/tests/fixtures/clap/late_latency.c");
            let dir = tempfile::tempdir().unwrap();
            let bundle = dir.path().join("late.clap");
            let compiler = std::env::var_os("CC").unwrap_or_else(|| "cc".into());
            let built = std::process::Command::new(&compiler)
                .args(["-shared", "-fPIC", "-O1", "-o"])
                .arg(&bundle)
                .arg(source)
                .status()
                .is_ok_and(|status| status.success());
            if !built {
                eprintln!("skipping: could not compile the CLAP test plug-in with {compiler:?}");
                return;
            }
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "clap_sync::tests::a_plugin_that_asks_again_after_every_reload_is_not_reloaded_forever",
                ])
                .env("CLAP_PATH", dir.path())
                .env(BUNDLE, &bundle)
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && text.contains("1 passed"),
                "{text}{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        };
        let mut app = DawApp::new();
        app.project = daw_core::Project::demo_4bar();
        let track_id = app.project.tracks[0].id;
        app.project.tracks[0]
            .clap_effects
            .push(daw_core::ClapPluginConfig {
                bundle_path: bundle.clone(),
                plugin_id: LATE_PORTS.to_owned(),
                plugin_name: "Late Ports".to_owned(),
                isolated: true,
                ..Default::default()
            });
        app.project.normalize_plugin_refs();
        let mut engine = crate::edit::tests::attach_engine(&mut app);
        app.clap.probes = PluginProbes::default();
        let key = format!("{}|isolated=true", probe_key(&bundle, LATE_PORTS).unwrap());
        let probed = app.clap.probes.begin_test_probe(key);
        probed.send(crate::plugin_worker::ProbeOutcome::Ok).unwrap();
        app.clap.probes.poll();
        app.sync_clap_plugins_at_rate(48_000, None, false);
        let slot = (track_id, ClapPluginRole::Effect(0));

        let mut mounts = vec![app.clap.mounted[&slot].instance_id];
        let mut buffer = [0.0_f32; 512];
        // Two seconds of sound, in real time: the helper needs it.
        for block in 0..375 {
            engine.render_interleaved_f32(&mut buffer, 2);
            std::thread::sleep(std::time::Duration::from_micros(5_300));
            if block % 3 != 0 {
                continue;
            }
            app.last_ui_time += 0.016;
            app.drain_clap_garbage();
            app.service_clap_instances_at_rate_with(
                48_000,
                &mut daw_engine::clap_host::ClapAudioNode::isolate,
            );
            if !app.clap.mounted.contains_key(&slot) {
                app.sync_clap_plugins_at_rate(48_000, None, false);
            }
            if let Some(rec) = app.clap.mounted.get(&slot)
                && !mounts.contains(&rec.instance_id)
            {
                mounts.push(rec.instance_id);
            }
        }
        assert_eq!(mounts.len(), 2, "one reload, then it stays: {mounts:?}");
        assert!(engine.is_clap_node_isolated(slot.0, slot.1));
        let (status, _) = app.toast_state();
        assert!(status.is_some_and(|text| text.contains("Late Ports")));
    }
}
