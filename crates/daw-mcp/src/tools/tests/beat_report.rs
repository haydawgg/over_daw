//! `beat_report` must flag a robotic loop, stay quiet on a produced beat, and
//! the beat playbook's genre grids must be valid drum-pattern input.
use super::*;
use crate::protocol::{BEATS_URI, JsonRpcRequest, handle_stateless};
use std::collections::BTreeSet;

fn empty() -> TestHost {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    h
}

fn run(h: &mut TestHost, tool: &str, args: Value) -> Value {
    call_tool(h, tool, &args).unwrap_or_else(|e| panic!("{tool}: {e}"))
}

fn codes(report: &Value, severity: &str) -> BTreeSet<String> {
    report["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["severity"] == severity)
        .map(|f| f["code"].as_str().unwrap().to_owned())
        .collect()
}

fn notes(bars: std::ops::Range<u32>, per_bar: impl Fn(u32) -> Vec<Value>) -> Value {
    json!(bars.flat_map(per_bar).collect::<Vec<_>>())
}

#[test]
fn a_held_note_is_not_a_new_attack_and_gate_changes_are_musical_changes() {
    let mut h = empty();
    let t = h.project.add_track("Keys").unwrap();
    let c = h.project.add_clip(t, "Gates", 0, 3840 * 8).unwrap();
    h.project.add_note(t, c, 60, 90, 0, 5000).unwrap();
    let held = run(&mut h, "beat_report", json!({"start":"2.1.1","bars":1}));
    assert_eq!(held["parts"][0]["held_at_start"], 1, "{held}");
    assert_eq!(held["parts"][0]["notes"], 0);
    h.project.clip_mut(t, c).unwrap().notes.clear();
    for bar in 0..8 {
        h.project
            .add_note(t, c, 60, 90, bar * 3840, 480 + bar * 240)
            .unwrap();
    }
    let varied = run(&mut h, "beat_report", json!({}));
    assert!(!codes(&varied, "warn").contains("static_part"));
}

#[test]
fn sampled_one_shot_drums_use_loaded_root_key_and_percussion_identity() {
    let mut h = empty();
    let d = tempfile::tempdir().unwrap();
    let wav = d.path().join("Original kick.wav");
    let tone: Vec<_> = (0..4800)
        .map(|i| {
            let t = i as f32 / 48_000.;
            0.4 * (t * 65. * std::f32::consts::TAU).sin() * (-t * 44.).exp()
        })
        .collect();
    write_test_stereo_wav(&wav, 48_000, &tone, &tone);
    let t = run(
        &mut h,
        "create_track",
        json!({"name":"Main kick", "folder":"Drums", "plugin":"sampler"}),
    )["track_id"]
        .as_u64()
        .unwrap();
    run(
        &mut h,
        "search_samples",
        json!({"folder":d.path(),"query":"Original kick","describe":false}),
    );
    let preview = run(
        &mut h,
        "load_sampler_instrument",
        json!({"track_id":t,"sample_path":wav,"root_note":60,"play_mode":"one_shot"}),
    );
    run(
        &mut h,
        "apply_preview",
        json!({"preview_id":preview["preview_id"]}),
    );
    // The sampler's root key is C4, not MIDI kick 36 or hand percussion 60.
    let c = h
        .project
        .add_clip(t, "Native sampler pattern", 0, 3840)
        .unwrap();
    for st in [0, 960, 1920, 2880] {
        h.project.add_note(t, c, 60, 90, st, 180).unwrap();
    }
    let report = run(&mut h, "beat_report", json!({}));
    assert_eq!(report["parts"][0]["role"], "drums", "{report}");
    assert_eq!(report["parts"][0]["lanes"], json!(["kick"]), "{report}");
    assert_eq!(report["parts"][0]["notes"], 4);
    assert_eq!(report["parts"][0]["role_evidence"]["audio_verified"], false);
    assert!(
        !report["findings"]
            .to_string()
            .contains("No drum part was found")
    );
    // A musician repitching the same sample into a melodic line is not a fixed drum lane.
    h.project.add_note(t, c, 67, 90, 480, 120).unwrap();
    assert_ne!(
        run(&mut h, "beat_report", json!({}))["parts"][0]["role"],
        "drums"
    );
    let clip = h.project.clip_mut(t, c).unwrap();
    clip.notes.retain(|n| n.pitch == 60);
    assert!(crate::plugins::is_drum_track(h.project.track(t).unwrap()));
    let cfg = h
        .project
        .track_mut(t)
        .unwrap()
        .clap_instrument
        .as_mut()
        .unwrap();
    cfg.state_blob =
        crate::plugins::update_builtin_state_blob(&cfg.plugin_id, &cfg.state_blob, &[(5, 0.)])
            .unwrap()
            .into();
    assert!(!crate::plugins::is_drum_track(h.project.track(t).unwrap()));
    let cfg = h
        .project
        .track_mut(t)
        .unwrap()
        .clap_instrument
        .as_mut()
        .unwrap();
    cfg.state_blob =
        crate::plugins::update_builtin_state_blob(&cfg.plugin_id, &cfg.state_blob, &[(5, 1.)])
            .unwrap()
            .into();
    cfg.state_blob = daw_engine::sample_refs::pack_sampler_ref_state(
        &cfg.state_blob,
        &daw_engine::sample_refs::SampleRef::whole("Piano.wav"),
        None,
    )
    .into();
    assert!(!crate::plugins::is_drum_track(h.project.track(t).unwrap()));
    let hat = d.path().join("Open hat percussion.wav");
    std::fs::copy(&wav, &hat).unwrap();
    let tr = h.project.track_mut(t).unwrap();
    tr.name = "Open hat".into();
    let cfg = tr.clap_instrument.as_mut().unwrap();
    cfg.state_blob = daw_engine::sample_refs::pack_sampler_ref_state(
        &cfg.state_blob,
        &daw_engine::sample_refs::SampleRef::whole(hat.to_string_lossy().into_owned()),
        None,
    )
    .into();
    assert_eq!(crate::plugins::sampled_drum_class(tr), Some("hats"));
}

#[test]
fn one_continuous_chord_is_not_a_loop_but_retriggered_two_bar_chords_are() {
    let mut h = empty();
    let t = h.project.add_track("Rafter sky").unwrap();
    let bar = 3840;
    let c = h.project.add_clip(t, "Coda", 0, bar * 10).unwrap();
    let q = json!({"start":"2.1.1","bars":8});
    for pitch in [58, 65, 69] {
        h.project.add_note(t, c, pitch, 74, 0, bar * 10).unwrap();
    }
    let sustained = run(&mut h, "beat_report", q.clone());
    assert_eq!(sustained["parts"][0]["held_at_start"], 3);
    assert_eq!(sustained["parts"][0]["bars_active"], 8);
    assert!(!codes(&sustained, "warn").contains("unchanging_loop"));
    assert!(!codes(&sustained, "info").contains("static_part"));
    h.project.clip_mut(t, c).unwrap().notes.clear();
    for i in (0..10).step_by(2) {
        for pitch in [58, 65, 69] {
            h.project
                .add_note(t, c, pitch, 74, i * bar, 2 * bar)
                .unwrap();
        }
    }
    let repeated = run(&mut h, "beat_report", q);
    assert!(
        repeated["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["code"] == "unchanging_loop"
                && f["loop_bars"] == 2
                && f["range"] == json!([2, 9]))
    );
}

/// A 16-bar C major loop with every beginner mistake beat_report knows.
pub(super) fn robotic_loop() -> TestHost {
    let mut h = empty();
    run(
        &mut h,
        "create_track",
        json!({"name":"Drums","plugin":"drums"}),
    );
    run(
        &mut h,
        "upsert_drum_pattern",
        json!({"track":"Drums","bars":1,"looped":true,"clip_length":"16 bars",
        "lanes":{"kick":"x...x...x...x...","snare":"....x.......x...","closed_hat":"x.x.x.x.x.x.x.x."}}),
    );
    run(&mut h, "create_track", json!({"name":"Bass"}));
    let mut bass = notes(1..17, |b| {
        vec![json!({"pitch":"C2","start":format!("{b}.1.1"),"duration":"1 bar"})]
    });
    bass.as_array_mut()
        .unwrap()
        .push(json!({"pitch":12,"start":"1.1.1","duration":"1/16"}));
    run(
        &mut h,
        "write_midi_notes",
        json!({"track":"Bass","clip_length":"16 bars","notes":bass}),
    );
    run(&mut h, "create_track", json!({"name":"Chords"}));
    let chords = notes(1..17, |b| {
        vec![json!({"pitches":["C4","E4","G4"],"start":format!("{b}.1.1"),"duration":"1 bar"})]
    });
    run(
        &mut h,
        "write_midi_notes",
        json!({"track":"Chords","clip_length":"16 bars","notes":chords}),
    );
    run(&mut h, "create_track", json!({"name":"Lead"}));
    let lead = notes(1..17, |b| {
        vec![
            json!({"pitch":"C5","start":format!("{b}.1.1"),"duration":"1/8"}),
            json!({"pitch":"C#5","start":format!("{b}.2.1"),"duration":"1/4"}),
        ]
    });
    // Written twice in the default append mode, as a model retrying a part does.
    run(
        &mut h,
        "write_midi_notes",
        json!({"track":"Lead","clip_length":"16 bars","notes":lead}),
    );
    let clip = h.project.tracks.last().unwrap().clips[0].id;
    run(
        &mut h,
        "write_midi_notes",
        json!({"track":"Lead","clip_id":clip,"notes":lead}),
    );
    h
}

#[test]
fn robotic_loop_triggers_every_producer_warning_without_editing() {
    let mut h = robotic_loop();
    let before = h.project.clone();
    let undo = h.edits.undo_len();
    let report = run(&mut h, "beat_report", json!({}));
    assert_eq!(h.project, before, "beat_report is read-only");
    assert_eq!(h.edits.undo_len(), undo);

    assert_eq!(report["window"]["bar_count"], 16, "{report}");
    let warn = codes(&report, "warn");
    for code in [
        "flat_velocity",
        "static_part",
        "unchanging_loop",
        "missing_fill",
        "kick_under_bass",
        "out_of_key",
        "duplicate_notes",
        "inaudible_low_notes",
        "flat_arrangement",
    ] {
        assert!(warn.contains(code), "missing {code} in {report:#}");
    }
    assert!(codes(&report, "info").contains("rigid_hats"), "{report:#}");
    assert_eq!(report["key_estimate"], "C major");
    let fill = report["findings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["code"] == "missing_fill")
        .unwrap();
    assert_eq!(fill["bars"], json!([8]));
    let lup = report["findings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["code"] == "unchanging_loop")
        .unwrap();
    // Bar 1 also carries the sub-C1 note, so the identical loop starts at bar 2.
    assert_eq!(lup["range"], json!([2, 16]));
    assert_eq!(lup["loop_bars"], 1);
    let roles = report["parts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["track"].as_str().unwrap().to_owned(),
                p["role"].as_str().unwrap().to_owned(),
            )
        })
        .collect::<BTreeMap<_, _>>();
    assert_eq!(roles["Drums"], "drums");
    assert_eq!(roles["Bass"], "bass");
    assert_eq!(roles["Lead"], "melodic");

    // A track filter keeps only that track's findings.
    let lead_only = run(&mut h, "beat_report", json!({"track":"Lead"}));
    let lead_id = h.project.tracks.last().unwrap().id;
    assert!(
        lead_only["findings"]
            .as_array()
            .unwrap()
            .iter()
            .all(|f| f["track_id"] == lead_id)
    );
    assert!(codes(&lead_only, "warn").contains("duplicate_notes"));
    assert_eq!(lead_only["parts"].as_array().unwrap().len(), 1);

    // Sidechaining the bass to the drums resolves the low-end clash.
    run(
        &mut h,
        "mount_plugin",
        json!({"track":"Bass","slot":"effect","plugin":"compressor"}),
    );
    run(
        &mut h,
        "set_sidechain",
        json!({"track":"Bass","effect_index":0,"source_track":"Drums"}),
    );
    let ducked = run(&mut h, "beat_report", json!({}));
    assert!(
        !codes(&ducked, "warn").contains("kick_under_bass"),
        "{ducked:#}"
    );
}

/// A 16-bar boom bap beat in C minor at 90 BPM with no beat_report warnings.
pub(super) fn produced_beat() -> TestHost {
    let mut h = empty();
    run(&mut h, "set_tempo_meter_loop", json!({"bpm":90}));
    run(
        &mut h,
        "create_track",
        json!({"name":"Drums","plugin":"drums","preset":"Studio Kit"}),
    );
    run(
        &mut h,
        "upsert_drum_pattern",
        json!({"track":"Drums","bars":1,"looped":true,"clip_length":"16 bars",
        "swing":{"closed_hat":16},
        "chain":["A","A","A","B","A","A","A","D"],
        "variations":{
            "A":{"kick":"X......x..X.....","snare":"....X..o....X...","closed_hat":"x.x.x.xox.x.x.xo"},
            "B":{"kick":"X......x..X..x..","snare":"....X..o....X..o","closed_hat":"x.x.x.xox.x.x.x."},
            "D":{"kick":"X......x..X.....","snare":"....X...o.o.X2X4","closed_hat":"x.x.x.x.x.x.....","crash":"..............x."}
        }}),
    );
    let kicks = h.project.tracks[0].clips[0]
        .notes
        .iter()
        .filter(|n| n.pitch == 36)
        .count();
    assert!(kicks > 0);
    // Bass enters at bar 5 and only sounds between kicks.
    run(&mut h, "create_track", json!({"name":"Bass"}));
    // Note starts are clip-local: bar 1 of the clip is song bar 5.
    let bass = notes(1..13, |b| {
        let root = if b % 2 == 1 { "C2" } else { "F1" };
        vec![
            json!({"pitch":root,"start":format!("{b}.1.1"),"duration":"1/8","velocity":112}),
            json!({"pitch":"G1","start":format!("{b}.3.3"),"duration":"1/8","velocity":96}),
        ]
    });
    run(
        &mut h,
        "write_midi_notes",
        json!({"track":"Bass","clip_start":"5.1.1","clip_length":"12 bars","notes":bass}),
    );
    run(
        &mut h,
        "create_track",
        json!({"name":"Keys","plugin":"fm-keys","preset":"Classic EP"}),
    );
    // Keys sit out bars 13–16: a third section with drums and bass alone.
    let keys = notes(1..13, |b| {
        let (chord, vel) = if b % 2 == 1 {
            (["C4", "D#4", "G4"], 84)
        } else {
            (["F3", "G#3", "C4"], 72)
        };
        vec![json!({"pitches":chord,"start":format!("{b}.1.1"),"duration":"1/2","velocity":vel})]
    });
    run(
        &mut h,
        "write_midi_notes",
        json!({"track":"Keys","clip_length":"12 bars","notes":keys}),
    );
    h
}

#[test]
fn produced_beat_has_no_warnings() {
    let mut h = produced_beat();
    let report = run(&mut h, "beat_report", json!({}));
    assert_eq!(report["warnings"], 0, "{report:#}");
    assert!(
        report["verdict"]
            .as_str()
            .unwrap()
            .starts_with("No warnings")
    );
    assert_eq!(report["skipped"], json!([]));
}

#[test]
fn two_section_arrangements_warn() {
    // Keys back in for bars 13–16: only "Drums, Keys" and "Drums, Bass, Keys".
    let mut h = produced_beat();
    let keys = notes(1..5, |b| {
        vec![
            json!({"pitches":["C4","D#4","G4"],"start":format!("{b}.1.1"),"duration":"1/2","velocity":80}),
        ]
    });
    run(
        &mut h,
        "write_midi_notes",
        json!({"track":"Keys","clip_start":"13.1.1","clip_length":"4 bars","notes":keys}),
    );
    let report = run(&mut h, "beat_report", json!({}));
    let f = report["findings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["code"] == "two_section_arrangement")
        .unwrap_or_else(|| panic!("{report:#}"));
    assert_eq!(f["severity"], "warn");
    assert!(
        f["message"]
            .as_str()
            .unwrap()
            .contains("bars 1–4: Drums, Keys; bars 5–16: Drums, Bass, Keys"),
        "{f:#}"
    );
    // A flat loop gets flat_arrangement, not this.
    let mut lp = robotic_loop();
    let report = run(&mut lp, "beat_report", json!({}));
    assert!(!codes(&report, "warn").contains("two_section_arrangement"));
}

#[test]
fn aba_and_audio_only_breakdowns_do_not_report_two_sections() {
    // 12-bar A-B-A with hook -> audio-only breakdown -> hook.
    let mut h = empty();
    let drums = h.project.add_track("Drums").unwrap();
    let audio = h.project.add_track("Break").unwrap();
    let hook1 = h.project.add_clip(drums, "Hook A", 0, 4 * 3_840).unwrap();
    h.project.add_note(drums, hook1, 36, 100, 0, 120).unwrap();
    h.project
        .add_note(drums, hook1, 36, 100, 3_840, 120)
        .unwrap();
    h.project
        .add_note(drums, hook1, 36, 100, 2 * 3_840, 120)
        .unwrap();
    h.project
        .add_note(drums, hook1, 36, 100, 3 * 3_840, 120)
        .unwrap();
    h.project
        .add_audio_clip(audio, "Audio Break", "break.wav", 4 * 3_840, 4 * 3_840)
        .unwrap();
    let hook2 = h
        .project
        .add_clip(drums, "Hook A2", 8 * 3_840, 4 * 3_840)
        .unwrap();
    h.project.add_note(drums, hook2, 36, 100, 0, 120).unwrap();
    h.project
        .add_note(drums, hook2, 36, 100, 3_840, 120)
        .unwrap();
    h.project
        .add_note(drums, hook2, 36, 100, 2 * 3_840, 120)
        .unwrap();
    h.project
        .add_note(drums, hook2, 36, 100, 3 * 3_840, 120)
        .unwrap();
    let report = run(&mut h, "beat_report", json!({}));
    assert!(
        !codes(&report, "warn").contains("two_section_arrangement"),
        "{report:#}"
    );
    assert!(
        !codes(&report, "warn").contains("flat_arrangement"),
        "{report:#}"
    );
}

#[test]
fn window_arguments_are_validated_and_bounded() {
    let mut h = empty();
    let r = run(&mut h, "beat_report", json!({}));
    assert_eq!(r["window"]["bar_count"], 0);
    assert!(
        r["verdict"]
            .as_str()
            .unwrap()
            .starts_with("Nothing to analyze")
    );
    assert!(call_tool(&mut h, "beat_report", &json!({"bars":0})).is_err());
    assert!(call_tool(&mut h, "beat_report", &json!({"bars":257})).is_err());
    assert!(call_tool(&mut h, "beat_report", &json!({"track":"nope"})).is_err());
    run(
        &mut h,
        "create_track",
        json!({"name":"Drums","plugin":"drums"}),
    );
    run(
        &mut h,
        "upsert_drum_pattern",
        json!({"track":"Drums","bars":1,"lanes":{"kick":"x...x...x...x..."}}),
    );
    let r = run(&mut h, "beat_report", json!({"start":"3.1.1","bars":2}));
    assert_eq!(
        r["window"],
        json!({"first_bar":3,"last_bar":4,"bar_count":2,"truncated":false})
    );
    assert_eq!(r["parts"], json!([]));
    h.project.tracks[0].muted = true;
    let r = run(&mut h, "beat_report", json!({"bars":1}));
    assert_eq!(r["skipped"][0]["reason"], "muted");
}

/// Every one-bar grid in the playbook must parse as `upsert_drum_pattern` lanes.
#[test]
fn playbook_genre_grids_are_valid_drum_patterns() {
    let playbook = include_str!("../../../../../docs/mcp/beat-playbook.md");
    let grids = playbook
        .lines()
        .filter(|l| l.starts_with("{\"kick\""))
        .collect::<Vec<_>>();
    assert!(grids.len() >= 7, "expected a grid per genre card");
    for line in grids {
        let mut lanes: Map<String, Value> = serde_json::from_str(line).unwrap();
        let grid = lanes.remove("grid").unwrap_or_else(|| json!({}));
        for (lane, steps) in &lanes {
            let per_bar = grid
                .get(lane)
                .and_then(Value::as_str)
                .and_then(daw_core::steps::StepGrid::parse)
                .unwrap_or_default()
                .per_page();
            assert_eq!(
                steps.as_str().unwrap().len(),
                usize::from(per_bar),
                "{lane} in {line}"
            );
        }
        let mut h = empty();
        run(
            &mut h,
            "create_track",
            json!({"name":"Drums","plugin":"drums"}),
        );
        run(
            &mut h,
            "upsert_drum_pattern",
            json!({"track":"Drums","bars":1,"grid":grid,"lanes":lanes}),
        );
    }
}

#[test]
fn beat_playbook_is_listed_and_served_without_a_project() {
    let req = |method: &str, params: Value| -> JsonRpcRequest {
        serde_json::from_value(json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
            .unwrap()
    };
    let list = handle_stateless(req("resources/list", json!({})))
        .unwrap()
        .unwrap();
    let list = serde_json::to_value(list).unwrap();
    assert!(
        list["result"]["resources"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["uri"] == BEATS_URI)
    );
    let read = handle_stateless(req("resources/read", json!({"uri":BEATS_URI})))
        .unwrap()
        .unwrap();
    let read = serde_json::to_value(read).unwrap();
    let content = &read["result"]["contents"][0];
    assert_eq!(content["uri"], BEATS_URI);
    assert_eq!(content["mimeType"], "text/markdown");
    assert!(
        content["text"]
            .as_str()
            .unwrap()
            .starts_with("# OverDAW beat playbook")
    );
    let tools = handle_stateless(req("tools/list", json!({})))
        .unwrap()
        .unwrap();
    let tools = serde_json::to_value(tools).unwrap();
    assert!(
        tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "beat_report")
    );
    let init = handle_stateless(req("initialize", json!({})))
        .unwrap()
        .unwrap();
    let init = serde_json::to_value(init).unwrap();
    assert!(
        init["result"]["instructions"]
            .as_str()
            .unwrap()
            .contains(BEATS_URI)
    );
}

/// Applying a preview reminds the model that the song changed and needs a
/// fresh beat_report and bounce before it finishes.
#[test]
fn applied_previews_point_to_the_final_bounce() {
    let mut h = empty();
    let staged = run(
        &mut h,
        "batch",
        json!({"dry_run":true,"actions":[{"tool":"create_track","args":{"name":"Drums","plugin":"drums"}}]}),
    );
    let applied = run(
        &mut h,
        "apply_preview",
        json!({"preview_id":staged["preview_id"]}),
    );
    assert_eq!(
        applied["next"],
        crate::tools::preview::APPLIED_NEXT,
        "{applied:#}"
    );
    assert!(
        applied["next"]
            .as_str()
            .unwrap()
            .contains("bounce_and_analyze")
    );
}

#[test]
fn moved_loops_and_duplicate_notes_report_both_locations() {
    fn phrase(first: u32) -> Project {
        let mut h = empty();
        run(&mut h, "create_track", json!({"name":"Keys"}));
        let phrase = notes(first..first + 8, |b| {
            vec![json!({"pitch":"C4","start":format!("{b}.1.1"),"duration":"1/8"}); 2]
        });
        run(
            &mut h,
            "write_midi_notes",
            json!({"track":"Keys","clip_length":"16 bars","notes":phrase}),
        );
        h.project
    }
    let delta = crate::tools::beat_report::preview_check(&phrase(1), &phrase(9)).unwrap();
    for (field, start) in [("resolved", 1), ("introduced", 9)] {
        let rows = delta[field].as_array().unwrap();
        assert!(
            rows.iter()
                .any(|f| f["code"] == "unchanging_loop" && f["range"] == json!([start, start + 7])),
            "{delta}"
        );
        assert!(
            rows.iter()
                .any(|f| f["code"] == "duplicate_notes" && f["bars"][0] == start),
            "{delta}"
        );
    }
}

#[test]
fn long_songs_do_not_get_a_clean_verdict_from_a_partial_check() {
    let mut h = empty();
    let before = h.project.clone();
    run(&mut h, "create_track", json!({"name":"Keys"}));
    let note = json!({"pitch":"C4","start":"280.1.1","duration":"1/8"});
    run(
        &mut h,
        "write_midi_notes",
        json!({"track":"Keys","clip_length":"300 bars","notes":[note,note]}),
    );
    for r in [
        run(&mut h, "beat_report", json!({})),
        crate::tools::beat_report_for_bounce(&h.project),
    ] {
        assert_eq!(r["partial"], true);
        assert_eq!(r["warnings"], 0);
        assert!(r["verdict"].as_str().unwrap().contains("bar 257"));
    }
    let delta = crate::tools::beat_report::preview_check(&before, &h.project).unwrap();
    assert!(delta["next"].as_str().unwrap().contains("Partial"));
    let tail = run(&mut h, "beat_report", json!({"start":"257.1.1"}));
    assert!(codes(&tail, "warn").contains("duplicate_notes"));
    assert_eq!(tail["partial"], false);
}

#[test]
fn warning_counts_and_deltas_include_hidden_rows() {
    let mut h = robotic_loop();
    let lead = h.project.tracks.pop().unwrap();
    for id in 100..155 {
        let mut t = lead.clone();
        t.id = id;
        h.project.tracks.push(t);
    }
    let r = run(&mut h, "beat_report", json!({}));
    assert_eq!(r["findings"].as_array().unwrap().len(), 48);
    assert!(r["warnings"].as_u64().unwrap() >= 55);
    let before = h.project.clone();
    h.project.tracks.last_mut().unwrap().muted = true;
    let delta = crate::tools::beat_report::preview_check(&before, &h.project).unwrap();
    assert!(
        delta["resolved"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["track_id"] == 154 && f["code"] == "duplicate_notes"),
        "{delta}"
    );
}

#[test]
fn event_budget_only_marks_a_scan_partial_when_music_was_skipped() {
    let mut h = empty();
    run(&mut h, "create_track", json!({"name":"Keys"}));
    run(
        &mut h,
        "write_midi_notes",
        json!({"track":"Keys","notes":[{"pitch":"C4","start":"1.1.1","duration":"1/8"}]}),
    );
    let note = h.project.tracks[0].clips[0].notes[0];
    h.project.tracks[0].clips[0].notes.resize(200_000, note);
    assert_eq!(run(&mut h, "beat_report", json!({}))["partial"], false);
    h.project.tracks[0].clips[0].notes.push(note);
    let result = crate::tools::beat_report_for_bounce(&h.project);
    assert_eq!(result["partial"], true);
    assert!(result["verdict"].as_str().unwrap().contains("Event limit"));
}

#[test]
fn musical_review_counts_the_requested_window_and_skips_muted_kicks() {
    let mut h = robotic_loop();
    let (c, partial) = crate::tools::score_cues(&h.project, 0, 16 * 3840);
    assert!(!partial);
    assert!(c.iter().any(|v| v["code"] == "kick_bass_pocket"));
    let (short, _) = crate::tools::score_cues(&h.project, 3840 + 64, 7 * 3840);
    assert!(
        short.iter().all(|v| v["code"] != "kick_bass_pocket"),
        "Notes outside the loop must not complete a repeated pattern"
    );
    h.project
        .tracks
        .iter_mut()
        .find(|t| t.name == "Drums")
        .unwrap()
        .muted = true;
    assert!(
        crate::tools::score_cues(&h.project, 0, 16 * 3840)
            .0
            .iter()
            .all(|v| v["code"] != "kick_bass_pocket")
    );
}

#[test]
fn a_fast_neighbor_only_chokes_a_hat_if_the_rack_really_groups_both_pads() {
    let mut h = empty();
    run(
        &mut h,
        "create_track",
        json!({"name":"Hats","plugin":"drum-rack"}),
    );
    run(
        &mut h,
        "write_midi_notes",
        json!({"track":"Hats","notes":[{"pitch":46,"start":"1920t","duration":"1/8"},{"pitch":42,"start":"1938t","duration":"1/8"}]}),
    );
    let grouped = |h: &mut TestHost, other: u8| {
        let track = &mut h.project.tracks[0];
        let cfg = track.clap_instrument.as_mut().unwrap();
        let mut state = vec![];
        for (pad, name, group) in [(10, "Open hat", 1), (6, "Closed hat", other)] {
            let m = daw_plugins::DrumPadMeta {
                name: name.into(),
                choke_group: group,
                ..Default::default()
            };
            state = daw_plugins::update_pad_in_state(
                &state,
                pad,
                &m,
                Some((48_000, &[0.1; 48], &[0.1; 48])),
            );
        }
        cfg.state_blob = state.into();
    };
    grouped(&mut h, 2);
    assert!(
        crate::tools::score_cues(&h.project, 0, 3840)
            .0
            .iter()
            .all(|c| c["code"] != "short_hat_choke")
    );
    grouped(&mut h, 1);
    let c = crate::tools::score_cues(&h.project, 0, 3840).0;
    let hats = c.iter().find(|c| c["code"] == "short_hat_choke").unwrap();
    assert_eq!(hats["range_ticks"], json!([1920, 1938]));
}

#[test]
fn beat_report_tracks_routed_group_mute_and_solo_not_only_child_mute() {
    let mut h = empty();
    let main = h.project.add_track("Active melodic").unwrap();
    let group = h.project.add_group_track("Parked").unwrap();
    let scratch = h.project.add_track("Audition draft").unwrap();
    assert!(h.project.set_output_bus(scratch, Some(group)));
    let clip = h.project.add_clip(scratch, "Rejected", 0, 3840).unwrap();
    h.project.add_note(scratch, clip, 20, 90, 0, 480).unwrap();
    let clip = h.project.add_clip(main, "Selected", 0, 3840).unwrap();
    h.project.add_note(main, clip, 64, 80, 0, 480).unwrap();
    h.project.track_mut(group).unwrap().muted = true;
    let masked = run(&mut h, "beat_report", json!({}));
    assert_eq!(masked["parts"].as_array().unwrap().len(), 1, "{masked}");
    assert!(!codes(&masked, "warn").contains("inaudible_low_notes"));
    // A route change without touching the children's notes changes what
    // the report sees. Preview check must not reuse the muted report.
    let staged = run(
        &mut h,
        "batch",
        json!({"dry_run":true,"actions":[
            {"tool":"set_track_mix","args":{"track":scratch,"output_bus":null}}
        ]}),
    );
    assert!(
        staged["beat_check"]["introduced_codes"]
            .to_string()
            .contains("inaudible_low_notes"),
        "{staged}"
    );
    h.project.track_mut(group).unwrap().muted = false;
    h.project.track_mut(main).unwrap().solo = true;
    let soloed = run(&mut h, "beat_report", json!({}));
    assert_eq!(soloed["parts"].as_array().unwrap().len(), 1, "{soloed}");
    assert!(!codes(&soloed, "warn").contains("inaudible_low_notes"));
}

#[test]
fn beat_report_distinguishes_audio_gain_fade_and_occupied_span() {
    let mut h = empty();
    let layer = h.project.add_track("Audio figure").unwrap();
    let lead = h.project.add_track("Answer").unwrap();
    let phrase = h.project.add_clip(lead, "Reply", 0, 8 * 3840).unwrap();
    let mut clips = Vec::new();
    for bar in 0..8 {
        clips.push(
            h.project
                .add_audio_clip(layer, "Figure", "figure.wav", bar * 3840, 3840)
                .unwrap(),
        );
        h.project
            .add_note(lead, phrase, 67, 80, bar * 3840 + 220, 490)
            .unwrap();
    }
    let baseline = h.project.clone();
    let plain = run(&mut h, "beat_report", json!({}));
    assert!(codes(&plain, "warn").contains("unchanging_loop"));
    for patch in [
        json!({"operation":"gain","gain":0.28}),
        json!({"operation":"fade","fade_out":{"ticks":1920}}),
        json!({"operation":"resize","length":{"ticks":2400}}),
        json!({"operation":"stretch","length":{"ticks":3000}}),
    ] {
        let mut args = patch;
        args["track"] = json!(layer);
        args["clip_id"] = json!(clips[3]);
        let preview = run(
            &mut h,
            "batch",
            json!({"dry_run":true,"actions":[{"tool":"edit_audio_clips","args":args}]}),
        );
        assert!(
            preview["beat_check"]["resolved_codes"]
                .to_string()
                .contains("unchanging_loop"),
            "{args}: {preview}"
        );
        assert_eq!(h.project, baseline);
        run(
            &mut h,
            "apply_preview",
            json!({"preview_id":preview["preview_id"]}),
        );
        let report = run(&mut h, "beat_report", json!({}));
        assert!(
            !codes(&report, "warn").contains("unchanging_loop"),
            "{args}: {report}"
        );
        run(&mut h, "undo", json!({}));
        assert_eq!(h.project, baseline);
    }
}

#[test]
fn repeated_sample_placements_respect_in_bar_trims_gain_pitch_and_fades() {
    let mut h = empty();
    let t = h.project.add_track("Chopped audio").unwrap();
    for i in 0..8 {
        h.project
            .add_audio_clip(t, format!("Copy {i}"), "Original.wav", i * 3840, 3840)
            .unwrap();
    }
    let repeats = |h: &mut TestHost| {
        codes(&run(h, "beat_report", json!({"bars":8})), "warn").contains("unchanging_loop")
    };
    assert!(
        repeats(&mut h),
        "true copies have the same content despite different IDs and names"
    );
    let reference = h.project.clone();
    for shape in ["length", "gain", "pitch", "fade in", "fade out"] {
        h.project = reference.clone();
        for (i, c) in h.project.tracks[0].audio_clips.iter_mut().enumerate() {
            match shape {
                "length" => c.length_ticks = (i as u64 + 1) * 360,
                "gain" => c.gain = 0.12 * (i as f32 + 1.0),
                "pitch" => c.pitch_semitones = i as i8,
                "fade in" => c.fade_in_ticks = i as u64 * 300,
                "fade out" => c.fade_out_ticks = i as u64 * 300,
                _ => unreachable!(),
            }
        }
        assert!(!repeats(&mut h), "ignored changing {shape}");
    }
}

#[test]
fn beat_report_zero_gain_audio_matches_the_equivalent_muted_arrangement() {
    let mut h = empty();
    let layer = h.project.add_track("Audio wash").unwrap();
    let bass = h.project.add_track("Bass").unwrap();
    let phrase = h.project.add_clip(bass, "Pulse", 0, 16 * 3840).unwrap();
    let mut clips = Vec::new();
    for bar in 0..16 {
        clips.push(
            h.project
                .add_audio_clip(layer, "Wash", "wash.wav", bar * 3840, 3840)
                .unwrap(),
        );
        h.project
            .add_note(bass, phrase, 43, 76, bar * 3840 + 280, 2240)
            .unwrap();
    }
    let baseline = h.project.clone();
    let plain = run(&mut h, "beat_report", json!({}));
    assert!(codes(&plain, "warn").contains("flat_arrangement"));
    let drops = [4, 5, 6, 7, 12, 13, 14, 15];
    for i in drops {
        h.project.audio_clip_mut(layer, clips[i]).unwrap().muted = true;
    }
    let muted = run(&mut h, "beat_report", json!({}));
    h.project = baseline.clone();
    let actions = drops.iter().map(|&i|json!({"tool":"edit_audio_clips","args":{"track":layer,"clip_id":clips[i],"operation":"gain","gain":0}})).collect::<Vec<_>>();
    let preview = run(&mut h, "batch", json!({"dry_run":true,"actions":actions}));
    assert!(
        preview["beat_check"]["resolved_codes"]
            .to_string()
            .contains("flat_arrangement"),
        "{preview}"
    );
    assert_eq!(h.project, baseline);
    run(
        &mut h,
        "apply_preview",
        json!({"preview_id":preview["preview_id"]}),
    );
    let zero = run(&mut h, "beat_report", json!({}));
    assert_eq!(zero, muted);
    assert_eq!(
        zero["parts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["track_id"] == layer)
            .unwrap()["bars_active"],
        8
    );
    run(&mut h, "undo", json!({}));
    assert_eq!(h.project, baseline);
}

#[test]
fn beat_report_keeps_repetition_for_equivalent_audio_and_ignores_silent_layers_only() {
    let mut h = empty();
    let layer = h.project.add_track("Sound and notes").unwrap();
    let phrase = h.project.add_clip(layer, "Notes", 0, 8 * 3840).unwrap();
    for bar in 0..8 {
        let cid = h
            .project
            .add_audio_clip(layer, format!("Copy {bar}"), "figure.wav", bar * 3840, 3840)
            .unwrap();
        // Even a historical sliced fade has no effect after its original
        // entrance ends. Do not give each copy a fake variation.
        let c = h.project.audio_clip_mut(layer, cid).unwrap();
        c.fade_in_ticks = 120 + bar;
        c.fade_in_offset_ticks = 240;
        c.fade_in_sliced = true;
        h.project
            .add_note(layer, phrase, 67, 80, bar * 3840 + 220, 490)
            .unwrap();
    }
    let repeated = run(&mut h, "beat_report", json!({}));
    assert!(codes(&repeated, "warn").contains("unchanging_loop"));
    for c in &mut h.project.track_mut(layer).unwrap().audio_clips {
        c.gain = 0.;
    }
    let zero = run(&mut h, "beat_report", json!({}));
    assert_eq!(zero["parts"][0]["notes"], 8);
    assert_eq!(zero["parts"][0]["bars_active"], 8);
    assert!(codes(&zero, "warn").contains("unchanging_loop"));
}

#[test]
fn beat_report_excludes_cleared_drum_rack_pad_and_unreachable_midi_hits() {
    let mut h = empty();
    let rack = run(
        &mut h,
        "create_track",
        json!({"name":"Sample kit","plugin":"drum-rack"}),
    )["track_id"]
        .as_u64()
        .unwrap();
    let cfg = h
        .project
        .track_mut(rack)
        .unwrap()
        .clap_instrument
        .as_mut()
        .unwrap();
    let pad = |name: &str| daw_plugins::DrumPadMeta {
        name: name.into(),
        ..Default::default()
    };
    let mut state = daw_plugins::update_pad_in_state(
        &cfg.state_blob,
        0,
        &pad("Kick"),
        Some((48_000, &[0.1; 48], &[0.1; 48])),
    );
    state = daw_plugins::update_pad_in_state(
        &state,
        2,
        &pad("Snare"),
        Some((48_000, &[0.2; 48], &[0.2; 48])),
    );
    cfg.state_blob = state.into();
    let clip = h.project.add_clip(rack, "Kit", 0, 3840).unwrap();
    for i in 0..8 {
        h.project
            .add_note(rack, clip, 36, 90 + (i % 2) as u8 * 20, i * 480, 100)
            .unwrap();
        h.project
            .add_note(rack, clip, 38, 95, i * 480 + 120, 100)
            .unwrap();
        h.project
            .add_note(rack, clip, 59, 95, i * 480 + 240, 100)
            .unwrap();
    }
    run(
        &mut h,
        "load_drum_rack_pad",
        json!({"track":rack,"pad":38,"clear":true}),
    );
    let report = run(&mut h, "beat_report", json!({}));
    assert_eq!(report["parts"][0]["notes"], 8);
    assert_eq!(report["parts"][0]["lanes"], json!(["kick"]));
    assert!(!codes(&report, "warn").contains("flat_velocity"));
    let info = report["findings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["code"] == "inactive_rack_hits")
        .unwrap();
    assert_eq!(info["empty_pad_hits"], 8);
    assert_eq!(info["out_of_range_hits"], 8);
    assert_eq!(h.project.clip(rack, clip).unwrap().notes.len(), 24);
}

#[test]
fn rack_keeps_unmeasured_source_references_and_nonrack_gm_keys_as_possible_audio() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Legacy kick.wav");
    let wave: Vec<_> = (0..4800)
        .map(|i| 0.3 * (i as f32 * std::f32::consts::TAU * 70. / 48_000.).sin())
        .collect();
    write_test_stereo_wav(&path, 48_000, &wave, &wave);
    let mut h = empty();
    let rack = run(
        &mut h,
        "create_track",
        json!({"name":"Legacy rack","plugin":"drum-rack"}),
    )["track_id"]
        .as_u64()
        .unwrap();
    let cfg = h
        .project
        .track_mut(rack)
        .unwrap()
        .clap_instrument
        .as_mut()
        .unwrap();
    cfg.state_blob = daw_engine::sample_refs::set_pad_sample_ref(
        &cfg.state_blob,
        0,
        &daw_plugins::DrumPadMeta {
            name: "Kick".into(),
            ..Default::default()
        },
        daw_engine::sample_refs::SampleRef::whole(path.to_str().unwrap()),
    )
    .into();
    let c = h.project.add_clip(rack, "Legacy", 0, 960).unwrap();
    h.project.add_note(rack, c, 36, 95, 0, 240).unwrap();
    let rep = run(&mut h, "beat_report", json!({}));
    assert_eq!(rep["parts"][0]["notes"], 1);
    assert!(!codes(&rep, "info").contains("inactive_rack_hits"));
    let report = run(
        &mut h,
        "bounce_and_analyze",
        json!({"output_path":dir.path().join("legacy.wav"),"range":"song","tail_secs":0,"analyze_tracks":false}),
    );
    assert_eq!(report["partial"], false);
    assert!(report["mix"]["peak_amplitude"].as_f64().unwrap() > 0.01);
    let drums = run(
        &mut h,
        "create_track",
        json!({"name":"GM drum synth","plugin":"drums"}),
    )["track_id"]
        .as_u64()
        .unwrap();
    let c = h.project.add_clip(drums, "Ride", 0, 960).unwrap();
    h.project.add_note(drums, c, 59, 95, 0, 240).unwrap();
    let rep = run(&mut h, "beat_report", json!({"track":drums}));
    assert_eq!(rep["parts"][0]["notes"], 1);
    assert_eq!(rep["parts"][0]["lanes"], json!(["cymbals"]));
}

#[test]
fn folder_change_triggers_music_changed() {
    let mut before = Project::default();
    before.tracks.clear();
    let tid = before.add_track("Lead").unwrap();
    before.track_mut(tid).unwrap().clap_instrument = Some(daw_core::ClapPluginConfig {
        plugin_id: daw_plugins::SAMPLER_ID.into(),
        plugin_name: "Sampler".into(),
        bundle_path: "builtin".into(),
        state_blob: Vec::new().into(),
        bypassed: false,
        sidechain_track_id: None,
        isolated: false,
        uid: 0,
    });
    let mut after = before.clone();
    after.track_mut(tid).unwrap().folder = "Drums".into();
    assert!(crate::tools::beat_report::music_changed(&before, &after));
}

#[test]
fn disjoint_gain_routes_are_inaudible_in_beat_report() {
    let mut h = empty();
    let bus = h.project.add_group_track("Bus").unwrap();
    let keys = h.project.add_track("Keys").unwrap();
    h.project.track_mut(keys).unwrap().output_bus = Some(bus);
    let clip = h.project.add_clip(keys, "Chords", 0, 3840).unwrap();
    h.project.add_note(keys, clip, 60, 100, 0, 240).unwrap();
    // Source is only open [0, 480); parent bus is only open from 960 onward.
    let auto = |pts: &[(u64, f32)]| daw_core::AutomationLane {
        enabled: true,
        points: pts
            .iter()
            .map(|&(tick, value)| daw_core::AutomationPoint {
                tick,
                value,
                curve: 0.0,
            })
            .collect(),
    };
    h.project.track_mut(keys).unwrap().volume_automation =
        auto(&[(0, 1.0), (479, 1.0), (480, 0.0)]);
    h.project.track_mut(bus).unwrap().volume_automation = auto(&[(0, 0.0), (959, 0.0), (960, 1.0)]);
    let rep = run(&mut h, "beat_report", json!({}));
    assert_eq!(rep["parts"].as_array().unwrap().len(), 0, "{rep:#}");
}

#[test]
fn audio_loop_fingerprint_ignores_fades_and_trims_outside_the_window() {
    let mut h = empty();
    let t = h.project.add_track("Loop").unwrap();
    let c = h
        .project
        .add_audio_clip(t, "Repeated cycle", "Original.wav", 0, 11 * 3840)
        .unwrap();
    let c = h.project.audio_clip_mut(t, c).unwrap();
    c.looped = true;
    c.loop_length_ticks = Some(3840);
    c.fade_in_ticks = 1800; // only bar 1
    c.fade_out_ticks = 2200; // only bar 11
    let r = run(&mut h, "beat_report", json!({"start":"2.1.1","bars":8}));
    assert!(codes(&r, "warn").contains("unchanging_loop"), "{r:#}");
    let c = &mut h.project.tracks[0].audio_clips[0];
    c.fade_in_ticks = 3600;
    c.fade_out_ticks = 900;
    c.length_ticks -= 600;
    assert_eq!(
        r,
        run(&mut h, "beat_report", json!({"start":"2.1.1","bars":8}))
    );
}

#[test]
fn bounced_lints_respect_solo_groups_and_wet_only_routes() {
    let mut h = robotic_loop();
    let id = |name: &str| h.project.tracks.iter().find(|t| t.name == name).unwrap().id;
    let (drums, bass) = (id("Drums"), id("Bass"));
    let has_bass_warning = |r: &Value| {
        r["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["code"] == "inaudible_low_notes" && f["track_id"] == bass)
    };
    let skipped = |r: &Value| {
        r["skipped"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["track_id"] == bass)
    };
    let bounce = crate::tools::beat_report_for_bounce;
    assert!(has_bass_warning(&bounce(&h.project)));
    h.project.track_mut(drums).unwrap().solo = true;
    let solo = bounce(&h.project);
    assert!(!has_bass_warning(&solo) && skipped(&solo));

    h.project.track_mut(drums).unwrap().solo = false;
    let group = h.project.add_group_track("Low group").unwrap();
    assert!(h.project.set_output_bus(bass, Some(group)));
    h.project.track_mut(group).unwrap().solo = true;
    assert!(
        has_bass_warning(&bounce(&h.project)),
        "soloed bus preserves children"
    );
    h.project.track_mut(group).unwrap().solo = false;
    h.project.track_mut(group).unwrap().muted = true;
    let silent_bus = bounce(&h.project);
    assert!(!has_bass_warning(&silent_bus) && skipped(&silent_bus));
    // A muted dry path does not imply silence if a pre-fader return is live.
    let ret = h.project.add_return_track("Wet").unwrap();
    h.project.track_mut(bass).unwrap().volume = 0.0;
    assert!(
        h.project
            .set_send_level_and_tap(bass, ret, 0.75, Some(true))
    );
    assert!(has_bass_warning(&bounce(&h.project)));
}

fn crossed_gain_song() -> (TestHost, u64, u64, u64) {
    let mut h = empty();
    let bus = h
        .project
        .add_group_track("Returns after the attack")
        .unwrap();
    let source = h.project.add_track("Shutter bass").unwrap();
    let spare = h.project.add_group_track("Parked bus").unwrap();
    h.project.track_mut(spare).unwrap().muted = true;
    assert!(h.project.set_output_bus(source, Some(bus)));
    let c = h.project.add_clip(source, "Low answer", 0, 3840).unwrap();
    h.project.add_note(source, c, 18, 90, 0, 360).unwrap();
    let lane = |pts: &[(u64, f32)]| daw_core::AutomationLane {
        enabled: true,
        points: pts
            .iter()
            .map(|&(tick, value)| daw_core::AutomationPoint {
                tick,
                value,
                curve: 0.,
            })
            .collect(),
    };
    h.project.track_mut(source).unwrap().volume_automation = lane(&[(0, 1.), (479, 1.), (480, 0.)]);
    h.project.track_mut(bus).unwrap().volume_automation = lane(&[(0, 0.), (609, 0.), (610, 1.)]);
    (h, bus, source, spare)
}

#[test]
fn first_downstream_effect_checks_the_same_new_warnings_as_the_full_report() {
    for master in [false, true] {
        let (mut h, bus, source, _) = crossed_gain_song();
        if master {
            assert!(h.project.set_output_bus(source, None));
            h.project.master_volume_automation =
                h.project.track(bus).unwrap().volume_automation.clone();
        }
        let before = h.project.clone();
        let target = if master { json!("Master") } else { json!(bus) };
        let before_report = run(&mut h, "beat_report", json!({}));
        assert!(!codes(&before_report, "warn").contains("inaudible_low_notes"));
        let p = run(
            &mut h,
            "batch",
            json!({"actions":[{"tool":"mount_plugin","args":{"track":target,"plugin":"delay","slot":"effect"}}],"dry_run":true,"block_new_codes":["inaudible_low_notes"]}),
        );
        assert_eq!(h.project, before);
        assert_eq!(
            p["musical_review_policy"]["requires_override"],
            json!(["inaudible_low_notes"]),
            "{p}"
        );
        let id = json!({"preview_id":p["preview_id"]});
        assert!(call_tool(&mut h, "apply_preview", &id).is_err());
        assert_eq!(h.project, before);
        run(
            &mut h,
            "apply_preview",
            json!({"preview_id":p["preview_id"],"override_codes":["inaudible_low_notes"]}),
        );
        let after_report = run(&mut h, "beat_report", json!({}));
        assert!(
            after_report["findings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f["code"] == "inaudible_low_notes" && f["track_id"] == source)
        );
        let reversed = crate::tools::beat_report::preview_check(&h.project, &before).unwrap();
        assert!(
            reversed["resolved_codes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == "inaudible_low_notes")
        );
    }
}

#[test]
fn bypassed_unreachable_and_source_only_effects_leave_dry_beat_evidence_unchanged() {
    for case in 0..6 {
        let (mut h, bus, source, spare) = crossed_gain_song();
        let (t, bypass) = match case {
            0 => (json!("Master"), true),
            1 => (json!(bus), true),
            2 => (json!(spare), false),
            3 => (json!(source), false),
            4 => (json!("Master"), false),
            _ => {
                let other = h.project.add_return_track("Unrelated wet branch").unwrap();
                (json!(other), false)
            }
        };
        let before = h.project.clone();
        let base = run(&mut h, "beat_report", json!({}));
        run(
            &mut h,
            "mount_plugin",
            json!({"track":t,"slot":"effect","plugin":"delay","bypassed":bypass}),
        );
        let after = run(&mut h, "beat_report", json!({}));
        assert_eq!(base, after, "case {case}");
        assert!(
            crate::tools::beat_report::preview_check(&before, &h.project).is_none(),
            "case {case}"
        );
    }
}

#[test]
fn an_earlier_open_effect_output_cannot_recover_a_later_closed_input() {
    let (mut h, bus, source, _) = crossed_gain_song();
    let a = h.project.track(source).unwrap().volume_automation.clone();
    let b = h.project.track(bus).unwrap().volume_automation.clone();
    h.project.track_mut(source).unwrap().volume_automation = b;
    h.project.track_mut(bus).unwrap().volume_automation = a;
    let before = h.project.clone();
    run(
        &mut h,
        "mount_plugin",
        json!({"track":bus,"slot":"effect","plugin":"delay"}),
    );
    assert!(!codes(&run(&mut h, "beat_report", json!({})), "warn").contains("inaudible_low_notes"));
    assert!(crate::tools::beat_report::preview_check(&before, &h.project).is_none());
}

#[test]
fn a_hundred_track_gain_edit_only_builds_audiences_when_a_gate_changes() {
    let mut h = empty();
    for k in 0..100 {
        let id = h.project.add_track(&format!("Voice {k}")).unwrap();
        let clip = h.project.add_clip(id, "Attack", 0, 3840).unwrap();
        h.project
            .add_note(id, clip, 48 + (k % 25) as u8, 75, 120, 480)
            .unwrap();
    }
    let before = h.project.clone();
    let first = before.tracks[0].id;
    h.project.track_mut(first).unwrap().volume = 0.62;
    super::super::beat_report::AUDIENCE_BUILDS.with(|n| n.set(0));
    assert!(super::super::beat_report::preview_check(&before, &h.project).is_none());
    super::super::beat_report::AUDIENCE_BUILDS.with(|n| assert_eq!(n.get(), 0));
    h.project.track_mut(first).unwrap().volume = 0.;
    assert!(super::super::beat_report::music_changed(
        &before, &h.project
    ));
    super::super::beat_report::AUDIENCE_BUILDS.with(|n| assert_eq!(n.get(), 2));
}
