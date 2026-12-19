//! Exercise the desktop edit, history, file and offline playback paths together.

use super::*;
use crate::project_files::ProjectAction;
use daw_core::{AutomationLane, ParamLane};
use daw_engine::{ExportConfig, ExportRange, WavFormat, export_project_to_wav};
use daw_mcp::plugins::resolve_plugin_config;
use daw_mcp::tools::call_tool_with_discovery;

fn call(app: &mut DawApp, tool: &str, args: &Value) -> Result<Value, String> {
    call_tool_with_discovery(&mut DawAppMcpAdapter { app, ui_time: 1.0 }, tool, args)
}

fn automated_song() -> Project {
    let mut project = Project::demo_4bar();
    project.transport.loop_region.end_tick = 960;
    let track = &mut project.tracks[0];
    track.volume = 0.1;
    track
        .clap_effects
        .push(resolve_plugin_config("compressor", &[], Some(false)).unwrap());
    let mut lane = AutomationLane {
        enabled: true,
        ..Default::default()
    };
    // 12 to 18 dB of automated gain, well above both the 0 dB default and
    // the 3 dB manual edit. Ignoring automation would reverse the RMS test.
    lane.insert_point(0, 0.5);
    lane.insert_point(960, 0.75);
    lane.points[0].curve = 0.25;
    track.param_automation.push(ParamLane {
        slot: 1,
        plugin_uid: 0,
        param_id: 5,
        name: "Makeup".into(),
        min: 0.,
        max: 24.,
        stepped: false,
        lane,
    });
    project.normalize_derived_state();
    project
}

fn render(project: &Project) -> Vec<f32> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mix.wav");
    export_project_to_wav(
        project,
        &path,
        ExportConfig {
            format: WavFormat::Float32,
            range: ExportRange::LoopRegion,
            tail_secs: 0.,
            ..Default::default()
        },
    )
    .unwrap();
    hound::WavReader::open(path)
        .unwrap()
        .into_samples::<f32>()
        .map(Result::unwrap)
        .collect()
}

fn assert_render(project: &Project, expected: &[f32]) {
    let actual = render(project);
    assert_eq!(actual.len(), expected.len());
    if let Some(index) = actual.iter().zip(expected).position(|(a, b)| a != b) {
        panic!(
            "Sample {index} changed from {} to {}",
            expected[index], actual[index]
        );
    }
}

fn rms(samples: &[f32]) -> f32 {
    (samples.iter().map(|x| x * x).sum::<f32>() / samples.len() as f32).sqrt()
}

fn assert_compressor(app: &DawApp, original: &ParamLane, automated: bool, makeup: f64) {
    let track = &app.project.tracks[0];
    let mut expected = original.clone();
    expected.lane.enabled = automated;
    assert_eq!(track.param_automation, [expected]);
    let cfg = &track.clap_effects[0];
    let params = inspect_builtin_params(&cfg.plugin_id, &cfg.state_blob).unwrap();
    assert_eq!(
        params.iter().find(|p| p.name == "Makeup").unwrap().value,
        makeup
    );
}

pub(super) fn save_and_reopen(app: &mut DawApp, path: &Path) -> DawApp {
    app.save_project_as(path.to_owned(), false, false, 2.);
    assert!(app.poll_pending_save(true, 2.));
    assert!(!app.edits.is_dirty());
    let mut reopened = DawApp::new();
    reopened.request_project_action(ProjectAction::Open(path.to_owned()), 3.);
    assert_eq!(reopened.doc.path.as_deref(), Some(path));
    assert!(!reopened.edits.is_dirty());
    assert!(!reopened.edits.can_undo());
    assert!(!reopened.edits.can_redo());
    reopened
}

#[test]
fn compressor_automation_preview_apply_undo_and_reopen_match_offline_audio() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = DawApp::new();
    app.project = automated_song();
    app.edits.reset(&app.project, false);
    let before = app.project.clone();
    let original = &before.tracks[0].param_automation[0];
    let automated = render(&before);
    let mut args = json!({"track":before.tracks[0].id, "slot":"effect:0", "params":{"Makeup":3}});
    let err = call(&mut app, "set_plugin_params", &args).unwrap_err();
    assert!(err.contains("active automation"), "{err}");
    args["disable_automation"] = json!(true);
    let mut batch = json!({"label":"Set makeup", "dry_run":true, "actions":[
        {"tool":"set_plugin_params", "args":args}
    ]});
    let preview = call(&mut app, "batch", &batch).unwrap();
    let report = &preview["results"][0]["result"];
    assert_eq!(report["disabled_automation"], json!([5]));
    assert_eq!(app.project, before);
    assert!(!app.edits.is_dirty());
    assert!(!app.edits.can_undo());
    assert_render(&app.project, &automated);

    batch["dry_run"] = json!(false);
    if let Some(id) = preview.get("preview_id") {
        batch["preview_id"] = id.clone();
    }
    let applied = call(&mut app, "batch", &batch).unwrap();
    assert_eq!(applied["results"], preview["results"]);
    assert_compressor(&app, original, false, 3.);
    assert_eq!(
        app.edits.undo_labels(&app.project),
        ["Co-Producer: Set makeup"]
    );
    assert!(app.edits.is_dirty());
    let manual = render(&app.project);
    let (manual_rms, automated_rms) = (rms(&manual), rms(&automated));
    assert!(
        manual_rms > 1e-5 && automated_rms > 2. * manual_rms,
        "Expected audible manual gain below automated gain, got {manual_rms} and {automated_rms}"
    );
    let reopened = save_and_reopen(&mut app, &dir.path().join("manual.overdaw.json"));
    assert_compressor(&reopened, original, false, 3.);
    assert_render(&reopened.project, &manual);

    call(&mut app, "undo", &json!({})).unwrap();
    assert_compressor(&app, original, true, 0.);
    assert!(app.edits.is_dirty());
    assert!(!app.edits.can_undo());
    assert_eq!(
        app.edits.redo_labels(&app.project),
        ["Co-Producer: Set makeup"]
    );
    assert_render(&app.project, &automated);
    let reopened = save_and_reopen(&mut app, &dir.path().join("automated.overdaw.json"));
    assert_compressor(&reopened, original, true, 0.);
    assert_render(&reopened.project, &automated);

    // The live setter has its own desktop commit and audio dispatch path.
    let direct = call(&mut app, "set_plugin_params", &args).unwrap();
    assert_eq!(direct["disabled_automation"], report["disabled_automation"]);
    assert_eq!(app.edits.undo_len(), 1);
    assert!(!app.edits.can_redo());
    assert_compressor(&app, original, false, 3.);
    assert_render(&app.project, &manual);
    call(&mut app, "undo", &json!({})).unwrap();
    assert_compressor(&app, original, true, 0.);
    assert!(!app.edits.is_dirty());
}
