use daw_core::Project;

use super::*;

#[test]
fn a_background_save_writes_relative_paths_and_keeps_the_snapshot_absolute() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("song.overdaw.json");
    let wav = dir.path().join("Media/kick.wav");
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let clip = project
        .add_audio_clip(track, "Kick", wav.to_string_lossy(), 0, 480)
        .unwrap();

    let job = SaveJob::start(project.clone(), path.clone(), false, true);
    assert_eq!(job.path(), path);
    let outcome = job.finish();
    outcome.result.unwrap();
    assert_eq!(outcome.path, path);
    assert_eq!(
        std::path::Path::new(&outcome.snapshot.audio_clip(track, clip).unwrap().file_path),
        wav,
        "the saved baseline keeps the live project's absolute paths"
    );
    let saved = Project::load_from_file(&path).unwrap();
    assert_eq!(
        saved.audio_clip(track, clip).unwrap().file_path,
        "Media/kick.wav"
    );
}

#[test]
fn a_foreground_save_is_finished_when_it_returns() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("song.overdaw.json");
    let job = SaveJob::start(Project::demo_4bar(), path.clone(), false, false);
    assert!(job.is_finished());
    assert!(path.is_file(), "written before start returned");
    job.finish().result.unwrap();
}

#[test]
fn a_save_without_overwrite_refuses_an_existing_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("song.overdaw.json");
    std::fs::write(&path, b"someone else's file").unwrap();
    for background in [false, true] {
        let outcome =
            SaveJob::start(Project::demo_4bar(), path.clone(), false, background).finish();
        assert!(outcome.result.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"someone else's file");
    }
    SaveJob::start(Project::demo_4bar(), path.clone(), true, true)
        .finish()
        .result
        .unwrap();
    assert!(Project::load_from_file(&path).is_ok());
}

#[test]
fn a_save_never_overwrites_media_the_project_uses() {
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("take.wav");
    std::fs::write(&wav, b"audio").unwrap();
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    project
        .add_audio_clip(track, "Take", wav.to_string_lossy(), 0, 480)
        .unwrap();
    let outcome = SaveJob::start(project, wav.clone(), true, true).finish();
    assert!(outcome.result.is_err());
    assert_eq!(std::fs::read(&wav).unwrap(), b"audio");
}

#[test]
fn a_save_refuses_a_song_somebody_else_changed_and_can_keep_their_version() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Song.overdaw.json");
    let mut project = Project::demo_4bar();
    project.name = "Mine".to_owned();
    let first = SaveJob::start(project.clone(), path.clone(), false, false).finish();
    let known = first.stamp.expect("a finished save knows its file");

    // Saving again over the file this session wrote needs no question.
    project.name = "Mine, later".to_owned();
    let second = SaveJob::start_with(
        project.clone(),
        path.clone(),
        Existing::ReplaceKnown(known),
        true,
    )
    .finish();
    second.result.unwrap();
    let known = second.stamp.unwrap();

    let mut theirs = Project::demo_4bar();
    theirs.name = "Theirs".to_owned();
    theirs.save_to_file(&path).unwrap();
    for background in [false, true] {
        let refused = SaveJob::start_with(
            project.clone(),
            path.clone(),
            Existing::ReplaceKnown(known),
            background,
        )
        .finish();
        assert!(refused.result.is_err() && refused.changed_on_disk);
        assert_eq!(Project::load_from_file(&path).unwrap().name, "Theirs");
    }

    // An older copy already kept beside the song is not touched.
    std::fs::write(dir.path().join("Song (other version).overdaw.json"), b"old").unwrap();
    let replaced = SaveJob::start_with(project, path.clone(), Existing::KeepCopy, true).finish();
    replaced.result.unwrap();
    assert_eq!(Project::load_from_file(&path).unwrap().name, "Mine, later");
    let kept = replaced.kept_copy.unwrap();
    assert_eq!(kept, dir.path().join("Song (other version 2).overdaw.json"));
    assert_eq!(Project::load_from_file(&kept).unwrap().name, "Theirs");
}

#[test]
fn a_new_file_time_alone_is_not_a_change() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Song.json");
    std::fs::write(&path, b"same").unwrap();
    let stamp = FileStamp::read(&path).unwrap();
    let touch = |seconds| {
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(seconds))
            .unwrap();
    };
    touch(5);
    assert!(stamp.still_matches(&path));
    std::fs::write(&path, b"diff").unwrap();
    touch(9);
    assert!(!stamp.still_matches(&path), "same length, other contents");
    std::fs::remove_file(&path).unwrap();
    assert!(stamp.still_matches(&path), "nothing left to replace");
}

#[test]
fn a_file_that_cannot_be_checked_is_not_taken_for_a_deleted_one() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Song.json");
    std::fs::write(&path, b"same").unwrap();
    let stamp = FileStamp::read(&path).unwrap();
    // No system can look this name up, so nothing is known about the file.
    let unreadable = dir.path().join("Song\0.json");
    assert!(std::fs::metadata(&unreadable).is_err());
    assert!(!stamp.still_matches(&unreadable));
}

#[test]
fn known_save_rechecks_contents_when_size_and_timestamp_match() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Song.overdaw.json");
    let mut base = Project::demo_4bar();
    base.name = "Alpha".into();
    base.save_to_file(&path).unwrap();
    let stamp = FileStamp::read(&path).unwrap();
    let old_mtime = std::fs::metadata(&path).unwrap().modified().unwrap();
    let len = std::fs::metadata(&path).unwrap().len();
    let mut theirs = base.clone();
    theirs.name = "Bravo".into();
    theirs.save_to_file(&path).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(old_mtime)
        .unwrap();
    assert_eq!(std::fs::metadata(&path).unwrap().len(), len);
    assert_eq!(
        std::fs::metadata(&path).unwrap().modified().unwrap(),
        old_mtime
    );
    base.name = "Local".into();
    let out =
        SaveJob::start_with(base, path.clone(), Existing::ReplaceKnown(stamp), false).finish();
    assert!(out.result.is_err() && out.changed_on_disk);
    assert_eq!(Project::load_from_file(&path).unwrap().name, "Bravo");
}

#[cfg(unix)]
#[test]
fn ending_a_project_transaction_releases_lock_even_with_retained_descriptor() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Song.overdaw.json");
    // An inherited Unix descriptor can keep the same open file description
    // alive (for example a concurrent plugin-host launch between fork and
    // exec). Model that lifetime deterministically, without starting a process.
    let save = lock_project_write(&path).unwrap();
    let child = save.0.try_clone().unwrap();
    assert!(try_lock_project_write(&path).is_err());
    drop(save);
    let after = try_lock_project_write(&path).expect("finished transaction must unlock explicitly");
    assert!(
        try_lock_project_write(&path).is_err(),
        "the new transaction still excludes other writers"
    );
    drop(after);
    drop(child);
    assert!(try_lock_project_write(&path).is_ok());
}

#[test]
fn try_lock_project_write_preserves_would_block_on_contention() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Song.overdaw.json");
    let _held = lock_project_write(&path).unwrap();
    let err = try_lock_project_write(&path).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock);
}

#[cfg(unix)]
#[test]
fn lock_project_write_rejects_symlink_lockfile() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Song.overdaw.json");
    let victim = dir.path().join("victim");
    std::fs::write(&victim, b"data").unwrap();
    let lock = dir.path().join("Song.overdaw.json.write.lock");
    std::os::unix::fs::symlink(&victim, &lock).unwrap();
    assert!(lock_project_write(&path).is_err());
    assert!(try_lock_project_write(&path).is_err());
}
