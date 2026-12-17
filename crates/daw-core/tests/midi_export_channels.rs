//! File interchange: Format 1 tracks still share the receiver's 16 MIDI channels.
#![allow(clippy::unwrap_used)]

use daw_core::{
    ClapPluginConfig, ImportedMidi, MidiControlKind, Project, export_project_to_midi_bytes,
    export_project_to_midi_file, import_midi_bytes, import_midi_file,
};

fn empty() -> Project {
    let mut p = Project::default();
    p.tracks.clear();
    p.transport.bpm = 120.0;
    p
}

fn part(p: &mut Project, name: &str) -> (u64, u64) {
    let track = p.add_track(name).unwrap();
    let clip = p.add_clip(track, name, 0, 4800).unwrap();
    (track, clip)
}

fn channel(project: &ImportedMidi, name: &str, key: u8) -> u8 {
    project
        .tracks
        .iter()
        .find(|t| t.name == name)
        .unwrap()
        .notes
        .iter()
        .find(|n| n.pitch == key)
        .unwrap()
        .channel
        .unwrap()
}

#[test]
fn export_does_not_let_an_explicit_parts_pedal_sustain_an_automatic_track() {
    let mut p = empty();
    let (t, c) = part(&mut p, "Auto melody");
    p.add_note(t, c, 60, 92, 0, 480).unwrap();
    let (t, c) = part(&mut p, "Auto pluck");
    p.add_note(t, c, 72, 92, 960, 480).unwrap();
    let (t, c) = part(&mut p, "Fixed keys");
    p.track_mut(t).unwrap().midi_output_channel = 1; // MIDI channel 2.
    p.add_note(t, c, 43, 92, 3840, 480).unwrap();
    p.add_control_point(t, c, MidiControlKind::ControlChange(64), 0, 127)
        .unwrap();
    p.add_control_point(t, c, MidiControlKind::ControlChange(64), 3840, 0)
        .unwrap();

    let temp = tempfile::tempdir().unwrap();
    let project_path = temp.path().join("parts.overdaw");
    p.save_to_file(&project_path).unwrap();
    let p = Project::load_from_file(&project_path).unwrap();
    let midi_path = temp.path().join("parts.mid");
    export_project_to_midi_file(&p, &midi_path).unwrap();
    let midi = import_midi_file(&midi_path).unwrap();
    assert_eq!(channel(&midi, "Auto melody", 60), 0);
    assert_eq!(channel(&midi, "Fixed keys", 43), 1);
    let pedal = &midi
        .tracks
        .iter()
        .find(|t| t.name == "Fixed keys")
        .unwrap()
        .control_events;
    assert_eq!(
        pedal
            .iter()
            .map(|p| (p.tick, p.value, p.channel))
            .collect::<Vec<_>>(),
        [(0, 127, Some(1)), (3840, 0, Some(1))]
    );
    assert_eq!(
        channel(&midi, "Auto pluck", 72),
        2,
        "The pluck must not receive the keys' sustain pedal"
    );
}

fn roundtrip(p: &Project) -> ImportedMidi {
    import_midi_bytes(&export_project_to_midi_bytes(p).unwrap()).unwrap()
}

#[test]
fn later_note_and_cc_pins_are_reserved_and_new_edits_stay_with_channel_one_part() {
    let mut p = empty();
    let (t, c) = part(&mut p, "New part");
    p.add_note(t, c, 60, 90, 0, 240).unwrap();
    let (t, c) = part(&mut p, "Edited import");
    p.add_note_with_channel(t, c, 42, 90, 0, 240, Some(0))
        .unwrap();
    p.add_note(t, c, 43, 90, 480, 240).unwrap(); // Newly drawn note follows its part.
    let (t, c) = part(&mut p, "Expression");
    p.add_control_point_with_channel(t, c, MidiControlKind::PitchBend, 0, 2048, Some(1))
        .unwrap();
    let parsed = roundtrip(&p);
    assert_eq!(channel(&parsed, "New part", 60), 2);
    assert_eq!(channel(&parsed, "Edited import", 42), 0);
    assert_eq!(channel(&parsed, "Edited import", 43), 0);
    assert_eq!(
        parsed
            .tracks
            .iter()
            .find(|t| t.name == "Expression")
            .unwrap()
            .control_events[0]
            .channel,
        Some(1)
    );
}

#[test]
fn inaudible_material_does_not_allocate_or_reserve_channels() {
    let mut p = empty();
    p.add_group_track("Bus").unwrap();
    p.add_return_track("Send").unwrap();
    part(&mut p, "Empty");
    let (t, c) = part(&mut p, "Muted");
    p.add_note_with_channel(t, c, 48, 90, 0, 240, Some(0))
        .unwrap();
    p.clip_mut(t, c).unwrap().muted = true;
    let (t, c) = part(&mut p, "Outside loop source");
    p.add_note_with_channel(t, c, 48, 90, 960, 240, Some(0))
        .unwrap();
    p.add_control_point_with_channel(t, c, MidiControlKind::PitchBend, 480, 2048, Some(1))
        .unwrap();
    let clip = p.clip_mut(t, c).unwrap();
    clip.looped = true;
    clip.loop_length_ticks = Some(480);
    let (t, c) = part(&mut p, "Audible");
    p.add_note(t, c, 60, 90, 0, 240).unwrap();
    let parsed = roundtrip(&p);
    assert_eq!(parsed.tracks.len(), 1);
    assert_eq!(channel(&parsed, "Audible", 60), 0);
}

#[test]
fn melodic_pool_never_uses_drums_and_overflow_is_deterministic() {
    let mut p = empty();
    for i in 0..16 {
        let (t, c) = part(&mut p, &format!("Part {i}"));
        p.add_note(t, c, 60, 90, 0, 240).unwrap();
    }
    let (drum, c) = part(&mut p, "Drums");
    p.track_mut(drum).unwrap().clap_instrument = Some(ClapPluginConfig {
        plugin_id: "org.overdaw.drums".into(),
        ..ClapPluginConfig::default()
    });
    p.add_note(drum, c, 36, 90, 0, 240).unwrap();
    let parsed = roundtrip(&p);
    assert_eq!(channel(&parsed, "Drums", 36), 9);
    let channels = (0..16)
        .map(|i| channel(&parsed, &format!("Part {i}"), 60))
        .collect::<Vec<_>>();
    assert_eq!(
        channels,
        [0, 1, 2, 3, 4, 5, 6, 7, 8, 10, 11, 12, 13, 14, 15, 0]
    );
    p.track_mut(drum).unwrap().midi_output_channel = 3;
    let parsed = roundtrip(&p);
    assert_eq!(channel(&parsed, "Drums", 36), 3);
    assert!((0..16).all(|i| ![3, 9].contains(&channel(&parsed, &format!("Part {i}"), 60))));
}

#[test]
fn fully_pinned_file_keeps_explicit_sharing_and_auto_fallback_is_bounded() {
    let mut p = empty();
    let (t, c) = part(&mut p, "Pinned");
    for ch in 0..16 {
        p.add_note_with_channel(t, c, 48 + ch, 90, 0, 240, Some(ch))
            .unwrap();
    }
    let (t, c) = part(&mut p, "Also pinned");
    p.add_note_with_channel(t, c, 72, 90, 0, 240, Some(5))
        .unwrap();
    let (t, c) = part(&mut p, "Overflow");
    p.add_note(t, c, 73, 90, 0, 240).unwrap();
    let parsed = roundtrip(&p);
    for ch in 0..16 {
        assert_eq!(channel(&parsed, "Pinned", 48 + ch), ch);
    }
    assert_eq!(channel(&parsed, "Also pinned", 72), 5);
    assert_eq!(channel(&parsed, "Overflow", 73), 0);
}
