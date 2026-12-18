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
