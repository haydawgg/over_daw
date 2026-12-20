#![allow(clippy::unwrap_used)]
use daw_core::{MidiControlKind, Project, export_project_to_midi_bytes};
use midly::{MidiMessage, Smf, TrackEventKind};

#[test]
fn same_tick_key_pressure_targets_the_new_voice_in_an_exported_midi_file() {
    let mut p = Project::default();
    p.tracks.clear();
    let tid = p.add_track("Aftertouch lead").unwrap();
    let cid = p.add_clip(tid, "Repeated G", 0, 1920).unwrap();
    p.add_note(tid, cid, 67, 102, 0, 480).unwrap();
    p.add_note(tid, cid, 67, 102, 480, 480).unwrap();
    p.add_control_point(tid, cid, MidiControlKind::PitchBend, 480, 4096)
        .unwrap();
    p.add_control_point(tid, cid, MidiControlKind::PolyPressure(67), 480, 110)
        .unwrap();
    let bytes = export_project_to_midi_bytes(&p).unwrap();
    let data = Smf::parse(&bytes).unwrap();
    let mut tick = 0;
    let messages = data.tracks[1]
        .iter()
        .filter_map(|e| {
            tick += e.delta.as_int();
            if tick != 480 {
                return None;
            }
            let TrackEventKind::Midi { message, .. } = e.kind else {
                return None;
            };
            Some(match message {
                MidiMessage::PitchBend { .. } => "bend",
                MidiMessage::Aftertouch { key, vel }
                    if key.as_int() == 67 && vel.as_int() == 110 =>
                {
                    "key pressure"
                }
                MidiMessage::NoteOn { vel, .. } if vel.as_int() != 0 => "new note on",
                MidiMessage::NoteOff { .. } | MidiMessage::NoteOn { .. } => "old note off",
                _ => "other",
            })
        })
        .collect::<Vec<_>>();
    assert_eq!(
        messages,
        ["bend", "old note off", "new note on", "key pressure"],
        "voice-scoped pressure must follow the NoteOn that creates its voice in the on-disk stream"
    );
}

/// Same-tick A/data-A, B/data-B, then RPN-null is a sequence, not a
/// dictionary of last values. Preserve it across a project and MIDI export.
#[test]
fn same_tick_parameter_protocol_retains_order_through_reopen_and_midi_export() {
    use daw_core::MidiControlPoint;
    let mut p = Project::default();
    p.tracks.clear();
    let t = p.add_track("Controller performance").unwrap();
    let c = p.add_clip(t, "Parameters", 0, 960).unwrap();
    let ordered = [
        (101, 0),
        (100, 0),
        (6, 12),
        (38, 50),
        (99, 1),
        (98, 2),
        (6, 9),
        (101, 127),
        (100, 127),
    ];
    let points = ordered.map(|(cc, value)| MidiControlPoint {
        id: p.allocate_id(),
        tick: 100,
        channel: Some(2),
        kind: MidiControlKind::ControlChange(cc),
        value,
    });
    p.clip_mut(t, c).unwrap().control_events.extend(points);
    let p = Project::from_json(&p.to_json_pretty().unwrap()).unwrap();
    let bytes = export_project_to_midi_bytes(&p).unwrap();
    let smf = Smf::parse(&bytes).unwrap();
    let mut at = 0;
    let cc: Vec<_> = smf.tracks[1]
        .iter()
        .filter_map(|e| {
            at += e.delta.as_int();
            if let TrackEventKind::Midi {
                channel,
                message: MidiMessage::Controller { controller, value },
            } = e.kind
                && at == 100
                && channel.as_int() == 2
            {
                Some((controller.as_int(), i16::from(value.as_int())))
            } else {
                None
            }
        })
        .collect();
    assert_eq!(cc, ordered);
}
