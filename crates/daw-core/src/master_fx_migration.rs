//! Format 3: the master bus's built-in Delay / Reverb switches became
//! ordinary OverDAW Delay / Reverb plug-ins at the front of the master rack
//! (Architecture plan 6.3: one DSP implementation).
//!
//! The rack kernels are different algorithms, so a migrated project sounds
//! slightly different. Parameters map to the closest equivalent, and Mix is
//! chosen to keep the old **wet-to-dry ratio** (the perceived amount of
//! effect): the old delay mixed `dry·(1 − mix/2) + wet·mix` and the old
//! reverb `dry + 3·wet·mix`, while the rack kernels crossfade
//! `dry·(1 − m) + wet·m` (reverb wet scaled by 3).

use crate::model::{
    ClapPluginConfig, MAX_TRACK_EFFECTS, MasterDelayParams, MasterReverbParams, Project,
};

/// Bundle path of OverDAW's built-in CLAP plug-ins.
pub const BUILTIN_CLAP_BUNDLE: &str = "builtin:overdaw";
/// Built-in delay / reverb plug-in ids.
pub const BUILTIN_DELAY_ID: &str = "org.overdaw.delay";
pub const BUILTIN_REVERB_ID: &str = "org.overdaw.reverb";

/// A parameter-only state blob for an OverDAW built-in plug-in: `ODP1`,
/// little-endian `u32` count, then `(u32 id, f64 value)` pairs. With no
/// trailing extra section, loading it only sets these parameters (see
/// `daw_plugins::framework`; pinned by a test there).
#[must_use]
pub fn builtin_param_state(params: &[(u32, f64)]) -> Vec<u8> {
    let mut blob = Vec::with_capacity(8 + params.len() * 12);
    blob.extend_from_slice(b"ODP1");
    blob.extend_from_slice(&(params.len() as u32).to_le_bytes());
    for (id, value) in params {
        blob.extend_from_slice(&id.to_le_bytes());
        blob.extend_from_slice(&value.to_le_bytes());
    }
    blob
}

fn builtin(plugin_id: &str, name: &str, params: &[(u32, f64)]) -> ClapPluginConfig {
    ClapPluginConfig {
        bundle_path: BUILTIN_CLAP_BUNDLE.to_owned(),
        plugin_id: plugin_id.to_owned(),
        plugin_name: name.to_owned(),
        state_blob: builtin_param_state(params).into(),
        ..Default::default()
    }
}

/// The rack Delay equivalent of the old master delay settings.
fn delay_config(delay: MasterDelayParams) -> ClapPluginConfig {
    let mix = f64::from(delay.mix.clamp(0.0, 1.0));
    let ratio = mix / (1.0 - mix / 2.0);
    builtin(
        BUILTIN_DELAY_ID,
        "OverDAW Delay",
        &[
            (0, f64::from(delay.time_ms).clamp(10.0, 2_000.0)),
            (1, f64::from(delay.feedback).clamp(0.0, 0.95)),
            // No ping-pong and an open tone filter: closest to the old echo.
            (2, 0.0),
            (3, 20_000.0),
            (4, ratio / (1.0 + ratio)),
            // Older master echoes always used milliseconds and never ducked.
            (5, 0.0),
            (6, 0.0),
        ],
    )
}

/// The rack Reverb equivalent of the old master reverb settings.
fn reverb_config(reverb: MasterReverbParams) -> ClapPluginConfig {
    let mix = f64::from(reverb.mix.clamp(0.0, 1.0));
    builtin(
        BUILTIN_REVERB_ID,
        "OverDAW Reverb",
        &[
            (0, f64::from(reverb.size.clamp(0.0, 1.0))),
            (1, f64::from(reverb.damping.clamp(0.0, 1.0))),
            // The old reverb had no pre-delay and full stereo width.
            (2, 0.0),
            (3, 1.0),
            (4, mix / (1.0 + mix)),
        ],
    )
}

impl Project {
    /// Moves enabled legacy master Delay / Reverb switches onto the front of
    /// the master rack (delay, then reverb: their old processing order,
    /// both before every master insert) and clears the switches. Returns a
    /// load note when anything moved. Idempotent. Run after plug-in
    /// references are bound to uids, then normalize again so the new
    /// entries get uids and every slot is re-derived.
    pub(crate) fn migrate_master_builtin_fx(&mut self) -> Option<String> {
        let delay = std::mem::take(&mut self.master_delay);
        let reverb = std::mem::take(&mut self.master_reverb);
        let mut moved: Vec<ClapPluginConfig> = Vec::new();
        if delay.enabled {
            moved.push(delay_config(delay));
        }
        if reverb.enabled {
            moved.push(reverb_config(reverb));
        }
        if moved.is_empty() {
            return None;
        }
        let names: Vec<String> = moved
            .iter()
            .map(|cfg| cfg.plugin_name.trim_start_matches("OverDAW ").to_owned())
            .collect();
        let room = MAX_TRACK_EFFECTS.saturating_sub(self.master_effects.len());
        let dropped = moved.len().saturating_sub(room);
        moved.truncate(room);
        let kept = moved.len();
        self.master_effects.splice(0..0, moved);
        let mut note = format!(
            "moved the master {} switch{} onto the master rack as OverDAW plug-in{} \
             (the new versions sound slightly different)",
            names.join(" and "),
            if names.len() > 1 { "es" } else { "" },
            if names.len() > 1 { "s" } else { "" },
        );
        if dropped > 0 {
            note.push_str(&format!(
                "; {dropped} could not be added because the master rack is full ({kept} added)"
            ));
        }
        Some(note)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        MidiControlSource, MidiLearnSourceKind, MidiLearnTarget, MidiMapping, ParamLane,
    };

    fn params_of(cfg: &ClapPluginConfig) -> Vec<(u32, f64)> {
        let blob = &cfg.state_blob;
        assert_eq!(&blob[..4], b"ODP1");
        let count = u32::from_le_bytes(blob[4..8].try_into().unwrap()) as usize;
        (0..count)
            .map(|i| {
                let at = 8 + i * 12;
                (
                    u32::from_le_bytes(blob[at..at + 4].try_into().unwrap()),
                    f64::from_le_bytes(blob[at + 4..at + 12].try_into().unwrap()),
                )
            })
            .collect()
    }

    fn legacy_json(delay: bool, reverb: bool) -> String {
        let project = Project::demo_4bar();
        let mut value = serde_json::to_value(&project).unwrap();
        value["format_version"] = 2.into();
        value["master_delay"] = serde_json::json!({
            "enabled": delay, "time_ms": 500.0, "feedback": 0.5, "mix": 0.4
        });
        value["master_reverb"] = serde_json::json!({
            "enabled": reverb, "size": 0.8, "damping": 0.3, "mix": 0.25
        });
        value.to_string()
    }

    #[test]
    fn enabled_switches_become_front_rack_plugins_with_mapped_params() {
        let (project, notes) = Project::from_json_with_report(&legacy_json(true, true)).unwrap();
        assert_eq!(project.master_effects.len(), 2);
        let (delay, reverb) = (&project.master_effects[0], &project.master_effects[1]);
        assert_eq!(delay.plugin_id, BUILTIN_DELAY_ID);
        assert_eq!(reverb.plugin_id, BUILTIN_REVERB_ID);
        assert!(delay.is_valid() && reverb.is_valid());
        assert!(delay.uid != 0 && reverb.uid != 0 && delay.uid != reverb.uid);

        let delay_params = params_of(delay);
        assert_eq!(
            &delay_params[..4],
            &[(0, 500.0), (1, 0.5), (2, 0.0), (3, 20_000.0)]
        );
        // Old wet/dry ratio 0.4 / (1 - 0.2) = 0.5 -> m / (1 - m) = 0.5.
        assert_eq!(&delay_params[5..], &[(5, 0.0), (6, 0.0)]);
        let m = delay_params[4].1;
        assert!((m / (1.0 - m) - 0.5).abs() < 1e-6, "delay mix {m}");
        let reverb_params = params_of(reverb);
        assert!((reverb_params[0].1 - 0.8).abs() < 1e-6);
        // Old ratio 3·0.25 = 0.75 -> 3m / (1 - m) = 0.75.
        let m = reverb_params[4].1;
        assert!((3.0 * m / (1.0 - m) - 0.75).abs() < 1e-6, "reverb mix {m}");

        assert!(!project.master_delay.enabled && !project.master_reverb.enabled);
        assert!(
            notes.iter().any(|note| note.contains("Delay and Reverb")),
            "the user is told: {notes:?}"
        );
        assert_eq!(project.format_version, crate::model::CURRENT_FORMAT_VERSION);
        // Saving no longer writes the legacy switches, and reloading is a no-op.
        let json = project.to_json_pretty().unwrap();
        assert!(!json.contains("master_delay") && !json.contains("master_reverb"));
        let (again, notes) = Project::from_json_with_report(&json).unwrap();
        assert_eq!(again.master_effects, project.master_effects);
        assert!(notes.is_empty(), "{notes:?}");
    }

    #[test]
    fn disabled_switches_add_nothing() {
        let (project, notes) = Project::from_json_with_report(&legacy_json(false, false)).unwrap();
        assert!(project.master_effects.is_empty());
        assert!(notes.is_empty(), "{notes:?}");
        let (project, _) = Project::from_json_with_report(&legacy_json(false, true)).unwrap();
        assert_eq!(project.master_effects.len(), 1);
        assert_eq!(project.master_effects[0].plugin_id, BUILTIN_REVERB_ID);
    }

    #[test]
    fn existing_master_inserts_keep_their_automation_and_mappings() {
        let mut value: serde_json::Value = serde_json::from_str(&legacy_json(true, false)).unwrap();
        // A legacy (uid-less) master insert at slot 1 with automation and a
        // MIDI mapping that address it by slot only.
        let comp = ClapPluginConfig {
            bundle_path: BUILTIN_CLAP_BUNDLE.to_owned(),
            plugin_id: "org.overdaw.compressor".to_owned(),
            plugin_name: "OverDAW Compressor".to_owned(),
            ..Default::default()
        };
        value["master_effects"] = serde_json::to_value(vec![comp]).unwrap();
        let lane = ParamLane {
            slot: 1,
            param_id: 5,
            ..Default::default()
        };
        value["master_param_automation"] = serde_json::to_value(vec![lane]).unwrap();
        let mapping = MidiMapping {
            source: MidiControlSource {
                channel: 0,
                kind: MidiLearnSourceKind::Cc(20),
            },
            target: MidiLearnTarget::ClapParam {
                track_id: crate::model::MASTER_BUS_ID,
                slot: 1,
                param_id: 5,
                plugin_uid: 0,
            },
            min: 0.0,
            max: 1.0,
            invert: false,
        };
        value["midi_mappings"] = serde_json::to_value(vec![mapping]).unwrap();

        let project = Project::from_json(&value.to_string()).unwrap();
        let ids: Vec<&str> = project
            .master_effects
            .iter()
            .map(|cfg| cfg.plugin_id.as_str())
            .collect();
        assert_eq!(ids, vec![BUILTIN_DELAY_ID, "org.overdaw.compressor"]);
        let comp_uid = project.master_effects[1].uid;
        let lane = &project.master_param_automation[0];
        assert_eq!(
            (lane.slot, lane.plugin_uid),
            (2, comp_uid),
            "lane follows the compressor"
        );
        let MidiLearnTarget::ClapParam {
            slot, plugin_uid, ..
        } = project.midi_mappings[0].target
        else {
            panic!("mapping kept");
        };
        assert_eq!(
            (slot, plugin_uid),
            (2, comp_uid),
            "mapping follows the compressor"
        );
    }

    #[test]
    fn a_full_master_rack_reports_what_did_not_fit() {
        let mut value: serde_json::Value = serde_json::from_str(&legacy_json(true, true)).unwrap();
        let fill: Vec<ClapPluginConfig> = (0..MAX_TRACK_EFFECTS - 1)
            .map(|i| ClapPluginConfig {
                bundle_path: BUILTIN_CLAP_BUNDLE.to_owned(),
                plugin_id: format!("org.overdaw.eq{i}"),
                ..Default::default()
            })
            .collect();
        value["master_effects"] = serde_json::to_value(fill).unwrap();
        let (project, notes) = Project::from_json_with_report(&value.to_string()).unwrap();
        assert_eq!(project.master_effects.len(), MAX_TRACK_EFFECTS);
        assert_eq!(project.master_effects[0].plugin_id, BUILTIN_DELAY_ID);
        assert!(
            notes
                .iter()
                .any(|note| note.contains("1 could not be added")),
            "{notes:?}"
        );
    }
}
