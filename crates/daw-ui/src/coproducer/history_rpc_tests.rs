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
fn mcp_undo_leaves_a_live_latch_write_running() {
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
        .clone();
    let refused = rpc(&mut app, &ctx, "undo", json!({}));
    assert_eq!(refused["isError"], true, "{refused}");
    assert!(
        refused.to_string().contains("writing automation"),
        "{refused}"
    );
    // The write was neither committed nor taken back.
    assert!(app.edits.batch_open());
    assert_eq!(app.edits.undo_len(), 0);
    assert_eq!(
        app.project.track(track).unwrap().pan_automation.points,
        pending
    );
    let refused = rpc(&mut app, &ctx, "redo", json!({}));
    assert_eq!(refused["isError"], true, "{refused}");
    assert!(app.edits.batch_open());
}
#[test]
fn mcp_undo_and_redo_never_move_the_users_own_steps() {
    let (mut app, ctx) = session();
    let track = app.project.tracks[0].id;
    let ok = rpc(&mut app, &ctx, "create_track", json!({"name":"Vocal comp"}));
    assert_eq!(ok["isError"], false, "{ok}");
    // The user then records a latch write of their own.
    write_latch(&mut app, track);
    app.finish_auto_write(0.0);
    assert!(!app.edits.batch_open());
    let written = app.project.track(track).unwrap().pan_automation.clone();
    assert!(!written.points.is_empty());
    let undo = app.edits.undo_len();
    let refused = rpc(&mut app, &ctx, "undo", json!({}));
    assert_eq!(refused["isError"], true, "{refused}");
    assert!(refused.to_string().contains("user's own edit"), "{refused}");
    assert_eq!(app.edits.undo_len(), undo);
    assert_eq!(app.project.track(track).unwrap().pan_automation, written);
    assert!(app.project.tracks.iter().any(|t| t.name == "Vocal comp"));

    // Once the user undoes their write, the Co-Producer step is next again,
    // but the user's write waiting in redo is still theirs alone.
    assert!(app.perform_undo(0.0));
    let refused = rpc(&mut app, &ctx, "redo", json!({}));
    assert_eq!(refused["isError"], true, "{refused}");
    assert!(refused.to_string().contains("user's own edit"), "{refused}");
    let ok = rpc(&mut app, &ctx, "undo", json!({}));
    assert_eq!(ok["isError"], false, "{ok}");
    assert!(!app.project.tracks.iter().any(|t| t.name == "Vocal comp"));
    let ok = rpc(&mut app, &ctx, "redo", json!({}));
    assert_eq!(ok["isError"], false, "{ok}");
    assert!(app.project.tracks.iter().any(|t| t.name == "Vocal comp"));

    // A new user edit ends redo, exactly as before.
    let ok = rpc(&mut app, &ctx, "undo", json!({}));
    assert_eq!(ok["isError"], false, "{ok}");
    write_latch(&mut app, track);
    app.finish_auto_write(0.0);
    let refused = rpc(&mut app, &ctx, "redo", json!({}));
    assert_eq!(refused["isError"], true);
    assert!(refused.to_string().contains("nothing to redo"), "{refused}");
    assert!(!app.project.tracks.iter().any(|t| t.name == "Vocal comp"));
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

#[test]
fn transport_loop_only_sends_a_command_for_a_committed_edit() {
    let (mut app, ctx) = session();
    let _engine = crate::edit::tests::attach_engine(&mut app);
    let (tx, mut commands) = rtrb::RingBuffer::new(32);
    app.audio.engine.as_mut().unwrap().cmd_tx = crate::engine_commands::EngineCommands::new(tx);
    let enabled = !app.project.transport.loop_region.enabled;
    let toggle = |app: &mut DawApp| {
        let result = rpc(app, &ctx, "transport", json!({"loop_enabled":enabled}));
        assert_eq!(result["isError"], false, "{result}");
    };

    toggle(&mut app);
    assert_eq!(app.edits.undo_len(), 1);
    assert_eq!(app.edits.next_undo_label(), Some("Co-Producer: transport"));
    assert_eq!(app.project.transport.loop_region.enabled, enabled);
    assert!(
        matches!(commands.pop(), Ok(daw_core::Command::SetLoopEnabled(value)) if value == enabled)
    );
    assert!(commands.is_empty());

    // An unchanged edit makes commit_labeled_edit return false. It must
    // neither add an undo step nor write a redundant command to the engine.
    toggle(&mut app);
    assert_eq!(app.edits.undo_len(), 1);
    assert!(
        commands.is_empty(),
        "no loop command for an uncommitted edit"
    );
}
