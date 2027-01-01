//! Linked phrases through the public tools: a client can see links, one edit
//! reaches every copy once, and a preview shows what applying it will do.
use super::*;

fn linked() -> (TestHost, u64, [u64; 2]) {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    let t = h.project.add_track("Keys").unwrap();
    let a = h.project.add_clip(t, "Hook", 0, 3840).unwrap();
    h.project.add_note(t, a, 60, 90, 0, 480).unwrap();
    let b = call_tool(
        &mut h,
        "edit_clips",
        &json!({"track":t,"clip_id":a,"operation":"duplicate","position":{"ticks":7680}}),
    )
    .unwrap()["clip_id"]
        .as_u64()
        .unwrap();
    h.project.link_phrases(&[a, b]).unwrap();
    (h, t, [a, b])
}

fn pitches(h: &TestHost, t: u64, clip: u64) -> Vec<u8> {
    let clip = h.project.clip(t, clip).unwrap();
    clip.notes.iter().map(|n| n.pitch).collect()
}

#[test]
fn an_edit_names_the_copies_it_reached() {
    let (mut h, t, [a, b]) = linked();
    let detail = call_tool(&mut h, "get_clip_detail", &json!({"track":t,"clip_id":a})).unwrap();
    assert_eq!(detail["linked_with"], json!([b]));
    let r = call_tool(
        &mut h,
        "write_midi_notes",
        &json!({"track":t,"clip_id":a,"notes":[{"pitch":67,"start":"1.2.1","duration":"1/16"}]}),
    )
    .unwrap();
    assert_eq!(r["linked_phrases"]["also_changed"], json!([b]), "{r}");
    assert_eq!(pitches(&h, t, b), [60, 67]);
    assert_eq!(h.edits.undo_len(), 2, "the copy is part of the same step");
}

#[test]
fn a_duplicate_is_linked_until_it_is_made_independent() {
    let (mut h, t, [a, _]) = linked();
    let place = json!({"track":t,"clip_id":a,"operation":"duplicate","position":{"ticks":15360}});
    let copy = call_tool(&mut h, "edit_clips", &place).unwrap()["clip_id"].clone();
    let id = copy.as_u64().unwrap();
    assert_eq!(h.project.linked_copies(a).len(), 3);
    let free = json!({"track":t,"clip_id":copy,"operation":"make_independent"});
    call_tool(&mut h, "edit_clips", &free).unwrap();
    assert!(call_tool(&mut h, "edit_clips", &free).is_err());
    call_tool(
        &mut h,
        "transform_notes",
        &json!({"track":t,"clip":copy,"operation":"transpose","semitones":2}),
    )
    .unwrap();
    assert_eq!(pitches(&h, t, id), [62]);
    assert_eq!(pitches(&h, t, a), [60]);
}

#[test]
fn a_preview_includes_the_copies_and_applies_exactly_that() {
    let (mut h, t, [a, b]) = linked();
    let actions = json!([{"tool":"edit_clips","args":
        {"track":t,"clip_id":a,"operation":"split","position":{"ticks":1920}}}]);
    let r = call_tool(&mut h, "batch", &json!({"dry_run":true,"actions":actions})).unwrap();
    assert_eq!(r["linked_phrases"]["now_independent"], json!([a]), "{r}");
    assert!(r["warnings"].to_string().contains("independent"), "{r}");

    let actions = json!([{"tool":"write_midi_notes","args":
        {"track":t,"clip_id":a,"notes":[{"pitch":72,"start":"1.1.1","duration":"1/16"}]}}]);
    let r = call_tool(&mut h, "batch", &json!({"dry_run":true,"actions":actions})).unwrap();
    let after = h.preview.as_ref().unwrap().projects().1.clone();
    assert_eq!(after.clip(t, b).unwrap().notes.len(), 2);
    assert_eq!(pitches(&h, t, b), [60], "nothing changes before approval");
    call_tool(
        &mut h,
        "batch",
        &json!({"preview_id":r["preview_id"],"actions":actions}),
    )
    .unwrap();
    assert_eq!(h.project.tracks, after.tracks);
    assert_eq!(h.project.linked_copies(a), [a, b]);
}

fn attempt_glide(h: &mut TestHost, track: u64, clip: u64) -> Result<Value, String> {
    let note = h.project.clip(track, clip).unwrap().notes[0].id;
    call_tool(
        h,
        "write_pitch_glide",
        &json!({"track_id":track,"clip_id":clip,"note_id":note,
        "semitones":2,"duration_ticks":360,"steps":6,"edit_all_repeats":true}),
    )
}

#[test]
fn glide_protects_unrelated_harmony_at_a_linked_placement() {
    let (mut h, t, [a, b]) = linked();
    let harmony = h.project.add_clip(t, "Harmony", 7680 + 180, 900).unwrap();
    h.project.add_note(t, harmony, 76, 90, 0, 700).unwrap();
    assert!(
        attempt_glide(&mut h, t, b)
            .unwrap_err()
            .contains("overlaps")
    );
    let before = h.project.clone();
    let err = attempt_glide(&mut h, t, a).unwrap_err();
    assert!(err.contains("linked") && err.contains("overlaps"), "{err}");
    assert_eq!(before, h.project);
    assert!(h.preview.is_none());
    call_tool(
        &mut h,
        "edit_clips",
        &json!({"track":t,"clip_id":b,"operation":"make_independent"}),
    )
    .unwrap();
    let safe = attempt_glide(&mut h, t, a).unwrap();
    call_tool(
        &mut h,
        "apply_preview",
        &json!({"preview_id":safe["preview_id"]}),
    )
    .unwrap();
    assert_eq!(h.project.clip(t, a).unwrap().control_events.len(), 7);
    assert!(h.project.clip(t, b).unwrap().control_events.is_empty());
}

#[test]
fn glide_protects_a_linked_copies_final_partial_repeat_reset() {
    let (mut h, t, [a, b]) = linked();
    let copy = h.project.clip_mut(t, b).unwrap();
    copy.looped = true;
    copy.loop_length_ticks = Some(3840);
    copy.length_ticks = 3840 + 400;
    assert!(
        attempt_glide(&mut h, t, b)
            .unwrap_err()
            .contains("partial repeat")
    );
    let err = attempt_glide(&mut h, t, a).unwrap_err();
    assert!(
        err.contains("linked") && err.contains("partial repeat"),
        "{err}"
    );
    // Finishing the repeat gives the neutral reset room: all copies still follow.
    h.project.clip_mut(t, b).unwrap().length_ticks = 3840 + 481;
    let safe = attempt_glide(&mut h, t, a).unwrap();
    call_tool(
        &mut h,
        "apply_preview",
        &json!({"preview_id":safe["preview_id"]}),
    )
    .unwrap();
    for id in [a, b] {
        let events = &h.project.clip(t, id).unwrap().control_events;
        assert_eq!(events.len(), 7);
        assert_eq!((events[6].tick, events[6].value), (480, 0));
    }
}
