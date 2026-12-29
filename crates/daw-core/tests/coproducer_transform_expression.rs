//! Regressions from actual Co-Producer arrangement sessions. These operations
//! are also shared by the piano roll.
use daw_core::{MidiControlKind, MidiControlPoint, Project};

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
    let original_pickup = p
        .clip(t, c)
        .unwrap()
        .notes
        .iter()
        .find(|n| n.id == pickup)
        .unwrap()
        .start_tick;
    let mut moved_any = false;
    for seed in 0..64 {
        let mut q = p.clone();
        q.humanize_notes(t, c, &[], 180, 0, seed);
        let clip = q.clip(t, c).unwrap();
        let n = clip.notes.iter().find(|n| n.id == pickup).unwrap();
        moved_any |= n.start_tick != original_pickup;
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
    assert!(moved_any, "pickup never moved across 64 seeds");
}

#[test]
fn individual_note_moves_and_quantize_follow_effective_channels() {
    let (mut p, t, c) = fixture();
    p.track_mut(t).unwrap().midi_output_channel = 3;
    let a = p.add_note(t, c, 61, 90, 0, 500).unwrap();
    let b = p
        .add_note_with_channel(t, c, 66, 90, 1020, 480, Some(3))
        .unwrap();
    p.add_control_point_with_channel(t, c, MidiControlKind::PolyPressure(61), 120, 100, Some(3))
        .unwrap();
    p.add_control_point(t, c, MidiControlKind::PolyPressure(66), 1120, 90)
        .unwrap();
    // A different channel cannot be retargeted.
    p.add_control_point_with_channel(t, c, MidiControlKind::PolyPressure(61), 120, 60, Some(4))
        .unwrap();
    // At this tick, a stationary explicit-channel voice shares the moved
    // note's inherited key, so pressure is ambiguous and must stay put.
    p.add_note_with_channel(t, c, 61, 90, 240, 180, Some(3))
        .unwrap();
    p.add_control_point(t, c, MidiControlKind::PolyPressure(61), 300, 104)
        .unwrap();
    assert!(p.move_note(t, c, a, 100, 63));
    assert!(p.quantize_note_to(t, c, b, 960));
    let points = &p.clip(t, c).unwrap().control_events;
    for (value, tick, key, channel) in [
        (100, 220, 63, Some(3)),
        (90, 1060, 66, None),
        (60, 120, 61, Some(4)),
        (104, 300, 61, None),
    ] {
        let event = points.iter().find(|x| x.value == value).unwrap();
        assert_eq!(
            (event.tick, event.kind, event.channel),
            (tick, MidiControlKind::PolyPressure(key), channel)
        );
    }
}

#[test]
fn trimmed_pedal_chase_respects_effective_channel_and_restores_source() {
    let (mut p, t, c) = fixture();
    p.track_mut(t).unwrap().midi_output_channel = 3;
    p.add_control_point_with_channel(t, c, MidiControlKind::ControlChange(64), 100, 127, Some(3))
        .unwrap();
    p.add_control_point(t, c, MidiControlKind::ControlChange(64), 200, 0)
        .unwrap();
    p.add_control_point_with_channel(t, c, MidiControlKind::ControlChange(64), 150, 127, Some(4))
        .unwrap();
    let original = p.clip(t, c).unwrap().control_events.clone();
    assert!(p.trim_clip_left(t, c, 300));
    let chased = &p.clip(t, c).unwrap().control_events;
    assert_eq!(chased.len(), 2);
    assert!(
        chased
            .iter()
            .any(|v| v.tick == 0 && v.channel.is_none() && v.value == 0)
    );
    assert!(
        chased
            .iter()
            .any(|v| v.tick == 0 && v.channel == Some(4) && v.value == 127)
    );
    // Serialize/reload so the generated chase point cannot accidentally
    // become ordinary recorded expression on a later outward trim.
    let mut p = Project::from_json(&p.to_json_pretty().unwrap()).unwrap();
    assert!(p.trim_clip_left(t, c, 0));
    assert_eq!(p.clip(t, c).unwrap().control_events, original);
    assert!(p.clip(t, c).unwrap().trim_chase_ids.is_empty());
    // An authored boundary release on the inherited channel also prevents
    // an already-held explicit-channel copy from being chased at that tick.
    assert!(p.trim_clip_left(t, c, 200));
    let visible = &p.clip(t, c).unwrap().control_events;
    let ch3: Vec<_> = visible
        .iter()
        .filter(|v| v.channel.unwrap_or(3) == 3)
        .collect();
    assert_eq!(ch3.len(), 1);
    assert_eq!((ch3[0].tick, ch3[0].channel, ch3[0].value), (0, None, 0));
    assert!(
        visible
            .iter()
            .any(|v| v.tick == 0 && v.channel == Some(4) && v.value == 127)
    );
}

#[test]
fn selective_transpose_respects_effective_channels_and_stationary_voices() {
    let (mut p, t, c) = fixture();
    p.track_mut(t).unwrap().midi_output_channel = 3;
    let a = p.add_note(t, c, 61, 90, 100, 1100).unwrap();
    p.add_note_with_channel(t, c, 61, 77, 500, 450, Some(3))
        .unwrap();
    let b = p
        .add_note_with_channel(t, c, 66, 86, 1700, 700, Some(3))
        .unwrap();
    let d = p
        .add_note_with_channel(t, c, 70, 91, 2900, 700, Some(3))
        .unwrap();
    p.add_note(t, c, 72, 76, 3050, 520).unwrap();
    let expected = [
        (250, 61, 120, Some(3), 63),
        (650, 61, 85, None, 61),
        (1920, 66, 105, None, 68),
        (3150, 70, 116, Some(3), 70),
        (3310, 72, 54, None, 72),
    ];
    let mut points = Vec::new();
    for (tick, old, value, channel, new) in expected {
        let id = p
            .add_control_point_with_channel(
                t,
                c,
                MidiControlKind::PolyPressure(old),
                tick,
                value,
                channel,
            )
            .unwrap();
        points.push((id, tick, value, channel, new));
    }
    assert!(p.transpose_notes(t, c, &[a, b, d], 2));
    let clip = p.clip(t, c).unwrap();
    for (id, tick, value, channel, new) in points {
        let e = clip.control_events.iter().find(|e| e.id == id).unwrap();
        assert_eq!(
            (e.tick, e.value, e.channel, e.kind),
            (tick, value, channel, MidiControlKind::PolyPressure(new))
        );
    }
}

#[test]
fn protect_unknown_resume_ignores_post_program_bank_selector() {
    let mut p = Project::default();
    p.tracks.clear();
    let t = p.add_track("Keys").unwrap();
    let c0 = p.add_clip(t, "Dest", 0, 960).unwrap();
    p.add_note(t, c0, 64, 90, 0, 480).unwrap();
    p.add_control_point(t, c0, MidiControlKind::ProgramChange, 0, 8)
        .unwrap();
    p.add_control_point(t, c0, MidiControlKind::ControlChange(0), 0, 9)
        .unwrap();
    let c1 = p.add_clip(t, "Bank", 960, 960).unwrap();
    p.add_control_point(t, c1, MidiControlKind::ControlChange(0), 0, 1)
        .unwrap();
    p.add_control_point(t, c1, MidiControlKind::ProgramChange, 0, 0)
        .unwrap();
    let c2 = p.add_clip(t, "Src", 1920, 960).unwrap();
    p.add_note(t, c2, 62, 90, 0, 480).unwrap();
    assert!(p.copy_time_to(1920, 2880, 0));
    // Must not inject a bank=1 / PC=0 setup ahead of the original PC=8 at tick 960.
    let before_dest: Vec<_> = p
        .track(t)
        .unwrap()
        .clips
        .iter()
        .filter(|c| c.start_tick < 960)
        .flat_map(|c| &c.control_events)
        .filter(|ev| ev.kind.is_bank_program())
        .collect();
    assert!(
        before_dest.is_empty(),
        "entry setup leaked before unknown-bank PC: {before_dest:?}"
    );
}

#[test]
fn neutral_warp_pin_trim_keeps_follow_tempo_off_while_stretched_pin_preserves_map() {
    let mut p = Project::default();
    p.tracks.clear();
    p.transport.bpm = 120.0;
    let t = p.add_track("Audio").unwrap();
    let neutral = p.add_audio_clip(t, "Neutral", "take.wav", 0, 1920).unwrap();
    p.audio_clip_mut(t, neutral).unwrap().follow_tempo = false;
    p.audio_clip_mut(t, neutral)
        .unwrap()
        .warp_markers
        .push(daw_core::WarpMarker {
            offset_ticks: 960,
            source_secs: 0.5,
        });
    assert!(p.resize_audio_clip(t, neutral, 960));
    let clip = p.audio_clip(t, neutral).unwrap();
    assert!(!clip.follow_tempo);
    assert!(clip.source_window_secs.is_none());

    let stretched = p
        .add_audio_clip(t, "Stretched", "take.wav", 3840, 1920)
        .unwrap();
    p.audio_clip_mut(t, stretched).unwrap().follow_tempo = false;
    p.audio_clip_mut(t, stretched)
        .unwrap()
        .warp_markers
        .push(daw_core::WarpMarker {
            offset_ticks: 960,
            source_secs: 0.8,
        });
    assert!(p.resize_audio_clip(t, stretched, 960));
    let sclip = p.audio_clip(t, stretched).unwrap();
    assert!(sclip.follow_tempo);
    assert!((sclip.source_window_secs.unwrap() - 0.8).abs() < 1e-6);
}

#[test]
fn quantize_notes_to_moves_adjacent_same_key_pressure_atomically_and_dedups() {
    let (mut p, t, c) = fixture();
    let n1 = p.add_note(t, c, 60, 90, 215, 200).unwrap();
    let n2 = p.add_note(t, c, 60, 90, 408, 200).unwrap();
    let pid = p
        .add_control_point(t, c, MidiControlKind::PolyPressure(60), 420, 100)
        .unwrap();
    // Duplicate ID for n1 (last wins) alongside adjacent n2 moving forward.
    let moved = p.quantize_notes_to(t, c, &[(n1, 180), (n1, 240), (n2, 480)]);
    assert_eq!(moved, 2);
    let clip = p.clip(t, c).unwrap();
    assert_eq!(
        clip.notes.iter().find(|n| n.id == n1).unwrap().start_tick,
        240
    );
    assert_eq!(
        clip.notes.iter().find(|n| n.id == n2).unwrap().start_tick,
        480
    );
    let pressure = clip.control_events.iter().find(|e| e.id == pid).unwrap();
    assert_eq!(
        pressure.tick, 492,
        "pressure belonged 12 ticks into second note"
    );
}

#[test]
fn copy_time_to_preserves_inherited_pitch_bend_on_invalidated_freeze() {
    let mut p = Project::default();
    p.tracks.clear();
    let t = p.add_track("Lead").unwrap();
    let c1 = p.add_clip(t, "B1", 0, 1920).unwrap();
    p.add_control_point(t, c1, MidiControlKind::PitchBend, 0, 2400)
        .unwrap();
    let c2 = p.add_clip(t, "B2", 1920, 1920).unwrap();
    p.add_note(t, c2, 60, 100, 0, 960).unwrap();
    let c3 = p.add_clip(t, "B3", 3840, 1920).unwrap();
    p.add_control_point(t, c3, MidiControlKind::PitchBend, 0, 0)
        .unwrap();
    p.add_note(t, c3, 62, 100, 0, 960).unwrap();
    let c4 = p.add_clip(t, "B4", 5760, 1920).unwrap();
    p.add_note(t, c4, 64, 100, 0, 960).unwrap();
    let fid = p
        .add_audio_clip(t, "Freeze", "freeze.wav", 0, 7680)
        .unwrap();
    let frozen = p.track_mut(t).unwrap().audio_clips.remove(0);
    assert_eq!(frozen.id, fid);
    p.track_mut(t).unwrap().frozen = Some(frozen);
    assert!(p.copy_time_to(1920, 3840, 5760));
    assert!(!p.track(t).unwrap().is_frozen());
    let bends: Vec<_> = p
        .track(t)
        .unwrap()
        .clips
        .iter()
        .flat_map(|c| {
            c.control_events
                .iter()
                .filter(|ev| ev.kind == MidiControlKind::PitchBend)
                .map(|ev| (c.start_tick + ev.tick, ev.value))
        })
        .collect();
    assert!(
        bends.contains(&(5760, 2400)),
        "missing entry bend: {bends:?}"
    );
    assert!(bends.contains(&(7680, 0)), "missing resume bend: {bends:?}");
}

#[test]
fn dispatch_key_keeps_mixed_channel_rpn_order_and_reverse_preserves_effective_channel() {
    let rpn = MidiControlPoint {
        id: 1,
        tick: 120,
        kind: MidiControlKind::ControlChange(101),
        value: 0,
        channel: Some(3),
    };
    let data = MidiControlPoint {
        id: 2,
        tick: 120,
        kind: MidiControlKind::ControlChange(6),
        value: 12,
        channel: None,
    };
    let mut pts = [rpn, data];
    pts.sort_by_key(|p| p.dispatch_key());
    assert_eq!(pts[0].id, 1, "RPN selector must stay before Data Entry");

    let (mut p, t, c) = fixture();
    p.track_mut(t).unwrap().midi_output_channel = 3;
    p.add_note(t, c, 60, 100, 480, 960).unwrap();
    p.add_control_point(t, c, MidiControlKind::ControlChange(64), 0, 127)
        .unwrap();
    p.add_control_point_with_channel(t, c, MidiControlKind::ControlChange(64), 960, 0, Some(3))
        .unwrap();
    p.reverse_notes(t, c, &[]);
    let clip = p.clip(t, c).unwrap();
    assert!(
        clip.control_events
            .iter()
            .any(|e| e.kind == MidiControlKind::ControlChange(64) && e.value == 127),
        "mixed effective-channel sustain state lost on reverse: {:?}",
        clip.control_events
    );
}

#[cfg(unix)]
#[test]
fn project_media_path_rejects_unix_backslash_parent_traversal() {
    let root = tempfile::tempdir().unwrap();
    let project_dir = root.path().join("song");
    std::fs::create_dir(&project_dir).unwrap();
    let outside = root.path().join("secret.wav");
    std::fs::write(&outside, b"x").unwrap();
    let resolved = daw_core::file_io::project_media_path(&project_dir, r"..\secret.wav");
    assert_eq!(resolved, project_dir.join(r"..\secret.wav"));
}

#[test]
fn reverse_cleanup_preserves_boundary_step_and_handles_overhang() {
    // Boundary collision at from.start + 1 (maps to playable_end - 1).
    let (mut p, t, c) = fixture();
    p.add_note(t, c, 60, 100, 0, 3840).unwrap();
    p.add_control_point(t, c, MidiControlKind::ControlChange(64), 0, 127)
        .unwrap();
    p.add_control_point(t, c, MidiControlKind::ControlChange(64), 1, 100)
        .unwrap();
    p.add_control_point(t, c, MidiControlKind::ControlChange(64), 960, 0)
        .unwrap();
    p.reverse_notes(t, c, &[]);
    let at_edge: Vec<_> = p
        .clip(t, c)
        .unwrap()
        .control_events
        .iter()
        .filter(|e| e.kind == MidiControlKind::ControlChange(64) && e.tick == 3839)
        .map(|e| e.value)
        .collect();
    assert_eq!(at_edge, vec![127, 0], "step at 3839 must precede release");

    // Overhanging reversed span extending beyond playable_end.
    let (mut p2, t2, c2) = fixture();
    p2.add_note(t2, c2, 60, 100, 1920, 2880).unwrap();
    p2.add_control_point(t2, c2, MidiControlKind::ControlChange(64), 1920, 127)
        .unwrap();
    p2.add_control_point(t2, c2, MidiControlKind::ControlChange(64), 4799, 0)
        .unwrap();
    p2.reverse_notes(t2, c2, &[]);
    let released =
        p2.clip(t2, c2).unwrap().control_events.iter().any(|e| {
            e.kind == MidiControlKind::ControlChange(64) && e.tick == 3839 && e.value == 0
        });
    assert!(
        released,
        "overhanging reversed span must emit playable release at 3839: {:?}",
        p2.clip(t2, c2).unwrap().control_events
    );
}
