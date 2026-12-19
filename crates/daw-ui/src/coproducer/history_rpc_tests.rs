use super::*;
use crate::{auto_write::AutoLaneKind, timeline::AutoWriteMode};
fn session() -> (DawApp, egui::Context) {
    let mut app = DawApp::new();
    app.coproducer.enabled = true;
    app.coproducer.read_only = false;
    let ctx = egui::Context::default();
    app.ensure_coproducer_at(&ctx, || None);
    (app, ctx)
}
fn rpc(app: &mut DawApp, ctx: &egui::Context, name: &str, arg: Value) -> Value {
    let client = super::tests::submit(app, name, arg);
    super::tests::finish(app, ctx, client)
}
fn write_latch(app: &mut DawApp, track: u64) {
    app.timeline.auto_write_mode = AutoWriteMode::Latch;
    app.project.transport.playing = true;
    app.transport.playhead_tick = 100;
    app.note_auto_write_from_controller(track, AutoLaneKind::Pan, 0.25, 0.0);
    app.transport.playhead_tick = 580;
    app.note_auto_write_from_controller(track, AutoLaneKind::Pan, -0.25, 0.01);
    assert!(app.edits.batch_open());
    assert!(
        !app.project
            .track(track)
            .unwrap()
            .pan_automation
            .points
            .is_empty()
    );
}
#[test]
fn undo_of_only_live_latch_and_redo_during_new_automation() {
    let (mut app, ctx) = session();
    let track = app.project.tracks[0].id;
    assert_eq!(app.edits.undo_len(), 0);
    write_latch(&mut app, track);
    let pending = app
        .project
        .track(track)
        .unwrap()
        .pan_automation
        .points
        .len();
    let undone = rpc(&mut app, &ctx, "undo", json!({}));
    assert_eq!(undone["isError"], false, "{undone}");
    assert!(
        app.project
            .track(track)
            .unwrap()
            .pan_automation
            .points
            .is_empty()
    );
    let ok = rpc(&mut app, &ctx, "redo", json!({}));
    assert_eq!(ok["isError"], false);
    assert_eq!(
        pending,
        app.project
            .track(track)
            .unwrap()
            .pan_automation
            .points
            .len()
    );
    let dir = tempfile::tempdir().unwrap();
    let reopened = super::automation_tests::save_and_reopen(
        &mut app,
        &dir.path().join("automation.overdaw.json"),
    );
    assert_eq!(
        reopened.project.track(track).unwrap().pan_automation.points,
        app.project.track(track).unwrap().pan_automation.points
    );
    let (mut app, ctx) = session();
    let track = app.project.tracks[0].id;
    let ok = rpc(&mut app, &ctx, "create_track", json!({"name":"Vocal comp"}));
    assert_eq!(ok["isError"], false, "{ok}");
    let ok = rpc(&mut app, &ctx, "undo", json!({}));
    assert_eq!(ok["isError"], false, "{ok}");
    assert!(app.edits.can_redo());
    write_latch(&mut app, track);
    let ok = rpc(&mut app, &ctx, "redo", json!({}));
    let restored = app.project.tracks.iter().any(|t| t.name == "Vocal comp");
    let still_can_redo = app.edits.can_redo();
    assert_eq!(ok["isError"], true);
    assert!(ok.to_string().contains("nothing to redo"));
    assert!(!restored && !still_can_redo);
    let song = daw_core::Project::from_json(&app.project.to_json_pretty().unwrap()).unwrap();
    assert!(!song.tracks.iter().any(|t| t.name == "Vocal comp"));
}
#[test]
fn batch_rollback_then_preview_commit_and_undo_through_loopback() {
    let (mut app, ctx) = session();
    let before = app.project.to_json_pretty().unwrap();
    let undo = app.edits.undo_len();
    for preview in [true, false] {
        let failed = rpc(
            &mut app,
            &ctx,
            "batch",
            json!({"dry_run":preview,"actions":[
            {"tool":"create_track","args":{"name":"Scratch piano"}},{"tool":"set_track_mix","args":{"track":"Removed backing vocals","volume":0.3}}]}),
        );
        assert_eq!(failed["isError"], true, "{failed}");
        assert_eq!(app.project.to_json_pretty().unwrap(), before);
        assert_eq!(app.edits.undo_len(), undo);
    }
    let preview = rpc(
        &mut app,
        &ctx,
        "batch",
        json!({"dry_run":true,"actions":[
            {"tool":"create_track","args":{"name":"Scratch piano"}},{"tool":"set_track_mix","args":{"track":"Scratch piano","volume":0.3}}]}),
    );
    assert_eq!(preview["isError"], false, "{preview}");
    assert_eq!(app.project.to_json_pretty().unwrap(), before);
    let id = app.coproducer.preview.as_ref().unwrap().id().to_string();
    let apply = rpc(&mut app, &ctx, "apply_preview", json!({"preview_id":id}));
    assert_eq!(apply["isError"], false, "{apply}");
    let after = app.project.to_json_pretty().unwrap();
    let song = daw_core::Project::from_json(&after).unwrap();
    assert!(
        (song
            .tracks
            .iter()
            .find(|t| t.name == "Scratch piano")
            .unwrap()
            .volume
            - 0.3)
            .abs()
            < 0.001
    );
    let again = rpc(&mut app, &ctx, "apply_preview", json!({"preview_id":id}));
    assert_eq!(again["isError"], true, "{again}");
    assert_eq!(app.edits.undo_len(), undo + 1);
    let ok = rpc(&mut app, &ctx, "undo", json!({}));
    assert_eq!(ok["isError"], false);
    assert_eq!(app.project.to_json_pretty().unwrap(), before);
    let ok = rpc(&mut app, &ctx, "redo", json!({}));
    assert_eq!(ok["isError"], false);
    assert_eq!(app.project.to_json_pretty().unwrap(), after);
}
