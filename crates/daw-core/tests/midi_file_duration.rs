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

#[test]
fn file_import_preserves_a_cross_meter_phrase_and_its_trailing_breath() {
    // A 5/8 ostinato against a 7/8 backing. The phrase's first note is a
    // downbeat; Ctrl+D should put the next one at the file's explicit end,
    // not at the next barline. The final note leaves a 390-tick breath.
    let mut song = blank();
    song.transport.time_signature = daw_core::TimeSignature {
        numerator: 7,
        denominator: 8,
    };
    let stamps = song.add_track("Cinder stamps").unwrap();
    let short = song
        .add_clip(stamps, "Five against seven", 0, 2400)
        .unwrap();
    song.add_note(stamps, short, 64, 92, 0, 175).unwrap();
    song.add_note(stamps, short, 62, 73, 1850, 160).unwrap();
    let bed = song.add_track("Typewheel").unwrap();
    let full = song.add_clip(bed, "Seven", 0, 3360).unwrap();
    song.add_note(bed, full, 37, 80, 10, 810).unwrap();

    let bytes = export_project_to_midi_bytes(&song).unwrap();
    let parts = daw_core::midi::clip_sources(&bytes).unwrap().parts;
    assert_eq!(
        parts[0].1.length_ticks, 2400,
        "Co-Producer clip import oracle"
    );
    assert_eq!(parts[1].1.length_ticks, 3360);
    let mut received = blank();
    let ids = received.import_midi(import_midi_bytes(&bytes).unwrap());
    let phrase = &received.track(ids[0]).unwrap().clips[0];
    assert_eq!(
        phrase.length_ticks, 2400,
        "File → Import MIDI must keep EOT"
    );
    assert_eq!(phrase.notes.len(), 2);
    assert_eq!(phrase.length_ticks - phrase.notes[1].end_tick(), 390);
    assert_eq!(received.track(ids[1]).unwrap().clips[0].length_ticks, 3360);

    let second =
        daw_core::midi::clip_sources(&export_project_to_midi_bytes(&received).unwrap()).unwrap();
    assert_eq!(second.parts[0].1.length_ticks, 2400);
    assert_eq!(second.parts[1].1.length_ticks, 3360);
}

/// One 4/4 bar of short eighth-note hats at 240 PPQ. `end_delta` is the gap
/// between the last note-off and EndOfTrack in source ticks.
fn eighth_hats(end_delta: u8) -> Vec<u8> {
    let mut track = Vec::new();
    for beat in 0..8 {
        track.extend([if beat == 0 { 0 } else { 60 }, 0x99, 42, 100]);
        track.extend([60, 0x89, 42, 0]);
    }
    track.extend([end_delta, 0xFF, 0x2F, 0]);
    let mut file = b"MThd\0\0\0\x06\0\0\0\x01\0\xF0MTrk".to_vec();
    file.extend((track.len() as u32).to_be_bytes());
    file.extend(track);
    file
}

#[test]
fn file_import_fills_the_bar_when_the_track_ends_at_its_last_note() {
    // Many tools end the track at the last note-off, or one tick later. The
    // last hat stops a sixteenth early, but the loop is still one bar long:
    // copies must start on the next downbeat. A real rest keeps its length.
    for (end_delta, expected) in [(0, BAR), (1, BAR), (30, 3600 + 30 * 4), (60, BAR)] {
        let mut song = blank();
        let imported = import_midi_bytes(&eighth_hats(end_delta)).unwrap();
        let ids = song.import_midi(imported);
        let hats = &song.track(ids[0]).unwrap().clips[0];
        assert_eq!(hats.notes.last().unwrap().end_tick(), 3600);
        assert_eq!(
            hats.length_ticks, expected,
            "EndOfTrack {end_delta} source ticks after the last note"
        );
    }
}

#[test]
fn split_channels_share_the_source_period_and_padding_does_not_add_a_bar() {
    // 240 PPQ. Channel 1 stops early. Channel 2 determines the common end.
    for (delta, padding, expected) in [(12, 0, BAR), (12, 30, 3720), (72, 1, BAR)] {
        let track = [
            0, 0x90, 60, 100, 0, 0x91, 64, 100, 120, 0x80, 60, 0, 0x86, delta, 0x81, 64, 0,
            padding, 0xff, 47, 0,
        ];
        let mut bytes = b"MThd\0\0\0\x06\0\0\0\x01\0\xF0MTrk".to_vec();
        bytes.extend((track.len() as u32).to_be_bytes());
        bytes.extend(track);
        let mut p = blank();
        let ids = p.import_midi(import_midi_bytes(&bytes).unwrap());
        assert_eq!(ids.len(), 2);
        for id in ids {
            assert_eq!(p.track(id).unwrap().clips[0].length_ticks, expected);
        }
    }
}

#[test]
fn format_one_program_channels_loop_together_in_three_four() {
    // A Format 1 part at 240 PPQ. Channel 1 has only a program change.
    // Channel 2 releases at the 3/4 barline, followed by one tick of padding.
    let track = [
        0, 0xff, 0x58, 4, 3, 2, 24, 8, 0, 0xc0, 12, 0, 0x91, 64, 100, 0x85, 0x50, 0x81, 64, 0, 1,
        0xff, 47, 0,
    ];
    let mut bytes = b"MThd\0\0\0\x06\0\x01\0\x01\0\xF0MTrk".to_vec();
    bytes.extend((track.len() as u32).to_be_bytes());
    bytes.extend(track);
    let mut p = blank();
    let ids = p.import_midi(import_midi_bytes(&bytes).unwrap());
    assert_eq!(ids.len(), 2);
    for id in ids {
        let clip = p.track(id).unwrap().clips[0].id;
        assert!(p.set_clip_looped(id, clip, true));
        assert_eq!(p.clip(id, clip).unwrap().loop_length_ticks, Some(2880));
    }
}
