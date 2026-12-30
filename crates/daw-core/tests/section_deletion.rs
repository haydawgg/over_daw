#![allow(clippy::unwrap_used)]

use daw_core::{MidiControlKind, Project};

#[test]
fn deleting_a_section_preserves_the_last_pedal_release() {
    let mut p = Project::default();
    p.tracks.clear();
    let t = p.add_track("Keys").unwrap();
    let c = p.add_clip(t, "Keys", 0, 11520).unwrap();
    p.add_note(t, c, 60, 100, 0, 960).unwrap();
    let pedal = MidiControlKind::ControlChange(64);
    p.add_control_point(t, c, pedal, 480, 127).unwrap();
    p.add_control_point(t, c, pedal, 4000, 0).unwrap();
    let other = p.add_track("Other").unwrap();
    let d = p.add_clip(other, "Continues", 7680, 3840).unwrap();
    p.add_note(other, d, 65, 90, 0, 960).unwrap();
    p.add_section(0, "A");
    let b = p.add_section(3840, "B");
    p.add_section(7680, "C");
    assert!(p.delete_section(b));
    let events: Vec<_> = p
        .compile_sequence()
        .control_events
        .iter()
        .filter(|e| e.track_id == t && e.kind == pedal)
        .map(|e| (e.tick, e.value))
        .collect();
    assert_eq!(events, vec![(480, 127), (3840, 0)]);
}

#[test]
fn deleting_an_offbeat_section_preserves_the_next_downbeat() {
    let mut p = Project::default();
    p.add_section(0, "A");
    let b = p.add_section(1000, "B");
    p.add_section(5000, "C");
    p.add_section(7680, "D");
    assert_eq!(p.signature_map().bar_tick(2), 7680);
    assert!(p.delete_section(b));
    assert_eq!(p.sections()[2].start_tick, 3680);
    assert_eq!(p.signature_map().bar_tick(1), 3680);
}

#[test]
fn authored_pedal_event_wins_at_the_join() {
    let mut project = Project::default();
    project.tracks.clear();
    let track = project.add_track("Keys").unwrap();
    let clip = project.add_clip(track, "Pedal", 0, 11520).unwrap();
    project.add_note(track, clip, 60, 100, 0, 960).unwrap();
    let pedal = MidiControlKind::ControlChange(64);
    for (tick, value) in [(480, 127), (4000, 0), (7680, 32)] {
        project
            .add_control_point(track, clip, pedal, tick, value)
            .unwrap();
    }
    project.add_section(0, "A");
    let cut = project.add_section(3840, "B");
    project.add_section(7680, "C");
    assert!(project.delete_section(cut));
    let events: Vec<_> = project
        .compile_sequence()
        .control_events
        .iter()
        .filter(|p| p.kind == pedal && p.tick == 3840)
        .map(|p| p.value)
        .collect();
    assert_eq!(events, [32]);
}
