use super::*;
use std::cell::Cell;

const BAR: u64 = PPQ as u64 * 4;

/// A track to record on. 120 BPM: one bar is two seconds.
fn session() -> (Project, u64) {
    let mut p = Project::default();
    p.transport.bpm = 120.0;
    let track = p.add_track("Vocal").unwrap();
    (p, track)
}

/// Records `file` over bars `from..to`, as the app does.
fn record(p: &mut Project, track: u64, file: &str, from: u64, to: u64) -> ReplacedClips {
    let clip = p
        .add_audio_clip(track, "Vocal Take", file, from * BAR, (to - from) * BAR)
        .unwrap();
    p.audio_clip_mut(track, clip).unwrap().source_window_secs = Some((to - from) as f64 * 2.0);
    p.replace_audio_under(track, clip)
}

/// Swipes take `take` over bars `from..to`.
fn swipe(p: &mut Project, track: u64, take: usize, from: u64, to: u64) {
    let ids: Vec<u64> = clips(p, track)
        .iter()
        .filter(|c| c.start_tick < to * BAR && c.end_tick() > from * BAR)
        .map(|c| c.id)
        .collect();
    for id in ids {
        p.comp_audio_take_range(track, id, take, from * BAR, to * BAR);
    }
}

fn clips(p: &Project, track: u64) -> &[AudioClip] {
    &p.track(track).unwrap().audio_clips
}

fn switch(p: &mut Project, track: u64, id: u64) -> SwitchedVersion {
    p.switch_take_version(track, id, |_| false).unwrap()
}

/// What can be heard at `tick`, worked out from the clips alone: recording,
/// place in it and level.
fn heard_at(p: &Project, track: u64, tick: u64) -> Vec<(String, i64, i64)> {
    let tempo = p.tempo_map();
    let fade = |tick: i64, anchor: i64, ticks: u64, rising: bool| -> f64 {
        if ticks == 0 {
            return 1.0;
        }
        let into = if rising { tick - anchor } else { anchor - tick };
        (into as f64 / ticks as f64).clamp(0.0, 1.0)
    };
    let mut out: Vec<_> = clips(p, track)
        .iter()
        .filter(|c| !c.muted && c.start_tick <= tick && tick < c.end_tick())
        .map(|c| {
            let level = f64::from(c.gain)
                * fade(
                    tick as i64,
                    c.start_tick as i64 - c.fade_in_offset_ticks as i64,
                    c.fade_in_ticks,
                    true,
                )
                * fade(
                    tick as i64,
                    (c.end_tick() + c.fade_out_offset_ticks) as i64,
                    c.fade_out_ticks,
                    false,
                );
            (
                c.file_path.clone(),
                (c.source_secs_at_tick(tick, &tempo) * 1_000.0 + 0.02).round() as i64,
                (level * 1_000.0).round() as i64,
            )
        })
        .collect();
    out.sort();
    out
}

/// [`heard_at`] through the first 40 bars, between the grid lines.
fn heard_through(p: &Project, track: u64) -> Vec<Vec<(String, i64, i64)>> {
    (0..40 * 16)
        .map(|n| heard_at(p, track, n * BAR / 16 + 7))
        .collect()
}

fn files(p: &Project, track: u64) -> HashSet<String> {
    clips(p, track)
        .iter()
        .flat_map(|c| c.stored_takes())
        .map(|t| t.file_path)
        .collect()
}

fn reopen(p: &Project) -> Project {
    let (p, notes) = Project::from_json_with_report(&p.to_json_pretty().unwrap()).unwrap();
    assert!(notes.is_empty(), "{notes:?}");
    p
}

/// Three takes of eight bars, with take 1 in the first half and 2 after it.
fn built() -> (Project, u64, u64) {
    let (mut p, t) = session();
    for file in ["one.wav", "two.wav", "three.wav"] {
        record(&mut p, t, file, 0, 8);
    }
    swipe(&mut p, t, 0, 0, 4);
    swipe(&mut p, t, 1, 4, 8);
    let a = p.save_take_version(t, "A").unwrap();
    (p, t, a)
}

fn bar(p: &Project, track: u64, bar: u64) -> String {
    let heard = heard_at(p, track, bar * BAR + 100);
    assert_eq!(heard.len(), 1, "one take at a time in bar {bar}: {heard:?}");
    assert_eq!(heard[0].1, (bar * 2_000 + 52) as i64, "in time");
    heard[0].0.clone()
}

#[test]
fn record_pick_save_record_again_and_go_back() {
    let (mut p, t, a) = built();
    let sound_a = heard_through(&p, t);
    assert_eq!(p.playing_take_version(t), Some((a, false)));

    // One more take over the whole vocal joins the other three.
    let replaced = record(&mut p, t, "four.wav", 0, 8);
    assert_eq!((replaced.stacked_takes, replaced.muted), (3, 0));
    assert_eq!(clips(&p, t).len(), 1);
    assert_eq!(clips(&p, t)[0].takes.len(), 4);
    assert_eq!(bar(&p, t, 2), "four.wav");
    assert_eq!(p.playing_take_version(t), Some((a, true)));
    assert_eq!(
        p.track(t).unwrap().take_versions.saved.len(),
        1,
        "A already keeps the old choices"
    );

    swipe(&mut p, t, 2, 0, 2);
    swipe(&mut p, t, 0, 6, 8);
    assert_eq!(p.next_take_version_name(t), "B");
    let b = p.save_take_version(t, "B").unwrap();
    let sound_b = heard_through(&p, t);

    p = reopen(&p);
    assert_eq!(p.playing_take_version(t), Some((b, false)));
    assert_eq!(switch(&mut p, t, a), SwitchedVersion::default());
    assert_eq!(heard_through(&p, t), sound_a);
    assert_eq!(p.playing_take_version(t), Some((a, false)));
    for clip in clips(&p, t) {
        let files: Vec<_> = clip.takes.iter().map(|t| t.file_path.as_str()).collect();
        assert_eq!(files, ["one.wav", "two.wav", "three.wav", "four.wav"]);
    }
    switch(&mut p, t, b);
    assert_eq!(heard_through(&p, t), sound_b);
    // The newer take can be chosen while A plays.
    switch(&mut p, t, a);
    swipe(&mut p, t, 3, 1, 2);
    assert_eq!(bar(&p, t, 1), "four.wav");
    assert_eq!(p.playing_take_version(t), Some((a, true)));
    swipe(&mut p, t, 0, 1, 2);
    assert_eq!(
        p.playing_take_version(t),
        Some((a, false)),
        "choosing the same takes again is the same version, whatever the cuts"
    );
}

#[test]
fn recording_over_an_unsaved_comp_keeps_its_choices() {
    let (mut p, t, a) = built();
    p.delete_take_version(t, a);
    assert_eq!(p.playing_take_version(t), None);
    let sound = heard_through(&p, t);
    record(&mut p, t, "four.wav", 0, 8);
    let versions = &p.track(t).unwrap().take_versions;
    assert_eq!(versions.saved.len(), 1);
    assert_eq!(versions.saved[0].name, "Before take 4");
    let id = versions.saved[0].id;
    assert_eq!(p.playing_take_version(t), None, "the new take plays");
    switch(&mut p, t, id);
    assert_eq!(heard_through(&p, t), sound);
}

#[test]
fn a_punch_in_joins_the_lanes_where_it_was_sung() {
    let (mut p, t, a) = built();
    let sound = heard_through(&p, t);
    record(&mut p, t, "punch.wav", 3, 5);
    assert_eq!(heard_at(&p, t, 3 * BAR + 100)[0].0, "punch.wav");
    let b = p.save_take_version(t, "B").unwrap();
    let sound_b = heard_through(&p, t);
    switch(&mut p, t, a);
    assert_eq!(heard_through(&p, t), sound);
    for clip in clips(&p, t) {
        let sung = clip.start_tick >= 3 * BAR && clip.end_tick() <= 5 * BAR;
        assert_eq!(
            clip.takes.iter().any(|t| t.file_path == "punch.wav"),
            sung,
            "{} to {}",
            clip.start_tick,
            clip.end_tick()
        );
        assert!(!clip.muted);
    }
    switch(&mut p, t, b);
    assert_eq!(heard_through(&p, t), sound_b);
}

#[test]
fn renamed_reordered_and_deleted_takes_do_not_matter() {
    let (mut p, t, a) = built();
    let sound = heard_through(&p, t);
    for clip in &mut p.track_mut(t).unwrap().audio_clips {
        clip.takes.reverse();
        clip.active_take = 2 - clip.active_take;
        for take in &mut clip.takes {
            take.name = "Renamed".to_owned();
        }
    }
    p.sync_active_takes();
    assert_eq!(p.playing_take_version(t), Some((a, false)));
    swipe(&mut p, t, 0, 0, 8);
    assert_eq!(bar(&p, t, 1), "three.wav");
    switch(&mut p, t, a);
    assert_eq!(heard_through(&p, t), sound);

    // Flatten to a take A does not use: A still has its recordings.
    swipe(&mut p, t, 0, 0, 8);
    for clip in &mut p.track_mut(t).unwrap().audio_clips {
        clip.takes.clear();
        clip.active_take = 0;
    }
    let listed: HashSet<&str> = p.track(t).unwrap().all_media_paths().collect();
    assert!(listed.contains("one.wav") && listed.contains("two.wav"));
    switch(&mut p, t, a);
    assert_eq!(heard_through(&p, t), sound);
    assert!(clips(&p, t).iter().all(|c| c.takes.len() == 3));
}

#[test]
fn edges_fades_levels_and_gaps_belong_to_the_version() {
    let (mut p, t, a) = built();
    let plain = heard_through(&p, t);
    // B: split, a deleted breath, a trim, a crossfade, a level and a nudge.
    let first = clips(&p, t)[0].id;
    let pieces = p.split_audio_clip(t, first, 2 * BAR).unwrap();
    assert_eq!(p.playing_take_version(t), Some((a, false)), "a cut alone");
    let breath = p.split_audio_clip(t, pieces[1], 3 * BAR).unwrap();
    p.delete_audio_clip(t, breath[0]);
    p.trim_audio_clip_start(t, pieces[0], BAR / 2).unwrap();
    let last = clips(&p, t).last().unwrap().id;
    {
        let clip = p.audio_clip_mut(t, last).unwrap();
        clip.fade_in_ticks = 480;
        clip.gain = 0.5;
    }
    p.move_audio_clip(t, last, 4 * BAR + 60);
    p.audio_clip_mut(t, breath[1]).unwrap().fade_out_ticks = 480;
    assert_eq!(p.playing_take_version(t), Some((a, true)));
    let b = p.save_take_version(t, "B").unwrap();
    let edited = heard_through(&p, t);
    assert_ne!(edited, plain);
    for _ in 0..2 {
        switch(&mut p, t, a);
        assert_eq!(heard_through(&p, t), plain);
        switch(&mut p, t, b);
        assert_eq!(heard_through(&p, t), edited);
        p = reopen(&p);
    }
    assert!(clips(&p, t).len() < 12, "switching does not pile up cuts");
}

#[test]
fn a_moved_vocal_takes_its_versions_along_and_a_copy_stays() {
    let (mut p, t, a) = built();
    swipe(&mut p, t, 2, 1, 2);
    let b = p.save_take_version(t, "B").unwrap();
    let ids: Vec<(u64, u64)> = clips(&p, t).iter().map(|c| (c.id, c.start_tick)).collect();
    for &(id, start) in &ids {
        assert!(p.move_audio_clip(t, id, start + 8 * BAR));
    }
    assert_eq!(p.playing_take_version(t), Some((b, false)));
    switch(&mut p, t, a);
    assert!(heard_at(&p, t, 100).is_empty());
    assert_eq!(heard_at(&p, t, 9 * BAR + 100)[0].0, "one.wav");
    assert_eq!(heard_at(&p, t, 13 * BAR + 100)[0].0, "two.wav");

    // A copy later in the song keeps its own choices.
    let copies: Vec<u64> = clips(&p, t)
        .iter()
        .map(|c| (c.id, c.start_tick))
        .collect::<Vec<_>>()
        .into_iter()
        .map(|(id, start)| {
            p.place_timeline_clip(
                t,
                TimelineClip::Audio(id),
                t,
                start + 16 * BAR,
                ClipPlacement::Copy,
            )
            .unwrap()
        })
        .collect();
    switch(&mut p, t, b);
    assert_eq!(heard_at(&p, t, 9 * BAR + 100)[0].0, "three.wav");
    assert_eq!(heard_at(&p, t, 25 * BAR + 100)[0].0, "one.wav");
    assert!(copies.iter().all(|&id| p.audio_clip(t, id).is_some()));
}

#[test]
fn moving_the_vocal_to_another_track_moves_its_versions() {
    let (mut p, t, a) = built();
    let other = p.add_track("Lead").unwrap();
    let before = p.clone();
    let ids: Vec<(u64, u64)> = clips(&p, t).iter().map(|c| (c.id, c.start_tick)).collect();
    let mv = |p: &mut Project, (id, start): (u64, u64)| {
        p.place_timeline_clip(
            t,
            TimelineClip::Audio(id),
            other,
            start,
            ClipPlacement::Move,
        )
        .unwrap();
    };
    // Only part of it: the version stays, and says where the rest is.
    mv(&mut p, ids[0]);
    p.carry_take_versions(&before);
    let partial = p.clone();
    swipe(&mut p, t, 2, 4, 8);
    switch(&mut p, t, a);
    assert_eq!(p.track(t).unwrap().take_versions.saved.len(), 1);

    let mut p = partial;
    mv(&mut p, ids[1]);
    p.carry_take_versions(&before);
    assert!(p.track(t).unwrap().take_versions.saved.is_empty());
    assert_eq!(p.playing_take_version(other), Some((a, false)));

    // With no edit funnel in between, switching refuses and names the track.
    let mut p = before;
    for id in ids {
        mv(&mut p, id);
    }
    let same = p.clone();
    assert_eq!(
        p.switch_take_version(t, a, |_| false),
        Err(TakeVersionError::Missing(vec![MissingPart {
            start: 0,
            end: 8 * BAR,
            reason: MissingReason::OtherTrack("Lead".into()),
        }]))
    );
    assert_eq!(p, same);
}

#[test]
fn a_deleted_vocal_comes_back_and_a_missing_file_stops_the_switch() {
    let (mut p, t, a) = built();
    let sound = heard_through(&p, t);
    swipe(&mut p, t, 2, 0, 8);
    let before = p.clone();
    let missing = p.switch_take_version(t, a, |file| file == "two.wav");
    assert_eq!(
        missing,
        Err(TakeVersionError::Missing(vec![MissingPart {
            start: 4 * BAR,
            end: 8 * BAR,
            reason: MissingReason::File("two.wav".into()),
        }]))
    );
    assert_eq!(p, before, "nothing is half switched");

    p.track_mut(t).unwrap().audio_clips.clear();
    let outcome = switch(&mut p, t, a);
    assert_eq!(outcome.brought_back, [(0, 8 * BAR)]);
    assert_eq!(heard_through(&p, t), sound);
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
        p.set_tempo_map(100.0, vec![]).unwrap();
        assert!(p.delete_time(0, BAR));
        p.move_section(8 * BAR, 9 * BAR, 0).unwrap();
        assert!(p.insert_time(0, 2 * BAR));
    }
    assert_eq!(p.playing_take_version(t), Some((b, false)));
    assert_eq!(as_a.playing_take_version(t), Some((a, false)));
    switch(&mut p, t, a);
    assert_eq!(heard_through(&p, t), heard_through(&as_a, t));
}

#[test]
fn linked_microphones_switch_together_or_not_at_all() {
    let (mut p, close) = session();
    let room = p.add_track("Room").unwrap();
    for file in ["1", "2", "3"] {
        for (track, mic) in [(close, "close"), (room, "room")] {
            record(&mut p, track, &format!("{mic}{file}.wav"), 0, 4);
        }
    }
    for track in [close, room] {
        p.track_mut(track).unwrap().edit_group = 1;
    }
    for track in [close, room] {
        swipe(&mut p, track, 0, 0, 2);
    }
    let a = p.save_take_version(room, "A").unwrap();
    // One pass on both microphones, placed one after the other.
    for (track, mic) in [(close, "close"), (room, "room")] {
        record(&mut p, track, &format!("{mic}4.wav"), 0, 4);
    }
    assert_eq!(p.playing_take_version(close), Some((a, true)));
    assert_eq!(p.track(room).unwrap().take_versions.saved.len(), 1);
    switch(&mut p, close, a);
    for (track, mic) in [(close, "close"), (room, "room")] {
        assert_eq!(bar(&p, track, 1), format!("{mic}1.wav"));
        assert_eq!(bar(&p, track, 3), format!("{mic}3.wav"));
        for clip in clips(&p, track) {
            assert!(p.linked_audio_members(track, clip.id).is_some());
        }
    }
    let before = p.clone();
    swipe(&mut p, close, 1, 0, 1);
    assert!(
        p.save_take_version(close, "B").is_err(),
        "microphones out of step"
    );
    p = before.clone();
    assert!(
        p.switch_take_version(close, a, |f| f == "room1.wav")
            .is_err()
    );
    assert_eq!(p, before);
    p.rename_take_version(close, a, "Chorus").unwrap();
    assert_eq!(p.track(room).unwrap().take_versions.saved[0].name, "Chorus");
    assert!(p.delete_take_version(room, a));
    assert!(p.track(close).unwrap().take_versions.saved.is_empty());

    // An unsaved comp on both is kept once, on both.
    for track in [close, room] {
        swipe(&mut p, track, 1, 0, 1);
    }
    for (track, mic) in [(close, "close"), (room, "room")] {
        record(&mut p, track, &format!("{mic}5.wav"), 0, 4);
        assert_eq!(clips(&p, track).len(), 1);
        assert_eq!(clips(&p, track)[0].takes.len(), 5);
    }
    let kept = |t| p.track(t).unwrap().take_versions.saved.clone();
    assert_eq!((kept(close).len(), kept(room).len()), (1, 1));
    assert_eq!(kept(close)[0].id, kept(room)[0].id);
}

#[test]
fn warped_stretched_and_repeated_takes_come_back_as_they_were() {
    // Loop recording: every pass in one file, 4 s apart.
    let (mut p, t) = session();
    let clip = p.add_audio_clip(t, "Loop", "loop.wav", 0, 2 * BAR).unwrap();
    {
        let clip = p.audio_clip_mut(t, clip).unwrap();
        clip.takes = (0..3)
            .map(|n| AudioTake {
                name: format!("Take {}", n + 1),
                file_path: "loop.wav".into(),
                offset_secs: f64::from(n) * 4.0,
                recording_gaps: vec![],
                recording_errors: 0,
            })
            .collect();
        clip.active_take = 1;
        clip.offset_secs = 4.0;
        clip.source_window_secs = Some(4.0);
    }
    let mut kinds: Vec<Project> = vec![p.clone()];
    let mut looped = p.clone();
    assert!(looped.set_audio_clip_looped(t, clip, true));
    assert!(looped.resize_audio_clip(t, clip, 8 * BAR));
    kinds.push(looped);
    let mut warped = p.clone();
    warped.audio_clip_mut(t, clip).unwrap().warp_markers = vec![WarpMarker {
        offset_ticks: BAR,
        source_secs: 6.3,
    }];
    kinds.push(warped);
    let mut follows = p.clone();
    let tempo = follows.tempo_map();
    let c = follows.audio_clip_mut(t, clip).unwrap();
    c.set_follow_tempo(true, &tempo);
    c.pitch_semitones = 2;
    kinds.push(follows);
    for (kind, mut p) in kinds.into_iter().enumerate() {
        let a = p.save_take_version(t, "A").unwrap();
        let sound = heard_through(&p, t);
        assert_eq!(p.playing_take_version(t), Some((a, false)), "kind {kind}");
        swipe(&mut p, t, 2, 1, 2);
        assert_eq!(p.playing_take_version(t), Some((a, true)), "kind {kind}");
        let b = p.save_take_version(t, "B").unwrap();
        let sound_b = heard_through(&p, t);
        for _ in 0..2 {
            p = reopen(&p);
            switch(&mut p, t, a);
            assert_eq!(heard_through(&p, t), sound, "kind {kind}");
            assert!(clips(&p, t).iter().all(|c| c.takes.len() == 3));
            switch(&mut p, t, b);
            assert_eq!(heard_through(&p, t), sound_b, "kind {kind}");
        }
        // Whole, by eight bars: the versions follow.
        let ids: Vec<_> = clips(&p, t).iter().map(|c| (c.id, c.start_tick)).collect();
        for (id, start) in ids {
            p.move_audio_clip(t, id, start + 8 * BAR);
        }
        switch(&mut p, t, a);
        for at in 0..32 {
            let at = at * BAR / 4 + 7;
            let old = &sound[(at / (BAR / 16)) as usize];
            assert_eq!(&heard_at(&p, t, at + 8 * BAR), old, "kind {kind} at {at}");
        }
    }
}

#[test]
fn a_recording_that_could_not_join_the_takes_is_muted_not_lost() {
    let (mut p, t, _) = built();
    // A comp that follows the tempo cannot share a take list with it.
    let tempo = p.tempo_map();
    for clip in &mut p.track_mut(t).unwrap().audio_clips {
        clip.set_follow_tempo(true, &tempo);
    }
    let a = p.save_take_version(t, "Stretched").unwrap();
    let sound = heard_through(&p, t);
    assert_eq!(record(&mut p, t, "four.wav", 0, 8).muted, 2);
    let b = p.save_take_version(t, "New").unwrap();
    let sound_b = heard_through(&p, t);
    p = reopen(&p);
    assert_eq!(switch(&mut p, t, a).muted, 1);
    assert_eq!(heard_through(&p, t), sound);
    assert!(files(&p, t).contains("four.wav"));
    switch(&mut p, t, b);
    assert_eq!(heard_through(&p, t), sound_b);
}

#[test]
fn one_take_through_a_verse_and_a_built_chorus_joins_both() {
    let (mut p, t) = session();
    record(&mut p, t, "verse.wav", 0, 4);
    for file in ["one.wav", "two.wav"] {
        record(&mut p, t, file, 4, 8);
    }
    swipe(&mut p, t, 0, 4, 6);
    // A level and a crossfade do not keep the comp out of the lanes.
    let ids: Vec<u64> = clips(&p, t).iter().map(|c| c.id).collect();
    p.audio_clip_mut(t, ids[1]).unwrap().gain = 0.7;
    p.audio_clip_mut(t, ids[2]).unwrap().fade_in_ticks = 240;
    let a = p.save_take_version(t, "A").unwrap();
    let sound = heard_through(&p, t);
    let replaced = record(&mut p, t, "whole.wav", 0, 8);
    assert_eq!((replaced.stacked_takes, replaced.muted), (2, 0));
    for bar_no in 0..8 {
        assert_eq!(bar(&p, t, bar_no), "whole.wav");
    }
    let lanes: Vec<Vec<String>> = clips(&p, t)
        .iter()
        .map(|c| c.takes.iter().map(|t| t.file_path.clone()).collect())
        .collect();
    assert_eq!(
        lanes,
        [
            vec!["verse.wav", "whole.wav"],
            vec!["one.wav", "two.wav", "whole.wav"]
        ]
    );
    switch(&mut p, t, a);
    assert_eq!(heard_through(&p, t), sound);
    assert!(clips(&p, t).iter().all(|c| !c.muted));
    swipe(&mut p, t, 1, 0, 2);
    assert_eq!(bar(&p, t, 1), "whole.wav");
}

#[test]
fn a_duplicated_track_has_its_own_versions() {
    let (mut p, t, a) = built();
    let copy = p.duplicate_track(t).unwrap();
    assert_eq!(p.playing_take_version(copy), Some((a, false)));
    swipe(&mut p, copy, 2, 0, 8);
    let original = p.track(t).unwrap().clone();
    switch(&mut p, copy, a);
    p.delete_take_version(copy, a);
    assert_eq!(*p.track(t).unwrap(), original);
    let mut ids: Vec<u64> = p
        .tracks
        .iter()
        .flat_map(|t| t.audio_clips.iter().map(|c| c.id))
        .collect();
    let count = ids.len();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), count, "every clip keeps its own ID");
}

#[test]
fn frozen_tracks_names_and_limits_are_refused_without_a_change() {
    let (mut p, t, a) = built();
    for name in ["", "  ", "A"] {
        assert!(p.save_take_version(t, name).is_err());
    }
    let b = p.save_take_version(t, "B").unwrap();
    assert!(p.rename_take_version(t, b, "A").is_err());
    p.rename_take_version(t, b, "Softer").unwrap();
    for n in 2..MAX_TAKE_VERSIONS {
        p.save_take_version(t, &format!("V{n}")).unwrap();
    }
    assert!(p.save_take_version(t, "One more").is_err());
    let frozen = clips(&p, t)[0].clone();
    p.track_mut(t).unwrap().frozen = Some(frozen);
    let before = p.clone();
    assert!(p.switch_take_version(t, a, |_| false).is_err());
    assert!(p.save_take_version(t, "Frozen").is_err());
    assert!(!p.can_save_take_version(t));
    assert_eq!(p, before);

    let (mut p, t) = session();
    assert!(p.save_take_version(t, "A").is_err());
    record(&mut p, t, "one.wav", 0, 4);
    assert!(p.save_take_version(t, "A").is_err(), "one take, no choice");
}

#[test]
fn songs_without_versions_are_written_as_before() {
    let (mut p, t, a) = built();
    let with = p.to_json_pretty().unwrap();
    assert!(with.contains("take_versions"));
    p.delete_take_version(t, a);
    assert!(!p.to_json_pretty().unwrap().contains("take_versions"));
}

/// Random sessions: whatever was done in between, a version sounds as it was
/// saved, no recording leaves the track, and nothing plays twice.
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
        let mut takes = 0;
        let mut saved = Vec::new();
        for _ in 0..2 {
            takes += 1;
            record(&mut p, t, &format!("t{takes}.wav"), 0, 8);
        }
        for step in 0..30 {
            let count = clips(&p, t).len() as u64;
            let clip = (count > 0).then(|| clips(&p, t)[pick(count) as usize].clone());
            match (pick(12), clip) {
                (0, _) => {
                    takes += 1;
                    let from = pick(3) * pick(3);
                    let to = if pick(3) == 0 { from + 2 } else { 8 };
                    record(&mut p, t, &format!("t{takes}.wav"), from, to.max(from + 1));
                }
                (1..=3, _) => {
                    let from = pick(7);
                    let to = from + 1 + pick(8 - from);
                    swipe(&mut p, t, pick(takes) as usize, from, to);
                }
                (4, Some(c)) => {
                    let cut = c.start_tick + pick(c.length_ticks.max(2));
                    p.split_audio_clip(t, c.id, cut);
                }
                (5, Some(c)) => {
                    let clip = p.audio_clip_mut(t, c.id).unwrap();
                    clip.fade_in_ticks = pick(900);
                    clip.fade_in_offset_ticks = 0;
                    clip.fade_in_sliced = false;
                    clip.clamp_fades();
                }
                (6, Some(c)) => {
                    let clip = p.audio_clip_mut(t, c.id).unwrap();
                    clip.fade_out_ticks = pick(900);
                    clip.fade_out_offset_ticks = 0;
                    clip.fade_out_sliced = false;
                    clip.clamp_fades();
                }
                (7, Some(c)) if c.length_ticks > BAR / 2 => {
                    p.trim_audio_clip_start(t, c.id, c.start_tick + pick(BAR / 4));
                }
                (8, Some(c)) => {
                    p.move_audio_clip(t, c.id, c.start_tick + pick(200));
                }
                (9, Some(c)) if count > 3 => {
                    // Deleting a clip is the one way to drop its takes.
                    let others = clips(&p, t)
                        .iter()
                        .filter(|o| o.id != c.id)
                        .flat_map(|o| o.stored_takes())
                        .map(|t| t.file_path)
                        .collect::<HashSet<_>>();
                    if c.stored_takes()
                        .iter()
                        .all(|t| others.contains(&t.file_path))
                    {
                        p.delete_audio_clip(t, c.id);
                    }
                }
                (10, _) if saved.len() < 20 => {
                    if let Ok(id) = p.save_take_version(t, &format!("V{step}")) {
                        saved.push((id, heard_through(&p, t)));
                    }
                }
                (11, _) if !saved.is_empty() => {
                    let (id, sound) = &saved[pick(saved.len() as u64) as usize];
                    let had = files(&p, t);
                    p = reopen(&p);
                    switch(&mut p, t, *id);
                    let now = heard_through(&p, t);
                    let known: HashSet<&String> = sound.iter().flatten().map(|h| &h.0).collect();
                    // A later recording in a part that was silent stays.
                    let is_added = |h: &(String, i64, i64)| {
                        let sung = now.iter().zip(sound).filter(|(now, _)| {
                            now.iter().any(|x| x.0 == h.0) && !known.contains(&h.0)
                        });
                        let (alone, over): (Vec<_>, Vec<_>) =
                            sung.partition(|(_, then)| then.is_empty());
                        alone.len() > over.len() * 10
                    };
                    for (n, (heard, then)) in now.iter().zip(sound).enumerate() {
                        let mut kept = heard.clone();
                        if heard != then {
                            kept.retain(|h| !is_added(h));
                        }
                        assert_eq!(&kept, then, "seed {seed} step {step} at 1/16 {n}");
                    }
                    assert!(files(&p, t).is_superset(&had), "seed {seed} step {step}");
                    assert_eq!(
                        p.playing_take_version(t).map(|(_, changed)| changed),
                        Some(false),
                        "seed {seed} step {step}"
                    );
                }
                _ => {}
            }
        }
    }
}

fn seeds() -> u64 {
    std::env::var("OVERDAW_SEEDS")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(300)
}

#[test]
fn a_whole_copy_does_not_draw_a_cut_version_away() {
    let (mut p, t) = session();
    for file in ["one.wav", "two.wav"] {
        record(&mut p, t, file, 0, 8);
    }
    swipe(&mut p, t, 0, 1, 2);
    let a = p.save_take_version(t, "A").unwrap();
    let sound = heard_through(&p, t);
    // One take through the whole part, copied to a later chorus.
    record(&mut p, t, "four.wav", 0, 8);
    let whole = clips(&p, t)[0].id;
    for bar in [16, 24] {
        p.place_timeline_clip(
            t,
            TimelineClip::Audio(whole),
            t,
            bar * BAR,
            ClipPlacement::Copy,
        )
        .unwrap();
    }
    switch(&mut p, t, a);
    for (n, (now, then)) in heard_through(&p, t).iter().zip(&sound).enumerate() {
        if n < 8 * 16 {
            assert_eq!(now, then, "at 1/16 {n}");
        }
    }
    assert_eq!(heard_at(&p, t, 17 * BAR)[0].0, "four.wav");
}

#[test]
fn a_copy_does_not_draw_a_shortened_part_away() {
    let (mut p, t) = session();
    for file in ["one.wav", "two.wav"] {
        record(&mut p, t, file, 0, 8);
    }
    let first = clips(&p, t)[0].id;
    let a = p.save_take_version(t, "A").unwrap();
    let sound = heard_through(&p, t);
    p.place_timeline_clip(
        t,
        TimelineClip::Audio(first),
        t,
        16 * BAR,
        ClipPlacement::Copy,
    )
    .unwrap();
    assert!(p.trim_audio_clip_start(t, first, BAR).is_some());
    switch(&mut p, t, a);
    assert_eq!(heard_through(&p, t)[..8 * 16], sound[..8 * 16]);
}

#[test]
fn a_copy_right_after_the_part_goes_on_playing() {
    let (mut p, t) = session();
    record(&mut p, t, "one.wav", 0, 4);
    record(&mut p, t, "two.wav", 0, 4);
    let a = p.save_take_version(t, "A").unwrap();
    record(&mut p, t, "three.wav", 0, 4);
    let last = clips(&p, t)[0].id;
    p.place_timeline_clip(
        t,
        TimelineClip::Audio(last),
        t,
        4 * BAR,
        ClipPlacement::Copy,
    )
    .unwrap();
    switch(&mut p, t, a);
    assert_eq!(heard_at(&p, t, BAR)[0].0, "two.wav");
    assert_eq!(heard_at(&p, t, 5 * BAR)[0].0, "three.wav");
}

#[test]
fn a_later_copy_of_a_short_take_keeps_its_own_choice() {
    for len in [BEAT as u64 / 4, BEAT as u64, BAR] {
        let (mut p, t) = session();
        let start = BAR;
        let mut original = 0;
        for file in ["low.wav", "high.wav"] {
            original = p.add_audio_clip(t, "Percussion", file, start, len).unwrap();
            p.replace_audio_under(t, original);
        }
        let version = p.save_take_version(t, "High").unwrap();
        p.comp_audio_take_range(t, original, 0, start, start + len);
        let original = clips(&p, t)[0].id;
        let repeated = p
            .place_timeline_clip(
                t,
                TimelineClip::Audio(original),
                t,
                start + len,
                ClipPlacement::Copy,
            )
            .unwrap();
        let expected_repeat = p.audio_clip(t, repeated).unwrap().clone();
        assert_eq!(heard_at(&p, t, start + len + 1)[0].0, "low.wav");
        switch(&mut p, t, version);
        assert_eq!(heard_at(&p, t, start + 1)[0].0, "high.wav");
        assert_eq!(
            p.audio_clip(t, repeated),
            Some(&expected_repeat),
            "switching one hit must not delete or mute a copied hit that starts after it"
        );
        assert_eq!(heard_at(&p, t, start + len + 1)[0].0, "low.wav");
    }
}

#[test]
fn restoring_comp_keeps_newer_recording_at_its_playing_cursor() {
    for (semitones, second_cursor) in [(12, 4.0), (-12, 1.0), (0, 2.0)] {
        let (mut p, t) = session();
        record(&mut p, t, "copper.wav", 0, 2);
        record(&mut p, t, "cedar.wav", 0, 2);
        let set_pitch = |p: &mut Project| {
            for clip in &mut p.track_mut(t).unwrap().audio_clips {
                clip.stretch_mode = StretchMode::Repitch;
                clip.pitch_semitones = semitones;
            }
        };
        set_pitch(&mut p);
        let whole = p.save_take_version(t, "Whole pass").unwrap();
        swipe(&mut p, t, 0, 1, 2);
        let split = p.save_take_version(t, "Split comp").unwrap();
        switch(&mut p, t, whole);
        record(&mut p, t, "glass.wav", 0, 2);
        set_pitch(&mut p);
        let [pass] = clips(&p, t) else {
            panic!("new capture must be continuous");
        };
        assert_eq!(pass.file_path, "glass.wav");
        let reference =
            Project::audio_unlooped_slice(pass, BAR, 2 * BAR, &p.tempo_map(), pass.id).unwrap();
        assert_eq!(reference.offset_secs, second_cursor);
        p = reopen(&p);
        switch(&mut p, t, split);
        let second = clips(&p, t).iter().find(|c| c.start_tick == BAR).unwrap();
        let third = second
            .takes
            .iter()
            .position(|v| v.file_path == "glass.wav")
            .unwrap();
        let id = second.id;
        assert!(p.set_audio_clip_take(t, id, third));
        assert_eq!(
            p.audio_clip(t, id).unwrap().offset_secs,
            reference.offset_secs,
            "{semitones} semitones"
        );
    }
}

#[test]
fn a_repitched_take_comes_back_in_time_and_in_one_piece() {
    for semitones in [-12, -7, 0, 7, 12] {
        for from in [0, 2] {
            let (mut p, t) = session();
            let set_pitch = |p: &mut Project| {
                for clip in &mut p.track_mut(t).unwrap().audio_clips {
                    clip.stretch_mode = StretchMode::Repitch;
                    clip.pitch_semitones = semitones;
                }
            };
            record(&mut p, t, "copper.wav", from, from + 4);
            record(&mut p, t, "cedar.wav", from, from + 4);
            set_pitch(&mut p);
            let whole = p.save_take_version(t, "Whole").unwrap();
            let saved = clips(&p, t).to_vec();

            // Choosing the same take again in a bar changes nothing heard.
            swipe(&mut p, t, 0, from + 1, from + 2);
            swipe(&mut p, t, 1, from + 1, from + 2);
            assert_eq!(p.playing_take_version(t), Some((whole, false)));

            // A comp of few or many pieces, and back.
            swipe(&mut p, t, 0, from, from + 1);
            let comp = p.save_take_version(t, "Comp").unwrap();
            switch(&mut p, t, whole);
            let placed = |p: &Project| {
                let place = |c: &AudioClip| (c.start_tick, c.length_ticks, c.offset_secs);
                clips(p, t).iter().map(place).collect::<Vec<_>>()
            };
            let original = [(saved[0].start_tick, saved[0].length_ticks, 0.0)];
            assert_eq!(placed(&p), original, "{semitones} semitones");

            // A newer take, comped against an old one, leaves no extra cut.
            record(&mut p, t, "glass.wav", from, from + 4);
            set_pitch(&mut p);
            swipe(&mut p, t, 0, from + 2, from + 4);
            switch(&mut p, t, whole);
            assert_eq!(placed(&p), original, "{semitones} semitones");
            switch(&mut p, t, comp);
            assert_eq!(clips(&p, t)[0].start_tick, from * BAR);
        }
    }
}

#[test]
fn versions_of_stretched_takes_keep_their_place() {
    for mode in [StretchMode::Repitch, StretchMode::Spectral] {
        for (semitones, follow, ratio) in [
            (0, true, 0.8),
            (-12, true, 1.25),
            (-12, false, 1.0),
            (7, true, 1.0),
        ] {
            for (tempo_change, moved) in [(false, 0), (true, 0), (false, 3)] {
                let (mut p, t) = session();
                if tempo_change {
                    p.tempo_points.push(TempoPoint {
                        tick: 2 * BAR,
                        bpm: 90.0,
                    });
                }
                record(&mut p, t, "copper.wav", 0, 4);
                record(&mut p, t, "cedar.wav", 0, 4);
                let length = p.tempo_map().tick_to_seconds(4 * BAR);
                for clip in &mut p.track_mut(t).unwrap().audio_clips {
                    clip.stretch_mode = mode;
                    clip.pitch_semitones = semitones;
                    clip.follow_tempo = follow;
                    clip.source_window_secs = Some(length * ratio);
                }
                // Where everything is once it was all moved by whole bars.
                let placed = |p: &Project, by: u64| {
                    let place = |c: &AudioClip| (c.start_tick + by, c.length_ticks, c.offset_secs);
                    clips(p, t).iter().map(place).collect::<Vec<_>>()
                };
                let whole = p.save_take_version(t, "Whole").unwrap();
                let whole_places = placed(&p, moved * BAR);
                swipe(&mut p, t, 0, 1, 2);
                let comp = p.save_take_version(t, "Comp").unwrap();
                let comp_places = placed(&p, moved * BAR);
                for clip in &mut p.track_mut(t).unwrap().audio_clips {
                    clip.start_tick += moved * BAR;
                }
                let case = format!("{mode:?} {semitones} {follow} {tempo_change} {moved}");
                for _ in 0..2 {
                    switch(&mut p, t, whole);
                    assert_eq!(placed(&p, 0), whole_places, "{case}");
                    switch(&mut p, t, comp);
                    assert_eq!(placed(&p, 0), comp_places, "{case}");
                }
            }
        }
    }
}
