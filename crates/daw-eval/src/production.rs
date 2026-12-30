//! Short, entirely generated musical controls. No model, file library or audio device.
use daw_mcp::tools::{call_tool, headless::HeadlessHost};
use serde_json::{Value, json};

fn review(h: &mut HeadlessHost, args: Value) -> Value {
    let start = call_tool(h, "analysis_job", &args).unwrap();
    let request = json!({"action":"result","job_id":start["job_id"]});
    for _ in 0..3000 {
        let v = call_tool(h, "analysis_job", &request).unwrap();
        if v["status"] != "pending" {
            assert_eq!(v["status"], "complete", "{v}");
            assert_eq!(v["report"]["partial"], false);
            return v;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("production check timed out");
}

#[test]
fn genre_controls_and_automated_routing() {
    for (genre, layers, kit) in [
        ("cloud rap", 3, true),
        ("electronic", 5, true),
        ("acoustic", 2, false),
        ("ambient experimental", 1, false),
        ("hip-hop", 17, true),
    ] {
        let mut p = HeadlessHost::empty_project();
        let first = p.tracks[0].id;
        let marker = p.add_marker(0);
        p.rename_marker(marker, "Verse");
        let group = p.add_group_track("Music").unwrap();
        let room = p.add_return_track("Parallel").unwrap();
        let mut ids = Vec::new();
        for i in 0..layers {
            let id = if i == 0 {
                first
            } else {
                p.add_track(format!("Layer {i}")).unwrap()
            };
            ids.push(id);
            assert!(p.set_output_bus(id, Some(group)));
            assert!(p.set_send_level(id, room, 0.05));
            let clip = p.add_clip(id, "Pattern", 0, 3840).unwrap();
            let drums = kit && i == 0;
            let hits = if layers == 1 {
                1
            } else if drums {
                8
            } else {
                3
            };
            for n in 0..hits {
                let offset = match genre {
                    "acoustic" => 9 * n,
                    "cloud rap" if n % 2 == 1 => 32,
                    _ => 0,
                };
                let pitch = if drums {
                    [36, 42, 38, 42][n as usize % 4]
                } else {
                    40 + i
                };
                let velocity = if drums && n == 3 {
                    28
                } else {
                    96 - n as u8 * 3
                };
                p.add_note(
                    id,
                    clip,
                    pitch,
                    velocity,
                    n * 240 + offset,
                    if hits == 1 { 1800 } else { 186 },
                )
                .unwrap();
            }
            let lane = &mut p.track_mut(id).unwrap().volume_automation;
            lane.enabled = true;
            lane.insert_point(0, 0.1);
            lane.insert_point(720, 0.18);
            lane.insert_point(1800, 0.08);
        }
        let mut h = HeadlessHost::new(p, None, vec![]);
        for (i, id) in ids.iter().enumerate() {
            let plugin = if kit && i == 0 { "drums" } else { "fm-keys" };
            call_tool(&mut h, "mount_plugin", &json!({"track":id,"plugin":plugin})).unwrap();
        }
        let before = h.project().clone();
        let args = json!({"action":"start","start_tick":0,"end_tick":1920,"tail_secs":0,"intent":{
            "genre":genre,"vocal_style":"singing","desired_density":"sparse","groove":"loose"
        },"groove_reference_track":first});
        let cold = review(&mut h, args.clone());
        assert_eq!(cold["measured_ids"].as_array().unwrap().len(), ids.len());
        let r = &cold["report"]["musical_review"];
        assert!(
            !r["production"]["profiles"].as_array().unwrap().is_empty(),
            "{genre}"
        );
        let m = &r["musicianship"];
        assert_eq!(m["groove"]["reference_track"], first);
        assert!(
            !m["vocal_readiness"]["entry_windows"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert_eq!(m["arrangement"]["sections"][0]["peak_tracks"], layers);
        assert_eq!(m["intent"]["genre"], genre);
        let warm = review(&mut h, args);
        assert_eq!(warm["cache_hit"], true);
        assert_eq!(cold["report"], warm["report"]);
        assert_eq!(h.project(), &before);
    }
}
