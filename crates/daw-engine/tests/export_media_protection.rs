#![allow(clippy::unwrap_used)]

use daw_core::{AudioTake, Project};
use daw_engine::{
    ExportConfig, ExportError, ExportOptions, export_project_to_audio, write_recording_wav,
};

#[test]
fn export_respects_relative_inactive_take() {
    let dir = tempfile::tempdir().unwrap();
    let song = dir.path().join("song.overdaw.json");
    let active = dir.path().join("active.wav");
    let alternate = dir.path().join("alternate.wav");
    write_recording_wav(&active, 8000, &[0.1; 800]).unwrap();
    write_recording_wav(&alternate, 8000, &[0.5; 800]).unwrap();
    let original = std::fs::read(&alternate).unwrap();
    let mut p = Project::default();
    p.tracks.clear();
    let t = p.add_track("recordings").unwrap();
    let c = p
        .add_audio_clip(t, "take", active.to_string_lossy(), 0, 960)
        .unwrap();
    let clip = p.audio_clip_mut(t, c).unwrap();
    for file_path in [clip.file_path.clone(), "alternate.wav".to_owned()] {
        clip.takes.push(AudioTake {
            name: file_path.clone(),
            file_path,
            offset_secs: 0.,
            recording_gaps: vec![],
            recording_errors: 0,
        });
    }
    let result = export_project_to_audio(
        &p,
        &alternate,
        ExportConfig {
            sample_rate: 8000,
            tail_secs: 0.,
            range: daw_engine::ExportRange::FullSong,
            ..Default::default()
        },
        ExportOptions {
            project_path: Some(&song),
            overwrite: true,
            ..Default::default()
        },
    );
    let unchanged = std::fs::read(&alternate).unwrap() == original;
    assert!(
        matches!(result, Err(ExportError::ProtectedDestination)) && unchanged,
        "{result:?}, original intact: {unchanged}"
    );
}
