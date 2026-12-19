// Desktop loopback → staged edit → native project file → exported SMF. No physical devices.
use super::recorded_take_tests::rpc;
use super::*;
#[test]
fn expression_placement_live_http_is_one_native_edit_and_survives_reopen() {
    let mut app = DawApp::new();
    app.coproducer.enabled = true;
    app.coproducer.read_only = false;
    let ctx = egui::Context::default();
    app.ensure_coproducer_at(&ctx, || None);
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("concert.overdaw.json");
    app.doc.path = Some(path.clone());
    app.project.tracks.clear();
    let t = app.project.add_track("Sketch").unwrap();
    let c = app.project.add_clip(t, "Part", 0, 960).unwrap();
    app.project.add_note(t, c, 60, 90, 30, 160).unwrap();
    let d = app.project.add_track("Orchestra").unwrap();
    app.edits.reset(&app.project, false);
    let before = app.project.to_json_pretty().unwrap();
    let edits = json!({"track_id":t,"clip_id":c,"edits":[{"op":"add","tick":40,"channel":4,"lane":{"cc":64},"value":127},
        {"op":"add","tick":330,"channel":4,"lane":{"cc":64},"value":0},
        {"op":"add","tick":70,"channel":9,"lane":"pitch_bend","value":-2380}]});
    let placement = json!({"kind":"midi","operation":"move","start_tick":1920,"automation":"leave_on_tracks","members":[{"track_id":t,"clip_id":c,"to_track_id":d}]});
    let args = json!({"dry_run":true,"actions":[{"tool":"edit_midi_expression","args":edits},{"tool":"place_arrangement_clips","args":placement}]});
    let discover = rpc(&mut app, &ctx, "get_overdaw_context", json!({})).unwrap();
    assert_eq!(discover["next"]["midi_expression"], "list_midi_expression");
    let scope = rpc(
        &mut app,
        &ctx,
        "get_clip_edit_scope",
        json!({"kind":"midi","track_id":t,"clip_id":c}),
    )
    .unwrap();
    assert_eq!(scope["members"][0]["clip_id"], c);
    let p = rpc(&mut app, &ctx, "batch", args.clone()).unwrap();
    let id = json!({"preview_id":p["preview_id"]});
    assert_eq!(
        p["results"][0]["result"]["points"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_eq!(app.project.to_json_pretty().unwrap(), before);
    app.coproducer.read_only = true;
    let read = rpc(
        &mut app,
        &ctx,
        "list_midi_expression",
        json!({"track_id":t,"clip_id":c}),
    )
    .unwrap();
    assert_eq!(read["point_count"], 0);
    assert!(
        rpc(&mut app, &ctx, "apply_preview", id.clone())
            .unwrap_err()
            .contains("Read-Only")
    );
    app.coproducer.read_only = false;
    app.recording.session = Some(crate::recording::tests::midi_recording_session(t));
    assert!(
        rpc(&mut app, &ctx, "apply_preview", id.clone())
            .unwrap_err()
            .contains("recording")
    );
    app.recording.session = None;
    rpc(&mut app, &ctx, "apply_preview", id.clone()).unwrap();
    assert_eq!(app.edits.undo_len(), 1);
    assert!(app.project.clip(t, c).is_none());
    let read = rpc(
        &mut app,
        &ctx,
        "list_midi_expression",
        json!({"track_id":d,"clip_id":c}),
    )
    .unwrap();
    assert_eq!(read["point_count"], 3);
    assert_eq!(read["points"][1]["value"], -2380);
    let opened = super::automation_tests::save_and_reopen(&mut app, &path);
    let midi = temp.path().join("concert.mid");
    daw_core::export_project_to_midi_file(&opened.project, &midi).unwrap();
    let got = daw_core::import_midi_file(&midi)
        .unwrap()
        .tracks
        .into_iter()
        .find(|t| t.name == "Orchestra")
        .unwrap();
    let actual = got
        .control_events
        .iter()
        .map(|e| (e.tick, e.channel.unwrap() + 1, e.value))
        .collect::<Vec<_>>();
    assert_eq!(actual, [(1960, 4, 127), (1990, 9, -2380), (2250, 4, 0)]);
    rpc(&mut app, &ctx, "undo", json!({})).unwrap();
    assert_eq!(app.project.to_json_pretty().unwrap(), before);
    rpc(&mut app, &ctx, "redo", json!({})).unwrap();
    assert_eq!(app.project.clip(d, c).unwrap().control_events.len(), 3);
    rpc(&mut app, &ctx, "undo", json!({})).unwrap();
    let p = rpc(&mut app, &ctx, "batch", args).unwrap();
    app.doc.generation += 1;
    // A real document switch rotates the endpoint. Submit the old preview to
    // the newly bound endpoint, not to a listener intentionally torn down.
    app.ensure_coproducer_at(&ctx, || None);
    assert!(
        rpc(
            &mut app,
            &ctx,
            "apply_preview",
            json!({"preview_id":p["preview_id"]})
        )
        .is_err()
    );
    assert_eq!(app.project.to_json_pretty().unwrap(), before);
}
