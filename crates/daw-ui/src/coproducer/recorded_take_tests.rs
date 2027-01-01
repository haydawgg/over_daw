// Real desktop HTTP dispatch; synthetic stored takes, no microphone or MIDI hardware.
use super::*;
pub(super) fn rpc(
    app: &mut DawApp,
    ctx: &egui::Context,
    tool: &str,
    args: Value,
) -> Result<Value, String> {
    let req = super::tests::submit(app, tool, args);
    let res = super::tests::finish(app, ctx, req);
    let text = res["content"][0]["text"].as_str().unwrap();
    if res["isError"] == true {
        Err(text.into())
    } else {
        Ok(serde_json::from_str(text).unwrap())
    }
}
#[test]
fn recorded_take_loopback_requires_approval_obeys_locks_and_restores_the_edit() {
    let mut app = DawApp::new();
    app.coproducer.enabled = true;
    app.coproducer.read_only = false;
    let ctx = egui::Context::default();
    app.ensure_coproducer_at(&ctx, || None);
    let dir = tempfile::tempdir().unwrap();
    app.doc.path = Some(dir.path().join("take-session.overdaw.json"));
    let t = app.project.add_track("Keys").unwrap();
    let c = app.project.add_clip(t, "Chorus", 0, 1920).unwrap();
    app.project.add_note(t, c, 46, 90, 60, 150).unwrap();
    let nid = app.project.allocate_id();
    let clip = app.project.clip_mut(t, c).unwrap();
    let mut other = clip.notes[0];
    other.id = nid;
    other.pitch = 70;
    clip.takes = vec![
        daw_core::MidiTake {
            name: "Warm".into(),
            notes: clip.notes.clone(),
            ..Default::default()
        },
        daw_core::MidiTake {
            name: "Bright".into(),
            notes: vec![other],
            ..Default::default()
        },
    ];
    let args = json!({"track_id":t,"clip_id":c,"kind":"midi","take":2});
    let list = json!({"track_id":t,"clip_id":c,"kind":"midi"});
    // Dry destination inspection agrees with the desktop (even with no physical devices).
    for tr in &mut app.project.tracks {
        tr.armed = false;
    }
    let room = app.project.add_track("Room").unwrap();
    let room_track = app.project.track_mut(room).unwrap();
    room_track.armed = true;
    room_track.input_source = daw_core::TrackInputSource::AudioMono(2);
    app.project.track_mut(t).unwrap().armed = true;
    app.selected_track_id = Some(t);
    let before = app.project.to_json_pretty().unwrap();
    let plan = rpc(&mut app, &ctx, "choose_clip_take", args.clone()).unwrap();
    assert_eq!(app.project.to_json_pretty().unwrap(), before);
    assert_eq!(app.edits.undo_len(), 0);
    let id = json!({"preview_id":plan["preview_id"]});
    app.coproducer.read_only = true;
    let status = rpc(&mut app, &ctx, "get_recording_status", json!({"limit":1})).unwrap();
    assert_eq!(status["state"], "idle");
    assert_eq!(status["primary_track_id"], t);
    assert_eq!(status["target_count"], 2);
    assert_eq!(status["next_offset"], 1);
    assert_eq!(status["device_readiness"], "not_probed");
    let next = rpc(&mut app, &ctx, "get_recording_status", json!({"offset":1})).unwrap();
    assert_eq!(next["targets"][0]["track_id"], room);
    assert!(app.recording.live_input.is_none());
    assert_eq!(
        rpc(&mut app, &ctx, "list_clip_takes", list.clone()).unwrap()["takes"][1]["name"],
        "Bright"
    );
    assert!(
        rpc(&mut app, &ctx, "choose_clip_take", args.clone())
            .unwrap_err()
            .contains("Read-Only")
    );
    assert!(
        rpc(&mut app, &ctx, "apply_preview", id.clone())
            .unwrap_err()
            .contains("Read-Only")
    );
    assert_eq!(app.project.to_json_pretty().unwrap(), before);
    app.coproducer.read_only = false;
    rpc(&mut app, &ctx, "apply_preview", id.clone()).unwrap();
    assert_eq!(app.project.clip(t, c).unwrap().notes[0].pitch, 70);
    assert_eq!(app.edits.undo_len(), 1);
    assert!(rpc(&mut app, &ctx, "apply_preview", id).is_err());
    let reopened = super::automation_tests::save_and_reopen(
        &mut app,
        &dir.path().join("accepted.overdaw.json"),
    );
    assert_eq!(reopened.project.clip(t, c).unwrap().active_take, 1);
    rpc(&mut app, &ctx, "undo", json!({})).unwrap();
    assert_eq!(app.project.clip(t, c).unwrap().notes[0].pitch, 46);
    // Private synthetic input fixture leaves the actual Stop -> placement worker pending.
    let plan = rpc(&mut app, &ctx, "choose_clip_take", args.clone()).unwrap();
    app.recording.session = Some(crate::recording::tests::midi_recording_session(t));
    let live = rpc(&mut app, &ctx, "get_recording_status", json!({})).unwrap();
    assert_eq!(live["state"], "recording");
    let access = rpc(&mut app, &ctx, "get_overdaw_context", json!({})).unwrap();
    assert_eq!(access["access"]["recording"], true);
    for key in [
        "can_stage",
        "can_apply",
        "can_analyze",
        "can_render",
        "can_compare",
    ] {
        assert_eq!(access["access"][key], false);
    }

    assert_eq!(live["target_count"], 1);
    assert_eq!(live["targets"][0]["track_id"], t);
    assert!(
        rpc(
            &mut app,
            &ctx,
            "apply_preview",
            json!({"preview_id":plan["preview_id"]})
        )
        .unwrap_err()
        .contains("recording")
    );
    app.recording.session = None;
    let mic = app.project.add_track("Synthetic room").unwrap();
    crate::recording::tests::stop_mixed_take(&mut app, t, mic);
    let status = rpc(&mut app, &ctx, "get_recording_status", json!({})).unwrap();
    assert_eq!(status["state"], "finalizing");
    assert_eq!(status["target_basis"], "current_pass");
    assert_eq!(status["target_count"], 2);
    let read = rpc(&mut app, &ctx, "list_clip_takes", list).unwrap();
    assert_eq!(read["active_take"], 1);
    assert!(
        rpc(&mut app, &ctx, "choose_clip_take", args)
            .unwrap_err()
            .contains("recording")
    );
    assert!(
        rpc(
            &mut app,
            &ctx,
            "apply_preview",
            json!({"preview_id":plan["preview_id"]})
        )
        .unwrap_err()
        .contains("recording")
    );
    assert_eq!(app.project.clip(t, c).unwrap().notes[0].pitch, 46);
    crate::recording::tests::wait_for_recording(&mut app);
}
