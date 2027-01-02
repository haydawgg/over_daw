//! Versions of parts recorded from a keyboard. What is heard comes from the
//! compiled song, not from the code under test.
use super::*;
use crate::command::NoteEventKind;
use std::cell::Cell;

const BAR: u64 = PPQ as u64 * 4;

/// Start, end, pitch and velocity.
type HeardNote = (u64, u64, u8, u8);
/// Every note, and every controller that changes something.
type Heard = (Vec<HeardNote>, Vec<(u64, MidiControlKind, i16)>);

fn heard(p: &Project, track: u64) -> Heard {
    let song = p.compile_sequence();
    let on = |e: &&crate::command::NoteEvent| e.track_id == track;
    let mut notes: Vec<_> = song
        .events
        .iter()
        .filter(on)
        .filter(|e| e.kind == NoteEventKind::NoteOn)
        .map(|e| {
            let off = song
                .events
                .iter()
                .filter(on)
                .find(|o| {
                    o.kind == NoteEventKind::NoteOff && o.note_id == e.note_id && o.tick > e.tick
                })
                .expect("every note ends");
            (e.tick, off.tick, e.pitch, e.velocity)
        })
        .collect();
    notes.sort_unstable();
    let mut points: Vec<_> = song
        .control_events
        .iter()
        .filter(|e| e.track_id == track)
        .map(|e| (e.tick, e.kind, e.value))
        .collect();
    points.sort_by_key(|p| (p.0, p.1.order_key(), p.2));
    let mut state = HashMap::new();
    points.retain(|p| state.insert(p.1.order_key(), p.2) != Some(p.2));
    (notes, points)
}

fn session() -> (Project, u64) {
    let mut p = Project::default();
    p.tracks.clear();
    p.transport.bpm = 120.0;
    let track = p.add_track("Keys").unwrap();
    (p, track)
}

/// Records a take of bars `from..to` as the app does: a note on every beat,
/// one held from the middle of each bar into the next, and the pedal.
fn play(p: &mut Project, track: u64, pitch: u8, from: u64, to: u64) -> ReplacedClips {
    let clip = p
        .add_clip(track, "Recorded MIDI", from * BAR, (to - from) * BAR)
        .unwrap();
    for beat in 0..(to - from) * 4 {
        let at = beat * BEAT as u64;
        p.add_note_with_channel(track, clip, pitch, 90, at + 10, 200, None);
        if beat % 4 == 2 && beat + 4 < (to - from) * 4 {
            p.add_note_with_channel(track, clip, pitch - 24, 70, at, BAR, None);
        }
    }
    p.add_control_point(track, clip, MidiControlKind::ControlChange(64), 100, 127);
    p.add_control_point(
        track,
        clip,
        MidiControlKind::ControlChange(64),
        (to - from) * BAR - 100,
        0,
    );
    p.replace_midi_under(track, clip, (from * BAR, to * BAR))
}

fn clips(p: &Project, track: u64) -> Vec<&Clip> {
    let mut clips: Vec<_> = p.track(track).unwrap().clips.iter().collect();
    clips.sort_by_key(|c| c.start_tick);
    clips
}

fn swipe(p: &mut Project, track: u64, take: usize, from: u64, to: u64) {
    let ids: Vec<u64> = clips(p, track)
        .iter()
        .filter(|c| c.start_tick < to * BAR && c.end() > from * BAR)
        .map(|c| c.id)
        .collect();
    for id in ids {
        p.comp_midi_take_range(track, id, take, from * BAR, to * BAR);
    }
}

/// An edit as the window commits it.
fn edit(p: &mut Project, change: impl FnOnce(&mut Project)) {
    let before = p.clone();
    change(p);
    p.follow_linked_phrases(&before);
    p.normalize_derived_state();
    p.carry_take_versions(&before);
    checked(p);
}

/// Nothing in the song shares an ID, and it opens without repairs.
fn checked(p: &Project) {
    let mut p = p.clone();
    p.normalize_derived_state();
    let mut seen = HashSet::new();
    for clip in p.tracks.iter().flat_map(|t| &t.clips) {
        let take = clip.active_take;
        let own = clip.notes.iter().map(|n| n.id);
        let others = clip.takes.iter().enumerate().filter(|(i, _)| *i != take);
        for id in std::iter::once(clip.id)
            .chain(own)
            .chain(others.flat_map(|(_, t)| t.notes.iter().map(|n| n.id)))
        {
            assert!(id != 0 && seen.insert(id), "ID {id} is used twice");
            assert!(id < p.next_id);
        }
        if let Some(take) = clip.takes.get(take) {
            assert_eq!(take.notes, clip.notes);
        }
    }
}

fn reopen(p: &Project) -> Project {
    let (p, notes) = Project::from_json_with_report(&p.to_json_pretty().unwrap()).unwrap();
    assert!(notes.is_empty(), "{notes:?}");
    p
}

fn switch(p: &mut Project, track: u64, id: u64) -> SwitchedVersion {
    let mut done = SwitchedVersion::default();
    edit(p, |p| {
        done = p.switch_take_version(track, id, |_| false).unwrap()
    });
    assert_eq!(
        p.playing_take_version(track),
        Some((id, false)),
        "the version it switched to"
    );
    done
}

fn lanes(p: &Project, track: u64) -> Vec<usize> {
    clips(p, track).iter().map(|c| c.takes.len()).collect()
}

fn version_names(p: &Project, track: u64) -> Vec<String> {
    let versions = &p.track(track).unwrap().take_versions.saved;
    versions.iter().map(|v| v.name.clone()).collect()
}

/// Three takes of eight bars, with take 1 in the first half and 2 after it.
fn built() -> (Project, u64, u64) {
    let (mut p, t) = session();
    for pitch in [60, 64, 67] {
        play(&mut p, t, pitch, 0, 8);
    }
    swipe(&mut p, t, 0, 0, 4);
    swipe(&mut p, t, 1, 4, 8);
    let a = p.save_take_version(t, "A").unwrap();
    checked(&p);
    (p, t, a)
}

#[test]
fn record_pick_save_record_again_and_go_back() {
    let (mut p, t, a) = built();
    let sound_a = heard(&p, t);
    assert_eq!(p.playing_take_version(t), Some((a, false)));

    // One more take over the whole part joins the other three.
    let replaced = play(&mut p, t, 71, 0, 8);
    checked(&p);
    assert_eq!((replaced.stacked_takes, replaced.muted), (3, 0));
    assert_eq!(lanes(&p, t), [4]);
    let clip = clips(&p, t)[0];
    let names: Vec<_> = clip.takes.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["Take 1", "Take 2", "Take 3", "Take 4"]);
    assert_eq!(p.playing_take_version(t), Some((a, true)));
    assert_eq!(version_names(&p, t), ["A"], "A already has these choices");

    swipe(&mut p, t, 2, 0, 2);
    swipe(&mut p, t, 0, 6, 8);
    let b = p.save_take_version(t, "B").unwrap();
    let sound_b = heard(&p, t);
    assert_ne!(sound_a, sound_b);

    p = reopen(&p);
    assert_eq!(p.playing_take_version(t), Some((b, false)));
    for _ in 0..2 {
        assert_eq!(switch(&mut p, t, a), SwitchedVersion::default());
        assert_eq!(heard(&p, t), sound_a);
        assert_eq!(lanes(&p, t), [4, 4], "take 4 can be chosen in A");
        switch(&mut p, t, b);
        assert_eq!(heard(&p, t), sound_b);
        p = reopen(&p);
    }
    assert_eq!(version_names(&p, t), ["A", "B"]);
    switch(&mut p, t, a);
    swipe(&mut p, t, 3, 1, 2);
    assert!(heard(&p, t).0.iter().any(|n| n.2 == 71 && n.0 / BAR == 1));
    assert_eq!(p.playing_take_version(t), Some((a, true)));
}

#[test]
fn takes_come_back_together_as_they_were_played() {
    // Cut into four pieces, each through a held note.
    let (mut p, t) = session();
    for pitch in [60, 64] {
        play(&mut p, t, pitch, 0, 8);
    }
    let as_played = clips(&p, t)[0].takes.clone();
    for bar in [1, 3, 5] {
        swipe(&mut p, t, 0, bar, bar + 1);
    }
    play(&mut p, t, 67, 0, 8);
    let clip = clips(&p, t)[0];
    assert_eq!(clip.takes.len(), 3);
    for (now, then) in clip.takes.iter().zip(&as_played) {
        let notes = |t: &MidiTake| {
            let mut notes: Vec<_> = t
                .notes
                .iter()
                .map(|n| (n.start_tick, n.duration_ticks, n.pitch, n.velocity))
                .collect();
            notes.sort_unstable();
            notes
        };
        assert_eq!(notes(now), notes(then), "no note stays cut in {}", now.name);
        let points = |t: &MidiTake| {
            let points = t.control_events.iter().map(|p| (p.tick, p.kind, p.value));
            points.collect::<Vec<_>>()
        };
        assert_eq!(points(now), points(then), "{}", now.name);
    }
}

#[test]
fn recording_over_an_unsaved_comp_keeps_its_choices() {
    let (mut p, t, a) = built();
    p.delete_take_version(t, a);
    let sound = heard(&p, t);
    let replaced = play(&mut p, t, 71, 0, 8);
    assert_eq!((replaced.stacked_takes, replaced.muted), (3, 0));
    assert_eq!(version_names(&p, t), ["Before take 4"]);
    assert_eq!(p.playing_take_version(t), None, "the new take plays");
    let id = p.track(t).unwrap().take_versions.saved[0].id;
    switch(&mut p, t, id);
    assert_eq!(heard(&p, t), sound);
}

#[test]
fn a_punch_in_is_offered_without_cutting_the_part() {
    for swiped in [true, false] {
        let (mut p, t) = session();
        for pitch in [60, 64] {
            play(&mut p, t, pitch, 0, 8);
        }
        if swiped {
            swipe(&mut p, t, 0, 2, 7);
        }
        let a = p.save_take_version(t, "A").unwrap();
        let sound = heard(&p, t);
        let pieces = clips(&p, t).len();
        play(&mut p, t, 71, 3, 5);
        checked(&p);
        let b = p.save_take_version(t, "B").unwrap();
        let sound_b = heard(&p, t);
        switch(&mut p, t, a);
        assert_eq!(heard(&p, t), sound, "held notes are not struck again");
        assert_eq!(clips(&p, t).len(), pieces);
        let punched = clips(&p, t)
            .into_iter()
            .find(|c| c.start_tick <= 3 * BAR && c.end() >= 5 * BAR)
            .unwrap();
        let lane = &punched.takes[2];
        let bars: HashSet<u64> = lane
            .notes
            .iter()
            .map(|n| (punched.start_tick + n.start_tick) / BAR)
            .collect();
        assert_eq!(
            bars,
            HashSet::from([3, 4]),
            "silent where nothing was played"
        );
        switch(&mut p, t, b);
        assert_eq!(heard(&p, t), sound_b);
    }
}

#[test]
fn an_overdub_is_kept_when_another_version_plays() {
    let (mut p, t, a) = built();
    swipe(&mut p, t, 2, 0, 8);
    let b = p.save_take_version(t, "B").unwrap();
    let sound_b = heard(&p, t);
    // Overdubbing adds to the clip that is there.
    let clip = clips(&p, t)[0].id;
    edit(&mut p, |p| {
        p.add_note(t, clip, 48, 100, 500, 300);
        p.add_control_point(t, clip, MidiControlKind::ControlChange(1), 700, 40);
    });
    assert_eq!(p.playing_take_version(t), Some((b, true)));
    let overdubbed = heard(&p, t);
    let before = p.clone();

    let done = switch(&mut p, t, a);
    assert_eq!(done.kept.as_deref(), Some("B edited"));
    assert_eq!(version_names(&p, t), ["A", "B", "B edited"]);
    let kept = p.track(t).unwrap().take_versions.saved[2].id;
    switch(&mut p, t, b);
    assert_eq!(heard(&p, t), sound_b, "B is as it was saved");
    assert_eq!(switch(&mut p, t, kept).kept, None, "nothing new to keep");
    assert_eq!(heard(&p, t), overdubbed);

    // Kept by hand: no extra version.
    let mut p = before;
    p.update_take_version(t, b).unwrap();
    assert_eq!(switch(&mut p, t, a).kept, None);
    switch(&mut p, t, b);
    assert_eq!(heard(&p, t), overdubbed);
}

#[test]
fn rearticulating_a_held_note_is_kept_when_another_version_plays() {
    let (mut p, t, a) = built();
    swipe(&mut p, t, 2, 0, 8);
    let b = p.save_take_version(t, "B").unwrap();
    let sustained = heard(&p, t);
    let clip = clips(&p, t)[0];
    let id = clip.id;
    let note = clip
        .notes
        .iter()
        .find(|n| n.duration_ticks == BAR)
        .unwrap()
        .clone();
    let half = note.duration_ticks / 2;
    edit(&mut p, |p| {
        assert!(p.resize_note(t, id, note.id, half));
        p.add_note_with_channel(
            t,
            id,
            note.pitch,
            note.velocity,
            note.start_tick + half,
            note.duration_ticks - half,
            note.channel,
        )
        .unwrap();
    });
    let pulsed = heard(&p, t);
    assert_eq!(pulsed.0.len(), sustained.0.len() + 1);
    assert_eq!(p.playing_take_version(t), Some((b, true)));

    assert_eq!(switch(&mut p, t, a).kept.as_deref(), Some("B edited"));
    let kept = p.track(t).unwrap().take_versions.saved.last().unwrap().id;
    let mut p = reopen(&p);
    switch(&mut p, t, kept);
    assert_eq!(heard(&p, t), pulsed);
    switch(&mut p, t, b);
    assert_eq!(heard(&p, t), sustained);
}

#[test]
fn an_identical_version_and_a_trim_boundary_do_not_invent_an_attack() {
    let (mut p, t, a) = built();
    let sound = heard(&p, t);
    let twin = p.save_take_version(t, "Twin").unwrap();
    assert_eq!(switch(&mut p, t, a).kept, None);
    assert_eq!(switch(&mut p, t, twin).kept, None);

    // The new first tick of this clip cuts through a note that started
    // halfway through the first bar, not a deliberate second strike.
    let id = clips(&p, t)[0].id;
    edit(&mut p, |p| {
        assert!(p.trim_clip_left(t, id, BAR - 80));
    });
    assert_ne!(heard(&p, t), sound);
    assert_eq!(switch(&mut p, t, a).kept, None);
    assert_eq!(heard(&p, t), sound);
    assert_eq!(version_names(&p, t), ["A", "Twin"]);
}

#[test]
fn choosing_takes_and_removing_notes_need_no_extra_version() {
    let (mut p, t, a) = built();
    for take in [2, 0, 1] {
        swipe(&mut p, t, take, 1, 6);
        assert_eq!(switch(&mut p, t, a).kept, None);
    }
    // A wrong note is in A still.
    let clip = clips(&p, t)[0].clone();
    edit(&mut p, |p| {
        p.delete_notes(t, clip.id, &[clip.notes[0].id]);
    });
    assert_eq!(p.playing_take_version(t), Some((a, true)));
    assert_eq!(switch(&mut p, t, a).kept, None);
    // A moved one is not.
    let clip = clips(&p, t)[0].clone();
    edit(&mut p, |p| {
        p.move_note(t, clip.id, clip.notes[0].id, 77, 61);
    });
    assert_eq!(switch(&mut p, t, a).kept.as_deref(), Some("A edited"));
}

#[test]
fn a_full_list_of_versions_loses_no_overdub() {
    let (mut p, t, a) = built();
    for n in 1..MAX_TAKE_VERSIONS {
        p.save_take_version(t, &format!("V{n}")).unwrap();
    }
    let clip = clips(&p, t)[0].id;
    p.add_note(t, clip, 48, 100, 500, 300);
    let before = p.clone();
    assert_eq!(
        p.switch_take_version(t, a, |_| false),
        Err(TakeVersionError::Refused(midi::UNSAVED_AND_FULL))
    );
    assert_eq!(p, before);
}

#[test]
fn a_part_without_takes_stays_as_it_is_now() {
    let (mut p, t, a) = built();
    p.delete_take_version(t, a);
    let chorus = p.add_clip(t, "Chorus", 10 * BAR, 4 * BAR).unwrap();
    for bar in 0..4 {
        p.add_note(t, chorus, 50, 100, bar * BAR, 400);
    }
    let steps = p.add_clip(t, "Steps", 0, BAR).unwrap();
    p.clip_mut(t, steps).unwrap().pattern = Some(Box::new(crate::steps::Pattern::default()));
    let a = p.save_take_version(t, "With chorus").unwrap();
    swipe(&mut p, t, 2, 0, 8);
    let b = p.save_take_version(t, "B").unwrap();
    // Written music is fixed once, for every version.
    p.add_note(t, chorus, 57, 100, 0, 400);
    p.move_clip(t, chorus, 12 * BAR);
    assert_eq!(p.playing_take_version(t), Some((b, false)));
    let written = p.clip(t, chorus).unwrap().clone();
    let pattern = p.clip(t, steps).unwrap().clone();
    assert_eq!(switch(&mut p, t, a).kept, None);
    assert_eq!(p.clip(t, chorus), Some(&written));
    assert_eq!(p.clip(t, steps), Some(&pattern));
    // Whether it plays is part of the version.
    p.clip_mut(t, chorus).unwrap().muted = true;
    assert_eq!(p.playing_take_version(t), Some((a, true)));
    switch(&mut p, t, b);
    assert_eq!(p.clip(t, chorus), Some(&written));
    // Split or joined, it is not doubled. Deleted, it comes back.
    let right = p.split_midi_clip(t, chorus, 14 * BAR).unwrap();
    let sound = heard(&p, t);
    switch(&mut p, t, a);
    switch(&mut p, t, b);
    assert_eq!(heard(&p, t), sound);
    p.join_clips(t, &[chorus, right]).unwrap();
    switch(&mut p, t, a);
    assert_eq!(clips(&p, t).len(), 4);
    p.delete_clip(t, chorus);
    assert_eq!(switch(&mut p, t, b).brought_back, [(10 * BAR, 14 * BAR)]);
}

#[test]
fn one_take_recorded_over_later_comes_back_in_the_first_version() {
    // The verse has one take when A is saved, and is a choice later.
    for punch in [false, true] {
        let (mut p, t, _) = built();
        play(&mut p, t, 55, 8, 12);
        let a = p.save_take_version(t, "Verse").unwrap();
        let sound = heard(&p, t);
        if punch {
            play(&mut p, t, 58, 9, 11);
        } else {
            play(&mut p, t, 58, 8, 12);
        }
        let b = p.save_take_version(t, "B").unwrap();
        let sound_b = heard(&p, t);
        for _ in 0..2 {
            assert_eq!(switch(&mut p, t, a).kept, None);
            assert_eq!(heard(&p, t), sound, "punch {punch}");
            assert_eq!(lanes(&p, t), [3, 3, 2]);
            switch(&mut p, t, b);
            assert_eq!(heard(&p, t), sound_b, "punch {punch}");
            p = reopen(&p);
        }
    }
}

#[test]
fn a_moved_part_takes_its_versions_along_and_a_copy_stays() {
    let (mut p, t, a) = built();
    play(&mut p, t, 71, 0, 8);
    let b = p.save_take_version(t, "B").unwrap();
    let id = clips(&p, t)[0].id;
    edit(&mut p, |p| {
        p.move_clip(t, id, 8 * BAR);
    });
    assert_eq!(p.playing_take_version(t), Some((b, false)));
    switch(&mut p, t, a);
    let first = heard(&p, t).0[0];
    assert_eq!((first.0, first.2), (8 * BAR + 10, 60));
    // A copy later in the song keeps its own choices.
    let ids: Vec<(u64, u64)> = clips(&p, t).iter().map(|c| (c.id, c.start_tick)).collect();
    let copies: Vec<u64> = ids
        .into_iter()
        .map(|(id, start)| {
            p.place_timeline_clip(
                t,
                TimelineClip::Midi(id),
                t,
                start + 16 * BAR,
                ClipPlacement::Copy,
            )
            .unwrap()
        })
        .collect();
    let copied: Vec<Clip> = copies
        .iter()
        .map(|&c| p.clip(t, c).unwrap().clone())
        .collect();
    switch(&mut p, t, b);
    assert_eq!(heard(&p, t).0[0].2, 71);
    for copy in copied {
        assert_eq!(p.clip(t, copy.id), Some(&copy));
    }
    // To another track, with its versions.
    let (mut p, t, a) = built();
    let other = p.add_track("Lead").unwrap();
    let ids: Vec<(u64, u64)> = clips(&p, t).iter().map(|c| (c.id, c.start_tick)).collect();
    edit(&mut p, |p| {
        for &(id, start) in &ids {
            p.place_timeline_clip(t, TimelineClip::Midi(id), other, start, ClipPlacement::Move);
        }
    });
    assert!(p.track(t).unwrap().take_versions.saved.is_empty());
    assert_eq!(p.playing_take_version(other), Some((a, false)));
}

#[test]
fn a_nudged_trimmed_or_flattened_part_comes_back() {
    let (mut p, t, a) = built();
    let sound = heard(&p, t);
    let first = clips(&p, t)[0].id;
    p.move_clip(t, first, 60);
    p.trim_clip_left(t, first, BAR);
    let last = clips(&p, t)[1].id;
    p.clip_mut(t, last).unwrap().flatten_takes();
    p.resize_clip(t, last, BAR);
    let b = p.save_take_version(t, "B").unwrap();
    let edited = heard(&p, t);
    for _ in 0..2 {
        assert_eq!(switch(&mut p, t, a), SwitchedVersion::default());
        assert_eq!(heard(&p, t), sound);
        assert_eq!(lanes(&p, t), [3, 3]);
        switch(&mut p, t, b);
        assert_eq!(heard(&p, t), edited);
        p = reopen(&p);
    }
    // All flat: nothing to choose, and A still has its takes.
    for id in [first, last] {
        if let Some(clip) = p.clip_mut(t, id) {
            clip.flatten_takes();
        }
    }
    switch(&mut p, t, a);
    assert_eq!(heard(&p, t), sound);
    assert_eq!(lanes(&p, t), [3, 3]);
}

#[test]
fn tempo_and_section_edits_reach_the_saved_versions() {
    let (mut p, t, a) = built();
    swipe(&mut p, t, 2, 0, 8);
    let b = p.save_take_version(t, "B").unwrap();
    // What A would sound like had it been playing through the same edits.
    let mut as_a = p.clone();
    switch(&mut as_a, t, a);
    for p in [&mut p, &mut as_a] {
        assert!(p.insert_time(2 * BAR, 4 * BAR));
        assert!(p.delete_time(0, BAR));
        p.move_section(8 * BAR, 9 * BAR, 0).unwrap();
        assert!(p.insert_time(0, 2 * BAR));
    }
    checked(&p);
    assert_eq!(p.playing_take_version(t), Some((b, false)));
    assert_eq!(as_a.playing_take_version(t), Some((a, false)));
    assert_eq!(switch(&mut p, t, a).kept, None);
    assert_eq!(heard(&p, t).0, heard(&as_a, t).0);
}

#[test]
fn a_tempo_from_a_recording_moves_the_saved_versions() {
    let (mut p, t, a) = built();
    swipe(&mut p, t, 2, 0, 8);
    p.save_take_version(t, "B").unwrap();
    let mut as_a = p.clone();
    switch(&mut as_a, t, a);
    for others in [OtherParts::WithRecording, OtherParts::OnBars] {
        let plan = TempoPlan {
            bpm: 97.0,
            points: Vec::new(),
            ticks: Vec::new(),
            bar: 0,
            shift_secs: 0.5,
            slowest: 97.0,
            fastest: 97.0,
            average: 97.0,
            worst_secs: 0.0,
            approach: None,
            others,
        };
        let sound = |p: &Project| {
            let mut p = p.clone();
            p.apply_tempo_plan(&plan).unwrap();
            checked(&p);
            switch(&mut p, t, a);
            heard(&p, t).0
        };
        let (now, then) = (sound(&p), sound(&as_a));
        assert_eq!(now.len(), then.len());
        for (now, then) in now.iter().zip(&then) {
            assert_eq!((now.2, now.3), (then.2, then.3));
            assert!(now.0.abs_diff(then.0) <= 1 && now.1.abs_diff(then.1) <= 1);
        }
        let moved = now[0].0 != heard(&as_a, t).0[0].0;
        assert_eq!(moved, others == OtherParts::WithRecording);
    }
}

#[test]
fn a_duplicated_track_has_its_own_versions() {
    let (mut p, t, _) = built();
    play(&mut p, t, 55, 8, 12);
    let a = p.save_take_version(t, "Verse").unwrap();
    let sound = heard(&p, t);
    play(&mut p, t, 58, 8, 12);
    let copy = p.duplicate_track(t).unwrap();
    checked(&p);
    let original = p.track(t).unwrap().clone();
    switch(&mut p, copy, a);
    assert_eq!(heard(&p, copy), sound);
    assert_eq!(lanes(&p, copy), [3, 3, 2]);
    assert_eq!(*p.track(t).unwrap(), original);
}

#[test]
fn takes_from_older_songs_get_versions_too() {
    // OverDAW 1.4 wrote no sources, and cut comps are several clips.
    let (mut p, t, a) = built();
    p.delete_take_version(t, a);
    for clip in &mut p.track_mut(t).unwrap().clips {
        clip.sources.clear();
    }
    let mut p = reopen(&p);
    assert!(!p.to_json_pretty().unwrap().contains("sources"));
    let sound = heard(&p, t);
    let a = p.save_take_version(t, "A").unwrap();
    let replaced = play(&mut p, t, 71, 0, 8);
    assert_eq!((replaced.stacked_takes, replaced.muted), (3, 0));
    assert_eq!(lanes(&p, t), [4]);
    switch(&mut p, t, a);
    assert_eq!(heard(&p, t), sound);
    assert_eq!(lanes(&p, t), [4, 4]);
}

#[test]
fn saved_notes_take_one_line_and_versions_without_midi_none() {
    let (mut p, t, a) = built();
    let json = p.to_json_pretty().unwrap();
    let midi: Vec<&str> = json.lines().filter(|l| l.contains("\"midi\": [")).collect();
    assert_eq!(midi.len(), 1);
    assert!(midi[0].contains("\"takes\":["));
    let value = serde_json::to_value(&p).unwrap();
    assert_eq!(serde_json::from_value::<Project>(value).unwrap(), p);
    p.delete_take_version(t, a);
    assert!(!p.to_json_pretty().unwrap().contains("take_versions"));
}

#[test]
fn midi_beside_linked_microphones_has_its_own_versions() {
    let (mut p, t, a) = built();
    let mic = p.add_track("Mic").unwrap();
    for file in ["one.wav", "two.wav"] {
        let clip = p.add_audio_clip(mic, "Vocal", file, 0, 4 * BAR).unwrap();
        p.replace_audio_under(mic, clip);
    }
    for track in [t, mic] {
        p.track_mut(track).unwrap().edit_group = 1;
    }
    p.save_take_version(mic, "A").unwrap();
    assert_eq!(version_names(&p, t), ["A"]);
    swipe(&mut p, t, 2, 0, 8);
    switch(&mut p, t, a);
    // Audio and MIDI on one track are one version.
    let clip = p.add_audio_clip(t, "Scratch", "x.wav", 0, 4 * BAR).unwrap();
    p.track_mut(t).unwrap().edit_group = 0;
    let both = p.save_take_version(t, "Both").unwrap();
    p.audio_clip_mut(t, clip).unwrap().gain = 0.5;
    swipe(&mut p, t, 2, 0, 8);
    switch(&mut p, t, both);
    assert!((p.audio_clip(t, clip).unwrap().gain - 1.0).abs() < 0.5);
}

/// Verse at bar 0 with two takes, linked with copies at bars 8 and 16, and on
/// a second track.
fn linked() -> (Project, u64, u64, Vec<u64>) {
    let (mut p, t) = session();
    let layer = p.add_track("Layer").unwrap();
    for pitch in [60, 64] {
        play(&mut p, t, pitch, 0, 4);
    }
    let first = clips(&p, t)[0].id;
    let mut ids = vec![first];
    for (track, bar) in [(t, 8), (t, 16), (layer, 0)] {
        let copy = p
            .place_timeline_clip(
                t,
                TimelineClip::Midi(first),
                track,
                bar * BAR,
                ClipPlacement::Copy,
            )
            .unwrap();
        ids.push(copy);
    }
    assert_eq!(p.link_phrases(&ids), Ok(4));
    (p, t, layer, ids)
}

#[test]
fn a_switch_changes_every_linked_copy() {
    let (mut p, t, layer, ids) = linked();
    let b = p.save_take_version(t, "B").unwrap();
    edit(&mut p, |p| {
        p.set_midi_clip_take(t, ids[0], 0);
    });
    let a = p.save_take_version(t, "A").unwrap();
    for (version, pitch) in [(b, 64), (a, 60), (b, 64)] {
        switch(&mut p, t, version);
        assert_eq!(p.linked_copies(ids[0]).len(), 4);
        for track in [t, layer] {
            let notes = heard(&p, track).0;
            assert!(notes.iter().all(|n| n.2 == pitch || n.2 == pitch - 24));
        }
    }
}

#[test]
fn a_linked_part_that_was_cut_is_linked_again() {
    let (mut p, t, layer, ids) = linked();
    let whole = p.save_take_version(t, "Whole").unwrap();
    edit(&mut p, |p| {
        p.comp_midi_take_range(t, ids[0], 0, BAR, 2 * BAR);
    });
    assert_eq!(p.linked_copies(ids[1]).len(), 3, "a cut copy leaves");
    let cut = p.save_take_version(t, "Cut").unwrap();
    let sounds = |p: &Project| (heard(p, t), heard(p, layer));
    let cut_sound = sounds(&p);
    for _ in 0..2 {
        switch(&mut p, t, whole);
        assert_eq!(p.linked_copies(ids[0]).len(), 4);
        switch(&mut p, t, cut);
        assert_eq!(p.linked_copies(ids[0]).len(), 0);
        assert_eq!(p.linked_copies(ids[1]).len(), 3);
        assert_eq!(sounds(&p), cut_sound);
        p = reopen(&p);
    }
    // An edit to a linked copy is in every copy, and the version has none of
    // it. So it is kept, and the copies go back together.
    edit(&mut p, |p| {
        p.add_note(layer, ids[3], 48, 100, 500, 300);
    });
    assert_eq!(switch(&mut p, t, whole).kept.as_deref(), Some("Cut edited"));
    assert_eq!(p.linked_copies(ids[0]).len(), 4);
    assert!(heard(&p, layer).0.iter().all(|n| n.2 != 48));
}

#[test]
fn a_phrase_that_moved_on_is_left_alone() {
    let (mut p, t, layer, ids) = linked();
    for &copy in &ids[1..3] {
        edit(&mut p, |p| {
            p.delete_clip(t, copy);
            let bar = p.clip(layer, ids[3]).unwrap().end();
            let id = p
                .place_timeline_clip(
                    layer,
                    TimelineClip::Midi(ids[3]),
                    layer,
                    bar,
                    ClipPlacement::Copy,
                )
                .unwrap();
            p.move_clip(layer, id, bar + copy * BAR);
        });
    }
    let whole = p.save_take_version(t, "Whole").unwrap();
    edit(&mut p, |p| {
        p.comp_midi_take_range(t, ids[0], 0, BAR, 2 * BAR);
    });
    edit(&mut p, |p| {
        p.add_note(layer, ids[3], 48, 100, 500, 300);
    });
    let layered = heard(&p, layer);
    switch(&mut p, t, whole);
    assert_eq!(
        heard(&p, layer),
        layered,
        "an older version changes no copy"
    );
    assert_eq!(p.linked_copies(ids[3]).len(), 3);
    assert!(p.linked_copies(ids[0]).is_empty());
}

#[test]
fn a_take_recorded_over_one_linked_copy_is_offered_on_all() {
    let (mut p, t, layer, ids) = linked();
    let a = p.save_take_version(t, "A").unwrap();
    let sound = (heard(&p, t), heard(&p, layer));
    edit(&mut p, |p| {
        play(p, t, 71, 8, 12);
    });
    assert_eq!(p.linked_copies(ids[0]).len(), 3);
    let b = p.save_take_version(t, "B").unwrap();
    switch(&mut p, t, a);
    assert_eq!((heard(&p, t), heard(&p, layer)), sound);
    assert_eq!(p.linked_copies(ids[0]).len(), 4);
    assert_eq!(lanes(&p, t), [3, 3, 3]);
    assert_eq!(lanes(&p, layer), [3]);
    switch(&mut p, t, b);
    assert!(heard(&p, t).0.iter().any(|n| n.2 == 71 && n.0 / BAR == 8));
    assert!(heard(&p, layer).0.iter().all(|n| n.2 != 71));
}

#[test]
fn a_version_wins_over_links_made_since() {
    let (mut p, t, layer, ids) = linked();
    edit(&mut p, |p| {
        assert!(p.make_independent(ids[0]));
    });
    edit(&mut p, |p| {
        p.set_midi_clip_take(t, ids[1], 0);
    });
    let apart = p.save_take_version(t, "Apart").unwrap();
    let sound = (heard(&p, t), heard(&p, layer));
    edit(&mut p, |p| {
        p.set_midi_clip_take(t, ids[1], 1);
    });
    edit(&mut p, |p| {
        assert_eq!(p.link_phrases(&ids), Ok(4));
    });
    switch(&mut p, t, apart);
    assert_eq!((heard(&p, t), heard(&p, layer)), sound);
    assert!(p.linked_copies(ids[0]).is_empty());
    assert_eq!(p.linked_copies(ids[1]).len(), 3);
}

#[test]
fn a_lone_take_that_was_only_cut_comes_back_whole() {
    let (mut p, t, _) = built();
    play(&mut p, t, 71, 12, 20);
    let lone = clips(&p, t).last().unwrap().id;
    let a = p.save_take_version(t, "Both parts").unwrap();
    let sound = heard(&p, t);
    edit(&mut p, |p| {
        p.split_midi_clip(t, lone, 15 * BAR);
    });
    assert_ne!(heard(&p, t), sound, "the cut strikes a held note again");
    assert_eq!(switch(&mut p, t, a).kept, None);
    assert_eq!(heard(&p, t), sound);
    // Once a piece was edited, the lone take stays as it is now.
    edit(&mut p, |p| {
        p.split_midi_clip(t, lone, 15 * BAR);
    });
    edit(&mut p, |p| {
        p.add_note(t, lone, 99, 100, BAR, 300);
    });
    let edited = heard(&p, t);
    switch(&mut p, t, a);
    assert_eq!(heard(&p, t), edited);
}

#[test]
fn notes_added_to_linked_copies_are_kept() {
    let (mut p, t, _, ids) = linked();
    let a = p.save_take_version(t, "A").unwrap();
    edit(&mut p, |p| {
        play(p, t, 71, 0, 4);
    });
    edit(&mut p, |p| {
        p.add_note(t, ids[1], 48, 100, 500, 300);
    });
    edit(&mut p, |p| {
        p.set_midi_clip_take(t, ids[1], 0);
    });
    let kept = switch(&mut p, t, a).kept;
    let all = p.track(t).unwrap();
    assert!(
        all.clips
            .iter()
            .chain(all.version_midi())
            .flat_map(|c| &c.takes)
            .any(|take| take.notes.iter().any(|n| n.pitch == 48)),
        "{kept:?}"
    );
}

fn seeds() -> u64 {
    std::env::var("OVERDAW_SEEDS")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(200)
}

/// Whether a version has the take of `clip` as a lone one. Lone takes stay as
/// they are now.
fn alone(p: &Project, clip: &Clip) -> bool {
    p.tracks
        .iter()
        .flat_map(|t| t.version_midi())
        .any(|c| c.takes.is_empty() && clip.recordings().any(|r| c.recordings().any(|o| o == r)))
}

/// Random sessions: whatever was done in between, a version sounds as it was
/// saved, and every note ever played is still on the track or in a version.
#[test]
fn any_session_brings_a_version_back_exactly() {
    for seed in 0..seeds() {
        let state = Cell::new(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let pick = |n: u64| {
            let mut x = state.get();
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            state.set(x);
            (x >> 8) % n
        };
        let (mut p, t) = session();
        let mut saved: Vec<(u64, Heard)> = Vec::new();
        // Pitches of takes and overdubs, each used once.
        let mut pitch = 40_u8;
        let mut deleted: HashSet<u8> = HashSet::new();
        for _ in 0..2 {
            pitch += 1;
            play(&mut p, t, pitch, 0, 8);
        }
        for step in 0..30 {
            let count = clips(&p, t).len() as u64;
            let clip = clips(&p, t)[pick(count) as usize].clone();
            let context = format!("seed {seed} step {step}");
            match pick(13) {
                0 if pitch < 100 => {
                    pitch += 1;
                    let from = pick(3) * pick(3);
                    let to = if pick(3) == 0 { from + 2 } else { 8 };
                    edit(&mut p, |p| {
                        play(p, t, pitch, from, to.max(from + 1));
                    });
                }
                1..=3 => {
                    let from = pick(7);
                    let to = from + 1 + pick(8 - from);
                    let take = pick(5) as usize;
                    edit(&mut p, |p| swipe(p, t, take, from, to));
                }
                4 if clip.takes.len() > 1 => {
                    let cut = clip.start_tick + pick(clip.length_ticks.max(2));
                    edit(&mut p, |p| {
                        p.split_midi_clip(t, clip.id, cut);
                    });
                }
                5 if clip.takes.len() > 1 && clip.length_ticks > BAR / 2 => {
                    edit(&mut p, |p| {
                        p.trim_clip_left(t, clip.id, clip.start_tick + pick(BAR / 4));
                    });
                }
                6 if clip.takes.len() > 1 => {
                    edit(&mut p, |p| {
                        p.move_clip(t, clip.id, clip.start_tick + pick(200));
                    });
                }
                7 if clip.takes.len() > 1 && pitch < 100 => {
                    pitch += 1;
                    edit(&mut p, |p| {
                        p.add_note(t, clip.id, pitch, 100, pick(clip.length_ticks), 10);
                    });
                }
                8 if clip.takes.len() > 1 => {
                    let index = pick(clip.takes.len().max(1) as u64) as usize;
                    edit(&mut p, |p| {
                        p.set_midi_clip_take(t, clip.id, index);
                    });
                }
                9 if clip.takes.len() > 1 && !alone(&p, &clip) && pick(3) == 0 => {
                    // The one way to drop takes on purpose.
                    for takes in [&clip.takes, &clip.trimmed_takes] {
                        let others = takes.iter().enumerate();
                        let others = others.filter(|(i, _)| *i != clip.active_take);
                        deleted.extend(others.flat_map(|(_, t)| &t.notes).map(|n| n.pitch));
                    }
                    edit(&mut p, |p| {
                        p.clip_mut(t, clip.id).unwrap().flatten_takes();
                    });
                }
                10 if saved.len() < 20 => {
                    if let Ok(id) = p.save_take_version(t, &format!("V{step}")) {
                        saved.push((id, heard(&p, t)));
                    }
                }
                11 | 12 if !saved.is_empty() => {
                    let (id, sound) = &saved[pick(saved.len() as u64) as usize];
                    p = reopen(&p);
                    let before = p.clone();
                    match p.switch_take_version(t, *id, |_| false) {
                        Ok(_) => {}
                        Err(error) => {
                            assert_eq!(
                                error,
                                TakeVersionError::Refused(midi::UNSAVED_AND_FULL),
                                "{context}"
                            );
                            assert_eq!(p, before);
                            continue;
                        }
                    }
                    checked(&p);
                    let now = heard(&p, t);
                    // Recordings in parts that were silent stay.
                    let mut kept = now.clone();
                    let known: HashSet<u8> = sound.0.iter().map(|n| n.2).collect();
                    kept.0.retain(|n| known.contains(&n.2));
                    assert_eq!(kept.0, sound.0, "{context}");
                    let added: Vec<_> = now.0.iter().filter(|n| !known.contains(&n.2)).collect();
                    for note in &added {
                        let over = sound
                            .0
                            .iter()
                            .filter(|n| n.0 / BAR == note.0 / BAR && n.2 > 40)
                            .count();
                        assert_eq!(over, 0, "{context}: {note:?} over the version");
                    }
                    if added.is_empty() {
                        assert_eq!(now.1, sound.1, "{context}");
                    }
                    assert_eq!(p.playing_take_version(t), Some((*id, false)), "{context}");
                }
                _ => {}
            }
            let row = p.track(t).unwrap();
            let all: HashSet<u8> = row
                .clips
                .iter()
                .chain(row.version_midi())
                .flat_map(|c| {
                    c.notes.iter().chain(&c.trimmed_notes).chain(
                        c.takes
                            .iter()
                            .chain(&c.trimmed_takes)
                            .flat_map(|t| &t.notes),
                    )
                })
                .map(|n| n.pitch)
                .collect();
            for played in 41..=pitch {
                assert!(
                    all.contains(&played) || deleted.contains(&played),
                    "{context}: pitch {played} is gone"
                );
            }
        }
    }
}

/// Random sessions with linked copies on two tracks: every part that a
/// version has sounds as it was saved, and linked copies are alike.
#[test]
fn any_session_with_linked_copies_brings_a_version_back() {
    for seed in 0..seeds() {
        let state = Cell::new(seed.wrapping_mul(0xD134_2543_DE82_EF95) | 1);
        let pick = |n: u64| {
            let mut x = state.get();
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            state.set(x);
            (x >> 8) % n
        };
        let (mut p, t) = session();
        let layer = p.add_track("Layer").unwrap();
        for pitch in [41, 42] {
            play(&mut p, t, pitch, 0, 4);
        }
        // Parts are four bars, in eight places.
        let place = |p: &Project, track: u64, n: u64| {
            let song = heard(p, track).0;
            let notes = song.into_iter().filter(|x| x.0 / (4 * BAR) == n);
            notes.collect::<Vec<_>>()
        };
        let mut saved = Vec::new();
        let mut pitch = 42;
        for step in 0..30 {
            let context = format!("seed {seed} step {step}");
            let count = clips(&p, t).len() as u64;
            assert!(count > 0, "{context}: no clips left");
            let clip = clips(&p, t)[pick(count) as usize].clone();
            let at = clip.start_tick / (4 * BAR);
            match pick(10) {
                0 | 1 => {
                    let track = if pick(3) == 0 { layer } else { t };
                    let to = pick(8);
                    let free = !p
                        .track(track)
                        .unwrap()
                        .clips
                        .iter()
                        .any(|c| c.start_tick / (4 * BAR) == to);
                    if free && clip.length_ticks == 4 * BAR {
                        edit(&mut p, |p| {
                            let at = to * 4 * BAR;
                            let copy = p
                                .place_timeline_clip(
                                    t,
                                    TimelineClip::Midi(clip.id),
                                    track,
                                    at,
                                    ClipPlacement::Copy,
                                )
                                .unwrap();
                            if pick(4) > 0 {
                                let _ = p.link_phrases(&[clip.id, copy]);
                            }
                        });
                    }
                }
                2 => {
                    let index = pick(clip.takes.len().max(1) as u64) as usize;
                    edit(&mut p, |p| {
                        p.set_midi_clip_take(t, clip.id, index);
                    });
                }
                3 => {
                    let from = at * 4 + pick(3);
                    edit(&mut p, |p| swipe(p, t, pick(3) as usize, from, from + 1));
                }
                4 if pitch < 100 => {
                    pitch += 1;
                    edit(&mut p, |p| {
                        play(p, t, pitch, at * 4, at * 4 + 4);
                    });
                }
                5 if pitch < 100 => {
                    pitch += 1;
                    let (track, clip) = match p.track(layer).unwrap().clips.first() {
                        Some(c) if pick(2) == 0 => (layer, c.id),
                        _ => (t, clip.id),
                    };
                    edit(&mut p, |p| {
                        p.add_note(track, clip, pitch, 100, pick(BAR), 10);
                    });
                }
                6 if saved.len() < 12 => {
                    if let Ok(id) = p.save_take_version(t, &format!("V{step}")) {
                        let mut places: Vec<u64> = clips(&p, t)
                            .iter()
                            .map(|c| c.start_tick / (4 * BAR))
                            .collect();
                        places.dedup();
                        let sound: Vec<_> = places.iter().map(|&n| (n, place(&p, t, n))).collect();
                        saved.push((id, sound));
                    }
                }
                7..=9 if !saved.is_empty() => {
                    let (id, sound) = &saved[pick(saved.len() as u64) as usize];
                    p = reopen(&p);
                    let mut result = Ok(SwitchedVersion::default());
                    edit(&mut p, |p| {
                        result = p.switch_take_version(t, *id, |_| false)
                    });
                    if result.is_err() {
                        continue;
                    }
                    // What was recorded where a version is silent stays.
                    for (n, then) in sound.iter().filter(|(_, notes)| !notes.is_empty()) {
                        assert_eq!(&place(&p, t, *n), then, "{context} place {n}");
                    }
                }
                _ => {}
            }
            for link in p.phrase_links.iter() {
                let copies: Vec<&Clip> = link
                    .clips
                    .iter()
                    .map(|id| {
                        let all = p.tracks.iter().flat_map(|t| &t.clips);
                        all.clone()
                            .find(|c| c.id == *id)
                            .expect("a linked clip exists")
                    })
                    .collect();
                assert!(
                    copies.windows(2).all(|c| c[0].same_phrase(c[1])),
                    "{context}: linked copies differ"
                );
            }
            let all: HashSet<u8> = p
                .tracks
                .iter()
                .flat_map(|t| t.clips.iter().chain(t.version_midi()))
                .flat_map(|c| c.notes.iter().chain(c.takes.iter().flat_map(|t| &t.notes)))
                .map(|n| n.pitch)
                .collect();
            for played in 41..=pitch {
                assert!(all.contains(&played), "{context}: pitch {played} is gone");
            }
        }
    }
}
