use super::*;

#[test]
fn numeric_clip_names_work_without_implicitly_editing_a_different_clip() {
    let mut h = TestHost::default();
    let track = h.project.add_track("Names").unwrap();
    let create = |h: &mut TestHost, name: &str, tick, pitch| {
        call_tool(h, "write_midi_notes", &json!({
            "track":track,"clip_name":name,"clip_start":{"ticks":tick},"clip_length":{"ticks":960},
            "notes":[{"start":{"ticks":0},"duration":{"ticks":120},"pitch":pitch}]
        })).unwrap()["clip_id"].as_u64().unwrap()
    };
    let original = create(&mut h, "Original", 0, 53);
    let numeric = create(&mut h, "808", 960, 42);
    let colliding = create(&mut h, &original.to_string(), 1920, 84);
    let read = |h: &mut TestHost, clip| {
        call_tool(h, "get_clip_detail", &json!({"track":track,"clip":clip})).unwrap()["clip_id"]
            .as_u64()
            .unwrap()
    };
    assert_eq!(read(&mut h, json!("808")), numeric);
    assert_eq!(read(&mut h, json!(numeric.to_string())), numeric);
    assert_eq!(read(&mut h, json!(original)), original);
    assert_eq!(read(&mut h, json!(colliding)), colliding);
    let before = h.project.clone();
    let args =
        json!({"track":track,"clip":original.to_string(),"operation":"transpose","semitones":7});
    assert!(
        call_tool(&mut h, "transform_notes", &args)
            .unwrap_err()
            .contains("Ambiguous MIDI clip")
    );
    for dry_run in [false, true] {
        let err = call_tool(
            &mut h,
            "batch",
            &json!({"dry_run":dry_run,"actions":[
                {"tool":"set_track_mix","args":{"track":track,"pan":0.9}},
                {"tool":"transform_notes","args":args}
            ]}),
        )
        .unwrap_err();
        assert!(err.contains("JSON number"), "{err}");
    }
    assert_eq!(h.project, before);
    call_tool(
        &mut h,
        "transform_notes",
        &json!({"track":track,"clip_id":colliding,"operation":"transpose","semitones":7}),
    )
    .unwrap();
    assert_eq!(h.project.clip(track, original).unwrap().notes[0].pitch, 53);
    assert_eq!(h.project.clip(track, colliding).unwrap().notes[0].pitch, 91);
}

#[test]
fn numeric_track_names_cannot_redirect_edits_even_through_legacy_string_ids() {
    let mut h = TestHost::default();
    let numeric = h.project.add_track("808").unwrap();
    let other = h.project.add_track("Non-numeric").unwrap();
    let named = h.project.add_track(other.to_string()).unwrap();
    let pan = |h: &mut TestHost, track: Value, value| {
        call_tool(h, "set_track_mix", &json!({"track":track,"pan":value}))
    };
    pan(&mut h, json!("808"), 0.2).unwrap();
    pan(&mut h, json!(numeric.to_string()), 0.3).unwrap();
    let before = h.project.clone();
    let err = pan(&mut h, json!(other.to_string()), 0.73).unwrap_err();
    assert!(
        err.contains("Ambiguous track") && err.contains(&named.to_string()),
        "{err}"
    );
    assert_eq!(h.project, before);
    pan(&mut h, json!(named), 0.75).unwrap();
    assert_eq!(h.project.track(named).unwrap().pan, 0.75);
    assert_eq!(h.project.track(other).unwrap().pan, 0.0);
}
