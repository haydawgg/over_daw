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
