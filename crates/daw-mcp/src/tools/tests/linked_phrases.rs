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

#[test]
fn listening_between_choices_does_not_break_a_protected_revision() {
    let (mut h, t, [_, b]) = linked();
    let vocal = h.project.add_track("Vocal").unwrap();
    let independent =
        json!({"tool":"edit_clips","args":{"track":t,"clip_id":b,"operation":"make_independent"}});
    let parent = call_tool(
        &mut h,
        "batch",
        &json!({"dry_run":true,"keep_previous":true,"preserve":{"track_ids":[vocal],"ranges":[[0,3840]]},
            "actions":[independent,{"tool":"edit_midi_notes","args":{"track":t,"clip_id":b,"all":true,"velocity":110}}]}),
    )
    .unwrap();
    // The musician plays the song from the middle before asking for less.
    h.project.transport.playing = true;
    h.project.transport.playhead_tick = 5000;
    let child = call_tool(
        &mut h,
        "revise_dynamics",
        &json!({"preview_id":parent["preview_id"],"track":t,"start_tick":7680,"end_tick":11520,"velocity_delta":-6}),
    )
    .unwrap();
    assert_eq!(child["preserve"]["track_ids"], json!([vocal]));
    call_tool(
        &mut h,
        "apply_preview",
        &json!({"preview_id":child["preview_id"]}),
    )
    .unwrap();
    assert_eq!(h.project.clip(t, b).unwrap().notes[0].velocity, 104);
    assert_eq!(h.project.transport.playhead_tick, 5000);
}

#[test]
fn protect_first_return_after_link_propagation() {
    let (mut h, t, [a, b]) = linked();
    let original = h.project.clone();
    let args = json!({"dry_run":true,"keep_previous":true,"preserve":{"ranges":[[0,3840]]},
        "actions":[{"tool":"write_midi_notes","args":{"track":t,"clip_id":b,"notes":[{"pitch":70,"start":"1.2.1","duration":"1/16"}]}}]});
    assert!(
        call_tool(&mut h, "batch", &args)
            .unwrap_err()
            .contains("preservation_conflict")
    );
    assert!(h.preview.is_none());
    assert_eq!(h.project, original);
    let mut free = args;
    free["actions"].as_array_mut().unwrap().insert(
        0,
        json!({"tool":"edit_clips","args":{"track":t,"clip_id":b,"operation":"make_independent"}}),
    );
    call_tool(&mut h, "batch", &free).unwrap();
    assert_eq!(
        h.preview.as_ref().unwrap().projects().1.clip(t, a),
        original.clip(t, a)
    );
    assert_eq!(h.project, original);
}

#[test]
fn planning_uses_the_freeze_print_instead_of_parked_source_clips() {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    h.project.markers.clear();
    let track = h.project.add_track("Terrace chimes").unwrap();
    h.project.add_section(0, "Steps");
    let entry = h.project.add_section(3840, "Landing");
    let midi = h.project.add_clip(track, "Pulse", 0, 7680).unwrap();
    h.project.add_note(track, midi, 66, 90, 3840, 480).unwrap();
    let audio = h
        .project
        .add_audio_clip(track, "Bell", "bell.wav", 3840, 1920)
        .unwrap();
    let brief = |h: &mut TestHost| {
        call_tool(
            h,
            "plan_arrangement",
            &json!({"track":track,"marker_id":entry,"goal":"lift"}),
        )
        .unwrap()["brief"]["tracks"][0]
            .clone()
    };
    let live = brief(&mut h);
    assert_eq!(live["clips"][0]["clip_id"], midi);
    assert_eq!(live["clips"][1]["clip_id"], audio);
    assert_eq!(live["target"]["note_attacks"], 1);
    let print = h
        .project
        .add_audio_clip(track, "Frozen", "print.wav", 0, 7680)
        .unwrap();
    let t = h.project.track_mut(track).unwrap();
    t.frozen = t.audio_clips.pop();
    let frozen = brief(&mut h);
    assert_eq!(frozen["target"]["note_attacks"], 0);
    assert_eq!(frozen["target"]["audio_clip_spans"], 1);
    assert_eq!(
        frozen["clips"],
        json!([{"clip_id":print,"kind":"audio","muted":false,"range_ticks":[0,7680],"linked_copies":[]}])
    );
    assert_eq!(frozen["clips_limited"], false);
    assert_eq!(frozen["frozen"], true);
    h.project.track_mut(track).unwrap().frozen = None;
    assert_eq!(brief(&mut h), live);
}

#[test]
fn chorus_brief_two_options_and_a_gentler_child() {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    h.project.markers.clear();
    let vocal = h.project.add_track("Vocal").unwrap();
    let hook = h.project.add_track("Hook").unwrap();
    let t = h.project.add_track("Backing").unwrap();
    let first = h.project.add_section(0, "Chorus");
    let second = h.project.add_section(3840, "Chorus");
    let mut target = 0;
    for track in [t, vocal, hook] {
        let clip = h.project.add_clip(track, "Phrase", 0, 7680).unwrap();
        for tick in [0, 3840] {
            h.project.add_note(track, clip, 62, 80, tick, 240).unwrap();
        }
        if track == t {
            target = clip;
        }
    }
    let original = h.project.clone();
    let plan = call_tool(
        &mut h,
        "plan_arrangement",
        &json!({"marker_id":second,"compare_to":first,"goal":"lift","groove_reference_track":t}),
    )
    .unwrap();
    assert_eq!(plan["brief"]["reference"]["marker_id"], first);
    assert_eq!(plan["brief"]["journal"]["available"], false);
    assert_eq!(plan["brief"]["groove_reference_track"], t);
    let stage = |h: &mut TestHost, vel, track, clip| {
        call_tool(
            h,
            "batch",
            &json!({
        "dry_run":true,"keep_previous":true,"preserve":{"track_ids":[vocal,hook],"ranges":[[0,3840]]},
        "actions":[{"tool":"edit_midi_notes","args":{"track":track,"clip_id":clip,"start_from":"2.1.1","velocity":vel}}]}),
        )
    };
    let a = stage(&mut h, 92, t, target).unwrap();
    let b = stage(&mut h, 100, t, target).unwrap();
    let lead = h.project.track(vocal).unwrap().clips[0].id;
    assert!(
        stage(&mut h, 90, vocal, lead)
            .unwrap_err()
            .contains("preservation_conflict")
    );
    let c=call_tool(&mut h,"revise_dynamics",&json!({"preview_id":b["preview_id"],"track":t,"start_tick":3840,"end_tick":7680,"velocity_delta":-5})).unwrap();
    assert_eq!(c["parent_preview_id"], b["preview_id"]);
    assert_ne!(a["preview_id"], b["preview_id"]);
    assert_ne!(c["preview_id"], b["preview_id"]);
    assert_eq!(
        call_tool(&mut h, "get_overdaw_context", &json!({})).unwrap()["previews"]["pending"],
        3
    );
    assert_eq!(h.project, original);
    call_tool(
        &mut h,
        "apply_preview",
        &json!({"preview_id":c["preview_id"]}),
    )
    .unwrap();
    assert_eq!(h.project.track(vocal), original.track(vocal));
    assert_eq!(h.project.track(hook), original.track(hook));
    let notes = &h.project.clip(t, target).unwrap().notes;
    assert_eq!((notes[0].velocity, notes[1].velocity), (80, 95));
    assert_eq!(h.edits.undo_len(), 1);
    call_tool(&mut h, "undo", &json!({})).unwrap();
    assert_eq!(h.project.tracks, original.tracks);
}

#[test]
fn ensemble_does_not_move_its_linked_guide_to_chase_its_own_offset() {
    let (mut h, t, [follower, guide]) = linked();
    // Two unison instruments, 25 ms apart at 120 BPM. The guide stays put.
    h.project.clip_mut(t, guide).unwrap().start_tick = 48;
    let req = json!({"parts":[{"track":t,"clip_id":follower,"role":"keys",
        "follow":{"track":t,"clip_id":guide,"behavior":"lock","strength":1.0,"window_ms":35}}]});
    let before = h.project.clone();
    let err = call_tool(&mut h, "stage_ensemble", &req)
        .expect_err("following must not also move the linked guide");
    assert!(
        err.contains("linked") && err.contains("independent"),
        "{err}"
    );
    assert_eq!(h.project, before);
    assert!(h.preview.is_none());
    call_tool(
        &mut h,
        "edit_clips",
        &json!({"track":t,"clip_id":follower,
        "operation":"make_independent"}),
    )
    .unwrap();
    let independent = call_tool(&mut h, "stage_ensemble", &req).unwrap();
    call_tool(
        &mut h,
        "apply_preview",
        &json!({"preview_id":independent["preview_id"]}),
    )
    .unwrap();
    let absolute = |c| {
        let clip = h.project.clip(t, c).unwrap();
        clip.start_tick + clip.notes[0].start_tick
    };
    assert_eq!((absolute(follower), absolute(guide)), (48, 48));
}

#[test]
fn a_separately_targeted_phrase_cannot_move_an_ensemble_guide_indirectly() {
    let (mut h, t, [guide, other_target]) = linked();
    // Leave room for the driving feel to advance this shared attack.
    for clip in [guide, other_target] {
        h.project.clip_mut(t, clip).unwrap().notes[0].start_tick = 120;
    }
    let other_track = h.project.add_track("Bass").unwrap();
    let follower = h.project.add_clip(other_track, "Reply", 0, 3840).unwrap();
    h.project
        .add_note(other_track, follower, 44, 68, 152, 90)
        .unwrap();
    let req = json!({"feel":"driving","parts":[
        {"track":other_track,"clip_id":follower,"role":"bass",
            "follow":{"track":t,"clip_id":guide,"behavior":"lock"}},
        {"track":t,"clip_id":other_target,"role":"keys"}]});
    let before = h.project.clone();
    let err = call_tool(&mut h, "stage_performance", &req)
        .expect_err("one target must not move another part's guide through a linked clip");
    assert!(err.contains("linked"), "{err}");
    assert_eq!(h.project, before);
    assert!(h.preview.is_none());
}

#[test]
fn a_fixed_kick_on_a_separate_linked_kit_remains_a_valid_guide() {
    let (mut h, t, [guide, edited_kit]) = linked();
    call_tool(
        &mut h,
        "write_midi_notes",
        &json!({"track":t,"clip_id":guide,"mode":"replace",
        "notes":[{"pitch":36,"start":{"ticks":100},"duration":{"ticks":60}},
                 {"pitch":38,"start":{"ticks":960},"duration":{"ticks":90}}]}),
    )
    .unwrap();
    let bass = h.project.add_track("Bass").unwrap();
    let reply = h.project.add_clip(bass, "Reply", 0, 3840).unwrap();
    h.project.add_note(bass, reply, 47, 90, 125, 100).unwrap();
    let req = json!({"feel":"driving","parts":[
        {"track":bass,"clip_id":reply,"role":"bass","follow":{"track":t,"clip_id":guide,
            "pitch":36,"behavior":"lock","strength":1.0,"window_ms":35}},
        {"track":t,"clip_id":edited_kit,"role":"drums"}]});
    let plan = call_tool(&mut h, "stage_performance", &req).unwrap();
    call_tool(
        &mut h,
        "apply_preview",
        &json!({"preview_id":plan["preview_id"]}),
    )
    .unwrap();
    let kit = h.project.clip(t, guide).unwrap();
    assert_eq!(
        kit.notes.iter().find(|n| n.pitch == 36).unwrap().start_tick,
        100
    );
    assert_ne!(
        kit.notes.iter().find(|n| n.pitch == 38).unwrap().start_tick,
        960
    );
    assert_eq!(
        h.project.clip(bass, reply).unwrap().notes[0].start_tick,
        100
    );
}
