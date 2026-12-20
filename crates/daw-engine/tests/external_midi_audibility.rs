#![allow(clippy::unwrap_used)]
use daw_core::{Command, MidiControlKind, MidiControlPoint, Project};
use daw_engine::{AudioEngine, EngineChannels};
const RATE: u32 = 48_000;

fn send(io: &mut EngineChannels, cmd: Command) {
    io.cmd_tx.push(cmd).unwrap();
}
fn step(e: &mut AudioEngine, io: &mut EngineChannels) -> Vec<[u8; 3]> {
    e.render_interleaved_f32(&mut [0.0; 512 * 2], 2);
    let mut sent = Vec::new();
    while let Ok(p) = io.midi_out_rx.pop() {
        if p.port_index == 0 {
            sent.push(p.bytes);
        }
    }
    sent
}
fn session(muted: bool, solo_other: bool, expression: bool) -> (AudioEngine, EngineChannels, u64) {
    let mut p = Project::default();
    let id = p.tracks[0].id;
    p.tracks[0].clips.clear();
    p.tracks[0].solo = false;
    p.tracks[0].muted = muted;
    p.transport.loop_region.enabled = false;
    let c = p.add_clip(id, "External Keys", 0, 3840).unwrap();
    p.add_note(id, c, 63, 103, 0, 960).unwrap();
    if expression {
        for (i, (kind, value)) in [
            (MidiControlKind::ControlChange(64), 127),
            (MidiControlKind::PitchBend, 4096),
            (MidiControlKind::ChannelPressure, 95),
            (MidiControlKind::PolyPressure(63), 81),
        ]
        .into_iter()
        .enumerate()
        {
            p.tracks[0].clips[0].control_events.push(MidiControlPoint {
                id: 300 + i as u64,
                tick: 0,
                kind,
                value,
                channel: None,
            });
        }
    }
    let other = p.add_track("Drums").unwrap();
    p.track_mut(other).unwrap().solo = solo_other;
    let (e, mut io) = AudioEngine::from_project(RATE, &p);
    send(
        &mut io,
        Command::SetTrackMidiOutput {
            track_id: id,
            port_index: Some(0),
            channel: 2,
        },
    );
    send(&mut io, Command::SetPlaying(true));
    (e, io, id)
}
#[test]
fn audible_track_still_sends_its_note_and_expression() {
    let (mut e, mut io, _) = session(false, false, true);
    let out = step(&mut e, &mut io);
    for expected in [
        [0x92, 63, 103],
        [0xb2, 64, 127],
        [0xe2, 0, 96],
        [0xd2, 95, 0],
        [0xa2, 63, 81],
    ] {
        assert!(out.contains(&expected), "{out:?} missing {expected:?}");
    }
}
#[test]
fn sequenced_hardware_output_obeys_track_mute_and_solo() {
    for (muted, solo_other) in [(true, false), (false, true)] {
        let (mut e, mut io, _) = session(muted, solo_other, true);
        let out = step(&mut e, &mut io);
        assert!(
            out.is_empty(),
            "muted={muted}, solo_other={solo_other}: suppressed external synth received {out:?}"
        );
    }
}
#[test]
fn muting_sends_owned_releases_without_panicking_other_players() {
    let (mut e, mut io, id) = session(false, false, true);
    let first = step(&mut e, &mut io);
    assert!(first.contains(&[0x92, 63, 103]));
    send(
        &mut io,
        Command::SetTrackMute {
            track_id: id,
            muted: true,
        },
    );
    let release = step(&mut e, &mut io);
    assert!(
        release.contains(&[0x82, 63, 0]),
        "external key still held: {release:?}"
    );
    assert!(
        release.contains(&[0xb2, 64, 0]),
        "external pedal still down: {release:?}"
    );
    assert!(
        release.contains(&[0xe2, 0, 64]),
        "external bend left off center: {release:?}"
    );
    assert!(
        !release
            .iter()
            .any(|m| m[0] & 0xf0 == 0xb0 && [120, 123].contains(&m[1])),
        "a shared port must not be silenced wholesale: {release:?}"
    );
    let mut later = Vec::new();
    for _ in 0..65 {
        later.extend(step(&mut e, &mut io));
    }
    assert!(
        !later.contains(&[0x82, 63, 0]),
        "the old suppressed note-off can cut a new key on the same channel: {later:?}"
    );
}
#[test]
fn release_all_notes_also_unlatches_an_external_pedal() {
    let (mut e, mut io, _) = session(false, false, true);
    let first = step(&mut e, &mut io);
    assert!(first.contains(&[0xb2, 64, 127]) && first.contains(&[0x92, 63, 103]));
    send(&mut io, Command::AllNotesOff);
    let release = step(&mut e, &mut io);
    // An external device may sustain notes after CC123 until pedal-up. A
    // hard All Sound Off is an alternative for immediate audio silence, but
    // the pedal must still be reset so the player's next keys release.
    assert!(
        release.contains(&[0xb2, 64, 0]),
        "Release All Notes left damper down: {release:?}"
    );
    assert!(
        release.contains(&[0x82, 63, 0])
            || release.contains(&[0xb2, 123, 0])
            || release.contains(&[0xb2, 120, 0]),
        "held key did not receive release: {release:?}"
    );
}
