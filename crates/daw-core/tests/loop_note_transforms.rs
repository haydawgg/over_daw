//! A repeated clip has one editable MIDI source, not one source per repeat.
#![allow(clippy::unwrap_used)]

use daw_core::{NoteEventKind, Project};

fn riff(cycle: u64, arranged: u64) -> (Project, u64, u64) {
    let mut project = Project::default();
    project.tracks.clear();
    let track = project.add_track("Drums").unwrap();
    let clip = project.add_clip(track, "Riff", 0, cycle).unwrap();
    assert!(project.set_clip_looped(track, clip, true));
    assert!(project.resize_clip(track, clip, arranged));
    (project, track, clip)
}

fn audible(project: &Project, track: u64, pitch: u8) -> Vec<u64> {
    project
        .compile_sequence()
        .events
        .iter()
        .filter(|e| e.track_id == track && e.pitch == pitch && e.kind == NoteEventKind::NoteOn)
        .map(|e| e.tick)
        .collect()
}

#[test]
fn release_regression_partial_half_speed_must_not_silence_a_repeated_hit() {
    // A one-bar pattern playing three times. Half-speed on just the kicks
    // would move the second kick to the start of a nonexistent source bar.
    for (cycle, arranged, anchor, later) in [
        (3_840, 11_520, 0, 1_920),
        // Also respect a clip that ends partway through its first cycle.
        (3_840, 1_920, 0, 960),
    ] {
        let (mut p, t, c) = riff(cycle, arranged);
        let a = p.add_note(t, c, 36, 100, anchor, 120).unwrap();
        let b = p.add_note(t, c, 36, 110, later, 120).unwrap();
        p.add_note(t, c, 38, 96, 480, 120).unwrap();
        let before = p.clone();
        let hits = audible(&p, t, 36);
        assert_eq!(hits.len(), if arranged > cycle { 6 } else { 2 });
        let changed = p.scale_notes_time(t, c, &[a, b], 2, 1);
        assert_eq!(
            audible(&p, t, 36),
            hits,
            "partial edit dropped audible kicks"
        );
        assert_eq!(changed, 0);
        assert_eq!(
            p, before,
            "a refused edit must not resize or partially edit the loop"
        );
    }
}

#[test]
fn release_regression_partial_half_speed_keeps_fitting_onsets_and_other_voices() {
    let (mut p, t, c) = riff(960, 2_880);
    let a = p.add_note(t, c, 60, 96, 120, 40).unwrap();
    let b = p.add_note(t, c, 62, 96, 480, 160).unwrap();
    let other = p.add_note(t, c, 67, 90, 720, 60).unwrap();
    let untouched = *p
        .clip(t, c)
        .unwrap()
        .notes
        .iter()
        .find(|n| n.id == other)
        .unwrap();
    assert_eq!(p.scale_notes_time(t, c, &[a, b], 2, 1), 2);
    assert_eq!(audible(&p, t, 62), [840, 1800, 2760]);
    let clip = p.clip(t, c).unwrap();
    assert_eq!((clip.length_ticks, clip.loop_cycle_ticks()), (2_880, 960));
    assert!(clip.notes.contains(&untouched));
    // Its longer tail is legitimately gated by each cycle end; no onset was lost.
    assert_eq!(
        clip.notes
            .iter()
            .find(|n| n.id == b)
            .unwrap()
            .duration_ticks,
        320
    );
}

#[test]
fn release_regression_humanize_never_hides_a_late_hit_on_all_repeats() {
    let (mut base, t, c) = riff(960, 2_880);
    let last = base.add_note(t, c, 42, 90, 954, 6).unwrap();
    let stationary = base.add_note(t, c, 36, 100, 0, 240).unwrap();
    let mut varied = false;
    for seed in 1..=32 {
        let mut p = base.clone();
        // The same +/-20 ticks and +/-8 velocity used by Piano Roll > Humanize.
        p.humanize_notes(t, c, &[last], 20, 8, seed);
        let onsets = audible(&p, t, 42);
        assert_eq!(onsets.len(), 3, "seed {seed} silenced this hi-hat");
        assert_eq!((onsets[1] - onsets[0], onsets[2] - onsets[1]), (960, 960));
        let clip = p.clip(t, c).unwrap();
        let note = clip.notes.iter().find(|n| n.id == last).unwrap();
        assert!(
            note.end_tick() <= 960,
            "a six-tick hit should not become a one-tick click"
        );
        varied |= note.start_tick < 954;
        assert_eq!(
            clip.notes
                .iter()
                .find(|n| n.id == stationary)
                .unwrap()
                .start_tick,
            0
        );
    }
    assert!(varied, "Humanize still moves the hit where it can");
}

#[test]
fn humanize_moves_a_note_that_rings_to_the_loop_end_both_ways() {
    // A legato chord ending at the cycle end must not only ever rush.
    let (mut base, t, c) = riff(3_840, 15_360);
    let chord = base.add_note(t, c, 60, 90, 1_920, 1_920).unwrap();
    let (mut early, mut late) = (false, false);
    for seed in 1..=32 {
        let mut p = base.clone();
        p.humanize_notes(t, c, &[chord], 20, 0, seed);
        let start = p.clip(t, c).unwrap().notes[0].start_tick;
        assert!(start.abs_diff(1_920) <= 20, "seed {seed}: {start}");
        early |= start < 1_920;
        late |= start > 1_920;
        assert_eq!(audible(&p, t, 60).len(), 4, "seed {seed} lost a repeat");
    }
    assert!(early && late, "offsets stay two-sided");
}

#[test]
fn partial_speed_change_ignores_notes_already_past_a_short_window() {
    // Only 1920 of the 3840-tick cycle is arranged: 2400 and 3000 are silent.
    let (mut p, t, c) = riff(3_840, 1_920);
    p.add_note(t, c, 36, 100, 0, 120).unwrap();
    let a = p.add_note(t, c, 38, 100, 2_400, 120).unwrap();
    let b = p.add_note(t, c, 38, 100, 3_000, 120).unwrap();
    assert!(audible(&p, t, 38).is_empty());
    assert_eq!(p.try_scale_notes_time(t, c, &[a, b], 1, 2), Ok(2));
    let starts: Vec<u64> = p
        .clip(t, c)
        .unwrap()
        .notes
        .iter()
        .map(|n| n.start_tick)
        .collect();
    assert_eq!(starts, [0, 2_400, 2_700]);
    // A note inside the window still may not be pushed out of it.
    let (mut p, t, c) = riff(3_840, 1_920);
    let x = p.add_note(t, c, 36, 100, 0, 120).unwrap();
    let y = p.add_note(t, c, 36, 100, 1_200, 120).unwrap();
    p.add_note(t, c, 38, 100, 480, 120).unwrap();
    let before = p.clone();
    assert!(p.try_scale_notes_time(t, c, &[x, y], 2, 1).is_err());
    assert_eq!(p, before);
}
