//! Stable plug-in identity (Architecture plan, Phase 3.1).
//!
//! Automation lanes, modulator targets and MIDI-learn mappings used to name
//! a plug-in only by its chain position (`slot`: 0 = instrument, n = insert
//! n - 1), so every insert/remove/reorder had to remap four collections by
//! hand. Each mounted plug-in now carries a stable [`ClapPluginConfig::uid`]
//! and every reference a `plugin_uid`; `slot` is a cache re-derived here.
//! Chain edits just mutate the chain and call
//! [`Project::normalize_plugin_refs`]: references follow their plug-in, and
//! references to a removed (or replaced) plug-in are dropped.

use crate::model::{ClapPluginConfig, MASTER_BUS_ID, MidiLearnTarget, ParamLane, Project, Track};

/// The `uid` at each chain slot (`[0]` = instrument, `[n]` = insert n - 1).
fn track_chain_uids(track: &Track) -> Vec<Option<u64>> {
    std::iter::once(track.clap_instrument.as_ref().map(|cfg| cfg.uid))
        .chain(track.clap_effects.iter().map(|cfg| Some(cfg.uid)))
        .collect()
}

/// The master bus has no instrument: slot `n` = master insert n - 1.
fn master_chain_uids(effects: &[ClapPluginConfig]) -> Vec<Option<u64>> {
    std::iter::once(None)
        .chain(effects.iter().map(|cfg| Some(cfg.uid)))
        .collect()
}

/// Resolves one reference against `chain`: binds an unbound reference to
/// the plug-in currently at its slot, then re-derives the slot from the
/// uid. Returns `false` when the referenced plug-in is gone (drop it).
/// A reference to an empty slot that was never bound is kept untouched
/// (e.g. a lane saved for a plug-in that failed to load).
fn resolve(chain: &[Option<u64>], slot: &mut u8, uid: &mut u64) -> bool {
    if *uid == 0 {
        match chain.get(usize::from(*slot)).copied().flatten() {
            Some(current) if current != 0 => *uid = current,
            _ => return true,
        }
    }
    match chain.iter().position(|u| *u == Some(*uid)) {
        Some(index) => {
            *slot = u8::try_from(index).unwrap_or(u8::MAX);
            true
        }
        None => false,
    }
}

/// Whether resolving would change `(slot, uid)` or drop the reference.
fn resolve_changes(chain: &[Option<u64>], slot: u8, uid: u64) -> bool {
    let (mut s, mut u) = (slot, uid);
    !resolve(chain, &mut s, &mut u) || s != slot || u != uid
}

fn lanes_need(chain: &[Option<u64>], lanes: &[ParamLane]) -> bool {
    lanes
        .iter()
        .any(|lane| resolve_changes(chain, lane.slot, lane.plugin_uid))
}

fn resolve_lanes(chain: &[Option<u64>], lanes: &mut Vec<ParamLane>) {
    lanes.retain_mut(|lane| resolve(chain, &mut lane.slot, &mut lane.plugin_uid));
}

/// Gives every config in a chain a non-zero uid unique within the chain.
/// Returns whether anything changed.
fn assign_uids<'a>(
    configs: impl Iterator<Item = &'a mut ClapPluginConfig>,
    allocate: &mut impl FnMut() -> u64,
) -> bool {
    let mut seen = Vec::new();
    let mut changed = false;
    for cfg in configs {
        if cfg.uid == 0 || seen.contains(&cfg.uid) {
            cfg.uid = allocate();
            changed = true;
        }
        seen.push(cfg.uid);
    }
    changed
}

fn chain_uids_ok<'a>(configs: impl Iterator<Item = &'a ClapPluginConfig>) -> bool {
    let mut seen = Vec::new();
    for cfg in configs {
        if cfg.uid == 0 || seen.contains(&cfg.uid) {
            return false;
        }
        seen.push(cfg.uid);
    }
    true
}

fn track_needs_normalize(track: &Track) -> bool {
    if !chain_uids_ok(track.clap_instrument.iter().chain(&track.clap_effects)) {
        return true;
    }
    let chain = track_chain_uids(track);
    lanes_need(&chain, &track.param_automation)
        || track
            .modulators
            .iter()
            .flat_map(|m| &m.targets)
            .any(|t| resolve_changes(&chain, t.slot, t.plugin_uid))
}

impl Project {
    /// Assigns missing plug-in uids, binds unbound references to the plug-in
    /// at their slot, re-derives every reference's `slot` from its uid, and
    /// drops references whose plug-in no longer exists. Idempotent and
    /// cheap when nothing changed: tracks shared with undo snapshots are
    /// only copied when they actually need an update.
    pub fn normalize_plugin_refs(&mut self) {
        let mut next_id = self.next_id.clamp(1, MASTER_BUS_ID - 1);
        let mut allocate = || {
            let id = next_id;
            next_id = if next_id >= MASTER_BUS_ID - 1 {
                1
            } else {
                next_id.saturating_add(1)
            };
            id
        };
        for shared in &mut self.tracks {
            if !track_needs_normalize(shared) {
                continue;
            }
            let track = &mut **shared;
            assign_uids(
                track
                    .clap_instrument
                    .iter_mut()
                    .chain(track.clap_effects.iter_mut()),
                &mut allocate,
            );
            let chain = track_chain_uids(track);
            resolve_lanes(&chain, &mut track.param_automation);
            for modulator in &mut track.modulators {
                modulator
                    .targets
                    .retain_mut(|t| resolve(&chain, &mut t.slot, &mut t.plugin_uid));
            }
        }
        if !chain_uids_ok(self.master_effects.iter()) {
            assign_uids(self.master_effects.iter_mut(), &mut allocate);
        }
        let master_chain = master_chain_uids(&self.master_effects);
        if lanes_need(&master_chain, &self.master_param_automation) {
            resolve_lanes(&master_chain, &mut self.master_param_automation);
        }
        let chains: Vec<(u64, Vec<Option<u64>>)> = self
            .tracks
            .iter()
            .map(|t| (t.id, track_chain_uids(t)))
            .collect();
        self.midi_mappings
            .retain_mut(|mapping| match &mut mapping.target {
                MidiLearnTarget::ClapParam {
                    track_id,
                    slot,
                    plugin_uid,
                    ..
                } => {
                    let chain = if *track_id == MASTER_BUS_ID {
                        Some(&master_chain)
                    } else {
                        chains.iter().find(|(id, _)| id == track_id).map(|(_, c)| c)
                    };
                    // Mappings to a deleted track are cleaned up elsewhere.
                    chain.is_none_or(|chain| resolve(chain, slot, plugin_uid))
                }
                _ => true,
            });
        // Keep comparisons through reordering, release removed devices' blobs.
        let tracks = &self.tracks;
        let master = &self.master_effects;
        let valid = |&(track_id, uid): &(u64, u64), comparison: &crate::model::DeviceComparison| {
            let matches = |cfg: &ClapPluginConfig| cfg.uid == uid && comparison.matches(cfg);
            if track_id == MASTER_BUS_ID {
                master.iter().any(matches)
            } else {
                tracks
                    .iter()
                    .find(|track| track.id == track_id)
                    .is_some_and(|track| {
                        track
                            .clap_instrument
                            .iter()
                            .chain(&track.clap_effects)
                            .any(matches)
                    })
            }
        };
        if !self
            .device_comparisons
            .iter()
            .all(|(key, value)| valid(key, value))
        {
            self.device_comparisons
                .retain(|key, value| valid(key, value));
        }
        self.next_id = next_id;
    }
}

#[cfg(test)]
mod tests {
    use crate::model::{
        AutomationLane, ClapPluginConfig, MidiControlSource, MidiLearnSourceKind, MidiLearnTarget,
        MidiMapping, ModSource, ModTarget, ParamLane, Project, TrackModulator,
    };

    fn fx(name: &str) -> ClapPluginConfig {
        ClapPluginConfig {
            plugin_id: name.to_owned(),
            ..Default::default()
        }
    }

    #[test]
    fn device_compare_retains_edits_and_discards_replaced_devices() {
        use crate::model::{CompareAction, DeviceComparison};
        let (mut project, track_id) = setup();
        project.normalize_plugin_refs();
        let cfg = &mut project.tracks[0].clap_effects[0];
        let key = (track_id, cfg.uid);
        cfg.state_blob = vec![1].into();
        let b = DeviceComparison::apply(cfg, None, CompareAction::Switch);
        assert!(b.active_b);
        cfg.state_blob = vec![2].into();
        let a = DeviceComparison::apply(cfg, Some(&b), CompareAction::Switch);
        assert!(!a.active_b);
        assert_eq!(&*cfg.state_blob, &[1]);
        assert_eq!(&*a.inactive, &[2]);
        let copied = DeviceComparison::apply(cfg, Some(&a), CompareAction::Copy);
        assert!(!copied.active_b);
        assert_eq!(&*copied.inactive, &[1]);
        project.device_comparisons.insert(key, a);
        project.tracks[0].clap_effects.swap(0, 1);
        project.normalize_plugin_refs();
        assert!(project.device_comparisons.contains_key(&key));
        let saved = serde_json::to_vec(&project).unwrap();
        let loaded: Project = serde_json::from_slice(&saved).unwrap();
        assert!(loaded.device_comparisons.is_empty());
        project.tracks[0].clap_effects[1].plugin_id = "replacement".into();
        project.normalize_plugin_refs();
        assert!(project.device_comparisons.is_empty());
    }

    fn lane(slot: u8, param_id: u32) -> ParamLane {
        ParamLane {
            slot,
            param_id,
            lane: AutomationLane::default(),
            ..Default::default()
        }
    }

    fn setup() -> (Project, u64) {
        let mut project = Project::demo_4bar();
        let track_id = project.tracks[0].id;
        let track = project.track_mut(track_id).unwrap();
        track.clap_instrument = Some(fx("synth"));
        track.clap_effects = vec![fx("eq"), fx("comp"), fx("verb")];
        track.param_automation = vec![lane(0, 1), lane(1, 2), lane(2, 3), lane(3, 4)];
        track.modulators.push(TrackModulator {
            source: ModSource::Macro { value: 0.5 },
            targets: vec![ModTarget {
                slot: 3,
                param_id: 9,
                depth: 0.5,
                plugin_uid: 0,
            }],
        });
        project.midi_mappings.push(MidiMapping {
            source: MidiControlSource {
                channel: 0,
                kind: MidiLearnSourceKind::Cc(1),
            },
            target: MidiLearnTarget::ClapParam {
                track_id,
                slot: 2,
                param_id: 3,
                plugin_uid: 0,
            },
            min: 0.0,
            max: 1.0,
            invert: false,
        });
        project.normalize_plugin_refs();
        (project, track_id)
    }

    fn lane_slots(project: &Project, track_id: u64) -> Vec<(u8, u32)> {
        project
            .track(track_id)
            .unwrap()
            .param_automation
            .iter()
            .map(|l| (l.slot, l.param_id))
            .collect()
    }

    #[test]
    fn references_follow_their_plugin_through_chain_edits() {
        let (mut project, track_id) = setup();
        let track = project.track(track_id).unwrap();
        assert!(track.clap_effects.iter().all(|c| c.uid != 0));
        assert!(track.param_automation.iter().all(|l| l.plugin_uid != 0));

        // Remove the EQ (slot 1): its lane goes, later lanes shift down.
        project.track_mut(track_id).unwrap().clap_effects.remove(0);
        project.normalize_plugin_refs();
        assert_eq!(lane_slots(&project, track_id), vec![(0, 1), (1, 3), (2, 4)]);
        let mapping_slot = match project.midi_mappings[0].target {
            MidiLearnTarget::ClapParam { slot, .. } => slot,
            _ => unreachable!(),
        };
        assert_eq!(mapping_slot, 1, "mapping follows the compressor");
        assert_eq!(
            project.track(track_id).unwrap().modulators[0].targets[0].slot,
            2,
            "modulator follows the reverb"
        );

        // Reorder: move the reverb to the front of the inserts.
        let track = project.track_mut(track_id).unwrap();
        let verb = track.clap_effects.remove(1);
        track.clap_effects.insert(0, verb);
        project.normalize_plugin_refs();
        assert_eq!(lane_slots(&project, track_id), vec![(0, 1), (2, 3), (1, 4)]);
        assert_eq!(
            project.track(track_id).unwrap().modulators[0].targets[0].slot,
            1
        );

        // Replace the instrument with a new plug-in: its lane is dropped.
        project.track_mut(track_id).unwrap().clap_instrument = Some(fx("other"));
        project.normalize_plugin_refs();
        assert_eq!(lane_slots(&project, track_id), vec![(2, 3), (1, 4)]);
    }

    #[test]
    fn normalizing_twice_changes_nothing_and_copies_nothing() {
        let (mut project, _) = setup();
        let before = project.clone();
        project.normalize_plugin_refs();
        assert_eq!(project, before);
        assert!(
            crate::Shared::ptr_eq(&project.tracks[0], &before.tracks[0]),
            "an already-normalized track stays shared"
        );
    }

    #[test]
    fn duplicated_configs_in_one_chain_get_distinct_uids() {
        let (mut project, track_id) = setup();
        let track = project.track_mut(track_id).unwrap();
        let copy = track.clap_effects[0].clone();
        track.clap_effects.push(copy);
        project.normalize_plugin_refs();
        let track = project.track(track_id).unwrap();
        let uids: Vec<u64> = track.clap_effects.iter().map(|c| c.uid).collect();
        let mut unique = uids.clone();
        unique.dedup();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), uids.len(), "{uids:?}");
        assert_eq!(
            lane_slots(&project, track_id),
            vec![(0, 1), (1, 2), (2, 3), (3, 4)],
            "lanes stay on the original, not the copy"
        );
    }

    #[test]
    fn unbound_lane_on_an_empty_slot_is_kept() {
        let mut project = Project::demo_4bar();
        let track_id = project.tracks[0].id;
        project
            .track_mut(track_id)
            .unwrap()
            .param_automation
            .push(lane(4, 1));
        project.normalize_plugin_refs();
        assert_eq!(lane_slots(&project, track_id), vec![(4, 1)]);
    }
}
