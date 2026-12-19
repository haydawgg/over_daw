//! The eval scorer: genre grooves agree with the playbook, a produced beat
//! outscores a robotic loop, and missing evidence is left out of the total.
use super::beat_report::{produced_beat, robotic_loop};
use super::*;
use crate::tools::eval::{Brief, score};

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
        let card = score(&h.project, &brief, None, None);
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
            None,
            None,
        );
        check(&card, "groove")["earned"].as_f64().unwrap()
    };
    assert_eq!(groove("house"), 6.);
    assert_eq!(groove("techno"), 6.);
    assert_eq!(groove("trap"), 0., "no half-time snare, no rolls");
    assert_eq!(groove("boom bap"), 3., "backbeat yes, but no swing");
    assert_eq!(groove("dembow"), 3., "kick yes, dembow snare no");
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
    let good = score(&produced_beat().project, &brief, None, None);
    let bad = score(&robotic_loop().project, &brief, None, None);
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
    assert_eq!(good["max"], 70.0);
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
    let card = score(&h.project, &brief, Some(&session), Some(&audio));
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
        Some(&session),
        Some(&audio),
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
    let hot =
        Ok(json!({"mix":{"integrated_lufs":-3.0,"peak_dbfs":0.0,"clipped":true},"tracks":[]}));
    let card = score(&good.project, &Brief::default(), None, Some(&hot));
    assert_eq!(check(&card, "headroom")["earned"], 0.0);
    assert_eq!(check(&card, "loudness")["earned"], 0.0);
}
