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
    app.try_arrangement(&ctx, key, Request::Variation(0), |job, _| {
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
    let deadline = Instant::now() + Duration::from_secs(180);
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
    assert!(
        app.try_arrangement(&ctx, key, Request::Variation(0), render)
            .is_err()
    );
    app.coproducer.read_only = false;
    assert!(
        app.try_arrangement(&ctx, (key.0 + 1, key.1), Request::Variation(0), render)
            .is_err()
    );
    app.try_arrangement(&ctx, key, Request::Variation(0), render)
        .unwrap();
    assert!(
        app.try_arrangement(&ctx, key, Request::Variation(0), render)
            .is_err()
    );
    app.keep_original();
    assert!(app.coproducer.preview.is_none());
    assert!(app.coproducer.memory.alternatives().is_empty());
    assert_eq!(app.project, before);
    app.project.clip_mut(track, target).unwrap().notes[0].pitch += 1;
    assert!(
        app.try_arrangement(&ctx, key, Request::Variation(0), render)
            .is_err()
    );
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
    app.try_arrangement(&ctx, key, Request::Variation(0), |_, _| {
        Err("Cancelled".into())
    })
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
    let deadline = Instant::now() + Duration::from_secs(60);
    while view.ready.is_none() {
        view.update(&ctx, &app.project, (2, 0));
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    let (key, report) = view.ready.as_ref().unwrap();
    assert_eq!(*key, (2, 0));
    assert!(report.rows.is_empty());
}

#[test]
fn transitions_preserve_the_source_loop_and_target_only_the_outgoing_chord() {
    let (mut app, ctx, _, _) = fixture();
    app.project = crate::demo::Starter::Song.project();
    let before = app.project.clone();
    let key = cache(&mut app);
    let rows = &app
        .coproducer
        .arrangement
        .ready
        .as_ref()
        .unwrap()
        .1
        .transitions;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].name, "Intro → Verse");
    assert!(rows[0].choices[0].is_none());
    assert_eq!(rows[1].name, "Verse → Chorus");
    assert!(rows[1].choices.iter().all(Option::is_some));
    let render: audition::Renderer = |_, _| Err("Cancelled".into());
    app.coproducer.read_only = true;
    assert!(
        app.try_arrangement(&ctx, key, Request::Transition(1), render)
            .is_err()
    );
    app.coproducer.read_only = false;
    app.try_arrangement(&ctx, key, Request::Transition(1), render)
        .unwrap();
    assert_eq!(
        app.coproducer.trial.as_ref().unwrap().range,
        [11 * BAR, 13 * BAR]
    );
    let choices = app
        .coproducer
        .memory
        .directions(app.coproducer.preview.as_ref().unwrap());
    assert_eq!(choices.len(), 3);
    let keys = before.tracks[0].id;
    let drums = before.tracks.iter().find(|t| t.name == "Drums").unwrap().id;
    for p in choices {
        let result = p.projects().1;
        let kit = result.track(drums).unwrap();
        assert_eq!(kit.clips[0], before.track(drums).unwrap().clips[0]);
        let a = &before.track(keys).unwrap().clips[0].notes;
        let b = &result.track(keys).unwrap().clips[0].notes;
        for n in a.iter().filter(|n| n.start_tick != 11 * BAR) {
            assert!(b.contains(n));
        }
        match p.direction() {
            'A' => {
                assert_eq!(a, b);
                let fill = &kit.clips[1];
                assert_eq!((fill.start_tick, fill.length_ticks), (12 * BAR - 960, 960));
                assert_eq!(fill.notes.len(), 3);
                assert!(
                    fill.notes
                        .iter()
                        .all(|n| n.pitch == 38 && n.end_tick() <= 960)
                );
            }
            'B' => {
                assert_eq!(b.len(), a.len() + 9);
                for n in b
                    .iter()
                    .filter(|n| n.start_tick > 11 * BAR && n.start_tick < 12 * BAR)
                {
                    assert!(n.end_tick() <= 12 * BAR);
                    assert!(a.iter().any(|old| old.start_tick == 11 * BAR
                        && n.pitch == old.pitch
                        && n.channel == old.channel));
                }
            }
            'C' => {
                assert_eq!(b.len(), a.len());
                assert!(
                    b.iter()
                        .filter(|n| n.start_tick == 11 * BAR)
                        .all(|n| n.duration_ticks == BAR - 960)
                );
            }
            _ => unreachable!(),
        }
    }
    app.keep_original();
    assert_eq!(app.project, before);
    assert!(app.coproducer.preview.is_none());
    assert!(app.coproducer.memory.alternatives().is_empty());
    assert_eq!(app.edits.undo_len(), 0);
}

#[test]
fn transitions_use_outgoing_meter_skip_occupied_hits_and_ignore_mid_bar_markers() {
    let (mut app, _, track, _) = fixture();
    let p = &mut app.project;
    p.transport.time_signature = daw_core::TimeSignature {
        numerator: 6,
        denominator: 8,
    };
    let clip = p.tracks[0].clips[0].id;
    p.clip_mut(track, clip).unwrap().length_ticks = 2880;
    p.add_section(0, "A");
    p.add_section(2880, "B");
    p.add_section(3180, "Mid");
    p.signature_points.push(daw_core::SignaturePoint {
        tick: 2880,
        signature: daw_core::TimeSignature::FOUR_FOUR,
    });
    p.add_note_with_channel(track, clip, 38, 80, 2520, 110, Some(9))
        .unwrap();
    let report = scan::scan(p);
    assert_eq!(report.transitions.len(), 1);
    let row = &report.transitions[0];
    let fill = &row.choices[0].as_ref().unwrap()["actions"][0]["args"];
    assert_eq!(fill["clip_start"]["ticks"], 2400);
    assert_eq!(fill["clip_length"]["ticks"], 480);
    assert_eq!(fill["notes"][0]["start"]["ticks"], 240);
    assert_eq!(fill["notes"][1]["start"]["ticks"], 360);
    assert_eq!(fill["notes"][0]["channel"], 9);
    p.add_note_with_channel(track, clip, 38, 80, 2640, 110, Some(9))
        .unwrap();
    assert!(scan::scan(p).transitions[0].choices[0].is_none());
}

#[test]
fn transitions_render_three_directions_apply_and_undo() {
    let (mut app, ctx, track, target) = fixture();
    app.project.add_section(0, "Start");
    app.project.add_section(2 * BAR, "Return");
    let outgoing = app.project.add_clip(track, "Phrase", BAR, BAR).unwrap();
    app.project
        .add_note(track, outgoing, 60, 70, 0, 240)
        .unwrap();
    app.project
        .add_note_with_channel(track, outgoing, 38, 90, 960, 180, Some(9))
        .unwrap();
    app.project
        .add_note(track, outgoing, 64, 80, 2880, 240)
        .unwrap();
    let before = app.project.clone();
    let key = cache(&mut app);
    app.try_arrangement(&ctx, key, Request::Transition(0), |job, _| {
        daw_mcp::analysis::bounce_and_analyze_project(&job.project, None, &job.args)
    })
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(180);
    let id = app.coproducer.preview.as_ref().unwrap().id().to_owned();
    loop {
        app.poll_coproducer(&ctx, 0.);
        let status = app.verification_status(&id).unwrap();
        if status["state"] != "checking" {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    let choices = app
        .coproducer
        .memory
        .directions(app.coproducer.preview.as_ref().unwrap());
    assert_eq!(choices.len(), 3);
    for p in &choices {
        let status = app.verification_status(p.id()).unwrap();
        assert_eq!(status["state"], "verified", "{status}");
        assert_eq!(
            p.projects().1.clip(track, target),
            before.clip(track, target)
        );
    }
    let breakdown = choices[2].id().to_owned();
    assert_eq!(app.project, before);
    let mut host = DawAppMcpAdapter {
        app: &mut app,
        ui_time: 0.,
    };
    accept_preview(&mut host, &breakdown).unwrap();
    assert_eq!(
        host.app.project.clip(track, outgoing).unwrap().notes.len(),
        2
    );
    assert_eq!(host.app.edits.undo_len(), 1);
    host.undo().unwrap();
    assert_eq!(app.project, before);
}

#[test]
fn transitions_turn_falling_velocities_into_a_ramp_and_skip_quiet_endings() {
    let (mut app, _, track, _) = fixture();
    let p = &mut app.project;
    p.add_section(BAR, "Arrival");
    let clip = p.tracks[0].clips[0].id;
    assert!(
        scan::scan(p).transitions[0]
            .choices
            .iter()
            .all(Option::is_none)
    );
    p.clip_mut(track, clip).unwrap().notes[0].velocity = 115;
    p.add_note(track, clip, 64, 40, 2880, 240).unwrap();
    let report = scan::scan(p);
    let build = report.transitions[0].choices[1].as_ref().unwrap();
    let levels: Vec<_> = build["actions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["args"]["velocity"].as_u64().unwrap())
        .collect();
    assert_eq!(levels, vec![65, 81, 97]);
}

#[test]
fn energy_counts_playback_layers_once_and_only_offers_plain_midi() {
    let (mut app, _, track, target) = fixture();
    let p = &mut app.project;
    let source = p.tracks[0].clips[0].id;
    let clip = p.clip_mut(track, source).unwrap();
    clip.length_ticks = 2 * BAR;
    clip.notes[1].duration_ticks = BAR;
    let clip = p.clip_mut(track, target).unwrap();
    clip.looped = true;
    clip.loop_length_ticks = Some(BAR / 2);
    p.add_audio_clip(track, "Bed", "unused.wav", 0, BAR)
        .unwrap();
    let extra = p.add_track("Audio").unwrap();
    p.add_audio_clip(extra, "Stem", "unused.wav", BAR, BAR)
        .unwrap();
    let points = scan::scan(p).energy.points;
    assert_eq!(
        points
            .iter()
            .map(|p| (p.layers, p.attacks))
            .collect::<Vec<_>>(),
        [(1, 2), (2, 0), (1, 4)]
    );
    assert!(points.iter().all(|point| point.choices(p).is_empty()));
    p.track_mut(extra).unwrap().solo = true;
    let points = scan::scan(p).energy.points;
    assert_eq!(
        points.iter().map(|p| p.layers).collect::<Vec<_>>(),
        [0, 1, 0]
    );
    p.track_mut(extra).unwrap().muted = true;
    p.track_mut(extra).unwrap().solo = false;
    let t = p.track_mut(track).unwrap();
    t.frozen = Some(t.audio_clips[0].clone());
    let points = scan::scan(p).energy.points;
    assert_eq!(
        points
            .iter()
            .map(|p| (p.layers, p.attacks))
            .collect::<Vec<_>>(),
        [(1, 0), (0, 0), (0, 0)]
    );
}

#[test]
fn energy_tracks_steady_runs_meter_and_scan_limits() {
    let (mut app, _, track, target) = fixture();
    let p = &mut app.project;
    p.tracks[0].clips.clear();
    assert!(scan::scan(p).energy.points.is_empty());
    let clip = p.add_clip(track, "Loop", 0, BAR * 8).unwrap();
    assert_ne!(target, clip);
    p.add_note(track, clip, 60, 90, 0, 120).unwrap();
    let c = p.clip_mut(track, clip).unwrap();
    c.looped = true;
    c.loop_length_ticks = Some(BAR);
    let flow = scan::scan(p).energy;
    assert_eq!(flow.points[flow.selected].steady, 8);
    p.signature_points.push(daw_core::SignaturePoint {
        tick: BAR * 4,
        signature: daw_core::TimeSignature {
            numerator: 2,
            denominator: 4,
        },
    });
    let flow = scan::scan(p).energy;
    assert_eq!(flow.points.len(), 12);
    assert!(flow.points[4].score > flow.points[3].score);
    assert_eq!(flow.points[5].score, 0.);
    let c = p.clip_mut(track, clip).unwrap();
    c.length_ticks = BAR * 5000;
    c.loop_length_ticks = Some(1);
    let flow = scan::scan(p).energy;
    assert!(flow.truncated && flow.incomplete);
    assert_eq!(flow.points.len(), 4096);
}

#[test]
fn dense_muted_midi_track_does_not_blank_energy_graph() {
    let (mut app, _, track, _) = fixture();
    let p = &mut app.project;
    let muted = p.add_track("Dense Muted").unwrap();
    let big = p.add_clip(muted, "Huge", 0, BAR * 4).unwrap();
    {
        let c = p.clip_mut(muted, big).unwrap();
        c.notes.reserve(55_000);
        for i in 0..55_000u64 {
            c.notes.push(daw_core::MidiNote {
                id: 100_000 + i,
                pitch: 60,
                start_tick: i % (BAR * 4),
                duration_ticks: 60,
                velocity: 80,
                channel: None,
            });
        }
    }
    p.track_mut(muted).unwrap().muted = true;
    let audible_clip = p.add_clip(track, "Play", 0, BAR * 2).unwrap();
    p.add_note(track, audible_clip, 60, 100, 0, 240).unwrap();
    let report = scan::scan(p);
    assert!(!report.limited, "muted track must not trip scan limit");
    assert!(
        !report.energy.incomplete,
        "muted track must not blank Energy graph"
    );
    assert!(report.energy.points.iter().any(|pt| pt.score > 0.0));
}

#[test]
fn energy_accent_requires_approval_and_undo_restores_exact_song() {
    let (mut app, ctx, track, target) = fixture();
    let before = app.project.clone();
    let key = cache(&mut app);
    let render: audition::Renderer =
        |job, _| daw_mcp::analysis::bounce_and_analyze_project(&job.project, None, &job.args);
    app.coproducer.read_only = true;
    assert!(
        app.try_arrangement(&ctx, key, Request::Energy(2), render)
            .is_err()
    );
    app.coproducer.read_only = false;
    app.try_arrangement(&ctx, key, Request::Energy(2), render)
        .unwrap();
    assert_eq!(
        app.coproducer.trial.as_ref().unwrap().range,
        [2 * BAR, 3 * BAR]
    );
    let id = app.coproducer.preview.as_ref().unwrap().id().to_owned();
    let deadline = Instant::now() + Duration::from_secs(180);
    loop {
        app.poll_coproducer(&ctx, 0.);
        let status = app.verification_status(&id).unwrap();
        if status["state"] != "checking" {
            assert_eq!(status["state"], "verified", "{status}");
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(app.project, before);
    let mut expected = before.clone();
    expected.clip_mut(track, target).unwrap().notes[0].velocity += 16;
    let mut host = DawAppMcpAdapter {
        app: &mut app,
        ui_time: 0.,
    };
    accept_preview(&mut host, &id).unwrap();
    assert_eq!(host.app.project, expected);
    assert_eq!(host.app.edits.undo_len(), 1);
    host.undo().unwrap();
    assert_eq!(app.project, before);
}
