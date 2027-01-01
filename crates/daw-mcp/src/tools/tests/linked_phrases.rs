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
