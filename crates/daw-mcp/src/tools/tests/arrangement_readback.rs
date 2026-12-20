use super::*;

fn setup() -> (TestHost, u64, u64, u64) {
    let mut h = TestHost::default();
    h.project.markers.clear();
    h.project.tracks.truncate(1);
    let t = &mut h.project.tracks[0];
    t.clips.clear();
    t.audio_clips.clear();
    t.clap_instrument = None;
    t.midi_output_channel = 0;
    let t = t.id;
    let a = h.project.add_section(0, "Cell");
    let b = h.project.add_section(3840, "Reply");
    (h, t, a, b)
}

#[test]
fn returning_phrase_finds_displaced_transposition_and_reports_pickup_hold() {
    let (mut h, t, a, b) = setup();
    let c = h.project.add_clip(t, "Across the marker", 0, 7680).unwrap();
    for (at, delta) in [(120, 0), (4320, 5)] {
        for (i, (gap, pitch)) in [(0, 60), (420, 67), (840, 65), (1440, 62)]
            .into_iter()
            .enumerate()
        {
            h.project
                .add_note(t, c, pitch + delta, 70 + i as u8, at + gap, 150)
                .unwrap();
        }
    }
    h.project.add_note(t, c, 48, 100, 3600, 600).unwrap(); // one lead-in, not a downbeat attack
    let before = h.project.clone();
    let legacy = call_tool(&mut h, "list_sections", &json!({})).unwrap();
    assert!(legacy.is_array());
    let x = call_tool(
        &mut h,
        "list_sections",
        &json!({"marker_id":b,"compare_to":a,"track":t}),
    )
    .unwrap();
    let row = &x["tracks"][0];
    assert_eq!(row["returning_phrase"]["source_tick"], 120);
    assert_eq!(row["returning_phrase"]["target_tick"], 4320);
    assert_eq!(row["returning_phrase"]["transpose_semitones"], 5);
    assert_eq!(row["target"]["last_attack_preceding_bar"]["tick"], 3600);
    assert_eq!(row["target"]["notes_held_across_entry"], 1);
    assert_eq!(row["target"]["note_attacks"], 4);
    assert_eq!(h.project, before);
}

#[test]
fn repeated_chord_attacks_or_drums_do_not_invent_melodic_returns() {
    let (mut h, t, a, b) = setup();
    let c = h.project.add_clip(t, "Two chords", 0, 7680).unwrap();
    for at in [0, 3840] {
        for i in 0..4 {
            for p in [60, 65] {
                h.project
                    .add_note(t, c, p + i, 80, at + u64::from(i) * 240, 100)
                    .unwrap();
            }
        }
    }
    let read = |h: &mut TestHost| {
        call_tool(h, "list_sections", &json!({"marker_id":b,"compare_to":a})).unwrap()
    };
    assert!(read(&mut h)["tracks"][0]["returning_phrase"].is_null());
    h.project
        .clip_mut(t, c)
        .unwrap()
        .notes
        .retain(|n| n.pitch < 65);
    assert!(read(&mut h)["tracks"][0]["returning_phrase"].is_object());
    for n in &mut h.project.clip_mut(t, c).unwrap().notes {
        n.channel = Some(9);
    }
    assert!(read(&mut h)["tracks"][0]["returning_phrase"].is_null());
}

#[test]
fn loops_mixed_meter_frozen_audio_and_muted_clips_use_arranged_windows() {
    let (mut h, t, a, b) = setup();
    h.project.signature_points.push(daw_core::SignaturePoint {
        tick: 3840,
        signature: TimeSignature {
            numerator: 3,
            denominator: 4,
        },
    });
    let c = h.project.add_clip(t, "Loop", 0, 6720).unwrap();
    h.project.add_note(t, c, 60, 90, 0, 200).unwrap();
    let clip = h.project.clip_mut(t, c).unwrap();
    clip.looped = true;
    clip.loop_length_ticks = Some(960);
    let audio = h
        .project
        .add_audio_clip(t, "Crossing", "not-read.wav", 3600, 1000)
        .unwrap();
    let read = |h: &mut TestHost| {
        call_tool(h, "list_sections", &json!({"marker_id":b,"compare_to":a})).unwrap()
    };
    let r = read(&mut h);
    assert_eq!(r["section"]["end_tick"], 6720);
    let row = &r["tracks"][0];
    assert_eq!(row["reference"]["note_attacks"], 4);
    assert_eq!(row["target"]["note_attacks"], 3);
    assert_eq!(row["target"]["audio_spans_across_entry"], 1);
    h.project.clip_mut(t, c).unwrap().muted = true;
    assert_eq!(read(&mut h)["tracks"][0]["target"]["note_attacks"], 0);
    h.project.clip_mut(t, c).unwrap().muted = false;
    let frozen = h.project.audio_clip(t, audio).unwrap().clone();
    h.project.track_mut(t).unwrap().frozen = Some(frozen);
    let r = read(&mut h);
    assert_eq!(r["tracks"][0]["target"]["note_attacks"], 0);
    assert_eq!(r["tracks"][0]["target"]["audio_clip_spans"], 1);
}

#[test]
fn sections_are_not_invented_and_limited_scans_never_claim_absence() {
    let (mut h, t, a, b) = setup();
    assert!(call_tool(&mut h, "list_sections", &json!({"compare_to":a})).is_err());
    assert!(
        call_tool(
            &mut h,
            "list_sections",
            &json!({"marker_id":b,"compare_to":99_999})
        )
        .is_err()
    );
    let c = h
        .project
        .add_clip(t, "Long dense repetitive source", 0, 3840 * 70)
        .unwrap();
    h.project.add_note(t, c, 60, 90, 0, 1).unwrap();
    let clip = h.project.clip_mut(t, c).unwrap();
    clip.looped = true;
    clip.loop_length_ticks = Some(1);
    let r = call_tool(
        &mut h,
        "list_sections",
        &json!({"marker_id":b,"compare_to":a}),
    )
    .unwrap();
    assert_eq!(r["section"]["complete_span"], false);
    assert_eq!(r["tracks"][0]["target"]["work_limited"], true);
    assert!(r["tracks"][0]["target"]["attacks_per_quarter"].is_null());
}

#[test]
fn proportional_time_is_reported_but_an_unrelated_rhythm_is_not_a_return() {
    let (mut h, t, a, b) = setup();
    let c = h.project.add_clip(t, "Rhythmic answer", 0, 7680).unwrap();
    for (i, at) in [0, 240, 720, 840].into_iter().enumerate() {
        let pitch = [62, 65, 64, 69][i];
        h.project.add_note(t, c, pitch, 90, at, 90).unwrap();
        h.project
            .add_note(t, c, pitch + 7, 76, 3840 + at * 2, 100)
            .unwrap();
    }
    let compare = |h: &mut TestHost| {
        call_tool(
            h,
            "list_sections",
            &json!({"marker_id":b,"compare_to":a,"track":t}),
        )
        .unwrap()["tracks"][0]["returning_phrase"]
            .clone()
    };
    let yes = compare(&mut h);
    assert_eq!(
        yes["target_to_source_timing"],
        json!({"numerator":2,"denominator":1})
    );
    assert_eq!(yes["source_gaps_ticks"], json!([240, 480, 120]));
    assert_eq!(yes["target_gaps_ticks"], json!([480, 960, 240]));
    h.project
        .clip_mut(t, c)
        .unwrap()
        .notes
        .iter_mut()
        .find(|n| n.start_tick == 3840 + 840 * 2)
        .unwrap()
        .start_tick += 5;
    assert!(compare(&mut h).is_null());
}

#[test]
fn first_plain_return_does_not_hide_a_later_octave_lift_of_the_same_cell() {
    let (mut h, t, a, b) = setup();
    let c = h
        .project
        .add_clip(t, "Theme and register change", 0, 3840 * 6)
        .unwrap();
    for (at, shift) in [(0, 0), (3840, 0), (7680, 0), (11520, 12), (15360, 12)] {
        for (gap, pitch) in [(0, 74), (720, 67), (1440, 70), (2400, 69)] {
            h.project
                .add_note(t, c, pitch + shift, 80, at + gap, 180)
                .unwrap();
        }
    }
    let x = call_tool(
        &mut h,
        "list_sections",
        &json!({"marker_id":b,"compare_to":a}),
    )
    .unwrap();
    let r = &x["tracks"][0]["returning_phrase"];
    assert_eq!(r["transpose_semitones"], 0);
    let later = r["later_variations"].as_array().unwrap();
    assert_eq!(later.len(), 1);
    assert_eq!(later[0]["target_tick"], 11520);
    assert_eq!(later[0]["transpose_semitones"], 12);
}

#[test]
fn returning_chromatic_hook_is_evidence_not_an_error() {
    let (mut h, t, a, b) = setup();
    let c = h.project.add_clip(t, "Hook", 0, 7680).unwrap();
    for at in [0, 3840] {
        for i in 0..4 {
            h.project
                .add_note(t, c, 60 + i, 88, at + u64::from(i) * 480, 240)
                .unwrap();
        }
    }
    let x = call_tool(
        &mut h,
        "list_sections",
        &json!({"marker_id":b,"compare_to":a,"intent":"repeat"}),
    )
    .unwrap();
    assert_eq!(x["tracks"][0]["contrast"], "same_attacks_and_pitches");
    assert_eq!(x["tracks"][0]["target"]["last_gate_end"]["tick"], 5520);
    assert!(
        x["listening_cues"][0]["listen_for"]
            .as_str()
            .unwrap()
            .contains("Keep the motif")
    );
}

#[test]
fn sketches_use_local_ticks_and_stage_without_mutation() {
    let (mut h, t, _, _) = setup();
    let before = h.project.clone();
    let tones = call_tool(
        &mut h,
        "get_scale_tones",
        &json!({"key":"Eb","mode":"dorian","low":60,"high":"C5"}),
    )
    .unwrap();
    assert_eq!(tones["chord_tones"], json!(["Eb", "Gb", "Bb", "Db"]));
    for role in ["hook", "bass", "counter_melody"] {
        let args = json!({"track":t,"role":role,"key":"F#","mode":"minor","density":3,"bars":2,"start":"2.1.1","seed":88,"low":43,"high":65,"pocket":"swing","chromatic":true});
        let result = call_tool(&mut h, "suggest_phrase_contour", &args).unwrap();
        assert_eq!(
            result,
            call_tool(&mut h, "suggest_phrase_contour", &args).unwrap()
        );
        let candidates = result["candidates"].as_array().unwrap();
        assert_ne!(candidates[0]["notes"], candidates[1]["notes"]);
        for idea in candidates {
            let notes = idea["notes"].as_array().unwrap();
            assert_eq!(notes.len(), 6);
            for n in notes {
                assert!((43..=65).contains(&n["pitch"].as_u64().unwrap()));
                assert!(
                    n["start"]["ticks"].as_u64().unwrap()
                        + n["duration"]["ticks"].as_u64().unwrap()
                        <= 7680
                );
            }
            let staged = call_tool(&mut h, "batch", &idea["batch"]).unwrap();
            assert_eq!(
                staged["listen_tick"],
                3840 + notes[0]["start"]["ticks"].as_u64().unwrap()
            );
        }
    }
    assert_eq!(h.project, before);
}

#[test]
fn ending_variants_preserve_the_call_and_review_uses_bounce_bounds() {
    let (mut h, t, _, _) = setup();
    let c = h.project.add_clip(t, "Call", 0, 7680).unwrap();
    for start in [0, 3840] {
        for i in 0..4 {
            h.project
                .add_note(t, c, 65 + i, 90, start + u64::from(i) * 480, 300)
                .unwrap();
        }
    }
    let before = h.project.clone();
    let x = call_tool(
        &mut h,
        "suggest_phrase_contour",
        &json!({"track":t,"clip_id":c,"start":"2.1.1","key":"F","mode":"minor"}),
    )
    .unwrap();
    assert_eq!(h.project, before);
    let plan = call_tool(&mut h, "batch", &x["candidates"][0]["batch"]).unwrap();
    call_tool(
        &mut h,
        "apply_preview",
        &json!({"preview_id":plan["preview_id"]}),
    )
    .unwrap();
    assert_eq!(
        h.project.clip(t, c).unwrap().notes[..7],
        before.clip(t, c).unwrap().notes[..7]
    );
    assert_eq!(h.project.clip(t, c).unwrap().notes[7].duration_ticks, 150);
    let cues = |start| {
        score_cues(&h.project, start, h.project.sections_end_tick())
            .0
            .iter()
            .any(|c| c["code"] == "section_return")
    };
    assert!(cues(0));
    assert!(!cues(1));
}
