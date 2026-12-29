use std::path::Path;

use daw_core::Project;

use super::*;

fn write_snapshot(path: &Path, origin: Option<PathBuf>, project: Project) {
    let snapshot = RecoverySnapshot {
        origin,
        origin_modified: None,
        origin_stamp: None,
        project,
    };
    std::fs::write(path, serde_json::to_vec(&snapshot).unwrap()).unwrap();
}

#[test]
fn snapshot_times_format_as_utc_dates() {
    let epoch = std::time::UNIX_EPOCH;
    assert_eq!(format_snapshot_time(epoch), "1970-01-01 00:00");
    assert_eq!(
        format_snapshot_time(epoch + std::time::Duration::from_secs(1_700_000_000)),
        "2023-11-14 22:13"
    );
}

#[test]
fn previous_snapshot_media_paths_resolve_against_origin() {
    let dir = tempfile::tempdir().unwrap();
    let project_dir = dir.path().join("proj");
    std::fs::create_dir_all(project_dir.join("Recordings")).unwrap();
    let published = project_dir.join("Recordings").join("take.wav");
    std::fs::write(&published, b"take").unwrap();
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    project
        .add_audio_clip(
            track,
            "Take",
            published.to_string_lossy().into_owned(),
            0,
            1_920,
        )
        .unwrap();
    project
        .add_audio_clip(track, "Rel", "Media/rel.wav".to_owned(), 1_920, 1_920)
        .unwrap();
    let old_path = dir.path().join("session-old.json");
    write_snapshot(
        &old_path,
        Some(project_dir.join("song.overdaw.json")),
        project,
    );

    let recovery = RecoveryStore::unlocked(dir.path().join("session-new.json"), Some(old_path));
    let paths = recovery.previous_media_paths();
    assert!(paths.contains(&published), "{paths:?}");
    assert!(
        paths.contains(&project_dir.join("Media/rel.wav")),
        "{paths:?}"
    );
}

/// A crashed session's snapshot (its lock released) is offered; this
/// session gets a new locked file, and a second discovery cannot offer the
/// same snapshot while the first holds it.
#[test]
fn discovery_offers_an_unlocked_snapshot_once_and_locks_this_session() {
    let dir = tempfile::tempdir().unwrap();
    let crashed = dir.path().join("session-1-1.json");
    let mut project = Project::demo_4bar();
    project.name = "Crashed song".to_owned();
    write_snapshot(&crashed, None, project);
    // A stale lock from a clean exit whose snapshot is gone.
    std::fs::write(dir.path().join("session-2-2.lock"), b"").unwrap();

    let first = RecoveryStore::discover_in(dir.path()).unwrap();
    assert_eq!(first.previous(), Some(crashed.as_path()));
    assert_eq!(first.previous_name(), Some("Crashed song"));
    assert!(first.previous_saved_at().is_some());
    assert!(first.holds_previous_lock());
    assert!(first.path().starts_with(dir.path()));
    assert!(first.path().with_extension("lock").is_file());
    assert!(
        !dir.path().join("session-2-2.lock").exists(),
        "orphaned locks are removed"
    );

    let second = RecoveryStore::discover_in(dir.path()).unwrap();
    assert_eq!(second.previous(), None, "the first session holds it");
    assert_ne!(second.path(), first.path());
}

#[test]
fn discarding_the_previous_snapshot_deletes_it_and_forgetting_keeps_it() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("session-old.json");
    write_snapshot(&old, None, Project::demo_4bar());
    let mut store = RecoveryStore::unlocked(dir.path().join("new.json"), Some(old.clone()));
    store.forget_previous();
    assert!(store.previous().is_none());
    assert!(old.exists());

    let mut store = RecoveryStore::unlocked(dir.path().join("new.json"), Some(old.clone()));
    store.discard_previous();
    assert!(store.previous().is_none());
    assert!(!old.exists());
}

#[test]
fn snapshots_write_in_the_background_and_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Recovery/session.json");
    let mut store = RecoveryStore::unlocked(path.clone(), None);
    let mut project = Project::demo_4bar();
    project.name = "Unsaved".to_owned();
    let origin = dir.path().join("song.overdaw.json");
    assert!(!store.matches(&project));

    store
        .start_write(Some(origin.clone()), None, &project)
        .unwrap();
    assert!(store.is_writing());
    assert!(store.has_written());
    assert!(store.reap(true).unwrap().is_ok());
    assert!(!store.is_writing());
    assert!(store.reap(true).is_none(), "nothing left to collect");
    assert!(store.matches(&project));

    let snapshot = read_snapshot(&path).unwrap();
    assert_eq!(snapshot.origin, Some(origin));
    assert_eq!(snapshot.project.name, "Unsaved");

    project.name = "Edited".to_owned();
    assert!(!store.matches(&project), "an edit makes the snapshot stale");

    store.clear();
    assert!(!path.exists());
    assert!(!store.has_written());
}

#[test]
fn a_failed_snapshot_write_is_reported_and_retried() {
    let dir = tempfile::tempdir().unwrap();
    // The snapshot's parent is a regular file: the write must fail.
    let blocker = dir.path().join("blocker");
    std::fs::write(&blocker, b"x").unwrap();
    let mut store = RecoveryStore::unlocked(blocker.join("session.json"), None);
    let project = Project::demo_4bar();
    store.start_write(None, None, &project).unwrap();
    assert!(store.reap(true).unwrap().is_err());
    assert!(!store.has_written(), "the state is not assumed written");
    assert!(!store.matches(&project));
}

#[test]
fn a_deleted_snapshot_no_longer_matches() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.json");
    let mut store = RecoveryStore::unlocked(path.clone(), None);
    let project = Project::demo_4bar();
    store.start_write(None, None, &project).unwrap();
    store.reap(true).unwrap().unwrap();
    std::fs::remove_file(&path).unwrap();
    assert!(!store.matches(&project));
}

#[test]
fn the_snapshot_timer_and_rewrite_requests() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = RecoveryStore::unlocked(dir.path().join("session.json"), None);
    assert!(store.is_due(0.0));
    store.schedule_next(5.0);
    assert!(!store.is_due(14.9));
    assert!(store.is_due(5.0 + SNAPSHOT_INTERVAL_SECS));
    store.make_due();
    assert!(store.is_due(0.0));

    let project = Project::demo_4bar();
    store.start_write(None, None, &project).unwrap();
    store.reap(true).unwrap().unwrap();
    store.schedule_next(20.0);
    store.rewrite_at(21.0);
    assert!(store.is_due(21.0));
    assert!(
        !store.matches(&project),
        "a rewrite does not trust the old file"
    );
}

#[test]
fn reading_a_snapshot_reports_damage_and_newer_formats() {
    let dir = tempfile::tempdir().unwrap();
    let damaged = dir.path().join("damaged.json");
    std::fs::write(&damaged, b"{ not json").unwrap();
    let err = read_snapshot(&damaged).err().unwrap();
    assert!(matches!(err, ReadSnapshotError::Unreadable(_)));
    assert!(
        err.to_string()
            .starts_with("Could not read recovery snapshot: ")
    );

    let newer = dir.path().join("newer.json");
    let mut project = Project::demo_4bar();
    project.format_version = daw_core::CURRENT_FORMAT_VERSION + 1;
    write_snapshot(&newer, None, project);
    let err = read_snapshot(&newer).err().unwrap();
    assert!(matches!(
        err,
        ReadSnapshotError::TooNew { found, current }
            if found == current + 1 && current == daw_core::CURRENT_FORMAT_VERSION
    ));
    assert!(
        err.to_string()
            .contains("requires a newer version of OverDAW")
    );
}

#[test]
fn snapshots_sanitize_floats_so_the_file_parses() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.json");
    let mut store = RecoveryStore::unlocked(path.clone(), None);
    let mut project = Project::demo_4bar();
    project.tracks[0].volume = f32::NAN;
    store.start_write(None, None, &project).unwrap();
    store.reap(true).unwrap().unwrap();
    // NaN is not JSON: the file must still parse.
    let snapshot = read_snapshot(&path).unwrap();
    assert!(snapshot.project.tracks[0].volume.is_finite());
}

#[test]
fn an_unreaped_snapshot_cannot_be_replaced_or_claimed_as_durable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.json");
    let mut store = RecoveryStore::unlocked(path.clone(), None);
    let mut project = Project::demo_4bar();
    store.start_write(None, None, &project).unwrap();
    store.reap(true).unwrap().unwrap();

    project.name = "Second snapshot".into();
    store.start_write(None, None, &project).unwrap();
    assert!(
        !store.matches(&project),
        "the previous file is not proof that the write succeeded"
    );
    let mut later = project.clone();
    later.name = "Third snapshot".into();
    let err = store.start_write(None, None, &later).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock);
    store.reap(true).unwrap().unwrap();
    assert!(store.matches(&project));
    assert!(!store.matches(&later));
    assert_eq!(read_snapshot(&path).unwrap().project.name, project.name);
    store.start_write(None, None, &later).unwrap();
    store.clear();
    assert!(!path.exists());
    assert!(!store.is_writing());
}

#[test]
fn snapshots_from_a_newer_overdaw_are_left_for_that_version() {
    let dir = tempfile::tempdir().unwrap();
    let snap = dir.path().join("session-1-1.json");
    let mut value = serde_json::to_value(RecoverySnapshot {
        origin: None,
        origin_modified: None,
        origin_stamp: None,
        project: Project::demo_4bar(),
    })
    .unwrap();
    value["project"]["format_version"] = serde_json::json!(daw_core::CURRENT_FORMAT_VERSION + 1);
    std::fs::write(&snap, serde_json::to_vec(&value).unwrap()).unwrap();
    let store = RecoveryStore::discover_in(dir.path()).unwrap();
    assert!(
        store.previous().is_none(),
        "not offered, so never discarded"
    );
    assert!(snap.exists());
}

#[test]
fn a_snapshot_knows_when_its_song_was_saved_again_after_it() {
    let dir = tempfile::tempdir().unwrap();
    let song = dir.path().join("Song.overdaw.json");
    std::fs::write(&song, b"{}").unwrap();
    let recorded = file_modified_nanos(&song).unwrap();
    let snapshot = RecoverySnapshot {
        origin: Some(song.clone()),
        origin_modified: Some(recorded),
        origin_stamp: None,
        project: Project::demo_4bar(),
    };
    assert!(!snapshot.origin_changed_on_disk());
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
    std::fs::File::options()
        .write(true)
        .open(&song)
        .unwrap()
        .set_modified(later)
        .unwrap();
    assert!(snapshot.origin_changed_on_disk());
    let old = RecoverySnapshot {
        origin_modified: None,
        ..snapshot
    };
    assert!(!old.origin_changed_on_disk(), "older snapshots can't tell");
}

#[test]
fn written_snapshots_record_when_the_song_was_opened_not_when_they_were_written() {
    let dir = tempfile::tempdir().unwrap();
    let song = dir.path().join("Song.overdaw.json");
    std::fs::write(&song, b"{}").unwrap();
    let opened = FileStamp::read(&song).unwrap();
    std::fs::write(&song, b"[]").unwrap();
    // Another window saves the song before this session's next snapshot.
    std::fs::File::options()
        .write(true)
        .open(&song)
        .unwrap()
        .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(5))
        .unwrap();
    let mut store = RecoveryStore::unlocked(dir.path().join("session-new.json"), None);
    store
        .start_write(Some(song.clone()), Some(opened), &Project::demo_4bar())
        .unwrap();
    store.reap(true).unwrap().unwrap();
    let written = read_snapshot(&dir.path().join("session-new.json")).unwrap();
    assert_eq!(written.origin_modified, opened.modified());
    assert_eq!(written.origin_stamp, Some(opened));
    assert!(written.origin_changed_on_disk());
}
