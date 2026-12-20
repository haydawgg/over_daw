//! Triplet and 32nd drum lanes through the public tools: write, read back,
//! patch, validate and survive save/reopen.
use super::*;

fn drums() -> TestHost {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    call_tool(
        &mut h,
        "create_track",
        &json!({"name":"Drums","plugin":"drums"}),
    )
    .unwrap();
    h
}

fn starts(h: &TestHost, pitch: u8) -> Vec<u64> {
    h.project.tracks[0].clips[0]
        .notes
        .iter()
        .filter(|n| n.pitch == pitch)
        .map(|n| n.start_tick)
        .collect()
}

#[test]
fn triplet_hats_and_32nd_rolls_are_written_read_and_patched() {
    let mut h = drums();
    let r = call_tool(
        &mut h,
        "upsert_drum_pattern",
        &json!({"track":"Drums","bars":1,
        "grid":{"closed_hat":"1/16t","snare":"1/32"},
        "lanes":{
            "kick":"X.........x.....",
            "closed_hat":"x.xx.x x.xx.x x.xx.x xxxxxx",
            "snare":"........ ........ X....... ......xx"
        }}),
    )
    .unwrap();
    assert_eq!(r["grid"]["closed_hat"]["steps"], 24, "{r}");
    assert_eq!(r["grid"]["snare"]["ticks_per_step"], 120);
    let hats = starts(&h, 42);
    assert_eq!(&hats[..4], &[0, 320, 480, 800]);
    assert_eq!(
        &hats[hats.len() - 6..],
        &[2880, 3040, 3200, 3360, 3520, 3680]
    );
    assert_eq!(starts(&h, 38), vec![1920, 3600, 3720]);
    assert!(h.project.tracks[0].clips[0].pattern_in_sync());

    let clip = h.project.tracks[0].clips[0].id;
    let detail = call_tool(
        &mut h,
        "get_clip_detail",
        &json!({"track":"Drums","clip_id":clip,"include_hits":true,"include_notes":false}),
    )
    .unwrap();
    let pattern = &detail["pattern"];
    assert_eq!(
        pattern["variations"]["A"]["closed_hat"],
        "x.xx.x x.xx.x x.xx.x xxxxxx"
    );
    assert_eq!(
        pattern["variations"]["A"]["snare"],
        "........ ........ X....... ......xx"
    );
    assert_eq!(pattern["grid"]["closed_hat"]["grid"], "1/16t");
    assert!(pattern["grid"].get("kick").is_none());
    assert_eq!(
        pattern["hits"]["A"]["closed_hat"].as_array().unwrap().len(),
        18
    );

    // Steps and nudges are counted on the lane's own grid.
    let ok = json!({"track":"Drums","clip_id":clip,"hits":[{"lane":"closed_hat","step":23,"velocity":60,"nudge":-80}]});
    call_tool(&mut h, "edit_drum_hits", &ok).unwrap();
    assert_eq!(*starts(&h, 42).last().unwrap(), 3680 - 80);
    let before = h.project.clone();
    for bad in [
        json!({"track":"Drums","clip_id":clip,"hits":[{"lane":"closed_hat","step":24}]}),
        json!({"track":"Drums","clip_id":clip,"hits":[{"lane":"closed_hat","step":3,"nudge":81}]}),
        json!({"track":"Drums","clip_id":clip,"hits":[{"lane":"snare","step":31,"nudge":61}]}),
    ] {
        assert!(call_tool(&mut h, "edit_drum_hits", &bad).is_err(), "{bad}");
    }
    assert_eq!(h.project, before);
    let short = call_tool(
        &mut h,
        "upsert_drum_pattern",
        &json!({"track":"Drums","clip_id":clip,
        "lanes":{"closed_hat":"x.x.x.x.x.x.x.x.x.x.x.x.x"}}),
    )
    .unwrap_err();
    assert!(short.contains("1/16t grid: 24 steps per bar"), "{short}");
    assert!(
        call_tool(
            &mut h,
            "upsert_drum_pattern",
            &json!({"track":"Drums","clip_id":clip,"grid":{"closed_hat":"1/12"}})
        )
        .is_err()
    );

    // Save and reopen keeps the grids and the rendered take.
    let saved = h.project.to_json_pretty().unwrap();
    let reopened = Project::from_json(&saved).unwrap();
    assert_eq!(reopened, h.project);
    assert!(reopened.tracks[0].clips[0].pattern_in_sync());
}

#[test]
fn regridding_a_lane_moves_its_hits_and_beat_report_sees_triplets() {
    let mut h = drums();
    call_tool(
        &mut h,
        "upsert_drum_pattern",
        &json!({"track":"Drums","bars":1,
        "lanes":{"closed_hat":"x.x.x.x.x.x.x.x."}}),
    )
    .unwrap();
    let clip = h.project.tracks[0].clips[0].id;
    let r = call_tool(
        &mut h,
        "upsert_drum_pattern",
        &json!({"track":"Drums","clip_id":clip,"grid":{"closed_hat":"1/8t"}}),
    )
    .unwrap();
    assert!(r.get("regrid_dropped_hits").is_none(), "{r}");
    // 8ths land on 8th-triplet steps 0, 2 (640 ≈ 480), 3, 5, ...
    let hats = starts(&h, 42);
    assert_eq!(hats.len(), 8);
    assert!(hats.iter().all(|t| t % 320 == 0), "{hats:?}");
    let back = call_tool(
        &mut h,
        "upsert_drum_pattern",
        &json!({"track":"Drums","clip_id":clip,"grid":{"closed_hat":"1/16"}}),
    )
    .unwrap();
    assert!(back.get("grid").is_none());
    // Triplet hats are off the 16th grid, so they are not "rigid".
    call_tool(&mut h, "upsert_drum_pattern", &json!({"track":"Drums","clip_id":clip,"bars":2,
        "grid":{"closed_hat":"1/16t"},"lanes":{"closed_hat":"xxxxxx xxxxxx xxxxxx xxxxxx xxxxxx xxxxxx xxxxxx xxxxxx"}})).unwrap();
    let report = call_tool(&mut h, "beat_report", &json!({})).unwrap();
    assert!(
        !report["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["code"] == "rigid_hats"),
        "{report:#}"
    );
}

#[test]
fn swing_accepts_whole_numbers_in_any_form_and_rejects_the_rest() {
    let mut h = drums();
    let lanes = json!({"closed_hat":"xxxxxxxxxxxxxxxx"});
    call_tool(
        &mut h,
        "upsert_drum_pattern",
        &json!({"track":"Drums","bars":1,"swing":16.0,"lanes":lanes}),
    )
    .unwrap();
    let clip = h.project.tracks[0].clips[0].id;
    assert_eq!(
        h.project.tracks[0].clips[0].pattern.as_ref().unwrap().swing[2],
        16
    );
    assert_eq!(
        starts(&h, 42)[1],
        240 + 240 * 16 / 100,
        "16.0 swings like 16"
    );
    call_tool(
        &mut h,
        "upsert_drum_pattern",
        &json!({"track":"Drums","clip_id":clip,"swing":{"closed_hat":24.0}}),
    )
    .unwrap();
    assert_eq!(
        h.project.tracks[0].clips[0].pattern.as_ref().unwrap().swing[2],
        24
    );
    let before = h.project.clone();
    for bad in [
        json!(16.5),
        json!(80),
        json!(-1),
        json!("16"),
        json!({"closed_hat":76}),
    ] {
        let err = call_tool(
            &mut h,
            "upsert_drum_pattern",
            &json!({"track":"Drums","clip_id":clip,"swing":bad}),
        )
        .unwrap_err();
        assert!(err.contains("whole number 0..=75"), "{bad}: {err}");
    }
    assert_eq!(h.project, before);
    // null means "not given", as for other optional arguments.
    call_tool(
        &mut h,
        "upsert_drum_pattern",
        &json!({"track":"Drums","clip_id":clip,"swing":null}),
    )
    .unwrap();
    assert_eq!(
        h.project.tracks[0].clips[0].pattern.as_ref().unwrap().swing[2],
        24
    );
}
