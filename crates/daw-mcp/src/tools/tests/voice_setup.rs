use super::*;

// An agent can use the exact same patch at creation time and after a track exists.
// Unknown/mistyped parameters and unreachable preset/parameter maps must never
// create a track that deceptively plays a different sound.
#[test]
fn voice_setup_rejects_silently_lost_tone_and_leaves_no_partial_edits() {
    let mut host = TestHost::default();
    let before = host.project.clone();
    for (args, key) in [
        (
            json!({"synth_patch":{"attack_second":0.72}}),
            "attack_second",
        ),
        (json!({"synth_patch":{"attack_secs":"0.72"}}), "attack_secs"),
        (
            json!({"synth_patch":{"filter_enabled":"true"}}),
            "filter_enabled",
        ),
        (json!({"synth_patch":{"gain":2.0}}), "gain"),
        (json!({"preset":"Warm Tine"}), "plugin"),
        (json!({"params":{"drive":0.5}}), "plugin"),
    ] {
        let err = call_tool(&mut host, "create_track", &args).unwrap_err();
        assert!(err.contains(key), "{args}: {err}");
        for preview in [false, true] {
            let err = call_tool(
                &mut host,
                "batch",
                &json!({
                    "dry_run":preview,"actions":[
                        {"tool":"create_track","args":{"name":"Should not exist"}},
                        {"tool":"create_track","args":args}
                    ]
                }),
            )
            .unwrap_err();
            assert!(err.contains(key), "{args}: {err}");
        }
        assert_eq!(host.project, before);
        assert!(host.preview.is_none());
    }
}

#[test]
fn voice_setup_preserves_valid_inline_settings_and_matches_direct_patch() {
    let mut host = TestHost::default();
    let patch = json!({"waveform":" SAWTOOTH ","gain":0.21,"attack_secs":0.7,
        "decay_secs":0.17,"sustain_level":0.32,"release_secs":0.41,
        "filter_enabled":true,"filter_cutoff_hz":420.0,"filter_resonance":0.5});
    let inline = call_tool(
        &mut host,
        "create_track",
        &json!({"name":"Inline","synth_patch":patch}),
    )
    .unwrap()["track_id"]
        .as_u64()
        .unwrap();
    let plain =
        call_tool(&mut host, "create_track", &json!({"name":"Manual"})).unwrap()["track_id"]
            .as_u64()
            .unwrap();
    let mut targeted = patch.clone();
    targeted["track"] = json!(plain);
    call_tool(&mut host, "set_synth_patch", &targeted).unwrap();
    let a = host.project.track(inline).unwrap();
    let b = host.project.track(plain).unwrap();
    assert_eq!(a.patch, b.patch);
    assert_eq!(a.filter, b.filter);
    assert_eq!(a.patch.waveform, Waveform::Saw);
    assert_eq!(a.patch.adsr.attack_secs, 0.7);
    assert!(a.filter.enabled);
    assert_eq!(a.filter.cutoff_hz, 420.0);
    assert!(
        call_tool(
            &mut host,
            "create_track",
            &json!({"plugin":"fm-keys","preset":"Warm Tine"})
        )
        .is_ok()
    );
}
