//! Production shortcuts expand into ordinary, reviewable native edits.
use super::*;

pub(super) fn check_route(p: &Project, target: u64, source: u64) -> Result<(), String> {
    check_dependency(p, target, source, false)
}

/// A new output or send can close the very same detector loop as mounting the
/// insert last. Purely audio routing remains the responsibility of Project.
pub(super) fn check_audio_route(p: &Project, target: u64, source: u64) -> Result<(), String> {
    // The core already checks ordinary bus/send loops. Don't walk the graph
    // a second time in a session without any external detector edges.
    if !p.tracks.iter().any(|t| {
        t.clap_effects
            .iter()
            .any(|fx| fx.sidechain_track_id.is_some())
            || t.modulators.iter().any(|m| {
                matches!(
                    &m.source,
                    daw_core::ModSource::EnvFollower {
                        source_track_id: Some(_),
                        ..
                    }
                )
            })
    }) {
        return Ok(());
    }
    check_dependency(p, target, source, true)
}

fn check_dependency(
    p: &Project,
    target: u64,
    source: u64,
    require_detector: bool,
) -> Result<(), String> {
    if p.track(source).is_none() {
        return Err("Unknown source track".into());
    }
    // Keep both states: a second path to the same upstream bus may contain
    // a detector edge even if the first one contained only audio edges.
    let mut stack = vec![(source, false)];
    let mut seen = std::collections::HashSet::new();
    while let Some((id, via_detector)) = stack.pop() {
        if id == target && (via_detector || !require_detector) {
            let message = if require_detector {
                "This route creates a cycle through an existing detector"
            } else {
                "This connection creates a routing cycle"
            };
            return Err(message.into());
        }
        if !seen.insert((id, via_detector)) {
            continue;
        }
        // A follower can outlive the track it listened to. The engine reads
        // that as silence, so a missing track further up feeds nothing.
        let Some(t) = p.track(id) else {
            continue;
        };
        if t.is_vca() && !require_detector {
            return Err("A VCA has no audio detector output".into());
        }
        stack.extend(
            t.clap_effects
                .iter()
                .filter_map(|fx| fx.sidechain_track_id.map(|s| (s, true))),
        );
        for m in &t.modulators {
            if let daw_core::ModSource::EnvFollower {
                source_track_id: Some(s),
                ..
            } = &m.source
            {
                stack.push((*s, true));
            }
        }
        stack.extend(
            p.tracks
                .iter()
                .filter(|x| {
                    x.output_bus == Some(id)
                        || x.sends
                            .iter()
                            .any(|s| s.return_id == id && (!require_detector || s.level > 0.0))
                        || x.send_automation
                            .iter()
                            .any(|s| s.return_id == id && (!require_detector || s.lane.enabled))
                })
                .map(|x| (x.id, via_detector)),
        );
    }
    Ok(())
}
pub(super) fn stage(
    host: &mut impl LiveHostBackend,
    a: &Map<String, Value>,
) -> Result<Value, String> {
    let id = a["target_track"].as_u64().ok_or("target_track required")?;
    let track = host.project().track(id).ok_or("Unknown target")?;
    if track.is_vca() || track.is_frozen() {
        return Err("Select an unfrozen audio target".into());
    }
    let trigger = a.get("trigger_track").and_then(Value::as_u64);
    let num = |s: &str, v: f64| a.get(s).and_then(Value::as_f64).unwrap_or(v);
    let workflow = a["workflow"].as_str().ok_or("workflow required")?;
    let allowed: &[&str] = match workflow {
        "shared_room" => &["trigger_track", "send"],
        "transient" => &["attack_db", "sustain_db", "sensitivity", "output_db"],
        "bus_compression" => &["threshold_db", "attack_ms", "release_ms"],
        _ => &[
            "trigger_track",
            "frequency_hz",
            "key_hz",
            "threshold_db",
            "attack_ms",
            "hold_ms",
            "release_ms",
            "maximum_reduction_db",
            "lookahead_ms",
        ],
    };
    if let Some(key) = a.keys().find(|s| {
        !matches!(s.as_str(), "target_track" | "workflow") && !allowed.contains(&s.as_str())
    }) {
        return Err(format!("{key} does not apply to {workflow}"));
    }
    let mount = |plugin: &str, params: Value| json!({"tool":"mount_plugin","args":{"track":id,"slot":"effect","plugin":plugin,"params":params}});
    let action = match workflow {
        "shared_room" => {
            let room = trigger
                .and_then(|s| host.project().track(s))
                .filter(|t| {
                    t.is_return()
                        && t.clap_effects
                            .iter()
                            .any(|fx| fx.plugin_id == daw_plugins::REVERB_ID && !fx.bypassed)
                })
                .ok_or("trigger_track must be an existing reverb return")?;
            check_route(host.project(), room.id, id)?;
            json!({"tool":"set_track_mix","args":{"track":id,"sends":[{"return_id":room.id,"level":num("send",0.12)}]}})
        }
        "bus_compression" => mount(
            "compressor",
            json!({"Threshold":num("threshold_db",-16.),"Ratio":2,"Attack":num("attack_ms",25.),"Release":num("release_ms",140.)}),
        ),
        "transient" => mount(
            "transient_shaper",
            json!({"Attack":num("attack_db",-2.),"Sustain":num("sustain_db",0.),"Sensitivity":num("sensitivity",0.5),"Output":num("output_db",0.)}),
        ),
        _ => {
            if matches!(workflow, "duck" | "kick_bass") && trigger.is_none() {
                return Err("Specify trigger_track".into());
            }
            let (mut lo, mut hi): (f64, f64) = match workflow {
                "vocal_space" => (900., 4000.),
                "harshness" => (3000., 8000.),
                _ => (40., 115.),
            };
            if let Some(v) = a.get("frequency_hz") {
                lo = v[0].as_f64().ok_or("Lower Hz required")?;
                hi = v[1].as_f64().ok_or("Upper Hz required")?;
            }
            if hi <= lo {
                return Err("Use increasing frequency bounds".into());
            }
            let center = (lo * hi).sqrt();
            let q = center / (hi - lo);
            if !(0.2..=16.).contains(&q) {
                return Err("Choose bounds with Q between 0.2 and 16".into());
            }
            let plugin = if num("lookahead_ms", 0.) == 5. {
                "dynamic_eq_ahead"
            } else {
                "dynamic_eq"
            };
            let mut action = mount(
                plugin,
                json!({"Frequency":center,"Q":q,"Threshold":num("threshold_db",-28.),"Max reduction":num("maximum_reduction_db",2.5),
                "Attack":num("attack_ms",2.),"Hold":num("hold_ms",20.),"Release":num("release_ms",110.),"Key frequency":num("key_hz",0.)}),
            );
            if let Some(source) = trigger {
                action["args"]["sidechain_source"] = json!(source);
            }
            action
        }
    };
    let mut result=handle_batch(host,json!({"dry_run":true,"keep_previous":true,"label":format!("Mix · {workflow}"),"actions":[action]}).as_object().unwrap())?;
    result["proposed_edit"] = action;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compressor_schema_respects_the_native_controls_without_limiting_eq() {
        let valid = |args: Value| {
            crate::validate::validate_tool_args("stage_mix", args.as_object().unwrap()).is_ok()
        };
        for (key, value) in [
            ("attack_ms", 150),
            ("threshold_db", -70),
            ("release_ms", 1500),
            ("release_ms", 5),
        ] {
            let mut args = json!({"workflow":"bus_compression","target_track":1});
            args[key] = json!(value);
            assert!(!valid(args.clone()));
            args["workflow"] = json!("harshness");
            assert!(valid(args));
        }
        assert!(valid(
            json!({"workflow":"bus_compression","target_track":1,"attack_ms":100,"threshold_db":-60,"release_ms":1000})
        ));
    }

    #[test]
    fn selective_duck_is_staged_reversible_and_acyclic() {
        let mut h = tests_host();
        let before = h.project.clone();
        let (a, b) = (before.tracks[0].id, before.tracks[1].id);
        let proposal=call_tool(&mut h,"stage_mix",&json!({"workflow":"kick_bass","trigger_track":a,"target_track":b,"frequency_hz":[45,120]})).unwrap();
        assert_eq!(h.project, before);
        call_tool(
            &mut h,
            "apply_preview",
            &json!({"preview_id":proposal["preview_id"]}),
        )
        .unwrap();
        let fx = &h.project.track(b).unwrap().clap_effects[0];
        assert_eq!(fx.plugin_id, daw_plugins::DYNAMIC_EQ_ID);
        assert_eq!(fx.sidechain_track_id, Some(a));
        assert!(
            call_tool(
                &mut h,
                "stage_mix",
                &json!({"workflow":"duck","trigger_track":b,"target_track":a})
            )
            .is_err()
        );
        call_tool(&mut h, "undo", &json!({})).unwrap();
        assert_eq!(h.project, before);
    }
    #[test]
    fn a_source_that_followed_a_deleted_track_still_drives_a_sidechain() {
        let mut h = tests_host();
        let (kick, bass) = (h.project.tracks[0].id, h.project.tracks[1].id);
        let gone = h.project.add_track("Gone").unwrap();
        let follower = daw_core::TrackModulator {
            source: daw_core::ModSource::EnvFollower {
                source_track_id: Some(gone),
                attack_ms: 5.,
                release_ms: 50.,
            },
            targets: vec![],
        };
        let kick_track = h.project.track_mut(kick).unwrap();
        kick_track.modulators.push(follower);
        let mount = json!({"track":bass,"plugin":"compressor","slot":"effect"});
        call_tool(&mut h, "mount_plugin", &mount).unwrap();
        assert!(h.project.delete_track(gone));
        let route = json!({"track":bass,"source_track":kick});
        call_tool(&mut h, "set_sidechain", &route).unwrap();
        let fx = &h.project.track(bass).unwrap().clap_effects[0];
        assert_eq!(fx.sidechain_track_id, Some(kick));
        // The deleted track itself is still not a source, nor is a cycle.
        assert!(check_route(&h.project, bass, gone).is_err());
        assert!(check_route(&h.project, kick, bass).is_err());
    }
    #[test]
    fn adding_bus_or_return_after_its_detector_cannot_create_feedback() {
        let mut h = tests_host();
        let bass = h.project.tracks[0].id;
        let drums = h.project.tracks[1].id;
        let group = h.project.add_group_track("Pulse").unwrap();
        let room = h.project.add_return_track("Room").unwrap();
        assert!(h.project.set_output_bus(drums, Some(group)));
        call_tool(
            &mut h,
            "mount_plugin",
            &json!({"track":bass,"plugin":"compressor","slot":"effect","sidechain_source":group}),
        )
        .unwrap();
        let keyed = h.project.clone();
        let route = json!({"track":bass,"output_bus":group});
        assert!(call_tool(&mut h, "set_track_mix", &route).is_err());
        assert_eq!(h.project, keyed);
        // A different, ordinary downstream bus is valid. Disconnecting the detector
        // also makes the same original output legal.
        let other = h.project.add_group_track("Keys").unwrap();
        call_tool(
            &mut h,
            "set_track_mix",
            &json!({"track":bass,"output_bus":other}),
        )
        .unwrap();
        call_tool(
            &mut h,
            "set_sidechain",
            &json!({"track":bass,"source_track":null}),
        )
        .unwrap();
        call_tool(&mut h, "set_track_mix", &route).unwrap();
        assert_eq!(h.project.track(bass).unwrap().output_bus, Some(group));

        // A silent pre-fader tap is only configuration. Raising it to an audible
        // level after setting the room as detector must not close a cycle either.
        call_tool(
            &mut h,
            "set_sidechain",
            &json!({"track":bass,"source_track":room}),
        )
        .unwrap();
        let send =
            |level| json!({"track":bass, "sends":[{"return":room,"level":level,"pre_fader":true}]});
        call_tool(&mut h, "set_track_mix", &send(0.0)).unwrap();
        let silent_tap = h.project.clone();
        assert!(call_tool(&mut h, "set_track_mix", &send(0.1)).is_err());
        assert_eq!(h.project, silent_tap);
        call_tool(
            &mut h,
            "set_track_mix",
            &json!({"track":drums,"sends":[{"return":room,"level":0.12}]}),
        )
        .unwrap();
    }

    fn tests_host() -> super::super::tests::TestHost {
        let mut h = super::super::tests::TestHost::default();
        h.project.add_track("Bass").unwrap();
        h
    }
}
