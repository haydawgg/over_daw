use super::*;
use daw_mcp::tools::accept_preview;
use std::time::{Duration, Instant};

const BAR: u64 = 3840;

fn fixture() -> (DawApp, egui::Context, u64, u64) {
    let mut app = DawApp::new();
    let ctx = egui::Context::default();
    app.coproducer.enabled = false;
    app.coproducer.read_only = false;
    app.coproducer.propose_only = false;
    app.poll_coproducer(&ctx, 0.);
    let track = app.project.tracks[0].id;
    let source = app.project.add_clip(track, "First", 0, BAR).unwrap();
    let target = app.project.add_clip(track, "Return", 2 * BAR, BAR).unwrap();
    for id in [source, target] {
        app.project.add_note(track, id, 60, 80, 0, 240).unwrap();
        app.project.add_note(track, id, 64, 90, 960, 240).unwrap();
    }
    app.selected_track_id = None;
    app.selected_clip = None;
    (app, ctx, track, target)
}

fn cache(app: &mut DawApp) -> Revision {
    let key = (app.doc.generation, app.edits.history().revision());
    app.coproducer.arrangement.ready = Some((key, scan::scan(&app.project)));
    key
}

#[test]
fn detects_chord_cycle_across_sections_and_keeps_chords_together() {
    let project = crate::demo::Starter::Song.project();
    let report = scan::scan(&project);
    assert_eq!(report.rows.len(), 1);
    let row = &report.rows[0];
    assert_eq!(
        (
            row.bars,
            row.returns.len() + 1,
            row.returns[row.selected].start
        ),
        (4, 5, BAR * 16)
    );
    assert_eq!(row.source, "Bars 1–4 · Intro");
    assert_eq!(row.returns[row.selected].label, "Bars 17–20 · Chorus");
    assert_eq!(row.batches.len(), 2);
    for batch in &row.batches {
        let args = &batch["actions"][0]["args"];
        assert_eq!(args["note_ids"].as_array().unwrap().len(), 3);
        assert_eq!(args["track"], row.track);
    }
}

#[test]
fn detects_disjoint_returns_without_markers_and_rejects_false_matches() {
    let (app, _, track, target) = fixture();
    let report = scan::scan(&app.project);
    let row = &report.rows[0];
    assert_eq!(
        (
            row.bars,
            row.returns.len() + 1,
            row.returns[row.selected].start
        ),
        (1, 2, 2 * BAR)
    );
    assert_eq!(row.returns[row.selected].label, "Bar 3");
    assert_eq!(row.batches[0]["actions"][0]["args"]["clip_id"], target);
    for change in 0..10 {
        let mut project = app.project.clone();
        let clip = project.clip_mut(track, target).unwrap();
        match change {
            0 => clip.notes[0].pitch += 1,
            1 => clip.notes[0].velocity += 1,
            2 => clip.notes[0].duration_ticks += 1,
            3 => clip.notes[0].start_tick += 1,
            4 => clip.notes[0].channel = Some(12),
            5 => clip.muted = true,
            6 => clip.looped = true,
            7 => project.track_mut(track).unwrap().muted = true,
            8 => {
                project.add_clip(track, "Overlap", BAR * 2, 240).unwrap();
            }
            _ => project.signature_points.push(daw_core::SignaturePoint {
                tick: BAR * 2,
                signature: daw_core::TimeSignature {
                    numerator: 8,
                    denominator: 8,
                },
            }),
        }
        assert!(scan::scan(&project).rows.is_empty(), "change {change}");
    }
}

#[test]
fn one_bar_groove_is_not_counted_as_longer_overlapping_phrases() {
    let (mut app, _, track, _) = fixture();
    let other = app.project.add_track("Pulse").unwrap();
    let clip = app.project.add_clip(other, "Pulse", 0, BAR * 8).unwrap();
    for i in 0..8 {
        app.project
            .add_note(other, clip, 48, 90, BAR * i, 480)
            .unwrap();
    }
    let report = scan::scan(&app.project);
    assert_eq!(report.rows.len(), 2);
    assert_eq!(report.rows[0].track, track);
    let row = &report.rows[1];
    assert_eq!(
        (
            row.bars,
            row.returns.len() + 1,
            row.returns[row.selected].start
        ),
        (1, 8, BAR * 7)
    );
    assert_eq!(row.batches[0]["actions"][0]["args"]["duration_ticks"], 240);
}

#[test]
fn variations_verify_only_the_return_and_apply_once_with_undo() {
    let (mut app, ctx, track, target) = fixture();
    let before = app.project.clone();
    let key = cache(&mut app);
    app.try_variations(&ctx, key, 0, |job, _| {
        daw_mcp::analysis::bounce_and_analyze_project(&job.project, None, &job.args)
    })
    .unwrap();
    assert!(app.coproducer.panel_open);
    assert!(!app.coproducer.is_running());
    assert_eq!(
        app.coproducer.trial.as_ref().unwrap().range,
        [2 * BAR, 3 * BAR]
    );
    let ids: Vec<_> = app
        .coproducer
        .memory
        .directions(app.coproducer.preview.as_ref().unwrap())
        .iter()
        .map(|p| p.id().to_owned())
        .collect();
    assert_eq!(ids.len(), 2);
    let deadline = Instant::now() + Duration::from_secs(45);
    loop {
        app.poll_coproducer(&ctx, 0.);
        let status = app.verification_status(&ids[0]).unwrap();
        if status["state"] != "checking" {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut early = before.clone();
    early.clip_mut(track, target).unwrap().notes[1].start_tick = 480;
    let mut quiet = before.clone();
    quiet.clip_mut(track, target).unwrap().notes[1].velocity = 70;
    for p in app
        .coproducer
        .memory
        .directions(app.coproducer.preview.as_ref().unwrap())
    {
        let status = app.verification_status(p.id()).unwrap();
        assert_eq!(status["state"], "verified", "{status}");
        let expected = if p.label().contains("Early pickup") {
            &early
        } else {
            &quiet
        };
        assert_eq!(p.projects().1, expected);
    }
    assert_eq!(app.project, before);
    let mut host = DawAppMcpAdapter {
        app: &mut app,
        ui_time: 0.,
    };
    accept_preview(&mut host, &ids[0]).unwrap();
    assert!(host.app.project == early || host.app.project == quiet);
    assert_eq!(host.app.edits.undo_len(), 1);
    host.undo().unwrap();
    assert_eq!(app.project, before);
}

#[test]
fn stale_results_lock_and_keep_original_never_change_a_song() {
    let (mut app, ctx, track, target) = fixture();
    let before = app.project.clone();
    let key = cache(&mut app);
    let render: audition::Renderer = |_, _| Err("Cancelled".into());
    app.coproducer.read_only = true;
    assert!(app.try_variations(&ctx, key, 0, render).is_err());
    app.coproducer.read_only = false;
    assert!(
        app.try_variations(&ctx, (key.0 + 1, key.1), 0, render)
            .is_err()
    );
    app.try_variations(&ctx, key, 0, render).unwrap();
    assert!(app.try_variations(&ctx, key, 0, render).is_err());
    app.keep_original();
    assert!(app.coproducer.preview.is_none());
    assert!(app.coproducer.memory.alternatives().is_empty());
    assert_eq!(app.project, before);
    app.project.clip_mut(track, target).unwrap().notes[0].pitch += 1;
    assert!(app.try_variations(&ctx, key, 0, render).is_err());
    assert!(app.coproducer.preview.is_none());
    assert_eq!(app.edits.undo_len(), 0);
}

#[test]
fn selected_return_targets_its_own_chord_and_cleanup_handles_a_changed_project() {
    let (mut app, ctx, _, _) = fixture();
    app.project = crate::demo::Starter::Song.project();
    let before = app.project.clone();
    let key = cache(&mut app);
    let row = &mut app.coproducer.arrangement.ready.as_mut().unwrap().1.rows[0];
    row.select(0, &app.project.signature_map());
    let id = row.track;
    app.try_variations(&ctx, key, 0, |_, _| Err("Cancelled".into()))
        .unwrap();
    assert_eq!(
        app.coproducer.trial.as_ref().unwrap().range,
        [4 * BAR, 8 * BAR]
    );
    for p in app
        .coproducer
        .memory
        .directions(app.coproducer.preview.as_ref().unwrap())
    {
        let mut expected = before.clone();
        for n in &mut expected.track_mut(id).unwrap().clips[0].notes {
            if n.start_tick == BAR * 6 {
                if p.label().contains("Leave space") {
                    n.duration_ticks -= 480;
                } else {
                    n.velocity = 64;
                }
            }
        }
        assert_eq!(p.projects().1, &expected);
    }
    app.project.master_volume = 0.5;
    app.expire_trial();
    assert!(app.coproducer.preview.is_none());
    assert!(app.coproducer.trial.is_none());
    assert_eq!(app.project.master_volume, 0.5);
    assert_eq!(app.edits.undo_len(), 0);
}

#[test]
fn stale_background_result_is_dropped_even_when_track_ids_match() {
    let (mut app, ctx, track, target) = fixture();
    let view = &mut app.coproducer.arrangement;
    view.update(&ctx, &app.project, (1, 0));
    app.project.clip_mut(track, target).unwrap().muted = true;
    let deadline = Instant::now() + Duration::from_secs(5);
    while view.ready.is_none() {
        view.update(&ctx, &app.project, (2, 0));
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    let (key, report) = view.ready.as_ref().unwrap();
    assert_eq!(*key, (2, 0));
    assert!(report.rows.is_empty());
}
