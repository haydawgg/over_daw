//! MIDI files need to carry intentional rests, not just the last sounding event.
use daw_core::{
    MidiControlKind, MidiFileError, Project, export_project_to_midi_bytes,
    export_project_to_midi_file, import_midi_bytes, import_midi_file,
};

const BAR: u64 = 4 * daw_core::PPQ as u64;

fn blank() -> Project {
    let mut project = Project::default();
    project.tracks.clear();
    project
}

#[test]
fn midi_file_round_trip_keeps_a_four_bar_phrase_with_one_short_hit() {
    let mut project = blank();
    let track = project.add_track("Kick").unwrap();
    let clip = project.add_clip(track, "Four bars", 0, 4 * BAR).unwrap();
    project.add_note(track, clip, 36, 92, 0, 240).unwrap();

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Four-bar phrase.mid");
    export_project_to_midi_file(&project, &path).unwrap();
    let imported = import_midi_file(&path).unwrap();
    let mut reopened = blank();
    let ids = reopened.import_midi(imported);
    let phrase = &reopened.track(ids[0]).unwrap().clips[0];
    assert_eq!(
        phrase.length_ticks,
        4 * BAR,
        "the three bars of rest survive"
    );
    assert_eq!(phrase.notes.len(), 1, "preserving rests must not add notes");
    assert_eq!(
        (phrase.notes[0].start_tick, phrase.notes[0].duration_ticks),
        (0, 240)
    );
}

#[test]
fn midi_track_endpoints_are_independent_and_exclude_muted_clips() {
    let mut project = blank();
    let bass = project.add_track("Bass").unwrap();
    let bass_clip = project.add_clip(bass, "Pickup", BAR, 2 * BAR).unwrap();
    project.add_note(bass, bass_clip, 40, 110, 0, 480).unwrap();
    let muted = project.add_clip(bass, "Unused take", 6 * BAR, BAR).unwrap();
    project.add_note(bass, muted, 44, 90, 0, 240).unwrap();
    project.clip_mut(bass, muted).unwrap().muted = true;
    let fx = project.add_track("Expression").unwrap();
    let control_clip = project.add_clip(fx, "CC only", 0, 2 * BAR).unwrap();
    project
        .add_control_point(fx, control_clip, MidiControlKind::PitchBend, 120, 2048)
        .unwrap();

    let imported = import_midi_bytes(&export_project_to_midi_bytes(&project).unwrap()).unwrap();
    assert_eq!(imported.tracks.len(), 2);
    let bass = &imported.tracks[0];
    let fx = &imported.tracks[1];
    assert_eq!((bass.length_ticks, fx.length_ticks), (3 * BAR, 2 * BAR));
    assert_eq!(bass.notes.len(), 1);
    assert_eq!(bass.notes[0].start_tick, BAR);
    assert!(fx.notes.is_empty());
    assert_eq!(fx.control_events.len(), 1);
    assert_eq!(
        (fx.control_events[0].tick, fx.control_events[0].value),
        (120, 2048)
    );
}

#[test]
fn midi_trailing_rest_must_fit_the_smf_delta_before_replacing_a_file() {
    let mut project = blank();
    let track = project.add_track("Rest").unwrap();
    let maximum = u64::from(midly::num::u28::max_value().as_int());
    let clip = project
        .add_clip(track, "Long rest", 0, maximum + 242)
        .unwrap();
    project.add_note(track, clip, 60, 100, 0, 240).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("song.mid");
    std::fs::write(&path, b"prior export").unwrap();
    assert!(matches!(
        export_project_to_midi_file(&project, &path),
        Err(MidiFileError::DeltaTooLarge(ticks)) if ticks == maximum + 2
    ));
    assert_eq!(std::fs::read(path).unwrap(), b"prior export");
}
