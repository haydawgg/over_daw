use super::*;
use crate::{AudioTake, SignaturePoint, WarpMarker};

struct Dice(u64);
impl Dice {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1_u64 << 53) as f64
    }
}

/// Beats from `first`, near `bpm`, that drift and are a little loose.
fn played(first: f64, bpm: f64, count: usize) -> Vec<f64> {
    let mut dice = Dice(0x5EED);
    let mut t = first;
    (0..count)
        .map(|i| {
            let at = t + if i == 0 {
                0.0
            } else {
                (dice.next() - 0.5) * 0.02
            };
            t += 60.0 / (bpm * (1.0 + 0.06 * (i as f64 / 9.0).sin()));
            at
        })
        .collect()
}

fn song() -> (Project, u64, u64) {
    let mut p = Project::demo_4bar();
    p.tracks.clear();
    let track = p.add_track("Guitar").unwrap();
    let clip = p
        .add_audio_clip(track, "Take", "take.wav", 0, 960 * 2 * 40)
        .unwrap();
    (p, track, clip)
}

fn follow(beats: &[f64]) -> Performance {
    Performance {
        beats: beats.to_vec(),
        downbeat: 0,
        bar: None,
        slack: 0.0,
        exact: Vec::new(),
        others: OtherParts::OnBars,
    }
}

/// Where in its file a plain clip plays at `secs` of the song.
fn heard(p: &Project, track: u64, clip: u64, secs: f64) -> f64 {
    let c = p.audio_clip(track, clip).unwrap();
    c.offset_secs + secs - p.tempo_map().tick_to_seconds(c.start_tick)
}

fn assert_on_grid(p: &Project, plan: &TempoPlan, beats: &[f64], downbeat: usize, slack: f64) {
    let (map, meter) = (p.tempo_map(), p.signature_map());
    let ticks = beat_ticks(&meter, meter.bar_tick(plan.bar), beats.len(), downbeat).unwrap();
    for (tick, beat) in ticks.iter().zip(beats) {
        let off = (map.tick_to_seconds(*tick) - (beat + plan.shift_secs)).abs();
        assert!(
            off <= slack + 0.0017,
            "beat at {beat} is {off} s off the grid"
        );
    }
}

#[test]
fn the_grid_meets_every_beat_and_the_recording_keeps_its_sound() {
    let (mut p, track, clip) = song();
    let beats = played(0.37, 97.0, 60);
    let plan = p.plan_tempo(&follow(&beats), 0.0).unwrap();
    // The first downbeat needs a bar of room, and nothing is cut to make it.
    assert_eq!(plan.bar, 1);
    assert!(plan.shift_secs > 1.0 && plan.shift_secs < 2.6);
    let before = p.clone();
    p.apply_tempo_plan(&plan).unwrap();
    assert_on_grid(&p, &plan, &beats, 0, 0.0);
    for secs in [0.01, 3.3, 20.0, 39.0] {
        let (a, b) = (
            heard(&before, track, clip, secs),
            heard(&p, track, clip, secs + plan.shift_secs),
        );
        assert!((a - b).abs() < 1e-9, "{a} {b}");
    }
    // Whole samples at 44.1 and 48 kHz.
    for rate in [44_100.0, 48_000.0] {
        let samples = plan.shift_secs * rate;
        assert!((samples - samples.round()).abs() < 1e-6);
    }
    let end = |p: &Project| {
        let c = p.audio_clip(track, clip).unwrap();
        p.tempo_map().tick_to_seconds(c.end_tick())
    };
    assert!((end(&p) - end(&before) - plan.shift_secs).abs() < 0.0006);
}

#[test]
fn a_recording_trimmed_to_its_downbeat_stays_at_bar_one() {
    let (mut p, track, clip) = song();
    let beats = played(0.004, 84.0, 40);
    let plan = p.plan_tempo(&follow(&beats), 0.0).unwrap();
    assert_eq!((plan.bar, plan.shift_secs), (0, 0.0));
    let before = p.audio_clip(track, clip).unwrap().clone();
    p.apply_tempo_plan(&plan).unwrap();
    let after = p.audio_clip(track, clip).unwrap();
    assert_eq!(
        (after.start_tick, after.offset_secs),
        (0, before.offset_secs)
    );
    assert_on_grid(&p, &plan, &beats, 0, 0.004);
}

#[test]
fn slack_steadies_the_tempo_without_losing_the_playing() {
    let (p, ..) = song();
    let beats = played(0.5, 100.0, 120);
    let tight = p.plan_tempo(&follow(&beats), 0.0).unwrap();
    let easy = p
        .plan_tempo(
            &Performance {
                slack: 0.012,
                ..follow(&beats)
            },
            0.0,
        )
        .unwrap();
    assert!(tight.worst_secs < 1e-6);
    assert!(easy.worst_secs <= 0.012 + 1e-6);
    assert!(easy.points.len() * 3 < tight.points.len());
    let mut q = p.clone();
    q.apply_tempo_plan(&easy).unwrap();
    assert_on_grid(&q, &easy, &beats, 0, 0.012);
    // A steady player gets one tempo.
    let steady: Vec<f64> = (0..80).map(|i| 0.5 + f64::from(i) * 0.6).collect();
    let one = p
        .plan_tempo(
            &Performance {
                slack: 0.012,
                ..follow(&steady)
            },
            0.0,
        )
        .unwrap();
    assert_eq!(one.points.len(), 1);
    // A beat placed by hand is met exactly.
    let pinned = p
        .plan_tempo(
            &Performance {
                slack: 0.012,
                exact: vec![33],
                ..follow(&beats)
            },
            0.0,
        )
        .unwrap();
    q = p.clone();
    q.apply_tempo_plan(&pinned).unwrap();
    let tick = p.signature_map().bar_tick(pinned.bar) + 33 * 960;
    let off = q.tempo_map().tick_to_seconds(tick) - beats[33] - pinned.shift_secs;
    assert!(off.abs() < 1e-6, "{off}");
}

#[test]
fn other_recordings_keep_their_place_and_split_ones_their_seams() {
    let (mut p, track, clip) = song();
    let other = p.add_track("Vocal").unwrap();
    let vocal = p
        .add_audio_clip(other, "Line", "line.wav", 12_345, 40_000)
        .unwrap();
    {
        let c = p.audio_clip_mut(other, vocal).unwrap();
        c.offset_secs = 1.25;
        c.fade_in_ticks = 480;
        c.fade_out_ticks = 960;
        c.takes = (0..3)
            .map(|i| AudioTake {
                recording_gaps: Vec::new(),
                recording_errors: 0,
                name: format!("Take {i}"),
                file_path: "line.wav".into(),
                offset_secs: 1.25 + f64::from(i) * 7.0,
            })
            .collect();
    }
    let looped = p
        .add_audio_clip(other, "Shaker", "s.wav", 60_000, 1920 * 4)
        .unwrap();
    {
        let c = p.audio_clip_mut(other, looped).unwrap();
        c.looped = true;
        c.loop_length_ticks = Some(1920);
    }
    let pieces = p.split_audio_clip(track, clip, 23_456).unwrap();
    let beats = played(0.37, 97.0, 60);
    let before = p.clone();
    let plan = p.plan_tempo(&follow(&beats), 0.0).unwrap();
    p.apply_tempo_plan(&plan).unwrap();
    for (t, c, at) in [
        (other, vocal, 8.0),
        (track, pieces[0], 5.0),
        (track, pieces[1], 15.0),
    ] {
        let off = heard(&before, t, c, at) - heard(&p, t, c, at + plan.shift_secs);
        assert!(off.abs() < 1e-9, "{off}");
    }
    let (a, b) = (
        p.audio_clip(track, pieces[0]).unwrap(),
        p.audio_clip(track, pieces[1]).unwrap(),
    );
    assert_eq!(a.end_tick(), b.start_tick);
    let v = p.audio_clip(other, vocal).unwrap();
    let was = before.audio_clip(other, vocal).unwrap();
    assert!((v.takes[2].offset_secs - v.offset_secs - 14.0).abs() < 1e-9);
    // Fades last as long as they did.
    let secs = |p: &Project, from: u64, to: u64| {
        p.tempo_map().tick_to_seconds(to) - p.tempo_map().tick_to_seconds(from)
    };
    let fade = |p: &Project, c: &AudioClip| {
        [
            secs(p, c.start_tick, c.start_tick + c.fade_in_ticks),
            secs(p, c.end_tick() - c.fade_out_ticks, c.end_tick()),
        ]
    };
    for (a, b) in fade(&p, v).into_iter().zip(fade(&before, was)) {
        assert!((a - b).abs() < 0.0015, "{a} {b}");
    }
    let s = p.audio_clip(other, looped).unwrap();
    let start = p.tempo_map().tick_to_seconds(s.start_tick) - plan.shift_secs;
    assert!((start - before.tempo_map().tick_to_seconds(60_000)).abs() < 0.0006);
    assert!((s.source_window_secs.unwrap() - 1.0).abs() < 1e-9);
}

#[test]
fn midi_stays_on_its_bars_or_with_the_recording_as_asked() {
    let (mut p, ..) = song();
    let bass = p.add_track("Bass").unwrap();
    let hand = p.add_clip(bass, "Played", 1_111, 40_000).unwrap();
    for i in 0..60 {
        p.add_note(bass, hand, 40, 90, i * 613, 400).unwrap();
    }
    p.track_mut(bass).unwrap().volume_automation = AutomationLane {
        enabled: true,
        points: vec![
            AutomationPoint {
                tick: 2_000,
                value: 0.2,
                curve: 0.0,
            },
            AutomationPoint {
                tick: 60_000,
                value: 1.0,
                curve: 0.0,
            },
        ],
    };
    let beats_track = p.add_track("Beat").unwrap();
    let pattern = p.add_pattern(beats_track, 2).unwrap();
    p.add_marker(19_200);
    let before = p.clone();
    assert!(p.midi_was_played_freely());
    let beats = played(0.37, 97.0, 60);

    let on_bars = p.plan_tempo(&follow(&beats), 0.0).unwrap();
    let mut a = p.clone();
    a.apply_tempo_plan(&on_bars).unwrap();
    assert_eq!(a.track(bass), before.track(bass));
    assert_eq!(a.track(beats_track), before.track(beats_track));
    assert_eq!(a.markers, before.markers);
    assert_eq!(a.transport.loop_region, before.transport.loop_region);

    let with = p
        .plan_tempo(
            &Performance {
                others: OtherParts::WithRecording,
                ..follow(&beats)
            },
            0.0,
        )
        .unwrap();
    p.apply_tempo_plan(&with).unwrap();
    assert_eq!(
        p.clip(beats_track, pattern),
        before.clip(beats_track, pattern)
    );
    let moments = |p: &Project| -> Vec<(f64, f64)> {
        let c = p.clip(bass, hand).unwrap();
        c.notes
            .iter()
            .map(|n| {
                let at = |t| p.tempo_map().tick_to_seconds(c.start_tick + t);
                (at(n.start_tick), at(n.end_tick()))
            })
            .collect()
    };
    for (new, old) in moments(&p).into_iter().zip(moments(&before)) {
        assert!(
            (new.0 - old.0 - with.shift_secs).abs() < 0.0012,
            "{new:?} {old:?}"
        );
        assert!(
            (new.1 - old.1 - with.shift_secs).abs() < 0.0012,
            "{new:?} {old:?}"
        );
    }
    // The ramp is the same at every moment.
    let level = |p: &Project, secs: f64| {
        let lane = &p.track(bass).unwrap().volume_automation;
        lane.value_at(p.tempo_map().seconds_to_tick(secs)).unwrap()
    };
    for i in 0..30 {
        let secs = f64::from(i) * 1.1;
        let (new, old) = (level(&p, secs + with.shift_secs), level(&before, secs));
        assert!((new - old).abs() < 0.004, "{secs}: {new} {old}");
    }
}

#[test]
fn trimmed_and_taken_midi_moves_whole() {
    let (mut p, ..) = song();
    let bass = p.add_track("Bass").unwrap();
    let hand = p.add_clip(bass, "Played", 2_000, 20_000).unwrap();
    for i in 0..30 {
        p.add_note(bass, hand, 40 + i as u8, 90, i * 613, 400)
            .unwrap();
    }
    let mut next = 90_000;
    p.clip_mut(bass, hand)
        .unwrap()
        .trim_left_with(5_000, &mut || {
            next += 1;
            next
        });
    let before = p.clone();
    let beats = played(0.37, 97.0, 60);
    let plan = p
        .plan_tempo(
            &Performance {
                others: OtherParts::WithRecording,
                ..follow(&beats)
            },
            0.0,
        )
        .unwrap();
    p.apply_tempo_plan(&plan).unwrap();
    let extended = |mut p: Project| -> Vec<(u8, f64)> {
        let clip = p.clip_mut(bass, hand).unwrap();
        // Pull the edge back out: the hidden notes return where they were.
        clip.trim_left_with(0, &mut || {
            next += 1;
            next
        });
        let clip = p.clip(bass, hand).unwrap();
        let mut notes: Vec<_> = clip
            .notes
            .iter()
            .map(|n| {
                let tick = clip.start_tick + n.start_tick;
                (n.pitch, p.tempo_map().tick_to_seconds(tick))
            })
            .collect();
        notes.sort_by_key(|n| n.0);
        notes
    };
    let mut extended = extended;
    let (new, old) = (extended(p), extended(before));
    assert_eq!(new.len(), old.len());
    for (a, b) in new.into_iter().zip(old) {
        assert_eq!(a.0, b.0);
        assert!((a.1 - b.1 - plan.shift_secs).abs() < 0.002, "{a:?} {b:?}");
    }
}

#[test]
fn music_before_the_recording_keeps_its_tempo() {
    let (mut p, track, clip) = song();
    let keys = p.add_track("Keys").unwrap();
    let intro = p.add_clip(keys, "Intro", 0, 3840 * 8).unwrap();
    for i in 0..32 {
        p.add_note(keys, intro, 60, 90, i * 960, 480).unwrap();
    }
    assert!(!p.midi_was_played_freely());
    // Recorded from bar nine at 120: the player comes in a touch late.
    let start = 3840 * 8;
    p.audio_clip_mut(track, clip).unwrap().start_tick = start;
    p.tempo_points = vec![TempoPoint {
        tick: 3840 * 60,
        bpm: 90.0,
    }];
    let beats = played(16.08, 117.0, 50);
    let before = p.clone();
    let plan = p.plan_tempo(&follow(&beats), 16.0).unwrap();
    assert_eq!((plan.bar, plan.shift_secs), (8, 0.0));
    let approach = plan.approach.unwrap();
    assert!((approach - 115.4).abs() < 0.2, "{approach}");
    p.apply_tempo_plan(&plan).unwrap();
    assert_on_grid(&p, &plan, &beats, 0, 0.0);
    assert_eq!(p.transport.bpm, 120.0);
    assert_eq!(p.tempo_map().bpm_at_tick(3840 * 6), 120.0);
    assert_eq!(p.tempo_map().bpm_at_tick(3840 * 60), 90.0);
    let off = heard(&before, track, clip, 20.0) - heard(&p, track, clip, 20.0);
    assert!(off.abs() < 1e-9);
    // A bar it could only reach by lurching is refused.
    let far = Performance {
        bar: Some(12),
        ..follow(&beats)
    };
    assert!(p.plan_tempo(&far, 16.0).is_err());
}

#[test]
fn bar_bound_intro_keeps_its_tempo_when_other_midi_follows_the_take() {
    let (mut p, track, take) = song();
    // Four bars at 120 before a different part is played around 100 BPM.
    let start = 4 * 3840;
    p.audio_clip_mut(track, take).unwrap().start_tick = start;
    let kit = p.add_track("Written introduction").unwrap();
    let intro = p.add_clip(kit, "Tapping", 0, 2 * 3840).unwrap();
    p.add_note(kit, intro, 58, 80, 960, 240).unwrap();
    p.clip_mut(kit, intro).unwrap().looped = true;
    let bass = p.add_track("Played bass").unwrap();
    let played_clip = p.add_clip(bass, "Bass", start, 8 * 3840).unwrap();
    p.add_note(bass, played_clip, 39, 96, 1100, 540).unwrap();

    let performance = Performance {
        others: OtherParts::WithRecording,
        ..follow(&played(8.08, 100.0, 24))
    };
    let before = p.clone();
    let plan = p.plan_tempo(&performance, 8.0).unwrap();
    p.apply_tempo_plan(&plan).unwrap();
    assert_eq!(p.tempo_map().tick_to_seconds(960), 0.5);
    assert_eq!(p.clip(kit, intro), before.clip(kit, intro));
    assert_eq!(plan.shift_secs, 0.0);
    assert_on_grid(&p, &plan, &performance.beats, 0, 0.0);
    let bass_onset = |song: &Project| {
        let c = song.clip(bass, played_clip).unwrap();
        song.tempo_map()
            .tick_to_seconds(c.start_tick + c.notes[0].start_tick)
    };
    assert!((bass_onset(&before) - bass_onset(&p)).abs() < 0.001);

    // With no bar-bound intro, ordinary non-looping MIDI does move with the
    // recording: do not mistake that part for an intro that stays on bars.
    let mut free = before;
    free.clip_mut(kit, intro).unwrap().looped = false;
    let plan = free.plan_tempo(&performance, 8.0).unwrap();
    assert!(plan.approach.is_none());
}

#[test]
fn pickups_meters_and_the_chosen_bar() {
    let (mut p, ..) = song();
    let beats = played(0.2, 100.0, 40);
    // Two beats lead into the first bar.
    let pickup = Performance {
        downbeat: 2,
        ..follow(&beats)
    };
    let plan = p.plan_tempo(&pickup, 0.0).unwrap();
    assert_eq!(plan.bar, 1);
    let later = Performance {
        bar: Some(4),
        ..pickup.clone()
    };
    let four = p.plan_tempo(&later, 0.0).unwrap();
    assert_eq!(four.bar, 4);
    assert!(four.shift_secs > plan.shift_secs + 6.0);
    let first = Performance {
        bar: Some(0),
        ..pickup
    };
    assert!(p.plan_tempo(&first, 0.0).is_err());
    // In 6/8 the beat is a dotted quarter, and a meter change moves the bars.
    p.transport.time_signature = TimeSignature {
        numerator: 6,
        denominator: 8,
    };
    p.signature_points = vec![SignaturePoint {
        tick: 2880 * 5,
        signature: TimeSignature::FOUR_FOUR,
    }];
    let slow = played(0.2, 60.0, 30);
    let plan = p.plan_tempo(&follow(&slow), 0.0).unwrap();
    p.apply_tempo_plan(&plan).unwrap();
    // Quarter notes run half as fast again under a dotted beat.
    let near = |tick, bpm: f64| (p.tempo_map().bpm_at_tick(tick) / bpm - 1.0).abs() < 0.12;
    assert!(near(2880 * 3, 90.0) && near(2880 * 5 + 3840, 60.0));
    assert_on_grid(&p, &plan, &slow, 0, 0.0);
}

fn shortened_bar_song() -> Project {
    let (mut project, ..) = song();
    project.transport.bpm = 120.0;
    project.transport.time_signature = TimeSignature::FOUR_FOUR;
    project.signature_points = vec![SignaturePoint {
        tick: 3360,
        signature: TimeSignature {
            numerator: 6,
            denominator: 8,
        },
    }];
    project
}

// The first 4/4 bar has three and a half quarters, followed by dotted-quarter
// pulses in 6/8. These are played times, not values from the grid under test.
const SHORTENED_BAR_BEATS: [f64; 8] = [0.0, 0.5, 1.0, 1.5, 1.75, 2.5, 3.25, 4.0];
const SHORTENED_BAR_TICKS: [u64; 8] = [0, 960, 1920, 2880, 3360, 4800, 6240, 7680];

#[test]
fn recording_tempo_does_not_skip_a_shortened_bars_downbeat() {
    let mut project = shortened_bar_song();
    let plan = project
        .plan_tempo(&follow(&SHORTENED_BAR_BEATS), 0.0)
        .unwrap();
    assert_eq!(plan.ticks, SHORTENED_BAR_TICKS);
    project.apply_tempo_plan(&plan).unwrap();
    let map = project.tempo_map();
    for (tick, at) in SHORTENED_BAR_TICKS.into_iter().zip(SHORTENED_BAR_BEATS) {
        assert!((map.tick_to_seconds(tick) - at).abs() < 1e-9);
        assert!((map.bpm_at_tick(tick) - 120.0).abs() < 1e-9);
    }
}

#[test]
fn recording_tempo_counts_a_pickup_back_from_a_shortened_bar() {
    let project = shortened_bar_song();
    let performance = Performance {
        downbeat: 4,
        bar: Some(1),
        ..follow(&SHORTENED_BAR_BEATS)
    };
    let plan = project.plan_tempo(&performance, 0.0).unwrap();
    assert_eq!(plan.ticks, SHORTENED_BAR_TICKS);
    assert_eq!(plan.shift_secs, 0.0);
    // One more pickup beat would reach before song start.
    let too_many = Performance {
        downbeat: 5,
        ..performance
    };
    assert!(project.plan_tempo(&too_many, 0.0).is_err());
}

#[test]
fn frozen_linked_and_warped_parts() {
    let (mut p, track, clip) = song();
    let beats = played(0.37, 97.0, 60);
    let mut frozen = p.audio_clip(track, clip).unwrap().clone();
    frozen.id = 900;
    frozen.follow_tempo = true;
    frozen.source_window_secs = Some(40.0);
    p.track_mut(track).unwrap().frozen = Some(frozen.clone());
    let plan = p.plan_tempo(&follow(&beats), 0.0).unwrap();
    let mut a = p.clone();
    a.apply_tempo_plan(&plan).unwrap();
    let f = a.track(track).unwrap().frozen.clone().unwrap();
    assert!(!f.follow_tempo);
    assert_eq!(f.start_tick, a.audio_clip(track, clip).unwrap().start_tick);

    // A frozen part on bars would have to be stretched: ask for it instead.
    let keys = p.add_track("Keys").unwrap();
    p.add_clip(keys, "Chords", 0, 3840).unwrap();
    p.track_mut(keys).unwrap().frozen = Some(frozen);
    let before = p.clone();
    assert!(p.apply_tempo_plan(&plan).unwrap_err().contains("Unfreeze"));
    assert_eq!(p, before);

    let (mut p, track, clip) = song();
    let second = p.add_track("Room").unwrap();
    let room = p
        .add_audio_clip(second, "Take", "room.wav", 0, 960 * 2 * 40)
        .unwrap();
    for t in [track, second] {
        p.track_mut(t).unwrap().edit_group = 1;
    }
    let mut a = p.clone();
    a.apply_tempo_plan(&plan).unwrap();
    assert_eq!(a.linked_audio_members(track, clip).unwrap().len(), 2);
    p.audio_clip_mut(second, room).unwrap().follow_tempo = true;
    assert!(p.apply_tempo_plan(&plan).unwrap_err().contains("linked"));

    // A clip with pins, not following the tempo, keeps its pins in time.
    let (mut p, track, _) = song();
    let warped = p
        .add_audio_clip(track, "Fill", "fill.wav", 100_000, 3840)
        .unwrap();
    {
        let c = p.audio_clip_mut(track, warped).unwrap();
        c.source_window_secs = Some(2.0);
        c.warp_markers = vec![WarpMarker {
            source_secs: 1.1,
            offset_ticks: 1920,
        }];
    }
    p.apply_tempo_plan(&plan).unwrap();
    let c = p.audio_clip(track, warped).unwrap();
    assert_eq!(c.warp_markers.len(), 1);
    assert!(c.source_window_secs == Some(2.0));
}

#[test]
fn beats_that_cannot_be_a_tempo_are_refused() {
    let (p, ..) = song();
    for beats in [
        vec![1.0],
        vec![2.0, 1.0],
        vec![1.0, 1.0, 2.0],
        vec![0.5, 1.0, 9.0, 9.5],
        vec![0.5, 0.6, 0.7, 0.8],
        vec![0.5, f64::NAN, 2.0],
    ] {
        assert!(p.plan_tempo(&follow(&beats), 0.0).is_err(), "{beats:?}");
    }
    assert!(
        p.plan_tempo(
            &Performance {
                downbeat: 5,
                ..follow(&[1.0, 2.0])
            },
            0.0
        )
        .is_err()
    );
}

#[test]
fn saved_versions_follow_the_new_tempo() {
    let mut p = Project::demo_4bar();
    p.tracks.clear();
    let t = p.add_track("Lead").unwrap();
    for file in ["a.wav", "b.wav"] {
        let id = p.add_audio_clip(t, "Lead", file, 0, 8 * 3840).unwrap();
        p.replace_audio_under(t, id);
    }
    let pick = |p: &mut Project, from: u64, to: u64| {
        let id = p.tracks[0]
            .audio_clips
            .iter()
            .find(|c| c.start_tick <= from && to <= c.end_tick())
            .unwrap()
            .id;
        assert!(p.comp_audio_take_range(t, id, 0, from, to));
    };
    pick(&mut p, 3840, 2 * 3840);
    let a = p.save_take_version(t, "A").unwrap();
    pick(&mut p, 4 * 3840, 5 * 3840);
    let b = p.save_take_version(t, "B").unwrap();
    let moments = |p: &Project| -> Vec<(i64, String)> {
        let map = p.tempo_map();
        p.tracks[0]
            .audio_clips
            .iter()
            .map(|c| {
                let ms = map.tick_to_seconds(c.start_tick) * 1000.0;
                (ms.round() as i64, c.file_path.clone())
            })
            .collect()
    };
    let mut on_a = p.clone();
    on_a.switch_take_version(t, a, |_| false).unwrap();

    let plan = p.plan_tempo(&follow(&played(0.3, 93.0, 24)), 0.0).unwrap();
    p.apply_tempo_plan(&plan).unwrap();
    assert_eq!(p.playing_take_version(t), Some((b, false)));
    p.switch_take_version(t, a, |_| false).unwrap();
    let shift = (plan.shift_secs * 1000.0).round() as i64;
    let near = |x: &[(i64, String)], y: &[(i64, String)]| {
        x.len() == y.len()
            && x.iter()
                .zip(y)
                .all(|(x, y)| x.1 == y.1 && (x.0 - shift - y.0).abs() <= 2)
    };
    assert!(
        near(&moments(&p), &moments(&on_a)),
        "{:?} {:?} {shift}",
        moments(&p),
        moments(&on_a)
    );
}
