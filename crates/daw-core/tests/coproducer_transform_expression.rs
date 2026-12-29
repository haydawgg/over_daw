//! Regressions from actual Co-Producer arrangement sessions. These operations
//! are also shared by the piano roll.
use daw_core::{MidiControlKind, Project};

fn fixture() -> (Project, u64, u64) {
    let mut project = Project::default();
    let track = project.add_track("Expression").expect("fixture track");
    let clip = project
        .add_clip(track, "Answer", 0, 3840)
        .expect("fixture clip");
    (project, track, clip)
}

#[test]
fn pitch_inversion_preserves_performed_pressure_without_retargeting_other_voicing() {
    let (mut p, t, c) = fixture();
    let a = p.add_note(t, c, 62, 88, 0, 600).unwrap();
    let b = p.add_note(t, c, 69, 88, 960, 600).unwrap();
    // An unselected voice shares the key and channel at the second pressure
    // point, but not at the first. An event exactly at release has no owner.
    p.add_note(t, c, 62, 70, 240, 200).unwrap();
    for tick in [120, 260, 600] {
        p.add_control_point(t, c, MidiControlKind::PolyPressure(62), tick, 80)
            .unwrap();
    }
    p.add_control_point(t, c, MidiControlKind::PolyPressure(69), 1000, 112)
        .unwrap();
    p.add_control_point_with_channel(t, c, MidiControlKind::PolyPressure(62), 120, 72, Some(5))
        .unwrap();
    p.add_control_point(t, c, MidiControlKind::ChannelPressure, 300, 65)
        .unwrap();
    let before = p.clip(t, c).unwrap().control_events.clone();
    assert_eq!(p.invert_notes(t, c, &[a, b]), 2);
    let after = &p.clip(t, c).unwrap().control_events;
    assert_eq!(after.len(), before.len());
    for old in before {
        let point = after.iter().find(|point| point.id == old.id).unwrap();
        let expected = match (old.tick, old.channel) {
            (120, None) => MidiControlKind::PolyPressure(69),
            (1000, None) => MidiControlKind::PolyPressure(62),
            _ => old.kind,
        };
        assert_eq!(
            (point.tick, point.value, point.channel, point.kind),
            (old.tick, old.value, old.channel, expected)
        );
    }
}

#[test]
fn timing_humanize_keeps_a_short_last_pickup_playable_in_a_plain_clip() {
    let (mut p, t, c) = fixture();
    let pickup = p.add_note(t, c, 77, 103, 3720, 120).unwrap();
    let earlier = p.add_note(t, c, 71, 88, 1920, 120).unwrap();
    let mut moved_early = false;
    let mut moved_late_inside = false;
    for seed in 0..64 {
        let mut q = p.clone();
        q.humanize_notes(t, c, &[], 180, 0, seed);
        let clip = q.clip(t, c).unwrap();
        let n = clip.notes.iter().find(|n| n.id == pickup).unwrap();
        assert!(
            n.end_tick() <= clip.length_ticks,
            "seed {seed}: cropped the pickup to {} of 120 ticks",
            clip.length_ticks - n.start_tick
        );
        assert_eq!((n.duration_ticks, n.velocity), (120, 103));
        moved_early |= n.start_tick < 3720;
        moved_late_inside |= clip
            .notes
            .iter()
            .any(|n| n.id == earlier && n.start_tick > 1920);
    }
    assert!(moved_early && moved_late_inside);
}

#[test]
fn inversion_swaps_chord_pressure_atomically_and_resolves_inherited_channels() {
    let (mut p, t, c) = fixture();
    p.track_mut(t).unwrap().midi_output_channel = 3;
    let a = p.add_note(t, c, 60, 90, 0, 960).unwrap();
    let b = p
        .add_note_with_channel(t, c, 67, 90, 0, 960, Some(3))
        .unwrap();
    let soft = p
        .add_control_point_with_channel(t, c, MidiControlKind::PolyPressure(60), 120, 37, Some(3))
        .unwrap();
    let hard = p
        .add_control_point(t, c, MidiControlKind::PolyPressure(67), 120, 123)
        .unwrap();
    p.invert_notes(t, c, &[a, b]);
    let clip = p.clip(t, c).unwrap();
    assert!(clip.control_events.iter().any(|e| e.id == soft
        && e.channel == Some(3)
        && e.kind == MidiControlKind::PolyPressure(67)
        && e.value == 37));
    assert!(clip.control_events.iter().any(|e| e.id == hard
        && e.channel.is_none()
        && e.kind == MidiControlKind::PolyPressure(60)
        && e.value == 123));
    assert_eq!(clip.control_events[0].id, hard);
    assert_eq!(clip.control_events[1].id, soft);
}

#[test]
fn humanize_does_not_shorten_an_already_clipped_tail_or_reveal_a_hidden_attack() {
    let (mut p, t, c) = fixture();
    let ringing = p.add_note(t, c, 70, 93, 3780, 500).unwrap();
    let hidden = p.add_note(t, c, 71, 90, 4000, 145).unwrap();
    for seed in 0..64 {
        let mut q = p.clone();
        q.humanize_notes(t, c, &[], 180, 0, seed);
        let clip = q.clip(t, c).unwrap();
        let n = clip.notes.iter().find(|n| n.id == ringing).unwrap();
        assert!(clip.length_ticks - n.start_tick >= 60);
        assert_eq!((n.duration_ticks, n.velocity), (500, 93));
        let h = clip.notes.iter().find(|n| n.id == hidden).unwrap();
        assert_eq!(
            (h.start_tick, h.duration_ticks, h.velocity),
            (4000, 145, 90)
        );
    }
}

#[test]
fn humanize_keeps_the_audible_gate_in_a_partially_repeated_loop() {
    let (mut p, t, c) = fixture();
    let pickup = p.add_note(t, c, 77, 103, 1800, 120).unwrap();
    let hidden = p.add_note(t, c, 67, 85, 2350, 240).unwrap();
    p.set_clip_looped(t, c, true);
    p.resize_clip(t, c, 3840 + 1890);
    for seed in 0..64 {
        let mut q = p.clone();
        q.humanize_notes(t, c, &[], 180, 0, seed);
        let clip = q.clip(t, c).unwrap();
        let n = clip.notes.iter().find(|n| n.id == pickup).unwrap();
        assert_eq!(n.duration_ticks, 120);
        assert!(
            1890u64.saturating_sub(n.start_tick) >= 90,
            "seed {seed} erased part of the last pickup"
        );
        assert!(
            clip.notes
                .iter()
                .find(|n| n.id == hidden)
                .unwrap()
                .start_tick
                >= 1890
        );
    }
}
