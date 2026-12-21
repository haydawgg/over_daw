//! Frozen `.overdaw.json` files from earlier releases still open unchanged.
//!
//! Past 1.0 the project file is a user contract: a newer build must read an
//! older file without silently repairing or dropping anything, and saving
//! it again must not change what reopens. See `tests/fixtures/formats/`.

use daw_core::{CURRENT_FORMAT_VERSION, Project};

const V5_GLASS_TRANSIT: &str = include_str!("fixtures/formats/v5-glass-transit.overdaw.json");

fn raw_format_version(json: &str) -> u64 {
    let value: serde_json::Value = serde_json::from_str(json).expect("fixture is valid JSON");
    value["format_version"]
        .as_u64()
        .expect("fixture has a format_version")
}

#[test]
fn format_5_fixture_opens_without_repairs() {
    assert_eq!(raw_format_version(V5_GLASS_TRANSIT), 5);
    let (project, notes) =
        Project::from_json_with_report(V5_GLASS_TRANSIT).expect("format 5 file opens");
    assert!(notes.is_empty(), "unexpected repairs: {notes:?}");
    assert_eq!(project.format_version, CURRENT_FORMAT_VERSION);
    assert_eq!(project.name, "Glass Transit");
    assert_eq!(project.tracks.len(), 4);
}

#[test]
fn format_5_fixture_survives_a_save_and_reopen() {
    let first = Project::from_json(V5_GLASS_TRANSIT).expect("format 5 file opens");
    let saved = first.to_json_pretty().expect("project saves");
    // Nothing in this session needs format 6, so it is still written as 5
    // and stays readable by the release that made it.
    assert_eq!(raw_format_version(&saved), 5);
    let (reopened, notes) = Project::from_json_with_report(&saved).expect("saved file reopens");
    assert!(notes.is_empty(), "re-save introduced repairs: {notes:?}");
    assert_eq!(reopened, first);
    assert_eq!(reopened.to_json_pretty().expect("project saves"), saved);
}

#[test]
fn only_journal_enabled_projects_need_format_seven() {
    let mut p = Project::from_json(V5_GLASS_TRANSIT).unwrap();
    assert_eq!(raw_format_version(&p.to_json_pretty().unwrap()), 5);
    p.journal_id = Some("0123456789abcdef0123456789abcdef".into());
    let seven = p.to_json_pretty().unwrap();
    assert_eq!(
        raw_format_version(&seven),
        7,
        "old readers would drop the journal identity on save"
    );
    assert_eq!(Project::from_json(&seven).unwrap().journal_id, p.journal_id);
    p.add_vca_track("VCA").unwrap();
    assert_eq!(raw_format_version(&p.to_json_pretty().unwrap()), 7);
    // Omitting the private journal in a portable copy restores the song's
    // actual minimum format instead of locking all old readers out.
    p.journal_id = None;
    assert_eq!(raw_format_version(&p.to_json_pretty().unwrap()), 6);
}
