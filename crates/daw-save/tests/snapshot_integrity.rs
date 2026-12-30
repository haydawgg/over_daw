#![allow(clippy::unwrap_used)]

use daw_core::Project;
use daw_save::{RecoveryStore, read_snapshot};

#[test]
fn an_unreadable_snapshot_cannot_confirm_that_a_recording_is_safe() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session-demo.json");
    let mut r = RecoveryStore::unlocked(path.clone(), None);
    let p = Project::demo_4bar();
    r.start_write(None, None, &p).unwrap();
    r.reap(true).unwrap().unwrap();
    assert!(r.matches(&p));
    std::fs::write(&path, b"").unwrap();
    assert!(read_snapshot(&path).is_err());
    assert!(
        !r.matches(&p),
        "Recovery reported success for an empty snapshot"
    );
}

#[test]
fn same_length_corruption_requires_a_fresh_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.json");
    let mut store = RecoveryStore::unlocked(path.clone(), None);
    let project = Project::demo_4bar();
    store.start_write(None, None, &project).unwrap();
    store.reap(true).unwrap().unwrap();
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[0] = b'!';
    std::fs::write(&path, bytes).unwrap();
    assert!(!store.matches(&project));
    store.start_write(None, None, &project).unwrap();
    store.reap(true).unwrap().unwrap();
    assert!(store.matches(&project));
    assert!(read_snapshot(&path).is_ok());
}
