use super::*;

#[test]
fn exact_bank_value_edit_keeps_other_same_tick_commands() {
    use MidiControlKind::{ControlChange as Cc, ProgramChange as Pc};
    let mut p = Project::demo_4bar();
    let t = p.tracks[0].id;
    let c = p.add_clip(t, "Banked commands", 0, 3840).unwrap();
    p.add_control_point(t, c, Cc(0), 0, 0).unwrap();
    p.add_control_point(t, c, Pc, 0, 0).unwrap();
    let id = p.allocate_id();
    p.clip_mut(t, c)
        .unwrap()
        .control_events
        .push(MidiControlPoint {
            id,
            tick: 0,
            kind: Cc(0),
            value: 1,
            channel: None,
        });
    assert!(p.move_control_point(t, c, id, 0, 2));
    assert_eq!(
        p.clip(t, c)
            .unwrap()
            .control_events
            .iter()
            .map(|p| (p.kind, p.value))
            .collect::<Vec<_>>(),
        [(Cc(0), 0), (Pc, 0), (Cc(0), 2)]
    );
}

#[test]
fn trim_preserves_latched_bank_pending_selectors_and_exact_extension() {
    use MidiControlKind::{ControlChange as Cc, ProgramChange as Pc};
    let mut p = Project::demo_4bar();
    let t = p.tracks[0].id;
    let c = p.add_clip(t, "Banked phrase", 0, 3840).unwrap();
    for (tick, kind, value, channel) in [
        (0, Cc(0), 0, Some(0)),
        (0, Cc(32), 2, None),
        (0, Pc, 0, Some(0)),
        (240, Cc(0), 1, None),
        (360, Cc(32), 3, Some(0)),
        (960, Pc, 0, Some(0)),
    ] {
        p.add_control_point_with_channel(t, c, kind, tick, value, channel)
            .unwrap();
    }
    p.add_note(t, c, 60, 90, 600, 240).unwrap();
    let original = p.clip(t, c).unwrap().control_events.clone();
    assert!(p.trim_clip_left(t, c, 480));
    let boundary = |p: &Project, tick| {
        p.compile_sequence()
            .control_events
            .iter()
            .filter(|x| x.track_id == t && x.tick == tick)
            .map(|x| (x.kind, x.value))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        boundary(&p, 480),
        [(Cc(0), 0), (Cc(32), 2), (Pc, 0), (Cc(0), 1), (Cc(32), 3)]
    );
    let mut p = Project::from_json(&p.to_json_pretty().unwrap()).unwrap();
    assert_eq!(
        boundary(&p, 480),
        [(Cc(0), 0), (Cc(32), 2), (Pc, 0), (Cc(0), 1), (Cc(32), 3)]
    );
    assert!(p.trim_clip_left(t, c, 0));
    assert_eq!(p.clip(t, c).unwrap().control_events, original);
    assert!(p.clip(t, c).unwrap().trim_chase_ids.is_empty());
    assert!(p.trim_clip_left(t, c, 960));
    // An authored program at the cut latches the pending bank, not the older one.
    assert_eq!(boundary(&p, 960), [(Cc(0), 1), (Cc(32), 3), (Pc, 0)]);
    assert!(p.trim_clip_left(t, c, 0));
    assert_eq!(p.clip(t, c).unwrap().control_events, original);
}

#[test]
fn extending_a_trim_keeps_an_authored_repeated_value_after_reload() {
    let mut p = Project::demo_4bar();
    let t = p.tracks[0].id;
    let c = p.add_clip(t, "Repeated expression", 0, 3840).unwrap();
    for tick in [0, 480] {
        p.add_control_point(t, c, MidiControlKind::PitchBend, tick, 1000)
            .unwrap();
    }
    p.add_control_point(t, c, MidiControlKind::ProgramChange, 0, 7)
        .unwrap();
    let original = p.clip(t, c).unwrap().control_events.clone();
    assert!(p.trim_clip_left(t, c, 480));
    assert_eq!(p.clip(t, c).unwrap().trim_chase_ids.len(), 1);
    let mut p = Project::from_json(&p.to_json_pretty().unwrap()).unwrap();
    assert!(p.trim_clip_left(t, c, 0));
    let restored = p.clip(t, c).unwrap();
    assert_eq!(restored.control_events, original);
    assert!(restored.trim_chase_ids.is_empty());
}

#[test]
fn trimmed_controller_chase_and_moved_key_pressure_follow_the_note() {
    let mut p = Project::demo_4bar();
    let t = p.tracks[0].id;
    let c = p.add_clip(t, "Gesture", 0, 3840).unwrap();
    let id = p.add_note(t, c, 61, 93, 700, 420).unwrap();
    p.add_control_point(t, c, MidiControlKind::PitchBend, 100, 1200)
        .unwrap();
    p.add_control_point(t, c, MidiControlKind::PolyPressure(61), 750, 70)
        .unwrap();
    assert!(p.move_note(t, c, id, 880, 62));
    assert!(p.quantize_note_to(t, c, id, 960));
    let expected = p.clip(t, c).unwrap().control_events.clone();
    assert_eq!(
        (expected[1].tick, expected[1].kind),
        (1010, MidiControlKind::PolyPressure(62))
    );
    assert!(p.trim_clip_left(t, c, 480));
    let chased = &p.clip(t, c).unwrap().control_events[0];
    assert_eq!((chased.tick, chased.value), (0, 1200));
    assert_ne!(chased.id, expected[0].id);
    assert!(p.trim_clip_left(t, c, 0));
    assert_eq!(p.clip(t, c).unwrap().control_events, expected);
}

#[test]
fn copying_onto_a_conductor_change_preserves_the_waltz_and_following_music() {
    let mut p = Project::demo_4bar();
    let waltz = TimeSignature {
        numerator: 3,
        denominator: 4,
    };
    p.tempo_points.push(TempoPoint {
        tick: 3840,
        bpm: 90.,
    });
    p.signature_points.push(crate::SignaturePoint {
        tick: 3840,
        signature: waltz,
    });
    assert!(p.copy_time_to(6720, 9600, 3840));
    let tempo = p.tempo_map();
    for at in [3840, 6720, 9600] {
        assert_eq!(p.signature_map().at(at), waltz);
        assert_eq!(tempo.bpm_at_tick(at), 90.);
    }
    assert!((tempo.tick_to_seconds(6720) - 4.).abs() < 1e-9);
    assert_eq!(tempo.bpm_at_tick(3839), 120.);
}

#[test]
fn natural_speed_loop_trim_and_split_use_the_current_iterations_tempo() {
    let mut p = Project::demo_4bar();
    p.tempo_points.push(TempoPoint {
        tick: 7680,
        bpm: 60.,
    });
    let t = p.tracks[0].id;
    let c = p
        .add_audio_clip(t, "Loop", "original.wav", 0, 15360)
        .unwrap();
    let clip = p.audio_clip_mut(t, c).unwrap();
    clip.follow_tempo = false;
    clip.looped = true;
    clip.loop_length_ticks = Some(3840);
    clip.source_window_secs = Some(2.);
    for trim in [true, false] {
        let mut edited = p.clone();
        if trim {
            edited.trim_audio_clip_start(t, c, 9600).unwrap();
        } else {
            edited.split_audio_clip(t, c, 9600).unwrap();
        }
        let right = edited
            .track(t)
            .unwrap()
            .audio_clips
            .iter()
            .find(|c| c.start_tick == 9600)
            .unwrap();
        assert!((right.offset_secs - 2.).abs() < 1e-9);
        assert!((right.source_duration_secs(&edited.tempo_map()) - 2.).abs() < 1e-9);
    }
}

#[test]
fn copying_curved_automation_preserves_destination_and_source_values() {
    let mut p = Project::demo_4bar();
    let lane = &mut p.master_volume_automation;
    lane.enabled = true;
    lane.insert_point(0, 0.1);
    lane.insert_point(16000, 0.9);
    lane.points[0].curve = 0.7;
    let old = lane.clone();
    assert!(p.copy_time_to(1920, 5760, 9600));
    for tick in 0..19840 {
        let from = match tick {
            0..9600 => tick,
            9600..13440 => tick - 9600 + 1920,
            _ => tick - 3840,
        };
        let actual = p.master_volume_automation.value_at(tick).unwrap();
        assert!(
            (actual - old.value_at(from).unwrap()).abs() < 0.00003,
            "tick {tick}"
        );
    }
}

#[test]
fn audio_duration_stays_fixed_across_tempo_edits_and_moves() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let beat = u64::from(PPQ);
    let id = project
        .add_audio_clip(track, "Sample", "sample.wav", beat / 2, beat * 2)
        .unwrap();
    let old = project.tempo_map();
    project.tempo_points.push(TempoPoint {
        tick: beat,
        bpm: 60.0,
    });
    project.retime_audio_for_tempo(&old);
    let clip = project.audio_clip(track, id).unwrap();
    assert_eq!(clip.end_tick(), beat + beat * 3 / 4);
    assert_eq!(clip.source_window_secs, Some(1.0));

    assert!(project.move_audio_clip(track, id, 2 * beat));
    let moved = project.audio_clip(track, id).unwrap();
    assert_eq!(moved.length_ticks, beat);
    assert_eq!(moved.offset_secs, 0.0);

    let old = project.tempo_map();
    project.tempo_points.clear();
    project.retime_audio_for_tempo(&old);
    assert_eq!(
        project.audio_clip(track, id).unwrap().length_ticks,
        2 * beat
    );
}

#[test]
fn moved_audio_length_matches_placement_across_a_tempo_boundary() {
    let mut p = Project::demo_4bar();
    let track = p.tracks[0].id;
    let id = p.add_audio_clip(track, "Mic", "mic.wav", 0, 1200).unwrap();
    let clip = p.audio_clip_mut(track, id).unwrap();
    let map = TempoMap::new(
        120.,
        &[TempoPoint {
            tick: 2400,
            bpm: 60.,
        }],
    );
    // Some starts cross the marker mid-window. Include fractional numbers
    // of cycles, clips with no stored window and the Follow Tempo bypass.
    for cycle in [None, Some(480)] {
        clip.looped = cycle.is_some();
        clip.loop_length_ticks = cycle;
        for source_secs in [None, Some(0.35)] {
            clip.source_window_secs = source_secs;
            for follows in [false, true] {
                clip.follow_tempo = follows;
                for start in [0, 1199, 1200, 1999, 2400, 4097] {
                    let mut placed = clip.clone();
                    placed.retime(&map, &map, start);
                    assert_eq!(clip.moved_length_ticks(&map, start), placed.length_ticks);
                }
            }
        }
    }
}

fn trim_fixture() -> Clip {
    let note = |id, pitch, start_tick, duration_ticks| MidiNote {
        id,
        pitch,
        velocity: 100,
        start_tick,
        duration_ticks,
        channel: None,
    };
    Clip {
        pattern: None,
        id: 1,
        name: "Trim".to_owned(),
        start_tick: 1_920,
        length_ticks: 3_840,
        notes: vec![note(10, 60, 0, 1_920), note(11, 64, 1_920, 960)],
        trimmed_notes: Vec::new(),
        trimmed_control_events: Vec::new(),
        trim_chase_ids: Vec::new(),
        trimmed_takes: Vec::new(),
        offset_ticks: 0,
        control_events: Vec::new(),
        looped: false,
        loop_length_ticks: None,
        takes: Vec::new(),
        active_take: 0,
        sources: Vec::new(),
        muted: false,
        color: None,
    }
}

fn sounding(clip: &Clip) -> Vec<(u8, u64, u64)> {
    let mut notes: Vec<_> = clip
        .notes
        .iter()
        .map(|n| (n.pitch, clip.start_tick + n.start_tick, n.duration_ticks))
        .collect();
    notes.sort_unstable();
    notes
}

#[test]
fn join_clips_preserves_what_was_audible() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    project.tracks[0].clips.clear();
    let a = project.add_clip(track, "A", 960, 960).unwrap();
    let b = project.add_clip(track, "B", 3_840, 960).unwrap();
    let other = project.add_clip(track, "Untouched", 7_680, 960).unwrap();
    project.add_note(track, a, 60, 100, 0, 1_920).unwrap(); // overruns A's end
    project.add_note(track, b, 64, 90, 480, 240).unwrap();
    let hidden = project.add_note(track, b, 67, 90, 0, 240).unwrap();
    project
        .clip_mut(track, b)
        .unwrap()
        .notes
        .iter_mut()
        .find(|n| n.id == hidden)
        .unwrap()
        .start_tick = 2_000;
    let before = project.compile_sequence();

    assert_eq!(project.join_clips(track, &[b, a]), Some(a));
    let clips = &project.tracks[0].clips;
    assert_eq!(clips.len(), 2);
    let joined = project.clip(track, a).unwrap();
    assert_eq!(
        (joined.name.as_str(), joined.start_tick, joined.length_ticks),
        ("A", 960, 3_840)
    );
    let notes: Vec<_> = joined
        .notes
        .iter()
        .map(|n| (n.pitch, n.start_tick, n.duration_ticks))
        .collect();
    assert_eq!(notes, vec![(60, 0, 960), (64, 3_360, 240)]);
    assert!(project.clip(track, other).is_some());
    assert_eq!(
        project.compile_sequence(),
        before,
        "joining must not change playback"
    );

    assert_eq!(project.join_clips(track, &[a]), None);
}

#[test]
fn legato_joins_notes_and_keeps_chords_together() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    project.tracks[0].clips.clear();
    let clip = project.add_clip(track, "Legato", 0, 3_840).unwrap();
    let a = project.add_note(track, clip, 60, 100, 0, 120).unwrap();
    let a2 = project.add_note(track, clip, 64, 100, 0, 960).unwrap(); // chord, too long
    let b = project.add_note(track, clip, 67, 100, 480, 60).unwrap();
    let c = project.add_note(track, clip, 72, 100, 1_920, 240).unwrap();

    assert_eq!(project.legato_notes(track, clip, &[]), 3);
    let duration = |p: &Project, id| {
        p.clip(track, clip)
            .unwrap()
            .notes
            .iter()
            .find(|n| n.id == id)
            .unwrap()
            .duration_ticks
    };
    assert_eq!(duration(&project, a), 480);
    assert_eq!(duration(&project, a2), 480);
    assert_eq!(duration(&project, b), 1_440);
    assert_eq!(duration(&project, c), 240, "the last note keeps its length");
    assert_eq!(project.legato_notes(track, clip, &[]), 0, "already legato");

    // With a selection, the next note is the next *selected* one.
    assert_eq!(project.legato_notes(track, clip, &[a, c]), 1);
    assert_eq!(duration(&project, a), 1_920);
}

#[test]
fn humanize_is_bounded_repeatable_and_seed_dependent() {
    let mut base = Project::demo_4bar();
    let track = base.tracks[0].id;
    let clip = base.tracks[0].clips[0].id;
    let original = base.clip(track, clip).unwrap().notes.clone();

    let run = |seed| {
        let mut p = base.clone();
        let changed = p.humanize_notes(track, clip, &[], 20, 10, seed);
        (changed, p.clip(track, clip).unwrap().notes.clone())
    };
    let (changed, notes) = run(1);
    assert!(changed > original.len() / 2);
    for (before, after) in original.iter().zip(&notes) {
        assert_eq!(before.id, after.id);
        assert_eq!(before.duration_ticks, after.duration_ticks);
        assert!(before.start_tick.abs_diff(after.start_tick) <= 20);
        assert!(before.velocity.abs_diff(after.velocity) <= 10);
        assert!((1..=127).contains(&after.velocity));
    }
    assert_eq!(run(1).1, notes, "same seed, same result");
    assert_ne!(run(2).1, notes, "a new seed varies differently");

    // Only selected notes move.
    let picked = original[0].id;
    let mut p = base.clone();
    p.humanize_notes(track, clip, &[picked], 20, 10, 3);
    let after = &p.clip(track, clip).unwrap().notes;
    assert_eq!(after[1..], original[1..]);
    assert!(base.humanize_notes(track, clip, &[], 0, 0, 9) == 0);
}

#[test]
fn moving_pitch_bend_only_replaces_points_on_its_own_channel() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let clip = project.add_clip(track, "Bends", 0, 3_840).unwrap();
    let kind = MidiControlKind::PitchBend;
    let other = project
        .add_control_point_with_channel(track, clip, kind, 480, -100, Some(1))
        .unwrap();
    project
        .add_control_point_with_channel(track, clip, kind, 480, 300, Some(2))
        .unwrap();
    let moved = project
        .add_control_point_with_channel(track, clip, kind, 960, 100, Some(2))
        .unwrap();

    assert!(project.move_control_point(track, clip, moved, 480, 200));
    assert!(project.move_control_point(track, clip, moved, 480, 400));
    let loaded = Project::from_json(&project.to_json_pretty().unwrap()).unwrap();
    let points = &loaded.clip(track, clip).unwrap().control_events;
    assert_eq!(
        points
            .iter()
            .map(|p| (p.id, p.tick, p.channel, p.value))
            .collect::<Vec<_>>(),
        vec![(other, 480, Some(1), -100), (moved, 480, Some(2), 400)]
    );
}

#[test]
fn control_points_trim_join_and_sanitize_with_notes() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let clip = project.add_clip(track, "Ctrl", 960, 3_840).unwrap();
    let bend = project
        .add_control_point(track, clip, MidiControlKind::PitchBend, 0, 4096)
        .unwrap();
    let sustain = project
        .add_control_point(track, clip, MidiControlKind::ControlChange(64), 960, 127)
        .unwrap();
    project
        .add_control_point(track, clip, MidiControlKind::ControlChange(1), 1_920, 90)
        .unwrap();
    // Upsert: same kind+tick updates the value and keeps the ID.
    assert_eq!(
        project.add_control_point(track, clip, MidiControlKind::PitchBend, 0, -4096),
        Some(bend)
    );
    let points = |p: &Project| {
        p.clip(track, clip)
            .unwrap()
            .control_events
            .iter()
            .map(|pt| (pt.tick, pt.kind, pt.value))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        points(&project),
        vec![
            (0, MidiControlKind::PitchBend, -4096),
            (960, MidiControlKind::ControlChange(64), 127),
            (1_920, MidiControlKind::ControlChange(1), 90),
        ]
    );

    // Inward left trim hides points before the cut and shifts the rest.
    project.clip_mut(track, clip).unwrap().trim_left(960 + 960);
    assert_eq!(
        points(&project),
        vec![
            (0, MidiControlKind::ControlChange(64), 127),
            (0, MidiControlKind::PitchBend, -4096),
            (960, MidiControlKind::ControlChange(1), 90),
        ]
    );
    // Extending left restores the original pitch bend and shifts points right, staying aligned with notes.
    project.clip_mut(track, clip).unwrap().trim_left(960);
    assert_eq!(
        points(&project),
        vec![
            (0, MidiControlKind::PitchBend, -4096),
            (960, MidiControlKind::ControlChange(64), 127),
            (1_920, MidiControlKind::ControlChange(1), 90),
        ]
    );
    assert!(project.move_control_point(track, clip, sustain, 480, 0));
    assert_eq!(
        points(&project)[1],
        (480, MidiControlKind::ControlChange(64), 0)
    );
    assert_eq!(project.delete_control_points(track, clip, &[sustain]), 1);

    // Joining clips shifts control points with their clips.
    let other = project.add_clip(track, "Ctrl B", 4_800, 960).unwrap();
    project
        .add_control_point(track, other, MidiControlKind::PitchBend, 240, 8191)
        .unwrap();
    let joined = project.join_clips(track, &[clip, other]).unwrap();
    let joined_points: Vec<_> = project
        .clip(track, joined)
        .unwrap()
        .control_events
        .iter()
        .map(|pt| (pt.tick, pt.kind, pt.value))
        .collect();
    assert_eq!(
        joined_points,
        vec![
            (0, MidiControlKind::PitchBend, -4096),
            (1_920, MidiControlKind::ControlChange(1), 90),
            (4_080, MidiControlKind::PitchBend, 8191),
        ]
    );

    // Sanitizing clamps values and drops channel-mode CCs.
    let mut wild = Project::demo_4bar();
    let t = wild.tracks[0].id;
    let c = wild.tracks[0].clips[0].id;
    wild.clip_mut(t, c).unwrap().control_events = vec![
        MidiControlPoint {
            channel: None,
            id: 9001,
            tick: 0,
            kind: MidiControlKind::ControlChange(64),
            value: 999,
        },
        MidiControlPoint {
            channel: None,
            id: 9002,
            tick: 10,
            kind: MidiControlKind::ControlChange(123),
            value: 127,
        },
        MidiControlPoint {
            channel: None,
            id: 9003,
            tick: 20,
            kind: MidiControlKind::PitchBend,
            value: 30_000,
        },
    ];
    let mut clean = wild.sanitized();
    let kept: Vec<_> = clean.tracks[0].clips[0]
        .control_events
        .iter()
        .map(|p| (p.kind, p.value))
        .collect();
    assert_eq!(
        kept,
        vec![
            (MidiControlKind::ControlChange(64), 127),
            (MidiControlKind::PitchBend, 8191),
        ]
    );
    clean.ensure_valid_next_id();
    assert!(
        clean.next_id > 9003,
        "control point IDs stay in the global space"
    );
}

#[test]
fn audio_take_switch_mirrors_file_and_offset_and_sanitizes() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let clip = project
        .add_audio_clip(track, "Take", "a.wav", 0, 1_920)
        .unwrap();
    project.audio_clip_mut(track, clip).unwrap().takes = vec![
        AudioTake {
            recording_gaps: Vec::new(),
            recording_errors: 0,
            name: "Take 1".to_owned(),
            file_path: "a.wav".to_owned(),
            offset_secs: 0.0,
        },
        AudioTake {
            recording_gaps: Vec::new(),
            recording_errors: 0,
            name: "Take 2".to_owned(),
            file_path: "b.wav".to_owned(),
            offset_secs: 1.5,
        },
    ];
    let active = project.audio_clip_mut(track, clip).unwrap();
    active.recording_errors = 2;
    active.recording_gaps = vec![(0.1, 0.2)];
    assert!(project.set_audio_clip_take(track, clip, 1));
    let mut project = Project::from_json(&project.to_json_pretty().unwrap()).unwrap();
    assert_eq!(project.audio_clip(track, clip).unwrap().recording_errors, 0);
    assert!(
        project
            .audio_clip(track, clip)
            .unwrap()
            .recording_gaps
            .is_empty()
    );
    let ac = project.audio_clip(track, clip).unwrap();
    assert_eq!((ac.file_path.as_str(), ac.offset_secs), ("b.wav", 1.5));
    assert!(
        !project.set_audio_clip_take(track, clip, 1),
        "already active"
    );
    assert!(!project.set_audio_clip_take(track, clip, 9), "out of range");
    assert!(project.set_audio_clip_take(track, clip, 0));
    let ac = project.audio_clip(track, clip).unwrap();
    assert_eq!((ac.file_path.as_str(), ac.offset_secs), ("a.wav", 0.0));
    assert_eq!(ac.recording_errors, 2);
    assert_eq!(ac.recording_gaps, vec![(0.1, 0.2)]);

    // Sanitizing clamps a wild active_take and drops file-less takes.
    let ac = project.audio_clip_mut(track, clip).unwrap();
    ac.active_take = 99;
    ac.takes.push(AudioTake {
        recording_gaps: Vec::new(),
        recording_errors: 0,
        name: "Broken".to_owned(),
        file_path: "  ".to_owned(),
        offset_secs: -3.0,
    });
    let clean = project.sanitized();
    let ac = clean.audio_clip(track, clip).unwrap();
    assert_eq!(ac.takes.len(), 2);
    assert_eq!(ac.active_take, 1);
    // Clip fields are authoritative: sanitize mirrors them INTO the
    // active take instead of overwriting the clip from the stale take.
    assert_eq!((ac.file_path.as_str(), ac.offset_secs), ("a.wav", 0.0));
    assert_eq!(
        (ac.takes[1].file_path.as_str(), ac.takes[1].offset_secs),
        ("a.wav", 0.0)
    );
}

#[test]
fn dropping_a_file_less_take_keeps_the_active_one_active() {
    let take = |file: &str, offset_secs| AudioTake {
        recording_gaps: Vec::new(),
        recording_errors: 0,
        name: format!("Take {file}"),
        file_path: file.to_owned(),
        offset_secs,
    };
    // (takes in the file, active take, takes kept, active take after)
    for (files, active, kept, now) in [
        (["", "a.wav", "b.wav"], 1, vec!["a.wav", "b.wav"], 0),
        (["", "b.wav", "a.wav"], 2, vec!["b.wav", "a.wav"], 1),
        (["a.wav", "", "b.wav"], 0, vec!["a.wav", "b.wav"], 0),
        // The clip still knows the file its active take lost.
        (
            ["b.wav", " ", "c.wav"],
            1,
            vec!["b.wav", "a.wav", "c.wav"],
            1,
        ),
    ] {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let clip = project
            .add_audio_clip(track, "Vocal", "a.wav", 0, 3_840)
            .unwrap();
        let audio = project.audio_clip_mut(track, clip).unwrap();
        audio.offset_secs = 0.5;
        audio.takes = files.map(|file| take(file, 2.)).to_vec();
        audio.active_take = active;
        let clean = project.sanitized();
        let audio = clean.audio_clip(track, clip).unwrap();
        let paths: Vec<&str> = audio.takes.iter().map(|t| t.file_path.as_str()).collect();
        assert_eq!((paths, audio.active_take), (kept, now), "{files:?}");
        for (index, take) in audio.takes.iter().enumerate() {
            let expected = if index == now { 0.5 } else { 2. };
            assert_eq!(take.offset_secs, expected, "{files:?} take {index}");
        }
    }
}

#[test]
fn legacy_project_round_trip_keeps_long_audio_and_midi_take_stacks() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let audio_id = project
        .add_audio_clip(track, "Loop takes", "first.wav", 0, 1_920)
        .unwrap();
    project.audio_clip_mut(track, audio_id).unwrap().takes = (0..66)
        .map(|index| AudioTake {
            recording_gaps: Vec::new(),
            recording_errors: 0,
            name: format!("Audio pass {index}"),
            file_path: format!("take-{index}.wav"),
            offset_secs: 0.0,
        })
        .collect();
    assert!(project.set_audio_clip_take(track, audio_id, 65));

    let mut midi = trim_fixture();
    midi.takes = (0..66)
        .map(|index| MidiTake {
            name: format!("MIDI pass {index}"),
            notes: midi.notes.clone(),
            control_events: Vec::new(),
        })
        .collect();
    project.tracks[0].clips = vec![midi];
    let midi_id = project.tracks[0].clips[0].id;
    assert!(project.set_midi_clip_take(track, midi_id, 65));

    project.format_version = 4;
    let legacy = serde_json::to_string(&project).unwrap();
    let directory = tempfile::tempdir().unwrap();
    let original = directory.path().join("legacy.overdaw");
    let resaved = directory.path().join("resaved.overdaw");
    std::fs::write(&original, &legacy).unwrap();
    let loaded = Project::load_from_file(&original).unwrap();
    assert_eq!(loaded.format_version, CURRENT_FORMAT_VERSION);
    loaded.save_to_file(&resaved).unwrap();
    assert_eq!(std::fs::read_to_string(&original).unwrap(), legacy);
    let reopened = Project::load_from_file(&resaved).unwrap();
    for project in [&loaded, &reopened] {
        let audio = project.audio_clip(track, audio_id).unwrap();
        assert_eq!((audio.takes.len(), audio.active_take), (66, 65));
        assert_eq!(audio.takes[65].name, "Audio pass 65");
        assert_eq!(audio.file_path, "take-65.wav");
        let midi = &project.track(track).unwrap().clips[0];
        assert_eq!((midi.takes.len(), midi.active_take), (66, 65));
        assert_eq!(midi.takes[65].name, "MIDI pass 65");
        assert!(!midi.takes[65].notes.is_empty());
    }
}

#[test]
fn thinning_collapses_ramps_and_preserves_curves() {
    // Straight ramp: collapses to the two endpoints.
    let mut ramp: Vec<AutomationPoint> = (0..=100)
        .map(|i| AutomationPoint {
            tick: i * 10,
            value: i as f32 / 100.0,
            curve: 0.0,
        })
        .collect();
    thin_automation_points(&mut ramp, 0, 0.01);
    assert_eq!(ramp.len(), 2, "{ramp:?}");
    assert_eq!((ramp[0].tick, ramp[1].tick), (0, 1_000));

    // Curved gesture: the peak survives and deviation stays within epsilon.
    let mut curved: Vec<AutomationPoint> = (0..=100)
        .map(|i| AutomationPoint {
            tick: i * 10,
            value: ((i as f32 / 100.0) * std::f32::consts::PI).sin(),
            curve: 0.0,
        })
        .collect();
    let original = curved.clone();
    thin_automation_points(&mut curved, 0, 0.05);
    assert!(
        curved.len() > 2 && curved.len() < original.len(),
        "{} points",
        curved.len()
    );
    for point in &original {
        let value = automation_value(&curved, point.tick).unwrap_or(0.0);
        assert!(
            (value - point.value).abs() <= 0.05 + 1e-6,
            "deviation at {}: {value} vs {}",
            point.tick,
            point.value
        );
    }

    // Min gap: kept points stay at least the gap apart (step edges excepted).
    let mut steps: Vec<AutomationPoint> = (0..=100)
        .map(|i| AutomationPoint {
            tick: i * 10,
            value: if i < 50 { 0.0 } else { 1.0 },
            curve: 0.0,
        })
        .collect();
    thin_automation_points(&mut steps, 200, 0.01);
    for pair in steps.windows(2) {
        assert!(
            pair[1].tick - pair[0].tick >= 200 || pair[1].tick == 1_000 || pair[0].tick == 0,
            "kept points too close: {pair:?}"
        );
    }
}

#[test]
fn automation_follow_moves_duplicates_and_removes_with_clips() {
    let mut project = Project::demo_4bar();
    let from = project.tracks[0].id;
    let to = project.add_track("Dest").unwrap();
    let track = project.track_mut(from).unwrap();
    track.volume_automation = AutomationLane {
        enabled: true,
        points: vec![
            AutomationPoint {
                tick: 0,
                value: 0.5,
                curve: 0.0,
            },
            AutomationPoint {
                tick: 960,
                value: 0.8,
                curve: 0.0,
            },
            AutomationPoint {
                tick: 3_840,
                value: 0.2,
                curve: 0.0,
            },
        ],
    };

    // Move [0,1920) to the other track shifted +1920.
    project.carry_automation_on_move(from, to, 0, 1_920, 1_920);
    let ticks = |p: &Project, t: u64| -> Vec<u64> {
        p.track(t)
            .unwrap()
            .volume_automation
            .points
            .iter()
            .map(|pt| pt.tick)
            .collect()
    };
    assert_eq!(ticks(&project, from), vec![3_840]);
    assert_eq!(ticks(&project, to), vec![1_920, 2_880, 3_840]);
    let moved_lane = &project.track(to).unwrap().volume_automation;
    assert!((automation_value(&moved_lane.points, 3_840).unwrap() - 0.6).abs() < 1e-6);

    // Duplicate the remaining source point back onto the destination span,
    // overwriting the destination span with the copied value.
    project.duplicate_automation_in_span(from, to, 3_840, 4_800, -1_920);
    assert_eq!(ticks(&project, to), vec![1_920, 3_840]);
    assert_eq!(
        project.track(to).unwrap().volume_automation.points[0].value,
        0.2
    );
    assert_eq!(ticks(&project, from), vec![3_840], "duplicate keeps source");

    // Remove the span from the destination.
    project.remove_automation_in_span(to, 1_920, 2_880);
    assert_eq!(ticks(&project, to), vec![3_840]);
}

#[test]
fn param_automation_drag_to_track_without_lane_keeps_points_after_normalize() {
    let mut project = Project::demo_4bar();
    let from = project.tracks[0].id;
    let to = project.add_track("Dest").unwrap();
    for track_id in [from, to] {
        project.track_mut(track_id).unwrap().clap_instrument = Some(ClapPluginConfig {
            plugin_id: "synth".to_owned(),
            ..Default::default()
        });
    }
    project.track_mut(from).unwrap().param_automation = vec![ParamLane {
        slot: 0,
        param_id: 7,
        lane: AutomationLane {
            enabled: true,
            points: vec![
                AutomationPoint {
                    tick: 0,
                    value: 0.5,
                    curve: 0.0,
                },
                AutomationPoint {
                    tick: 960,
                    value: 0.8,
                    curve: 0.0,
                },
            ],
        },
        ..Default::default()
    }];
    project.normalize_plugin_refs();
    let src_uid = project
        .track(from)
        .unwrap()
        .clap_instrument
        .as_ref()
        .unwrap()
        .uid;
    let dst_uid = project
        .track(to)
        .unwrap()
        .clap_instrument
        .as_ref()
        .unwrap()
        .uid;
    assert!(src_uid != 0 && dst_uid != 0 && src_uid != dst_uid);
    assert_eq!(
        project.track(from).unwrap().param_automation[0].plugin_uid,
        src_uid
    );

    project.carry_automation_on_move(from, to, 0, 1_920, 0);
    // The edit-commit pass rebinds references by uid.
    project.normalize_plugin_refs();

    let dest = project.track(to).unwrap();
    assert_eq!(dest.param_automation.len(), 1, "points must not be lost");
    assert_eq!(dest.param_automation[0].plugin_uid, dst_uid);
    let ticks: Vec<u64> = dest.param_automation[0]
        .lane
        .points
        .iter()
        .map(|point| point.tick)
        .collect();
    assert_eq!(ticks, vec![0, 960]);
}

#[test]
fn groups_output_buses_and_sidechain_refs_sanitize() {
    let mut project = Project::demo_4bar();
    let member = project.tracks[0].id;
    let other = project.add_track("Other").unwrap();
    let group = project.add_group_track("Bus").unwrap();
    let outer = project.add_group_track("Outer").unwrap();
    let ret = project.add_return_track("Return").unwrap();
    assert!(project.set_output_bus(member, Some(group)));
    assert!(
        project.set_output_bus(group, Some(outer)),
        "groups may nest"
    );
    assert!(
        !project.set_output_bus(outer, Some(group)),
        "nesting must not create a cycle"
    );
    assert!(
        project.set_output_bus(group, Some(ret)),
        "groups may feed a return bus"
    );
    assert!(
        !project.set_output_bus(ret, Some(group)),
        "return -> group would close a cycle through the group's send"
    );
    assert!(
        !project.set_output_bus(member, Some(other)),
        "instrument output targets a group"
    );
    assert!(
        !project.set_output_bus(member, Some(ret)),
        "instrument output targets a group (sends feed returns)"
    );
    assert!(!project.set_output_bus(member, Some(9999)));

    project.tracks[0].clap_effects = vec![ClapPluginConfig {
        bundle_path: "comp.clap".to_owned(),
        plugin_id: "org.overdaw.compressor".to_owned(),
        sidechain_track_id: Some(other),
        ..Default::default()
    }];
    let clean = project.clone().sanitized();
    assert_eq!(
        clean.track(member).unwrap().output_bus,
        Some(group),
        "valid group routing survives"
    );
    assert_eq!(
        clean.track(member).unwrap().clap_effects[0].sidechain_track_id,
        Some(other),
        "valid sidechain source survives"
    );

    // Deleting the group clears member routing; deleting the sidechain
    // source clears the reference.
    let mut project = clean;
    assert!(project.delete_track(group));
    assert_eq!(project.track(member).unwrap().output_bus, None);
    assert!(project.delete_track(other));
    assert_eq!(
        project.track(member).unwrap().clap_effects[0].sidechain_track_id,
        None
    );
}

#[test]
fn hardware_output_routing_is_exclusive_persistent_and_sanitized() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let group = project.add_group_track("Bus").unwrap();
    assert!(project.set_output_bus(track, Some(group)));
    assert!(project.set_hardware_output(track, Some(1)));
    let routed = project.track(track).unwrap();
    assert_eq!(routed.output_bus, None);
    assert_eq!(routed.hardware_output, Some(1));
    let (_, output_bus, hardware_output, _) = routed.routing();
    assert_eq!(output_bus, None);
    assert_eq!(hardware_output, Some(1));
    assert!(!project.set_hardware_output(track, Some(MAX_OUTPUT_PAIRS as u8)));

    let reloaded = Project::from_json(&project.to_json_pretty().unwrap()).unwrap();
    assert_eq!(reloaded.track(track).unwrap().hardware_output, Some(1));

    // Selecting Master or a bus clears the direct hardware pair.
    assert!(project.set_output_bus(track, Some(group)));
    assert_eq!(project.track(track).unwrap().hardware_output, None);
    assert!(project.set_hardware_output(track, Some(MAX_OUTPUT_PAIRS as u8 - 1)));
    assert!(project.set_output_bus(track, None));
    assert_eq!(project.track(track).unwrap().hardware_output, None);

    // Out-of-range pairs are dropped with a report; a valid pair wins over a
    // hand-edited conflicting bus assignment.
    let mut bad = project.clone();
    bad.track_mut(track).unwrap().hardware_output = Some(MAX_OUTPUT_PAIRS as u8);
    bad.track_mut(track).unwrap().output_bus = Some(group);
    let (clean, notes) = bad.sanitized_with_report();
    assert_eq!(clean.track(track).unwrap().hardware_output, None);
    assert_eq!(clean.track(track).unwrap().output_bus, Some(group));
    assert!(
        notes.iter().any(|note| note.contains("hardware output")),
        "{notes:?}"
    );
    let mut conflict = project;
    conflict.track_mut(track).unwrap().hardware_output = Some(2);
    conflict.track_mut(track).unwrap().output_bus = Some(group);
    let (clean, notes) = conflict.sanitized_with_report();
    assert_eq!(clean.track(track).unwrap().hardware_output, Some(2));
    assert_eq!(clean.track(track).unwrap().output_bus, None);
    assert!(
        notes.iter().any(|note| note.contains("hardware output")),
        "{notes:?}"
    );
}

#[test]
fn deleted_send_targets_and_sidechains_are_cleared_from_members() {
    let mut project = Project::demo_4bar();
    let member = project.tracks[0].id;
    let other = project.add_track("Other").unwrap();
    let group = project.add_group_track("Bus").unwrap();
    assert!(project.set_output_bus(member, Some(group)));
    project.tracks[0].clap_effects = vec![ClapPluginConfig {
        bundle_path: "comp.clap".to_owned(),
        plugin_id: "org.overdaw.compressor".to_owned(),
        sidechain_track_id: Some(other),
        ..Default::default()
    }];
    project.delete_track(other);
    assert_eq!(
        project.track(member).unwrap().clap_effects[0].sidechain_track_id,
        None
    );

    // Sanitizing also repairs dangling references from hand-edited JSON.
    let mut wild = Project::demo_4bar();
    let m = wild.tracks[0].id;
    wild.track_mut(m).unwrap().output_bus = Some(4242);
    let clean = wild.sanitized();
    assert_eq!(clean.track(m).unwrap().output_bus, None);

    // Instruments may only feed groups; a hand-edited return target is
    // cleared like the setter would reject it.
    let mut wild = Project::demo_4bar();
    let m = wild.tracks[0].id;
    let ret = wild.add_return_track("Return").unwrap();
    wild.track_mut(m).unwrap().output_bus = Some(ret);
    let clean = wild.sanitized();
    assert_eq!(
        clean.track(m).unwrap().output_bus,
        None,
        "instrument -> return output bus is invalid"
    );
}

#[test]
fn looped_clip_compiles_tiled_notes_with_distinct_ids() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let clip = project.add_clip(track, "Loop", 0, 1_920).unwrap();
    let n1 = project.add_note(track, clip, 90, 100, 0, 240).unwrap();
    let n2 = project.add_note(track, clip, 91, 100, 480, 960).unwrap();
    assert!(project.set_clip_looped(track, clip, true));
    assert!(
        !project.set_clip_looped(track, clip, true),
        "no-op recounts"
    );
    assert_eq!(
        project.clip(track, clip).unwrap().loop_length_ticks,
        Some(1_920),
        "first enable captures the clip length as the cycle"
    );
    project.clip_mut(track, clip).unwrap().loop_length_ticks = Some(960);

    let seq = project.compile_sequence();
    let ons = |pitch: u8| -> Vec<(u64, u64)> {
        seq.events
            .iter()
            .filter(|e| e.pitch == pitch && e.kind == NoteEventKind::NoteOn && e.tick < 1_920)
            .map(|e| (e.tick, e.note_id))
            .collect()
    };
    let iter1 = crate::derive_note_id(n1, crate::NoteSalt::LoopIteration(1));
    assert_eq!(ons(90), vec![(0, n1), (960, iter1)]);
    assert_eq!(
        ons(91).iter().map(|(tick, _)| *tick).collect::<Vec<_>>(),
        vec![480, 1_440]
    );
    // The crossing note clamps to each cycle end (960, then clip end 1920).
    let offs91: Vec<u64> = seq
        .events
        .iter()
        .filter(|e| e.pitch == 91 && e.kind == NoteEventKind::NoteOff && e.tick <= 1_920)
        .map(|e| e.tick)
        .collect();
    assert_eq!(offs91, vec![960, 1_920]);
    let _ = n2;
}

fn section_fixture() -> (Project, u64, u64, u64, u64) {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let demo_clip = project.tracks[0].clips[0].id;
    project.tracks[0].clips[0].notes.clear();
    project.tracks[0].clips[0].control_events.clear();
    let a = project.add_clip(track, "A", 0, 3_840).unwrap();
    project.add_note(track, a, 60, 100, 0, 480).unwrap();
    project.add_note(track, a, 62, 100, 1_920, 480).unwrap();
    let b = project.add_clip(track, "B", 3_840, 3_840).unwrap();
    project.add_note(track, b, 64, 100, 0, 480).unwrap();
    let audio = project
        .add_audio_clip(track, "AU", "take.wav", 960, 3_840)
        .unwrap();
    project.tracks[0].clips.retain(|c| c.id != demo_clip);
    project.audio_clip_mut(track, audio).unwrap().offset_secs = 0.25;
    project.add_marker(1_920);
    project.add_marker(3_840);
    project.tempo_points = vec![
        TempoPoint {
            tick: 1_920,
            bpm: 100.0,
        },
        TempoPoint {
            tick: 3_840,
            bpm: 140.0,
        },
    ];
    let track_mut = project.track_mut(track).unwrap();
    track_mut.volume_automation = AutomationLane {
        enabled: true,
        points: vec![
            AutomationPoint {
                tick: 0,
                value: 0.5,
                curve: 0.0,
            },
            AutomationPoint {
                tick: 1_920,
                value: 0.8,
                curve: 0.0,
            },
            AutomationPoint {
                tick: 7_680,
                value: 0.2,
                curve: 0.0,
            },
        ],
    };
    (project, track, a, b, audio)
}

#[test]
fn insert_time_splits_straddlers_and_shifts_everything_after() {
    let (mut project, track, a, b, audio) = section_fixture();
    project.insert_time(1_920, 960);

    let clips: Vec<_> = project
        .track(track)
        .unwrap()
        .clips
        .iter()
        .map(|c| (c.start_tick, c.length_ticks))
        .collect();
    // A split at 1920 (left 0..1920, right shifted to 2880), B shifted to 4800.
    assert!(clips.contains(&(0, 1_920)), "{clips:?}");
    assert!(clips.contains(&(2_880, 1_920)), "{clips:?}");
    assert!(clips.contains(&(4_800, 3_840)), "{clips:?}");
    let _ = b;
    // Audio straddler at 1920: right half slips by 960 ticks = 0.5 s at 120 BPM.
    let audio_clips: Vec<_> = project
        .track(track)
        .unwrap()
        .audio_clips
        .iter()
        .map(|c| (c.start_tick, c.length_ticks, c.offset_secs))
        .collect();
    assert_eq!(audio_clips.len(), 2);
    assert_eq!(audio_clips[0].0, 960);
    assert_eq!(audio_clips[1].0, 2_880);
    assert!((audio_clips[1].2 - 0.75).abs() < 1e-9, "{audio_clips:?}");
    let _ = (a, audio);

    assert_eq!(
        project.markers.iter().map(|m| m.tick).collect::<Vec<_>>(),
        vec![2_880, 4_800]
    );
    assert_eq!(
        project
            .tempo_points
            .iter()
            .map(|p| p.tick)
            .collect::<Vec<_>>(),
        vec![2_880, 4_800]
    );
    let auto_ticks: Vec<u64> = project
        .track(track)
        .unwrap()
        .volume_automation
        .points
        .iter()
        .map(|p| p.tick)
        .collect();
    // The ramp 0 → 1920 is pinned at 1919 so the gap holds its value; the
    // breakpoint at 1920 itself just shifts.
    assert_eq!(auto_ticks, vec![0, 1_919, 2_880, 8_640]);
}

#[test]
fn delete_time_preserves_barline_when_both_meter_points_are_removed() {
    let mut project = Project::demo_4bar();
    project.signature_points = vec![
        crate::SignaturePoint {
            tick: 4100,
            signature: TimeSignature {
                numerator: 3,
                denominator: 4,
            },
        },
        crate::SignaturePoint {
            tick: 6980,
            signature: TimeSignature::FOUR_FOUR,
        },
    ];
    project.delete_time(4100, 6980);
    let map = project.signature_map();
    assert_eq!(map.at(4100), TimeSignature::FOUR_FOUR);
    assert_eq!(map.floor(4100, GridDivision::Bar), 4100);
    assert_eq!(map.next(4100, GridDivision::Bar), 7940);
}

#[test]
fn delete_time_ripples_and_removes_inside_content() {
    let (mut project, track, _, _, audio) = section_fixture();
    project.delete_time(960, 2_880);

    let clips: Vec<_> = project
        .track(track)
        .unwrap()
        .clips
        .iter()
        .map(|c| (c.start_tick, c.length_ticks))
        .collect();
    // A edges survive: 0..960 and shifted 960..1920; B shifts to 1920.
    assert!(clips.contains(&(0, 960)), "{clips:?}");
    assert!(clips.contains(&(960, 960)), "{clips:?}");
    assert!(clips.contains(&(1_920, 3_840)), "{clips:?}");
    // The note at local 1920 fell inside the deleted range.
    let surviving_pitches: Vec<u8> = project
        .track(track)
        .unwrap()
        .clips
        .iter()
        .flat_map(|c| c.notes.iter().map(|n| n.pitch))
        .collect();
    assert_eq!(surviving_pitches, vec![60, 64]);
    let _ = audio;

    assert_eq!(
        project.markers.iter().map(|m| m.tick).collect::<Vec<_>>(),
        vec![1_920]
    );
    assert_eq!(
        project
            .tempo_points
            .iter()
            .map(|p| (p.tick, p.bpm))
            .collect::<Vec<_>>(),
        // The cut removed the 100 BPM span; splice the tempo at the cut end
        // (100 BPM at tick 2880) back in at the new start (960).
        vec![(960, 100.0), (1_920, 140.0)]
    );
    let auto_ticks: Vec<u64> = project
        .track(track)
        .unwrap()
        .volume_automation
        .points
        .iter()
        .map(|p| p.tick)
        .collect();
    // Both sides of the cut are pinned: 959 keeps the 0 → 1920 ramp's value,
    // 960 resumes at what tick 2880 played.
    assert_eq!(auto_ticks, vec![0, 959, 960, 5_760]);
}

#[test]
fn delete_time_splices_tempo_at_the_cut_end() {
    let mut project = Project::demo_4bar();
    project.transport.bpm = 120.0;
    project.tempo_points = vec![
        TempoPoint {
            tick: 1_920,
            bpm: 100.0,
        },
        TempoPoint {
            tick: 3_840,
            bpm: 140.0,
        },
    ];
    project.delete_time(960, 2_880);

    let map = project.tempo_map();
    assert_eq!(map.bpm_at_tick(959), 120.0, "pre-cut material keeps base");
    assert_eq!(
        map.bpm_at_tick(960),
        100.0,
        "cut-end tempo resumes at start"
    );
    assert_eq!(map.bpm_at_tick(1_919), 100.0);
    assert_eq!(map.bpm_at_tick(1_920), 140.0, "later change stays later");
    assert_eq!(
        project
            .tempo_points
            .iter()
            .map(|p| (p.tick, p.bpm))
            .collect::<Vec<_>>(),
        vec![(960, 100.0), (1_920, 140.0)]
    );
}

#[test]
fn delete_time_from_zero_adopts_cut_end_tempo_as_base() {
    let mut project = Project::demo_4bar();
    project.transport.bpm = 120.0;
    project.tempo_points = vec![
        TempoPoint {
            tick: 1_920,
            bpm: 100.0,
        },
        TempoPoint {
            tick: 3_840,
            bpm: 140.0,
        },
    ];
    project.delete_time(0, 1_920);

    assert_eq!(project.transport.bpm, 100.0);
    assert_eq!(project.tempo_map().bpm_at_tick(0), 100.0);
    assert_eq!(project.tempo_map().bpm_at_tick(1_920), 140.0);
}

#[test]
fn duplicate_time_copies_the_section_into_inserted_space() {
    let (mut project, track, _, b, audio) = section_fixture();
    project.duplicate_time(960, 2_880);

    // Original B shifted by the insert; the copy of A's [960,2880) slice sits at 2880.
    let clip_b = project.clip(track, b).unwrap();
    assert_eq!(clip_b.start_tick, 5_760);
    let copies: Vec<_> = project
        .track(track)
        .unwrap()
        .clips
        .iter()
        .filter(|c| c.start_tick == 2_880 && c.length_ticks == 1_920)
        .collect();
    assert_eq!(copies.len(), 1);
    assert_eq!(copies[0].notes.len(), 1);
    assert_eq!(
        (copies[0].notes[0].start_tick, copies[0].notes[0].pitch),
        (960, 62)
    );
    // Audio copy restarts the window at the slice start with no fade-out.
    let audio_copies: Vec<_> = project
        .track(track)
        .unwrap()
        .audio_clips
        .iter()
        .filter(|c| c.start_tick == 2_880)
        .collect();
    assert_eq!(audio_copies.len(), 1);
    assert_eq!(audio_copies[0].length_ticks, 1_920);
    assert_eq!(audio_copies[0].fade_out_ticks, 0);
    let _ = audio;

    assert_eq!(
        project.markers.iter().map(|m| m.tick).collect::<Vec<_>>(),
        vec![1_920, 3_840, 5_760]
    );
    assert!(
        project
            .tempo_points
            .iter()
            .any(|p| p.tick == 3_840 && p.bpm == 100.0)
    );
    let auto_ticks: Vec<u64> = project
        .track(track)
        .unwrap()
        .volume_automation
        .points
        .iter()
        .map(|p| p.tick)
        .collect();
    assert!(auto_ticks.contains(&3_840), "{auto_ticks:?}");
}

#[test]
fn section_ops_allocate_unique_nonzero_ids_and_split_audio_durations() {
    // Regression test (audit P0-3 / test #2): insert/delete/duplicate on
    // a 10-note clip must never stamp duplicate ID 0 on split content.
    fn assert_ids_unique(project: &Project, track_id: u64) {
        let track = project.track(track_id).unwrap();
        let mut ids: Vec<u64> = track.clips.iter().map(|c| c.id).collect();
        for clip in &track.clips {
            ids.extend(clip.notes.iter().map(|n| n.id));
            ids.extend(clip.control_events.iter().map(|p| p.id));
        }
        ids.extend(track.audio_clips.iter().map(|c| c.id));
        assert!(ids.iter().all(|id| *id > 0), "zero id in {ids:?}");
        assert!(
            ids.iter().all(|id| *id < project.next_id),
            "id beyond next_id in {ids:?}"
        );
        let mut sorted = ids.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), ids.len(), "duplicate ids in {ids:?}");
    }
    let fixture = || {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let demo_clip = project.tracks[0].clips[0].id;
        project.tracks[0].clips[0].notes.clear();
        let a = project.add_clip(track, "A", 0, 3_840).unwrap();
        for i in 0..10 {
            project
                .add_note(track, a, 60 + (i % 8) as u8, 100, i * 240, 120)
                .unwrap();
            project
                .add_control_point(track, a, MidiControlKind::ControlChange(1), i * 240, 50)
                .unwrap();
        }
        project.tracks[0].clips.retain(|c| c.id != demo_clip);
        (project, track, a)
    };

    let (mut project, track, _) = fixture();
    project.insert_time(960, 480);
    assert_ids_unique(&project, track);

    let (mut project, track, _) = fixture();
    project.delete_time(960, 1_920);
    assert_ids_unique(&project, track);

    let (mut project, track, _) = fixture();
    project.duplicate_time(960, 1_920);
    assert_ids_unique(&project, track);

    // Split audio halves get updated durations and clamped fades.
    let (mut project, track, _, _, audio) = section_fixture();
    {
        let clip = project.audio_clip_mut(track, audio).unwrap();
        clip.follow_tempo = true;
        clip.source_window_secs = Some(2.0);
        clip.fade_in_ticks = 3_000;
        clip.fade_out_ticks = 3_000;
    }
    project.insert_time(1_920, 960);
    let track_ref = project.track(track).unwrap();
    assert_eq!(track_ref.audio_clips.len(), 2);
    let (left, right) = (&track_ref.audio_clips[0], &track_ref.audio_clips[1]);
    assert_eq!(left.length_ticks, 960);
    assert_eq!(right.length_ticks, 2_880);
    // Split halves preserve the original 3000-tick fade curves via offsets/sliced flags
    // instead of compressing them to the shorter piece lengths.
    assert_eq!(
        (
            left.fade_in_ticks,
            left.fade_in_offset_ticks,
            left.fade_in_sliced
        ),
        (3_000, 0, true)
    );
    assert_eq!(
        (
            right.fade_in_ticks,
            right.fade_in_offset_ticks,
            right.fade_in_sliced
        ),
        (3_000, 960, true)
    );
    assert_eq!(
        (
            right.fade_out_ticks,
            right.fade_out_offset_ticks,
            right.fade_out_sliced
        ),
        (3_000, 0, true)
    );
    let halves: f64 = [left.source_window_secs, right.source_window_secs]
        .iter()
        .filter_map(|d| *d)
        .sum();
    assert!(
        (halves - 2.0).abs() < 1e-9,
        "split durations sum to {halves}"
    );
}

#[test]
fn take_mirror_edits_survive_reload_and_clear_stays_cleared() {
    // Regression test (audit test #5): clip notes are authoritative over
    // the active take mirror — edits must not revert on reload.
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let clip_id = project.tracks[0].clips[0].id;
    {
        let clip = project.clip_mut(track, clip_id).unwrap();
        clip.takes = vec![MidiTake {
            name: "Take 1".to_owned(),
            notes: clip.notes.clone(),
            control_events: clip.control_events.clone(),
        }];
        clip.active_take = 0;
    }
    let first_note = project
        .clip(track, clip_id)
        .unwrap()
        .notes
        .first()
        .unwrap()
        .id;
    let added = project.add_note(track, clip_id, 90, 100, 120, 240).unwrap();
    assert_eq!(project.delete_notes(track, clip_id, &[first_note]), 1);
    let reloaded = Project::from_json(&project.to_json_pretty().unwrap()).unwrap();
    let clip = reloaded.clip(track, clip_id).unwrap();
    assert!(
        clip.notes.iter().any(|n| n.id == added),
        "added note must survive reload"
    );
    assert!(
        !clip.notes.iter().any(|n| n.id == first_note),
        "deleted note must not resurrect from the take"
    );
    assert_eq!(clip.takes[0].notes, clip.notes, "take mirror synced");

    // Clear Clip clears takes too, so nothing resurrects.
    let mut project = reloaded;
    assert!(project.clear_clip(track, clip_id));
    let reloaded = Project::from_json(&project.to_json_pretty().unwrap()).unwrap();
    let clip = reloaded.clip(track, clip_id).unwrap();
    assert!(clip.notes.is_empty() && clip.takes.is_empty());
}

#[test]
fn join_clips_clears_loop_and_section_ops_saturate_ticks() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let demo_clip = project.tracks[0].clips[0].id;
    project.tracks[0].clips[0].notes.clear();
    let a = project.add_clip(track, "A", 0, 1_920).unwrap();
    project.add_note(track, a, 60, 100, 0, 480).unwrap();
    project.add_note(track, a, 62, 100, 1_440, 480).unwrap();
    let b = project.add_clip(track, "B", 1_920, 960).unwrap();
    project.add_note(track, b, 64, 100, 0, 480).unwrap();
    project.tracks[0].clips.retain(|c| c.id != demo_clip);
    {
        let clip = project.clip_mut(track, a).unwrap();
        clip.looped = true;
        clip.loop_length_ticks = Some(960);
    }
    let joined_id = project.join_clips(track, &[a, b]).unwrap();
    let joined = project.clip(track, joined_id).unwrap();
    assert!(!joined.looped && joined.loop_length_ticks.is_none());
    assert_eq!(joined.length_ticks, 2_880);
    assert!(
        joined
            .notes
            .iter()
            .any(|n| n.pitch == 64 && n.start_tick == 1_920),
        "joined content past the old cycle must remain: {:?}",
        joined.notes
    );

    // Near-u64::MAX ticks saturate instead of wrapping to the song start.
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let clip_id = project.tracks[0].clips[0].id;
    project.clip_mut(track, clip_id).unwrap().start_tick = u64::MAX - 100;
    project.insert_time(u64::MAX - 50, 960);
    // The straddling clip splits: the left keeps its start, the right
    // half's shifted start saturates at u64::MAX instead of wrapping.
    assert!(
        project
            .track(track)
            .unwrap()
            .clips
            .iter()
            .any(|c| c.start_tick == u64::MAX),
        "shifted split half must saturate at u64::MAX"
    );
    let _ = clip_id;
}

#[test]
fn master_rack_midi_mappings_survive_save_and_load() {
    let mut project = Project::demo_4bar();
    project.master_effects = vec![ClapPluginConfig {
        bundle_path: "builtin:overdaw".to_owned(),
        plugin_id: "org.overdaw.compressor".to_owned(),
        ..Default::default()
    }];
    let target = |slot| MidiLearnTarget::ClapParam {
        track_id: MASTER_BUS_ID,
        slot,
        param_id: 5,
        plugin_uid: 0,
    };
    let mapping = |cc, slot| MidiMapping {
        source: MidiControlSource {
            channel: 0,
            kind: MidiLearnSourceKind::Cc(cc),
        },
        target: target(slot),
        min: 0.0,
        max: 1.0,
        invert: false,
    };
    // Slot 1 is the compressor; slot 2 points past the rack.
    project.midi_mappings = vec![mapping(20, 1), mapping(21, 2)];
    let loaded = Project::from_json(&project.to_json_pretty().unwrap()).unwrap();
    assert_eq!(loaded.midi_mappings.len(), 1, "{:?}", loaded.midi_mappings);
    assert!(matches!(
        loaded.midi_mappings[0].target,
        MidiLearnTarget::ClapParam {
            track_id: MASTER_BUS_ID,
            slot: 1,
            ..
        }
    ));
}

#[test]
fn projects_saved_before_master_reverb_load_with_it_off() {
    let json = Project::demo_4bar().to_json_pretty().unwrap();
    assert!(
        !json.contains("master_reverb"),
        "the legacy switch is never written"
    );
    let (project, notes) = Project::from_json_with_report(&json).unwrap();
    assert_eq!(project.master_reverb, MasterReverbParams::default());
    assert!(project.master_effects.is_empty() && notes.is_empty());

    let wild = MasterReverbParams {
        enabled: true,
        size: f32::NAN,
        damping: 7.0,
        mix: -1.0,
    };
    let clean = wild.sanitized();
    assert_eq!((clean.size, clean.damping, clean.mix), (0.6, 1.0, 0.0));
}

#[test]
fn projects_saved_before_master_effects_load_with_none() {
    let mut value: serde_json::Value =
        serde_json::from_str(&Project::demo_4bar().to_json_pretty().unwrap()).unwrap();
    assert!(
        value
            .as_object_mut()
            .unwrap()
            .remove("master_effects")
            .is_none(),
        "the demo project serializes no master effects"
    );
    let project = Project::from_json(&value.to_string()).unwrap();
    assert!(project.master_effects.is_empty());

    // Sanitizing keeps at most MAX_TRACK_EFFECTS valid master inserts.
    let mut project = Project::demo_4bar();
    project.master_effects = (0..MAX_TRACK_EFFECTS + 2)
        .map(|i| ClapPluginConfig {
            bundle_path: format!("fx{i}.clap"),
            plugin_id: format!("test.fx{i}"),
            plugin_name: format!("FX {i}"),
            ..Default::default()
        })
        .collect();
    project.master_effects.push(ClapPluginConfig::default()); // invalid: dropped
    let clean = project.sanitized();
    assert_eq!(clean.master_effects.len(), MAX_TRACK_EFFECTS);
}

#[test]
fn midi_left_trim_is_non_destructive_and_reversible() {
    let original = trim_fixture();
    let mut clip = original.clone();

    // Trim into the first note: it is cut at the new start, later notes keep song time.
    clip.trim_left(2_880);
    assert_eq!(
        (clip.start_tick, clip.length_ticks, clip.offset_ticks),
        (2_880, 2_880, 960)
    );
    assert_eq!(sounding(&clip), vec![(60, 2_880, 960), (64, 3_840, 960)]);
    assert_eq!(clip.trimmed_notes.len(), 1);

    // Past the first note entirely.
    clip.trim_left(4_320);
    assert_eq!(sounding(&clip), vec![(64, 4_320, 480)]);

    // Dragging back to the original start restores every note exactly.
    clip.trim_left(1_920);
    assert_eq!(
        (clip.start_tick, clip.length_ticks, clip.offset_ticks),
        (1_920, 3_840, 0)
    );
    assert_eq!(sounding(&clip), sounding(&original));
    assert!(clip.trimmed_notes.is_empty());
    let mut ids: Vec<_> = clip.notes.iter().map(|n| n.id).collect();
    ids.sort_unstable();
    assert_eq!(ids, vec![10, 11]);
}

#[test]
fn switching_takes_does_not_resurrect_the_previous_hidden_head() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let mut clip = trim_fixture();
    let take_a = clip.notes.clone();
    clip.takes = vec![
        MidiTake {
            name: "A".to_owned(),
            notes: take_a,
            control_events: Vec::new(),
        },
        MidiTake {
            name: "B".to_owned(),
            notes: vec![MidiNote {
                channel: None,
                id: 20,
                pitch: 67,
                velocity: 90,
                start_tick: 0,
                duration_ticks: 1_920,
            }],
            control_events: Vec::new(),
        },
    ];
    clip.trim_left(2_880);
    assert!(!clip.trimmed_notes.is_empty(), "A has a hidden head");
    project.tracks[0].clips = vec![clip];
    let clip_id = project.tracks[0].clips[0].id;
    assert!(project.set_midi_clip_take(track, clip_id, 1));
    let clip = &mut project.tracks[0].clips[0];
    assert_eq!(clip.trimmed_notes.len(), 1);
    assert_eq!(
        clip.trimmed_notes[0].pitch, 67,
        "B must not inherit A's hidden notes"
    );
    assert_eq!(clip.offset_ticks, 960);
    clip.trim_left(2_400);
    assert_eq!(sounding(clip), vec![(67, 2400, 1440)]);
    clip.trim_left(1920);
    assert!(clip.trimmed_notes.is_empty());
    assert_eq!(sounding(clip), vec![(67, 1920, 1920)]);
    assert!(project.set_midi_clip_take(track, clip_id, 0));
    assert_eq!(
        sounding(&project.tracks[0].clips[0]),
        sounding(&trim_fixture())
    );
}

#[test]
fn left_trim_restores_channel_controls_and_alternate_takes_after_reload() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let mut clip = trim_fixture();
    let sustain = MidiControlKind::ControlChange(64);
    let point = |id, tick, kind, value, channel| MidiControlPoint {
        id,
        tick,
        kind,
        value,
        channel: Some(channel),
    };
    clip.control_events = vec![
        point(10001, 0, sustain, 127, 2),
        point(10002, 960, sustain, 0, 2),
    ];
    clip.takes = vec![
        MidiTake {
            name: "A".into(),
            notes: clip.notes.clone(),
            control_events: clip.control_events.clone(),
        },
        MidiTake {
            name: "B".into(),
            notes: vec![MidiNote {
                id: 10003,
                pitch: 67,
                channel: Some(4),
                ..clip.notes[0]
            }],
            control_events: vec![point(10004, 120, MidiControlKind::PitchBend, -1024, 4)],
        },
    ];
    clip.trim_left(2400);
    assert_eq!(clip.control_events.len(), 2);
    assert_eq!(
        (clip.control_events[0].tick, clip.control_events[0].value),
        (0, 127)
    );
    assert_eq!(clip.control_events[1].tick, 480);
    project.tracks[0].clips = vec![clip];
    let mut project = Project::from_json(&project.to_json_pretty().unwrap()).unwrap();
    let id = project.tracks[0].clips[0].id;
    assert!(project.set_midi_clip_take(track, id, 1));
    let b = &mut project.tracks[0].clips[0];
    b.trim_left(2640);
    b.trim_left(1920);
    assert_eq!(sounding(b), vec![(67, 1920, 1920)]);
    assert_eq!(b.notes[0].channel, Some(4));
    assert_eq!(b.control_events.len(), 1);
    assert_eq!(
        (
            b.control_events[0].kind,
            b.control_events[0].value,
            b.control_events[0].tick,
            b.control_events[0].channel
        ),
        (MidiControlKind::PitchBend, -1024, 120, Some(4))
    );
    assert!(project.set_midi_clip_take(track, id, 0));
    let a = &project.tracks[0].clips[0];
    assert_eq!(
        a.control_events
            .iter()
            .map(|c| (c.tick, c.value, c.channel))
            .collect::<Vec<_>>(),
        vec![(0, 127, Some(2)), (960, 0, Some(2))]
    );
    let sequence = project.compile_sequence();
    let pedal: Vec<_> = sequence
        .control_events
        .iter()
        .filter(|event| event.kind == sustain && event.channel == Some(2))
        .map(|event| (event.tick, event.value))
        .collect();
    assert_eq!(pedal, vec![(1920, 127), (2880, 0)]);
    assert!(a.trimmed_control_events.is_empty() && a.trimmed_takes.is_empty());
}

#[test]
fn hidden_controls_remap_on_copy_and_never_reappear_after_clear() {
    let mut p = Project::demo_4bar();
    let track = p.tracks[0].id;
    let clip = p.add_clip(track, "Sustain", 0, 1920).unwrap();
    let pedal = p
        .add_control_point(track, clip, MidiControlKind::ControlChange(64), 0, 127)
        .unwrap();
    p.clip_mut(track, clip).unwrap().trim_left(480);
    let mut copy = p.clip(track, clip).unwrap().clone();
    copy.reassign_note_ids(|| p.allocate_id());
    copy.trim_left(0);
    assert_ne!(copy.control_events[0].id, pedal);
    assert_eq!(copy.control_events[0].tick, 0);
    assert!(p.clear_clip(track, clip));
    let cleared = p.clip_mut(track, clip).unwrap();
    cleared.trim_left(0);
    assert!(cleared.control_events.is_empty());
}

#[test]
fn editing_a_trimmed_note_keeps_its_hidden_head_consistent() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let mut clip = trim_fixture();
    clip.trim_left(2_880);
    project.tracks[0].clips = vec![clip];

    // Deleting the visible half also removes the hidden head.
    assert_eq!(project.delete_notes(track, 1, &[10]), 1);
    let clip = &mut project.tracks[0].clips[0];
    assert!(clip.trimmed_notes.is_empty());
    clip.trim_left(1_920);
    assert_eq!(sounding(clip), vec![(64, 3_840, 960)]);

    // Moving the visible half detaches it: untrimming keeps one note per ID.
    let mut clip = trim_fixture();
    clip.trim_left(2_880);
    clip.notes
        .iter_mut()
        .find(|n| n.id == 10)
        .unwrap()
        .start_tick += 240;
    clip.trim_left(1_920);
    let mut ids: Vec<_> = clip.notes.iter().map(|n| n.id).collect();
    ids.sort_unstable();
    assert_eq!(ids, vec![10, 11]);

    // Clearing the clip clears hidden notes too.
    let mut clip = trim_fixture();
    clip.trim_left(2_880);
    project.tracks[0].clips = vec![clip];
    assert!(project.clear_clip(track, 1));
    assert!(project.tracks[0].clips[0].trimmed_notes.is_empty());
}

#[test]
fn midi_left_trim_extends_with_leading_silence() {
    let original = trim_fixture();
    let mut clip = original.clone();
    clip.trim_left(960);
    assert_eq!(
        (clip.start_tick, clip.length_ticks, clip.offset_ticks),
        (960, 4_800, 0)
    );
    assert_eq!(sounding(&clip), sounding(&original));

    // Trimming in after extending still splits relative to song time.
    clip.trim_left(2_400);
    assert_eq!(sounding(&clip), vec![(60, 2_400, 1_440), (64, 3_840, 960)]);
    clip.trim_left(1_920);
    assert_eq!(sounding(&clip), sounding(&original));
}

#[test]
fn sanitize_keeps_trimmed_note_halves_linked() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let mut clip = trim_fixture();
    clip.trim_left(2_880);
    // Collide every ID with the existing track to force repair.
    clip.id = track;
    for note in clip.notes.iter_mut().chain(&mut clip.trimmed_notes) {
        note.id = if note.id == 10 { track } else { note.id };
    }
    project.tracks[0].clips = vec![clip];
    let project = project.sanitized();
    let clip = &project.tracks[0].clips[0];
    let visible = clip.notes.iter().find(|n| n.pitch == 60).unwrap();
    assert_ne!(visible.id, track);
    assert_eq!(clip.trimmed_notes[0].id, visible.id);
}

#[test]
fn automation_interpolates_with_curves_and_compiles_only_read_lanes() {
    let point = |tick, value, curve| AutomationPoint { tick, value, curve };
    let points = [
        point(960, 0.2, 0.0),
        point(1_920, 1.0, 0.6),
        point(2_880, 0.0, 0.0),
    ];
    assert_eq!(automation_value(&[], 100), None);
    assert_eq!(automation_value(&points, 0), Some(0.2));
    assert_eq!(automation_value(&points, 5_000), Some(0.0));
    let mid = automation_value(&points, 1_440).unwrap();
    assert!((mid - 0.6).abs() < 1e-4, "straight segment midpoint {mid}");
    // A positive curve starts slowly: below the straight-line midpoint.
    let bent = automation_value(&points, 2_400).unwrap();
    assert!(
        bent > 0.5 && bent < 1.0,
        "falling segment, slow start {bent}"
    );

    let mut lane = AutomationLane::default();
    assert_eq!(lane.insert_point(500, 0.5), 0);
    assert_eq!(lane.insert_point(100, 0.1), 0);
    assert_eq!(lane.insert_point(500, 0.9), 1);
    assert_eq!(lane.points.len(), 2);
    lane.points.push(point(50, f32::NAN, 0.0));
    lane.points.push(point(60, 9.0, 5.0));
    lane.sanitize(0.0..=1.5);
    assert_eq!(
        lane.points,
        vec![
            point(60, 1.5, 1.0),
            point(100, 0.1, 0.0),
            point(500, 0.9, 0.0)
        ]
    );

    let mut project = Project::demo_4bar();
    project.tracks[0].volume_automation = lane.clone();
    assert!(
        project.compile_sequence().automation.is_empty(),
        "lanes start Off"
    );
    project.tracks[0].volume_automation.enabled = true;
    let compiled = project.compile_sequence();
    assert_eq!(compiled.automation.len(), 1);
    assert_eq!(compiled.automation[0].volume, lane.points);
    assert!(compiled.automation[0].pan.is_empty());
}

#[test]
fn markers_stay_sorted_and_navigate() {
    let mut project = Project::default();
    let b = project.add_marker(3_840);
    let a = project.add_marker(0);
    assert_eq!(
        project.markers.iter().map(|m| m.id).collect::<Vec<_>>(),
        vec![a, b]
    );
    assert_eq!(project.markers[1].name, "Marker 1");
    assert!(project.rename_marker(a, "  Intro "));
    assert!(!project.rename_marker(a, "   "));
    assert_eq!(project.markers[0].name, "Intro");
    assert!(project.move_marker(a, 7_680));
    assert_eq!(project.markers.last().unwrap().id, a);
    assert_eq!(project.adjacent_marker(0, true).map(|m| m.id), Some(b));
    assert_eq!(project.adjacent_marker(7_680, false).map(|m| m.id), Some(b));
    assert_eq!(project.adjacent_marker(7_680, true), None);
    project.next_id = 1;
    project.ensure_valid_next_id();
    assert!(project.next_id > a.max(b));
    assert!(project.delete_marker(b));
    assert_eq!(project.markers.len(), 1);
}

#[test]
fn tracks_move_and_duplicate_with_fresh_ids() {
    let mut project = Project::default();
    let a = project.tracks[0].id;
    let b = project.add_track("B").unwrap();
    let c = project.add_track("C").unwrap();
    let order = |p: &Project| p.tracks.iter().map(|t| t.id).collect::<Vec<_>>();
    assert!(project.move_track(c, 0));
    assert_eq!(order(&project), vec![c, a, b]);
    assert!(project.move_track(c, 99));
    assert_eq!(order(&project), vec![a, b, c]);
    assert!(!project.move_track(c, 2));

    let clip = project.add_clip(b, "Hook", 0, 1_920).unwrap();
    project.add_note(b, clip, 60, 100, 0, 480).unwrap();
    project.track_mut(b).unwrap().armed = true;
    let copy = project.duplicate_track(b).unwrap();
    assert_eq!(order(&project), vec![a, b, copy, c]);
    let original = project.track(b).unwrap().clone();
    let dup = project.track(copy).unwrap();
    assert_eq!(dup.name, "B copy");
    assert!(!dup.armed);
    assert_eq!(dup.clips.len(), 1);
    assert_ne!(dup.clips[0].id, original.clips[0].id);
    assert_ne!(dup.clips[0].notes[0].id, original.clips[0].notes[0].id);
    assert_eq!(dup.clips[0].notes[0].pitch, 60);
    assert_eq!(dup.color, original.color);
    while project.tracks.len() < MAX_TRACKS {
        project.add_track("filler").unwrap();
    }
    assert_eq!(project.duplicate_track(a), None);
}

#[test]
fn new_tracks_step_through_colors_and_fill_gaps() {
    let mut project = Project::demo_4bar();
    let ids: Vec<u64> = (0..3)
        .map(|i| project.add_track(format!("T{i}")).unwrap())
        .collect();
    let colors = |p: &Project| p.tracks.iter().map(|t| t.color).collect::<Vec<_>>();
    // Clip IDs share the allocator, but colors still step one slot per track.
    assert_eq!(colors(&project), [Some(0), Some(1), Some(2), Some(3)]);
    assert!(project.delete_track(ids[0]));
    assert_eq!(project.add_track("Refill").unwrap(), ids[2] + 1);
    assert_eq!(project.tracks.last().unwrap().color, Some(1));
}

#[test]
fn sanitize_assigns_colors_to_older_projects() {
    let mut project = Project::demo_4bar();
    project.add_track("Second").unwrap();
    for track in &mut project.tracks {
        track.color = None;
    }
    project.tracks[1].color = Some(200);
    let project = project.sanitized();
    assert_eq!(project.tracks[0].color, Some(0));
    assert_eq!(project.tracks[1].color, Some(1));
}

#[test]
fn project_serializes_and_compiles_demo_sequence() {
    let project = Project::demo_4bar();
    let json = serde_json::to_string(&project).expect("serialize project");
    let round_trip: Project = serde_json::from_str(&json).expect("deserialize project");
    assert_eq!(project, round_trip);

    let seq = project.compile_sequence();
    assert!(!seq.events.is_empty());
    assert!(
        seq.events
            .iter()
            .all(|ev| ev.track_id == 1 && ev.note_id > 0)
    );
    assert!(seq.events.windows(2).all(|w| {
        (
            w[0].tick,
            w[0].kind.sort_order(),
            w[0].track_id,
            w[0].pitch,
            w[0].note_id,
        ) <= (
            w[1].tick,
            w[1].kind.sort_order(),
            w[1].track_id,
            w[1].pitch,
            w[1].note_id,
        )
    }));
}

#[test]
fn compile_sequence_preserves_note_and_controller_channels() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let clip = project.tracks[0].clips[0].id;
    project.track_mut(track).unwrap().clips[0].notes.clear();
    project
        .add_note_with_channel(track, clip, 60, 100, 0, 480, Some(4))
        .unwrap();
    project
        .add_control_point_with_channel(
            track,
            clip,
            MidiControlKind::ControlChange(1),
            0,
            77,
            Some(5),
        )
        .unwrap();
    let sequence = project.compile_sequence();
    assert!(sequence.events.iter().any(|event| {
        event.kind == NoteEventKind::NoteOn && event.pitch == 60 && event.channel == Some(4)
    }));
    assert!(sequence.events.iter().any(|event| {
        event.kind == NoteEventKind::NoteOff && event.pitch == 60 && event.channel == Some(4)
    }));
    assert!(sequence.control_events.iter().any(|event| {
        event.kind == MidiControlKind::ControlChange(1)
            && event.value == 77
            && event.channel == Some(5)
    }));
}

#[test]
fn project_json_round_trips_midi_channels_and_accepts_legacy_files() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let clip_id = project.tracks[0].clips[0].id;
    project.track_mut(track).unwrap().clips[0].notes[0].channel = Some(5);
    let pitch = project.tracks[0].clips[0].notes[0].pitch;
    project
        .add_control_point_with_channel(
            track,
            clip_id,
            MidiControlKind::ControlChange(1),
            0,
            99,
            Some(6),
        )
        .unwrap();

    let json = project.to_json_pretty().unwrap();
    let loaded = Project::from_json(&json).unwrap();
    let clip = loaded.clip(track, clip_id).unwrap();
    assert_eq!(
        clip.notes
            .iter()
            .find(|note| note.pitch == pitch)
            .map(|note| note.channel),
        Some(Some(5))
    );
    assert!(
        clip.control_events
            .iter()
            .any(|point| point.kind == MidiControlKind::ControlChange(1)
                && point.value == 99
                && point.channel == Some(6))
    );

    // Pre-M1 files have no channel fields: they load with `None` (track
    // default) rather than failing.
    fn strip_channels(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::Object(map) => {
                map.remove("channel");
                for value in map.values_mut() {
                    strip_channels(value);
                }
            }
            serde_json::Value::Array(items) => {
                for value in items {
                    strip_channels(value);
                }
            }
            _ => {}
        }
    }
    let mut legacy: serde_json::Value = serde_json::from_str(&json).unwrap();
    strip_channels(&mut legacy);
    let legacy = Project::from_json(&legacy.to_string()).unwrap();
    assert!(
        legacy
            .tracks
            .iter()
            .flat_map(|track| &track.clips)
            .all(|clip| clip.notes.iter().all(|note| note.channel.is_none())
                && clip
                    .control_events
                    .iter()
                    .all(|point| point.channel.is_none()))
    );
}

#[test]
fn muted_clips_compile_to_silence_and_legacy_json_defaults_new_fields() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    assert!(
        !project.compile_sequence().events.is_empty(),
        "demo project should compile events before muting"
    );
    for clip in &mut project.track_mut(track).unwrap().clips {
        clip.muted = true;
    }
    assert!(
        project.compile_sequence().events.is_empty(),
        "muted MIDI clips must produce zero compiled events"
    );

    // Legacy JSON without muted/input_trim_db/phase_invert/stereo_width/
    // master_mono (and without clip color) deserializes with defaults.
    let mut value: serde_json::Value =
        serde_json::from_str(&Project::demo_4bar().to_json_pretty().unwrap()).unwrap();
    let obj = value.as_object_mut().unwrap();
    obj.remove("master_mono");
    for track in obj["tracks"].as_array_mut().unwrap() {
        for field in ["input_trim_db", "phase_invert", "stereo_width"] {
            track.as_object_mut().unwrap().remove(field);
        }
        for clip in track["clips"].as_array_mut().unwrap() {
            let c = clip.as_object_mut().unwrap();
            c.remove("muted");
            c.remove("color");
        }
    }
    let loaded = Project::from_json(&value.to_string()).unwrap();
    assert!(!loaded.master_mono);
    let track = &loaded.tracks[0];
    assert_eq!(track.input_trim_db, 0.0);
    assert!(!track.phase_invert);
    assert_eq!(track.stereo_width, 1.0);
    assert!(track.clips.iter().all(|c| !c.muted && c.color.is_none()));
}

#[test]
fn swipe_comp_splits_clip_and_activates_take_on_middle() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let clip_id = project.tracks[0].clips[0].id;
    // Give the clip two takes with distinguishable single notes.
    let mk_take = |name: &str, pitch: u8, start: u64| MidiTake {
        name: name.to_owned(),
        notes: vec![MidiNote {
            id: 900_000 + u64::from(pitch),
            pitch,
            velocity: 100,
            start_tick: start,
            duration_ticks: 240,
            channel: None,
        }],
        control_events: Vec::new(),
    };
    {
        let clip = project.clip_mut(track, clip_id).unwrap();
        clip.takes = vec![mk_take("T1", 60, 0), mk_take("T2", 72, 2_880)];
        clip.active_take = 0;
        clip.notes = clip.takes[0].notes.clone();
    }
    let clip_start = project.clip(track, clip_id).unwrap().start_tick;
    // Comp bar 2 (ticks [clip_start+1920, +3840)) from Take 2.
    assert!(project.comp_midi_take_range(
        track,
        clip_id,
        1,
        clip_start + 1_920,
        clip_start + 3_840,
    ));
    let clips = &project.tracks[0].clips;
    assert_eq!(clips.len(), 3, "comp should split into three clips");
    assert_eq!(clips[0].active_take, 0);
    assert_eq!(clips[1].active_take, 1, "middle must carry the comped take");
    assert_eq!(clips[1].start_tick, clip_start + 1_920);
    assert_eq!(clips[1].length_ticks, 1_920);
    // Middle notes mirror Take 2's sliced note at 2880-1920=960.
    assert_eq!(clips[1].notes.len(), 1);
    assert_eq!(clips[1].notes[0].pitch, 72);
    assert_eq!(clips[1].notes[0].start_tick, 960);
    // Out-of-range comp is a no-op.
    assert!(!project.comp_midi_take_range(track, clips[0].id, 5, clip_start, clip_start + 10));
}

#[test]
fn transforms_chop_strum_scale_reverse_invert() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let clip_id = project.add_clip(track, "Transforms", 0, 7_680).unwrap();
    let note = |project: &mut Project, pitch: u8, start: u64, dur: u64| {
        project
            .add_note(track, clip_id, pitch, 100, start, dur)
            .unwrap()
    };
    let long = note(&mut project, 60, 0, 960);
    let c1 = note(&mut project, 64, 1_920, 480);
    let c2 = note(&mut project, 67, 1_920, 480);
    let c3 = note(&mut project, 72, 1_920, 480);

    // Chop the long note into 240-tick slices.
    assert_eq!(project.chop_notes(track, clip_id, &[long], 240), 1);
    {
        let clip = project.clip(track, clip_id).unwrap();
        let slices: Vec<_> = clip
            .notes
            .iter()
            .filter(|n| n.pitch == 60)
            .map(|n| (n.start_tick, n.duration_ticks))
            .collect();
        assert_eq!(slices, vec![(0, 240), (240, 240), (480, 240), (720, 240)]);
    }
    // Strum the chord upward: voices offset, ends stay at 2400.
    assert_eq!(
        project.strum_notes(track, clip_id, &[c1, c2, c3], 120),
        3 - 1
    );
    {
        let clip = project.clip(track, clip_id).unwrap();
        let by_pitch = |p: u8| {
            clip.notes
                .iter()
                .find(|n| n.pitch == p && n.start_tick >= 1_920)
                .unwrap()
        };
        assert_eq!(by_pitch(64).start_tick, 1_920);
        assert_eq!(by_pitch(67).start_tick, 2_040);
        assert_eq!(by_pitch(72).start_tick, 2_160);
        assert_eq!(by_pitch(72).end_tick(), 2_400, "ends stay aligned");
    }
    // Invert the chord about its midpoint pitch (68): 64<->72, 67->69.
    assert_eq!(project.invert_notes(track, clip_id, &[c1, c2, c3],), 3);
    {
        let clip = project.clip(track, clip_id).unwrap();
        let pitches: Vec<u8> = clip
            .notes
            .iter()
            .filter(|n| n.start_tick >= 1_920)
            .map(|n| n.pitch)
            .collect();
        assert!(pitches.contains(&72) && pitches.contains(&69) && pitches.contains(&64));
    }
    // Half-speed the long-note slices about tick 0.
    let slice_ids: Vec<u64> = project
        .clip(track, clip_id)
        .unwrap()
        .notes
        .iter()
        .filter(|n| n.start_tick >= 480)
        .map(|n| n.id)
        .collect();
    let before: Vec<u64> = slice_ids.clone();
    assert_eq!(
        project.scale_notes_time(track, clip_id, &before, 1, 2),
        before.len()
    );
    // Reverse the whole clip: span mirrors about [0, max_end].
    let all: Vec<u64> = project
        .clip(track, clip_id)
        .unwrap()
        .notes
        .iter()
        .map(|n| n.id)
        .collect();
    let span_end = project
        .clip(track, clip_id)
        .unwrap()
        .notes
        .iter()
        .map(|n| n.end_tick())
        .max()
        .unwrap();
    let first_start = project.clip(track, clip_id).unwrap().notes[0].start_tick;
    assert!(project.reverse_notes(track, clip_id, &all) > 0);
    let _ = first_start;
    let ends: Vec<u64> = project
        .clip(track, clip_id)
        .unwrap()
        .notes
        .iter()
        .map(|n| n.end_tick())
        .collect();
    assert!(ends.contains(&span_end), "span end preserved");
    // Double speed about the earliest note.
    assert!(project.scale_notes_time(track, clip_id, &[], 2, 1) > 0);
}

#[test]
fn compile_sequence_enforces_clip_bounds_and_tags_ids() {
    let clip_ok = Clip {
        pattern: None,
        trimmed_notes: Vec::new(),
        trimmed_control_events: Vec::new(),
        trim_chase_ids: Vec::new(),
        trimmed_takes: Vec::new(),
        offset_ticks: 0,
        id: 10,
        name: "Bounded".to_owned(),
        start_tick: 960,
        length_ticks: 960, // [960, 1920)
        notes: vec![
            // Starts inside clip, extends past clip end -> clamped to 1920.
            MidiNote {
                channel: None,
                id: 101,
                pitch: 60,
                velocity: 100,
                start_tick: 480,
                duration_ticks: 2_000,
            },
            // Starts exactly at clip length -> dropped.
            MidiNote {
                channel: None,
                id: 102,
                pitch: 64,
                velocity: 100,
                start_tick: 960,
                duration_ticks: 480,
            },
            // Starts past clip length -> dropped.
            MidiNote {
                channel: None,
                id: 103,
                pitch: 67,
                velocity: 100,
                start_tick: 1_200,
                duration_ticks: 480,
            },
        ],
        control_events: vec![
            MidiControlPoint {
                channel: None,
                id: 201,
                tick: 240,
                kind: MidiControlKind::ControlChange(64),
                value: 127,
            },
            // At clip length: dropped by compile (window is [0, length)).
            MidiControlPoint {
                channel: None,
                id: 202,
                tick: 960,
                kind: MidiControlKind::PitchBend,
                value: 4096,
            },
        ],
        looped: false,
        loop_length_ticks: None,
        takes: Vec::new(),
        active_take: 0,
        sources: Vec::new(),
        muted: false,
        color: None,
    };
    let clip_empty = Clip {
        pattern: None,
        trimmed_notes: Vec::new(),
        trimmed_control_events: Vec::new(),
        trim_chase_ids: Vec::new(),
        trimmed_takes: Vec::new(),
        offset_ticks: 0,
        id: 11,
        name: "Zero".to_owned(),
        start_tick: 0,
        length_ticks: 0,
        notes: vec![MidiNote {
            channel: None,
            id: 104,
            pitch: 72,
            velocity: 100,
            start_tick: 0,
            duration_ticks: 480,
        }],
        control_events: Vec::new(),
        looped: false,
        loop_length_ticks: None,
        takes: Vec::new(),
        active_take: 0,
        sources: Vec::new(),
        muted: false,
        color: None,
    };

    let mut project = Project::demo_4bar();
    project.tracks = vec![Shared::new(Track {
        id: 42,
        name: "Track 42".to_owned(),
        volume: 1.0,
        pan: 0.0,
        muted: false,
        solo: false,
        armed: false,
        monitor_input: true,
        patch: SynthPatch::default(),
        filter: FilterParams::default(),
        clips: vec![clip_ok, clip_empty],
        take_versions: Default::default(),
        audio_clips: Vec::new(),
        frozen: None,
        clap_instrument: None,
        clap_effects: Vec::new(),
        legacy_clap_effect: None,
        kind: TrackKind::Instrument,
        output_bus: None,
        hardware_output: None,
        automation_mode: None,
        vca: None,
        edit_group: 0,
        folder: String::new(),
        lane_height: None,
        sends: Vec::new(),
        send_automation: Vec::new(),
        color: Some(0),
        volume_automation: AutomationLane::default(),
        pan_automation: AutomationLane::default(),
        param_automation: Vec::new(),
        input_trim_db: 0.0,
        phase_invert: false,
        stereo_width: 1.0,
        modulators: Vec::new(),
        note_fx: Vec::new(),
        midi_input_port: None,
        midi_input_channel: None,
        midi_output_port: None,
        midi_output_channel: 0,
        input_source: TrackInputSource::Midi,
    })];

    let seq = project.compile_sequence();
    assert_eq!(seq.events.len(), 2);
    assert_eq!(
        seq.events[0],
        NoteEvent {
            channel: None,
            tick: 1_440,
            kind: NoteEventKind::NoteOn,
            track_id: 42,
            note_id: 101,
            pitch: 60,
            velocity: 100,
        }
    );
    assert_eq!(
        seq.events[1],
        NoteEvent {
            channel: None,
            tick: 1_920,
            kind: NoteEventKind::NoteOff,
            track_id: 42,
            note_id: 101,
            pitch: 60,
            velocity: 0,
        }
    );
    // Only the in-range sustain point compiles, offset by the clip start;
    // the bend at exactly clip length is dropped.
    assert_eq!(
        seq.control_events,
        vec![crate::ControlEvent {
            channel: None,
            tick: 1_200,
            track_id: 42,
            kind: MidiControlKind::ControlChange(64),
            value: 127,
        }]
    );
}

#[test]
fn project_allocate_id_is_globally_unique_and_edit_helpers_work() {
    use std::collections::HashSet;

    let mut project = Project::demo_4bar();
    let mut seen_ids = HashSet::new();
    for track in &project.tracks {
        assert!(seen_ids.insert(track.id));
        for clip in &track.clips {
            assert!(seen_ids.insert(clip.id));
            for note in &clip.notes {
                assert!(seen_ids.insert(note.id));
            }
        }
    }

    let t2 = project.add_track("Bassline").unwrap();
    assert!(seen_ids.insert(t2));
    let c2 = project.add_clip(t2, "Verse Clip", 960, 3_840).unwrap();
    assert!(seen_ids.insert(c2));
    let n1 = project.add_note(t2, c2, 200, 255, 0, 0).unwrap();
    assert!(seen_ids.insert(n1));

    // Verify clamping on add_note.
    let note = &project.clip(t2, c2).unwrap().notes[0];
    assert_eq!(note.pitch, 127);
    assert_eq!(note.velocity, 127);
    assert_eq!(note.duration_ticks, 1);

    // Move, resize, velocity, transpose, delete, and clip operations.
    assert!(project.move_note(t2, c2, n1, 480, 60));
    assert!(!project.move_note(t2, c2, n1, 480, 60)); // idempotent
    assert!(project.resize_note(t2, c2, n1, 960));
    assert!(project.set_note_velocity(t2, c2, n1, 90));
    assert!(project.transpose_clip(t2, c2, -12));
    assert_eq!(project.clip(t2, c2).unwrap().notes[0].pitch, 48);

    assert!(project.move_clip(t2, c2, 1_920));
    assert!(project.resize_clip(t2, c2, 7_680));
    assert_eq!(project.clip(t2, c2).unwrap().start_tick, 1_920);
    assert_eq!(project.clip(t2, c2).unwrap().length_ticks, 7_680);

    assert_eq!(project.delete_notes(t2, c2, &[n1]), 1);
    assert!(project.clip(t2, c2).unwrap().notes.is_empty());
    assert!(project.delete_clip(t2, c2));
    assert!(project.track(t2).unwrap().clips.is_empty());
}

#[test]
fn ensure_valid_next_id_recovers_stale_counter_and_compile_includes_muted_tracks() {
    let mut project = Project::demo_4bar();
    project.next_id = 1; // Simulate stale/missing deserialized counter.
    project.ensure_valid_next_id();
    assert!(project.next_id >= 43);

    // Verify FilterParams and MasterDelayParams sanitize NaNs and extremes.
    let bad_filter = FilterParams {
        enabled: true,
        cutoff_hz: f32::NAN,
        resonance: 9.0,
        ..FilterParams::DEFAULT
    }
    .sanitized();
    assert_eq!(bad_filter.cutoff_hz, 8_000.0);
    assert_eq!(bad_filter.resonance, 0.95);

    let bad_delay = MasterDelayParams {
        enabled: true,
        time_ms: 5_000.0,
        feedback: f32::INFINITY,
        mix: -1.0,
    }
    .sanitized();
    assert_eq!(bad_delay.time_ms, 1_500.0);
    assert_eq!(bad_delay.feedback, 0.35);
    assert_eq!(bad_delay.mix, 0.0);

    // Muted tracks still compile into SequenceData so RT mixer handles Mute/Solo click-free.
    project.tracks[0].muted = true;
    let seq = project.compile_sequence();
    assert!(!seq.events.is_empty());
}

#[test]
fn project_json_round_trip_sanitizes_and_resets_playing() {
    let mut project = Project::demo_4bar();
    project.transport.playing = true;
    project.transport.bpm = 999.0;
    project.master_volume = 5.0;
    project.tracks[0].pan = -4.0;
    project.tracks[0].clips[0].notes[0].velocity = 200;
    project.next_id = 1;

    let json = project.to_json_pretty().expect("serialize pretty");
    let loaded = Project::from_json(&json).expect("deserialize + sanitize");
    assert!(!loaded.transport.playing);
    assert_eq!(loaded.transport.bpm, 300.0);
    assert_eq!(loaded.master_volume, 1.5);
    assert_eq!(loaded.tracks[0].pan, -1.0);
    assert_eq!(loaded.tracks[0].clips[0].notes[0].velocity, 127);
    assert!(loaded.next_id >= 43);
}

#[test]
fn track_rename_and_delete_prevent_removing_last_track() {
    let mut project = Project::demo_4bar();
    let t1 = project.tracks[0].id;
    assert!(!project.delete_track(t1)); // Cannot delete the only remaining track.

    assert!(project.rename_track(t1, "  Warm Pad  "));
    assert_eq!(project.tracks[0].name, "Warm Pad");
    assert!(!project.rename_track(t1, "   ")); // Ignores blank rename.

    let t2 = project.add_track("Bass").unwrap();
    assert_eq!(project.tracks.len(), 2);
    assert!(project.delete_track(t1));
    assert_eq!(project.tracks.len(), 1);
    assert_eq!(project.tracks[0].id, t2);
    assert!(!project.delete_track(t2));
}

#[test]
fn deleting_env_follower_source_keeps_dangling_id_for_silence() {
    let mut project = Project::demo_4bar();
    let follower_track = project.tracks[0].id;
    let source = project.add_track("Source").unwrap();
    project.track_mut(follower_track).unwrap().modulators = vec![TrackModulator {
        source: ModSource::EnvFollower {
            source_track_id: Some(source),
            attack_ms: 1.0,
            release_ms: 10.0,
        },
        targets: vec![],
    }];
    assert!(project.delete_track(source));
    // The id is kept (dangling): the engine reads a missing source as
    // silence. Clearing to `None` would mean self-following instead.
    let source = project.track(follower_track).unwrap().modulators[0].source;
    assert!(matches!(
        source,
        ModSource::EnvFollower {
            source_track_id: Some(_),
            ..
        }
    ));
}

#[test]
fn return_track_does_not_shield_the_last_instrument_track() {
    let mut project = Project::demo_4bar();
    let only = project.tracks[0].id;
    let reverb = project.add_return_track("Reverb").unwrap();
    assert_eq!(project.tracks.len(), 2);
    // The return track does not count as the project's instrument track.
    assert!(!project.delete_track(only));
    // ...but the return itself can always go.
    assert!(project.delete_track(reverb));
    assert!(!project.delete_track(only));
}

#[test]
fn full_midi_import_preserves_controller_only_performance_timing() {
    let signature = |numerator, denominator| TimeSignature {
        numerator,
        denominator,
    };
    let mut source = Project::default();
    source.tracks.clear();
    source.transport.bpm = 118.0;
    source.transport.time_signature = signature(5, 8);
    source.tempo_points = vec![TempoPoint {
        tick: 9600,
        bpm: 101.0,
    }];
    source.signature_points = vec![crate::SignaturePoint {
        tick: 9600,
        signature: signature(4, 4),
    }];
    let track = source.add_track("Incoming part").unwrap();
    let clip = source.add_clip(track, "Phrase", 0, 10_000).unwrap();
    source.add_note(track, clip, 64, 79, 9600, 120).unwrap();
    let imported =
        crate::import_midi_bytes(&crate::export_project_to_midi_bytes(&source).unwrap()).unwrap();

    let mut project = Project::default();
    project.tracks.clear();
    project.transport.bpm = 76.0;
    project.transport.time_signature = signature(3, 4);
    let track = project.add_track("Expression").unwrap();
    let clip = project.add_clip(track, "Clock", 0, 3840).unwrap();
    for (tick, value) in [(0, 64), (960, 97), (1920, 73)] {
        project
            .add_control_point(track, clip, MidiControlKind::ControlChange(11), tick, value)
            .unwrap();
    }
    let mut empty = project.clone();
    empty.clip_mut(track, clip).unwrap().control_events.clear();
    let mut project = Project::from_json(&project.to_json_pretty().unwrap()).unwrap();
    let transport = project.tempo_map();
    let meter = project.signature_map();
    let before_clip = project.clip(track, clip).unwrap().clone();
    let created = project.import_midi(imported.clone());
    assert_eq!(created.len(), 1);
    assert_eq!(project.tempo_map(), transport);
    assert_eq!(project.signature_map(), meter);
    assert_eq!(project.clip(track, clip), Some(&before_clip));
    assert_eq!(project.track(created[0]).unwrap().clips[0].notes.len(), 1);

    // A truly empty setup should still use the complete incoming conductor.
    assert_eq!(empty.import_midi(imported.clone()).len(), 1);
    assert_eq!(empty.transport.bpm, imported.bpm.unwrap());
    assert_eq!(
        empty.transport.time_signature,
        imported.time_signature.unwrap()
    );
    assert_eq!(empty.tempo_points, imported.tempo_points);
    assert_eq!(empty.signature_points, imported.signature_points);
}

#[test]
fn midi_import_keeps_tempo_when_project_has_audio_but_no_notes() {
    use crate::midi::{ImportedMidi, ImportedMidiTrack};

    let imported = || ImportedMidi {
        bpm: Some(90.0),
        tempo_points: Vec::new(),
        signature_points: Vec::new(),
        time_signature: None,
        tracks: vec![ImportedMidiTrack {
            name: "Imported".to_owned(),
            notes: Vec::new(),
            control_events: Vec::new(),
            source_content_ticks: 3_840,
            length_ticks: 3_840,
        }],
    };

    // Audio-only project: tempo, clip length, and fades all stay intact.
    let mut project = Project::demo_4bar();
    for track in &mut project.tracks {
        for clip in &mut track.clips {
            clip.notes.clear();
        }
    }
    let track_id = project.tracks[0].id;
    let audio_id = project
        .add_audio_clip(track_id, "Take", "take.wav", 0, 3_840)
        .unwrap();
    let clip = project.audio_clip_mut(track_id, audio_id).unwrap();
    clip.fade_in_ticks = 240;
    clip.fade_out_ticks = 480;
    let bpm_before = project.transport.bpm;

    let created = project.import_midi(imported());
    assert_eq!(created.len(), 1);
    assert_eq!(project.transport.bpm, bpm_before);
    let clip = project.audio_clip(track_id, audio_id).unwrap();
    assert_eq!(clip.length_ticks, 3_840);
    assert_eq!((clip.fade_in_ticks, clip.fade_out_ticks), (240, 480));

    // Control: with no musical content at all, the imported tempo is adopted.
    let mut empty = Project::demo_4bar();
    for track in &mut empty.tracks {
        for clip in &mut track.clips {
            clip.notes.clear();
        }
    }
    empty.import_midi(imported());
    assert_eq!(empty.transport.bpm, 90.0);
}

#[test]
fn sanitized_recovers_empty_tracks_zero_and_duplicate_ids() {
    let mut empty_proj = Project::demo_4bar();
    empty_proj.tracks.clear();
    empty_proj.next_id = 0;
    let recovered = empty_proj.sanitized();
    assert_eq!(recovered.tracks.len(), 1);
    assert!(recovered.tracks[0].id >= 1);
    assert!(recovered.next_id > recovered.tracks[0].id);

    // Corrupt track/clip/note/audio-clip IDs with zeros and duplicates.
    let mut corrupt = Project::demo_4bar();
    let t2 = corrupt.add_track("Dup Track").unwrap();
    let ac1 = corrupt
        .add_audio_clip(t2, "Sample", "kick.wav", 0, 0)
        .unwrap();
    let ac2 = corrupt
        .add_audio_clip(t2, "Sample 2", "snare.wav", 960, 1920)
        .unwrap();
    let _ = (ac1, ac2);

    corrupt.tracks[0].id = 0;
    corrupt.tracks[1].id = 5;
    corrupt.tracks[0].clips[0].id = 5; // collides with track 2
    corrupt.tracks[0].clips[0].notes[0].id = 0;
    corrupt.tracks[0].clips[0].notes[1].id = 5;
    corrupt.tracks[1].audio_clips[0].id = 0;
    corrupt.tracks[1].audio_clips[1].id = 5;
    corrupt.next_id = 1;

    let clean = corrupt.sanitized();
    let mut seen = HashSet::new();
    for t in &clean.tracks {
        assert!(t.id >= 1 && seen.insert(t.id));
        for c in &t.clips {
            assert!(c.id >= 1 && seen.insert(c.id));
            for n in &c.notes {
                assert!(n.id >= 1 && seen.insert(n.id));
            }
        }
        for ac in &t.audio_clips {
            assert!(ac.id >= 1 && seen.insert(ac.id));
            assert!(ac.length_ticks >= 1);
        }
    }
    assert!(seen.iter().all(|&id| clean.next_id > id));
}

#[test]
fn audio_clip_json_round_trip_and_backward_compatibility() {
    let mut project = Project::demo_4bar();
    let t1 = project.tracks[0].id;
    let ac_id = project
        .add_audio_clip(t1, "Vocal", "samples/vocal.wav", 960, 3_840)
        .unwrap();
    project.audio_clip_mut(t1, ac_id).unwrap().offset_secs = -2.0;
    project.audio_clip_mut(t1, ac_id).unwrap().gain = 9.0;

    let json = project.to_json_pretty().unwrap();
    let loaded = Project::from_json(&json).unwrap();
    let loaded_ac = loaded.audio_clip(t1, ac_id).unwrap();
    assert_eq!(loaded_ac.name, "Vocal");
    assert_eq!(loaded_ac.file_path, "samples/vocal.wav");
    assert_eq!(loaded_ac.offset_secs, 0.0);
    assert_eq!(loaded_ac.gain, 2.0);

    // Deserialize a Milestone 5A JSON payload that omits `"audio_clips"`.
    let legacy_json = r#"{
            "name": "Legacy",
            "transport": {
                "playing": false,
                "bpm": 120.0,
                "loop_region": { "start_tick": 0, "end_tick": 15360, "enabled": true },
                "time_signature": { "numerator": 4, "denominator": 4 },
                "playhead_tick": 0
            },
            "tracks": [{
                "id": 1,
                "name": "Legacy Track",
                "volume": 0.8,
                "pan": 0.0,
                "muted": false,
                "solo": false,
                "patch": {
                    "waveform": "Saw",
                    "adsr": { "attack_secs": 0.01, "decay_secs": 0.1, "sustain_level": 0.7, "release_secs": 0.2 },
                    "gain": 0.25
                },
                "clips": []
            }]
        }"#;
    let legacy = Project::from_json(legacy_json).expect("legacy 5A json must deserialize");
    assert!(legacy.tracks[0].audio_clips.is_empty());
}

#[test]
fn audio_clip_edit_helpers_work_and_clamp_properly() {
    let mut project = Project::demo_4bar();
    let t1 = project.tracks[0].id;
    let ac = project
        .add_audio_clip(t1, "Loop", "loop.wav", 0, 3_840)
        .unwrap();

    assert!(project.move_audio_clip(t1, ac, 1_920));
    assert!(!project.move_audio_clip(t1, ac, 1_920));
    assert!(project.resize_audio_clip(t1, ac, 0)); // clamped >= 1
    assert_eq!(project.audio_clip(t1, ac).unwrap().length_ticks, 1);

    assert!(project.set_audio_clip_gain(t1, ac, 5.0)); // clamped to 2.0
    assert_eq!(project.audio_clip(t1, ac).unwrap().gain, 2.0);
    assert!(!project.set_audio_clip_gain(t1, ac, 2.0));

    assert!(project.delete_audio_clip(t1, ac));
    assert!(project.audio_clip(t1, ac).is_none());
}

#[test]
fn clap_plugin_config_round_trip_and_sanitization() {
    let mut project = Project::demo_4bar();
    project.tracks[0].clap_instrument = Some(ClapPluginConfig {
        uid: 0,
        bundle_path: "plugins/synth.clap".to_owned(),
        plugin_id: "org.example.synth".to_owned(),
        plugin_name: "Example Synth".to_owned(),
        bypassed: false,
        isolated: false,
        state_blob: vec![1, 2, 3, 4].into(),
        sidechain_track_id: None,
    });
    project.tracks[0].clap_effects = vec![ClapPluginConfig {
        uid: 0,
        bundle_path: "   ".to_owned(),
        plugin_id: "invalid".to_owned(),
        plugin_name: "Invalid".to_owned(),
        bypassed: true,
        isolated: false,
        state_blob: Default::default(),
        sidechain_track_id: None,
    }];

    let json = project.to_json_pretty().unwrap();
    let parsed = Project::from_json(&json).unwrap();
    assert!(parsed.tracks[0].clap_instrument.is_some());
    assert_eq!(
        parsed.tracks[0]
            .clap_instrument
            .as_ref()
            .unwrap()
            .state_blob
            .as_ref(),
        &[1, 2, 3, 4]
    );
    assert!(parsed.tracks[0].clap_effects.is_empty());
}

#[test]
fn param_lanes_follow_their_plugins_and_drop_when_the_slot_is_gone() {
    let mut project = Project::demo_4bar();
    let fx = |id: &str| ClapPluginConfig {
        bundle_path: "builtin:overdaw".to_owned(),
        plugin_id: id.to_owned(),
        ..Default::default()
    };
    let lane = |slot: u8, param_id: u32| ParamLane {
        plugin_uid: 0,
        slot,
        param_id,
        name: format!("P{param_id}"),
        min: 0.0,
        max: 24.0,
        stepped: false,
        lane: AutomationLane {
            enabled: true,
            points: vec![AutomationPoint {
                tick: 0,
                value: 2.0,
                curve: 0.0,
            }],
        },
    };
    let track = &mut project.tracks[0];
    track.clap_effects = vec![fx("a"), fx("b")];
    // Slot 0 (no instrument), a duplicate, and slot 3 (no third effect) are dropped.
    track.param_automation = vec![lane(1, 5), lane(2, 1), lane(1, 5), lane(0, 1), lane(3, 1)];
    let mut project = project.sanitized();
    let track = &mut project.tracks[0];
    assert_eq!(
        track
            .param_automation
            .iter()
            .map(|p| (p.slot, p.param_id))
            .collect::<Vec<_>>(),
        vec![(1, 5), (2, 1)]
    );
    assert_eq!(
        track.param_automation[0].lane.points[0].value, 1.0,
        "values clamp to 0..=1"
    );
    assert!((track.param_automation[0].denormalize(0.5) - 12.0).abs() < 1e-9);

    // Removing effect 1 (slot 1) drops its lane and shifts slot 2 down.
    track.clap_effects.remove(0);
    project.normalize_plugin_refs();
    let track = &mut project.tracks[0];
    assert_eq!(
        track
            .param_automation
            .iter()
            .map(|p| (p.slot, p.param_id))
            .collect::<Vec<_>>(),
        vec![(1, 1)]
    );

    let sequence = project.compile_sequence();
    assert_eq!(sequence.automation[0].params.len(), 1);
    assert!((sequence.automation[0].params[0].value_at(0).unwrap() - 24.0).abs() < 1e-9);
}

#[test]
fn single_effect_projects_load_into_the_effect_chain() {
    let mut json: serde_json::Value =
        serde_json::from_str(&Project::demo_4bar().to_json_pretty().unwrap()).unwrap();
    let track = json["tracks"][0].as_object_mut().unwrap();
    track.remove("clap_effects");
    track.remove("kind");
    track.remove("sends");
    track.insert(
        "clap_effect".into(),
        serde_json::json!({ "bundle_path": "builtin:overdaw", "plugin_id": "org.overdaw.chorus" }),
    );
    let project = Project::from_json(&json.to_string()).unwrap();
    let effects = &project.tracks[0].clap_effects;
    assert_eq!(effects.len(), 1);
    assert_eq!(effects[0].plugin_id, "org.overdaw.chorus");
    let saved = project.to_json_pretty().unwrap();
    assert!(
        !saved.contains("\"clap_effect\""),
        "the legacy field is not written back"
    );
}

#[test]
fn diamond_routing_is_not_mistaken_for_a_cycle() {
    let mut project = Project::demo_4bar();
    let g1 = project.add_group_track("G1").unwrap();
    let g2 = project.add_group_track("G2").unwrap();
    let r1 = project.add_return_track("R1").unwrap();
    let r2 = project.add_return_track("R2").unwrap();
    let r3 = project.add_return_track("R3").unwrap();
    let track = project.tracks[0].id;
    assert!(project.set_output_bus(g1, Some(g2)));
    assert!(project.set_output_bus(r1, Some(r2)));
    assert!(project.set_output_bus(r2, Some(r3)));
    for bus in [g1, g2] {
        for ret in [r1, r2, r3] {
            assert!(project.set_send_level(bus, ret, 0.5));
        }
    }
    // Both groups fan out to the same return chain: acyclic, but a
    // DFS without a visited set exhausts its pop budget and reports a
    // false cycle.
    assert!(
        project.set_output_bus(track, Some(g1)),
        "valid diamond graph must not be rejected"
    );
    assert!(project.set_send_level(track, r1, 0.5));
    let clean = project.sanitized();
    assert_eq!(clean.track(track).unwrap().output_bus, Some(g1));
    assert_eq!(clean.track(g1).unwrap().output_bus, Some(g2));
    assert_eq!(clean.track(r1).unwrap().output_bus, Some(r2));
    assert_eq!(clean.track(r2).unwrap().output_bus, Some(r3));
}

#[test]
fn send_that_closes_a_return_group_loop_is_rejected() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let group = project.add_group_track("Bus").unwrap();
    let ret = project.add_return_track("Return").unwrap();
    assert!(project.set_send_level(track, ret, 0.5));
    assert!(project.set_output_bus(ret, Some(group)));
    assert!(
        !project.set_send_level(group, ret, 0.5),
        "group -> return would close return -> group"
    );
    assert_eq!(project.track(group).unwrap().send_level(ret), 0.0);
    assert!(!project.send_targets(group).contains(&ret));
    assert!(project.send_targets(track).contains(&ret));
    // Zero always removes/allows: it carries no signal.
    assert!(project.set_send_level(group, ret, 0.0));
}

#[test]
fn sends_only_target_return_tracks_and_are_dropped_with_them() {
    let mut project = Project::demo_4bar();
    let lead = project.tracks[0].id;
    let other = project.add_track("Other").unwrap();
    let reverb = project.add_return_track("Reverb").unwrap();
    assert!(project.track(reverb).unwrap().is_return());
    assert!(project.add_clip(reverb, "nope", 0, 960).is_none());
    assert!(
        !project.set_send_level(lead, other, 0.5),
        "sends need a return target"
    );
    assert!(!project.set_send_level(reverb, reverb, 0.5));
    assert!(project.set_send_level(lead, reverb, 0.4));
    assert_eq!(project.track(lead).unwrap().send_level(reverb), 0.4);
    assert!(project.set_send_level(lead, reverb, 0.0));
    assert!(project.track(lead).unwrap().sends.is_empty());

    project.set_send_level(lead, reverb, 2.0);
    assert_eq!(project.track(lead).unwrap().send_level(reverb), 1.0);
    let reloaded = Project::from_json(&project.to_json_pretty().unwrap()).unwrap();
    assert_eq!(reloaded.track(lead).unwrap().send_level(reverb), 1.0);

    for n in 0..MAX_RETURNS {
        let _ = project.add_return_track(format!("R{n}"));
    }
    assert_eq!(project.return_count(), MAX_RETURNS);
    assert!(project.delete_track(reverb));
    assert!(project.track(lead).unwrap().sends.is_empty());
}

#[test]
fn transpose_notes_affects_only_selected_notes_and_clamps() {
    let mut project = Project::demo_4bar();
    let t1 = project.tracks[0].id;
    let c1 = project.add_clip(t1, "Chord", 0, 3_840).unwrap();
    let n1 = project.add_note(t1, c1, 60, 100, 0, 480).unwrap();
    let n2 = project.add_note(t1, c1, 64, 100, 0, 480).unwrap();
    let n3 = project.add_note(t1, c1, 127, 100, 0, 480).unwrap();

    assert!(project.transpose_notes(t1, c1, &[n1, n3], 2));
    let clip = project.clip(t1, c1).unwrap();
    assert_eq!(clip.notes.iter().find(|n| n.id == n1).unwrap().pitch, 62);
    assert_eq!(clip.notes.iter().find(|n| n.id == n2).unwrap().pitch, 64);
    assert_eq!(clip.notes.iter().find(|n| n.id == n3).unwrap().pitch, 127);
}

#[test]
fn track_armed_and_monitor_input_deserialize_backward_compatibly() {
    let project = Project::demo_4bar();
    let mut value: serde_json::Value =
        serde_json::from_str(&project.to_json_pretty().unwrap()).unwrap();
    let obj = value["tracks"][0].as_object_mut().unwrap();
    obj.remove("armed");
    obj.remove("monitor_input");
    let loaded = Project::from_json(&value.to_string()).unwrap();
    assert!(!loaded.tracks[0].armed);
    assert!(loaded.tracks[0].monitor_input);
}

#[test]
fn project_copies_share_every_track_they_do_not_change() {
    let mut project = Project::demo_4bar();
    let second = project.add_track("Second").unwrap();
    let snapshot = project.clone();
    project.track_mut(second).unwrap().volume = 0.25;
    assert!(Shared::ptr_eq(&project.tracks[0], &snapshot.tracks[0]));
    assert!(!Shared::ptr_eq(&project.tracks[1], &snapshot.tracks[1]));
    assert!((snapshot.tracks[1].volume - 1.0).abs() < f32::EPSILON);
}

#[test]
fn looped_audio_clip_length_preserves_duration_and_retime_scales_loop() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let id = project
        .add_audio_clip(track, "Loop", "loop.wav", 0, 1_920)
        .unwrap();
    {
        let clip = project.audio_clip_mut(track, id).unwrap();
        clip.looped = true;
        clip.loop_length_ticks = Some(960);
        clip.source_window_secs = Some(2.0);
        clip.follow_tempo = true;
    }
    // Extending a looped clip adds repetitions; the window is unchanged.
    project
        .audio_clip_mut(track, id)
        .unwrap()
        .set_length_ticks(5_760);
    let clip = project.audio_clip(track, id).unwrap();
    assert_eq!(clip.source_window_secs, Some(2.0));
    assert_eq!(clip.length_ticks, 5_760);
    assert_eq!(clip.loop_length_ticks, Some(960));

    // Canonical loop duration is ONE cycle: 960 ticks at 120 BPM is
    // 0.5 s. A tempo change halves the cycle (and the total length at
    // the same repetition count), preserving the loop count.
    let clip = project.audio_clip_mut(track, id).unwrap();
    clip.follow_tempo = false;
    clip.source_window_secs = Some(0.5);
    clip.length_ticks = 1_920;
    clip.loop_length_ticks = Some(960);
    clip.retime(&TempoMap::constant(120.0), &TempoMap::constant(60.0), 0);
    assert_eq!(clip.length_ticks, 960);
    assert_eq!(clip.loop_length_ticks, Some(480));
    assert_eq!(clip.source_window_secs, Some(0.5));
}

#[test]
fn looped_audio_move_preserves_length_and_repetitions() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let id = project
        .add_audio_clip(track, "Loop", "loop.wav", 0, 15_360)
        .unwrap();
    {
        let clip = project.audio_clip_mut(track, id).unwrap();
        clip.looped = true;
        clip.loop_length_ticks = Some(3_840);
        clip.source_window_secs = Some(2.0);
        clip.follow_tempo = false;
    }
    assert!(project.move_audio_clip(track, id, 240));
    let clip = project.audio_clip(track, id).unwrap();
    assert_eq!(clip.start_tick, 240);
    assert_eq!(clip.length_ticks, 15_360);
    assert_eq!(clip.loop_length_ticks, Some(3_840));
    assert_eq!(clip.source_window_secs, Some(2.0));

    // Tempo change 120 -> 60 halves cycle and total length (4 reps kept).
    let clip = project.audio_clip_mut(track, id).unwrap();
    clip.retime(
        &TempoMap::constant(120.0),
        &TempoMap::constant(60.0),
        clip.start_tick,
    );
    assert_eq!(clip.loop_length_ticks, Some(1_920));
    assert_eq!(clip.length_ticks, 7_680);
    assert_eq!(clip.source_window_secs, Some(2.0));
}

#[test]
fn warped_split_offset_follows_the_warp_curve() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let id = project
        .add_audio_clip(track, "Warp", "w.wav", 0, 1_920)
        .unwrap();
    {
        let clip = project.audio_clip_mut(track, id).unwrap();
        clip.source_window_secs = Some(1.0);
        clip.warp_markers = vec![WarpMarker {
            source_secs: 0.75,
            offset_ticks: 960,
        }];
    }
    let ids = project.split_audio_clip(track, id, 960).unwrap();
    assert_eq!(ids.len(), 2);
    let right = project.audio_clip(track, ids[1]).unwrap();
    assert!(
        (right.offset_secs - 0.75).abs() < 1e-9,
        "right half starts at the warp pin, got {}",
        right.offset_secs
    );
}

#[test]
fn section_insert_preserves_looped_midi_repetitions() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let id = project.add_clip(track, "Loop", 0, 7_680).unwrap();
    project.add_note(track, id, 60, 100, 0, 240).unwrap();
    project.add_note(track, id, 64, 100, 960, 240).unwrap();
    {
        let clip = project.clip_mut(track, id).unwrap();
        clip.looped = true;
        clip.loop_length_ticks = Some(1_920);
    }
    project.insert_time(1_920, 960);
    let clips: Vec<_> = project
        .track(track)
        .unwrap()
        .clips
        .iter()
        .filter(|c| c.name == "Loop")
        .collect();
    assert_eq!(clips.len(), 2);
    assert_eq!(clips[0].notes.len(), 2, "first cycle survives left");
    assert_eq!(clips[1].start_tick, 2_880);
    assert_eq!(
        clips[1]
            .notes
            .iter()
            .map(|n| (n.start_tick, n.pitch))
            .collect::<Vec<_>>(),
        vec![
            (0, 60),
            (960, 64),
            (1920, 60),
            (2880, 64),
            (3840, 60),
            (4800, 64)
        ],
        "right half keeps cycles 2-4"
    );
}

#[test]
fn materialize_loop_refuses_an_over_cap_expansion_without_mutating() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let cycle = 960;
    let clip = project.add_clip(track, "Huge loop", 0, cycle).unwrap();
    for i in 0..300_u64 {
        project
            .add_note(track, clip, (i % 128) as u8, 100, i % cycle, 120)
            .unwrap();
    }
    let clip = project.clip_mut(track, clip).unwrap();
    clip.looped = true;
    clip.loop_length_ticks = Some(cycle);
    clip.length_ticks = cycle * 1_000; // 300k notes after expansion, over the cap
    let mut next = 10_000;
    assert!(!clip.materialize_loop(&mut || {
        let id = next;
        next += 1;
        id
    }));
    assert_eq!(clip.notes.len(), 300, "refusal must not consume the notes");
    assert!(clip.looped, "refusal must leave the clip looped");
    assert_eq!(clip.length_ticks, cycle * 1_000);

    // Even if the destination is clear, snapshotting the source would
    // require expanding this loop. The entire edit must be refused.
    let before = project.clone();
    assert!(!project.copy_time_to(0, cycle, cycle * 2_000));
    assert_eq!(project, before);
}

#[test]
fn copy_time_outside_frozen_render_makes_the_copied_audio_audible() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let id = project
        .add_audio_clip(track, "Source", "source.wav", 0, 960)
        .unwrap();
    let mut frozen = project.audio_clip(track, id).unwrap().clone();
    frozen.id = project.allocate_id();
    project.track_mut(track).unwrap().frozen = Some(frozen);

    assert!(project.copy_time_to(0, 960, 3_840));
    let track = project.track(track).unwrap();
    assert!(!track.is_frozen());
    assert!(
        track
            .playback_audio_clips()
            .iter()
            .any(|c| c.start_tick == 3_840)
    );
}

#[test]
fn split_refuses_when_the_cut_is_past_the_materialized_length() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let cycle = 960_u64;
    let clip = project.add_clip(track, "Past cap", 0, cycle).unwrap();
    project.add_note(track, clip, 60, 100, 0, 120).unwrap();
    let clip_ref = project.clip_mut(track, clip).unwrap();
    clip_ref.looped = true;
    clip_ref.loop_length_ticks = Some(cycle);
    clip_ref.length_ticks = cycle * 5_000;

    // The pre-materialization length accepts this cut; the 4096-cycle clamp
    // does not. The split must refuse instead of underflowing.
    assert_eq!(project.split_midi_clip(track, clip, cycle * 4_500), None);
    let clip = project.clip(track, clip).unwrap();
    assert!(clip.looped);
    assert_eq!(clip.length_ticks, cycle * 5_000);
    assert_eq!(clip.notes.len(), 1);
}

#[test]
fn half_speed_looped_note_compiles_at_scaled_length() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let id = project.add_clip(track, "Loop", 0, 3_840).unwrap();
    let note = project.add_note(track, id, 60, 100, 0, 600).unwrap();
    {
        let clip = project.clip_mut(track, id).unwrap();
        clip.looped = true;
        clip.loop_length_ticks = Some(960);
    }
    assert_eq!(project.scale_notes_time(track, id, &[note], 2, 1), 1);
    let clip = project.clip(track, id).unwrap();
    assert_eq!(clip.loop_length_ticks, Some(1_920));
    assert_eq!(clip.notes[0].duration_ticks, 1_200);
    let seq = project.compile_sequence();
    let offs: Vec<u64> = seq
        .events
        .iter()
        .filter(|event| {
            event.track_id == track && event.kind == NoteEventKind::NoteOff && event.pitch == 60
        })
        .map(|event| event.tick)
        .collect();
    assert!(
        offs.contains(&1_200),
        "first repetition ends at the scaled duration: {offs:?}"
    );
}

#[test]
fn looped_trim_allocates_globally_unique_ids() {
    // Audit #11: materialised repeats used a clip-local counter that
    // could mint IDs already used by another track.
    let mut project = Project::demo_4bar();
    let first_track = project.tracks[0].id;
    project.tracks[0].clips.clear();
    let second_track = project.add_track("Second").unwrap();
    let first = project.add_clip(first_track, "Loop", 0, 3_840).unwrap();
    let second = project.add_clip(second_track, "Other", 0, 3_840).unwrap();
    for i in 0..6 {
        project
            .add_note(first_track, first, 60, 100, i * 480, 240)
            .unwrap();
        project
            .add_note(second_track, second, 64, 100, i * 480, 240)
            .unwrap();
    }
    {
        let clip = project.clip_mut(first_track, first).unwrap();
        clip.looped = true;
        clip.loop_length_ticks = Some(960);
    }
    assert!(project.trim_clip_left(first_track, first, 480));
    let (clean, notes) = project.clone().sanitized_with_report();
    assert!(notes.is_empty(), "sanitizer repaired IDs: {notes:?}");
    let mut ids = Vec::new();
    for track in &clean.tracks {
        for clip in &track.clips {
            ids.extend(clip.notes.iter().map(|n| n.id));
            ids.extend(clip.trimmed_notes.iter().map(|n| n.id));
            for take in &clip.takes {
                ids.extend(take.notes.iter().map(|n| n.id));
            }
        }
    }
    ids.sort_unstable();
    let unique = ids.len();
    ids.dedup();
    assert_eq!(ids.len(), unique, "project-wide note IDs are unique");
}

#[test]
fn partial_audio_take_matches_slicing_the_selected_pass() {
    // A partial selection must play the same phrase as auditioning that take
    // whole: neither pitch nor a warp pin on the discarded file can move it.
    for (pitch, warped, same_file) in [
        (0, false, false),
        (12, false, false),
        (-12, false, true),
        (0, true, false),
        (0, true, true),
    ] {
        let mut project = Project::demo_4bar();
        project.transport.bpm = 120.0;
        let track = project.tracks[0].id;
        let id = project
            .add_audio_clip(track, "Tines", "first.wav", 0, 3840)
            .unwrap();
        let clip = project.audio_clip_mut(track, id).unwrap();
        clip.source_window_secs = Some(2.0);
        clip.pitch_semitones = pitch;
        clip.stretch_mode = StretchMode::Repitch;
        if warped {
            clip.warp_markers = vec![WarpMarker {
                offset_ticks: 1920,
                source_secs: 1.5,
            }];
        }
        clip.takes = [
            "first.wav",
            if same_file { "first.wav" } else { "second.wav" },
        ]
        .iter()
        .enumerate()
        .map(|(i, file)| AudioTake {
            name: format!("Pass {i}"),
            file_path: (*file).into(),
            offset_secs: i as f64 * 8.0,
            recording_gaps: vec![],
            recording_errors: 0,
        })
        .collect();
        let (lo, hi) = (1920, 2880);
        let mut reference = project.clone();
        assert!(reference.set_audio_clip_take(track, id, 1));
        let rhs = reference.split_audio_clip(track, id, lo).unwrap()[1];
        reference.split_audio_clip(track, rhs, hi).unwrap();
        assert!(project.comp_audio_take_range(track, id, 1, lo, hi));
        let comp = project
            .track(track)
            .unwrap()
            .audio_clips
            .iter()
            .find(|c| c.start_tick == lo)
            .unwrap();
        if warped && !same_file {
            // The original pass is still on its own source cursor when muted,
            // and the unselected alternate on the right hasn't inherited A's pin.
            assert_eq!(comp.takes[0].offset_secs, 1.5);
            let right = project
                .track(track)
                .unwrap()
                .audio_clips
                .iter()
                .find(|c| c.start_tick == hi)
                .unwrap();
            assert_eq!(right.takes[1].offset_secs, 8.0 + 1.5);
        }
        let expected = reference.audio_clip(track, rhs).unwrap();
        assert_eq!(
            (comp.active_take, &comp.file_path),
            (expected.active_take, &expected.file_path)
        );
        assert_eq!(
            (
                comp.offset_secs,
                comp.source_window_secs,
                comp.follow_tempo,
                &comp.warp_markers
            ),
            (
                expected.offset_secs,
                expected.source_window_secs,
                expected.follow_tempo,
                &expected.warp_markers
            ),
            "pitch={pitch} warped={warped} same_file={same_file}"
        );
    }
}

#[test]
fn comping_a_looped_take_keeps_warp_pins_aligned() {
    // Audit #21: the manual field copy did not shift pins with a
    // same-file take's offset.
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let id = project
        .add_audio_clip(track, "Loop", "rec.wav", 0, 3_840)
        .unwrap();
    {
        let clip = project.audio_clip_mut(track, id).unwrap();
        clip.looped = true;
        clip.loop_length_ticks = Some(1_920);
        clip.source_window_secs = Some(1.0);
        clip.warp_markers = vec![WarpMarker {
            source_secs: 0.5,
            offset_ticks: 480,
        }];
        clip.takes = vec![
            AudioTake {
                recording_gaps: Vec::new(),
                recording_errors: 0,
                name: "Take 1".to_owned(),
                file_path: "rec.wav".to_owned(),
                offset_secs: 0.0,
            },
            AudioTake {
                recording_gaps: Vec::new(),
                recording_errors: 0,
                name: "Take 2".to_owned(),
                file_path: "rec.wav".to_owned(),
                offset_secs: 8.0,
            },
        ];
        clip.active_take = 0;
    }
    assert!(project.comp_audio_take_range(track, id, 1, 1_920, 3_840));
    let clips = &project.track(track).unwrap().audio_clips;
    let middle = clips.iter().find(|c| c.start_tick == 1_920).unwrap();
    assert!((middle.offset_secs - 8.0).abs() < 1e-9);
    assert_eq!(middle.warp_markers.len(), 1);
    assert!(
        (middle.warp_markers[0].source_secs - 8.5).abs() < 1e-9,
        "pin shifted with the take: {:?}",
        middle.warp_markers
    );
}

#[test]
fn audio_take_switch_clears_or_shifts_warp_markers() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let id = project
        .add_audio_clip(track, "Warp", "a.wav", 0, 1_920)
        .unwrap();
    {
        let clip = project.audio_clip_mut(track, id).unwrap();
        clip.source_window_secs = Some(1.0);
        clip.warp_markers = vec![WarpMarker {
            source_secs: 0.5,
            offset_ticks: 960,
        }];
        clip.takes = vec![
            AudioTake {
                recording_gaps: Vec::new(),
                recording_errors: 0,
                name: "Take 1".to_owned(),
                file_path: "a.wav".to_owned(),
                offset_secs: 0.0,
            },
            AudioTake {
                recording_gaps: Vec::new(),
                recording_errors: 0,
                name: "Take 2".to_owned(),
                file_path: "b.wav".to_owned(),
                offset_secs: 0.0,
            },
            AudioTake {
                recording_gaps: Vec::new(),
                recording_errors: 0,
                name: "Take 3".to_owned(),
                file_path: "a.wav".to_owned(),
                offset_secs: 0.25,
            },
        ];
        clip.active_take = 0;
    }
    assert!(project.set_audio_clip_take(track, id, 1));
    assert!(
        project
            .audio_clip(track, id)
            .unwrap()
            .warp_markers
            .is_empty(),
        "different file drops stale pins"
    );
    assert!(project.set_audio_clip_take(track, id, 0));
    {
        let clip = project.audio_clip_mut(track, id).unwrap();
        clip.warp_markers = vec![WarpMarker {
            source_secs: 0.5,
            offset_ticks: 960,
        }];
    }
    assert!(project.set_audio_clip_take(track, id, 2));
    let clip = project.audio_clip(track, id).unwrap();
    assert_eq!(clip.warp_markers.len(), 1);
    assert!(
        (clip.warp_markers[0].source_secs - 0.75).abs() < 1e-9,
        "same-file slip shifts pins by the offset delta"
    );
}

#[test]
fn audio_comp_preserves_slipped_active_take_on_untouched_half() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let id = project
        .add_audio_clip(track, "Comp", "a.wav", 0, 3_840)
        .unwrap();
    {
        let clip = project.audio_clip_mut(track, id).unwrap();
        clip.offset_secs = 0.25;
        clip.takes = vec![
            AudioTake {
                recording_gaps: Vec::new(),
                recording_errors: 0,
                name: "Take 1".to_owned(),
                file_path: "a.wav".to_owned(),
                offset_secs: 0.0,
            },
            AudioTake {
                recording_gaps: Vec::new(),
                recording_errors: 0,
                name: "Take 2".to_owned(),
                file_path: "b.wav".to_owned(),
                offset_secs: 0.0,
            },
        ];
        clip.active_take = 0;
    }
    assert!(project.comp_audio_take_range(track, id, 1, 960, 1_920));
    let clips = &project.track(track).unwrap().audio_clips;
    let left = clips.iter().find(|c| c.start_tick == 0).unwrap();
    assert!(
        (left.offset_secs - 0.25).abs() < 1e-9,
        "untouched half keeps the slipped active take, got {}",
        left.offset_secs
    );
    let middle = clips.iter().find(|c| c.start_tick == 960).unwrap();
    assert_eq!(middle.file_path, "b.wav");
}

#[test]
fn audio_comp_on_looped_clip_keeps_cycle_aligned_take_offsets() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let id = project
        .add_audio_clip(track, "LoopComp", "a.wav", 0, 7_680)
        .unwrap();
    {
        let clip = project.audio_clip_mut(track, id).unwrap();
        clip.looped = true;
        clip.loop_length_ticks = Some(1_920);
        clip.takes = vec![
            AudioTake {
                recording_gaps: Vec::new(),
                recording_errors: 0,
                name: "Take 1".to_owned(),
                file_path: "a.wav".to_owned(),
                offset_secs: 0.0,
            },
            AudioTake {
                recording_gaps: Vec::new(),
                recording_errors: 0,
                name: "Take 2".to_owned(),
                file_path: "b.wav".to_owned(),
                offset_secs: 0.0,
            },
        ];
        clip.active_take = 0;
    }
    assert!(project.comp_audio_take_range(track, id, 1, 1_920, 3_840));
    let clips = &project.track(track).unwrap().audio_clips;
    let middle = clips.iter().find(|c| c.start_tick == 1_920).unwrap();
    assert_eq!(middle.file_path, "b.wav");
    assert!(
        middle.offset_secs.abs() < 1e-9,
        "comped looped piece starts at the window start, got {}",
        middle.offset_secs
    );
    let tail = clips.iter().find(|c| c.start_tick == 3_840).unwrap();
    assert!(
        tail.takes[1].offset_secs.abs() < 1e-9,
        "untouched looped remainder keeps take offsets, got {}",
        tail.takes[1].offset_secs
    );
}

#[test]
fn disabling_follow_tempo_snaps_back_even_without_a_tempo_change() {
    // Audit #6: `retime` treated equal tempo maps as a pure move and
    // left the clip at its stretched tick length.
    let tempo = TempoMap::constant(120.0);
    let slow = TempoMap::constant(60.0);
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let id = project
        .add_audio_clip(track, "Follow", "f.wav", 0, 1_920)
        .unwrap();
    let clip = project.audio_clip_mut(track, id).unwrap();
    clip.set_follow_tempo(true, &tempo);
    assert!((clip.source_duration_secs(&tempo) - 1.0).abs() < 1e-6);
    // Follow mode keeps the musical length fixed across tempo changes.
    clip.retime(&tempo, &slow, 0);
    assert_eq!(clip.length_ticks, 1_920);
    // Leaving follow mode must recompute 1 s at the new tempo (960 ticks).
    clip.set_follow_tempo(false, &slow);
    assert_eq!(clip.length_ticks, 960);
}

#[test]
fn partial_time_scale_does_not_shrink_a_looped_cycle() {
    // Audit #26: scaling one note must not resize the pattern cycle the
    // untargeted notes still live in.
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let id = project.add_clip(track, "Loop", 0, 3_840).unwrap();
    let first = project.add_note(track, id, 60, 100, 0, 480).unwrap();
    project.add_note(track, id, 64, 100, 1_920, 480).unwrap();
    {
        let clip = project.clip_mut(track, id).unwrap();
        clip.looped = true;
        clip.loop_length_ticks = Some(3_840);
    }
    assert_eq!(project.scale_notes_time(track, id, &[first], 2, 1), 1);
    let clip = project.clip(track, id).unwrap();
    assert_eq!(clip.loop_length_ticks, Some(3_840));
    assert_eq!(clip.length_ticks, 3_840);
    assert_eq!(clip.notes[0].duration_ticks, 960);
    assert!(
        clip.notes
            .iter()
            .any(|n| n.pitch == 64 && n.start_tick == 1_920),
        "beat-3 note still compiles"
    );
    assert!(
        project
            .compile_sequence()
            .events
            .iter()
            .any(|e| e.pitch == 64)
    );
}

#[test]
fn warp_pins_are_validated_against_the_source_window_after_offset_repair() {
    // Audit #9: pins were filtered before the offset/window were
    // sanitized, so a pin inside a shifted window could be dropped while
    // one outside it survived.
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let id = project
        .add_audio_clip(track, "Warp", "w.wav", 0, 1_920)
        .unwrap();
    {
        let clip = project.audio_clip_mut(track, id).unwrap();
        clip.offset_secs = 2.0;
        clip.source_window_secs = Some(1.0);
        clip.warp_markers = vec![
            WarpMarker {
                source_secs: 0.5,
                offset_ticks: 480,
            },
            WarpMarker {
                source_secs: 2.5,
                offset_ticks: 960,
            },
        ];
    }
    let clean = project.sanitized();
    let markers = &clean.audio_clip(track, id).unwrap().warp_markers;
    assert_eq!(markers.len(), 1, "{markers:?}");
    assert!((markers[0].source_secs - 2.5).abs() < 1e-9);
}

#[test]
fn invalid_plugin_does_not_take_a_valid_inserts_automation_lane() {
    // Audit #9: lanes were pruned by slot after invalid effects were
    // stripped, dropping the lane of the valid insert that shifted in.
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    {
        let track = project.track_mut(track).unwrap();
        track.clap_effects = vec![
            ClapPluginConfig {
                bundle_path: String::new(),
                plugin_id: String::new(),
                ..Default::default()
            },
            ClapPluginConfig {
                bundle_path: "C:/CLAP/Valid.clap".to_owned(),
                plugin_id: "com.example.valid".to_owned(),
                plugin_name: "Valid".to_owned(),
                ..Default::default()
            },
        ];
        track.param_automation = vec![ParamLane {
            plugin_uid: 0,
            slot: 2,
            param_id: 7,
            name: "Mix".to_owned(),
            min: 0.0,
            max: 1.0,
            stepped: false,
            lane: AutomationLane::default(),
        }];
    }
    let clean = project.sanitized();
    let track = clean.track(track).unwrap();
    assert_eq!(track.clap_effects.len(), 1);
    assert_eq!(track.clap_effects[0].plugin_name, "Valid");
    assert_eq!(
        track.param_automation.len(),
        1,
        "{:?}",
        track.param_automation
    );
    assert_eq!(track.param_automation[0].slot, 1);
    assert_eq!(
        track.param_automation[0].plugin_uid,
        track.clap_effects[0].uid
    );
}

#[test]
fn warp_markers_outside_the_clip_window_are_dropped() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let id = project
        .add_audio_clip(track, "Warp", "w.wav", 0, 960)
        .unwrap();
    project.audio_clip_mut(track, id).unwrap().warp_markers = vec![
        WarpMarker {
            source_secs: 0.25,
            offset_ticks: 480,
        },
        WarpMarker {
            source_secs: 2.0,
            offset_ticks: u64::MAX,
        },
    ];
    let clean = project.sanitized();
    let markers = &clean.audio_clip(track, id).unwrap().warp_markers;
    assert_eq!(markers.len(), 1);
    assert_eq!(markers[0].offset_ticks, 480);
}

#[test]
fn warp_markers_rebase_on_move_split_and_delete() {
    // Markers are clip-relative: offsets 480/1440 pin song ticks
    // 1440/2400 of a clip at 960.
    // Move: inserting time before the clip moves it; offsets unchanged.
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let id = project
        .add_audio_clip(track, "Warp", "w.wav", 960, 1_920)
        .unwrap();
    project.audio_clip_mut(track, id).unwrap().warp_markers = vec![
        WarpMarker {
            source_secs: 0.5,
            offset_ticks: 480,
        },
        WarpMarker {
            source_secs: 1.5,
            offset_ticks: 1_440,
        },
    ];
    project.insert_time(0, 960);
    let moved = project.audio_clip(track, id).unwrap();
    assert_eq!(moved.start_tick, 1_920);
    assert_eq!(
        moved
            .warp_markers
            .iter()
            .map(|m| m.offset_ticks)
            .collect::<Vec<_>>(),
        vec![480, 1_440]
    );

    // Split: each half keeps only the markers strictly inside it.
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let id = project
        .add_audio_clip(track, "Warp", "w.wav", 960, 1_920)
        .unwrap();
    project.audio_clip_mut(track, id).unwrap().warp_markers = vec![
        WarpMarker {
            source_secs: 0.5,
            offset_ticks: 480,
        },
        WarpMarker {
            source_secs: 1.5,
            offset_ticks: 1_440,
        },
    ];
    project.insert_time(1_920, 960);
    let clips: Vec<_> = project
        .track(track)
        .unwrap()
        .audio_clips
        .iter()
        .filter(|c| c.name == "Warp")
        .collect();
    assert_eq!(clips.len(), 2);
    assert_eq!(
        clips[0]
            .warp_markers
            .iter()
            .map(|m| m.offset_ticks)
            .collect::<Vec<_>>(),
        vec![480],
        "left half [960,1920) keeps its interior marker"
    );
    assert_eq!(
        clips[1]
            .warp_markers
            .iter()
            .map(|m| m.offset_ticks)
            .collect::<Vec<_>>(),
        vec![480],
        "right half (song 1920.., moved to 2880) keeps tick 2400 at offset 480"
    );

    // Delete: the surviving right edge rebases earlier, markers before
    // the deleted range are dropped.
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let id = project
        .add_audio_clip(track, "Warp", "w.wav", 960, 1_920)
        .unwrap();
    project.audio_clip_mut(track, id).unwrap().warp_markers = vec![
        WarpMarker {
            source_secs: 0.5,
            offset_ticks: 480,
        },
        WarpMarker {
            source_secs: 1.5,
            offset_ticks: 1_440,
        },
    ];
    project.delete_time(0, 1_920);
    let survivor = project.audio_clip(track, id).unwrap();
    assert_eq!(survivor.start_tick, 0);
    assert_eq!(
        survivor
            .warp_markers
            .iter()
            .map(|m| m.offset_ticks)
            .collect::<Vec<_>>(),
        vec![480],
        "survivor covers song [1920, 2880) now at 0: tick 2400 -> offset 480"
    );
}

#[test]
fn frozen_clip_shifts_with_section_ops_and_unfreezes_on_straddle() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let id = project
        .add_audio_clip(track, "Src", "s.wav", 3_840, 1_920)
        .unwrap();
    let frozen_src = project.audio_clip(track, id).unwrap().clone();
    project.track_mut(track).unwrap().frozen = Some(frozen_src);
    project.insert_time(0, 960);
    let frozen = project.track(track).unwrap().frozen.as_ref().unwrap();
    assert_eq!(frozen.start_tick, 4_800, "frozen shifted with sources");

    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let id = project
        .add_audio_clip(track, "Src", "s.wav", 3_840, 1_920)
        .unwrap();
    let frozen_src = project.audio_clip(track, id).unwrap().clone();
    project.track_mut(track).unwrap().frozen = Some(frozen_src);
    project.delete_time(4_800, 5_760);
    assert!(
        project.track(track).unwrap().frozen.is_none(),
        "straddling delete drops the freeze rather than drifting"
    );
}

#[test]
fn automation_batch_move_preserves_curves_without_double_shift() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    {
        let lane = &mut project.track_mut(track).unwrap().volume_automation;
        lane.enabled = true;
        lane.points = vec![
            AutomationPoint {
                tick: 0,
                value: 0.5,
                curve: 0.5,
            },
            AutomationPoint {
                tick: 480,
                value: 0.6,
                curve: -0.4,
            },
        ];
    }
    // Move [0,480) by +480 (lands at 480, inside the second move's span)
    // and [480,960) by +480. Batch extraction shifts each point once.
    project.carry_automation_batch(&[(track, track, 0, 480, 480), (track, track, 480, 960, 480)]);
    let points = &project.track(track).unwrap().volume_automation.points;
    assert_eq!(
        points.iter().map(|p| p.tick).collect::<Vec<_>>(),
        vec![480, 960]
    );
    assert_eq!(points[0].curve, 0.5, "curve bend preserved");
    assert_eq!(points[1].curve, -0.4, "curve bend preserved");
    assert_eq!(points[0].value, 0.5);
    assert_eq!(points[1].value, 0.6);
}

#[test]
fn moving_adjacent_clips_keeps_the_ramp_across_the_join_in_both_orders() {
    for reverse in [false, true] {
        let mut p = Project::demo_4bar();
        let t = p.tracks[0].id;
        let lane = &mut p.tracks[0].volume_automation;
        lane.insert_point(0, 0.2);
        lane.insert_point(840, 0.9);
        lane.points[0].curve = 0.7;
        let before = lane.clone();
        let mut moves = [(t, t, 0, 480, 960), (t, t, 480, 960, 960)];
        if reverse {
            moves.reverse();
        }
        p.carry_automation_batch(&moves);
        let lane = &p.tracks[0].volume_automation;
        for tick in 0..960 {
            let error = lane.value_at(960 + tick).unwrap() - before.value_at(tick).unwrap();
            assert!(error.abs() < 1e-6, "tick {tick}, error {error}");
        }
    }
}

#[test]
fn moving_disjoint_spans_samples_the_same_original_ramp() {
    let mut p = Project::demo_4bar();
    let src = p.tracks[0].id;
    let dst = p.add_track("Destination").unwrap();
    let lane = &mut p.tracks[0].volume_automation;
    lane.insert_point(0, 0.);
    lane.insert_point(1920, 1.);
    p.carry_automation_batch(&[(src, dst, 0, 480, 0), (src, dst, 960, 1440, 0)]);
    let moved = &p.track(dst).unwrap().volume_automation;
    assert_eq!(moved.value_at(960), Some(0.5));
    assert_eq!(moved.value_at(1200), Some(0.625));
}

#[test]
fn param_automation_transfer_requires_same_plugin_on_destination() {
    fn cfg_with_plugin(id: &str) -> ClapPluginConfig {
        ClapPluginConfig {
            plugin_id: id.to_owned(),
            ..Default::default()
        }
    }
    let mut project = Project::demo_4bar();
    let src = project.tracks[0].id;
    let same = project.add_track("Same").unwrap();
    let other = project.add_track("Other").unwrap();
    project.track_mut(src).unwrap().clap_effects = vec![cfg_with_plugin("com.example.a")];
    project.track_mut(same).unwrap().clap_effects = vec![cfg_with_plugin("com.example.a")];
    project.track_mut(other).unwrap().clap_effects = vec![cfg_with_plugin("com.example.b")];
    let mut lane = ParamLane {
        plugin_uid: 0,
        slot: 1,
        param_id: 5,
        name: "Makeup".to_owned(),
        min: 0.0,
        max: 24.0,
        stepped: false,
        lane: AutomationLane {
            enabled: true,
            points: Vec::new(),
        },
    };
    lane.lane.insert_point(0, 0.5);
    project.track_mut(src).unwrap().param_automation.push(lane);

    project.carry_automation_on_move(src, same, 0, 960, 960);
    let dest = project.track(same).unwrap();
    assert_eq!(
        dest.param_automation.len(),
        1,
        "same plug-in receives the lane"
    );
    assert_eq!(dest.param_automation[0].lane.points[0].tick, 960);

    // Re-seed the source and try the differently-hosted track: blocked.
    let mut lane = ParamLane {
        plugin_uid: 0,
        slot: 1,
        param_id: 5,
        name: "Makeup".to_owned(),
        min: 0.0,
        max: 24.0,
        stepped: false,
        lane: AutomationLane {
            enabled: true,
            points: Vec::new(),
        },
    };
    lane.lane.insert_point(0, 0.5);
    project.track_mut(src).unwrap().param_automation.push(lane);
    project.carry_automation_on_move(src, other, 0, 960, 960);
    assert!(
        project.track(other).unwrap().param_automation.is_empty(),
        "different plug-in at the slot must not inherit the lane"
    );
}

#[test]
fn automation_batch_to_incompatible_plugin_keeps_source_param_points() {
    fn cfg_with_plugin(id: &str) -> ClapPluginConfig {
        ClapPluginConfig {
            plugin_id: id.to_owned(),
            ..Default::default()
        }
    }
    fn param_lane() -> ParamLane {
        let mut lane = ParamLane {
            plugin_uid: 0,
            slot: 1,
            param_id: 5,
            name: "Makeup".to_owned(),
            min: 0.0,
            max: 24.0,
            stepped: false,
            lane: AutomationLane {
                enabled: true,
                points: Vec::new(),
            },
        };
        lane.lane.insert_point(0, 0.5);
        lane
    }
    let mut project = Project::demo_4bar();
    let src = project.tracks[0].id;
    let other = project.add_track("Other").unwrap();
    project.track_mut(src).unwrap().clap_effects = vec![cfg_with_plugin("com.example.a")];
    project.track_mut(other).unwrap().clap_effects = vec![cfg_with_plugin("com.example.b")];
    project
        .track_mut(src)
        .unwrap()
        .param_automation
        .push(param_lane());
    {
        let lane = &mut project.track_mut(src).unwrap().volume_automation;
        lane.enabled = true;
        lane.insert_point(0, 0.7);
    }

    project.carry_automation_batch(&[(src, other, 0, 960, 960)]);

    let src_track = project.track(src).unwrap();
    assert_eq!(
        src_track.param_automation[0].lane.points[0].tick, 0,
        "non-transferable param points stay on the source"
    );
    assert!(
        src_track.volume_automation.points.is_empty(),
        "volume still transfers"
    );
    let dest = project.track(other).unwrap();
    assert!(dest.param_automation.is_empty());
    assert_eq!(dest.volume_automation.points[0].tick, 960);
}

#[test]
fn automation_batch_at_lane_capacity_keeps_source_param_points() {
    fn cfg_with_plugin(id: &str) -> ClapPluginConfig {
        ClapPluginConfig {
            plugin_id: id.to_owned(),
            ..Default::default()
        }
    }
    let mut project = Project::demo_4bar();
    let src = project.tracks[0].id;
    let dest_id = project.add_track("Full").unwrap();
    project.track_mut(src).unwrap().clap_effects = vec![cfg_with_plugin("com.example.a")];
    project.track_mut(dest_id).unwrap().clap_effects = vec![cfg_with_plugin("com.example.a")];
    for i in 0..MAX_PARAM_LANES {
        project
            .track_mut(dest_id)
            .unwrap()
            .param_automation
            .push(ParamLane {
                plugin_uid: 0,
                slot: 1,
                param_id: 100 + i as u32,
                name: format!("P{i}"),
                min: 0.0,
                max: 1.0,
                stepped: false,
                lane: AutomationLane::default(),
            });
    }
    let mut lane = ParamLane {
        plugin_uid: 0,
        slot: 1,
        param_id: 5,
        name: "Makeup".to_owned(),
        min: 0.0,
        max: 24.0,
        stepped: false,
        lane: AutomationLane {
            enabled: true,
            points: Vec::new(),
        },
    };
    lane.lane.insert_point(0, 0.5);
    project.track_mut(src).unwrap().param_automation.push(lane);
    {
        let volume = &mut project.track_mut(src).unwrap().volume_automation;
        volume.enabled = true;
        volume.insert_point(0, 0.7);
    }

    project.carry_automation_batch(&[(src, dest_id, 0, 960, 960)]);

    let src_track = project.track(src).unwrap();
    assert_eq!(
        src_track.param_automation[0].lane.points[0].tick, 0,
        "lane-capacity-blocked param points stay on the source"
    );
    let dest = project.track(dest_id).unwrap();
    assert_eq!(dest.param_automation.len(), MAX_PARAM_LANES);
    assert_eq!(dest.volume_automation.points[0].tick, 960);
}

#[test]
fn carry_move_to_return_track_keeps_source_send_points() {
    // Destination rejects send automation (a return track cannot
    // have sends): the preflight must keep the points on the source
    // instead of draining them and dropping them at insert.
    let mut project = Project::demo_4bar();
    let src = project.tracks[0].id;
    let ret = project.add_return_track("Verb").unwrap();
    let dest = project.add_return_track("DestReturn").unwrap();
    let mut lane = AutomationLane {
        enabled: true,
        ..Default::default()
    };
    lane.insert_point(100, 0.6);
    project
        .track_mut(src)
        .unwrap()
        .send_automation
        .push(SendLane {
            return_id: ret,
            lane,
        });

    project.carry_automation_on_move(src, dest, 0, 960, 960);

    let src_track = project.track(src).unwrap();
    assert_eq!(
        src_track.send_automation[0].lane.points.len(),
        1,
        "rejected send points stay on the source"
    );
    assert_eq!(src_track.send_automation[0].lane.points[0].tick, 100);
    assert!(
        project.track(dest).unwrap().send_automation.is_empty(),
        "nothing lands on the return destination"
    );

    // A normal instrument destination still receives the points.
    let normal = project.add_track("Normal").unwrap();
    project.carry_automation_on_move(src, normal, 0, 960, 960);
    let dest_track = project.track(normal).unwrap();
    assert_eq!(dest_track.send_automation.len(), 1);
    assert_eq!(dest_track.send_automation[0].return_id, ret);
    assert_eq!(dest_track.send_automation[0].lane.points[0].tick, 1060);
    assert!(
        project.track(src).unwrap().send_automation[0]
            .lane
            .points
            .is_empty(),
        "accepted points leave the source"
    );
}

#[test]
fn extreme_loop_project_is_flagged_and_valid_loop_compiles() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let extreme = project.add_clip(track, "Extreme", 0, u64::MAX).unwrap();
    project.add_note(track, extreme, 60, 100, 0, 1).unwrap();
    {
        let clip = project.clip_mut(track, extreme).unwrap();
        clip.looped = true;
        clip.loop_length_ticks = Some(1);
    }
    assert!(project.validate_loop_budgets().is_err());
    let json = project.to_json_pretty().unwrap();
    // Load/save are lossless even over budget (safe-mode repair); the
    // budget is a playback-preparation gate, not a serialization one.
    assert!(
        Project::from_json(&json).is_ok(),
        "over-budget project must load for safe-mode repair"
    );

    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let valid = project.add_clip(track, "Valid", 0, 3_840).unwrap();
    project.add_note(track, valid, 60, 100, 0, 480).unwrap();
    {
        let clip = project.clip_mut(track, valid).unwrap();
        clip.looped = true;
        clip.loop_length_ticks = Some(960);
    }
    assert!(project.validate_loop_budgets().is_ok());
    assert!(
        project
            .compile_sequence()
            .events
            .iter()
            .any(|event| event.track_id == track && event.pitch == 60)
    );
}

#[test]
fn resizing_looped_clips_clamps_iterations_and_round_trips() {
    // MIDI: cycle 3840, resize far past 4096 iterations.
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let clip = project.add_clip(track, "Loop", 0, 3_840).unwrap();
    project.add_note(track, clip, 60, 100, 0, 480).unwrap();
    assert!(project.set_clip_looped(track, clip, true));
    assert!(project.resize_clip(track, clip, 3_840 * 5_000));
    let clip_ref = project.clip(track, clip).unwrap();
    assert_eq!(
        clip_ref.length_ticks,
        3_840 * MAX_LOOP_ITERATIONS_PER_CLIP,
        "looped MIDI resize clamps to the iteration cap"
    );
    assert!(project.validate_loop_budgets().is_ok());
    let json = project.to_json_pretty().unwrap();
    assert!(
        Project::from_json(&json).is_ok(),
        "clamped project must round-trip"
    );

    // Audio: same through resize_audio_clip.
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let clip = project
        .add_audio_clip(track, "Loop", "loop.wav", 0, 3_840)
        .unwrap();
    assert!(project.set_audio_clip_looped(track, clip, true));
    assert!(project.resize_audio_clip(track, clip, 3_840 * 5_000));
    let clip_ref = project.audio_clip(track, clip).unwrap();
    assert_eq!(
        clip_ref.length_ticks,
        3_840 * MAX_LOOP_ITERATIONS_PER_CLIP,
        "looped audio resize clamps to the iteration cap"
    );
    assert!(project.validate_loop_budgets().is_ok());
    let json = project.to_json_pretty().unwrap();
    assert!(
        Project::from_json(&json).is_ok(),
        "clamped audio project must round-trip"
    );
}

#[test]
fn resizing_then_enabling_loop_clamps_and_round_trips() {
    // MIDI: resize huge while unlooped, then enable over a small cycle.
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let clip = project.add_clip(track, "Big", 0, 960).unwrap();
    project.add_note(track, clip, 60, 100, 0, 480).unwrap();
    assert!(project.resize_clip(track, clip, 960 * 5_000));
    assert_eq!(
        project.clip(track, clip).unwrap().length_ticks,
        960 * 5_000,
        "unlooped resize is not iteration-capped"
    );
    project.clip_mut(track, clip).unwrap().loop_length_ticks = Some(960);
    assert!(project.set_clip_looped(track, clip, true));
    assert_eq!(
        project.clip(track, clip).unwrap().length_ticks,
        960 * MAX_LOOP_ITERATIONS_PER_CLIP,
        "enabling loop clamps length to the iteration cap"
    );
    assert!(project.validate_loop_budgets().is_ok());
    let json = project.to_json_pretty().unwrap();
    assert!(Project::from_json(&json).is_ok());

    // Audio: same through set_audio_clip_looped.
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let clip = project
        .add_audio_clip(track, "Big", "big.wav", 0, 960)
        .unwrap();
    assert!(project.resize_audio_clip(track, clip, 960 * 5_000));
    project
        .audio_clip_mut(track, clip)
        .unwrap()
        .loop_length_ticks = Some(960);
    assert!(project.set_audio_clip_looped(track, clip, true));
    assert_eq!(
        project.audio_clip(track, clip).unwrap().length_ticks,
        960 * MAX_LOOP_ITERATIONS_PER_CLIP,
        "enabling audio loop clamps length to the iteration cap"
    );
    assert!(project.validate_loop_budgets().is_ok());
    let json = project.to_json_pretty().unwrap();
    assert!(Project::from_json(&json).is_ok());
}

#[test]
fn loop_resize_and_enable_respect_project_wide_budgets() {
    // MIDI: a 3,840-tick cycle holding 31 notes expands past the
    // project-wide compiled-note budget well before the per-clip
    // 4,096-iteration cap. Resizing must clamp to the project budget
    // so the project stays saveable/loadable.
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let clip = project.add_clip(track, "Dense", 0, 3_840).unwrap();
    for index in 0..31 {
        project
            .add_note(track, clip, 60, 100, index * 120, 60)
            .unwrap();
    }
    assert!(project.set_clip_looped(track, clip, true));
    assert!(project.resize_clip(track, clip, 3_840 * 5_000));
    assert!(
        project.validate_loop_budgets().is_ok(),
        "resize must keep the project within the compiled-note budget"
    );
    let length = project.clip(track, clip).unwrap().length_ticks;
    assert!(
        length < 3_840 * MAX_LOOP_ITERATIONS_PER_CLIP,
        "31 notes/cycle cannot afford the full per-clip iteration cap"
    );
    let json = project.to_json_pretty().unwrap();
    assert!(
        Project::from_json(&json).is_ok(),
        "clamped project round-trips"
    );

    // Audio: other clips already schedule 64,000 entries, leaving
    // 1,536 of the 65,536 scheduled-audio budget for the target clip.
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    for _ in 0..16 {
        let other = project
            .add_audio_clip(track, "Filler", "filler.wav", 0, 960 * 4_000)
            .unwrap();
        let clip = project.audio_clip_mut(track, other).unwrap();
        clip.looped = true;
        clip.loop_length_ticks = Some(960);
    }
    assert!(project.validate_loop_budgets().is_ok());
    let target = project
        .add_audio_clip(track, "Target", "target.wav", 0, 960)
        .unwrap();
    project
        .audio_clip_mut(track, target)
        .unwrap()
        .loop_length_ticks = Some(960);
    assert!(project.resize_audio_clip(track, target, 960 * 5_000));
    // Enabling loop on the unlooped target must clamp by the remaining
    // scheduled-audio budget, not only the per-clip cap.
    assert!(project.set_audio_clip_looped(track, target, true));
    assert_eq!(
        project.audio_clip(track, target).unwrap().length_ticks,
        960 * 1_536,
        "audio loop length clamps to the remaining scheduled-clip budget"
    );
    assert!(project.validate_loop_budgets().is_ok());
}

#[test]
fn over_budget_project_round_trips_losslessly_for_safe_mode() {
    // Bypass the mutators (direct fields, as a crafted/hand-edited file
    // would arrive): serialization must stay lossless so the project
    // can be opened for repair; playback preparation is gated in the
    // UI, not here.
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let extreme = project.add_clip(track, "Extreme", 0, u64::MAX).unwrap();
    project.add_note(track, extreme, 60, 100, 0, 1).unwrap();
    {
        let clip = project.clip_mut(track, extreme).unwrap();
        clip.looped = true;
        clip.loop_length_ticks = Some(1);
    }
    assert!(project.validate_loop_budgets().is_err());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("extreme.overdaw.json");
    project.save_to_file_with_overwrite(&path, true).unwrap();
    assert!(path.exists(), "over-budget project must still save");
    let loaded = Project::load_from_file(&path).unwrap();
    assert!(
        loaded.validate_loop_budgets().is_err(),
        "round-tripped project is still (correctly) over budget"
    );
    assert_eq!(loaded.tracks.len(), project.tracks.len());
}

#[test]
fn comp_midi_active_take_is_noop_and_pieces_have_unique_ids() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let clip_id = project.add_clip(track, "Comp", 0, 1_920).unwrap();
    project.add_note(track, clip_id, 60, 100, 0, 480).unwrap();
    project.add_note(track, clip_id, 64, 100, 960, 480).unwrap();
    {
        let clip = project.clip_mut(track, clip_id).unwrap();
        let stale = clip.notes.clone();
        let mut take0_notes = stale.clone();
        take0_notes[0].pitch = 59; // stale snapshot, edited notes win
        clip.takes = vec![
            MidiTake {
                name: "T1".to_owned(),
                notes: take0_notes,
                control_events: Vec::new(),
            },
            MidiTake {
                name: "T2".to_owned(),
                notes: vec![MidiNote {
                    channel: None,
                    id: 500_001,
                    pitch: 72,
                    velocity: 100,
                    start_tick: 960,
                    duration_ticks: 480,
                }],
                control_events: Vec::new(),
            },
        ];
        clip.active_take = 0;
        clip.notes[0].pitch = 65;
    }
    assert!(
        !project.comp_midi_take_range(track, clip_id, 0, 0, 960),
        "comping the active take is a no-op"
    );
    assert!(project.comp_midi_take_range(track, clip_id, 1, 960, 1_920));

    let track_ref = project.track(track).unwrap();
    let pieces: Vec<_> = track_ref
        .clips
        .iter()
        .filter(|c| c.start_tick < 1_920 && c.start_tick + c.length_ticks <= 1_920)
        .collect();
    assert_eq!(pieces.len(), 2);
    // Visible-note edits were synced into the active take before slicing.
    assert_eq!(pieces[0].takes[0].notes[0].pitch, 65);
    assert_eq!(pieces[1].active_take, 1);
    assert_eq!(pieces[1].notes[0].pitch, 72);
    // IDs are unique across pieces (a clip's notes and its active-take
    // mirror intentionally share ids within the same clip).
    let mut seen: std::collections::HashSet<u64> = std::collections::HashSet::new();
    for piece in &pieces {
        let mut piece_ids: std::collections::HashSet<u64> = std::collections::HashSet::new();
        piece_ids.extend(piece.notes.iter().map(|n| n.id));
        piece_ids.extend(piece.control_events.iter().map(|p| p.id));
        for take in &piece.takes {
            piece_ids.extend(take.notes.iter().map(|n| n.id));
            piece_ids.extend(take.control_events.iter().map(|p| p.id));
        }
        assert!(
            piece_ids.iter().all(|id| *id > 0),
            "zero ids in {piece_ids:?}"
        );
        assert!(
            piece_ids.is_disjoint(&seen),
            "ids shared across pieces: {:?}",
            piece_ids.intersection(&seen).collect::<Vec<_>>()
        );
        seen.extend(piece_ids);
    }
}
fn looped_follow_fixture() -> (Project, u64, u64) {
    let mut project = Project::default();
    let track = project.add_track("Audio").unwrap();
    let id = project
        .add_audio_clip(track, "Loop", "loop.wav", 0, 3_840)
        .unwrap();
    let tempo = project.tempo_map();
    let clip = project.audio_clip_mut(track, id).unwrap();
    clip.looped = true;
    clip.loop_length_ticks = Some(1_920);
    clip.source_window_secs = Some(1.0);
    clip.set_follow_tempo(false, &tempo);
    clip.follow_tempo = true;
    (project, track, id)
}

#[test]
fn split_looped_follow_clip_at_half_cycle_keeps_slice_duration() {
    let (mut project, track, id) = looped_follow_fixture();
    let ids = project.split_audio_clip(track, id, 960).unwrap();
    assert_eq!(ids.len(), 3);
    let clips = &project.track(track).unwrap().audio_clips;
    let lead = &clips[0];
    assert!(lead.looped);
    assert!((lead.offset_secs - 0.0).abs() < 1e-9);
    assert_eq!(lead.source_window_secs, Some(1.0));
    let tail = &clips[1];
    assert!(!tail.looped);
    assert_eq!(tail.start_tick, 960);
    assert!(
        (tail.offset_secs - 0.5).abs() < 1e-9,
        "got {}",
        tail.offset_secs
    );
    assert_eq!(tail.source_window_secs, Some(0.5));
    let rest = &clips[2];
    assert!(rest.looped);
    assert_eq!(rest.start_tick, 1_920);
    assert!((rest.offset_secs - 0.0).abs() < 1e-9);
    assert_eq!(rest.source_window_secs, Some(1.0));
}

#[test]
fn split_looped_warped_clip_at_half_cycle_keeps_warp_duration() {
    let (mut project, track, id) = looped_follow_fixture();
    project.audio_clip_mut(track, id).unwrap().warp_markers = vec![WarpMarker {
        offset_ticks: 960,
        source_secs: 0.75,
    }];
    let _ids = project.split_audio_clip(track, id, 960).unwrap();
    let clips = &project.track(track).unwrap().audio_clips;
    let tail = &clips[1];
    assert_eq!(tail.start_tick, 960);
    assert!(
        (tail.offset_secs - 0.75).abs() < 1e-9,
        "got {}",
        tail.offset_secs
    );
    assert_eq!(tail.source_window_secs, Some(0.25));
}

#[test]
fn trim_looped_audio_inward_slices_into_partial_and_loop() {
    let mut project = Project::default();
    let track = project.add_track("Audio").unwrap();
    let id = project
        .add_audio_clip(track, "Loop", "loop.wav", 0, 7_680)
        .unwrap();
    {
        let clip = project.audio_clip_mut(track, id).unwrap();
        clip.looped = true;
        clip.loop_length_ticks = Some(1_920);
        clip.source_window_secs = Some(1.0);
        clip.follow_tempo = true;
    }
    assert_eq!(project.trim_audio_clip_start(track, id, 960), Some(id));
    let clips = &project.track(track).unwrap().audio_clips;
    assert_eq!(clips.len(), 2, "{clips:?}");
    assert!(!clips[0].looped);
    assert_eq!(clips[0].start_tick, 960);
    assert!((clips[0].offset_secs - 0.5).abs() < 1e-9);
    assert_eq!(clips[0].source_window_secs, Some(0.5));
    assert!(clips[1].looped);
    assert_eq!(clips[1].start_tick, 1_920);
    assert!((clips[1].offset_secs - 0.0).abs() < 1e-9);
    assert_eq!(clips[1].source_window_secs, Some(1.0));
    assert_eq!(clips[1].length_ticks, 7_680 - 1_920);
}

#[test]
fn trim_warped_non_follow_clip_past_marker_prunes_and_keeps_duration() {
    let mut project = Project::default();
    let track = project.add_track("Audio").unwrap();
    let id = project
        .add_audio_clip(track, "Warp", "warp.wav", 0, 3_840)
        .unwrap();
    {
        let clip = project.audio_clip_mut(track, id).unwrap();
        clip.source_window_secs = Some(2.0);
        clip.follow_tempo = false;
        clip.warp_markers = vec![
            WarpMarker {
                offset_ticks: 960,
                source_secs: 0.75,
            },
            WarpMarker {
                offset_ticks: 2_880,
                source_secs: 1.75,
            },
        ];
    }
    assert_eq!(project.trim_audio_clip_start(track, id, 1_920), Some(id));
    let clip = project.audio_clip(track, id).unwrap();
    assert!(
        (clip.offset_secs - 1.25).abs() < 1e-9,
        "got {}",
        clip.offset_secs
    );
    assert_eq!(clip.warp_markers.len(), 1);
    assert_eq!(
        clip.warp_markers[0].offset_ticks, 960,
        "song tick 2880 relative to the new start 1920"
    );
    assert_eq!(clip.source_window_secs, Some(0.75));
}

#[test]
fn trim_warped_non_follow_clip_past_last_marker_keeps_duration_twice() {
    let mut project = Project::default();
    let track = project.add_track("Audio").unwrap();
    let id = project
        .add_audio_clip(track, "Warp", "warp.wav", 0, 3_840)
        .unwrap();
    {
        let clip = project.audio_clip_mut(track, id).unwrap();
        clip.source_window_secs = Some(2.0);
        clip.follow_tempo = false;
        clip.warp_markers = vec![
            WarpMarker {
                offset_ticks: 960,
                source_secs: 0.75,
            },
            WarpMarker {
                offset_ticks: 2_880,
                source_secs: 1.75,
            },
        ];
    }
    // Trimming to the last marker retains no markers, but the remaining
    // warped duration (2.0 - 1.75) must survive.
    assert_eq!(project.trim_audio_clip_start(track, id, 2_880), Some(id));
    let clip = project.audio_clip(track, id).unwrap();
    assert_eq!(
        clip.source_window_secs,
        Some(0.25),
        "first trim past the last marker keeps the warped duration"
    );
    // A second left-trim on the resulting tail preserves its original
    // source-to-tick slope: 240 of 960 ticks into a 0.25 s source window
    // consumes 0.0625 s, not 0.125 s of natural-speed audio.
    assert_eq!(project.trim_audio_clip_start(track, id, 3_120), Some(id));
    let clip = project.audio_clip(track, id).unwrap();
    assert_eq!(
        clip.source_window_secs,
        Some(0.1875),
        "second trim keeps the warped duration"
    );
}

#[test]
fn shifted_warp_markers_round_trip_losslessly() {
    let snapshot = vec![
        WarpMarker {
            offset_ticks: 960,
            source_secs: 0.75,
        },
        WarpMarker {
            offset_ticks: 2_880,
            source_secs: 1.75,
        },
    ];
    let shifted = shifted_warp_markers(&snapshot, 1.25);
    assert_eq!(
        shifted[0].offset_ticks, 960,
        "tick pins do not move on slip"
    );
    assert_eq!(shifted[0].source_secs, 2.0);
    assert_eq!(shifted[1].source_secs, 3.0);
    // Dragging back left recomputes from the same snapshot: lossless.
    let back = shifted_warp_markers(&shifted, -1.25);
    assert_eq!(back, snapshot);
    let unchanged = shifted_warp_markers(&snapshot, 0.0);
    assert_eq!(unchanged, snapshot);
}
#[test]
fn non_finite_floats_never_serialize_as_null() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    project.track_mut(track).unwrap().volume = f32::NAN;
    project.tracks[0].param_automation.push(ParamLane {
        plugin_uid: 0,
        slot: 1,
        param_id: 7,
        name: "Gain".to_owned(),
        min: f64::NAN,
        max: f64::INFINITY,
        stepped: false,
        lane: AutomationLane::default(),
    });
    let clip_id = project
        .add_audio_clip(track, "Take", "take.wav", 0, 960)
        .unwrap();
    let clip = project.audio_clip_mut(track, clip_id).unwrap();
    clip.gain = f32::NAN;
    clip.offset_secs = f64::INFINITY;
    clip.source_window_secs = Some(f64::NAN);

    let json = project.to_json_pretty().unwrap();
    let reloaded = Project::from_json(&json).unwrap();
    let track_ref = reloaded.track(track).unwrap();
    assert!(track_ref.volume.is_finite());
    assert!(
        track_ref
            .param_automation
            .iter()
            .all(|lane| lane.min.is_finite() && lane.max.is_finite()),
        "surviving param lanes are finite (orphan lanes may be dropped)"
    );
    let clip_ref = reloaded.audio_clip(track, clip_id).unwrap();
    assert!(clip_ref.gain.is_finite());
    assert!(clip_ref.offset_secs.is_finite());
}
#[test]
fn trim_unwarped_follow_tempo_clip_updates_duration() {
    let mut project = Project::default();
    let track = project.add_track("Audio").unwrap();
    let id = project
        .add_audio_clip(track, "Take", "take.wav", 0, 3_840)
        .unwrap();
    {
        let clip = project.audio_clip_mut(track, id).unwrap();
        clip.follow_tempo = true;
        clip.source_window_secs = Some(2.0);
    }
    assert_eq!(project.trim_audio_clip_start(track, id, 1_920), Some(id));
    let clip = project.audio_clip(track, id).unwrap();
    assert!(
        (clip.offset_secs - 1.0).abs() < 1e-9,
        "got {}",
        clip.offset_secs
    );
    assert_eq!(clip.source_window_secs, Some(1.0));
}
#[test]
fn legacy_project_without_format_version_upgrades_silently() {
    let json = Project::demo_4bar().to_json_pretty().unwrap();
    let stamp = format!(
        "\"format_version\": {}",
        Project::demo_4bar().required_format_version()
    );
    assert!(json.contains(&stamp), "stamped on save");
    let legacy = json.replace(&format!("{stamp},\n"), "");
    assert!(!legacy.contains("format_version"));
    let (loaded, notes) = Project::from_json_with_report(&legacy).unwrap();
    assert!(
        notes.is_empty(),
        "a legacy format upgrade alone is not a repair: {notes:?}"
    );
    assert_eq!(loaded.format_version, CURRENT_FORMAT_VERSION);
    let resaved = loaded.to_json_pretty().unwrap();
    assert!(resaved.contains(&stamp));
}

#[test]
fn whole_span_loop_window_migrates_only_from_old_formats() {
    // 120 BPM: 960 ticks = 0.5 s. A looped clip of 4 cycles.
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let id = project
        .add_audio_clip(track, "Loop", "l.wav", 0, 3_840)
        .unwrap();
    let clip = project.audio_clip_mut(track, id).unwrap();
    clip.looped = true;
    clip.loop_length_ticks = Some(960);
    // Pre-invariant shape: the window holds the whole arranged span.
    clip.source_window_secs = Some(2.0);
    let json = project.to_json_pretty().unwrap();
    let stamp = format!(
        "\"format_version\": {}",
        Project::demo_4bar().required_format_version()
    );
    let old = json.replace(&stamp, "\"format_version\": 1");
    let migrated = Project::from_json(&old).unwrap();
    assert_eq!(
        migrated.audio_clip(track, id).unwrap().source_window_secs,
        Some(0.5),
        "format 1: divided by repetitions"
    );
    // Under format 2 the window is canonical: never second-guessed.
    let kept = Project::from_json(&json).unwrap();
    assert_eq!(
        kept.audio_clip(track, id).unwrap().source_window_secs,
        Some(2.0)
    );
}

#[test]
fn format_1_absolute_warp_markers_load_clip_relative() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let id = project
        .add_audio_clip(track, "Warp", "w.wav", 960, 1_920)
        .unwrap();
    project.audio_clip_mut(track, id).unwrap().warp_markers = vec![WarpMarker {
        source_secs: 0.5,
        offset_ticks: 480,
    }];
    let json = project.to_json_pretty().unwrap();
    // A format-1 file stored the song tick under `clip_tick`.
    let legacy = json
        .replace(
            &format!(
                "\"format_version\": {}",
                Project::demo_4bar().required_format_version()
            ),
            "\"format_version\": 1",
        )
        .replace("\"offset_ticks\": 480", "\"clip_tick\": 1440");
    assert!(legacy.contains("\"clip_tick\": 1440"));
    let loaded = Project::from_json(&legacy).unwrap();
    let clip = loaded.audio_clip(track, id).unwrap();
    assert_eq!(clip.warp_markers[0].offset_ticks, 480);
    // Current-format files round-trip unchanged.
    let reloaded = Project::from_json(&json).unwrap();
    assert_eq!(
        reloaded.audio_clip(track, id).unwrap().warp_markers[0].offset_ticks,
        480
    );
}

#[test]
fn version_three_projects_upgrade_and_save_meter_and_pattern_data() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let clip = project.add_pattern(track, 0).unwrap();
    project.signature_points.push(crate::SignaturePoint {
        tick: 4100,
        signature: TimeSignature {
            numerator: 3,
            denominator: 4,
        },
    });
    // Early builds wrote these fields with the old version stamp.
    project.format_version = 3;
    let loaded = Project::from_json(&serde_json::to_string(&project).unwrap()).unwrap();
    assert_eq!(loaded.format_version, CURRENT_FORMAT_VERSION);
    let saved = loaded.to_json_pretty().unwrap();
    let raw: Project = serde_json::from_str(&saved).unwrap();
    assert!(raw.format_version > 3);
    assert_eq!(raw.signature_points, project.signature_points);
    assert_eq!(
        raw.clip(track, clip).unwrap().pattern,
        project.clip(track, clip).unwrap().pattern
    );
}

#[test]
fn future_format_version_is_rejected() {
    let json = Project::demo_4bar().to_json_pretty().unwrap();
    let future = json.replace(
        &format!(
            "\"format_version\": {}",
            Project::demo_4bar().required_format_version()
        ),
        "\"format_version\": 999",
    );
    let err = Project::from_json_with_report(&future).unwrap_err();
    assert!(
        err.to_string().contains("newer version of OverDAW"),
        "clear version error: {err}"
    );
    assert!(Project::from_json(&future).is_err());
}

#[test]
fn future_format_version_wins_over_an_incompatible_schema() {
    // A newer OverDAW may change a field's shape. The user must still be
    // told the file is from a newer version, not see a serde field error.
    let future = r#"{"format_version": 999, "tracks": "a future shape"}"#;
    let err = Project::from_json_with_report(future).unwrap_err();
    let text = err.to_string();
    assert!(text.contains("newer version of OverDAW"), "{text}");
    assert!(
        !text.contains("  "),
        "no stray spaces in the message: {text}"
    );
}

#[test]
fn sanitized_with_report_records_repairs() {
    let mut project = Project::demo_4bar();
    // Duplicate track ID (the added track takes tracks[0]'s id).
    let first_id = project.tracks[0].id;
    let second = project.add_track("Second").unwrap();
    project.track_mut(second).unwrap().id = first_id;
    // Invalid output bus.
    project.tracks[0].output_bus = Some(999_999);
    // MAX_TRACKS + 2 tracks.
    while project.tracks.len() < MAX_TRACKS + 2 {
        let mut extra = project.tracks[0].clone();
        extra.id = 100_000 + project.tracks.len() as u64;
        project.tracks.push(extra);
    }
    let (clean, notes) = project.sanitized_with_report();
    assert_eq!(clean.tracks.len(), MAX_TRACKS);
    assert!(
        notes.iter().any(|n| n.contains("truncated")),
        "truncation noted: {notes:?}"
    );
    assert!(
        notes.iter().any(|n| n.contains("zero/duplicate")),
        "duplicate IDs noted: {notes:?}"
    );
    assert!(
        notes.iter().any(|n| n.contains("output bus")),
        "invalid bus noted: {notes:?}"
    );
    // IDs are unique and nonzero after repair.
    let mut ids: Vec<u64> = clean.tracks.iter().map(|t| t.id).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), clean.tracks.len());
    assert!(ids.iter().all(|&id| id > 0));
}

#[test]
fn crafted_out_of_bounds_automation_slot_resolves_within_effect_bounds() {
    let mut base = Project::demo_4bar();
    let tid = base.tracks[0].id;
    base.track_mut(tid)
        .unwrap()
        .clap_effects
        .push(ClapPluginConfig {
            bundle_path: crate::BUILTIN_CLAP_BUNDLE.to_owned(),
            plugin_id: crate::BUILTIN_DELAY_ID.to_owned(),
            plugin_name: "OverDAW Delay".to_owned(),
            uid: 42,
            ..Default::default()
        });
    base.track_mut(tid)
        .unwrap()
        .param_automation
        .push(ParamLane {
            slot: 255,
            plugin_uid: 42,
            param_id: 0,
            lane: AutomationLane {
                enabled: true,
                points: vec![AutomationPoint {
                    tick: 0,
                    value: 0.5,
                    curve: 0.0,
                }],
            },
            ..Default::default()
        });
    base.track_mut(tid)
        .unwrap()
        .param_automation
        .push(ParamLane {
            slot: 255,
            plugin_uid: 0,
            param_id: 1,
            lane: AutomationLane {
                enabled: true,
                points: vec![AutomationPoint {
                    tick: 0,
                    value: 0.25,
                    curve: 0.0,
                }],
            },
            ..Default::default()
        });
    let json = base.to_json_pretty().unwrap();
    let (loaded, _notes) = Project::from_json_with_report(&json).unwrap();
    let lanes = &loaded.track(tid).unwrap().param_automation;
    assert_eq!(lanes.len(), 1);
    assert_eq!(lanes[0].slot, 1);
    assert_eq!(lanes[0].plugin_uid, 42);
}
#[test]
fn state_blob_serializes_as_base64_string() {
    for len in [0_usize, 1, 2, 3, 1024] {
        let data: Vec<u8> = (0..len)
            .map(|i| {
                if i % 97 == 0 {
                    0
                } else if i % 89 == 0 {
                    0xFF
                } else {
                    (i * 31 % 256) as u8
                }
            })
            .collect();
        let config = ClapPluginConfig {
            bundle_path: "x.clap".to_owned(),
            plugin_id: "p".to_owned(),
            state_blob: data.clone().into(),
            ..Default::default()
        };
        let json = serde_json::to_string(&config).unwrap();
        assert!(
            json.contains("\"state_blob\":\""),
            "len {len} serializes as a string: {json}"
        );
        assert!(!json.contains("\"state_blob\":["));
        if len == 1024 {
            let legacy_len = serde_json::to_string(&data).unwrap().len();
            assert!(
                json.len() < legacy_len,
                "base64 ({}) smaller than legacy array ({legacy_len})",
                json.len()
            );
        }
        let back: ClapPluginConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(&*back.state_blob, data.as_slice(), "len {len} round-trips");
    }
}

#[test]
fn state_blob_deserializes_legacy_integer_array() {
    let legacy = r#"{"bundle_path":"x.clap","plugin_id":"p","state_blob":[79,68,83,76,0,255,42]}"#;
    let config: ClapPluginConfig = serde_json::from_str(legacy).unwrap();
    assert_eq!(&*config.state_blob, &[79, 68, 83, 76, 0, 255, 42]);
    let resaved = serde_json::to_string(&config).unwrap();
    assert!(
        resaved.contains("\"state_blob\":\"T0RTTAD/Kg==\""),
        "re-serializes as base64: {resaved}"
    );
}

fn point(tick: u64, value: f32) -> AutomationPoint {
    AutomationPoint {
        tick,
        value,
        curve: 0.0,
    }
}

fn active_lane(points: Vec<AutomationPoint>) -> AutomationLane {
    AutomationLane {
        enabled: true,
        points,
    }
}

fn valid_master_effect() -> ClapPluginConfig {
    ClapPluginConfig {
        bundle_path: "test.clap".to_owned(),
        plugin_id: "org.test.effect".to_owned(),
        ..Default::default()
    }
}

#[test]
fn send_and_master_automation_round_trip_and_compile() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let ret = project.add_return_track("Delay").unwrap();
    project
        .track_mut(track)
        .unwrap()
        .send_automation
        .push(SendLane {
            return_id: ret,
            lane: active_lane(vec![point(0, 0.0), point(960, 1.0)]),
        });
    project.master_volume_automation = active_lane(vec![point(0, 1.0), point(1_920, 0.0)]);
    project.master_effects.push(valid_master_effect());
    project.master_param_automation.push(ParamLane {
        plugin_uid: 0,
        slot: 1,
        param_id: 7,
        name: "Mix".to_owned(),
        min: 0.0,
        max: 1.0,
        stepped: false,
        lane: active_lane(vec![point(0, 0.25)]),
    });

    let json = project.to_json_pretty().unwrap();
    let back: Project = serde_json::from_str(&json).unwrap();
    assert_eq!(
        back.track(track).unwrap().send_automation,
        project.track(track).unwrap().send_automation
    );
    assert_eq!(
        back.master_volume_automation,
        project.master_volume_automation
    );
    assert_eq!(
        back.master_param_automation,
        project.master_param_automation
    );

    let sequence = project.compile_sequence();
    let track_auto = sequence
        .automation
        .iter()
        .find(|a| a.track_id == track)
        .expect("track automation");
    assert_eq!(track_auto.sends.len(), 1);
    assert_eq!(track_auto.sends[0].return_id, ret);
    assert_eq!(sequence.master_volume.len(), 2);
    assert_eq!(sequence.master_params.len(), 1);
}

#[test]
fn deleting_a_return_cleans_send_automation() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let ret = project.add_return_track("Reverb").unwrap();
    project
        .track_mut(track)
        .unwrap()
        .send_automation
        .push(SendLane {
            return_id: ret,
            lane: active_lane(vec![point(0, 0.5)]),
        });
    project.track_mut(track).unwrap().sends.push(TrackSend {
        return_id: ret,
        level: 0.5,
        pre_fader: false,
    });
    assert!(project.delete_track(ret));
    let track = project.track(track).unwrap();
    assert!(track.send_automation.is_empty());
    assert!(track.sends.is_empty());
}

#[test]
fn sanitize_strips_orphan_master_param_automation() {
    let mut project = Project::demo_4bar();
    project.master_effects.push(valid_master_effect());
    project.master_param_automation.push(ParamLane {
        plugin_uid: 0,
        slot: 1,
        param_id: 1,
        name: "A".to_owned(),
        min: 0.0,
        max: 1.0,
        stepped: false,
        lane: active_lane(vec![point(0, 0.5)]),
    });
    project.master_param_automation.push(ParamLane {
        plugin_uid: 0,
        slot: 2,
        param_id: 1,
        name: "B".to_owned(),
        min: 0.0,
        max: 1.0,
        stepped: false,
        lane: active_lane(vec![point(0, 0.5)]),
    });
    let (project, _) = project.sanitized_with_report();
    assert_eq!(project.master_param_automation.len(), 1);
    assert_eq!(project.master_param_automation[0].slot, 1);
}

#[test]
fn master_invalid_first_insert_keeps_later_lane_and_mapping() {
    let mut project = Project::demo_4bar();
    project.master_effects = vec![ClapPluginConfig::default(), valid_master_effect()];
    project.master_param_automation.push(ParamLane {
        plugin_uid: 0,
        slot: 2,
        param_id: 7,
        name: "Mix".to_owned(),
        min: 0.0,
        max: 1.0,
        stepped: false,
        lane: active_lane(vec![point(0, 0.25)]),
    });
    project.midi_mappings.push(MidiMapping {
        source: MidiControlSource {
            channel: 0,
            kind: MidiLearnSourceKind::Cc(30),
        },
        target: MidiLearnTarget::ClapParam {
            track_id: MASTER_BUS_ID,
            slot: 2,
            param_id: 7,
            plugin_uid: 0,
        },
        min: 0.0,
        max: 1.0,
        invert: false,
    });

    let (project, _) = project.sanitized_with_report();
    assert_eq!(project.master_effects.len(), 1);
    let uid = project.master_effects[0].uid;
    assert_ne!(uid, 0);
    assert_eq!(project.master_param_automation.len(), 1);
    assert_eq!(project.master_param_automation[0].slot, 1);
    assert_eq!(project.master_param_automation[0].plugin_uid, uid);
    assert_eq!(project.midi_mappings.len(), 1);
    assert!(matches!(
        project.midi_mappings[0].target,
        MidiLearnTarget::ClapParam {
            track_id: MASTER_BUS_ID,
            slot: 1,
            plugin_uid,
            ..
        } if plugin_uid == uid
    ));
}

#[test]
fn sanitize_never_allocates_the_master_sentinel_id() {
    let mut project = Project::demo_4bar();
    project.next_id = u64::MAX;
    for note in &mut project.tracks[0].clips[0].notes {
        note.id = MASTER_BUS_ID;
    }
    let mut project = project.sanitized();
    assert!(
        project
            .tracks
            .iter()
            .flat_map(|track| track.clips.iter())
            .flat_map(|clip| clip.notes.iter())
            .all(|note| note.id != MASTER_BUS_ID)
    );
    assert_ne!(project.next_id, MASTER_BUS_ID);
    assert_ne!(project.allocate_id(), MASTER_BUS_ID);
}

#[test]
fn midi_mappings_filter_invalid_targets_before_truncating() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    for i in 0..256_u16 {
        project.midi_mappings.push(MidiMapping {
            source: MidiControlSource {
                channel: (i / 128) as u8,
                kind: MidiLearnSourceKind::Cc((i % 128) as u8),
            },
            target: MidiLearnTarget::TrackVolume {
                track_id: 1_000_000,
            },
            min: 0.0,
            max: 1.0,
            invert: false,
        });
    }
    for i in 0..10_u16 {
        project.midi_mappings.push(MidiMapping {
            source: MidiControlSource {
                channel: 2,
                kind: MidiLearnSourceKind::Note(i as u8),
            },
            target: MidiLearnTarget::TrackVolume { track_id: track },
            min: 0.0,
            max: 1.0,
            invert: false,
        });
    }
    let project = project.sanitized();
    assert_eq!(project.midi_mappings.len(), 10);
    assert!(project.midi_mappings.iter().all(|mapping| matches!(
        mapping.target,
        MidiLearnTarget::TrackVolume { track_id } if track_id == track
    )));
}

#[test]
fn punch_region_round_trips_and_repairs_invalid_out_bounds() {
    let mut project = Project::demo_4bar();
    let bar = project.transport.time_signature.ticks_per_bar();
    project.transport.punch_region = crate::time::PunchRegion {
        punch_in: true,
        punch_out: true,
        start_tick: bar,
        end_tick: 0,
    };
    let json = project.to_json_pretty().unwrap();
    let back: Project = serde_json::from_str(&json).unwrap();
    assert!(back.transport.punch_region.punch_out);
    let (project, _) = project.sanitized_with_report();
    assert_eq!(project.transport.punch_region.start_tick, bar);
    assert_eq!(project.transport.punch_region.end_tick, bar * 2);
    assert!(project.transport.punch_region.is_valid());
}

#[test]
fn midi_mappings_round_trip_and_clean_up_with_their_track() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let _other = project.add_track("Other").unwrap();
    let ret = project.add_return_track("Delay").unwrap();
    project.midi_mappings.push(MidiMapping {
        source: MidiControlSource {
            channel: 3,
            kind: MidiLearnSourceKind::Cc(74),
        },
        target: MidiLearnTarget::TrackSend {
            track_id: track,
            return_id: ret,
        },
        min: 0.0,
        max: 1.0,
        invert: false,
    });
    project.midi_mappings.push(MidiMapping {
        source: MidiControlSource {
            channel: 0,
            kind: MidiLearnSourceKind::Note(60),
        },
        target: MidiLearnTarget::TrackVolume { track_id: track },
        min: 0.0,
        max: 1.0,
        invert: true,
    });
    let json = project.to_json_pretty().unwrap();
    let back: Project = serde_json::from_str(&json).unwrap();
    assert_eq!(back.midi_mappings, project.midi_mappings);
    assert!(back.midi_mappings[1].invert);

    assert!(project.delete_track(track));
    assert!(project.midi_mappings.is_empty());
}

#[test]
fn midi_channels_are_clamped_on_load() {
    let mut project = Project::demo_4bar();
    project.tracks[0].midi_input_channel = Some(200);
    project.tracks[0].midi_output_channel = 200;
    project.midi_mappings.push(MidiMapping {
        source: MidiControlSource {
            channel: 200,
            kind: MidiLearnSourceKind::Cc(1),
        },
        target: MidiLearnTarget::MasterVolume,
        min: 0.0,
        max: 1.0,
        invert: false,
    });
    let (project, _) = project.sanitized_with_report();
    assert_eq!(project.tracks[0].midi_input_channel, Some(15));
    assert_eq!(project.tracks[0].midi_output_channel, 15);
    assert_eq!(project.midi_mappings[0].source.channel, 15);
}

#[test]
fn midi_mapping_cc_and_range_clamped_on_load() {
    let mut project = Project::demo_4bar();
    let mapping = |channel, kind, min, max| MidiMapping {
        source: MidiControlSource { channel, kind },
        target: MidiLearnTarget::MasterVolume,
        min,
        max,
        invert: false,
    };
    project.midi_mappings = vec![
        mapping(0, MidiLearnSourceKind::Cc(200), f32::NAN, 2.0),
        mapping(1, MidiLearnSourceKind::Note(255), -0.5, f32::INFINITY),
        mapping(2, MidiLearnSourceKind::Cc(7), 0.8, 0.2),
    ];
    let (project, _) = project.sanitized_with_report();
    assert_eq!(project.midi_mappings.len(), 3);
    assert_eq!(
        project.midi_mappings[0].source.kind,
        MidiLearnSourceKind::Cc(127)
    );
    assert_eq!(project.midi_mappings[0].min, 0.0);
    assert_eq!(project.midi_mappings[0].max, 1.0);
    assert_eq!(
        project.midi_mappings[1].source.kind,
        MidiLearnSourceKind::Note(127)
    );
    assert_eq!(project.midi_mappings[1].min, 0.0);
    assert_eq!(project.midi_mappings[1].max, 1.0);
    // min > max swaps after clamping into 0..=1.
    assert_eq!(project.midi_mappings[2].min, 0.2);
    assert_eq!(project.midi_mappings[2].max, 0.8);
}

#[test]
fn delete_return_track_removes_tracksend_mappings() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let ret = project.add_return_track("Delay").unwrap();
    project.midi_mappings.push(MidiMapping {
        source: MidiControlSource {
            channel: 0,
            kind: MidiLearnSourceKind::Cc(74),
        },
        target: MidiLearnTarget::TrackSend {
            track_id: track,
            return_id: ret,
        },
        min: 0.0,
        max: 1.0,
        invert: false,
    });
    assert!(project.delete_track(ret));
    assert!(
        project.midi_mappings.is_empty(),
        "send mapping to the deleted return must be dropped"
    );
}

#[test]
fn orphan_clap_param_mapping_stripped_after_invalid_plugin_removed() {
    let mut project = Project::demo_4bar();
    let track_id = project.tracks[0].id;
    let fx = |id: &str, bundle: &str| ClapPluginConfig {
        bundle_path: bundle.to_owned(),
        plugin_id: id.to_owned(),
        ..Default::default()
    };
    project.tracks[0].clap_effects = vec![fx("bad", ""), fx("good", "builtin:overdaw")];
    for (channel, slot) in [(0_u8, 1_u8), (1, 2)] {
        project.midi_mappings.push(MidiMapping {
            source: MidiControlSource {
                channel,
                kind: MidiLearnSourceKind::Cc(10),
            },
            target: MidiLearnTarget::ClapParam {
                plugin_uid: 0,
                track_id,
                slot,
                param_id: 3,
            },
            min: 0.0,
            max: 1.0,
            invert: false,
        });
    }
    let (project, _) = project.sanitized_with_report();
    assert_eq!(project.tracks[0].clap_effects.len(), 1);
    let slots: Vec<u8> = project
        .midi_mappings
        .iter()
        .filter_map(|mapping| match mapping.target {
            MidiLearnTarget::ClapParam { slot, .. } => Some(slot),
            _ => None,
        })
        .collect();
    assert_eq!(slots, vec![1], "slot-2 mapping orphaned by the strip");
}

#[test]
fn remap_midi_helpers_follow_slot_and_modulator_changes() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let other = project.add_track("Other").unwrap();
    let fx = |id: &str| ClapPluginConfig {
        plugin_id: id.to_owned(),
        ..Default::default()
    };
    project.track_mut(track).unwrap().clap_effects = vec![fx("a"), fx("b")];
    project.track_mut(other).unwrap().clap_effects = vec![fx("c")];
    let push = |channel: u8, target: MidiLearnTarget| MidiMapping {
        source: MidiControlSource {
            channel,
            kind: MidiLearnSourceKind::Cc(1),
        },
        target,
        min: 0.0,
        max: 1.0,
        invert: false,
    };
    project.midi_mappings = vec![
        push(
            0,
            MidiLearnTarget::ClapParam {
                plugin_uid: 0,
                track_id: track,
                slot: 1,
                param_id: 9,
            },
        ),
        push(
            1,
            MidiLearnTarget::ClapParam {
                plugin_uid: 0,
                track_id: track,
                slot: 2,
                param_id: 9,
            },
        ),
        push(
            2,
            MidiLearnTarget::TrackMacro {
                track_id: track,
                mod_index: 0,
            },
        ),
        push(
            3,
            MidiLearnTarget::ClapParam {
                plugin_uid: 0,
                track_id: other,
                slot: 1,
                param_id: 9,
            },
        ),
    ];
    // Bind the mappings to the plug-ins at their slots, then remove
    // slot 1's plug-in: its mapping dies; slot 2 shifts down to 1.
    project.normalize_plugin_refs();
    project.track_mut(track).unwrap().clap_effects.remove(0);
    project.normalize_plugin_refs();
    let slots: Vec<(u64, u8)> = project
        .midi_mappings
        .iter()
        .filter_map(|mapping| match mapping.target {
            MidiLearnTarget::ClapParam { track_id, slot, .. } => Some((track_id, slot)),
            _ => None,
        })
        .collect();
    assert_eq!(slots, vec![(track, 1), (other, 1)]);
    project.remap_midi_mod_indices(track, |_| None);
    assert!(
        project
            .midi_mappings
            .iter()
            .all(|m| !matches!(m.target, MidiLearnTarget::TrackMacro { .. })),
        "removed modulator's macro mapping must be dropped"
    );
}

#[test]
fn old_audio_clip_json_defaults_pitch_and_stretch_fields() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    project
        .add_audio_clip(track, "Loop", "loop.wav", 0, 1_920)
        .unwrap();
    let clip = project.track(track).unwrap().audio_clips[0].clone();
    let mut value = serde_json::to_value(&clip).unwrap();
    let object = value.as_object_mut().unwrap();
    object.remove("pitch_semitones");
    object.remove("detune_cents");
    object.remove("stretch_mode");
    let loaded: AudioClip = serde_json::from_value(value).unwrap();
    assert_eq!(loaded.pitch_semitones, 0);
    assert_eq!(loaded.detune_cents, 0.0);
    assert_eq!(loaded.stretch_mode, StretchMode::Spectral);
    assert!(!loaded.has_pitch_shift());
    let json = serde_json::to_string(&loaded).unwrap();
    assert!(!json.contains("pitch_semitones"));
    assert!(!json.contains("detune_cents"));
    assert!(json.contains("\"stretch_mode\":\"Spectral\""));
}

#[test]
fn audio_clip_pitch_and_detune_are_clamped_on_load() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    project
        .add_audio_clip(track, "Loop", "loop.wav", 0, 1_920)
        .unwrap();
    {
        let clip = &mut project.track_mut(track).unwrap().audio_clips[0];
        clip.pitch_semitones = 100;
        clip.detune_cents = 500.0;
    }
    let (project, _) = project.sanitized_with_report();
    let clip = &project.track(track).unwrap().audio_clips[0];
    assert_eq!(clip.pitch_semitones, 24);
    assert_eq!(clip.detune_cents, 100.0);
    assert!((clip.total_pitch_semitones() - 25.0).abs() < 1e-4);
}

#[test]
fn time_edits_shift_send_and_master_automation() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let ret = project.add_return_track("Delay").unwrap();
    project
        .track_mut(track)
        .unwrap()
        .send_automation
        .push(SendLane {
            return_id: ret,
            lane: active_lane(vec![point(0, 0.0), point(960, 1.0)]),
        });
    project.master_volume_automation = active_lane(vec![point(0, 1.0), point(960, 0.5)]);
    project.master_param_automation.push(ParamLane {
        plugin_uid: 0,
        slot: 1,
        param_id: 1,
        name: "Mix".to_owned(),
        min: 0.0,
        max: 1.0,
        stepped: false,
        lane: active_lane(vec![point(0, 0.0), point(960, 1.0)]),
    });

    let original = project.clone();
    let lanes = |p: &Project| {
        let view = p.track(track).unwrap();
        [
            view.send_automation[0].lane.clone(),
            p.master_volume_automation.clone(),
            p.master_param_automation[0].lane.clone(),
        ]
    };
    project.insert_time(480, 480);
    for lane in lanes(&project) {
        assert_eq!(lane.points.first().unwrap().tick, 0);
        assert_eq!(lane.points.last().unwrap().tick, 1_440, "{lane:?}");
        // The ramp holds its value across the inserted gap.
        let held = lane.value_at(479).unwrap();
        assert!((lane.value_at(720).unwrap() - held).abs() < 1e-3);
    }

    project.delete_time(480, 960);
    for (now, before) in lanes(&project).iter().zip(lanes(&original).iter()) {
        for tick in (0..=1_200).step_by(40) {
            let (a, b) = (now.value_at(tick).unwrap(), before.value_at(tick).unwrap());
            assert!((a - b).abs() < 1e-2, "tick {tick}: {a} vs {b}");
        }
    }

    project.duplicate_time(0, 960);
    let track = project.track(track).unwrap();
    assert!(track.send_automation[0].lane.points.len() >= 3);
    assert!(project.master_volume_automation.points.len() >= 3);
    assert!(project.master_param_automation[0].lane.points.len() >= 3);
    assert!(
        track.send_automation[0]
            .lane
            .points
            .iter()
            .any(|p| p.tick == 960 && p.value == 0.0),
        "duplicated point lands one section later"
    );
}

#[test]
fn group_only_project_gains_an_instrument_track() {
    let mut project = Project::demo_4bar();
    let group = project.add_group_track("Bus").unwrap();
    let ret = project.add_return_track("Verb").unwrap();
    project.tracks.retain(|t| t.id == group || t.id == ret);
    assert!(project.tracks.iter().all(|t| t.is_group() || t.is_return()));
    let (clean, notes) = project.sanitized_with_report();
    assert!(
        clean.tracks.iter().any(|t| t.kind == TrackKind::Instrument),
        "a bus-only project must get an instrument track"
    );
    assert!(notes.iter().any(|n| n.contains("bus-only")), "{notes:?}");
    assert!(clean.tracks.len() <= MAX_TRACKS);
}

#[test]
fn excess_buses_are_demoted_without_adding_a_track() {
    // MAX_RETURNS + 1 returns and nothing else: the extra return is
    // demoted to an instrument, so no fresh track is needed.
    let mut project = Project::demo_4bar();
    let first = project.tracks[0].id;
    let mut ids = Vec::new();
    for i in 0..MAX_RETURNS {
        ids.push(project.add_return_track(format!("R{i}")).unwrap());
    }
    let extra: Track = (*project.tracks[0]).clone();
    project.tracks.retain(|t| t.id != first);
    let mut demoted = extra;
    demoted.kind = TrackKind::Return;
    demoted.id = 999_999;
    project.tracks.push(Shared::new(demoted));
    let count = project.tracks.len();
    let clean = project.sanitized();
    assert_eq!(clean.tracks.len(), count, "no extra track pushed");
    assert_eq!(clean.return_count(), MAX_RETURNS);
    assert_eq!(
        clean
            .tracks
            .iter()
            .filter(|t| t.kind == TrackKind::Instrument)
            .count(),
        1
    );
}

#[test]
fn region_repair_uses_the_local_meter() {
    let mut project = Project::demo_4bar();
    project.signature_points.push(crate::SignaturePoint {
        tick: 3840,
        signature: TimeSignature {
            numerator: 3,
            denominator: 8,
        },
    });
    project.transport.loop_region.start_tick = 3840;
    project.transport.loop_region.end_tick = 0;
    project.transport.punch_region.punch_out = true;
    project.transport.punch_region.start_tick = 5280;
    project.transport.punch_region.end_tick = 0;
    let clean = project.sanitized();
    assert_eq!(clean.transport.loop_region.end_tick, 5280);
    assert_eq!(clean.transport.punch_region.end_tick, 6720);
}

#[test]
fn unsupported_time_signature_denominator_falls_back_to_quarters() {
    for (bad, expect) in [(3_u8, 4_u8), (0, 4), (6, 4), (64, 4), (8, 8), (32, 32)] {
        let mut project = Project::demo_4bar();
        project.transport.time_signature.denominator = bad;
        let clean = project.sanitized();
        assert_eq!(clean.transport.time_signature.denominator, expect, "{bad}");
    }
}

#[test]
fn invalid_duplicate_param_lane_does_not_shadow_a_valid_one() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let lane = |min: f64, max: f64| ParamLane {
        slot: 1,
        plugin_uid: 0,
        param_id: 7,
        name: "Cutoff".into(),
        min,
        max,
        stepped: false,
        lane: AutomationLane::default(),
    };
    {
        let t = project.track_mut(track).unwrap();
        t.clap_effects.push(ClapPluginConfig {
            plugin_id: "fx".into(),
            bundle_path: "fx.clap".into(),
            ..Default::default()
        });
        // First lane is invalid (max < min) and dropped; the valid one
        // with the same key must survive.
        t.param_automation = vec![lane(1.0, 0.0), lane(0.0, 1.0)];
    }
    project.master_effects.push(ClapPluginConfig {
        plugin_id: "mfx".into(),
        bundle_path: "fx.clap".into(),
        ..Default::default()
    });
    project.master_param_automation = vec![lane(1.0, 0.0), lane(0.0, 1.0)];
    let clean = project.sanitized();
    let t = clean.track(track).unwrap();
    assert_eq!(t.param_automation.len(), 1);
    assert_eq!(t.param_automation[0].max, 1.0);
    assert_eq!(clean.master_param_automation.len(), 1);
    assert_eq!(clean.master_param_automation[0].max, 1.0);
}

#[test]
fn next_id_never_reuses_an_existing_plugin_uid() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let high = project.next_id + 1_000;
    project.track_mut(track).unwrap().clap_effects = vec![ClapPluginConfig {
        plugin_id: "fx".into(),
        uid: high,
        ..Default::default()
    }];
    project.master_effects = vec![ClapPluginConfig {
        plugin_id: "mfx".into(),
        uid: high + 5,
        ..Default::default()
    }];
    project.ensure_valid_next_id();
    assert!(project.next_id > high + 5);
    // A second effect with uid 0 gets a fresh uid that cannot collide.
    project
        .track_mut(track)
        .unwrap()
        .clap_effects
        .push(ClapPluginConfig {
            plugin_id: "fx2".into(),
            ..Default::default()
        });
    project.normalize_plugin_refs();
    let effects = &project.track(track).unwrap().clap_effects;
    assert_eq!(effects[0].uid, high, "existing identity kept");
    assert_ne!(effects[1].uid, high);
    assert_ne!(effects[1].uid, 0);
}

/// Looped (4 cycles of 1,920 ticks) warped clip: one pin at 960 ticks
/// into each cycle maps to 0.75 s of a 1 s source window.
fn looped_warped_clip(length: u64) -> (Project, u64, u64) {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let id = project
        .add_audio_clip(track, "Loop", "loop.wav", 0, 1_920)
        .unwrap();
    {
        let clip = project.audio_clip_mut(track, id).unwrap();
        clip.source_window_secs = Some(1.0);
        clip.looped = true;
        clip.loop_length_ticks = Some(1_920);
        clip.set_length_ticks(length);
        clip.warp_markers = vec![WarpMarker {
            source_secs: 0.75,
            offset_ticks: 960,
        }];
    }
    (project, track, id)
}

#[test]
fn splitting_a_looped_warped_clip_keeps_pins_in_every_cycle() {
    // (cut tick, expected piece-relative pin offset): cycle zero, cycle
    // one, and the last cycle.
    for cut in [480_u64, 1_920 + 480, 3 * 1_920 + 480] {
        let (mut project, track, id) = looped_warped_clip(4 * 1_920);
        let ids = project.split_audio_clip(track, id, cut).unwrap();
        let right = project.audio_clip(track, ids[1]).unwrap();
        assert!(!right.looped, "partial cycle becomes an unlooped slice");
        assert_eq!(
            right.warp_markers,
            vec![WarpMarker {
                source_secs: 0.75,
                offset_ticks: 480
            }],
            "pin of the cycle containing tick {cut} survives"
        );
        assert!(
            (right.offset_secs - 0.375).abs() < 1e-9,
            "slice starts mid-segment on the warp curve, got {}",
            right.offset_secs
        );
    }
}

#[test]
fn looped_rebase_handles_boundaries_and_partial_last_cycle() {
    let (project, track, id) = looped_warped_clip(3 * 1_920 + 1_240);
    let clip = project.audio_clip(track, id).unwrap().clone();
    // Partial last cycle: pin at 5,760 + 960 still lies inside the clip.
    assert_eq!(
        rebase_warp_markers(&clip, 6_000, clip.end_tick()),
        vec![WarpMarker {
            source_secs: 0.75,
            offset_ticks: 720
        }]
    );
    // A range crossing a cycle boundary keeps markers strictly
    // increasing in both axes (the repeat would run source backwards).
    let crossing = rebase_warp_markers(&clip, 2_400, 5_000);
    assert_eq!(
        crossing,
        vec![WarpMarker {
            source_secs: 0.75,
            offset_ticks: 480
        }]
    );
    // Exactly on a pin is excluded (the piece starts there).
    assert!(rebase_warp_markers(&clip, 2_880, 3_840).is_empty());
    // Non-looped clips are unchanged by the cycle logic.
    let mut flat = clip.clone();
    flat.looped = false;
    flat.loop_length_ticks = None;
    assert_eq!(rebase_warp_markers(&flat, 2_400, 5_000), Vec::new());
    assert_eq!(rebase_warp_markers(&flat, 480, 1_920).len(), 1);
}

#[test]
fn comping_a_later_cycle_of_a_looped_warped_clip_keeps_its_pin() {
    let (mut project, track, id) = looped_warped_clip(4 * 1_920);
    {
        let clip = project.audio_clip_mut(track, id).unwrap();
        clip.takes = vec![
            AudioTake {
                recording_gaps: Vec::new(),
                recording_errors: 0,
                name: "1".into(),
                file_path: "loop.wav".into(),
                offset_secs: 0.0,
            },
            // A second loop pass of the same recording (same file and
            // window): its pins still apply after the comp.
            AudioTake {
                recording_gaps: Vec::new(),
                recording_errors: 0,
                name: "2".into(),
                file_path: "loop.wav".into(),
                offset_secs: 0.0,
            },
        ];
    }
    assert!(project.comp_audio_take_range(track, id, 1, 2_400, 3_000));
    let with_pin = project
        .track(track)
        .unwrap()
        .audio_clips
        .iter()
        .filter(|c| c.start_tick >= 1_920 && c.start_tick < 3_840 && !c.looped)
        .all(|c| {
            let pin = 1_920 + 960;
            !(c.start_tick < pin && c.end_tick() > pin)
                || c.warp_markers
                    .iter()
                    .any(|m| c.start_tick + m.offset_ticks == pin)
        });
    assert!(with_pin, "every unlooped piece spanning the pin keeps it");
    let middle = project
        .track(track)
        .unwrap()
        .audio_clips
        .iter()
        .find(|c| c.start_tick == 2_400)
        .unwrap()
        .clone();
    assert_eq!(middle.active_take, 1);
    assert_eq!(middle.warp_markers.len(), 1, "cycle-one pin kept");
}

#[test]
fn whole_cycle_left_extension_clamped_by_loop_budget_keeps_the_end() {
    let cycle = 1_920_u64;
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let id = project
        .add_audio_clip(track, "Loop", "loop.wav", 10 * cycle, cycle)
        .unwrap();
    {
        let clip = project.audio_clip_mut(track, id).unwrap();
        clip.source_window_secs = Some(1.0);
        clip.looped = true;
        clip.loop_length_ticks = Some(cycle);
        clip.set_length_ticks((MAX_LOOP_ITERATIONS_PER_CLIP - 1) * cycle);
    }
    let end = project.audio_clip(track, id).unwrap().end_tick();
    // Ask for two more cycles; only one fits the per-clip budget.
    assert_eq!(
        project.trim_audio_clip_start(track, id, 8 * cycle),
        Some(id)
    );
    let clip = project.audio_clip(track, id).unwrap();
    assert_eq!(clip.end_tick(), end, "end stays put");
    assert_eq!(clip.start_tick, 9 * cycle);
    // Already at the budget: no change at all.
    assert_eq!(project.trim_audio_clip_start(track, id, 7 * cycle), None);
}

#[test]
fn partial_left_extension_of_a_looped_clip_has_no_seam_fade_out() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let id = project
        .add_audio_clip(track, "Loop", "loop.wav", 1_920, 1_920)
        .unwrap();
    {
        let clip = project.audio_clip_mut(track, id).unwrap();
        clip.source_window_secs = Some(1.0);
        clip.offset_secs = 0.5;
        clip.looped = true;
        clip.loop_length_ticks = Some(1_920);
        clip.set_length_ticks(3_840);
        clip.fade_out_ticks = 200;
    }
    assert_eq!(project.trim_audio_clip_start(track, id, 1_440), Some(id));
    let clips = &project.track(track).unwrap().audio_clips;
    let prepend = clips.iter().find(|c| c.start_tick == 1_440).unwrap();
    assert_eq!(prepend.fade_out_ticks, 0, "no fade-out at the splice seam");
    let remainder = clips.iter().find(|c| c.id == id).unwrap();
    assert_eq!(remainder.fade_out_ticks, 200, "clip end keeps its fade");
    assert_eq!(prepend.end_tick(), remainder.start_tick);
}

#[test]
fn duplicating_a_tempo_changing_section_keeps_fixed_tempo_audio_timing() {
    let mut project = Project::demo_4bar();
    project.transport.bpm = 120.0;
    project.tempo_points = vec![TempoPoint {
        tick: 1_920,
        bpm: 60.0,
    }];
    let track = project.tracks[0].id;
    // One second of fixed-tempo audio at 120 BPM (1,920 ticks).
    let id = project
        .add_audio_clip(track, "Vox", "vox.wav", 0, 1_920)
        .unwrap();
    project.audio_clip_mut(track, id).unwrap().follow_tempo = false;
    let original_secs = {
        let tempo = project.tempo_map();
        project
            .audio_clip(track, id)
            .unwrap()
            .source_duration_secs(&tempo)
    };
    project.duplicate_time(0, 3_840);
    let tempo = project.tempo_map();
    assert_eq!(
        tempo.bpm_at_tick(3_840),
        120.0,
        "copy starts at the section's tempo"
    );
    assert_eq!(
        tempo.bpm_at_tick(5_760),
        60.0,
        "and changes where the original did"
    );
    assert_eq!(
        tempo.bpm_at_tick(7_680),
        60.0,
        "material after resumes as before"
    );
    let copy = project
        .track(track)
        .unwrap()
        .audio_clips
        .iter()
        .find(|c| c.start_tick == 3_840)
        .unwrap()
        .clone();
    let copy_secs = tempo.tick_to_seconds(copy.end_tick()) - tempo.tick_to_seconds(3_840);
    assert!(
        (copy_secs - original_secs).abs() < 1e-9,
        "copy plays {copy_secs} s, original {original_secs} s"
    );
    // A section that already starts with a tempo point needs no extra one.
    let mut project = Project::demo_4bar();
    project.tempo_points = vec![
        TempoPoint {
            tick: 960,
            bpm: 90.0,
        },
        TempoPoint {
            tick: 1_920,
            bpm: 60.0,
        },
    ];
    project.duplicate_time(960, 1_920);
    let ticks: Vec<u64> = project.tempo_points.iter().map(|p| p.tick).collect();
    assert_eq!(ticks, vec![960, 1_920, 2_880]);
}

#[test]
fn join_clips_refuses_frozen_tracks() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let a = project.tracks[0].clips[0].id;
    let b = project.add_clip(track, "B", 15_360, 960).unwrap();
    let frozen_id = project.allocate_id();
    let mut frozen = project
        .add_audio_clip(track, "F", "frozen.wav", 0, 960)
        .and_then(|id| project.audio_clip(track, id).cloned())
        .unwrap();
    frozen.id = frozen_id;
    {
        let t = project.track_mut(track).unwrap();
        t.audio_clips.clear();
        t.frozen = Some(frozen);
    }
    let before = project.clone();
    assert_eq!(project.join_clips(track, &[a, b]), None);
    assert_eq!(project, before, "frozen sources untouched");
}

#[test]
fn oversized_chop_is_refused_before_allocating() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let clip = project.tracks[0].clips[0].id;
    let note = project.tracks[0].clips[0].notes[0].id;
    // A note lasting ~u64::MAX/2 ticks chopped at 1 tick would need
    // ~9e18 slices: refused instantly, nothing allocated or changed.
    project.clip_mut(track, clip).unwrap().notes[0].duration_ticks = u64::MAX / 2;
    let before = project.clone();
    assert_eq!(project.chop_notes(track, clip, &[note], 1), 0);
    assert_eq!(project, before);
    // Just past the budget (counting loop repeats) is refused too.
    let mut project = Project::demo_4bar();
    let half = MAX_COMPILED_NOTE_EVENTS as u64 / 2;
    project.clip_mut(track, clip).unwrap().notes[0].duration_ticks = half;
    let before = project.clone();
    assert_eq!(project.chop_notes(track, clip, &[note], 1), 0);
    assert_eq!(project, before);
    assert!(project.validate_loop_budgets().is_ok());
    // An ordinary chop still works.
    let mut project = Project::demo_4bar();
    assert_eq!(project.chop_notes(track, clip, &[note], 60), 1);
}

#[test]
fn duplicate_track_and_midi_import_preflight_the_note_budget() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let clip = project.tracks[0].clips[0].id;
    let template = project.tracks[0].clips[0].notes[0];
    let notes: Vec<MidiNote> = (0..70_000_u64)
        .map(|i| MidiNote {
            id: 1_000_000 + i,
            start_tick: i % 3_840,
            ..template
        })
        .collect();
    {
        let c = project.clip_mut(track, clip).unwrap();
        c.looped = false;
        c.notes = notes.clone();
    }
    project.ensure_valid_next_id();
    assert!(project.validate_loop_budgets().is_ok());
    let before = project.clone();
    assert_eq!(project.duplicate_track(track), None, "copy would not fit");
    assert_eq!(project, before);

    let imported = crate::ImportedMidi {
        tracks: vec![crate::midi::ImportedMidiTrack {
            name: "Dense".into(),
            notes,
            control_events: Vec::new(),
            source_content_ticks: 3_840,
            length_ticks: 3_840,
        }],
        bpm: Some(90.0),
        tempo_points: Vec::new(),
        signature_points: Vec::new(),
        time_signature: None,
    };
    assert!(project.import_midi(imported).is_empty());
    assert_eq!(project, before, "nothing adopted, no partial tracks");
}

#[test]
fn pressure_points_persist_clamp_and_follow_transposed_notes() {
    let mut project = Project::demo_4bar();
    let track = project.add_track("Aftertouch").unwrap();
    let clip = project.add_clip(track, "Press", 0, 3_840).unwrap();
    let held = project.add_note(track, clip, 60, 100, 0, 960).unwrap();
    project.add_note(track, clip, 64, 100, 0, 960).unwrap();
    project
        .add_control_point(track, clip, MidiControlKind::ChannelPressure, 0, 300)
        .unwrap();
    project
        .add_control_point(track, clip, MidiControlKind::PolyPressure(60), 240, 70)
        .unwrap();
    project
        .add_control_point(track, clip, MidiControlKind::PolyPressure(64), 240, 50)
        .unwrap();
    // Channel pressure clamps into the 7-bit range like a CC.
    assert!(
        project
            .clip(track, clip)
            .unwrap()
            .control_events
            .iter()
            .any(|p| p.kind == MidiControlKind::ChannelPressure && p.value == 127)
    );

    let json = project.to_json_pretty().unwrap();
    let mut loaded = Project::from_json(&json).unwrap();
    let kinds: Vec<_> = loaded
        .clip(track, clip)
        .unwrap()
        .control_events
        .iter()
        .map(|p| (p.kind, p.value))
        .collect();
    assert!(kinds.contains(&(MidiControlKind::ChannelPressure, 127)));
    assert!(kinds.contains(&(MidiControlKind::PolyPressure(60), 70)));
    assert!(kinds.contains(&(MidiControlKind::PolyPressure(64), 50)));

    // Transposing one note moves only its own poly pressure.
    assert!(loaded.transpose_notes(track, clip, &[held], 2));
    let kinds: Vec<_> = loaded
        .clip(track, clip)
        .unwrap()
        .control_events
        .iter()
        .map(|p| p.kind)
        .collect();
    assert!(kinds.contains(&MidiControlKind::PolyPressure(62)));
    assert!(kinds.contains(&MidiControlKind::PolyPressure(64)));
    assert!(!kinds.contains(&MidiControlKind::PolyPressure(60)));

    // Transposing the whole clip moves all of it.
    assert!(loaded.transpose_clip(track, clip, -12));
    let kinds: Vec<_> = loaded
        .clip(track, clip)
        .unwrap()
        .control_events
        .iter()
        .map(|p| p.kind)
        .collect();
    assert!(kinds.contains(&MidiControlKind::PolyPressure(50)));
    assert!(kinds.contains(&MidiControlKind::PolyPressure(52)));
}

#[test]
fn new_clips_fill_the_loop_only_when_they_start_at_its_start() {
    let mut project = Project::demo_4bar();
    let bar = project.signature_map().shift_bars(0, 1);
    project.transport.loop_region = LoopRegion::bars(0, 4, TimeSignature::FOUR_FOUR, true);
    assert_eq!(project.new_clip_length(0, 2 * bar), 4 * bar);
    assert_eq!(
        project.new_clip_length(bar, 2 * bar),
        2 * bar,
        "mid-loop keeps the default"
    );
    project.transport.loop_region.enabled = false;
    assert_eq!(project.new_clip_length(0, 2 * bar), 2 * bar);
}

/// A project whose first track's volume ramps 0 → 1 over ticks 0..1920.
fn ramp_project() -> (Project, u64) {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    project.track_mut(track).unwrap().volume_automation =
        active_lane(vec![point(0, 0.0), point(1_920, 1.0)]);
    (project, track)
}

fn volume_at(project: &Project, track: u64, tick: u64) -> f32 {
    project
        .track(track)
        .unwrap()
        .volume_automation
        .value_at(tick)
        .unwrap()
}

fn assert_near(actual: f32, expected: f32, what: &str) {
    assert!(
        (actual - expected).abs() < 2e-3,
        "{what}: {actual} != {expected}"
    );
}

#[test]
fn insert_time_holds_a_crossing_ramp_across_the_gap() {
    let (mut project, track) = ramp_project();
    assert!(project.insert_time(960, 960));
    assert_near(volume_at(&project, track, 480), 0.25, "before the gap");
    assert_near(
        volume_at(&project, track, 959),
        959.0 / 1_920.0,
        "gap start",
    );
    assert_near(volume_at(&project, track, 1_440), 0.5, "inside the gap");
    assert_near(volume_at(&project, track, 1_920), 0.5, "music resumes");
    assert_near(volume_at(&project, track, 2_400), 0.75, "shifted ramp");
    assert_near(volume_at(&project, track, 2_880), 1.0, "shifted end");
}

#[test]
fn delete_time_keeps_automation_on_both_sides_of_the_cut() {
    let (mut project, track) = ramp_project();
    assert!(project.delete_time(960, 1_920));
    assert_near(volume_at(&project, track, 480), 0.25, "left of the cut");
    assert_near(volume_at(&project, track, 959), 959.0 / 1_920.0, "cut edge");
    assert_near(volume_at(&project, track, 960), 1.0, "right of the cut");

    // A cut that removes a lane's only breakpoints before the music after it
    // keeps the value the earlier music played.
    let (mut project, track) = ramp_project();
    project.track_mut(track).unwrap().volume_automation =
        active_lane(vec![point(960, 0.2), point(1_440, 0.6), point(3_840, 1.0)]);
    assert!(project.delete_time(480, 1_920));
    assert_near(volume_at(&project, track, 0), 0.2, "held before the cut");
    assert_near(volume_at(&project, track, 479), 0.2, "cut edge");
    let after = 0.6 + 0.4 * (480.0 / 2_400.0);
    assert_near(volume_at(&project, track, 480), after, "after the cut");
}

#[test]
fn duplicate_time_copies_exactly_what_the_section_plays() {
    let (mut project, track) = ramp_project();
    let original = project.clone();
    assert!(project.duplicate_time(960, 1_920));
    for offset in (0..960).step_by(60) {
        assert_near(
            volume_at(&project, track, 960 + offset),
            volume_at(&original, track, 960 + offset),
            "original section",
        );
        assert_near(
            volume_at(&project, track, 1_920 + offset),
            volume_at(&original, track, 960 + offset),
            "copy",
        );
    }
    assert_near(volume_at(&project, track, 2_880), 1.0, "after the copy");
}

#[test]
fn section_edits_keep_automation_ramps_that_cross_them() {
    let mut project = Project::demo_4bar();
    let bar = project.signature_map().shift_bars(0, 1);
    project.markers.clear();
    project.add_section(0, "Intro");
    project.add_section(2 * bar, "Verse");
    let track = project.tracks[0].id;
    // A swell from the middle of the intro to the middle of the verse.
    project.track_mut(track).unwrap().volume_automation =
        active_lane(vec![point(bar, 0.0), point(3 * bar, 1.0)]);
    let original = project.clone();

    let verse = project.sections()[1].marker_id;
    assert!(project.duplicate_section(verse));
    for tick in (0..4 * bar).step_by(240) {
        assert_near(
            volume_at(&project, track, tick),
            volume_at(&original, track, tick),
            "intro and verse",
        );
    }
    for offset in (0..2 * bar).step_by(240) {
        assert_near(
            volume_at(&project, track, 4 * bar + offset),
            volume_at(&original, track, 2 * bar + offset),
            "copied verse",
        );
    }

    let mut project = original.clone();
    let intro = project.sections()[0].marker_id;
    assert!(project.delete_section(intro));
    for offset in (0..2 * bar).step_by(240) {
        assert_near(
            volume_at(&project, track, offset),
            volume_at(&original, track, 2 * bar + offset),
            "verse after the intro is gone",
        );
    }
}

#[test]
fn anchors_keep_curved_segments_close_to_their_shape() {
    let mut lane = active_lane(vec![
        AutomationPoint {
            tick: 0,
            value: 0.0,
            curve: 0.6,
        },
        point(1_000, 1.0),
    ]);
    let before = lane.clone();
    lane.anchor_at(&[300, 700]);
    assert!(
        [300, 700]
            .iter()
            .all(|&tick| lane.points.iter().any(|p| p.tick == tick))
    );
    for tick in (0..=1_000).step_by(25) {
        let (a, b) = (lane.value_at(tick).unwrap(), before.value_at(tick).unwrap());
        // Left of the first anchor is exact; later parts are fitted.
        let tolerance = 2e-5;
        assert!((a - b).abs() <= tolerance, "tick {tick}: {a} vs {b}");
    }
}

#[test]
fn time_edits_leave_lanes_they_cannot_reshape_alone() {
    let (mut project, track) = ramp_project();
    // Entirely before the edits below, and a constant lane across them.
    project.track_mut(track).unwrap().pan_automation =
        active_lane(vec![point(0, 0.3), point(9_600, 0.3)]);
    assert!(project.insert_time(3_840, 960));
    assert!(project.delete_time(3_840, 4_800));
    assert!(project.duplicate_time(3_840, 4_800));
    let view = project.track(track).unwrap();
    assert_eq!(
        view.volume_automation.points,
        vec![point(0, 0.0), point(1_920, 1.0)]
    );
    assert_eq!(view.pan_automation.points.len(), 2);
}

#[test]
fn safe_save_repairs_both_mix_memories_and_recording_gaps() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let send = project.add_return_track("Room").unwrap();
    assert!(project.set_send_level(track, send, 0.35));
    let clean = project.clone();
    project.master_volume = f32::NAN;
    let strip = project.track_mut(track).unwrap();
    strip.volume = f32::INFINITY;
    strip.pan = f32::NAN;
    strip.input_trim_db = f32::NEG_INFINITY;
    strip.stereo_width = f32::NAN;
    strip.sends[0].level = f32::NAN;
    project.capture_mix(0);
    project.capture_mix(1);
    // Only the saved memories are bad; live levels are back to normal.
    project.master_volume = clean.master_volume;
    project.tracks = clean.tracks;
    let id = project
        .add_audio_clip(track, "Mic", "mic.wav", 0, 1920)
        .unwrap();
    let audio = project.audio_clip_mut(track, id).unwrap();
    audio.recording_gaps = vec![(0.1, 0.2), (f64::NAN, 0.4), (0.5, f64::INFINITY)];
    let mut frozen = audio.clone();
    frozen.id = project.allocate_id();
    project.track_mut(track).unwrap().frozen = Some(frozen);

    let mut restored = Project::from_json(&project.to_json_pretty().unwrap()).unwrap();
    for slot in 0..2 {
        restored.recall_mix(slot);
        let row = restored.track(track).unwrap();
        assert_eq!(restored.master_volume, default_master_volume());
        assert_eq!(
            (row.volume, row.pan, row.input_trim_db, row.stereo_width),
            (0.8, 0., 0., 1.)
        );
        assert!(row.sends.is_empty());
        for clip in row.audio_clips.iter().chain(&row.frozen) {
            assert_eq!(clip.recording_gaps, vec![(0.1, 0.2)]);
        }
    }
    // The serializer repaired its copy, not the open project. The
    // recovery writer calls the same pass directly before serialization.
    assert_eq!(project.sanitize_floats_for_save(), 16);
    assert_eq!(project.sanitize_floats_for_save(), 0);
}

#[test]
fn safe_loop_speed_preserves_late_entries_and_their_expression() {
    for (cycle, start, num, den, expected) in [
        (960, 720, 1, 2, 360),
        (960, 720, 2, 1, 1440),
        (961, 960, 1, 2, 479),
    ] {
        let mut p = Project::demo_4bar();
        let track = p.tracks[0].id;
        p.tracks[0].clips.clear();
        let clip = p.add_clip(track, "Offbeat", 0, cycle).unwrap();
        let note = p.add_note(track, clip, 70, 90, start, 80).unwrap();
        p.add_control_point(track, clip, MidiControlKind::PolyPressure(70), start, 80)
            .unwrap();
        assert!(p.set_clip_looped(track, clip, true));
        assert!(p.resize_clip(track, clip, cycle * 3));
        let explicit = [note];
        let ids = if num == 2 { &explicit[..] } else { &[] };
        assert_eq!(p.scale_notes_time(track, clip, ids, num, den), 1);
        let new_cycle = cycle * num / den;
        let seq = p.compile_sequence();
        let onsets: Vec<_> = seq
            .events
            .iter()
            .filter(|e| e.track_id == track && e.kind == NoteEventKind::NoteOn)
            .map(|e| e.tick)
            .collect();
        assert_eq!(
            onsets,
            [expected, expected + new_cycle, expected + 2 * new_cycle]
        );
        let controllers: Vec<_> = seq
            .control_events
            .iter()
            .filter(|e| e.track_id == track)
            .map(|e| e.tick)
            .collect();
        assert_eq!(controllers, onsets);
        assert_eq!(p.clip(track, clip).unwrap().length_ticks, new_cycle * 3);
    }
}

#[test]
fn new_tracks_never_repeat_a_name() {
    let mut project = Project::demo_4bar();
    let bass = project.add_track("Bass").unwrap();
    let bass_2 = project.add_track("Bass").unwrap();
    let bass_3 = project.add_track("Bass").unwrap();
    let ret = project.add_return_track("Bass").unwrap();
    let copy = project.duplicate_track(bass).unwrap();
    let copy_2 = project.duplicate_track(bass).unwrap();
    let track_7 = project.add_track("Track 7").unwrap();
    let track_8 = project.add_track("Track 7").unwrap();
    let name = |id| project.track(id).unwrap().name.clone();
    assert_eq!(name(bass), "Bass");
    assert_eq!(name(bass_2), "Bass 2");
    assert_eq!(name(bass_3), "Bass 3");
    assert_eq!(name(ret), "Bass 4");
    assert_eq!(name(copy), "Bass copy");
    assert_eq!(name(copy_2), "Bass copy 2");
    // A trailing number counts on instead of stacking ("Track 7 2").
    assert_eq!(name(track_7), "Track 7");
    assert_eq!(name(track_8), "Track 8");
    let mut names: Vec<_> = project.tracks.iter().map(|t| t.name.clone()).collect();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), project.tracks.len());
}

#[test]
fn vca_links_and_write_trim_modes_round_trip_through_json() {
    let mut project = Project::demo_4bar();
    let member = project.tracks[0].id;
    let vca = project.add_vca_track("Drums VCA").unwrap();
    assert!(project.set_track_vca(member, Some(vca)));
    project.track_mut(vca).unwrap().volume = 0.5;
    project.track_mut(member).unwrap().automation_mode = Some(AutomationMode::Write);
    project.master_automation_mode = Some(AutomationMode::Trim);
    let json = project.to_json_pretty().unwrap();
    assert!(json.contains("\"format_version\": 6"), "VCAs need format 6");
    let loaded = Project::from_json(&json).unwrap();
    assert_eq!(loaded.track(vca).unwrap().kind, TrackKind::Vca);
    assert_eq!(loaded.track(member).unwrap().vca, Some(vca));
    assert_eq!(loaded.vca_members(vca), vec![member]);
    assert_eq!(
        loaded.track(member).unwrap().automation_mode,
        Some(AutomationMode::Write)
    );
    assert_eq!(loaded.master_automation_mode, Some(AutomationMode::Trim));
    assert_eq!(loaded.to_json_pretty().unwrap(), json);
}

#[test]
fn projects_without_vcas_or_new_modes_stay_readable_by_format_five_builds() {
    let mut project = Project::demo_4bar();
    project.tracks[0].automation_mode = Some(AutomationMode::Latch);
    let json = project.to_json_pretty().unwrap();
    assert!(json.contains("\"format_version\": 5"));
    assert!(!json.contains("\"vca\""), "no VCA field is written");
    // A format-5 file (no `vca` anywhere) loads with no links.
    let loaded = Project::from_json(&json).unwrap();
    assert!(loaded.tracks.iter().all(|t| t.vca.is_none() && !t.is_vca()));
    // A format-6 file is refused by a build that only knows format 5, with
    // the newer-version message rather than a field-level parse error.
    let mut with_vca = project.clone();
    with_vca.add_vca_track("VCA").unwrap();
    let six = with_vca.to_json_pretty().unwrap();
    assert!(six.contains("\"format_version\": 6"));
    assert!(with_vca.required_format_version() > 5);
}

#[test]
fn loading_repairs_vca_links_and_strips_a_vcas_audio() {
    let mut project = Project::demo_4bar();
    let a = project.tracks[0].id;
    let b = project.add_track("Second").unwrap();
    let vca = project.add_vca_track("VCA").unwrap();
    {
        let t = project.track_mut(vca).unwrap();
        t.solo = true;
        t.output_bus = Some(a);
        t.vca = Some(vca);
        t.sends.push(TrackSend {
            return_id: a,
            level: 0.5,
            pre_fader: false,
        });
    }
    project.track_mut(a).unwrap().vca = Some(vca);
    // A link to a track that is not a VCA, and to one that doesn't exist.
    project.track_mut(b).unwrap().vca = Some(a);
    let json = serde_json::to_string(&project).unwrap();
    let loaded = Project::from_json(&json).unwrap();
    let v = loaded.track(vca).unwrap();
    assert!(!v.solo && v.output_bus.is_none() && v.vca.is_none() && v.sends.is_empty());
    assert_eq!(loaded.track(a).unwrap().vca, Some(vca));
    assert_eq!(loaded.track(b).unwrap().vca, None);
    // Routing refuses to give a VCA an output or sends.
    let mut loaded = loaded;
    let group = loaded.add_group_track("Bus").unwrap();
    assert!(!loaded.set_output_bus(vca, Some(group)));
    assert!(loaded.send_targets(vca).is_empty());
    assert!(
        !loaded.set_track_vca(b, Some(a)),
        "only a VCA can be assigned"
    );
}

#[test]
fn deleting_a_vca_clears_every_members_link() {
    let mut project = Project::demo_4bar();
    let vca = project.add_vca_track("VCA").unwrap();
    project.add_track("Second").unwrap();
    let members: Vec<u64> = project
        .tracks
        .iter()
        .filter(|t| !t.is_vca())
        .map(|t| t.id)
        .collect();
    assert_eq!(members.len(), 2);
    for &id in &members {
        assert!(project.set_track_vca(id, Some(vca)));
    }
    assert!((project.vca_gain_at(vca, 0) - 1.0).abs() < 1e-6);
    project.track_mut(vca).unwrap().muted = true;
    assert_eq!(project.vca_gain_at(vca, 0), 0.0);
    assert!(project.delete_track(vca));
    assert!(project.tracks.iter().all(|t| t.vca.is_none()));
}

#[test]
fn clear_range_cuts_clips_at_the_edges_and_leaves_other_tracks() {
    let mut project = Project::demo_4bar();
    let a = project.add_track("A").unwrap();
    let b = project.add_track("B").unwrap();
    let beat = u64::from(PPQ);
    let midi = project.add_clip(a, "M", 0, beat * 8).unwrap();
    project.add_clip(b, "Other", 0, beat * 8).unwrap();
    let audio = project
        .add_audio_clip(a, "S", "s.wav", beat * 8, beat * 4)
        .unwrap();
    assert!(project.clear_range(&[a], beat * 2, beat * 10));
    let mut midi_spans: Vec<_> = project
        .track(a)
        .unwrap()
        .clips
        .iter()
        .map(|c| (c.start_tick, c.length_ticks))
        .collect();
    midi_spans.sort_unstable();
    assert_eq!(
        midi_spans,
        vec![(0, beat * 2)],
        "MIDI keeps the part before the range"
    );
    assert!(
        project.clip(a, midi).is_some(),
        "the left piece keeps its id"
    );
    let audio_spans: Vec<_> = project
        .track(a)
        .unwrap()
        .audio_clips
        .iter()
        .map(|c| (c.start_tick, c.end_tick()))
        .collect();
    assert_eq!(
        audio_spans,
        vec![(beat * 10, beat * 12)],
        "audio keeps the part after it"
    );
    assert!(
        project.audio_clip(a, audio).is_none(),
        "the piece inside the range (which kept the clip id) is gone"
    );
    assert_eq!(project.track(b).unwrap().clips[0].length_ticks, beat * 8);
    assert!(
        !project.clear_range(&[a], beat * 4, beat * 4),
        "an empty range is a no-op"
    );
}

#[test]
fn lane_heights_survive_save_and_are_clamped_on_load() {
    let mut project = Project::demo_4bar();
    let id = project.tracks[0].id;
    project.track_mut(id).unwrap().lane_height = Some(500.0);
    let json = serde_json::to_string(&project).unwrap();
    let (loaded, _) = serde_json::from_str::<Project>(&json)
        .unwrap()
        .sanitized_with_report();
    assert_eq!(loaded.track(id).unwrap().lane_height, Some(MAX_LANE_HEIGHT));
    project.track_mut(id).unwrap().lane_height = None;
    assert!(
        !serde_json::to_string(&project)
            .unwrap()
            .contains("lane_height")
    );
}

#[test]
fn floats_survive_save_and_reload_bit_for_bit() {
    // Without serde_json's exact float parsing, 120.71428571428571 reloaded as
    // ...72, so every save and reopen could nudge stored values.
    let mut project = Project::demo_4bar();
    project.transport.bpm = 845.0 / 7.0;
    project.tracks[0].volume = 0.803_526_1;
    let once = Project::from_json(&project.to_json_pretty().unwrap()).unwrap();
    assert_eq!(
        once.transport.bpm.to_bits(),
        project.transport.bpm.to_bits()
    );
    assert_eq!(
        once.tracks[0].volume.to_bits(),
        project.tracks[0].volume.to_bits()
    );
    let twice = Project::from_json(&once.to_json_pretty().unwrap()).unwrap();
    assert_eq!(
        twice.to_json_pretty().unwrap(),
        once.to_json_pretty().unwrap()
    );
}

#[test]
fn duplicated_automation_keeps_a_curved_ramp_that_crosses_the_span_start() {
    let mut project = Project::demo_4bar();
    let from = project.tracks[0].id;
    let to = project.add_track("Dest").unwrap();
    let source = AutomationLane {
        enabled: true,
        points: vec![
            AutomationPoint {
                tick: 0,
                value: 0.0,
                curve: 0.8,
            },
            AutomationPoint {
                tick: 3_840,
                value: 1.0,
                curve: 0.0,
            },
        ],
    };
    project.track_mut(from).unwrap().volume_automation = source.clone();
    // Copy [960, 3840) to the other track, two bars later.
    project.duplicate_automation_in_span(from, to, 960, 3_840, 7_680);
    let copy = &project.track(to).unwrap().volume_automation;
    assert_eq!(copy.points[0].tick, 960 + 7_680);
    assert!(copy.points[0].curve.abs() > 0.1, "{:?}", copy.points);
    // The copied ramp follows the original bend rather than a straight line.
    for tick in [1_440, 1_920, 2_880, 3_360] {
        let original = source.value_at(tick).unwrap();
        let copied = copy.value_at(tick + 7_680).unwrap();
        assert!(
            (original - copied).abs() < 0.03,
            "{tick}: {original} vs {copied}"
        );
    }
}

#[test]
fn splitting_audio_inside_fades_projects_offsets_and_bumps_format_version() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let clip = project
        .add_audio_clip(track, "Pad", "pad.wav", 0, 4_000)
        .unwrap();
    let ac = project.audio_clip_mut(track, clip).unwrap();
    ac.fade_in_ticks = 1_600;
    ac.fade_out_ticks = 1_600;
    assert_eq!(
        project.required_format_version(),
        7.min(project.required_format_version())
    );
    let base_ver = project.required_format_version();

    // Split halfway through fade-out: left keeps fade-in + projected fade-out,
    // right keeps full fade-out anchor via fade_out_offset_ticks.
    let ids = project.split_audio_clip(track, clip, 3_200).unwrap();
    assert_eq!(ids.len(), 2);
    let left = project.audio_clip(track, ids[0]).unwrap();
    let right = project.audio_clip(track, ids[1]).unwrap();
    assert_eq!((left.fade_in_ticks, left.fade_in_offset_ticks), (1_600, 0));
    assert_eq!(
        (left.fade_out_ticks, left.fade_out_offset_ticks),
        (1_600, 800)
    );
    assert_eq!((right.fade_in_ticks, right.fade_in_offset_ticks), (0, 0));
    assert_eq!(
        (right.fade_out_ticks, right.fade_out_offset_ticks),
        (1_600, 0)
    );
    assert_eq!(project.required_format_version(), 8);
    assert!(base_ver < 8);

    // Split halfway through fade-in on left piece too (double split).
    let ids2 = project.split_audio_clip(track, ids[0], 800).unwrap();
    let first = project.audio_clip(track, ids2[0]).unwrap();
    let mid = project.audio_clip(track, ids2[1]).unwrap();
    assert_eq!(
        (first.fade_in_ticks, first.fade_in_offset_ticks),
        (1_600, 0)
    );
    assert_eq!((mid.fade_in_ticks, mid.fade_in_offset_ticks), (1_600, 800));
    assert_eq!(
        (mid.fade_out_ticks, mid.fade_out_offset_ticks),
        (1_600, 800)
    );

    // When fade_in + fade_out == length, clamp_fades must not truncate right.fade_out_ticks.
    let clip2 = project
        .add_audio_clip(track, "Full", "full.wav", 8_000, 1_000)
        .unwrap();
    let ac2 = project.audio_clip_mut(track, clip2).unwrap();
    ac2.fade_in_ticks = 600;
    ac2.fade_out_ticks = 400;
    let ids3 = project.split_audio_clip(track, clip2, 8_300).unwrap();
    let right2 = project.audio_clip(track, ids3[1]).unwrap();
    assert_eq!(
        (right2.fade_in_ticks, right2.fade_in_offset_ticks),
        (600, 300)
    );
    assert_eq!(
        (right2.fade_out_ticks, right2.fade_out_offset_ticks),
        (400, 0)
    );
}

#[test]
fn splitting_midi_carries_inherited_sustain_and_pitch_bend_when_copied() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let clip = project.add_clip(track, "Lead", 0, 7_680).unwrap();
    let c = project.clip_mut(track, clip).unwrap();
    c.notes.clear();
    c.notes.push(MidiNote {
        id: 100,
        pitch: 64,
        start_tick: 3_840,
        duration_ticks: 960,
        velocity: 100,
        channel: None,
    });
    c.control_events.push(MidiControlPoint {
        id: 101,
        tick: 1_920,
        kind: MidiControlKind::ControlChange(64),
        value: 127,
        channel: None,
    });
    c.control_events.push(MidiControlPoint {
        id: 102,
        tick: 2_400,
        kind: MidiControlKind::PitchBend,
        value: 4_096,
        channel: None,
    });
    c.control_events.push(MidiControlPoint {
        id: 103,
        tick: 4_800,
        kind: MidiControlKind::ControlChange(64),
        value: 0,
        channel: None,
    });
    c.control_events.push(MidiControlPoint {
        id: 104,
        tick: 4_800,
        kind: MidiControlKind::PitchBend,
        value: 0,
        channel: None,
    });
    let right_id = project.split_midi_clip(track, clip, 3_840).unwrap();
    let copied_id = project
        .place_timeline_clip(
            track,
            TimelineClip::Midi(right_id),
            track,
            15_360,
            ClipPlacement::Copy,
        )
        .unwrap();
    let copied = project.clip(track, copied_id).unwrap();
    assert!(
        copied
            .control_events
            .iter()
            .any(|p| p.tick == 0 && p.kind == MidiControlKind::ControlChange(64) && p.value == 127)
    );
    assert!(
        copied
            .control_events
            .iter()
            .any(|p| p.tick == 0 && p.kind == MidiControlKind::PitchBend && p.value == 4_096)
    );
}

#[test]
fn copy_section_to_preserves_notes_crossing_the_source_boundary() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    project.tracks[0].clips.clear();
    let clip = project.add_clip(track, "Phrase", 0, 20_000).unwrap();
    let note_id = project.allocate_id();
    project.clip_mut(track, clip).unwrap().notes.push(MidiNote {
        id: note_id,
        pitch: 60,
        start_tick: 14_400,
        duration_ticks: 2_400,
        velocity: 100,
        channel: None,
    });
    let marker_a = project.add_marker(7_680);
    project.add_marker(15_360);
    project.copy_section_to(marker_a, 23_040).unwrap();
    let orig = project
        .track(track)
        .unwrap()
        .clips
        .iter()
        .flat_map(|c| {
            c.notes
                .iter()
                .map(move |n| (c.start_tick + n.start_tick, n.duration_ticks))
        })
        .find(|&(start, _)| start == 14_400)
        .unwrap();
    assert_eq!(
        orig.1, 2_400,
        "source held note must not be split or shortened"
    );
    assert!(
        !project
            .track(track)
            .unwrap()
            .clips
            .iter()
            .flat_map(|c| c.notes.iter().map(move |n| c.start_tick + n.start_tick))
            .any(|start| start == 15_360),
        "source note must not retrigger at boundary"
    );
}

#[test]
fn humanize_zero_strength_and_nonzero_never_clamp_hidden_notes() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let clip = project.add_clip(track, "Hidden", 0, 7_680).unwrap();
    let c = project.clip_mut(track, clip).unwrap();
    c.notes = vec![
        MidiNote {
            id: 1,
            pitch: 60,
            start_tick: 960,
            duration_ticks: 240,
            velocity: 90,
            channel: None,
        },
        MidiNote {
            id: 2,
            pitch: 64,
            start_tick: 4_800,
            duration_ticks: 240,
            velocity: 90,
            channel: None,
        },
        MidiNote {
            id: 3,
            pitch: 67,
            start_tick: 7_200,
            duration_ticks: 240,
            velocity: 90,
            channel: None,
        },
    ];
    project.resize_clip(track, clip, 3_840);
    assert_eq!(project.humanize_notes(track, clip, &[], 0, 0, 16), 0);
    let after_zero = project.clip(track, clip).unwrap();
    assert_eq!(after_zero.notes[1].start_tick, 4_800);
    assert_eq!(after_zero.notes[2].start_tick, 7_200);
    project.humanize_notes(track, clip, &[], 120, 10, 16);
    let after_nz = project.clip(track, clip).unwrap();
    assert_eq!(
        (after_nz.notes[1].start_tick, after_nz.notes[1].velocity),
        (4_800, 90)
    );
    assert_eq!(
        (after_nz.notes[2].start_tick, after_nz.notes[2].velocity),
        (7_200, 90)
    );
}

#[test]
fn humanize_pressure_preserves_source_and_partial_repeat_occurrences() {
    use MidiControlKind::PolyPressure;
    for (length, start, duration, audible, hidden, number) in [
        // Near the cycle end, do not delay a point out of the cycle.
        (7680, 3200, 1200, 3825, 3895, 2),
        // Pressure after a partial cutoff should not play in the last repeat.
        (5200, 400, 2400, 1375, 3905, 1),
    ] {
        let mut p = Project::default();
        let t = p.add_track("Held reed").unwrap();
        let c = p.add_clip(t, "Pulse", 0, 3840).unwrap();
        p.set_clip_looped(t, c, true);
        p.resize_clip(t, c, length);
        let id = p.add_note(t, c, 67, 100, start, duration).unwrap();
        let ap = p
            .add_control_point(t, c, PolyPressure(67), audible, 78)
            .unwrap();
        // In this test fixture a source-hidden point is kept for later extension.
        let hp = p.allocate_id();
        p.clip_mut(t, c)
            .unwrap()
            .control_events
            .push(MidiControlPoint {
                id: hp,
                tick: hidden,
                kind: PolyPressure(67),
                value: 11,
                channel: None,
            });
        for seed in 0..32 {
            let mut q = p.clone();
            q.humanize_notes(t, c, &[id], 220, 0, seed);
            let clip = q.clip(t, c).unwrap();
            let at = clip.notes.iter().find(|n| n.id == id).unwrap().start_tick;
            assert_eq!(
                clip.control_events
                    .iter()
                    .find(|x| x.id == ap)
                    .unwrap()
                    .tick
                    - at,
                audible - start
            );
            assert_eq!(
                clip.control_events
                    .iter()
                    .find(|x| x.id == hp)
                    .unwrap()
                    .tick,
                hidden
            );
            assert_eq!(
                clip.effective_control_occurrences()
                    .iter()
                    .filter(|(p, _)| p.id == ap)
                    .count(),
                number
            );
        }
    }
}

#[test]
fn humanize_and_quantize_respect_cropped_last_loop_repeat_boundary() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let clip = project.add_clip(track, "Loop", 0, 5_760).unwrap();
    let c = project.clip_mut(track, clip).unwrap();
    c.looped = true;
    c.loop_length_ticks = Some(3_840);
    // Partial last repeat tail = 1920 ticks.
    c.notes = vec![
        MidiNote {
            id: 10,
            pitch: 64,
            start_tick: 1_880,
            duration_ticks: 100,
            velocity: 100,
            channel: None,
        },
        MidiNote {
            id: 11,
            pitch: 73,
            start_tick: 1_960,
            duration_ticks: 100,
            velocity: 100,
            channel: None,
        },
    ];
    for seed in 0..16 {
        let mut p = project.clone();
        p.humanize_notes(track, clip, &[], 200, 0, seed);
        let c = p.clip(track, clip).unwrap();
        assert!(
            c.notes[0].start_tick < 1_920,
            "audible note crossed tail on seed {seed}"
        );
        assert!(
            c.notes[1].start_tick >= 1_920,
            "post-tail note entered cropped repeat on seed {seed}"
        );
    }
    assert!(
        !project.quantize_note_to(track, clip, 11, 1_900),
        "quantize must not pull post-tail note into cropped repeat"
    );
}

#[test]
fn duplicating_a_span_leaves_the_lane_around_the_copy_alone() {
    let point = |tick, value, curve| AutomationPoint { tick, value, curve };
    // (points, span start, span end), each copied to right after itself.
    let cases = [
        // A held tail, with nothing after it.
        (
            vec![point(960, 0.2, 0.0), point(1_920, 0.7, 0.0)],
            960,
            3_840,
        ),
        // The phrase starts on a hold, so the copy has no point of its own there.
        (
            vec![
                point(960, 0.2, 0.0),
                point(1_920, 0.2, 0.0),
                point(2_880, 0.9, 0.0),
            ],
            960,
            3_840,
        ),
        // A bent ramp runs through the whole copy to a later point.
        (
            vec![
                point(960, 0.2, 0.0),
                point(1_920, 0.9, 0.6),
                point(15_360, 0.1, 0.0),
            ],
            960,
            3_840,
        ),
        // The lane only starts moving inside the phrase.
        (
            vec![point(2_880, 0.4, -0.5), point(9_600, 1.0, 0.0)],
            1_920,
            3_840,
        ),
    ];
    for (points, start, end) in cases {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let before = AutomationLane {
            enabled: true,
            points,
        };
        project.track_mut(track).unwrap().volume_automation = before.clone();
        let length = end - start;
        let mut spans = 1;
        let mut from = start;
        // Repeat while the desktop would: a copy onto existing points is refused.
        while spans < 4
            && !project.copied_automation_conflicts(track, from, from + length, length as i64)
        {
            project.duplicate_automation_in_span(track, track, from, from + length, length as i64);
            from += length;
            spans += 1;
        }
        assert!(spans > 1);
        let lane = &project.track(track).unwrap().volume_automation;
        let copies_end = start + spans * length;
        for tick in (0..20_000).step_by(37).chain([end - 1, copies_end]) {
            let original = if tick < end || tick >= copies_end {
                tick
            } else {
                start + (tick - start) % length
            };
            let expected = before.value_at(original).unwrap();
            let now = lane.value_at(tick).unwrap();
            // One tick at each join is the step itself.
            assert!(
                (now - expected).abs() < 0.02,
                "{tick}: {now} instead of {expected} in {:?}",
                lane.points
            );
        }
    }
}

#[test]
fn left_trim_extension_restores_the_original_sliced_fade() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let clip = project
        .add_audio_clip(track, "Drone", "drone.wav", 3840, 5760)
        .unwrap();
    let c = project.audio_clip_mut(track, clip).unwrap();
    c.fade_in_ticks = 1920;
    c.fade_out_ticks = 960;
    let original = c.clone();
    assert_eq!(project.trim_audio_clip_start(track, clip, 4608), Some(clip));
    let c = project.audio_clip(track, clip).unwrap();
    assert_eq!(c.fade_in_offset_ticks, 768);
    assert!(c.fade_in_sliced);
    assert_eq!(project.trim_audio_clip_start(track, clip, 4224), Some(clip));
    let c = project.audio_clip(track, clip).unwrap();
    assert_eq!(c.fade_in_offset_ticks, 384);
    assert_eq!(c.fade_in_ticks, 1920);
    assert!(c.fade_in_sliced);
    assert_eq!(project.trim_audio_clip_start(track, clip, 3840), Some(clip));
    assert_eq!(project.audio_clip(track, clip).unwrap(), &original);
    let reloaded = Project::from_json(&project.to_json_pretty().unwrap()).unwrap();
    assert_eq!(reloaded.audio_clip(track, clip).unwrap(), &original);
}

#[test]
fn right_edge_resize_restores_sliced_outward_fade_without_moving_ordinary_fades() {
    for looped in [false, true] {
        let mut project = Project::demo_4bar();
        project.transport.bpm = 120.0;
        let track = project.tracks[0].id;
        let clip = project
            .add_audio_clip(track, "Drone", "drone.wav", 1920, 7680)
            .unwrap();
        let c = project.audio_clip_mut(track, clip).unwrap();
        c.fade_in_ticks = 480;
        c.fade_out_ticks = if looped { 5760 } else { 3840 };
        c.looped = looped;
        if looped {
            c.loop_length_ticks = Some(1920);
            c.source_window_secs = Some(1.0);
        }
        let original = c.clone();

        // A normal fade remains attached to the new right edge.
        let mut ordinary = project.clone();
        assert!(ordinary.resize_audio_clip(track, clip, 6720));
        let ordinary = ordinary.audio_clip(track, clip).unwrap();
        assert_eq!(ordinary.fade_out_ticks, original.fade_out_ticks);
        assert_eq!(ordinary.fade_out_offset_ticks, 0);
        assert!(!ordinary.fade_out_sliced);

        let pieces = project.split_audio_clip(track, clip, 7680).unwrap();
        assert_eq!(pieces.len(), 2);
        let left = project.audio_clip(track, clip).unwrap();
        assert_eq!(left.fade_out_offset_ticks, 1920);
        assert!(left.fade_out_sliced);
        assert!(project.delete_audio_clip(track, pieces[1]));

        // A partial restoration consumes exactly the recovered fade offset.
        assert!(project.resize_audio_clip(track, clip, 6720));
        let left = project.audio_clip(track, clip).unwrap();
        assert_eq!(left.fade_out_offset_ticks, 960);
        assert_eq!(left.fade_out_ticks, original.fade_out_ticks);
        assert!(left.fade_out_sliced);
        // Trimming back within the existing slice is reversible too.
        assert!(project.resize_audio_clip(track, clip, 5760));
        assert_eq!(
            project
                .audio_clip(track, clip)
                .unwrap()
                .fade_out_offset_ticks,
            1920
        );

        assert!(project.resize_audio_clip(track, clip, 7680));
        let restored = project.audio_clip(track, clip).unwrap();
        assert_eq!(restored.fade_out_ticks, original.fade_out_ticks);
        assert_eq!(restored.fade_out_offset_ticks, 0);
        assert!(!restored.fade_out_sliced);
        assert_eq!(restored.fade_in_ticks, original.fade_in_ticks);
        let loaded = Project::from_json(&project.to_json_pretty().unwrap()).unwrap();
        assert_eq!(
            loaded
                .audio_clip(track, clip)
                .unwrap()
                .fade_out_offset_ticks,
            0
        );
        assert_eq!(
            loaded.audio_clip(track, clip).unwrap().fade_out_ticks,
            original.fade_out_ticks
        );
    }
}

#[test]
fn retiming_sliced_fade_in_at_song_origin_preserves_its_preroll() {
    let mut p = Project::demo_4bar();
    p.transport.bpm = 120.0;
    let t = p.tracks[0].id;
    let c = p
        .add_audio_clip(t, "Entrance", "entrance.wav", 3840, 5760)
        .unwrap();
    p.audio_clip_mut(t, c).unwrap().fade_in_ticks = 1920;
    assert_eq!(p.trim_audio_clip_start(t, c, 4608), Some(c));
    assert!(p.move_audio_clip(t, c, 0));
    let original = p.audio_clip(t, c).unwrap().clone();
    assert_eq!(original.fade_in_offset_ticks, 768);
    let initial = p.tempo_map();
    p.transport.bpm = 60.0;
    p.retime_audio_for_tempo(&initial);
    let slow = p.audio_clip(t, c).unwrap();
    assert_eq!((slow.fade_in_ticks, slow.fade_in_offset_ticks), (960, 384));
    assert_eq!(slow.length_ticks, 2496);
    let slower = p.tempo_map();
    p.transport.bpm = 120.0;
    p.retime_audio_for_tempo(&slower);
    let restored = p.audio_clip(t, c).unwrap();
    assert_eq!(
        (restored.fade_in_ticks, restored.fade_in_offset_ticks),
        (1920, 768)
    );
    assert_eq!(restored.length_ticks, original.length_ticks);
    assert!((restored.offset_secs - original.offset_secs).abs() < 1e-12);
}

#[test]
fn retiming_sliced_fade_out_at_song_origin_preserves_its_preroll() {
    let mut p = Project::demo_4bar();
    p.transport.bpm = 120.0;
    let t = p.tracks[0].id;
    let c = p
        .add_audio_clip(t, "Release", "release.wav", 3840, 5760)
        .unwrap();
    p.audio_clip_mut(t, c).unwrap().fade_out_ticks = 1920;
    assert_eq!(p.trim_audio_clip_start(t, c, 8832), Some(c));
    assert!(p.move_audio_clip(t, c, 0));
    let original = p.audio_clip(t, c).unwrap().clone();
    assert!(original.fade_out_sliced);
    assert_eq!(original.length_ticks, 768);
    let initial = p.tempo_map();
    p.transport.bpm = 60.0;
    p.retime_audio_for_tempo(&initial);
    let slow = p.audio_clip(t, c).unwrap();
    assert_eq!((slow.fade_out_ticks, slow.fade_out_offset_ticks), (960, 0));
    assert_eq!(slow.length_ticks, 384);
    let slower = p.tempo_map();
    p.transport.bpm = 120.0;
    p.retime_audio_for_tempo(&slower);
    let restored = p.audio_clip(t, c).unwrap();
    assert_eq!(
        (restored.fade_out_ticks, restored.fade_out_offset_ticks),
        (1920, 0)
    );
    assert_eq!(restored.length_ticks, original.length_ticks);
    assert!((restored.offset_secs - original.offset_secs).abs() < 1e-12);
}

fn explicit_bank_take(p: &mut Project, bank: i16, pending: i16) -> MidiTake {
    let mut controls = Vec::new();
    for (tick, kind, value, channel) in [
        (0, MidiControlKind::ControlChange(0), bank, Some(0)),
        (1, MidiControlKind::ControlChange(32), 0, Some(0)),
        (2, MidiControlKind::ProgramChange, 0, Some(0)),
        (100, MidiControlKind::ControlChange(0), pending, None),
        (11_620, MidiControlKind::ProgramChange, 0, Some(0)),
    ] {
        controls.push(MidiControlPoint {
            id: p.allocate_id(),
            tick,
            kind,
            value,
            channel,
        });
    }
    MidiTake {
        name: format!("Bank {bank}"),
        notes: [240, 4_080, 7_920, 11_760]
            .into_iter()
            .map(|tick| MidiNote {
                id: p.allocate_id(),
                start_tick: tick,
                pitch: 60 + bank as u8,
                duration_ticks: 480,
                velocity: 90,
                channel: None,
            })
            .collect(),
        control_events: controls,
    }
}
#[test]
fn comped_take_splices_explicit_selected_and_pending_bank_state() {
    let mut p = Project::demo_4bar();
    let t = p.tracks[0].id;
    p.track_mut(t).unwrap().clips.clear();
    let c = p
        .add_clip(t, "Two explicit performances", 0, 15_360)
        .unwrap();
    let a = explicit_bank_take(&mut p, 0, 1);
    let b = explicit_bank_take(&mut p, 1, 0);
    let clip = p.clip_mut(t, c).unwrap();
    clip.notes = a.notes.clone();
    clip.control_events = a.control_events.clone();
    clip.takes = vec![a, b];
    assert!(p.comp_midi_take_range(t, c, 1, 3_840, 11_520));
    let row = p.track(t).unwrap();
    assert_eq!(row.clips.len(), 3);
    let prefix = |clip: &Clip| {
        clip.control_events
            .iter()
            .filter(|v| v.tick == 0)
            .map(|v| (v.kind, v.value))
            .collect::<Vec<_>>()
    };
    let expected = |selected, pending| {
        vec![
            (MidiControlKind::ControlChange(0), selected),
            (MidiControlKind::ControlChange(32), 0),
            (MidiControlKind::ProgramChange, 0),
            (MidiControlKind::ControlChange(0), pending),
        ]
    };
    assert_eq!(prefix(&row.clips[1]), expected(1, 0));
    assert_eq!(prefix(&row.clips[2]), expected(0, 1));
    assert!(
        row.clips[2]
            .control_events
            .iter()
            .any(|v| v.tick == 100 && v.kind == MidiControlKind::ProgramChange)
    );
    let middle = row.clips[1].id;
    assert!(p.set_midi_clip_take(t, middle, 0));
    assert_eq!(prefix(p.clip(t, middle).unwrap()), expected(0, 1));
    assert!(p.set_midi_clip_take(t, middle, 1));
    assert_eq!(prefix(p.clip(t, middle).unwrap()), expected(1, 0));
    let reloaded = Project::from_json(&p.to_json_pretty().unwrap()).unwrap();
    assert_eq!(prefix(reloaded.clip(t, middle).unwrap()), expected(1, 0));
}

#[test]
fn comped_take_only_pending_bank_change_does_not_retrigger_same_program() {
    let mut p = Project::demo_4bar();
    let t = p.tracks[0].id;
    p.track_mut(t).unwrap().clips.clear();
    let c = p.add_clip(t, "Pending setup", 0, 15_360).unwrap();
    let a = explicit_bank_take(&mut p, 0, 1);
    let b = explicit_bank_take(&mut p, 0, 0);
    let clip = p.clip_mut(t, c).unwrap();
    clip.notes = a.notes.clone();
    clip.control_events = a.control_events.clone();
    clip.takes = vec![a, b];
    assert!(p.comp_midi_take_range(t, c, 1, 3_840, 11_520));
    let row = p.track(t).unwrap();
    let edge = |c: &Clip| {
        c.control_events
            .iter()
            .filter(|p| p.tick == 0)
            .map(|p| (p.kind, p.value))
            .collect::<Vec<_>>()
    };
    // Restore the pending bank without replaying a program whose selected
    // patch is identical in both takes. Both selectors are explicit.
    assert_eq!(
        edge(&row.clips[1]),
        vec![
            (MidiControlKind::ControlChange(0), 0),
            (MidiControlKind::ControlChange(32), 0)
        ]
    );
    assert_eq!(
        edge(&row.clips[2]),
        vec![
            (MidiControlKind::ControlChange(0), 1),
            (MidiControlKind::ControlChange(32), 0)
        ]
    );
}

#[test]
fn comped_take_does_not_guess_unobserved_or_competing_bank_state() {
    for competing in [0, 1, 2] {
        let mut p = Project::demo_4bar();
        let t = p.tracks[0].id;
        p.track_mut(t).unwrap().clips.clear();
        let c = p.add_clip(t, "Known and unknown", 0, 15_360).unwrap();
        let a = explicit_bank_take(&mut p, 0, 1);
        let mut b = explicit_bank_take(&mut p, 1, 0);
        if competing == 1 {
            let other = p.add_clip(t, "Shared receiver", 1_920, 1_920).unwrap();
            let id = p.allocate_id();
            p.clip_mut(t, other)
                .unwrap()
                .control_events
                .push(MidiControlPoint {
                    id,
                    tick: 0,
                    kind: MidiControlKind::ProgramChange,
                    value: 3,
                    channel: None,
                });
        } else if competing == 2 {
            let other = p
                .add_clip(t, "Shared sounding phrase", 5_000, 1_920)
                .unwrap();
            p.add_note_with_channel(t, other, 65, 80, 60, 480, None)
                .unwrap();
        } else {
            // One take never established the LSB at all. Its initial
            // bank cannot be reconstructed safely merely from the other.
            b.control_events
                .retain(|v| v.kind != MidiControlKind::ControlChange(32));
        }
        let clip = p.clip_mut(t, c).unwrap();
        clip.notes = a.notes.clone();
        clip.control_events = a.control_events.clone();
        clip.takes = vec![a, b];
        assert!(p.comp_midi_take_range(t, c, 1, 3_840, 11_520));
        let mid = p
            .track(t)
            .unwrap()
            .clips
            .iter()
            .find(|c| c.start_tick == 3_840)
            .unwrap();
        assert!(
            !mid.control_events
                .iter()
                .any(|p| p.tick == 0 && p.kind.is_bank_program())
        );
    }
}

#[test]
fn legacy_same_file_takes_keep_file_wide_recording_diagnostics() {
    let mut p = Project::demo_4bar();
    p.transport.bpm = 120.0;
    let t = p.tracks[0].id;
    let c = p
        .add_audio_clip(t, "Legacy recording", "passes.wav", 0, 3840)
        .unwrap();
    let clip = p.audio_clip_mut(t, c).unwrap();
    let gaps = vec![(0.32, 0.47), (2.65, 2.88)];
    clip.recording_gaps = gaps.clone();
    clip.recording_errors = 2;
    clip.source_window_secs = Some(2.0);
    clip.takes = [("passes.wav", 0.0), ("passes.wav", 2.0), ("clean.wav", 0.0)]
        .into_iter()
        .map(|(file, offset)| AudioTake {
            name: file.into(),
            file_path: file.into(),
            offset_secs: offset,
            recording_gaps: vec![],
            recording_errors: 0,
        })
        .collect();
    let mut j = serde_json::to_value(&p).unwrap();
    j["format_version"] = serde_json::json!(5);
    for take in j["tracks"][0]["audio_clips"][0]["takes"]
        .as_array_mut()
        .unwrap()
    {
        take.as_object_mut().unwrap().remove("recording_gaps");
        take.as_object_mut().unwrap().remove("recording_errors");
    }
    let mut loaded = Project::from_json(&j.to_string()).unwrap();
    assert!(loaded.set_audio_clip_take(t, c, 1));
    let ac = loaded.audio_clip(t, c).unwrap();
    assert_eq!(ac.recording_gaps, gaps);
    assert_eq!(ac.recording_errors, 2);
    assert_eq!(
        ac.gap_ticks(&loaded.tempo_map(), 0, u64::MAX),
        [(1248, 1690)]
    );
    let mut reopened = Project::from_json(&loaded.to_json_pretty().unwrap()).unwrap();
    assert_eq!(reopened.audio_clip(t, c).unwrap().recording_gaps, gaps);
    assert!(reopened.set_audio_clip_take(t, c, 2));
    let clean = reopened.audio_clip(t, c).unwrap();
    assert!(clean.recording_gaps.is_empty());
    assert_eq!(clean.recording_errors, 0);
    // An old build may already have switched to the later pass and saved
    // empty active metadata, while another same-file pass still has it.
    let mut stale = loaded;
    let active = stale.audio_clip_mut(t, c).unwrap();
    active.recording_gaps.clear();
    active.recording_errors = 0;
    active.takes[1].recording_gaps.clear();
    active.takes[1].recording_errors = 0;
    let recovered = Project::from_json(&stale.to_json_pretty().unwrap()).unwrap();
    assert_eq!(recovered.audio_clip(t, c).unwrap().recording_gaps, gaps);
    assert_eq!(recovered.audio_clip(t, c).unwrap().recording_errors, 2);
}

#[test]
fn recording_gap_ticks_follow_each_natural_speed_loop_tempo() {
    let mut p = Project::demo_4bar();
    p.transport.bpm = 120.0;
    p.tempo_points.push(TempoPoint {
        tick: 1920,
        bpm: 60.0,
    });
    let t = p.tracks[0].id;
    let c = p
        .add_audio_clip(t, "Loop recording", "loop.wav", 0, 3840)
        .unwrap();
    let clip = p.audio_clip_mut(t, c).unwrap();
    clip.looped = true;
    clip.loop_length_ticks = Some(960);
    clip.source_window_secs = Some(0.5);
    clip.recording_gaps = vec![(0.3, 0.45), (0.8, 0.95)];
    let tempo = p.tempo_map();
    let clip = p.audio_clip(t, c).unwrap();
    assert_eq!(
        clip.gap_ticks(&tempo, 0, u64::MAX),
        [
            (576, 864),
            (1536, 1824),
            (2208, 2352),
            (2688, 2832),
            (3168, 3312),
            (3648, 3792)
        ]
    );
    assert_eq!(
        clip.gap_ticks(&tempo, 2300, 3000),
        [(2208, 2352), (2688, 2832)]
    );
    let mut partial = clip.clone();
    partial.length_ticks = 2800;
    assert_eq!(
        partial.gap_ticks(&tempo, 1920, u64::MAX),
        [(2208, 2352), (2688, 2800)]
    );
}

#[test]
fn ambiguous_same_file_recording_diagnostics_are_not_invented() {
    let mut p = Project::demo_4bar();
    let t = p.tracks[0].id;
    let id = p
        .add_audio_clip(t, "Ambiguous", "same.wav", 0, 1920)
        .unwrap();
    let c = p.audio_clip_mut(t, id).unwrap();
    c.recording_gaps = vec![(0.1, 0.2)];
    c.recording_errors = 1;
    c.takes = [(vec![(0.1, 0.2)], 1), (vec![(1.1, 1.2)], 2), (vec![], 0)]
        .into_iter()
        .enumerate()
        .map(|(i, (recording_gaps, recording_errors))| AudioTake {
            name: format!("Pass {i}"),
            file_path: "same.wav".into(),
            offset_secs: i as f64,
            recording_gaps,
            recording_errors,
        })
        .collect();
    let p = Project::from_json(&p.to_json_pretty().unwrap()).unwrap();
    let c = p.audio_clip(t, id).unwrap();
    assert_eq!(c.takes[1].recording_gaps, vec![(1.1, 1.2)]);
    assert_eq!(c.takes[1].recording_errors, 2);
    assert!(c.takes[2].recording_gaps.is_empty());
    assert_eq!(c.takes[2].recording_errors, 0);
}

#[test]
fn ripple_delete_carries_selected_program_and_pending_bank_into_surviving_music() {
    use MidiControlKind::{ControlChange as C, ProgramChange as P};
    let mut p = Project::demo_4bar();
    let track = p.tracks[0].id;
    p.track_mut(track).unwrap().clips.clear();
    p.track_mut(track).unwrap().midi_output_channel = 2;
    let clip = p.add_clip(track, "Whole phrase", 0, 4 * 960).unwrap();
    for tick in [120, 1080, 2040, 3000] {
        p.add_note(track, clip, 60, 85, tick, 300).unwrap();
    }
    for (tick, kind, value, channel) in [
        (0, C(0), 0, None),
        (0, P, 0, Some(2)),
        (1080, C(0), 1, Some(2)),
        (1080, P, 0, None),
        (1440, C(0), 0, Some(2)),
        (2880, P, 0, None),
    ] {
        p.add_control_point_with_channel(track, clip, kind, tick, value, channel)
            .unwrap();
    }
    assert!(p.delete_time(960, 1920));
    let seq = p.compile_sequence();
    let restored: Vec<_> = seq
        .control_events
        .iter()
        .filter(|e| e.track_id == track && e.tick == 960)
        .map(|e| (e.kind, e.value, e.channel.unwrap_or(2)))
        .collect();
    assert_eq!(restored, vec![(C(0), 1, 2), (P, 0, 2), (C(0), 0, 2)]);
    assert!(
        seq.control_events
            .iter()
            .any(|e| e.track_id == track && e.tick == 1920 && e.kind == P)
    );
    assert_eq!(
        p.track(track)
            .unwrap()
            .clips
            .iter()
            .flat_map(|c| &c.notes)
            .count(),
        3
    );
    let reloaded = Project::from_json(&p.to_json_pretty().unwrap()).unwrap();
    assert_eq!(
        reloaded.compile_sequence().control_events,
        seq.control_events
    );
}

#[test]
fn ripple_delete_restores_neutral_from_a_wholly_removed_clip_without_replaying_triggers() {
    use MidiControlKind::{ControlChange as C, PitchBend as B};
    let mut p = Project::demo_4bar();
    let track = p.tracks[0].id;
    p.track_mut(track).unwrap().clips.clear();
    p.track_mut(track).unwrap().midi_output_channel = 3;
    let left = p.add_clip(track, "Bent", 0, 960).unwrap();
    let removed = p.add_clip(track, "Reset bridge", 960, 960).unwrap();
    let right = p.add_clip(track, "Centred", 1920, 960).unwrap();
    for clip in [left, removed, right] {
        p.add_note(track, clip, 69, 80, 120, 300).unwrap();
    }
    p.add_control_point(track, left, B, 0, 4096).unwrap();
    p.add_control_point_with_channel(track, removed, B, 480, 0, Some(3))
        .unwrap();
    p.add_control_point(track, removed, C(1), 480, 42).unwrap();
    p.add_control_point(track, removed, C(96), 481, 127)
        .unwrap();
    // The survivor's authored boundary overrides the removed modulation.
    p.add_control_point_with_channel(track, right, C(1), 0, 17, Some(3))
        .unwrap();
    assert!(p.delete_time(960, 1920));
    let seq = p.compile_sequence();
    let at: Vec<_> = seq
        .control_events
        .iter()
        .filter(|e| e.track_id == track && e.tick == 960)
        .map(|e| (e.kind, e.value, e.channel.unwrap_or(3)))
        .collect();
    assert_eq!(at, vec![(C(1), 17, 3), (B, 0, 3)]);
    assert!(p.clip(track, removed).is_none());
    assert!(seq.control_events.iter().all(|e| e.kind != C(96)));
    assert_eq!(
        p.track(track)
            .unwrap()
            .clips
            .iter()
            .flat_map(|c| &c.notes)
            .count(),
        2
    );
    let reloaded = Project::from_json(&p.to_json_pretty().unwrap()).unwrap();
    assert_eq!(
        reloaded.compile_sequence().control_events,
        seq.control_events
    );
}

#[test]
fn ripple_delete_pending_only_bank_change_precedes_authored_boundary_program() {
    use MidiControlKind::{ControlChange as C, ProgramChange as P};
    let mut p = Project::demo_4bar();
    let t = p.tracks[0].id;
    p.track_mut(t).unwrap().clips.clear();
    let left = p.add_clip(t, "Old patch", 0, 960).unwrap();
    let cut = p.add_clip(t, "Prepare", 960, 960).unwrap();
    let right = p.add_clip(t, "Next patch", 1920, 960).unwrap();
    p.add_note(t, left, 60, 80, 120, 300).unwrap();
    p.add_note(t, right, 64, 80, 120, 300).unwrap();
    p.add_control_point(t, left, C(0), 0, 0).unwrap();
    p.add_control_point(t, left, P, 0, 7).unwrap();
    p.add_control_point(t, cut, C(0), 480, 1).unwrap();
    p.add_control_point(t, right, P, 0, 8).unwrap();
    assert!(p.delete_time(960, 1920));
    let at: Vec<_> = p
        .compile_sequence()
        .control_events
        .iter()
        .filter(|e| e.track_id == t && e.tick == 960)
        .map(|e| (e.kind, e.value))
        .collect();
    assert_eq!(at, vec![(C(0), 1), (P, 8)]);
}

#[test]
fn deleting_section_keeps_held_track_mixer_automation_when_all_points_are_cut() {
    let (mut project, track) = ramp_project();
    let ret = project.add_return_track("Room").unwrap();
    assert!(project.set_send_level(track, ret, 0.6));
    let view = project.track_mut(track).unwrap();
    view.volume = 0.75;
    view.pan = -0.68;
    view.volume_automation = active_lane(vec![point(1_100, 0.18)]);
    view.pan_automation = active_lane(vec![point(1_100, 0.81), point(1_700, 0.81)]);
    view.send_automation = vec![SendLane {
        return_id: ret,
        lane: active_lane(vec![point(1_400, 0.0)]),
    }];
    assert!(project.delete_time(960, 1920));
    let actual = project.track(track).unwrap();
    for (lane, expected) in [
        (&actual.volume_automation, 0.18),
        (&actual.pan_automation, 0.81),
        (&actual.send_automation[0].lane, 0.0),
    ] {
        assert!(lane.is_active());
        for tick in [0, 959, 960, 3840, 100_000] {
            assert_eq!(lane.value_at(tick), Some(expected));
        }
    }
}

#[test]
fn deleting_section_keeps_held_effect_and_master_automation_including_at_song_start() {
    let (mut project, track) = ramp_project();
    project.master_volume_automation = active_lane(vec![point(400, 0.4)]);
    let lane = ParamLane {
        lane: active_lane(vec![point(100, 0.06), point(800, 0.06)]),
        ..Default::default()
    };
    project.master_param_automation.push(lane.clone());
    project
        .track_mut(track)
        .unwrap()
        .param_automation
        .push(lane);
    assert!(project.delete_time(0, 960));
    let effect = &project.track(track).unwrap().param_automation[0].lane;
    for (lane, expected) in [
        (&project.master_volume_automation, 0.4),
        (&project.master_param_automation[0].lane, 0.06),
        (effect, 0.06),
    ] {
        assert!(lane.is_active());
        assert_eq!(lane.points[0].tick, 0);
        for tick in [0, 960, 3840, 100_000] {
            assert_eq!(lane.value_at(tick), Some(expected));
        }
    }
}

#[test]
fn constant_lane_anchors_only_when_the_cut_would_remove_every_point() {
    let (mut project, track) = ramp_project();
    let view = project.track_mut(track).unwrap();
    view.volume_automation = active_lane(vec![point(100, 0.5), point(1_200, 0.5)]);
    view.pan_automation = AutomationLane {
        enabled: false,
        points: vec![point(1_200, -0.4)],
    };
    assert!(project.delete_time(960, 1920));
    let view = project.track(track).unwrap();
    assert_eq!(view.volume_automation.points, vec![point(100, 0.5)]);
    assert!(!view.pan_automation.enabled);
    assert_eq!(view.pan_automation.value_at(0), Some(-0.4));
    assert_eq!(view.pan_automation.value_at(3840), Some(-0.4));
}

#[test]
fn copying_section_to_song_start_preserves_its_explicit_tempo_meter_and_audio_window() {
    let mut p = Project::demo_4bar();
    p.transport.bpm = 120.;
    let four = TimeSignature {
        numerator: 4,
        denominator: 4,
    };
    let three = TimeSignature {
        numerator: 3,
        denominator: 4,
    };
    p.transport.time_signature = four;
    p.tempo_points = vec![
        TempoPoint {
            tick: 3840,
            bpm: 90.,
        },
        TempoPoint {
            tick: 6720,
            bpm: 150.,
        },
    ];
    p.signature_points = vec![
        crate::SignaturePoint {
            tick: 3840,
            signature: three,
        },
        crate::SignaturePoint {
            tick: 6720,
            signature: four,
        },
    ];
    p.markers.clear();
    p.add_section(0, "Opening");
    let bridge = p.add_section(3840, "Bridge");
    p.add_section(6720, "Return");
    let track = p.tracks[0].id;
    let audio = p
        .add_audio_clip(track, "Printed phrase", "original.wav", 3840, 2304)
        .unwrap();
    p.audio_clip_mut(track, audio).unwrap().source_window_secs = Some(1.6);
    let before = p.clone();
    let copy_id = p.copy_section_to(bridge, 0).unwrap();
    assert_ne!(copy_id, bridge);
    assert_eq!(p.transport.bpm, 90.);
    assert_eq!(p.transport.time_signature, three);
    let tempo = p.tempo_map();
    let meter = p.signature_map();
    assert_eq!(meter.bar_tick(1), 2880);
    let clip = p
        .track(track)
        .unwrap()
        .audio_clips
        .iter()
        .find(|c| c.start_tick == 0)
        .unwrap();
    assert!((tempo.tick_to_seconds(clip.end_tick()) - 1.6).abs() < 1e-9);
    assert!((clip.source_duration_secs(&tempo) - 1.6).abs() < 1e-9);
    for tick in [0, 959, 2880, 3839, 3840, 6719, 6720, 10000] {
        assert_eq!(
            tempo.bpm_at_tick(tick + 2880),
            before.tempo_map().bpm_at_tick(tick)
        );
        assert_eq!(meter.at(tick + 2880), before.signature_map().at(tick));
    }
    assert_eq!(p.section(copy_id).unwrap().end_tick, 2880);
    assert_eq!(p.section(bridge).unwrap().start_tick, 6720);
}

#[test]
fn copying_section_to_song_start_preserves_inherited_tempo_meter_and_internal_changes() {
    let mut p = Project::demo_4bar();
    let three = TimeSignature {
        numerator: 3,
        denominator: 4,
    };
    let four = TimeSignature {
        numerator: 4,
        denominator: 4,
    };
    p.transport.bpm = 100.;
    p.transport.time_signature = three;
    p.tempo_points = vec![
        TempoPoint {
            tick: 2880,
            bpm: 150.,
        },
        TempoPoint {
            tick: 8640,
            bpm: 120.,
        },
    ];
    p.signature_points = vec![crate::SignaturePoint {
        tick: 2880,
        signature: four,
    }];
    p.markers.clear();
    p.add_section(0, "Opening");
    let bridge = p.add_section(6720, "Bridge");
    p.add_section(10560, "Return");
    let track = p.tracks[0].id;
    let audio = p
        .add_audio_clip(track, "Printed phrase", "original.wav", 6720, 3072)
        .unwrap();
    p.audio_clip_mut(track, audio).unwrap().source_window_secs = Some(1.4);
    let before = p.clone();
    p.copy_section_to(bridge, 0).unwrap();
    assert_eq!(p.transport.bpm, 150.);
    assert_eq!(p.transport.time_signature, four);
    let tempo = p.tempo_map();
    let meter = p.signature_map();
    assert_eq!(tempo.bpm_at_tick(1919), 150.);
    assert_eq!(tempo.bpm_at_tick(1920), 120.);
    assert_eq!(meter.bar_tick(1), 3840);
    assert!((tempo.tick_to_seconds(3072) - 1.4).abs() < 1e-9);
    for tick in [0, 2879, 2880, 6719, 6720, 8639, 8640, 10560] {
        assert_eq!(
            tempo.bpm_at_tick(tick + 3840),
            before.tempo_map().bpm_at_tick(tick)
        );
        assert_eq!(meter.at(tick + 3840), before.signature_map().at(tick));
    }
}

#[test]
fn batched_implicit_timing_uses_the_same_note_and_repeat_protection_as_single_moves() {
    for expressive in [false, true] {
        let mut p = Project::demo_4bar();
        let t = p.add_track("Performed repeat").unwrap();
        let c = p.add_clip(t, "Loop", 0, 3840).unwrap();
        let a = p.add_note(t, c, 73, 89, 420, 240).unwrap();
        let b = p.add_note(t, c, 76, 104, 1800, 120).unwrap();
        let hidden = p.add_note(t, c, 69, 107, 2000, 90).unwrap();
        let earlier = p.add_note(t, c, 62, 80, 960, 120).unwrap();
        if expressive {
            p.add_control_point(t, c, MidiControlKind::PolyPressure(73), 480, 96)
                .unwrap();
        } else {
            p.add_control_point(t, c, MidiControlKind::ControlChange(1), 480, 96)
                .unwrap();
        }
        p.set_clip_looped(t, c, true);
        p.resize_clip(t, c, 5730);
        let targets = [(a, 480), (b, 1880), (hidden, 1880), (earlier, 900)];
        let mut single = p.clone();
        let moved = targets
            .iter()
            .filter(|&&(id, tick)| single.quantize_note_to(t, c, id, tick))
            .count();
        assert_eq!(moved, 2);
        assert_eq!(p.quantize_notes_to(t, c, &targets), moved);
        assert_eq!(p, single);
    }
}

#[test]
fn right_resizing_warped_audio_keeps_the_retained_source_curve_and_pins() {
    for follow in [false, true] {
        let mut p = Project::demo_4bar();
        p.transport.bpm = 120.;
        p.tempo_points = vec![TempoPoint {
            tick: 1440,
            bpm: 96.,
        }];
        let t = p.add_track("Warped sound").unwrap();
        let c = p
            .add_audio_clip(t, "Printed opening", "original.wav", 0, 3840)
            .unwrap();
        let x = p.audio_clip_mut(t, c).unwrap();
        x.source_window_secs = Some(2.);
        x.follow_tempo = follow;
        x.warp_markers = vec![
            WarpMarker {
                offset_ticks: 960,
                source_secs: 0.25,
            },
            WarpMarker {
                offset_ticks: 2880,
                source_secs: 1.75,
            },
        ];
        let original = p.clone();
        let expected = (0..=2400)
            .step_by(48)
            .map(|tick| {
                (
                    tick,
                    original
                        .audio_clip(t, c)
                        .unwrap()
                        .source_secs_at_tick(tick, &original.tempo_map()),
                )
            })
            .collect::<Vec<_>>();
        assert!(p.resize_audio_clip(t, c, 2400));
        let x = p.audio_clip(t, c).unwrap();
        assert_eq!(x.source_window_secs, Some(1.375));
        assert_eq!(
            x.warp_markers,
            [WarpMarker {
                offset_ticks: 960,
                source_secs: 0.25
            }]
        );
        for (tick, secs) in expected {
            assert!(
                (x.source_secs_at_tick(tick, &p.tempo_map()) - secs).abs() < 1e-10,
                "tick {tick}"
            );
        }
        let mut split = original.clone();
        let ids = split.split_audio_clip(t, c, 2400).unwrap();
        assert_eq!(ids.len(), 2);
        assert!(split.delete_audio_clip(t, ids[1]));
        assert_eq!(p.audio_clip(t, c), split.audio_clip(t, c));
    }
}

#[test]
fn trimming_after_the_final_warp_pin_preserves_the_stretched_linear_source_mapping() {
    let mut p = Project::demo_4bar();
    p.transport.bpm = 120.;
    let t = p.add_track("Warped sound").unwrap();
    let c = p
        .add_audio_clip(t, "Printed opening", "original.wav", 0, 3840)
        .unwrap();
    let clip = p.audio_clip_mut(t, c).unwrap();
    clip.follow_tempo = false;
    clip.source_window_secs = Some(2.);
    clip.warp_markers = vec![
        WarpMarker {
            offset_ticks: 960,
            source_secs: 0.2,
        },
        WarpMarker {
            offset_ticks: 2880,
            source_secs: 1.0,
        },
    ];
    let original = p.clone();
    assert_eq!(p.trim_audio_clip_start(t, c, 2880), Some(c));
    let clip = p.audio_clip(t, c).unwrap();
    assert_eq!(clip.offset_secs, 1.0);
    assert_eq!(clip.source_window_secs, Some(1.0));
    assert!(clip.warp_markers.is_empty());
    assert!(
        clip.follow_tempo,
        "the remaining pinned linear segment still requires source-to-tick mapping"
    );
    for tick in (2880..=3840).step_by(48) {
        assert!(
            (clip.source_secs_at_tick(tick, &p.tempo_map())
                - original
                    .audio_clip(t, c)
                    .unwrap()
                    .source_secs_at_tick(tick, &original.tempo_map()))
            .abs()
                < 1e-10
        );
    }
    assert_eq!(p.trim_audio_clip_start(t, c, 3360), Some(c));
    assert_eq!(p.audio_clip(t, c).unwrap().offset_secs, 1.5);
    assert_eq!(p.audio_clip(t, c).unwrap().source_window_secs, Some(0.5));
}

#[test]
fn a_warp_slice_without_interior_pins_retains_the_linear_stretch() {
    let mut p = Project::demo_4bar();
    p.transport.bpm = 120.;
    let t = p.add_track("Warped audio").unwrap();
    let c = p
        .add_audio_clip(t, "Print", "original.wav", 0, 3840)
        .unwrap();
    let x = p.audio_clip_mut(t, c).unwrap();
    x.follow_tempo = false;
    x.source_window_secs = Some(2.);
    x.warp_markers = vec![WarpMarker {
        offset_ticks: 1920,
        source_secs: 1.4,
    }];
    let original = p.clone();
    let ids = p.split_audio_clip(t, c, 1920).unwrap();
    assert_eq!(ids.len(), 2);
    for id in ids {
        let clip = p.audio_clip(t, id).unwrap();
        assert!(clip.warp_markers.is_empty() && clip.follow_tempo);
        for tick in (clip.start_tick..=clip.end_tick()).step_by(96) {
            assert!(
                (clip.source_secs_at_tick(tick, &p.tempo_map())
                    - original
                        .audio_clip(t, c)
                        .unwrap()
                        .source_secs_at_tick(tick, &original.tempo_map()))
                .abs()
                    < 1e-10
            );
        }
    }
    let mut right_trim = original.clone();
    assert!(right_trim.resize_audio_clip(t, c, 960));
    let clip = right_trim.audio_clip(t, c).unwrap();
    assert!(clip.warp_markers.is_empty() && clip.follow_tempo);
    assert!((clip.source_window_secs.unwrap() - 0.7).abs() < 1e-10);
    // A right extension extrapolates the retained last segment; Undo may
    // restore the original authored pins, but extending does not invent them.
    assert!(right_trim.resize_audio_clip(t, c, 1440));
    assert!(
        (right_trim
            .audio_clip(t, c)
            .unwrap()
            .source_window_secs
            .unwrap()
            - 1.05)
            .abs()
            < 1e-10
    );
}

#[test]
fn copied_section_carries_known_selected_pending_bank_and_restores_destination_patch() {
    use MidiControlKind::{ControlChange as C, ProgramChange as P};
    let mut p = Project::demo_4bar();
    let t = p.tracks[0].id;
    p.track_mut(t).unwrap().clips.clear();
    p.track_mut(t).unwrap().midi_output_channel = 2;
    let clips: Vec<_> = (0..5)
        .map(|i| {
            let c = p.add_clip(t, "Independent phrase", i * 960, 960).unwrap();
            p.add_note(t, c, 60 + i as u8, 80, 120, 300).unwrap();
            c
        })
        .collect();
    for (c, tick, kind, value, ch) in [
        (clips[0], 0, C(0), 0, None),
        (clips[0], 0, P, 0, Some(2)),
        (clips[1], 0, C(0), 1, Some(2)),
        (clips[1], 0, P, 0, None),
        (clips[1], 70, C(0), 0, Some(2)),
        (clips[3], 0, P, 0, None),
    ] {
        p.add_control_point_with_channel(t, c, kind, tick, value, ch)
            .unwrap();
    }
    assert!(p.copy_time_to(1920, 2880, 3840));
    let seq = p.compile_sequence();
    let at = |tick| {
        seq.control_events
            .iter()
            .filter(|e| e.track_id == t && e.tick == tick)
            .map(|e| (e.kind, e.value, e.channel.unwrap_or(2)))
            .collect::<Vec<_>>()
    };
    assert_eq!(at(3840), [(C(0), 1, 2), (P, 0, 2), (C(0), 0, 2)]);
    assert_eq!(at(4800), [(C(0), 0, 2), (P, 0, 2)]);
    assert_eq!(
        p.track(t)
            .unwrap()
            .clips
            .iter()
            .map(|c| c.notes.len())
            .sum::<usize>(),
        6
    );
    let reload = Project::from_json(&p.to_json_pretty().unwrap()).unwrap();
    assert_eq!(reload.compile_sequence().control_events, seq.control_events);
}

#[test]
fn copied_section_preserves_inherited_bend_and_restores_destination_neutral() {
    use MidiControlKind::{ControlChange as C, PitchBend as B};
    let mut p = Project::demo_4bar();
    let t = p.tracks[0].id;
    p.track_mut(t).unwrap().clips.clear();
    p.track_mut(t).unwrap().midi_output_channel = 3;
    let clips: Vec<_> = (0..4)
        .map(|i| {
            let c = p.add_clip(t, "Independent phrase", i * 960, 960).unwrap();
            p.add_note(t, c, 69, 80, 120, 300).unwrap();
            c
        })
        .collect();
    p.add_control_point(t, clips[0], B, 0, 4096).unwrap();
    p.add_control_point(t, clips[0], C(96), 1, 127).unwrap();
    p.add_control_point(t, clips[0], C(1), 20, 12).unwrap();
    p.add_control_point_with_channel(t, clips[2], B, 0, 0, Some(3))
        .unwrap();
    p.add_control_point(t, clips[2], C(1), 20, 55).unwrap();
    p.add_control_point(t, clips[3], C(1), 0, 33).unwrap();
    assert!(p.copy_time_to(960, 1920, 2880));
    let seq = p.compile_sequence();
    let at = |tick| {
        seq.control_events
            .iter()
            .filter(|e| e.track_id == t && e.tick == tick)
            .map(|e| (e.kind, e.value))
            .collect::<Vec<_>>()
    };
    assert_eq!(at(2880), [(C(1), 12), (B, 4096)]);
    assert_eq!(at(3840), [(C(1), 33), (B, 0)]);
    assert_eq!(
        seq.control_events
            .iter()
            .filter(|e| e.track_id == t && e.kind == C(96))
            .count(),
        1
    );
    assert_eq!(
        p.track(t)
            .unwrap()
            .clips
            .iter()
            .map(|c| c.notes.len())
            .sum::<usize>(),
        5
    );
}

#[test]
fn copying_midi_context_does_not_invent_unknown_resume_or_replay_pending_only_programs() {
    use MidiControlKind::{ControlChange as C, PitchBend as B, ProgramChange as P};
    let mut p = Project::demo_4bar();
    let t = p.tracks[0].id;
    p.track_mut(t).unwrap().clips.clear();
    let clips: Vec<_> = (0..4)
        .map(|i| {
            let c = p.add_clip(t, "Phrase", i * 960, 960).unwrap();
            p.add_note(t, c, 60, 80, 120, 300).unwrap();
            c
        })
        .collect();
    p.add_control_point(t, clips[1], B, 0, 4096).unwrap();
    p.add_control_point(t, clips[1], C(0), 0, 1).unwrap();
    p.add_control_point(t, clips[1], P, 0, 7).unwrap();
    // The original first clip's initial receiver state has not been authored.
    // Do not add a new bend or bank latch at song zero that cannot be undone
    // when that first clip is displaced by the copied phrase.
    assert!(p.copy_time_to(1920, 2880, 0));
    let seq = p.compile_sequence();
    assert!(
        seq.control_events
            .iter()
            .all(|e| e.track_id != t || e.tick >= 1920)
    );

    let mut p = Project::demo_4bar();
    let t = p.tracks[0].id;
    p.track_mut(t).unwrap().clips.clear();
    let clips: Vec<_> = (0..5)
        .map(|i| {
            let c = p.add_clip(t, "Phrase", i * 960, 960).unwrap();
            p.add_note(t, c, 60, 80, 120, 300).unwrap();
            c
        })
        .collect();
    p.add_control_point(t, clips[0], C(0), 0, 0).unwrap();
    p.add_control_point(t, clips[0], P, 0, 7).unwrap();
    p.add_control_point(t, clips[1], C(0), 0, 1).unwrap();
    p.add_control_point(t, clips[3], C(0), 0, 0).unwrap();
    // Same selected patch, only a different pending bank. The copied note
    // must retain its program and the following authored PC must latch 0.
    p.add_control_point(t, clips[4], P, 0, 8).unwrap();
    assert!(p.copy_time_to(1920, 2880, 3840));
    let seq = p.compile_sequence();
    let at = |tick| {
        seq.control_events
            .iter()
            .filter(|e| e.track_id == t && e.tick == tick)
            .map(|e| (e.kind, e.value))
            .collect::<Vec<_>>()
    };
    assert_eq!(at(3840), [(C(0), 1)]);
    assert_eq!(at(4800), [(C(0), 0), (P, 8)]);
}

#[test]
fn strum_preserves_key_pressure_inside_rolled_notes_without_moving_shared_lanes() {
    use MidiControlKind::{ControlChange, PolyPressure};
    for spread in [-120, 120] {
        let mut p = Project::demo_4bar();
        let t = p.tracks[0].id;
        let c = p.add_clip(t, "Rolled reeds", 0, 1_200).unwrap();
        let ids: Vec<_> = [52, 60, 67]
            .map(|k| p.add_note(t, c, k, 84, 100, 600).unwrap())
            .to_vec();
        let moving_key = if spread > 0 { 67 } else { 52 };
        let hold_key = if spread > 0 { 52 } else { 67 };
        let mut point = |k, tick, ch| {
            p.add_control_point_with_channel(t, c, k, tick, 63, ch)
                .unwrap()
        };
        let attack = point(PolyPressure(moving_key), 130, Some(0)); // Track follows channel 0.
        let release = point(PolyPressure(moving_key), 699, None);
        let unmoved = point(PolyPressure(hold_key), 135, None);
        let other_channel = point(PolyPressure(moving_key), 140, Some(3));
        let cc = point(ControlChange(64), 145, None);
        let ambiguous = point(PolyPressure(60), 150, None);
        let outside = point(PolyPressure(moving_key), 702, None);
        p.add_note(t, c, 60, 80, 140, 25).unwrap(); // Another live owner: do not drag its pressure.
        assert_eq!(p.strum_notes(t, c, &ids, spread), 2);
        let cl = p.clip(t, c).unwrap();
        let tick = |id| cl.control_events.iter().find(|e| e.id == id).unwrap().tick;
        assert_eq!([tick(attack), tick(release)], [358, 699]); // 30/600 of the 360 ticks, same release.
        assert_eq!(
            [
                tick(unmoved),
                tick(other_channel),
                tick(cc),
                tick(ambiguous),
                tick(outside)
            ],
            [135, 140, 145, 150, 702]
        );
        assert!(
            cl.notes
                .iter()
                .filter(|n| ids.contains(&n.id))
                .all(|n| n.end_tick() == 700)
        );
        assert!(
            cl.control_events
                .windows(2)
                .all(|w| w[0].dispatch_key() <= w[1].dispatch_key())
        );
    }
}

#[test]
fn strum_preserves_final_repeat_attacks_and_expression_and_leaves_hidden_notes_alone() {
    use MidiControlKind::PolyPressure;
    let mut p = Project::demo_4bar();
    let t = p.tracks[0].id;
    let c = p.add_clip(t, "Cut repeat", 0, 1240).unwrap();
    {
        let cl = p.clip_mut(t, c).unwrap();
        cl.looped = true;
        cl.loop_length_ticks = Some(1000);
    }
    let keys = [52, 59, 65, 72];
    let ids = keys.map(|k| p.add_note(t, c, k, 90, 100, 450).unwrap());
    let before = p
        .add_control_point(t, c, PolyPressure(65), 125, 110)
        .unwrap();
    let after = p
        .add_control_point(t, c, PolyPressure(65), 250, 39)
        .unwrap();
    let hidden_chord = [65, 69].map(|k| p.add_note(t, c, k, 90, 1030, 230).unwrap());
    assert_eq!(p.strum_notes(t, c, &[], 55), 2); // 4th would miss the audible partial repeat (start 265 > 240).
    let cl = p.clip(t, c).unwrap();
    let start = |id| cl.notes.iter().find(|e| e.id == id).unwrap().start_tick;
    assert_eq!(ids.map(start), [100, 155, 210, 100]);
    assert_eq!(hidden_chord.map(start), [1030, 1030]);
    let tick = |id| cl.control_events.iter().find(|e| e.id == id).unwrap().tick;
    assert_eq!([tick(before), tick(after)], [215, 250]); // After 240 was and stays exclusive to full cycles.
    // The arithmetic on very wide spreads must not wrap even before comparison with the gate.
    assert_eq!(p.strum_notes(t, c, &[], i64::MIN), 0);
}

#[test]
fn tempo_map_edits_preserve_linked_recording_identity_including_unmatched_clips() {
    let mut p = Project::default();
    p.tracks.clear();
    p.transport.bpm = 120.0;
    let a = p.add_track("Near").unwrap();
    let b = p.add_track("Far").unwrap();
    for t in [a, b] {
        p.track_mut(t).unwrap().edit_group = 1;
    }
    let x = p.add_audio_clip(a, "Near", "near.wav", 1920, 5760).unwrap();
    let y = p.add_audio_clip(b, "Far", "far.wav", 1920, 4320).unwrap();
    p.audio_clip_mut(a, x).unwrap().source_window_secs = Some(3.0);
    let c = p.audio_clip_mut(b, y).unwrap();
    c.follow_tempo = true;
    c.source_window_secs = Some(2.25);
    assert!(p.linked_audio_members(a, x).is_none());
    let initial = p.clone();
    // This is exactly the prior desktop tempo operation: it creates a link
    // although the source files represent two different performances.
    let mut old_path = p.clone();
    let prior = old_path.tempo_map();
    old_path.transport.bpm = 90.0;
    old_path.retime_audio_for_tempo(&prior);
    assert_eq!(
        old_path.linked_audio_members(a, x).unwrap(),
        vec![(a, x), (b, y)]
    );
    assert!(p.set_tempo_map(90.0, vec![]).is_err());
    assert_eq!(p, initial);
    // A marker at the clip start is the second route to the same collision.
    assert!(
        p.set_tempo_map(
            120.0,
            vec![TempoPoint {
                tick: 1920,
                bpm: 90.0
            }]
        )
        .is_err()
    );
    assert_eq!(p, initial);
    assert_eq!(p.set_tempo_map(110.0, vec![]), Ok(true));
    assert!(p.linked_audio_members(a, x).is_none());
    assert_eq!(p.set_tempo_map(110.0, vec![]), Ok(false));
    // Both microphones genuinely belong to the same take and use the same
    // natural-speed time mapping. A legitimate tempo edit remains possible.
    p = initial;
    let c = p.audio_clip_mut(b, y).unwrap();
    c.follow_tempo = false;
    c.source_window_secs = Some(3.0);
    c.length_ticks = 5760;
    let expected = vec![(a, x), (b, y)];
    assert_eq!(p.linked_audio_members(a, x).unwrap(), expected);
    assert_eq!(
        p.set_tempo_map(
            120.0,
            vec![TempoPoint {
                tick: 1920,
                bpm: 90.0
            }]
        ),
        Ok(true)
    );
    assert_eq!(p.audio_clip(a, x).unwrap().length_ticks, 4320);
    assert_eq!(p.audio_clip(b, y).unwrap().length_ticks, 4320);
    assert_eq!(p.linked_audio_members(a, x).unwrap(), expected);
    assert_eq!(p.set_tempo_map(120.0, vec![]), Ok(true));
    assert_eq!(p.audio_clip(a, x).unwrap().length_ticks, 5760);
    assert_eq!(p.linked_audio_members(a, x).unwrap(), expected);
}

#[test]
fn recording_gap_projection_uses_direct_repitch_rate_for_partial_cycles() {
    let mut p = Project::default();
    p.transport.bpm = 120.0;
    let t = p.tracks[0].id;
    let id = p
        .add_audio_clip(t, "Pitch shifted audio", "source.wav", 0, 7200)
        .unwrap();
    let clip = p.audio_clip_mut(t, id).unwrap();
    clip.looped = true;
    clip.loop_length_ticks = Some(2880);
    clip.source_window_secs = Some(1.5);
    clip.follow_tempo = true;
    clip.stretch_mode = StretchMode::Repitch;
    clip.pitch_semitones = -12;
    clip.recording_gaps = vec![(0.3, 0.5), (1.0, 1.2)];
    let tempo = p.tempo_map();
    let clip = p.audio_clip(t, id).unwrap();
    assert_eq!(
        clip.gap_ticks(&tempo, 0, u64::MAX),
        [(1152, 1920), (4032, 4800), (6912, 7200)]
    );
    assert!(!clip.recording_gap_projection_approximate(&tempo));
    // A tempo step exactly between repeated cycles is still direct-rate.
    let boundary = TempoMap::new(
        120.,
        &[TempoPoint {
            tick: 2880,
            bpm: 60.,
        }],
    );
    assert!(!clip.recording_gap_projection_approximate(&boundary));
    assert_eq!(
        clip.gap_ticks(&boundary, 0, u64::MAX),
        [(1152, 1920), (4032, 4800), (6912, 7200)]
    );
    let interior = TempoMap::new(
        120.,
        &[TempoPoint {
            tick: 960,
            bpm: 60.,
        }],
    );
    assert!(clip.recording_gap_projection_approximate(&interior));
    // Spectral and warped paths may use offline processing: do not present
    // their source-coordinate projection as verified direct playback.
    let mut probe = clip.clone();
    probe.stretch_mode = StretchMode::Spectral;
    assert!(probe.recording_gap_projection_approximate(&tempo));
    probe.stretch_mode = StretchMode::Repitch;
    probe.warp_markers = vec![WarpMarker {
        source_secs: 0.4,
        offset_ticks: 960,
    }];
    assert!(probe.recording_gap_projection_approximate(&tempo));
}

/// An audio clip that follows tempo and repeats a one-bar loop for four bars.
fn four_bar_audio_loop(follow: bool) -> (Project, u64, u64) {
    let mut project = Project::default();
    let track = project.add_track("Audio").unwrap();
    let clip = project
        .add_audio_clip(track, "Loop", "loop.wav", 0, 3_840)
        .unwrap();
    let tempo = project.tempo_map();
    let c = project.audio_clip_mut(track, clip).unwrap();
    c.offset_secs = 0.5;
    c.set_follow_tempo(follow, &tempo);
    assert!(project.set_audio_clip_looped(track, clip, true));
    assert!(project.resize_audio_clip(track, clip, 4 * 3_840));
    (project, track, clip)
}

#[test]
fn turning_an_audio_loop_off_keeps_one_pass_at_its_own_speed() {
    for follow in [true, false] {
        let (mut project, track, clip) = four_bar_audio_loop(follow);
        let tempo = project.tempo_map();
        let before = project.audio_clip(track, clip).unwrap().clone();
        assert!(project.set_audio_clip_looped(track, clip, false));
        let after = project.audio_clip(track, clip).unwrap();
        assert!(!after.looped);
        assert_eq!((after.id, after.start_tick), (clip, 0));
        assert_eq!(after.length_ticks, 3_840, "one pass, follow={follow}");
        for tick in [0, 960, 1_920, 3_839] {
            let (a, b) = (
                before.source_secs_at_tick(tick, &tempo),
                after.source_secs_at_tick(tick, &tempo),
            );
            assert!((a - b).abs() < 1e-9, "tick {tick}: {a} became {b}");
        }
        // Looping again repeats the same bar.
        assert!(project.set_audio_clip_looped(track, clip, true));
        assert!(project.resize_audio_clip(track, clip, 2 * 3_840));
        let again = project.audio_clip(track, clip).unwrap();
        assert_eq!(again.loop_cycle_ticks(), 3_840);
        assert!((again.source_duration_secs(&tempo) - 2.).abs() < 1e-9);
    }
}

#[test]
fn turning_an_audio_loop_off_inside_its_first_pass_keeps_the_length_and_speed() {
    let (mut project, track, clip) = four_bar_audio_loop(true);
    assert!(project.resize_audio_clip(track, clip, 1_920));
    let tempo = project.tempo_map();
    assert!(project.set_audio_clip_looped(track, clip, false));
    let after = project.audio_clip(track, clip).unwrap();
    assert_eq!(after.length_ticks, 1_920);
    assert!((after.source_duration_secs(&tempo) - 1.).abs() < 1e-9);
}

#[test]
fn turning_a_warped_audio_loop_off_keeps_its_pins_and_takes() {
    let (mut project, track, clip) = four_bar_audio_loop(true);
    let c = project.audio_clip_mut(track, clip).unwrap();
    c.warp_markers = vec![WarpMarker {
        source_secs: 1.2,
        offset_ticks: 960,
    }];
    c.takes = ["loop.wav", "other.wav"]
        .map(|file| AudioTake {
            name: file.into(),
            file_path: file.into(),
            offset_secs: 0.5,
            recording_gaps: vec![],
            recording_errors: 0,
        })
        .into();
    let pins = c.warp_markers.clone();
    assert!(project.set_audio_clip_looped(track, clip, false));
    let after = project.audio_clip(track, clip).unwrap();
    assert_eq!(after.warp_markers, pins);
    assert_eq!(after.takes.len(), 2);
    assert!(after.takes.iter().all(|t| t.offset_secs == 0.5));
}

#[test]
fn new_songs_start_at_unity_and_saved_ones_keep_their_level() {
    let mut song = Project::default();
    let added = song.add_track("Keys").unwrap();
    assert_eq!(song.master_volume, 1.0);
    assert_eq!(song.track(added).unwrap().volume, 1.0);
    assert_eq!(Track::new(1, "Bass", 0).volume, 1.0);

    // Saved levels come back as they were.
    song.master_volume = 0.8;
    song.track_mut(added).unwrap().volume = 0.8;
    let saved = song.to_json_pretty().unwrap();
    let opened = Project::from_json(&saved).unwrap();
    assert_eq!(opened.master_volume, 0.8);
    assert_eq!(opened.track(added).unwrap().volume, 0.8);

    // A song from before the Master level was stored always played at 0.8.
    let mut old: serde_json::Value = serde_json::from_str(&saved).unwrap();
    old.as_object_mut()
        .unwrap()
        .remove("master_volume")
        .unwrap();
    let opened = Project::from_json(&old.to_string()).unwrap();
    assert_eq!(opened.master_volume, 0.8);
}
