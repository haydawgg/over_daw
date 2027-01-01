//! Dragging across a take lane with the mouse picks that take for the range.
use super::*;
use crate::app_state::Panes;
use daw_core::{AudioTake, MidiNote, MidiTake, PPQ};

const BEAT: u64 = PPQ as u64;
const BAR: u64 = 4 * BEAT;

/// A track with one four-bar clip of two takes, its lanes open.
fn setup(audio: bool) -> (Window, u64) {
    let mut w = Window::new(1440., 900.);
    w.app.project = crate::empty_project();
    let track = w.app.project.tracks[0].id;
    if audio {
        let clip = w
            .app
            .project
            .add_audio_clip(track, "Lead", "take 2.wav", 0, 4 * BAR)
            .unwrap();
        let clip = w.app.project.audio_clip_mut(track, clip).unwrap();
        clip.takes = ["take 1.wav", "take 2.wav"]
            .map(|file| AudioTake {
                recording_gaps: Vec::new(),
                recording_errors: 0,
                name: file.into(),
                file_path: file.into(),
                offset_secs: 0.,
            })
            .to_vec();
        clip.active_take = 1;
    } else {
        let clip = w.app.project.add_clip(track, "Keys", 0, 4 * BAR).unwrap();
        let notes = |pitch| -> Vec<MidiNote> {
            (0..16)
                .map(|beat| MidiNote {
                    id: u64::from(pitch) * 100 + beat,
                    pitch,
                    velocity: 100,
                    start_tick: beat * BEAT,
                    duration_ticks: BEAT / 2,
                    channel: None,
                })
                .collect()
        };
        let clip = w.app.project.clip_mut(track, clip).unwrap();
        clip.takes = [60, 72]
            .map(|pitch| MidiTake {
                name: format!("{pitch}"),
                notes: notes(pitch),
                control_events: Vec::new(),
            })
            .to_vec();
        clip.active_take = 1;
        clip.notes = notes(72);
    }
    w.app.selected_track_id = Some(track);
    w.app.selected_clip = None;
    w.app.recording.arm_follows = false;
    w.app.layout.panes = Panes::Timeline;
    w.app.timeline.pixels_per_beat = 24.;
    w.app.timeline.snap = daw_core::GridDivision::Beat;
    w.app.timeline.expanded_takes.insert(track);
    for _ in 0..4 {
        w.step(vec![]);
    }
    (w, track)
}

/// Presses in the first take's lane at `from` beats, drags to `to` and lets go.
fn drag_take_1(w: &mut Window, track: u64, from: f32, to: f32) {
    let y = w
        .nodes
        .iter()
        .find(|(label, _, _)| label == "Take 1")
        .expect("open take lanes")
        .2
        .center()
        .y;
    let lanes = &w.app.timeline.last_lane_rects;
    let left = lanes.iter().find(|l| l.0 == track).unwrap().1.left();
    let at = |beat: f32| egui::pos2(left + beat * w.app.timeline.pixels_per_beat, y);
    let (from, to) = (at(from), at(to));
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        pressed,
        button: egui::PointerButton::Primary,
        modifiers: egui::Modifiers::NONE,
    };
    for event in [
        egui::Event::PointerMoved(from),
        button(from, true),
        egui::Event::PointerMoved(from + (to - from) * 0.5),
        egui::Event::PointerMoved(to),
        button(to, false),
    ] {
        w.step(vec![event]);
    }
    w.step(vec![]);
}

#[test]
fn dragging_across_an_audio_take_lane_picks_that_part() {
    // Left to right and back, letting go a little off the beat.
    for (from, to) in [(4.1, 7.9), (8.1, 3.9)] {
        let (mut w, track) = setup(true);
        let before = w.app.project.clone();
        drag_take_1(&mut w, track, from, to);
        let parts = |w: &Window| -> Vec<_> {
            w.app.project.tracks[0]
                .audio_clips
                .iter()
                .map(|c| {
                    (
                        c.start_tick / BAR,
                        c.length_ticks / BAR,
                        c.file_path.clone(),
                    )
                })
                .collect()
        };
        assert_eq!(
            parts(&w),
            [
                (0, 1, "take 2.wav".to_owned()),
                (1, 1, "take 1.wav".to_owned()),
                (2, 2, "take 2.wav".to_owned())
            ],
            "dragged from beat {from} to {to}"
        );
        w.app.perform_undo(0.);
        assert_eq!(w.app.project, before, "one undo step");
    }
}

#[test]
fn dragging_across_a_midi_take_lane_picks_that_part() {
    let (mut w, track) = setup(false);
    drag_take_1(&mut w, track, 4., 8.);
    let mut notes: Vec<_> = w.app.project.tracks[0]
        .clips
        .iter()
        .flat_map(|c| {
            c.notes
                .iter()
                .map(|n| ((c.start_tick + n.start_tick) / BAR, n.pitch))
        })
        .collect();
    notes.sort_unstable();
    notes.dedup();
    assert_eq!(notes, [(0, 72), (1, 60), (2, 72), (3, 72)]);
}

#[test]
fn a_plain_click_in_a_take_lane_still_uses_the_whole_take() {
    let (mut w, track) = setup(true);
    drag_take_1(&mut w, track, 4.5, 4.5);
    let clips = &w.app.project.tracks[0].audio_clips;
    assert_eq!((clips.len(), clips[0].active_take), (1, 0));
}
