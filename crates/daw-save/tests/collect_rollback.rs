#![allow(clippy::unwrap_used)]

use daw_save::CollectJob;
use std::fs;

#[test]
fn late_cancel_must_preserve_a_replacement_file() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("take.wav");
    fs::write(&source, b"original copy").unwrap();
    let job = CollectJob::start(dir.path().to_owned(), vec![source], false);
    let target = dir.path().join("Media/take.wav");
    assert_eq!(fs::read(&target).unwrap(), b"original copy");
    // A sync client or another editor replaces the published file before UI polling.
    fs::rename(&target, dir.path().join("old.wav")).unwrap();
    fs::write(&target, b"new recording").unwrap();
    job.cancel();
    assert_eq!(
        job.finish().unwrap_err().kind(),
        std::io::ErrorKind::Interrupted
    );
    assert_eq!(
        fs::read(&target).ok().as_deref(),
        Some(&b"new recording"[..])
    );
}

#[test]
fn rollback_keeps_in_place_edits_and_removes_unchanged_copies() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.wav");
    let b = dir.path().join("b.wav");
    fs::write(&a, b"AAAA").unwrap();
    fs::write(&b, b"BBBB").unwrap();
    let job = CollectJob::start(dir.path().to_owned(), vec![a, b], false);
    let changed = dir.path().join("Media/a.wav");
    fs::write(&changed, b"EDIT").unwrap();
    job.finish().unwrap().discard();
    assert_eq!(fs::read(changed).unwrap(), b"EDIT");
    assert!(!dir.path().join("Media/b.wav").exists());
}
