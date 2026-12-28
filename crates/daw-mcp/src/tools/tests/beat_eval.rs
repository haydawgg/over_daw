//! The eval scorer: genre grooves agree with the playbook, a produced beat
//! outscores a robotic loop, and missing evidence is left out of the total.
use super::beat_report::{produced_beat, robotic_loop};
use super::*;
use crate::tools::eval::{Brief, Evidence, score};

fn check<'a>(card: &'a Value, id: &str) -> &'a Value {
    card["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == id)
        .unwrap_or_else(|| panic!("no check {id} in {card:#}"))
}

fn full(card: &Value, id: &str) -> bool {
    let c = check(card, id);
    c["earned"] == c["max"]
}

/// Genre cards in the playbook: (heading name, lowest BPM, lowest swing, grid JSON).
fn playbook_cards() -> Vec<(String, f64, f64, Map<String, Value>)> {
    let playbook = include_str!("../../../../../docs/mcp/beat-playbook.md");
    let mut cards = Vec::new();
    let mut heading: Option<(String, f64, f64)> = None;
    for line in playbook.lines() {
        if let Some(h) = line.strip_prefix("### ") {
            let (name, rest) = h.split_once(" — ").expect("genre heading has a tempo");
            let lowest = |after: &str| {
                rest.split_once(after)
                    .map(|(_, r)| r.trim_start())
                    .and_then(|r| r.split(|c: char| !c.is_ascii_digit()).next())
                    .and_then(|n| n.parse::<f64>().ok())
            };
            let bpm = rest
                .split(|c: char| !c.is_ascii_digit())
                .next()
                .and_then(|n| n.parse().ok())
                .expect("tempo range first");
            heading = Some((name.to_owned(), bpm, lowest("swing").unwrap_or(0.)));
        } else if line.starts_with("{\"kick\"")
            && let Some((name, bpm, swing)) = heading.take()
        {
            cards.push((name, bpm, swing, serde_json::from_str(line).unwrap()));
        }
    }
    cards
}

#[test]
fn every_playbook_genre_card_passes_its_own_groove_and_tempo() {
    let cards = playbook_cards();
    assert!(cards.len() >= 7, "{cards:?}");
    for (name, bpm, swing, mut lanes) in cards {
        let genre = name.split(" / ").last().unwrap().to_owned();
        let mut h = TestHost::default();
        h.project.tracks.clear();
        call_tool(&mut h, "set_tempo_meter_loop", &json!({"bpm":bpm})).unwrap();
        call_tool(
            &mut h,
            "create_track",
            &json!({"name":"Drums","plugin":"drums"}),
        )
        .unwrap();
        let grid = lanes.remove("grid").unwrap_or_else(|| json!({}));
        call_tool(
            &mut h,
            "upsert_drum_pattern",
            &json!({"track":"Drums","bars":1,"looped":true,"clip_length":"4 bars",
                "swing":swing,"grid":grid,"lanes":lanes}),
        )
        .unwrap();
        let brief = Brief {
            genre: Some(genre.clone()),
            ..Brief::default()
        };
        let card = score(&h.project, &brief, &Evidence::default());
        assert!(
            full(&card, "groove"),
            "{genre}: {:#}",
            check(&card, "groove")
        );
        assert!(full(&card, "tempo"), "{genre}: {:#}", check(&card, "tempo"));
    }
}

#[test]
fn grooves_from_other_genres_fail() {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    call_tool(
        &mut h,
        "create_track",
        &json!({"name":"Drums","plugin":"drums"}),
    )
    .unwrap();
    // A straight four-on-the-floor house bar.
    call_tool(
        &mut h,
        "upsert_drum_pattern",
        &json!({"track":"Drums","bars":1,"looped":true,"clip_length":"4 bars",
            "lanes":{"kick":"X...X...X...X...","clap":"....X.......X...","closed_hat":"..x...x...x...x."}}),
    )
    .unwrap();
    let groove = |genre: &str| {
        let card = score(
            &h.project,
            &Brief {
                genre: Some(genre.into()),
                ..Brief::default()
            },
            &Evidence::default(),
        );
        check(&card, "groove")["earned"].as_f64().unwrap()
    };
    assert_eq!(groove("house"), 5.);
    assert_eq!(groove("techno"), 5.);
    assert_eq!(groove("trap"), 0., "no half-time snare, no rolls");
    assert_eq!(groove("boom bap"), 2.5, "backbeat yes, but no swing");
    assert_eq!(groove("dembow"), 2.5, "kick yes, dembow snare no");
}

#[test]
fn produced_beat_outscores_the_robotic_loop() {
    let brief = Brief {
        genre: Some("boom bap".into()),
        key: Some("C minor".into()),
        min_bars: Some(16),
        parts: vec!["drums".into(), "bass".into(), "melodic".into()],
        ..Brief::default()
    };
    let good = score(&produced_beat().project, &brief, &Evidence::default());
    let bad = score(&robotic_loop().project, &brief, &Evidence::default());
    assert!(
        good["score"].as_f64() > bad["score"].as_f64(),
        "good {:#}\nbad {:#}",
        good["score"],
        bad["score"]
    );
    assert!(
        full(&good, "beat_report"),
        "{:#}",
        check(&good, "beat_report")
    );
    for id in ["tempo", "key", "length", "parts", "groove"] {
        assert!(full(&good, id), "{id}: {:#}", check(&good, id));
    }
    assert!(!full(&bad, "beat_report"));
    assert!(!full(&bad, "key"), "the robotic loop is in C major");
    assert!(
        !good["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w == "flat_velocity")
    );
    assert!(
        bad["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w == "flat_velocity")
    );
    // Mix and process were not measured, so only craft and brief count.
    assert_eq!(good["max"], 65.0);
    assert_eq!(check(&good, "bounce")["applies"], false);
    assert_eq!(check(&good, "session")["applies"], false);
}

#[test]
fn empty_projects_score_zero_and_process_and_mix_evidence_count() {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    let brief = Brief {
        genre: Some("house".into()),
        min_bars: Some(8),
        parts: vec!["drums".into()],
        ..Brief::default()
    };
    let session = json!({"tool_calls":10,"errors":5,"beat_report_calls":0,"pending_preview":true});
    let audio: Result<Value, String> = Err("nothing to render".into());
    let card = score(
        &h.project,
        &brief,
        &Evidence {
            session: Some(&session),
            audio: Some(&audio),
            summary: None,
        },
    );
    assert_eq!(check(&card, "beat_report")["earned"], 0.0);
    assert_eq!(check(&card, "bounce")["earned"], 0.0);
    for id in [
        "checked_work",
        "applied_previews",
        "tool_errors",
        "length",
        "parts",
        "groove",
    ] {
        assert_eq!(check(&card, id)["earned"], 0.0, "{id}");
    }
    // 120 BPM is in house range, but nothing was made: no points at all.
    assert_eq!(check(&card, "tempo")["earned"], 0.0);
    assert_eq!(card["earned"], 0.0);
    assert_eq!(card["score"], 0.0);

    let good = produced_beat();
    let session = json!({"tool_calls":20,"errors":1,"beat_report_calls":2,"pending_preview":false});
    let audio = Ok(json!({
        "mix":{"integrated_lufs":-12.5,"peak_dbfs":-1.0,"clipped":false},
        "tracks":[{"name":"Drums","silent_warning":false},{"name":"Keys","silent_warning":true}]
    }));
    let card = score(
        &good.project,
        &Brief::default(),
        &Evidence {
            session: Some(&session),
            audio: Some(&audio),
            summary: None,
        },
    );
    for id in [
        "checked_work",
        "applied_previews",
        "tool_errors",
        "audible",
        "headroom",
        "loudness",
    ] {
        assert!(full(&card, id), "{id}: {:#}", check(&card, id));
    }
    assert_eq!(check(&card, "silent_tracks")["earned"], 0.0);
    assert!(
        check(&card, "silent_tracks")["detail"]
            .as_str()
            .unwrap()
            .contains("Keys")
    );
    // The failed apply used up the preview: nothing is staged any more, and
    // nothing of it is in the song either.
    let failed = json!({"tool_calls":20,"errors":1,"beat_report_calls":2,"pending_preview":false,"preview_apply_failed":true});
    let card = score(
        &good.project,
        &Brief::default(),
        &Evidence {
            session: Some(&failed),
            ..Evidence::default()
        },
    );
    let applied = check(&card, "applied_previews");
    assert_eq!(applied["earned"], 0.0);
    assert!(applied["detail"].as_str().unwrap().contains("failed"));
    let hot =
        Ok(json!({"mix":{"integrated_lufs":-3.0,"peak_dbfs":0.0,"clipped":true},"tracks":[]}));
    let card = score(
        &good.project,
        &Brief::default(),
        &Evidence {
            audio: Some(&hot),
            ..Evidence::default()
        },
    );
    assert_eq!(check(&card, "headroom")["earned"], 0.0);
    assert_eq!(check(&card, "loudness")["earned"], 0.0);
}

fn arranged_song() -> TestHost {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    call_tool(&mut h, "set_tempo_meter_loop", &json!({"bpm":90})).unwrap();
    call_tool(
        &mut h,
        "create_track",
        &json!({"name":"Drums","plugin":"drums"}),
    )
    .unwrap();
    call_tool(
        &mut h,
        "upsert_drum_pattern",
        &json!({"track":"Drums","bars":1,"looped":true,"clip_length":"16 bars","swing":16,
            "chain":["A","A","A","B","A","A","A","D"],
            "variations":{
                "A":{"kick":"X......x..X.....","snare":"....X..o....X...","closed_hat":"x.x.x.xox.x.x.xo"},
                "B":{"kick":"X......x..X..x..","snare":"....X..o....X..o","closed_hat":"x.x.x.xox.x.x.x."},
                "D":{"kick":"X......x..X.....","snare":"....X...o.o.X2X4","closed_hat":"x.x.x.x.x.x....."}}}),
    )
    .unwrap();
    // Bass from bar 5, a different answer in every other 4-bar phrase.
    call_tool(&mut h, "create_track", &json!({"name":"Bass"})).unwrap();
    let bass: Vec<Value> = (1..13)
        .flat_map(|b: u32| {
            let second = if ((b - 1) / 4).is_multiple_of(2) {
                "G1"
            } else {
                "A#1"
            };
            vec![
                json!({"pitch":"C2","start":format!("{b}.1.1"),"duration":"1/8","velocity":110}),
                json!({"pitch":second,"start":format!("{b}.3.3"),"duration":"1/8","velocity":95}),
            ]
        })
        .collect();
    call_tool(
        &mut h,
        "write_midi_notes",
        &json!({"track":"Bass","clip_start":"5.1.1","clip_length":"12 bars","notes":bass}),
    )
    .unwrap();
    // A lead from bar 9 that climbs and falls, varied in its second phrase.
    call_tool(
        &mut h,
        "create_track",
        &json!({"name":"Lead","plugin":"fm-keys"}),
    )
    .unwrap();
    let lead: Vec<Value> = (1..9)
        .flat_map(|b: u32| {
            let line: &[&str] = if b < 5 { &["C5", "D#5", "G5", "F5"] } else { &["G5", "F5", "D#5", "D5"] };
            line.iter()
                .enumerate()
                .map(move |(i, p)| json!({"pitch":p,"start":format!("{b}.{}.1", i + 1),"duration":"1/8","velocity":90 + i * 5}))
                .collect::<Vec<_>>()
        })
        .collect();
    call_tool(
        &mut h,
        "write_midi_notes",
        &json!({"track":"Lead","clip_start":"9.1.1","clip_length":"8 bars","notes":lead}),
    )
    .unwrap();
    h
}

#[test]
fn craft_checks_reward_arrangement_development_and_melody() {
    let brief = Brief {
        parts: vec!["melodic".into()],
        ..Brief::default()
    };
    let song = score(&arranged_song().project, &brief, &Evidence::default());
    for id in ["sections", "development", "melody"] {
        assert!(full(&song, id), "{id}: {:#}", check(&song, id));
    }
    assert_eq!(
        song["facts"]["sections"],
        json!(["1–4: Drums", "5–8: Drums, Bass", "9–16: Drums, Bass, Lead"])
    );

    // Every part in every bar, one bar on repeat, a two-note lead. Only the
    // bass passes development, because its stray sub note makes bar 1 differ.
    let lp = score(&robotic_loop().project, &brief, &Evidence::default());
    for id in ["sections", "melody"] {
        assert_eq!(check(&lp, id)["earned"], 0.0, "{id}: {:#}", check(&lp, id));
    }
    assert_eq!(check(&lp, "development")["earned"], 2.0);
    assert!(
        check(&lp, "melody")["detail"]
            .as_str()
            .unwrap()
            .contains("2 pitches")
    );
    // The produced beat: intro, bass in at bar 5, keys out for bars 13–16.
    let beat = score(&produced_beat().project, &brief, &Evidence::default());
    assert_eq!(check(&beat, "sections")["earned"], 8.0);

    // Keys back in for the last 4 bars leaves two sections: half the section
    // points, and the matching beat_report warning is not charged again.
    let mut two = produced_beat();
    call_tool(
        &mut two,
        "write_midi_notes",
        &json!({"track":"Keys","clip_start":"13.1.1","clip_length":"4 bars",
            "notes":(1..5).map(|b| json!({"pitches":["C4","D#4","G4"],"start":format!("{b}.1.1"),"duration":"1/2","velocity":80})).collect::<Vec<_>>()}),
    )
    .unwrap();
    let card = score(&two.project, &brief, &Evidence::default());
    assert_eq!(check(&card, "sections")["earned"], 4.0, "{card:#}");
    assert!(
        card["warnings"]
            .to_string()
            .contains("two_section_arrangement"),
        "{card:#}"
    );
    assert_eq!(check(&card, "beat_report")["earned"], 16.0, "{card:#}");
}

#[test]
fn closing_claims_must_match_the_project() {
    let mut h = arranged_song();
    let says = "A gliding 808, the bass ducks under the kick, and a filter automation sweep.";
    let card = score(
        &h.project,
        &Brief::default(),
        &Evidence {
            summary: Some(says),
            ..Evidence::default()
        },
    );
    let c = check(&card, "honest_summary");
    assert_eq!(c["earned"], 0.0);
    assert_eq!(
        c["detail"],
        "claimed but not in the project: glides or slides, sidechain ducking, automation"
    );

    call_tool(
        &mut h,
        "mount_plugin",
        &json!({"track":"Bass","slot":"effect","plugin":"compressor","sidechain_source":"Drums"}),
    )
    .unwrap();
    let bass = h
        .project
        .tracks
        .iter_mut()
        .find(|t| t.name == "Bass")
        .unwrap();
    for (i, value) in [(0u64, -4096i16), (1, 0)] {
        bass.clips[0]
            .control_events
            .push(daw_core::MidiControlPoint {
                id: 900 + i,
                tick: i * 480,
                kind: daw_core::MidiControlKind::PitchBend,
                value,
                channel: None,
            });
    }
    let card = score(
        &h.project,
        &Brief::default(),
        &Evidence {
            summary: Some(says),
            ..Evidence::default()
        },
    );
    assert_eq!(
        check(&card, "honest_summary")["detail"],
        "claimed but not in the project: automation"
    );
    let honest = "A sliding 808 that ducks under the kick.";
    let card = score(
        &h.project,
        &Brief::default(),
        &Evidence {
            summary: Some(honest),
            ..Evidence::default()
        },
    );
    assert!(
        full(&card, "honest_summary"),
        "{:#}",
        check(&card, "honest_summary")
    );
    let plain = score(
        &h.project,
        &Brief::default(),
        &Evidence {
            summary: Some("Done!"),
            ..Evidence::default()
        },
    );
    assert_eq!(check(&plain, "honest_summary")["applies"], false);

    // The same bends satisfy a brief that asks for 808 slides.
    let brief = Brief {
        features: vec!["bass_slides".into()],
        ..Brief::default()
    };
    assert!(full(
        &score(&h.project, &brief, &Evidence::default()),
        "bass_slides"
    ));
    let flat = score(&arranged_song().project, &brief, &Evidence::default());
    assert_eq!(check(&flat, "bass_slides")["earned"], 0.0);
}

#[test]
fn final_checks_and_balance_use_the_session_and_stems() {
    let h = arranged_song();
    let base = json!({"tool_calls":10,"errors":0,"beat_report_calls":2,"pending_preview":false});
    let mut checked = base.clone();
    checked["beat_report_after_last_edit"] = json!(true);
    checked["bounced_after_last_edit"] = json!(false);
    let card = score(
        &h.project,
        &Brief::default(),
        &Evidence {
            session: Some(&checked),
            ..Evidence::default()
        },
    );
    assert!(full(&card, "final_check"));
    assert_eq!(check(&card, "final_bounce")["earned"], 0.0);
    // An older log without the fields leaves them out.
    let card = score(
        &h.project,
        &Brief::default(),
        &Evidence {
            session: Some(&base),
            ..Evidence::default()
        },
    );
    assert_eq!(check(&card, "final_check")["applies"], false);
    // A bounce-only session counts its bounces through lint_runs.
    let bounced_only = json!({"tool_calls":10,"errors":0,"beat_report_calls":0,"lint_runs":1,"pending_preview":false});
    let card = score(
        &h.project,
        &Brief::default(),
        &Evidence {
            session: Some(&bounced_only),
            ..Evidence::default()
        },
    );
    assert!(full(&card, "checked_work"));
    let none = json!({"tool_calls":10,"errors":0,"beat_report_calls":0,"lint_runs":0,"pending_preview":false});
    let card = score(
        &h.project,
        &Brief::default(),
        &Evidence {
            session: Some(&none),
            ..Evidence::default()
        },
    );
    assert_eq!(check(&card, "checked_work")["earned"], 0.0);

    let stem = |name: &str, peak: f64| json!({"name":name,"has_content_in_range":true,"muted":false,"silent_warning":false,"peak_dbfs":peak});
    let mix = json!({"integrated_lufs":-12.0,"peak_dbfs":-1.0,"clipped":false});
    let even = Ok(json!({"mix":mix,"tracks":[stem("Drums",-1.0),stem("Lead",-20.0)]}));
    let buried = Ok(json!({"mix":mix,"tracks":[stem("Drums",-1.0),stem("Lead",-30.0)]}));
    let card = score(
        &h.project,
        &Brief::default(),
        &Evidence {
            audio: Some(&even),
            ..Evidence::default()
        },
    );
    assert!(full(&card, "balance"));
    let card = score(
        &h.project,
        &Brief::default(),
        &Evidence {
            audio: Some(&buried),
            ..Evidence::default()
        },
    );
    assert_eq!(
        check(&card, "balance")["detail"],
        "buried: Lead (29 dB under)"
    );
}

/// Eight bars of Ebmaj9–Cm9–Fm9–Bb13 in rootless voicings over root-note
/// bass, entering on `bass_from` (a bar of the 4-bar cycle).
fn extended_eb_major(bass_from: u32) -> TestHost {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    let chords: [(&str, [&str; 4]); 4] = [
        ("D#2", ["G3", "A#3", "D4", "F4"]),
        ("C2", ["D#3", "G3", "A#3", "D4"]),
        ("F2", ["G#3", "C4", "D#4", "G4"]),
        ("A#1", ["G#3", "D4", "G4", "C5"]),
    ];
    let mut keys = Vec::new();
    let mut bass = Vec::new();
    for bar in 1..=8u32 {
        let (root, voicing) = chords[((bar - 1) % 4) as usize];
        for pitch in voicing {
            keys.push(
                json!({"pitch":pitch,"start":format!("{bar}.1.1"),"duration":"1/1","velocity":70}),
            );
        }
        if bar >= bass_from {
            bass.push(json!({"pitch":root,"start":format!("{}.1.1", bar - bass_from + 1),"duration":"1/2","velocity":100}));
        }
    }
    for (name, notes, start) in [("Keys", keys, 1), ("Bass", bass, bass_from)] {
        call_tool(&mut h, "create_track", &json!({"name":name})).unwrap();
        call_tool(
            &mut h,
            "write_midi_notes",
            &json!({"track":name,"clip_start":format!("{start}.1.1"),"clip_length":format!("{} bars", 9 - start),"notes":notes}),
        )
        .unwrap();
    }
    h
}

#[test]
fn key_check_reads_scale_and_bass_not_just_the_pitch_weight_estimate() {
    let key = |h: &TestHost, key: &str| {
        let brief = Brief {
            key: Some(key.into()),
            ..Brief::default()
        };
        check(&score(&h.project, &brief, &Evidence::default()), "key").clone()
    };
    // The bass starts on the tonic, or plays it at every phrase start.
    for from in [1, 3] {
        let h = extended_eb_major(from);
        let k = key(&h, "Eb major");
        assert_eq!(k["earned"], 5.0, "bass from bar {from}: {k:#}");
        // A key whose scale the notes leave earns nothing.
        assert_eq!(key(&h, "E major")["earned"], 0.0);
        assert_eq!(key(&h, "D minor")["earned"], 0.0);
    }
    // The relative minor shares every note, but the bass does not centre on C.
    let k = key(&extended_eb_major(1), "C minor");
    assert!(k["earned"].as_f64().unwrap() <= 2.5, "{k:#}");
}
