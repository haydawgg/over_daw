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
        let mut previews = Vec::new();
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
            previews.push(staged["preview_id"].clone());
        }
        // Each role is its own comparison. Finish it before staging the next set.
        for id in previews {
            call_tool(&mut h, "discard_preview", &json!({"preview_id":id})).unwrap();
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

#[test]
fn endings_only_offer_an_audible_pitched_single_line_within_the_actual_register() {
    let (mut h, t, _, _) = setup();
    let c = h.project.add_clip(t, "Bass", 0, 7680).unwrap();
    h.project.add_note(t, c, 36, 85, 3840, 400).unwrap();
    let last = h.project.add_note(t, c, 38, 85, 4320, 400).unwrap();
    let ask = |h: &mut TestHost| {
        call_tool(
            h,
            "suggest_phrase_contour",
            &json!({"track":t,"clip_id":c,"start":"2.1.1","key":"C"}),
        )
    };
    let v = ask(&mut h).unwrap();
    let pitches = v["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|x| x["batch"]["actions"][0]["args"]["pitch"].as_u64())
        .collect::<Vec<_>>();
    assert!(pitches.iter().any(|&p| p < 38) && pitches.iter().any(|&p| p > 38));
    assert!(pitches.iter().all(|&p| p.abs_diff(38) <= 12));
    h.project.add_note(t, c, 24, 85, 3000, 2000).unwrap(); // accompaniment already sounding on entry
    assert!(ask(&mut h).is_err());
    h.project
        .clip_mut(t, c)
        .unwrap()
        .notes
        .retain(|n| n.pitch != 24);
    for n in &mut h.project.clip_mut(t, c).unwrap().notes {
        n.channel = Some(9)
    }
    assert!(ask(&mut h).is_err());
    for n in &mut h.project.clip_mut(t, c).unwrap().notes {
        n.channel = (n.id == last).then_some(0)
    }
    assert!(ask(&mut h).is_ok()); // explicit zero and the track's default zero are one voice
    h.project.track_mut(t).unwrap().muted = true;
    assert!(ask(&mut h).is_err());
}

#[test]
fn sketch_destinations_must_be_free_and_editable() {
    let (mut h, t, _, _) = setup();
    h.project
        .add_audio_clip(t, "Bed", "not-opened.wav", 3840, 100)
        .unwrap();
    let ask = |h: &mut TestHost, start| {
        call_tool(
            h,
            "suggest_phrase_contour",
            &json!({"track":t,"key":"C","start":{"ticks":start}}),
        )
    };
    assert!(ask(&mut h, 0).is_ok());
    assert!(ask(&mut h, 3840).is_err());
    h.project.track_mut(t).unwrap().midi_output_channel = 9;
    assert!(ask(&mut h, 0).is_err());
}

#[test]
fn incomplete_section_scans_never_claim_absence_or_a_known_ending() {
    let (mut h, t, a, b) = setup();
    let clip = h
        .project
        .add_clip(t, "Sparse long clip", 0, 3840 * 70)
        .unwrap();
    h.project.add_note(t, clip, 60, 80, 3840 * 50, 400).unwrap();
    let read = |h: &mut TestHost| {
        call_tool(h, "list_sections", &json!({"marker_id":b,"compare_to":a})).unwrap()
    };
    let v = read(&mut h);
    assert!(v["tracks"][0]["present"].is_null());
    h.project.add_note(t, clip, 60, 80, 3840 * 3, 400).unwrap();
    let v = read(&mut h);
    let row = &v["tracks"][0];
    assert_eq!(row["present"], true);
    assert!(
        row["target"]["last_attack"].is_null() && row["target"]["trailing_rest_ticks"].is_null()
    );
}

#[test]
fn partial_bar_section_cue_does_not_offer_an_audition_beyond_its_bounds() {
    let (mut h, t, a, b) = setup();
    h.project.add_section(4320, "Next");
    let c = h.project.add_clip(t, "Answer", 3840, 400).unwrap();
    h.project.add_note(t, c, 60, 80, 0, 240).unwrap();
    let v = call_tool(
        &mut h,
        "list_sections",
        &json!({"marker_id":b,"compare_to":a,"track":t}),
    )
    .unwrap();
    let cue = &v["listening_cues"][0];
    assert_eq!(cue["range_ticks"], json!([3840, 4320]));
    assert!(cue["audition"].is_null());
}

#[test]
fn track_key_estimates_do_not_leak_across_parts_or_silently_replace_missing_evidence() {
    let (mut h, low, _, _) = setup();
    let high = h.project.add_track("Counterline").unwrap();
    let a = h
        .project
        .add_clip(low, "C major harmonic bed", 0, 3840)
        .unwrap();
    let b = h
        .project
        .add_clip(high, "F# minor phrase", 0, 3840)
        .unwrap();
    for pitch in [60, 64, 67] {
        h.project.add_note(low, a, pitch, 100, 0, 3840).unwrap();
    }
    for (i, pitch) in [66, 69, 73].into_iter().enumerate() {
        h.project
            .add_note(high, b, pitch, 90, i as u64 * 480, 180)
            .unwrap();
    }
    let whole = call_tool(&mut h, "get_scale_tones", &json!({})).unwrap();
    let own = call_tool(&mut h, "get_scale_tones", &json!({"track":high})).unwrap();
    assert_eq!(whole["key"], "C");
    assert_eq!(own["key"], "F#");
    assert_eq!(own["estimate_scope"], "track");
    let end = call_tool(
        &mut h,
        "suggest_phrase_contour",
        &json!({"track":high,"clip_id":b}),
    )
    .unwrap();
    assert_eq!(end["key"], own["key"]);
    let dest = h.project.add_track("Empty").unwrap();
    assert_eq!(
        call_tool(&mut h, "suggest_phrase_contour", &json!({"track":dest})).unwrap()["estimate_scope"],
        "project_fallback"
    );
    h.project.clip_mut(high, b).unwrap().notes.truncate(1);
    assert!(
        call_tool(
            &mut h,
            "suggest_phrase_contour",
            &json!({"track":high,"clip_id":b})
        )
        .is_err()
    );
}

#[test]
fn bounce_questions_follow_possible_master_routes_not_silent_tracks_and_buses() {
    let (mut h, t, a, b) = setup();
    let c = h.project.add_clip(t, "Answer", 3840, 240).unwrap();
    h.project.add_note(t, c, 65, 80, 0, 240).unwrap();
    let g = h.project.add_group_track("Silent group").unwrap();
    h.project.track_mut(g).unwrap().muted = true;
    h.project.track_mut(t).unwrap().output_bus = Some(g);
    let asks = |h: &mut TestHost| {
        let r = call_tool(
            h,
            "list_sections",
            &json!({"marker_id":b,"compare_to":a,"track":t}),
        )
        .unwrap();
        assert_eq!(r["tracks"][0]["present"], true);
        !r["listening_cues"].as_array().unwrap().is_empty()
    };
    assert!(!asks(&mut h));
    h.project.track_mut(t).unwrap().output_bus = None;
    h.project.track_mut(t).unwrap().volume = 0.;
    assert!(!asks(&mut h));
    let ret = h.project.add_return_track("Verb").unwrap();
    h.project.track_mut(t).unwrap().set_send(ret, 0.75);
    assert!(!asks(&mut h));
    assert!(h.project.set_send_pre_fader(t, ret, true));
    assert!(asks(&mut h));
    h.project.track_mut(ret).unwrap().muted = true;
    assert!(!asks(&mut h));
    h.project.track_mut(t).unwrap().volume = 0.8;
    h.project.set_hardware_output(t, Some(1));
    assert!(!asks(&mut h));
}

#[test]
fn melodic_release_does_not_claim_silence_over_audio_and_gate_crossing_stays_visible() {
    let (mut h, t, a, b) = setup();
    let c = h.project.add_clip(t, "Voices", 0, 7680).unwrap();
    h.project.add_note(t, c, 60, 90, 3600, 600).unwrap();
    h.project.add_note(t, c, 64, 90, 4300, 300).unwrap();
    h.project
        .add_audio_clip(t, "Texture", "not-opened.wav", 4480, 1500)
        .unwrap();
    let r = call_tool(
        &mut h,
        "list_sections",
        &json!({"marker_id":b,"compare_to":a,"track":t}),
    )
    .unwrap();
    let row = &r["tracks"][0];
    assert_eq!(row["reference"]["last_gate_end"]["tick"], 4200);
    assert_eq!(row["reference"]["gate_crosses_end"], true);
    assert_eq!(row["target"]["midi_trailing_rest_ticks"], 3080);
    assert!(row["target"]["trailing_rest_ticks"].is_null());
}

#[test]
fn optional_key_inference_is_bounded_even_for_sparse_short_loops() {
    let (mut h, t, _, _) = setup();
    let c = h.project.add_clip(t, "Sparse source", 0, 3840 * 8).unwrap();
    for pitch in [60, 62, 64, 65] {
        h.project.add_note(t, c, pitch, 80, 10, 1).unwrap();
    }
    let c = h.project.clip_mut(t, c).unwrap();
    c.looped = true;
    c.loop_length_ticks = Some(1);
    assert!(
        call_tool(&mut h, "get_scale_tones", &json!({"bars":8}))
            .unwrap_err()
            .contains("work-limited")
    );
    assert!(call_tool(&mut h, "get_scale_tones", &json!({"key":"C","bars":8})).is_ok());
}

#[test]
fn new_sketches_follow_local_meter_and_do_not_cross_a_short_bar() {
    let (mut h, t, _, _) = setup();
    h.project.signature_points.push(daw_core::SignaturePoint {
        tick: 3840,
        signature: TimeSignature {
            numerator: 3,
            denominator: 4,
        },
    });
    let ideas=call_tool(&mut h,"suggest_phrase_contour",&json!({"track":t,"key":"D","bars":2,"role":"counter_melody","pocket":"swing","density":4,"seed":40})).unwrap();
    for c in ideas["candidates"].as_array().unwrap() {
        let n = c["notes"].as_array().unwrap();
        assert_eq!(n.len(), 8);
        for (i, n) in n.iter().enumerate() {
            let at = n["start"]["ticks"].as_u64().unwrap();
            let end = at + n["duration"]["ticks"].as_u64().unwrap();
            if i < 4 {
                assert!(end <= 3840);
            } else {
                assert!(at >= 3840 && end <= 6720);
            }
        }
        assert_eq!(
            c["batch"]["actions"][0]["args"]["clip_length"]["ticks"],
            6720
        );
    }
}

#[test]
fn straight_sketches_start_every_note_on_a_sixteenth() {
    let (mut h, t, _, _) = setup();
    for role in ["hook", "bass", "counter_melody"] {
        for density in 1..=16 {
            let args = json!({"track":t,"role":role,"key":"A","mode":"minor","density":density,"bars":2,"start":"2.1.1","seed":3,"pocket":"straight"});
            let ideas = call_tool(&mut h, "suggest_phrase_contour", &args).unwrap();
            for idea in ideas["candidates"].as_array().unwrap() {
                let mut last_end = 0;
                for n in idea["notes"].as_array().unwrap() {
                    let at = n["start"]["ticks"].as_u64().unwrap();
                    assert_eq!(at % 240, 0, "{role} {density} {idea:#}");
                    assert!(at >= last_end, "{role} {density} {idea:#}");
                    last_end = at + n["duration"]["ticks"].as_u64().unwrap();
                }
            }
        }
    }
}

#[test]
fn develop_motif_carries_its_key_pressure_from_a_later_loop_pass() {
    use daw_core::MidiControlKind::{ControlChange, PolyPressure};
    let (mut h, track, _, _) = setup();
    let src = h.project.add_clip(track, "Loop", 120, 2200).unwrap();
    let c = h.project.clip_mut(track, src).unwrap();
    c.looped = true;
    c.loop_length_ticks = Some(960);
    for (start, key) in [(0, 60), (160, 67), (330, 63), (590, 65)] {
        h.project.add_note(track, src, key, 83, start, 140).unwrap();
    }
    for (kind, tick, val, channel) in [
        (PolyPressure(60), 35, 109, Some(0)),
        (PolyPressure(65), 650, 88, None),
        (PolyPressure(60), 35, 38, Some(1)), // foreign channel
        (PolyPressure(60), 140, 50, None),   // release boundary
        (ControlChange(1), 35, 67, None),    // shared channel controller
    ] {
        h.project
            .add_control_point_with_channel(track, src, kind, tick, val, channel)
            .unwrap();
    }
    let dest = h.project.add_clip(track, "Answer", 5000, 3000).unwrap();
    let args = json!({"track":track,"target_clip_id":dest,"source_tick":1080,"target_tick":5200,
        "transpose":2,"double_time_span":true,"final_pitch":78});
    let before = h.project.clone();
    let staged = call_tool(&mut h, "develop_motif", &args).unwrap();
    assert_eq!(h.project, before);
    assert_eq!(staged["copied_key_pressure_points"], 2);
    let answer = h
        .preview
        .as_ref()
        .unwrap()
        .projects()
        .1
        .clip(track, dest)
        .unwrap();
    let controls: Vec<_> = answer
        .control_events
        .iter()
        .map(|p| (p.tick, p.kind, p.value, p.channel))
        .collect();
    assert_eq!(
        controls,
        [
            (270, PolyPressure(62), 109, Some(0)),
            (1500, PolyPressure(78), 88, None)
        ]
    );
    assert_eq!(answer.notes.len(), 4);
    // An orphan control in the answer is not ours to overwrite.
    h.project
        .add_control_point(track, dest, PolyPressure(62), 270, 40)
        .unwrap();
    let occupied = h.project.clone();
    assert!(call_tool(&mut h, "develop_motif", &args).is_err());
    assert_eq!(h.project, occupied);
}

#[test]
fn develop_motif_wont_guess_which_of_two_held_keys_owns_pressure() {
    use daw_core::MidiControlKind::PolyPressure;
    let (mut h, t, _, _) = setup();
    let src = h.project.add_clip(t, "Lead", 0, 1880).unwrap();
    let dst = h.project.add_clip(t, "Answer", 3840, 2400).unwrap();
    for (at, key, gate) in [
        (90, 62, 390),
        (300, 62, 320),
        (680, 72, 200),
        (1040, 67, 360),
        (1490, 70, 185),
    ] {
        h.project.add_note(t, src, key, 85, at, gate).unwrap();
    }
    let shared = h
        .project
        .add_control_point_with_channel(t, src, PolyPressure(62), 375, 107, Some(0))
        .unwrap();
    let args =
        json!({"track":t,"target_clip_id":dst,"source_tick":300,"target_tick":3900,"transpose":5});
    let before = h.project.clone();
    let error = call_tool(&mut h, "develop_motif", &args).unwrap_err();
    assert!(error.contains("share key pressure"), "{error}");
    assert_eq!(before, h.project);
    assert!(h.preview.is_none());
    // Same overlapping notes; pressure after the first gate ends has one owner.
    h.project.delete_control_points(t, src, &[shared]);
    h.project
        .add_control_point(t, src, PolyPressure(62), 520, 107)
        .unwrap();
    assert_eq!(
        call_tool(&mut h, "develop_motif", &args).unwrap()["copied_key_pressure_points"],
        1
    );
    // An already-held voice on a sibling clip shares that key, too.
    let sibling = h.project.add_clip(t, "Other take", 50, 1500).unwrap();
    h.project.add_note(t, sibling, 62, 85, 0, 535).unwrap();
    let error = call_tool(&mut h, "develop_motif", &args).unwrap_err();
    assert!(error.contains("share key pressure"), "{error}");
    h.project.clip_mut(t, sibling).unwrap().muted = true;
    assert!(call_tool(&mut h, "develop_motif", &args).is_ok());
    let other = h.project.clip_mut(t, sibling).unwrap();
    other.muted = false;
    other.notes[0].channel = Some(5);
    assert!(call_tool(&mut h, "develop_motif", &args).is_ok());
}

#[test]
fn musical_memory_and_development_follow_real_returns_and_keep_backing() {
    let (mut h, t, _, b) = setup();
    let c = h.project.add_clip(t, "Hook", 0, 11520).unwrap();
    for (at, shift, scale) in [(0, 0, 1), (3840, 5, 2)] {
        for (tick, pitch) in [(0, 60), (240, 65), (720, 64), (960, 62)] {
            h.project
                .add_note(t, c, pitch + shift, 92, at + tick * scale, 120)
                .unwrap();
        }
    }
    let before = h.project.clone();
    let memory = call_tool(&mut h, "get_musical_memory", &json!({})).unwrap();
    assert_eq!(memory["journal"]["available"], false);
    let hook = &memory["motifs"][0];
    assert_eq!(hook["kind"], "melody");
    assert_eq!(hook["occurrences"], 2);
    assert_eq!(hook["variations"], 1);
    assert_eq!(hook["examples"][1]["marker_id"], b);
    assert_eq!(hook["examples"][1]["transpose"], 5);
    assert_eq!(hook["examples"][1]["gaps_ticks"], json!([480, 960, 480]));
    let args = json!({"track":t,"target_clip_id":c,"source_tick":hook["source_tick"],"target_tick":7680,
        "transpose":-2,"final_pitch":60,"double_time_span":true});
    let first = call_tool(&mut h, "develop_motif", &args).unwrap();
    assert_eq!(first["answer_range"], json!([7680, 9840]));
    let p = h.preview.as_ref().unwrap();
    let proposed = &p.projects().1.clip(t, c).unwrap().notes;
    assert_eq!(proposed.len(), 12);
    assert_eq!((proposed[8].pitch, proposed[11].pitch), (58, 60));
    assert_eq!(proposed[10].start_tick, 9120);
    assert!(
        p.performance_trials(t, c, [7680, 11520], "space", 4)
            .is_err()
    );
    let trials = p
        .performance_trials(t, c, [7680, 11520], "space", 3)
        .unwrap();
    assert_eq!(trials.len(), 3);
    for trial in trials {
        let edited = &trial.project().clip(t, c).unwrap().notes;
        assert_eq!(edited[..8], proposed[..8]);
        for (x, y) in edited[8..].iter().zip(&proposed[8..]) {
            assert_eq!((x.pitch, x.id, x.start_tick), (y.pitch, y.id, y.start_tick));
            assert!(x.duration_ticks < y.duration_ticks);
        }
    }
    for at in [0, 3840, 11000, u64::MAX] {
        let mut bad = args.clone();
        bad["target_tick"] = json!(at);
        assert!(call_tool(&mut h, "develop_motif", &bad).is_err());
    }
    assert_eq!(h.preview.as_ref().unwrap().id(), first["preview_id"]);
    assert_eq!(before, h.project);
}

#[test]
fn activity_tracks_holds_and_drums_and_plans_a_two_beat_break() {
    let (mut h, t, _, b) = setup();
    let clip = h.project.add_clip(t, "Kit", 0, 7680).unwrap();
    h.project.track_mut(t).unwrap().midi_output_channel = 9;
    for at in (0..7680).step_by(480) {
        h.project.add_note(t, clip, 36, 90, at, 120).unwrap();
    }
    let lead = h.project.add_track("Pickup").unwrap();
    let c = h.project.add_clip(lead, "Across", 0, 7680).unwrap();
    h.project.add_note(lead, c, 56, 60, 3500, 500).unwrap();
    let muted = h.project.add_track("Muted").unwrap();
    let m = h.project.add_clip(muted, "Hidden", 0, 7680).unwrap();
    h.project.add_note(muted, m, 80, 88, 3800, 800).unwrap();
    h.project.track_mut(muted).unwrap().muted = true;
    let before = h.project.clone();
    let read = |h: &mut TestHost, name| call_tool(h, name, &json!({})).unwrap();
    let motifs = read(&mut h, "analyze_motifs");
    assert_eq!(motifs["motifs"][0]["kind"], "rhythm");
    assert_eq!(motifs["motifs"][0]["occurrences"], 4);
    assert_eq!(motifs["motifs"][0]["listen_for_repetition"], true);
    let energy = read(&mut h, "analyze_energy_curve");
    assert_eq!(energy["curve"][1]["layers"], 2);
    assert_eq!(energy["curve"][1]["attacks"], 8);
    let structure = read(&mut h, "analyze_song_structure");
    assert_eq!(structure["sections"][1]["marker_id"], b);
    assert_eq!(structure["sections"][1]["enter"], json!([]));
    let plan = call_tool(
        &mut h,
        "plan_arrangement",
        &json!({"goal":"LIFT","marker_id":b}),
    )
    .unwrap();
    assert_eq!(plan["plan"]["candidate_tracks"], json!([t]));
    assert_eq!(plan["plan"]["lead_in"], json!([1920, 3840]));
    assert!(call_tool(&mut h, "analyze_energy_curve", &json!({"bars":257})).is_err());
    assert!(
        call_tool(
            &mut h,
            "plan_arrangement",
            &json!({"marker_id":b,"goal":"callback","bars":1})
        )
        .is_err()
    );
    assert_eq!(before, h.project);
    assert!(h.preview.is_none());
}

#[test]
fn a_windowed_section_keeps_crossing_layers_without_inventing_an_attack() {
    let (mut h, t, _, _) = setup();
    // A 4/4 opening followed by 3/4. Inspect just that first 3/4 bar,
    // whose second beat is marked. Both a held note and a recording span it.
    h.project.signature_points.push(daw_core::SignaturePoint {
        tick: 3840,
        signature: TimeSignature {
            numerator: 3,
            denominator: 4,
        },
    });
    let marker = h.project.add_section(4800, "Across");
    let c = h.project.add_clip(t, "Long phrase", 0, 9600).unwrap();
    h.project.add_note(t, c, 53, 78, 3300, 3900).unwrap();
    let audio = h.project.add_track("Air").unwrap();
    h.project
        .add_audio_clip(audio, "Bow", "bow.wav", 3500, 3600)
        .unwrap();
    let edge = h.project.add_track("Elsewhere").unwrap();
    let e = h.project.add_clip(edge, "Outside", 0, 9600).unwrap();
    h.project.add_note(edge, e, 51, 80, 1920, 1920).unwrap();
    h.project.add_note(edge, e, 56, 80, 6720, 120).unwrap();
    let snapshot = h.project.clone();
    let args = json!({"start_bar":2,"bars":1});
    let full = call_tool(&mut h, "analyze_energy_curve", &json!({})).unwrap();
    let expected: Vec<_> = full["curve"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["bar"] == 2)
        .cloned()
        .collect();
    let window = call_tool(&mut h, "analyze_energy_curve", &args).unwrap();
    assert_eq!(window["curve"], json!(expected));
    assert_eq!(expected.len(), 2);
    for s in &expected {
        assert_eq!(
            (s["layers"].as_u64(), s["attacks"].as_u64()),
            (Some(2), Some(0))
        );
        assert_eq!(s["energy"], 2.0);
    }
    let structure = call_tool(&mut h, "analyze_song_structure", &args).unwrap();
    assert_eq!(structure["sections"][1]["tracks"], json!([t, audio]));
    let mut plan_args = args;
    plan_args["marker_id"] = json!(marker);
    plan_args["goal"] = json!("release");
    let plan = call_tool(&mut h, "plan_arrangement", &plan_args).unwrap();
    assert_eq!(plan["plan"]["candidate_tracks"], json!([t, audio]));
    assert_eq!(h.project, snapshot);
}

#[test]
fn memory_excludes_unapproved_and_foreign_journal_text() {
    use crate::journal::{Change, read, update};
    let (mut h, _, _, _) = setup();
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("memory.overdaw.json");
    let id = "1".repeat(32);
    h.project.journal_id = Some(id.clone());
    h.project.save_to_file(&path).unwrap();
    h.project_path = Some(path.clone());
    let empty = read(&path, &id).unwrap();
    let j = update(
        &path,
        &empty,
        Change::Add("locked_part", "Keep the entrance"),
        false,
    )
    .unwrap();
    let j = update(&path, &j, Change::Approve(1), true).unwrap();
    update(&path, &j, Change::Add("style", "Try swing"), false).unwrap();
    let memory = call_tool(&mut h, "get_musical_memory", &json!({})).unwrap();
    assert_eq!(memory["journal"]["approved"].as_array().unwrap().len(), 1);
    assert_eq!(
        memory["journal"]["approved"][0]["text"],
        "Keep the entrance"
    );
    // An explicit change of direction can override a preference. Merely
    // reading an approved entry must neither block nor authorize an edit.
    let track = h.project.tracks[0].id;
    let clip = h.project.add_clip(track, "Entrance", 0, 3840).unwrap();
    h.project.add_note(track, clip, 70, 80, 0, 120).unwrap();
    let proposal=call_tool(&mut h,"batch",&json!({"dry_run":true,"keep_previous":true,
        "description":"Try a quieter entrance this time.",
        "actions":[{"tool":"edit_midi_notes","args":{"track":track,"clip_id":clip,"all":true,"velocity":61}}]})).unwrap();
    assert!(proposal["preview_id"].is_string());
    assert_eq!(h.project.clip(track, clip).unwrap().notes[0].velocity, 80);
    assert_eq!(
        read(&path, &id).unwrap().entries[0].text,
        "Keep the entrance"
    );
    h.project.journal_id = Some("2".repeat(32));
    let other = call_tool(&mut h, "get_musical_memory", &json!({})).unwrap();
    assert_eq!(other["journal"]["available"], false);
    assert!(!other.to_string().contains("Keep the entrance"));
}

#[test]
fn a_plan_finds_the_hook_heard_before_its_lead_in() {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    h.project.markers.clear();
    let hook = h.project.add_track("Hook").unwrap();
    let pad = h.project.add_track("Pad").unwrap();
    h.project.add_section(0, "Chorus");
    h.project.add_section(4 * 3840, "Verse");
    let back = h.project.add_section(12 * 3840, "Chorus");
    for bar in [0, 1, 2, 3, 12, 13, 14, 15] {
        let clip = h.project.add_clip(hook, "Hook", bar * 3840, 3840).unwrap();
        for (tick, pitch) in [(0, 60), (480, 64), (960, 67), (1440, 65), (1920, 62)] {
            h.project
                .add_note(hook, clip, pitch, 90, tick, 400)
                .unwrap();
        }
    }
    let clip = h.project.add_clip(pad, "Pad", 0, 16 * 3840).unwrap();
    for bar in 0..16 {
        h.project
            .add_note(pad, clip, 48, 70, bar * 3840, 3840)
            .unwrap();
    }
    let args = json!({"marker_id":back,"goal":"callback"});
    let plan = call_tool(&mut h, "plan_arrangement", &args).unwrap();
    assert_eq!(plan["plan"]["candidate_tracks"], json!([hook]), "{plan}");
    assert_eq!(plan["plan"]["anchor"]["source_tick"], 0);
    // Activity still covers only the lead-in and the section itself.
    assert_eq!(plan["start_tick"], 10 * 3840);
    assert_eq!(plan["brief"]["incomplete"], false);
}

#[test]
fn a_callback_requires_a_complete_earlier_four_attack_phrase() {
    let boundary = 4 * 3840;
    for lead in [120, 720, 721] {
        let mut h = TestHost::default();
        h.project.tracks.clear();
        h.project.markers.clear();
        h.project.add_section(0, "Before");
        let section = h.project.add_section(boundary, "Answer");
        let track = h.project.add_track("Bell").unwrap();
        let clip = h
            .project
            .add_clip(track, "Spans entry", 0, 8 * 3840)
            .unwrap();
        let first = boundary - lead;
        for start in [first, boundary + 3840, boundary + 2 * 3840] {
            for (i, pitch) in [66, 72, 69, 61].iter().enumerate() {
                h.project
                    .add_note(track, clip, *pitch, 89, start + i as u64 * 240, 180)
                    .unwrap();
            }
        }
        let before = h.project.clone();
        let plan = call_tool(
            &mut h,
            "plan_arrangement",
            &json!({
                "marker_id":section, "track":track, "goal":"callback"
            }),
        )
        .unwrap();
        assert_eq!(h.project, before);
        // A pickup can be discovered as a motif in the overall window. Only
        // when all four attacks precede the marker is it an earlier callback.
        assert!(
            plan["motifs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["source_tick"] == first)
        );
        if lead > 720 {
            assert_eq!(plan["plan"]["anchor"]["source_tick"], first);
            assert_eq!(plan["plan"]["candidate_tracks"], json!([track]));
        } else {
            assert!(plan["plan"]["anchor"].is_null(), "{plan}");
            assert_eq!(plan["plan"]["candidate_tracks"], json!([]));
        }
    }
}
