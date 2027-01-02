//! Check song on songs that use plug-ins from files, good ones and bad ones.
//! Every render runs in a real worker process (this test program again).
use super::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// Runs `test` again in a process whose plug-in folder holds the test bundle.
/// Returns the bundle there, and `None` in the process that only waits.
fn with_bundle(test: &str) -> Option<PathBuf> {
    const VAR: &str = "OVERDAW_TEST_CHECK_BUNDLE";
    if let Some(path) = std::env::var_os(VAR) {
        return Some(path.into());
    }
    let file = format!(
        "{}clap_test_entry{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    );
    let exe = std::env::current_exe().unwrap();
    let library = exe
        .ancestors()
        .map(|dir| dir.join("examples").join(&file))
        .find(|path| path.is_file())
        .expect("build the plug-ins first: cargo build -p daw-engine --example clap_test_entry");
    let folder = tempfile::tempdir().unwrap();
    let bundle = folder.path().join("Faulty.clap");
    if cfg!(target_os = "macos") {
        let contents = bundle.join("Contents");
        std::fs::create_dir_all(contents.join("MacOS")).unwrap();
        std::fs::copy(library, contents.join("MacOS/Faulty")).unwrap();
        std::fs::write(
            contents.join("Info.plist"),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>Faulty</string>
<key>CFBundleIdentifier</key><string>org.overdaw.test.faulty</string>
<key>CFBundleName</key><string>Faulty</string>
<key>CFBundlePackageType</key><string>BNDL</string>
</dict></plist>"#,
        )
        .unwrap();
    } else {
        std::fs::copy(library, &bundle).unwrap();
    }
    let status = std::process::Command::new(exe)
        .args([
            "--exact",
            &format!("coproducer::outside_check_tests::{test}"),
            "--nocapture",
        ])
        .env("CLAP_PATH", folder.path())
        .env(VAR, &bundle)
        .status()
        .unwrap();
    assert!(status.success(), "{test} failed in its own process");
    None
}

fn plugin(bundle: &Path, id: &str, name: &str) -> daw_core::ClapPluginConfig {
    daw_core::ClapPluginConfig {
        bundle_path: bundle.to_string_lossy().into_owned(),
        plugin_id: id.into(),
        plugin_name: name.into(),
        isolated: true,
        ..Default::default()
    }
}

/// One bar each of Lead, Bass and Keys, with audible built-in sounds.
fn song() -> Project {
    let mut p = Project::demo_4bar();
    p.tracks[0].name = "Lead".into();
    let notes = p.tracks[0].clips[0].notes.clone();
    for (i, name) in [(1, "Bass"), (2, "Keys")] {
        let id = p.add_track(name).unwrap();
        let clip = p.add_clip(id, name, 0, 1920).unwrap();
        let track = p.track_mut(id).unwrap();
        let clip = track.clips.iter_mut().find(|c| c.id == clip).unwrap();
        clip.notes = notes.iter().take(10).cloned().collect();
        for note in &mut clip.notes {
            note.id += 100_000 * i;
            note.pitch += 2 * i as u8;
        }
    }
    p
}

fn start(app: &mut DawApp, args: Value) -> Value {
    let mut all = json!({"action":"start","start_tick":0,"end_tick":1920,"tail_secs":0});
    for (key, value) in args.as_object().unwrap() {
        all[key] = value.clone();
    }
    tool(app, all)["job_id"].clone()
}

fn tool(app: &mut DawApp, args: Value) -> Value {
    daw_mcp::tools::call_tool(
        &mut DawAppMcpAdapter { app, ui_time: 1. },
        "analysis_job",
        &args,
    )
    .unwrap()
}

fn finish(app: &mut DawApp, id: &Value) -> Value {
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let job = tool(app, json!({"action":"result","job_id":id}));
        if job["status"] != "pending" {
            return job;
        }
        assert!(Instant::now() < deadline, "{job}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn check(project: &Project) -> Value {
    let mut app = DawApp::new();
    app.coproducer.read_only = false;
    app.project = project.clone();
    let id = start(&mut app, json!({}));
    let job = finish(&mut app, &id);
    assert_eq!(&app.project, project, "a check must not change the song");
    job
}

fn messages(report: &Value) -> Vec<&str> {
    let gaps = report["not_measured"].as_array().unwrap();
    gaps.iter()
        .map(|g| g["message"].as_str().unwrap())
        .collect()
}

fn measured(report: &Value) -> usize {
    report["tracks"].as_array().unwrap().len()
}

#[test]
fn plugins_from_files_measure_like_the_built_in_ones() {
    let Some(bundle) = with_bundle("plugins_from_files_measure_like_the_built_in_ones") else {
        return;
    };
    let device = |id: &str| daw_core::ClapPluginConfig {
        bundle_path: daw_core::BUILTIN_CLAP_BUNDLE.into(),
        plugin_id: id.into(),
        ..Default::default()
    };
    let mut inside = song();
    inside.tracks[0]
        .clap_effects
        .push(device(daw_plugins::DELAY_ID));
    inside.tracks[1]
        .clap_effects
        .push(device(daw_plugins::SATURATOR_ID));
    inside.master_effects.push(device(daw_plugins::EQ_ID));
    inside.normalize_plugin_refs();
    let mut outside = inside.clone();
    let chains = outside.tracks.iter_mut().flat_map(|t| &mut t.clap_effects);
    for cfg in chains.chain(&mut outside.master_effects) {
        let id = cfg.plugin_id.clone();
        *cfg = daw_core::ClapPluginConfig {
            uid: cfg.uid,
            ..plugin(&bundle, &id, "Theirs")
        };
    }
    // In the worker itself, as a user can choose, and in a helper below it.
    outside.tracks[1].clap_effects[0].isolated = false;
    let (ours, theirs) = (check(&inside), check(&outside));
    assert_eq!(ours["status"], "complete", "{ours}");
    assert_eq!(theirs["status"], "complete", "{theirs}");
    let (ours, theirs) = (&ours["report"], &theirs["report"]);
    assert!(ours["mix"]["peak_amplitude"].as_f64().unwrap() > 0.01);
    for key in [
        "mix",
        "tracks",
        "loudness",
        "headroom",
        "partial",
        "not_measured",
    ] {
        assert_eq!(ours[key], theirs[key], "{key}");
    }
    assert_eq!(theirs["partial"], false);
    assert_eq!(measured(theirs), 3);

    // Bypassed plug-ins never load, so one that would crash doesn't matter.
    let mut bypassed = song();
    let mut bad = plugin(&bundle, "org.overdaw.test.wont-open", "Bad");
    bad.bypassed = true;
    bypassed.tracks[0].clap_effects.push(bad);
    bypassed.normalize_plugin_refs();
    let job = check(&bypassed);
    assert_eq!(job["status"], "complete", "{job}");
}

#[test]
fn a_failing_plugin_costs_only_what_it_touches() {
    let Some(bundle) = with_bundle("a_failing_plugin_costs_only_what_it_touches") else {
        return;
    };
    let clean = song();
    let without_lead = {
        let mut p = clean.clone();
        p.tracks[0].muted = true;
        check(&p)["report"]["mix"].clone()
    };
    for (id, isolated, says) in [
        ("org.overdaw.test.crash", true, "stopped working"),
        // Takes the worker down with it, which leaves no name.
        ("org.overdaw.test.crash", false, "stopped working"),
        ("org.overdaw.test.hang", true, "stopped working"),
        ("org.overdaw.test.wont-open", true, "didn't open"),
        ("org.overdaw.test.not-there", true, "didn't open"),
    ] {
        let mut p = clean.clone();
        let mut bad = plugin(&bundle, id, "Shiny");
        bad.isolated = isolated;
        p.tracks[0].clap_effects.push(bad);
        p.normalize_plugin_refs();
        let job = check(&p);
        let context = format!("{id}, isolated {isolated}: {job}");
        assert_eq!(job["status"], "partial", "{context}");
        let report = &job["report"];
        let messages = messages(report);
        assert_eq!(messages.len(), 1, "{context}");
        assert!(
            messages[0].starts_with("Lead wasn't measured: Shiny ") && messages[0].contains(says),
            "{context}"
        );
        assert_eq!(report["partial"], true);
        assert_eq!(measured(report), 2, "{context}");
        // The rest of the mix is exactly the song without that track, and
        // nothing is claimed about its loudness.
        assert_eq!(report["mix"], without_lead, "{context}");
        assert_eq!(report["loudness"]["verdict"], "unmeasured");
        assert_eq!(report["headroom"]["status"], "unmeasured");
        assert_eq!(report["omissions"][0]["track_id"], p.tracks[0].id);
    }
}

#[test]
fn failures_on_a_bus_the_master_and_a_key_input_are_named() {
    let Some(bundle) = with_bundle("failures_on_a_bus_the_master_and_a_key_input_are_named") else {
        return;
    };
    let crash = || plugin(&bundle, "org.overdaw.test.crash", "Shiny");
    // On the master: every track is fine, the mix is measured before it.
    let mut master = song();
    let dry = check(&master)["report"]["mix"].clone();
    master.master_effects.push(crash());
    master.normalize_plugin_refs();
    let job = check(&master);
    assert_eq!(job["status"], "partial", "{job}");
    assert_eq!(
        messages(&job["report"]),
        ["Master wasn't measured: Shiny stopped working during the check."]
    );
    assert!(job["report"]["not_measured"][0]["track_id"].is_null());
    assert_eq!(measured(&job["report"]), 3);
    assert_eq!(job["report"]["mix"], dry);

    // On a group: its members still reach the mix.
    let mut group = song();
    let bus = group.add_group_track("Band").unwrap();
    for track in group.tracks.iter_mut().take(2) {
        track.output_bus = Some(bus);
    }
    let plain = check(&group)["report"]["mix"].clone();
    group.track_mut(bus).unwrap().clap_effects.push(crash());
    group.normalize_plugin_refs();
    let job = check(&group);
    assert_eq!(job["status"], "partial", "{job}");
    assert_eq!(
        messages(&job["report"]),
        ["Band wasn't measured: Shiny stopped working during the check."]
    );
    assert_eq!(measured(&job["report"]), 3);
    assert_eq!(job["report"]["mix"], plain);

    // Bass ducks under Lead, so without Lead it doesn't sound like itself.
    let mut ducked = song();
    let lead = ducked.tracks[0].id;
    ducked.tracks[0].clap_effects.push(crash());
    ducked.tracks[1]
        .clap_effects
        .push(daw_core::ClapPluginConfig {
            bundle_path: daw_core::BUILTIN_CLAP_BUNDLE.into(),
            plugin_id: daw_plugins::COMPRESSOR_ID.into(),
            sidechain_track_id: Some(lead),
            ..Default::default()
        });
    ducked.normalize_plugin_refs();
    let job = check(&ducked);
    assert_eq!(
        messages(&job["report"]),
        [
            "Lead wasn't measured: Shiny stopped working during the check.",
            "Bass wasn't measured either: Lead controls its sound."
        ],
        "{job}"
    );
    assert_eq!(measured(&job["report"]), 1);
}

#[test]
fn a_silent_instrument_is_not_a_clean_check() {
    let Some(bundle) = with_bundle("a_silent_instrument_is_not_a_clean_check") else {
        return;
    };
    let mut p = song();
    p.tracks[0].clap_instrument = Some(plugin(&bundle, "org.overdaw.test.silent", "Demo Synth"));
    // Either plug-in can be the silent one, so both are named.
    p.tracks[0]
        .clap_effects
        .push(plugin(&bundle, daw_plugins::DELAY_ID, "Echo"));
    p.normalize_plugin_refs();
    let job = check(&p);
    assert_eq!(job["status"], "partial", "{job}");
    assert_eq!(
        messages(&job["report"]),
        [
            "Lead wasn't measured: it came out silent. Check the settings, licence and sound files of Demo Synth and Echo."
        ]
    );
    assert_eq!(measured(&job["report"]), 2);
    assert_eq!(job["report"]["loudness"]["verdict"], "unmeasured");
}

/// The rest is in the recording itself, not a missing licence or a broken
/// insert. The other tracks in that passage still have valid mix levels.
#[test]
fn a_rest_in_recorded_audio_is_measurable_with_a_working_file_insert() {
    let Some(bundle) =
        with_bundle("a_rest_in_recorded_audio_is_measurable_with_a_working_file_insert")
    else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("one-strike.wav");
    let rate = 24_000;
    let mut clip = hound::WavWriter::create(
        &path,
        hound::WavSpec {
            channels: 1,
            sample_rate: rate,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        },
    )
    .unwrap();
    for i in 0..rate * 4 {
        let v = if i < rate / 8 {
            (10_000. * (i as f32 * 0.08).sin()) as i16
        } else {
            0
        };
        clip.write_sample(v).unwrap();
    }
    clip.finalize().unwrap();
    let mut app = DawApp::new();
    app.coproducer.read_only = false;
    app.project = song();
    let track = app.project.add_track("One strike, then rest").unwrap();
    app.project
        .add_audio_clip(track, "Take", path.to_str().unwrap(), 0, 3_840)
        .unwrap();
    let measure = |app: &mut DawApp, a, b| {
        let id = start(app, json!({"start_tick":a, "end_tick":b, "fresh":true}));
        finish(app, &id)
    };
    let reference = measure(&mut app, 960, 1_920);
    assert_eq!(reference["status"], "complete");
    assert!(
        reference["report"]["mix"]["peak_amplitude"]
            .as_f64()
            .unwrap()
            > 0.01
    );

    app.project
        .track_mut(track)
        .unwrap()
        .clap_effects
        .push(plugin(&bundle, daw_plugins::EQ_ID, "Working EQ"));
    app.project.normalize_plugin_refs();
    let played = measure(&mut app, 0, 960);
    assert_eq!(played["status"], "complete");
    let rest = measure(&mut app, 960, 1_920);
    assert_eq!(
        rest["status"], "complete",
        "{}",
        rest["report"]["not_measured"]
    );
    assert_eq!(rest["report"]["not_measured"], json!([]));
    for key in ["mix", "loudness", "headroom"] {
        assert_eq!(reference["report"][key], rest["report"][key], "{key}");
    }
}

#[test]
fn recording_stops_the_renders_and_cancel_ends_them() {
    let Some(bundle) = with_bundle("recording_stops_the_renders_and_cancel_ends_them") else {
        return;
    };
    let mut app = DawApp::new();
    app.coproducer.read_only = false;
    app.project = song();
    app.project.tracks[0]
        .clap_effects
        .push(plugin(&bundle, daw_plugins::DELAY_ID, "Theirs"));
    app.project.normalize_plugin_refs();
    // As if a take started just before the first render.
    app.coproducer.recording.store(true, Ordering::Relaxed);
    let id = start(&mut app, json!({}));
    std::thread::sleep(Duration::from_secs(2));
    let waiting = tool(&mut app, json!({"action":"status","job_id":id}));
    assert_eq!(waiting["status"], "pending");
    assert_eq!(waiting["master_done"], false);
    app.coproducer.recording.store(false, Ordering::Relaxed);
    let job = finish(&mut app, &id);
    assert_eq!(job["status"], "complete", "{job}");

    // A plug-in that hangs is no reason to wait.
    app.project.tracks[0].clap_effects[0].plugin_id = "org.overdaw.test.hang".into();
    let id = start(&mut app, json!({}));
    std::thread::sleep(Duration::from_millis(500));
    // A take interrupts a render in progress, too.
    app.coproducer.recording.store(true, Ordering::Relaxed);
    std::thread::sleep(Duration::from_millis(500));
    tool(&mut app, json!({"action":"cancel","job_id":id}));
    let asked = Instant::now();
    while tool(&mut app, json!({"action":"status","job_id":id}))["status"] == "pending" {
        assert!(asked.elapsed() < Duration::from_secs(5), "still running");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A connected AI app is told that it can compare ideas in such a song, and
/// the comparison renders them with the plug-in in place.
#[test]
fn ideas_compare_in_a_song_with_a_plugin_from_a_file() {
    let Some(bundle) = with_bundle("ideas_compare_in_a_song_with_a_plugin_from_a_file") else {
        return;
    };
    let mut app = DawApp::new();
    app.coproducer.read_only = false;
    app.project = song();
    app.project.tracks[0]
        .clap_effects
        .push(plugin(&bundle, daw_plugins::DELAY_ID, "Theirs"));
    app.project.normalize_plugin_refs();
    let call = |app: &mut DawApp, name: &str, args: Value| {
        daw_mcp::tools::call_tool(&mut DawAppMcpAdapter { app, ui_time: 1. }, name, &args).unwrap()
    };
    let context = call(&mut app, "get_overdaw_context", json!({}));
    assert_eq!(context["access"]["native_devices_only"], false);
    assert_eq!(context["access"]["can_compare"], true);
    let review = context["next"]["review"].as_str().unwrap();
    assert!(review.starts_with("audition_preview"), "{review}");

    let track = app.project.tracks[0].id;
    let clip = app.project.tracks[0].clips[0].id;
    let ids = [40, 70].map(|velocity| {
        let args = json!({"dry_run":true,"keep_previous":true,"actions":[{"tool":"edit_midi_notes",
            "args":{"track":track,"clip_id":clip,"all":true,"velocity":velocity}}]});
        call(&mut app, "batch", args)["preview_id"].clone()
    });
    let prepare =
        json!({"action":"prepare","preview_id":ids[1],"compare_all":true,"matched":true,"bars":1});
    app.audition_with(&egui::Context::default(), &prepare, |job, _| {
        let lead = &job.project.tracks[0];
        assert_eq!(lead.clap_effects[0].plugin_name, "Theirs");
        daw_mcp::analysis::bounce_and_analyze_project(&job.project, None, &job.args)
    })
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(180);
    let status = loop {
        let poll = json!({"action":"status","preview_id":ids[1]});
        let status = app
            .audition_with(&egui::Context::default(), &poll, |_, _| unreachable!())
            .unwrap();
        if status["status"] != "rendering" {
            break status;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(25));
    };
    assert_eq!(status["status"], "ready", "{status}");
    assert_eq!(status["preview_ids"], json!(ids));
}

/// Starts the song's only file plug-in as the running app would.
fn go_live(app: &mut DawApp, slot: (u64, ClapPluginRole)) -> daw_engine::AudioEngine {
    use crate::plugin_probe::{PluginProbes, probe_key};
    let cfg = slot_cfg(&app.project, slot.0, slot.1).unwrap().clone();
    let engine = crate::edit::tests::attach_engine(app);
    app.clap.probes = PluginProbes::default();
    let key = probe_key(&cfg.bundle_path, &cfg.plugin_id).unwrap();
    app.clap
        .probes
        .begin_test_probe(format!("{key}|isolated={}", cfg.isolated))
        .send(crate::plugin_worker::ProbeOutcome::Ok)
        .unwrap();
    app.clap.probes.poll();
    app.sync_clap_plugins_at_rate(48_000, None, false);
    app.sync_sequence_to_engine();
    assert!(app.clap.mounted.contains_key(&slot));
    engine
}

/// The rest of the song can still be measured after a plug-in crashed live.
#[test]
fn a_plugin_that_crashed_while_playing_does_not_stop_a_check() {
    let Some(bundle) = with_bundle("a_plugin_that_crashed_while_playing_does_not_stop_a_check")
    else {
        return;
    };
    let mut app = DawApp::new();
    app.coproducer.read_only = false;
    app.project = song();
    let slot = (app.project.tracks[0].id, ClapPluginRole::Effect(0));
    app.project.tracks[0]
        .clap_effects
        .push(plugin(&bundle, "org.overdaw.test.crash", "Shiny"));
    app.project.normalize_plugin_refs();
    let mut engine = go_live(&mut app, slot);
    app.send_command(daw_core::Command::SetPlaying(true));
    let deadline = Instant::now() + Duration::from_secs(20);
    while app.exited_plugins().is_empty() {
        assert!(Instant::now() < deadline, "the plug-in never crashed");
        engine.render_interleaved_f32(&mut [0.; 512], 2);
        app.drain_clap_garbage();
        std::thread::sleep(Duration::from_millis(5));
    }
    let id = start(&mut app, json!({}));
    let job = finish(&mut app, &id);
    assert_eq!(job["status"], "partial", "{job}");
    assert_eq!(
        messages(&job["report"]),
        ["Lead wasn't measured: Shiny stopped working during the check."]
    );
    assert_eq!(measured(&job["report"]), 2);
}

/// Playback moves an automated value inside the plug-in's saved state, which
/// the host can't read. That alone must not expire a check.
#[test]
fn playing_an_automated_plugin_keeps_its_check() {
    use daw_plugins::host_api::delay::{FEEDBACK, MIX, TIME};
    let Some(bundle) = with_bundle("playing_an_automated_plugin_keeps_its_check") else {
        return;
    };
    let mut app = DawApp::new();
    app.coproducer.read_only = false;
    app.project = song();
    let lead = app.project.tracks[0].id;
    let mut theirs = plugin(&bundle, daw_plugins::DELAY_ID, "Theirs");
    theirs.isolated = false;
    let track = app.project.track_mut(lead).unwrap();
    track.clap_effects.push(theirs);
    let mut lane = daw_core::AutomationLane {
        enabled: true,
        points: vec![],
    };
    lane.insert_point(0, 0.1);
    lane.insert_point(3840, 0.9);
    track.param_automation.push(daw_core::ParamLane {
        plugin_uid: 0,
        slot: 1,
        param_id: FEEDBACK,
        name: "Feedback".into(),
        min: 0.,
        max: 0.95,
        stepped: false,
        lane,
    });
    app.project.normalize_plugin_refs();
    let slot = (lead, ClapPluginRole::Effect(0));
    let mut engine = go_live(&mut app, slot);
    let mut audio = vec![0f32; 1024];
    engine.render_interleaved_f32(&mut audio, 2);
    app.drain_clap_garbage();

    let id = start(&mut app, json!({"analyze_tracks":false}));
    assert_eq!(finish(&mut app, &id)["status"], "complete");
    let state = |app: &DawApp| app.project.tracks[0].clap_effects[0].state_blob.clone();
    let before = state(&app);
    app.send_command(daw_core::Command::SetPlaying(true));
    for _ in 0..200 {
        engine.render_interleaved_f32(&mut audio, 2);
        app.drain_clap_garbage();
    }
    app.send_command(daw_core::Command::SetPlaying(false));
    engine.render_interleaved_f32(&mut audio, 2);
    assert_eq!(finish(&mut app, &id)["status"], "complete");
    assert_ne!(before, state(&app), "the lane moved the saved value");

    // A knob turned in the plug-in's own window isn't an edit of the song,
    // but it does change the sound that was measured.
    let turned =
        daw_plugins::preset_state(daw_plugins::DELAY_ID, &[(TIME, 123.), (MIX, 0.9)]).unwrap();
    let instance = app.clap.mounted[&slot].instance_id;
    let loaded = app.clap.instances.get_mut(&instance).unwrap();
    loaded.load_state(&turned).unwrap();
    engine.render_interleaved_f32(&mut audio, 2);
    assert_eq!(finish(&mut app, &id)["status"], "stale");
}
