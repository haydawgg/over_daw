use super::*;

#[test]
fn collect_media_copies_and_deduplicates_basenames() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let dir_a = root.join("a");
    let dir_b = root.join("b");
    let project_dir = root.join("proj");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    let kick_a = dir_a.join("kick.wav");
    let kick_b = dir_b.join("kick.wav");
    let snare = dir_a.join("snare.wav");
    std::fs::write(&kick_a, b"one").unwrap();
    std::fs::write(&kick_b, b"two").unwrap();
    std::fs::write(&snare, b"snare").unwrap();

    let (mapping, missing) = collect_media_files(
        &project_dir,
        &[
            kick_a.clone(),
            kick_b.clone(),
            snare.clone(),
            kick_a.clone(),           // duplicate source deduped
            root.join("missing.wav"), // missing source reported, not skipped silently
        ],
    )
    .unwrap();
    assert_eq!(missing, vec![root.join("missing.wav")]);
    assert_eq!(mapping.len(), 3);
    let mut names: Vec<String> = mapping
        .iter()
        .map(|(_, dest)| dest.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, vec!["kick (2).wav", "kick.wav", "snare.wav"]);
    assert_eq!(std::fs::read(&mapping[0].1).unwrap(), b"one");
    assert_eq!(std::fs::read(&mapping[1].1).unwrap(), b"two");

    // A second run over the collected file maps it to itself.
    let (again, again_missing) =
        collect_media_files(&project_dir, &[mapping[0].1.clone()]).unwrap();
    assert_eq!(again, vec![(mapping[0].1.clone(), mapping[0].1.clone())]);
    assert!(again_missing.is_empty());
}

/// A missing `Media/kick.wav` keeps its name reserved: an unrelated
/// external `kick.wav` is copied beside it, never into its place.
#[test]
fn missing_media_reference_keeps_its_name_reserved() {
    let root = tempfile::tempdir().unwrap();
    let project_dir = root.path().join("proj");
    let missing = project_dir.join("Media/kick.wav");
    let external = root.path().join("kick.wav");
    std::fs::write(&external, b"other kick").unwrap();
    let (mapping, gone) =
        collect_media_files(&project_dir, &[external.clone(), missing.clone()]).unwrap();
    assert_eq!(gone, vec![missing.clone()]);
    assert_eq!(
        mapping,
        vec![(external, project_dir.join("Media/kick (2).wav"))]
    );
    assert!(!missing.exists());
}

#[cfg(unix)]
#[test]
fn symlinked_project_reserves_missing_leaf_in_either_source_order() {
    for external_first in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let real = root.path().join("real");
        let alias = root.path().join("alias");
        std::fs::create_dir_all(real.join("Media")).unwrap();
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        let missing = real.join("Media/kick.wav");
        let external = root.path().join("kick.wav");
        std::fs::write(&external, b"unrelated").unwrap();
        let mut sources = vec![missing.clone(), external.clone()];
        if external_first {
            sources.reverse();
        }
        let (mapping, gone) = collect_media_files(&alias, &sources).unwrap();
        assert_eq!(gone, vec![missing.clone()]);
        assert!(!missing.exists());
        assert_eq!(mapping, vec![(external, alias.join("Media/kick (2).wav"))]);
        assert_eq!(std::fs::read(&mapping[0].1).unwrap(), b"unrelated");
    }
}

// Exercise the on-disk project, not only the path returned by Collect.
#[cfg(unix)]
#[test]
fn collected_audio_survives_moving_an_aliased_song_or_unplugging_a_linked_library() {
    use daw_core::Project;
    use std::{fs, os::unix::fs::symlink};
    const WAV: &[u8] = b"RIFF\x26\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x80\xbb\0\0\0\x77\x01\0\x02\0\x10\0data\x02\0\0\0\x34\x12";
    for linked_sample in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let song = tmp.path().join("Song");
        let opened = tmp.path().join("Current");
        let library = tmp.path().join("library.wav");
        fs::create_dir_all(song.join("Media")).unwrap();
        symlink(&song, &opened).unwrap();
        let input = song.join("Media/kick.wav");
        if linked_sample {
            fs::write(&library, WAV).unwrap();
            symlink(&library, &input).unwrap();
            // Neither the link nor similarly named material may be overwritten.
            fs::write(song.join("Media/kick (2).wav"), b"other take").unwrap();
        } else {
            fs::write(&input, WAV).unwrap();
        }
        let (map, missing) = collect_media_files(&opened, std::slice::from_ref(&input)).unwrap();
        assert!(missing.is_empty());
        let dest = &map[0].1;
        assert!(fs::symlink_metadata(dest).unwrap().is_file());
        if linked_sample {
            assert_eq!(fs::read_link(input).unwrap(), library);
            assert_eq!(
                fs::read(song.join("Media/kick (2).wav")).unwrap(),
                b"other take"
            );
        }
        let mut p = Project::demo_4bar();
        let track = p.tracks[0].id;
        let clip = p
            .add_audio_clip(track, "kick", dest.to_string_lossy(), 0, 480)
            .unwrap();
        crate::SaveJob::start(p, opened.join("song.overdaw.json"), false, false)
            .finish()
            .result
            .unwrap();
        let moved = tmp.path().join("Moved");
        fs::rename(song, &moved).unwrap();
        if linked_sample {
            fs::remove_file(library).unwrap();
        }
        let file = moved.join("song.overdaw.json");
        let mut reopened = Project::load_from_file(&file).unwrap();
        assert!(Path::new(&reopened.audio_clip(track, clip).unwrap().file_path).is_relative());
        crate::resolve_paths(&mut reopened, &file);
        assert_eq!(
            fs::read(&reopened.audio_clip(track, clip).unwrap().file_path).unwrap(),
            WAV
        );
    }
}

#[cfg(unix)]
#[test]
fn external_media_directory_link_refuses_without_writing_to_external_library() {
    let root = tempfile::tempdir().unwrap();
    let library = root.path().join("Library");
    let song = root.path().join("Song");
    std::fs::create_dir(&library).unwrap();
    std::fs::create_dir(&song).unwrap();
    std::os::unix::fs::symlink(&library, song.join("Media")).unwrap();
    let sample = root.path().join("sample.wav");
    std::fs::write(&sample, b"audio").unwrap();
    assert!(collect_media_files(&song, &[sample]).is_err());
    assert_eq!(std::fs::read_dir(library).unwrap().count(), 0);
}

#[test]
fn a_background_collection_reports_progress_and_can_be_cancelled() {
    let dir = tempfile::tempdir().unwrap();
    let sources: Vec<PathBuf> = ["a.wav", "b.wav"]
        .iter()
        .map(|name| {
            let path = dir.path().join(name);
            std::fs::write(&path, vec![7_u8; 100_000]).unwrap();
            path
        })
        .collect();
    let song = dir.path().join("song");
    std::fs::create_dir(&song).unwrap();
    let names = || {
        let mut names: Vec<_> = std::fs::read_dir(song.join("Media"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        names
    };

    let job = CollectJob::start(song.clone(), sources.clone(), true);
    job.cancel();
    let err = job.finish().unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::Interrupted);
    if song.join("Media").exists() {
        assert!(names().is_empty(), "takes its copies back");
    }

    let job = CollectJob::start(song.clone(), sources.clone(), true);
    while !job.is_finished() {
        std::thread::yield_now();
    }
    assert_eq!(job.progress(), 1.0);
    let collected = job.finish().unwrap();
    assert_eq!(collected.mapping.len(), 2);
    assert_eq!(names(), ["a.wav", "b.wav"], "not numbered around leftovers");
    assert_eq!(
        std::fs::read(song.join("Media/b.wav")).unwrap(),
        vec![7_u8; 100_000]
    );
    // A second collection adds nothing, so it has nothing to take back.
    CollectJob::start(song.clone(), sources, true)
        .finish()
        .unwrap()
        .discard();
    assert_eq!(names(), ["a.wav", "b.wav"]);
}
