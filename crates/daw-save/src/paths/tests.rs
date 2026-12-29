use std::path::{Path, PathBuf};

use daw_core::{ClapPluginConfig, Project};
use daw_engine::sample_refs::{SampleRef, pack_sampler_ref_state, project_sample_paths};

use super::*;

fn one_track() -> (Project, u64) {
    let mut project = Project::demo_4bar();
    project.tracks.truncate(1);
    let track = project.tracks[0].id;
    (project, track)
}

#[test]
fn missing_relative_media_never_adopts_a_launch_directory_file() {
    let dir = tempfile::tempdir().unwrap();
    // A known file in the cargo test working directory serves as a decoy.
    assert!(Path::new("Cargo.toml").is_file());
    let (mut p, t) = one_track();
    let id = p
        .add_audio_clip(t, "Missing", "Cargo.toml", 0, 480)
        .unwrap();
    resolve_paths(&mut p, &dir.path().join("song.json"));
    assert_eq!(
        Path::new(&p.audio_clip(t, id).unwrap().file_path),
        dir.path().join("Cargo.toml")
    );
    relativize_paths(&mut p, dir.path());
    assert_eq!(p.audio_clip(t, id).unwrap().file_path, "Cargo.toml");
}

#[test]
fn windows_relative_media_resolves_against_the_transferred_folder() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("Media")).unwrap();
    let wav = dir.path().join("Media/kick.wav");
    std::fs::write(&wav, b"fixture").unwrap();
    let (mut p, t) = one_track();
    let id = p
        .add_audio_clip(t, "Kick", r"Media\kick.wav", 0, 480)
        .unwrap();
    resolve_paths(&mut p, &dir.path().join("song.json"));
    assert_eq!(Path::new(&p.audio_clip(t, id).unwrap().file_path), wav);
    relativize_paths(&mut p, dir.path());
    assert_eq!(p.audio_clip(t, id).unwrap().file_path, "Media/kick.wav");
}

#[test]
fn check_destination_rejects_sampler_sample_paths() {
    let dir = tempfile::tempdir().unwrap();
    let kick = dir.path().join("kick.wav");
    std::fs::write(&kick, b"kick").unwrap();
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    project.track_mut(track).unwrap().clap_instrument = Some(ClapPluginConfig {
        bundle_path: daw_engine::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
        plugin_id: daw_plugins::SAMPLER_ID.to_owned(),
        state_blob: pack_sampler_ref_state(&[], &SampleRef::whole(kick.to_string_lossy()), None)
            .into(),
        ..Default::default()
    });
    assert!(
        check_destination(&project, &kick, None).is_err(),
        "a sampler sample file must never be an overwrite destination"
    );
    assert!(check_destination(&project, &dir.path().join("other.wav"), None).is_ok());
}

#[test]
fn check_destination_rejects_media_plugins_and_the_project_file() {
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("take.wav");
    let bundle = dir.path().join("Synth.clap");
    let master = dir.path().join("Limiter.clap");
    let song = dir.path().join("song.overdaw.json");
    for file in [&wav, &bundle, &master, &song] {
        std::fs::write(file, b"x").unwrap();
    }
    let (mut project, track) = one_track();
    project
        .add_audio_clip(track, "Take", wav.to_string_lossy(), 0, 480)
        .unwrap();
    project
        .track_mut(track)
        .unwrap()
        .clap_effects
        .push(ClapPluginConfig {
            bundle_path: bundle.to_string_lossy().into_owned(),
            ..Default::default()
        });
    project.master_effects.push(ClapPluginConfig {
        bundle_path: master.to_string_lossy().into_owned(),
        ..Default::default()
    });
    for used in [&wav, &bundle, &master] {
        assert!(check_destination(&project, used, None).is_err(), "{used:?}");
    }
    assert!(check_destination(&project, &song, None).is_ok());
    assert!(check_destination(&project, &song, Some(&song)).is_err());
}

/// Saving makes paths under the project folder relative (and only those);
/// opening the file from a moved folder resolves them against the new one.
#[test]
fn saved_paths_are_relative_and_resolve_after_the_folder_moves() {
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join("Song");
    let outside = root.path().join("Library/loop.wav");
    let inside = folder.join("Media/kick.wav");
    let take = folder.join("Recordings/take 2.wav");
    let bundle = folder.join("Plugins/Synth.clap");
    let master = folder.join("Plugins/Limiter.clap");
    let sample = folder.join("Samples/snare.wav");
    let (mut project, track) = one_track();
    let clip = project
        .add_audio_clip(track, "Kick", inside.to_string_lossy(), 0, 480)
        .unwrap();
    project
        .audio_clip_mut(track, clip)
        .unwrap()
        .takes
        .push(daw_core::AudioTake {
            recording_gaps: Vec::new(),
            recording_errors: 0,
            name: "Take 2".into(),
            file_path: take.to_string_lossy().into_owned(),
            offset_secs: 0.,
        });
    let loop_clip = project
        .add_audio_clip(track, "Loop", outside.to_string_lossy(), 480, 480)
        .unwrap();
    project
        .track_mut(track)
        .unwrap()
        .clap_effects
        .push(ClapPluginConfig {
            bundle_path: bundle.to_string_lossy().into_owned(),
            ..Default::default()
        });
    project.track_mut(track).unwrap().clap_instrument = Some(ClapPluginConfig {
        bundle_path: daw_engine::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
        plugin_id: daw_plugins::SAMPLER_ID.to_owned(),
        state_blob: pack_sampler_ref_state(&[], &SampleRef::whole(sample.to_string_lossy()), None)
            .into(),
        ..Default::default()
    });
    project.master_effects.push(ClapPluginConfig {
        bundle_path: master.to_string_lossy().into_owned(),
        ..Default::default()
    });

    let saved = prepare_for_save(&project, &folder.join("song.overdaw.json"));
    // The live project keeps its absolute paths.
    assert_eq!(
        Path::new(&project.audio_clip(track, clip).unwrap().file_path),
        inside
    );
    let saved_track = saved.track(track).unwrap();
    let saved_clip = saved.audio_clip(track, clip).unwrap();
    assert_eq!(saved_clip.file_path, "Media/kick.wav");
    assert_eq!(saved_clip.takes[0].file_path, "Recordings/take 2.wav");
    assert_eq!(
        saved_track.clap_effects[0].bundle_path,
        "Plugins/Synth.clap"
    );
    assert_eq!(saved.master_effects[0].bundle_path, "Plugins/Limiter.clap");
    assert_eq!(
        project_sample_paths(&saved),
        vec!["Samples/snare.wav".to_owned()]
    );
    assert_eq!(
        Path::new(&saved.audio_clip(track, loop_clip).unwrap().file_path),
        outside,
        "a file outside the project folder stays absolute"
    );
    assert_eq!(
        saved_track.clap_instrument.as_ref().unwrap().bundle_path,
        daw_engine::clap_host::BUILTIN_BUNDLE_PATH
    );

    let moved = root.path().join("Moved/Song");
    let mut reopened = saved.clone();
    resolve_paths(&mut reopened, &moved.join("song.overdaw.json"));
    let reopened_clip = reopened.audio_clip(track, clip).unwrap();
    assert_eq!(
        Path::new(&reopened_clip.file_path),
        moved.join("Media/kick.wav")
    );
    assert_eq!(
        Path::new(&reopened_clip.takes[0].file_path),
        moved.join("Recordings/take 2.wav")
    );
    assert_eq!(
        Path::new(&reopened.master_effects[0].bundle_path),
        moved.join("Plugins/Limiter.clap")
    );
    // Compare as paths: on Windows the joined folder uses `\` and the
    // saved relative part `/`, which are the same path.
    assert_eq!(
        project_sample_paths(&reopened)
            .iter()
            .map(PathBuf::from)
            .collect::<Vec<_>>(),
        vec![moved.join("Samples/snare.wav")]
    );
    assert_eq!(
        reopened
            .track(track)
            .unwrap()
            .clap_instrument
            .as_ref()
            .unwrap()
            .bundle_path,
        daw_engine::clap_host::BUILTIN_BUNDLE_PATH,
        "built-in bundles are names, not files"
    );
}

#[test]
fn save_relativization_skips_cow_clone_for_normalized_tracks() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().to_path_buf();
    let mut project = daw_core::Project::demo_4bar();
    let plain = project.tracks[0].id;
    let plain_clip = project
        .add_audio_clip(plain, "Take", "Media/take.wav", 0, 960)
        .unwrap();
    project
        .audio_clip_mut(plain, plain_clip)
        .unwrap()
        .takes
        .push(daw_core::AudioTake {
            recording_gaps: Vec::new(),
            recording_errors: 0,
            name: "Alt".to_owned(),
            file_path: "Media/alt.wav".to_owned(),
            offset_secs: 0.0,
        });
    let absolute_track = project.add_track("Absolute").unwrap();
    let absolute_path = folder.join("Media").join("abs.wav");
    let abs_clip = project
        .add_audio_clip(
            absolute_track,
            "Take",
            absolute_path.to_string_lossy(),
            0,
            960,
        )
        .unwrap();

    let mut saved = project.clone();
    relativize_paths(&mut saved, &folder);

    assert!(
        daw_core::Shared::ptr_eq(&saved.tracks[0], &project.tracks[0]),
        "normalized track must not be COW-cloned on save"
    );
    assert!(
        !daw_core::Shared::ptr_eq(&saved.tracks[1], &project.tracks[1]),
        "track with an absolute path is cloned for rewriting"
    );
    let rewritten = saved.audio_clip(absolute_track, abs_clip).unwrap();
    assert_eq!(
        Path::new(&rewritten.file_path),
        Path::new("Media/abs.wav"),
        "absolute path relativized in the saved copy"
    );
    assert_eq!(
        project
            .audio_clip(absolute_track, abs_clip)
            .unwrap()
            .file_path,
        absolute_path.to_string_lossy(),
        "live project untouched by save relativization"
    );
}

#[test]
fn save_relativizes_and_open_resolves_sampler_references() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().to_path_buf();
    let media = folder.join("Media");
    std::fs::create_dir_all(&media).unwrap();
    let kick = media.join("kick.wav");
    std::fs::write(&kick, b"placeholder").unwrap();
    let mut project = daw_core::Project::demo_4bar();
    let track = project.tracks[0].id;
    project.track_mut(track).unwrap().clap_instrument = Some(daw_core::ClapPluginConfig {
        bundle_path: daw_engine::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
        plugin_id: daw_plugins::SAMPLER_ID.to_owned(),
        state_blob: daw_engine::sample_refs::pack_sampler_ref_state(
            &[],
            &daw_engine::sample_refs::SampleRef::whole(kick.to_string_lossy()),
            None,
        )
        .into(),
        ..Default::default()
    });
    let sampler_ref = |project: &daw_core::Project| {
        daw_engine::sample_refs::sampler_sample_ref(
            &project
                .track(track)
                .unwrap()
                .clap_instrument
                .as_ref()
                .unwrap()
                .state_blob,
        )
        .unwrap()
        .path
    };

    let mut saved = project.clone();
    relativize_paths(&mut saved, &folder);
    assert_eq!(
        Path::new(&sampler_ref(&saved)),
        Path::new("Media/kick.wav"),
        "absolute sampler path relativized in the saved copy"
    );
    assert_eq!(
        sampler_ref(&project),
        kick.to_string_lossy(),
        "live project untouched by save relativization"
    );

    resolve_paths(&mut saved, &folder.join("song.overdaw.json"));
    assert_eq!(
        Path::new(&sampler_ref(&saved)),
        kick.as_path(),
        "relative sampler path resolves against the project folder"
    );
}

#[test]
fn absolute_paths_from_another_os_are_kept_as_written() {
    let dir = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    for reference in [
        r"C:\Samples\kick.wav",
        "D:/Samples/snare.wav",
        r"\\studio\share\hat.wav",
        "/Users/me/Samples/clap.wav",
    ] {
        let (mut p, t) = one_track();
        let id = p.add_audio_clip(t, "Foreign", reference, 0, 480).unwrap();
        resolve_paths(&mut p, &dir.path().join("song.json"));
        assert_eq!(p.audio_clip(t, id).unwrap().file_path, reference, "on load");
        let saved = prepare_for_save(&p, &other.path().join("copy.json"));
        assert_eq!(
            saved.audio_clip(t, id).unwrap().file_path,
            reference,
            "after Save As to another folder"
        );
    }
}

#[test]
fn only_rooted_or_drive_paths_count_as_foreign_absolute() {
    for yes in [
        r"C:\a.wav",
        "c:/a.wav",
        "C:",
        "/a.wav",
        r"\\srv\a.wav",
        r"\a.wav",
    ] {
        assert!(is_foreign_absolute(yes), "{yes}");
    }
    for no in [
        "Media/a.wav",
        r"Media\a.wav",
        "a.wav",
        "ab:c.wav",
        "1:/a.wav",
    ] {
        assert!(!is_foreign_absolute(no), "{no}");
    }
}
