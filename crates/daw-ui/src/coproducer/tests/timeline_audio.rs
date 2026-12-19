//! Real authenticated loopback and the native app's background decoder.
use super::*;

fn call(app: &mut DawApp, ctx: &egui::Context, tool: &str, args: Value) -> Result<Value, String> {
    let c = submit(app, tool, args);
    let reply = finish(app, ctx, c);
    let text = reply["content"][0]["text"].as_str().unwrap();
    if reply["isError"] == true {
        Err(text.into())
    } else {
        Ok(serde_json::from_str(text).unwrap())
    }
}

#[test]
fn timeline_sample_uses_offthread_decode_guard_and_one_native_undo() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("Tape groove.wav");
    // Longer than the pad ceiling, well within the bounded timeline import.
    write_wav(&file, 48000, &vec![0.2; daw_plugins::MAX_PAD_FRAMES + 480]);
    let ctx = egui::Context::default();
    let mut app = DawApp::new();
    app.coproducer.enabled = true;
    app.coproducer.read_only = false;
    app.coproducer.follow_ai = true;
    app.ensure_coproducer_at(&ctx, || None);
    let track = app.project.tracks[0].id;
    let initial = app.project.track(track).unwrap().audio_clips.len();
    let depth = app.edits.undo_len();
    let args = json!({"track_id":track,"start_tick":3840,"sample_path":file});
    assert!(
        call(&mut app, &ctx, "place_audio_sample", args.clone())
            .unwrap_err()
            .contains("search_samples")
    );
    assert!(app.audio_cache.get_cached(&file).is_none());
    app.coproducer.read_only = true;
    let result = call(
        &mut app,
        &ctx,
        "search_samples",
        json!({"folder":dir.path(),"query":"Tape groove"}),
    )
    .unwrap();
    assert_eq!(result["samples"][0]["path"], json!(file));
    assert!(call(&mut app, &ctx, "place_audio_sample", args.clone()).is_err());
    assert!(app.audio_cache.get_cached(&file).is_none());
    app.coproducer.read_only = false;
    let staged = json!({"dry_run":true,"actions":[{"tool":"place_audio_sample","args":args}]});
    let client = submit(&app, "batch", staged.clone());
    pump_until(&mut app, &ctx, |a| a.coproducer.samples.is_some());
    // A new lock acquired while the worker decodes must still win.
    app.coproducer.read_only = true;
    let blocked = finish(&mut app, &ctx, client);
    assert_eq!(blocked["isError"], true);
    assert!(app.audio_cache.get_cached(&file).is_none());
    assert_eq!(app.edits.undo_len(), depth);
    app.coproducer.read_only = false;
    let dry = call(&mut app, &ctx, "batch", staged).unwrap();
    assert_eq!(app.project.track(track).unwrap().audio_clips.len(), initial);
    let id = dry["results"][0]["result"]["clip_id"].as_u64().unwrap();
    call(
        &mut app,
        &ctx,
        "apply_preview",
        json!({"preview_id":dry["preview_id"]}),
    )
    .unwrap();
    assert!(matches!(app.selected_clip,Some(SelectedClip::Audio(c)) if c==id));
    assert_eq!(app.edits.undo_len(), depth + 1);
    app.coproducer.read_only = true;
    let details = call(
        &mut app,
        &ctx,
        "get_audio_clip_detail",
        json!({"track_id":track,"clip_id":id}),
    )
    .unwrap();
    assert_eq!(details["start_tick"], 3840);
    assert!(details["source_window_secs"].as_f64().unwrap() > 10.);
    assert!(call(&mut app, &ctx, "undo", json!({})).is_err());
    app.coproducer.read_only = false;
    call(&mut app, &ctx, "undo", json!({})).unwrap();
    assert!(app.project.audio_clip(track, id).is_none());
    call(&mut app, &ctx, "redo", json!({})).unwrap();
    assert!(app.project.audio_clip(track, id).is_some());
    assert_eq!(
        app.project.track(track).unwrap().audio_clips.len(),
        initial + 1
    );
    app.coproducer.enabled = false;
    app.stop_coproducer_server();
}
