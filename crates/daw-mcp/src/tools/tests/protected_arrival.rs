// What an idea before the protected bars leaves on when they start.
use super::recorded_takes::call;
use super::*;
use crate::tools::preview::Preserve;
use daw_core::MidiControlKind as K;

const BARS: [u64; 2] = [3840, 7680];

/// Bar 1 is free, bar 2 is protected. Each has one clip with one note.
fn song() -> (TestHost, u64, [u64; 2]) {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    let t = h.project.add_track("Lead").unwrap();
    let clips = [0, BARS[0]].map(|start| {
        let c = h.project.add_clip(t, "Phrase", start, 3840).unwrap();
        h.project.add_note(t, c, 64, 90, 0, 1920).unwrap();
        c
    });
    (h, t, clips)
}

fn point(lane: Value, tick: u64, value: i16) -> Value {
    json!({"op":"add","lane":lane,"channel":"track","tick":tick,"value":value})
}

fn idea(h: &mut TestHost, actions: Value) -> Result<Value, String> {
    call(
        h,
        "batch",
        json!({"dry_run":true,"keep_previous":true,"preserve":{"ranges":[BARS]},"actions":actions}),
    )
}

fn express(h: &mut TestHost, t: u64, c: u64, edits: Value) -> Result<Value, String> {
    idea(
        h,
        json!([{"tool":"edit_midi_expression","args":{"track_id":t,"clip_id":c,"edits":edits}}]),
    )
}

/// The protected bars as the export renders them.
fn rendered(p: &Project) -> Vec<f32> {
    let dir = tempfile::tempdir().unwrap();
    let map = p.tempo_map();
    let frames = BARS.map(|tick| map.tick_to_sample(tick, 48_000));
    daw_engine::export::export_comparison(p, &dir.path().join("song.wav"), None, frames)
        .unwrap()
        .1
}

/// Checks an idea written straight into the project, for what the tools have
/// no short way to say.
fn check(original: &Project, edit: impl FnOnce(&mut Project)) -> Result<(), String> {
    let mut idea = original.clone();
    edit(&mut idea);
    let guard: Preserve = serde_json::from_value(json!({"ranges":[BARS]})).unwrap();
    guard
        .check(original, &idea)
        .map_err(|e| crate::protocol::plain_text(&e))
}

fn put(p: &mut Project, (t, c): (u64, u64), kind: K, tick: u64, value: i16, channel: Option<u8>) {
    p.add_control_point_with_channel(t, c, kind, tick, value, channel)
        .unwrap();
}

#[test]
fn a_controller_left_on_before_protected_bars_is_refused_and_one_put_back_is_not() {
    for (lane, rest, audible) in [
        (json!("pitch_bend"), 0, true),
        (json!({"cc":64}), 0, true),
        (json!("channel_pressure"), 0, true),
        (json!({"cc":1}), 0, false),
        (json!({"cc":11}), 127, false),
    ] {
        let (mut h, t, [a, _]) = song();
        let original = h.project.clone();
        let bars = rendered(&original);
        assert!(bars.iter().any(|&x| x != 0.0));
        let left_on = json!([point(lane.clone(), 960, 100)]);
        let message = express(&mut h, t, a, left_on).unwrap_err();
        assert!(message.contains("“Lead”"), "{message}");
        assert!(message.contains("at 100 when the protected bars start at 2.1.1 (tick 3840)"));
        assert!(
            message.contains(&format!("Put it back to {rest} before them.")),
            "{message}"
        );
        assert!(h.preview.is_none());
        assert_eq!(h.project, original);

        // What the refusal asks for works, up to the last tick of the clip.
        // Notes have faded out by the bar line when it is done earlier.
        for tick in [3839, 2400] {
            h.preview = None;
            let back = json!([
                point(lane.clone(), 960, 100),
                point(lane.clone(), tick, rest)
            ]);
            express(&mut h, t, a, back).unwrap();
        }
        let after = h.preview.as_ref().unwrap().projects().1.clone();
        assert!(rendered(&after) == bars, "{lane}");

        // The refusal is about something real on the built-in synth.
        let mut loose = original.clone();
        let kind = after.clip(t, a).unwrap().control_events[0].kind;
        put(&mut loose, (t, a), kind, 960, 100, None);
        assert_eq!(rendered(&loose) != bars, audible, "{lane}");
    }
}

#[test]
fn a_bend_that_returns_before_the_bars_is_free_in_a_clip_that_spans_them() {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    let t = h.project.add_track("Lead").unwrap();
    let c = h.project.add_clip(t, "Phrase", 0, 11520).unwrap();
    for at in [0, 3840, 7680] {
        h.project.add_note(t, c, 64, 90, at, 1920).unwrap();
    }
    let bars = rendered(&h.project);
    let bend = |tick, value| point(json!("pitch_bend"), tick, value);
    for edits in [
        json!([bend(960, 4000)]),
        json!([bend(960, 4000), bend(3841, 0)]),
        json!([bend(960, 4000), bend(3839, 1)]),
        json!([bend(5000, 0)]),
    ] {
        let error = express(&mut h, t, c, edits).unwrap_err();
        assert!(error.contains("protected material"), "{error}");
    }
    let swoop = json!([bend(960, 4000), bend(1900, 0), bend(7680, 4000)]);
    express(&mut h, t, c, swoop).unwrap();
    assert!(rendered(h.preview.as_ref().unwrap().projects().1) == bars);
}

#[test]
fn removing_the_reset_of_a_bend_is_as_audible_as_adding_one() {
    let (mut h, t, [a, _]) = song();
    let bend = |p: &mut Project, tick, value| {
        put(p, (t, a), K::PitchBend, tick, value, None);
        p.clip(t, a).unwrap().control_events.last().unwrap().id
    };
    bend(&mut h.project, 960, 2000);
    let reset = bend(&mut h.project, 1900, 0);
    let remove = json!([{"op":"remove","point_id":reset}]);
    let error = express(&mut h, t, a, remove).unwrap_err();
    assert!(error.contains("leaves the pitch bend at 2000"), "{error}");
    // Without the clip there is no bend at all, and nothing to hear later.
    let delete = json!([{"tool":"edit_clips","args":{"track":t,"clip_id":a,"operation":"delete"}}]);
    idea(&mut h, delete).unwrap();

    // The song itself may arrive bent. Then silence before it is the change.
    let (mut h, t, [a, _]) = song();
    put(&mut h.project, (t, a), K::PitchBend, 960, 2000, None);
    let delete = json!([{"tool":"edit_clips","args":{"track":t,"clip_id":a,"operation":"delete"}}]);
    let error = idea(&mut h, delete).unwrap_err();
    assert!(error.contains("leaves the pitch bend at 0"), "{error}");
    assert!(
        error.contains("Put it back to 2000 before them."),
        "{error}"
    );
}

#[test]
fn linked_copies_and_loops_are_heard_where_they_play() {
    // The edited copy is after the bars. Its linked copy leads into them.
    let (mut h, t, [a, _]) = song();
    let later = json!({"track":t,"clip_id":a,"operation":"duplicate","position":{"ticks":7680}});
    let copy = call(&mut h, "edit_clips", later).unwrap()["clip_id"]
        .as_u64()
        .unwrap();
    let bend = |tick, value| point(json!("pitch_bend"), tick, value);
    let left_on = json!([bend(960, 4000)]);
    express(&mut h, t, copy, left_on.clone()).unwrap();
    h.preview = None;
    h.project.link_phrases(&[a, copy]).unwrap();
    let error = express(&mut h, t, copy, left_on).unwrap_err();
    assert!(error.contains("leaves the pitch bend at 4000"), "{error}");
    express(&mut h, t, copy, json!([bend(960, 4000), bend(1920, 0)])).unwrap();

    // Two and a half repeats: the last one stops between the bend and its reset.
    let (mut h, t, [a, _]) = song();
    let clip = h.project.clip_mut(t, a).unwrap();
    clip.looped = true;
    clip.loop_length_ticks = Some(1536);
    let repeat = |h: &mut TestHost, reset: u64| {
        h.preview = None;
        idea(
            h,
            json!([{"tool":"edit_midi_expression","args":{"track_id":t,"clip_id":a,"edit_all_repeats":true,
                "edits":[bend(300, 4000), bend(reset, 0)]}}]),
        )
    };
    assert!(repeat(&mut h, 1000).unwrap_err().contains("at 4000"));
    repeat(&mut h, 700).unwrap();
}

#[test]
fn an_idea_is_not_refused_for_what_the_protected_bars_never_play() {
    let (h, t, [a, b]) = song();
    let bend = |p: &mut Project| put(p, (t, a), K::PitchBend, 960, 4000, None);
    assert!(check(&h.project, bend).is_err());

    // The bars have no notes on this track.
    let mut silent = h.project.clone();
    silent.clip_mut(t, b).unwrap().notes.clear();
    check(&silent, bend).unwrap();
    // Their own bend replaces it before the first note, or only after it.
    let mut own = h.project.clone();
    put(&mut own, (t, b), K::PitchBend, 0, 50, None);
    check(&own, bend).unwrap();
    own.clip_mut(t, b).unwrap().control_events[0].tick = 1;
    assert!(check(&own, bend).is_err());
    // A muted clip, or one after the bars.
    check(&h.project, |p| {
        bend(p);
        p.clip_mut(t, a).unwrap().muted = true;
    })
    .unwrap();
    check(&h.project, |p| {
        let c = p.add_clip(t, "After", BARS[1], 3840).unwrap();
        put(p, (t, c), K::PitchBend, 0, 4000, None);
        put(p, (t, c), K::ControlChange(74), 0, 40, None);
    })
    .unwrap();
    // The same value again, on the track's own channel by number.
    check(&h.project, |p| {
        put(p, (t, a), K::PitchBend, 960, 0, Some(0))
    })
    .unwrap();
}

#[test]
fn sounds_and_settings_without_a_rest_value_say_so() {
    let (mut h, t, [a, _]) = song();
    for (kind, text) in [
        (K::ControlChange(74), "leaves the CC 74 at 40"),
        (K::ControlChange(7), "leaves the volume (CC 7) at 40"),
        (K::ProgramChange, "leaves another sound"),
    ] {
        let error = check(&h.project, |p| put(p, (t, a), kind, 960, 40, None)).unwrap_err();
        assert!(error.contains(text), "{error}");
        assert!(
            error.contains("The song sets none before these bars"),
            "{error}"
        );
    }
    // A bank without a program change selects nothing.
    check(&h.project, |p| {
        put(p, (t, a), K::ControlChange(0), 960, 3, None);
    })
    .unwrap();

    // With a value in the song there is something to put back.
    put(&mut h.project, (t, a), K::ControlChange(74), 0, 90, None);
    put(&mut h.project, (t, a), K::ProgramChange, 0, 5, None);
    let sweep = |p: &mut Project, back: i16| {
        put(p, (t, a), K::ControlChange(74), 960, 40, None);
        put(p, (t, a), K::ControlChange(74), 1900, back, None);
    };
    assert!(
        check(&h.project, |p| sweep(p, 80))
            .unwrap_err()
            .contains("Put it back to 90 before them.")
    );
    check(&h.project, |p| sweep(p, 90)).unwrap();
    let patch = |p: &mut Project, back: i16| {
        put(p, (t, a), K::ProgramChange, 960, 9, None);
        put(p, (t, a), K::ProgramChange, 1900, back, None);
    };
    assert!(check(&h.project, |p| patch(p, 9)).is_err());
    check(&h.project, |p| patch(p, 5)).unwrap();
}

#[test]
fn a_changed_bend_range_detunes_bends_inside_the_bars() {
    let (mut h, t, [a, b]) = song();
    put(&mut h.project, (t, b), K::PitchBend, 480, 4000, None);
    let bars = rendered(&h.project);
    let range = |p: &mut Project, at: u64, semitones: i16| {
        for (i, (cc, value)) in [(101, 0), (100, 0), (6, semitones), (101, 127), (100, 127)]
            .into_iter()
            .enumerate()
        {
            put(p, (t, a), K::ControlChange(cc), at + i as u64, value, None);
        }
    };
    let error = check(&h.project, |p| range(p, 960, 12)).unwrap_err();
    assert!(error.contains("bend range"), "{error}");
    let mut wide = h.project.clone();
    range(&mut wide, 960, 12);
    assert!(rendered(&wide) != bars);
    // Two semitones is where every receiver starts.
    check(&h.project, |p| range(p, 960, 2)).unwrap();
    check(&h.project, |p| {
        range(p, 960, 12);
        range(p, 1900, 2);
    })
    .unwrap();
}

#[test]
fn notes_under_a_pedal_that_lasts_into_the_bars_are_part_of_them() {
    let (mut h, t, [a, b]) = song();
    put(
        &mut h.project,
        (t, a),
        K::ControlChange(64),
        2400,
        127,
        None,
    );
    put(&mut h.project, (t, b), K::ControlChange(64), 1920, 0, None);
    let bars = rendered(&h.project);
    let add = |p: &mut Project, at: u64| {
        p.add_note(t, a, 67, 90, at, 240).unwrap();
    };
    let error = check(&h.project, |p| add(p, 2880)).unwrap_err();
    assert!(
        error.contains("which notes the sustain pedal rings"),
        "{error}"
    );
    let mut rung = h.project.clone();
    add(&mut rung, 2880);
    assert!(rendered(&rung) != bars);
    // Released before the pedal goes down.
    check(&h.project, |p| add(p, 2000)).unwrap();
    // A pedal changed just after the bar line only lengthens a release.
    let c = h.project.clip_mut(t, b).unwrap();
    c.control_events[0].tick = 60;
    check(&h.project, |p| add(p, 2880)).unwrap();

    // A pedal the idea adds, when the bars are otherwise silent.
    let (mut h, t, [a, b]) = song();
    h.project.clip_mut(t, b).unwrap().notes.clear();
    let pedal = |p: &mut Project, up: u64| {
        put(p, (t, a), K::ControlChange(64), 960, 127, None);
        put(p, (t, a), K::ControlChange(64), up, 0, None);
    };
    check(&h.project, |p| pedal(p, 3000)).unwrap();
    let error = check(&h.project, |p| {
        put(p, (t, a), K::ControlChange(64), 960, 127, None);
    })
    .unwrap_err();
    assert!(error.contains("Lift a pedal that it adds"), "{error}");
}

#[test]
fn key_pressure_counts_only_on_a_note_held_across_the_bar_line() {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    let t = h.project.add_track("Pad").unwrap();
    let c = h.project.add_clip(t, "Pad", 0, 7680).unwrap();
    h.project.add_note(t, c, 60, 90, 0, 7680).unwrap();
    let press = |pitch, tick, value| {
        move |p: &mut Project| put(p, (t, c), K::PolyPressure(pitch), tick, value, None)
    };
    let error = check(&h.project, press(60, 960, 80)).unwrap_err();
    assert!(error.contains("key pressure"), "{error}");
    check(&h.project, press(64, 960, 80)).unwrap();
    check(&h.project, |p| {
        press(60, 960, 80)(p);
        press(60, 1920, 0)(p);
    })
    .unwrap();
}

#[test]
fn channels_are_compared_the_way_the_instrument_hears_them() {
    // The plain synth bends every channel together.
    let (mut h, t, [a, b]) = song();
    h.project.clip_mut(t, b).unwrap().notes[0].channel = Some(1);
    let bend_third = |p: &mut Project| put(p, (t, a), K::PitchBend, 960, 4000, Some(2));
    let bars = rendered(&h.project);
    let mut bent = h.project.clone();
    bend_third(&mut bent);
    assert!(rendered(&bent) != bars);
    assert!(check(&h.project, bend_third).is_err());

    // It has a pedal for each.
    let pedal =
        |ch| move |p: &mut Project| put(p, (t, a), K::ControlChange(64), 2400, 127, Some(ch));
    check(&h.project, pedal(2)).unwrap();
    assert!(check(&h.project, pedal(1)).is_err());

    // With MPE on, each channel is its own note. Only the manager bends all.
    h.project.track_mut(t).unwrap().patch.mpe.members = 15;
    let bars = rendered(&h.project);
    let mut bent = h.project.clone();
    bend_third(&mut bent);
    assert!(rendered(&bent) == bars);
    check(&h.project, bend_third).unwrap();
    for ch in [None, Some(0), Some(1)] {
        let bend = |p: &mut Project| put(p, (t, a), K::PitchBend, 960, 4000, ch);
        assert!(check(&h.project, bend).is_err(), "{ch:?}");
    }

    // Another company's plug-in gets the channels apart.
    let (mut h, t, [a, b]) = song();
    h.project.clip_mut(t, b).unwrap().notes[0].channel = Some(1);
    h.project.track_mut(t).unwrap().clap_instrument = Some(daw_core::ClapPluginConfig {
        plugin_id: "com.example.multi".into(),
        ..Default::default()
    });
    let bend_on = |ch| move |p: &mut Project| put(p, (t, a), K::PitchBend, 960, 4000, Some(ch));
    check(&h.project, bend_on(2)).unwrap();
    assert!(check(&h.project, bend_on(1)).is_err());
}

#[test]
fn tracks_on_one_midi_port_share_its_controllers() {
    let (mut h, _, _) = song();
    let other = h.project.add_track("Layer").unwrap();
    let c = h.project.add_clip(other, "Fill", 0, 1920).unwrap();
    let bend = |p: &mut Project| put(p, (other, c), K::PitchBend, 960, 4000, None);
    check(&h.project, bend).unwrap();
    for t in &mut h.project.tracks {
        t.midi_output_port = Some("Synth".into());
    }
    assert!(check(&h.project, bend).is_err());
    h.project.track_mut(other).unwrap().midi_output_channel = 1;
    check(&h.project, bend).unwrap();
}
