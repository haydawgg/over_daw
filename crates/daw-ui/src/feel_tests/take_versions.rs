//! A vocal session in the real window: record takes, swipe the best parts,
//! save them as version A, record again, save B and go back.
use super::*;
use crate::recording::tests::record_midi_take;
use daw_core::{MidiNote, PPQ};
use std::path::PathBuf;

const BEAT: u64 = PPQ as u64;
const BAR: u64 = 4 * BEAT;

struct Session {
    w: Window,
    track: u64,
    dir: tempfile::TempDir,
}

fn session(width: f32, height: f32) -> Session {
    let dir = tempfile::tempdir().unwrap();
    let mut w = Window::new(width, height);
    w.app.project = crate::empty_project();
    w.app.project.transport.bpm = 120.;
    let track = w.app.project.tracks[0].id;
    w.app.project.track_mut(track).unwrap().name = "Lead Vocal".into();
    w.app.selected_track_id = Some(track);
    w.app.selected_clip = None;
    w.app.recording.arm_follows = false;
    w.app.doc.path = Some(dir.path().join("Song.overdaw.json"));
    w.app.timeline.pixels_per_beat = 24.;
    w.app.timeline.snap = daw_core::GridDivision::Beat;
    w.app.timeline.expanded_takes.insert(track);
    w.step(vec![]);
    Session { w, track, dir }
}

impl Session {
    fn step(&mut self) {
        for _ in 0..4 {
            self.w.step(vec![]);
        }
    }

    /// Records `bars` bars from `bar` (counted from 0) at a steady level.
    fn record(&mut self, bar: u64, bars: u64, level: f32) {
        let samples = vec![level; bars as usize * 2 * 48_000 * 2];
        let app = &mut self.w.app;
        app.edits.begin_frame(Some(app.project.clone()));
        let landed = app.commit_audio_take(
            self.track,
            bar * BAR,
            &samples,
            48_000,
            0,
            &[],
            0,
            None,
            false,
            &[],
            None,
            None,
            0.,
        );
        assert!(landed.is_ok());
        app.commit_frame_edits(false, true);
        self.step();
    }

    /// Plays `pitch` on every beat of `bars` bars from `bar`.
    fn play(&mut self, bar: u64, bars: u64, pitch: u8) {
        let notes = (0..bars * 4)
            .map(|beat| MidiNote {
                id: 0,
                pitch,
                velocity: 100,
                start_tick: beat * BEAT,
                duration_ticks: BEAT / 2,
                channel: None,
            })
            .collect();
        let span = (bar * BAR, (bar + bars) * BAR);
        let app = &mut self.w.app;
        app.edits.begin_frame(Some(app.project.clone()));
        record_midi_take(app, self.track, span, notes);
        app.commit_frame_edits(false, true);
        self.step();
    }

    /// The pitch on every beat of the song, from the compiled sequence.
    fn pitches(&self) -> Vec<(u64, u8)> {
        let song = self.w.app.project.compile_sequence();
        song.events
            .iter()
            .filter(|e| e.kind == daw_core::NoteEventKind::NoteOn)
            .map(|e| (e.tick / BEAT, e.pitch))
            .collect()
    }

    /// Drags across the lane of `take` (counted from 1) over whole beats.
    fn swipe(&mut self, take: usize, beats: std::ops::Range<u64>) {
        let label = format!("Take {take}");
        let y = self.node(&label).center().y;
        let lanes = &self.w.app.timeline.last_lane_rects;
        let left = lanes.iter().find(|l| l.0 == self.track).unwrap().1.left();
        let zoom = self.w.app.timeline.pixels_per_beat;
        let at = |beat: u64| egui::pos2(left + beat as f32 * zoom, y);
        let (from, to) = (
            at(beats.start) + egui::vec2(3., 0.),
            at(beats.end) - egui::vec2(3., 0.),
        );
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        };
        for event in [
            egui::Event::PointerMoved(from),
            button(from, true),
            egui::Event::PointerMoved(from + egui::vec2(10., 0.)),
            egui::Event::PointerMoved(to),
            button(to, false),
        ] {
            self.w.step(vec![event]);
        }
        self.step();
    }

    fn node(&self, label: &str) -> egui::Rect {
        self.w
            .nodes
            .iter()
            .find(|(text, _, _)| text == label)
            .unwrap_or_else(|| {
                panic!(
                    "no {label:?} in {:?}",
                    self.w.nodes.iter().map(|n| &n.0).collect::<Vec<_>>()
                )
            })
            .2
    }

    fn shows(&self, label: &str) -> bool {
        self.w.nodes.iter().any(|(text, _, _)| text == label)
    }

    fn click(&mut self, label: &str) {
        let at = self.node(label);
        assert!(self.w.screen.contains_rect(at), "{label} is off screen");
        self.w.click_at(at.center());
        self.step();
    }

    fn message(&self) -> String {
        self.w.app.status_messages_for_test().join(" / ")
    }

    /// The loudest level in each beat of the exported song, first and last
    /// tenth left out for the short fades at the cuts.
    fn exported(&self) -> (Vec<u8>, Vec<f32>) {
        let path = self.dir.path().join("mix.wav");
        let _ = std::fs::remove_file(&path);
        let config = daw_engine::ExportConfig {
            sample_rate: 48_000,
            tail_secs: 0.,
            dither: false,
            ..Default::default()
        };
        daw_engine::export_project_to_wav(&self.w.app.project, &path, config).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let audio = daw_engine::decode_audio_file(&path).unwrap();
        (bytes, beat_levels(audio.left_slice()))
    }

    fn files(&self) -> Vec<(PathBuf, Vec<u8>)> {
        let mut files: Vec<_> = self
            .w
            .app
            .project
            .tracks
            .iter()
            .flat_map(|t| t.all_media_paths())
            .map(PathBuf::from)
            .collect();
        files.sort();
        files.dedup();
        files
            .into_iter()
            .map(|p| (p.clone(), std::fs::read(p).unwrap()))
            .collect()
    }
}

fn beat_levels(samples: &[f32]) -> Vec<f32> {
    samples
        .chunks(24_000)
        .map(|beat| {
            let middle = &beat[beat.len() / 10..beat.len() * 9 / 10];
            middle.iter().fold(0_f32, |a, b| a.max(b.abs()))
        })
        .collect()
}

fn same_levels(a: &[f32], b: &[f32]) -> bool {
    a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.002)
}

#[test]
fn record_pick_save_record_again_and_go_back() {
    let mut s = session(1440., 900.);
    // Three takes of four bars.
    for level in [0.1, 0.2, 0.3] {
        s.record(0, 4, level);
    }
    let clips = &s.w.app.project.tracks[0].audio_clips;
    assert_eq!((clips.len(), clips[0].takes.len()), (1, 3));

    // The best parts: take 1 in bar 2, take 2 in bar 4, take 3 elsewhere.
    s.swipe(1, 4..8);
    s.swipe(2, 12..16);
    let playing = |s: &Session| -> Vec<usize> {
        s.w.app.project.tracks[0]
            .audio_clips
            .iter()
            .filter(|c| !c.muted)
            .map(|c| c.active_take + 1)
            .collect()
    };
    assert_eq!(playing(&s), [3, 1, 3, 2]);
    assert!(s.shows("Not saved"));
    s.click("Save as version A");
    assert!(s.shows("Playing A"), "{:?}", s.message());
    let (a_file, a_levels) = s.exported();
    let recordings = s.files();

    // One more take over all of it, then other parts for B.
    s.record(0, 4, 0.4);
    assert!(s.shows("Playing A, edited"));
    assert_eq!(playing(&s), [4], "the new take plays");
    assert!(s.shows("Take 4"), "in a lane under the other three");
    s.swipe(3, 0..8);
    s.click("Save as version B");
    assert!(s.shows("Playing B"));
    let (b_file, b_levels) = s.exported();
    assert!(!same_levels(&a_levels, &b_levels));

    // Back to A: the export is the same file, byte for byte.
    s.click("Version A");
    assert!(s.shows("Playing A"), "{:?}", s.message());
    assert_eq!(playing(&s), [3, 1, 3, 2]);
    assert!(s.exported().0 == a_file, "A sounds as it was saved");
    assert!(
        s.w.app.project.tracks[0]
            .audio_clips
            .iter()
            .all(|c| c.takes.len() == 4),
        "take 4 is still there to choose"
    );

    // Undo is one step each way.
    s.w.app.perform_undo(0.);
    s.step();
    assert!(s.shows("Playing B"));
    assert!(s.exported().0 == b_file);
    s.w.app.perform_redo(0.);
    s.step();
    assert!(s.shows("Playing A"));

    // Nothing that was recorded changed.
    for (path, bytes) in &recordings {
        assert!(std::fs::read(path).unwrap() == *bytes, "{path:?}");
    }

    // Saved, closed and opened again.
    let path = s.w.app.doc.path.clone().unwrap();
    s.w.app.project.save_to_file(&path).unwrap();
    s.w.app.project = daw_core::Project::load_from_file(&path).unwrap();
    s.step();
    assert!(s.shows("Playing A"));
    assert!(s.exported().0 == a_file);
    s.click("Version B");
    assert!(s.shows("Playing B"), "{:?}", s.message());
    assert!(s.exported().0 == b_file);
}

#[test]
fn what_plays_in_the_window_matches_the_export_after_a_switch() {
    let mut s = session(1440., 900.);
    for level in [0.1, 0.2] {
        s.record(0, 2, level);
    }
    s.swipe(1, 0..4);
    s.click("Save as version A");
    s.swipe(1, 4..6);
    s.click("Save as version B");
    let mut engine = crate::edit::tests::attach_engine(&mut s.w.app);
    s.step();
    s.click("Version A");
    // Applies the switch before playing, as the audio callback would.
    engine.render_interleaved_f32(&mut [0.; 512], 2);
    s.step();
    s.w.app.toggle_play_or_finish_recording(0.);
    let mut played = Vec::new();
    let mut block = [0.; 512];
    while played.len() < 4 * 48_000 {
        engine.render_interleaved_f32(&mut block, 2);
        played.extend(block.iter().step_by(2));
    }
    let (_, exported) = s.exported();
    assert!(
        same_levels(&beat_levels(&played), &exported),
        "{:?} {exported:?}",
        beat_levels(&played)
    );
}

#[test]
fn changes_after_saving_show_and_can_be_kept_or_dropped() {
    let mut s = session(1440., 900.);
    for level in [0.1, 0.2] {
        s.record(0, 2, level);
    }
    s.click("Save as version A");
    assert!(!s.shows("Save changes to version A"));
    s.swipe(1, 0..4);
    assert!(s.shows("Playing A, edited"));
    let edited = s.exported().0;

    // Back to A as it was saved, then the change again, kept this time.
    s.click("Version A");
    assert!(s.shows("Playing A"));
    assert!(s.exported().0 != edited);
    s.w.app.perform_undo(0.);
    s.step();
    assert!(s.shows("Playing A, edited"));
    s.click("Save changes to version A");
    assert!(s.shows("Playing A"));
    assert!(s.exported().0 == edited);
}

#[test]
fn a_missing_recording_says_which_bars_need_it_and_changes_nothing() {
    let mut s = session(1440., 900.);
    for level in [0.1, 0.2] {
        s.record(0, 4, level);
    }
    s.swipe(1, 4..8);
    s.click("Save as version A");
    let first = PathBuf::from(&s.w.app.project.tracks[0].audio_clips[0].takes[0].file_path);
    s.swipe(2, 4..8);
    let before = s.w.app.project.clone();
    std::fs::remove_file(&first).unwrap();
    s.w.app.audio_cache = Default::default();
    s.click("Version A");
    let name = first.file_name().unwrap().to_str().unwrap();
    let message = s.message();
    assert!(message.contains("nothing changed"), "{message}");
    assert!(message.contains("bar 2 need"), "{message}");
    assert!(message.contains(name), "{message}");
    assert_eq!(s.w.app.project, before);
}

#[test]
fn versions_can_be_renamed_and_deleted_and_the_takes_stay() {
    let mut s = session(1440., 900.);
    for level in [0.1, 0.2] {
        s.record(0, 2, level);
    }
    s.click("Save as version A");
    s.swipe(1, 0..4);
    s.click("Save as version B");
    let clips = s.w.app.project.tracks[0].audio_clips.clone();

    let right_click = |s: &mut Session, label: &str| {
        let pos = s.node(label).center();
        for pressed in [true, false] {
            s.w.step(vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    pressed,
                    button: egui::PointerButton::Secondary,
                    modifiers: egui::Modifiers::NONE,
                },
            ]);
        }
        s.step();
    };
    right_click(&mut s, "Version B");
    s.click("Rename Version");
    s.w.step(vec![egui::Event::Text("Soft chorus".into())]);
    s.w.step(key_stroke(egui::Key::Enter));
    s.step();
    assert!(s.shows("Playing Soft chorus"));
    right_click(&mut s, "Version Soft chorus");
    s.click("Delete Version");
    assert!(!s.shows("Version Soft chorus"));
    assert!(s.shows("Version A"));
    assert_eq!(s.w.app.project.tracks[0].audio_clips, clips);
    s.w.app.perform_undo(0.);
    s.step();
    assert!(s.shows("Playing Soft chorus"));
}

#[test]
fn many_versions_stay_reachable_in_a_small_window() {
    let mut s = session(1024., 600.);
    for level in [0.1, 0.2] {
        s.record(0, 4, level);
    }
    for n in 0..8 {
        // A different beat of take 1 each time.
        s.swipe(1, n..n + 1);
        let id = s.w.app.project.save_take_version(s.track, "A").unwrap();
        s.w.app
            .project
            .rename_take_version(s.track, id, &format!("Chorus idea {n}"))
            .unwrap();
        s.step();
    }
    let last = s.w.app.project.tracks[0].take_versions.saved.len() - 1;
    let name = s.w.app.project.tracks[0].take_versions.saved[last]
        .name
        .clone();
    assert!(!s.shows(&format!("Version {name}")), "it does not fit");
    s.click("Version Chorus idea 0");
    s.click("More");
    s.click(&name);
    assert!(s.shows(&format!("Playing {name}")), "{:?}", s.message());
}

#[test]
fn a_frozen_track_keeps_its_versions_but_does_not_switch() {
    let mut s = session(1440., 900.);
    for level in [0.1, 0.2] {
        s.record(0, 2, level);
    }
    s.click("Save as version A");
    s.swipe(1, 0..4);
    s.click("Save as version B");
    let first = s.w.app.project.tracks[0].take_versions.saved[0].id;
    let row = s.w.app.project.track_mut(s.track).unwrap();
    row.frozen = Some(row.audio_clips[0].clone());
    s.step();
    assert!(!s.shows("Version A"), "no lanes to edit while frozen");
    let before = s.w.app.project.clone();
    assert!(
        s.w.app
            .project
            .switch_take_version(s.track, first, |_| false)
            .is_err()
    );
    assert_eq!(s.w.app.project, before);
}

#[test]
fn recording_over_an_unsaved_comp_keeps_it_as_a_version() {
    let mut s = session(1440., 900.);
    for level in [0.1, 0.2] {
        s.record(0, 4, level);
    }
    s.swipe(1, 4..8);
    let comp = s.exported().0;
    s.record(0, 4, 0.3);
    let message = s.message();
    assert!(
        message.contains("what you had is kept as version “Before take 3”"),
        "{message}"
    );
    assert!(s.exported().0 != comp);
    s.click("Version Before take 3");
    assert!(s.exported().0 == comp);
    // One undo takes the switch back, one more the recording and its version.
    s.w.app.perform_undo(0.);
    s.w.app.perform_undo(0.);
    s.step();
    assert!(s.exported().0 == comp);
    assert!(!s.shows("Version Before take 3"));
}

/// A keyboard part: three takes of four bars, the best bars of each, and A.
fn keyboard_part() -> Session {
    let mut s = session(1440., 900.);
    s.w.app.recording.midi_overdub = false;
    for pitch in [60, 64, 67] {
        s.play(0, 4, pitch);
    }
    let clips = &s.w.app.project.tracks[0].clips;
    assert_eq!((clips.len(), clips[0].takes.len()), (1, 3));
    s.swipe(1, 4..8);
    s.swipe(2, 12..16);
    assert!(s.shows("Not saved"));
    s.click("Save as version A");
    assert!(s.shows("Playing A"), "{:?}", s.message());
    s
}

fn bars(pitches: [u8; 4]) -> Vec<(u64, u8)> {
    (0..16).map(|n| (n, pitches[n as usize / 4])).collect()
}

#[test]
fn a_keyboard_part_has_versions_like_a_vocal() {
    let mut s = keyboard_part();
    assert_eq!(s.pitches(), bars([67, 60, 67, 64]));
    let (a_file, a_levels) = s.exported();
    assert!(a_levels.iter().all(|level| *level > 0.01), "{a_levels:?}");

    s.play(0, 4, 71);
    assert!(s.shows("Playing A, edited"));
    assert!(s.shows("Take 4"), "in a lane under the other three");
    assert!(
        s.message()
            .contains("3 previous takes are in the clip's take menu"),
        "{}",
        s.message()
    );
    s.swipe(3, 0..8);
    s.click("Save as version B");
    assert_eq!(s.pitches(), bars([67, 67, 71, 71]));
    let b_file = s.exported().0;
    assert!(a_file != b_file);

    s.click("Version A");
    assert!(s.shows("Playing A"), "{:?}", s.message());
    assert_eq!(s.pitches(), bars([67, 60, 67, 64]));
    assert!(s.exported().0 == a_file, "A sounds as it was saved");
    assert!(s.shows("Take 4"), "take 4 is still there to choose");
    s.w.app.perform_undo(0.);
    s.step();
    assert!(s.shows("Playing B"));
    assert!(s.exported().0 == b_file);
    s.w.app.perform_redo(0.);
    s.step();
    assert!(s.shows("Playing A"));

    let path = s.w.app.doc.path.clone().unwrap();
    s.w.app.project.save_to_file(&path).unwrap();
    s.w.app.project = daw_core::Project::load_from_file(&path).unwrap();
    s.step();
    assert!(s.shows("Playing A"));
    s.click("Version B");
    assert_eq!(s.pitches(), bars([67, 67, 71, 71]));
    assert!(s.exported().0 == b_file);
}

#[test]
fn a_click_on_the_take_label_opens_and_closes_the_lanes() {
    for audio in [true, false] {
        let mut s = session(1440., 900.);
        s.w.app.recording.midi_overdub = false;
        s.w.app.timeline.expanded_takes.clear();
        for take in 0..2 {
            if audio {
                s.record(0, 4, 0.2 + 0.2 * take as f32);
            } else {
                s.play(0, 4, 60 + take);
            }
        }
        for open in [true, false, true] {
            let label = s.w.app.timeline.take_pill_rects[0].2;
            s.w.click_at(label.center());
            s.step();
            assert_eq!(s.shows("Save as version A"), open, "audio: {audio}");
            // Two separate clicks, not a double-click.
            for _ in 0..40 {
                s.step();
            }
        }
    }
}

#[test]
fn recording_over_a_keyboard_comp_keeps_it_as_a_version() {
    let mut s = keyboard_part();
    let comp = s.pitches();
    s.click("Version A");
    s.w.app
        .project
        .delete_take_version(s.track, s.w.app.project.tracks[0].take_versions.saved[0].id);
    s.step();
    s.play(0, 4, 71);
    let message = s.message();
    assert!(
        message.contains("what you had is kept as version “Before take 4”"),
        "{message}"
    );
    assert_eq!(s.pitches(), bars([71; 4]));
    s.click("Version Before take 4");
    assert_eq!(s.pitches(), comp);
}

#[test]
fn an_overdub_goes_into_the_chosen_takes_and_is_never_lost() {
    let mut s = keyboard_part();
    let a = s.pitches();
    s.w.app.recording.midi_overdub = true;
    s.play(0, 3, 40);
    assert_eq!(
        s.w.app.project.tracks[0].clips.len(),
        4,
        "no clip on top of another"
    );
    assert!(s.message().contains("Overdubbed 12"), "{}", s.message());
    let overdubbed = s.pitches();
    assert_eq!(overdubbed.len(), 28);
    assert!(s.shows("Playing A, edited"));

    s.click("Version A");
    assert_eq!(s.pitches(), a);
    let message = s.message();
    assert!(
        message.contains("What you had is kept as version “A edited”"),
        "{message}"
    );
    s.click("Version A edited");
    assert_eq!(s.pitches(), overdubbed);
    // The switch and the version it made are one undo step.
    s.w.app.perform_undo(0.);
    s.w.app.perform_undo(0.);
    s.step();
    assert!(!s.shows("Version A edited"));
    assert_eq!(s.pitches(), overdubbed);
}

#[test]
fn the_keyboard_part_that_plays_is_the_version_on_screen() {
    let mut s = session(1440., 900.);
    s.w.app.recording.midi_overdub = false;
    // Take 1 rests in the second bar, take 2 in the first.
    s.play(0, 2, 60);
    let clip = s.w.app.project.tracks[0].clips[0].id;
    let clip = s.w.app.project.clip_mut(s.track, clip).unwrap();
    clip.notes.retain(|n| n.start_tick < BAR);
    s.play(0, 2, 72);
    let clip = s.w.app.project.tracks[0].clips[0].id;
    let clip = s.w.app.project.clip_mut(s.track, clip).unwrap();
    clip.notes.retain(|n| n.start_tick >= BAR);
    s.w.app.project.normalize_derived_state();
    s.step();
    s.click("Save as version A");
    s.swipe(1, 0..8);
    s.click("Save as version B");
    let mut engine = crate::edit::tests::attach_engine(&mut s.w.app);
    s.step();
    s.click("Version A");
    engine.render_interleaved_f32(&mut [0.; 512], 2);
    s.step();
    s.w.app.toggle_play_or_finish_recording(0.);
    let mut played = Vec::new();
    let mut block = [0.; 512];
    while played.len() < 4 * 48_000 {
        engine.render_interleaved_f32(&mut block, 2);
        played.extend(block.iter().step_by(2));
    }
    let loud = |samples: &[f32]| samples.iter().fold(0_f32, |a, b| a.max(b.abs())) > 0.01;
    // Left alone for a beat, so that what was still ringing is gone.
    assert!(!loud(&played[..95_000]), "take 2 rests here");
    assert!(loud(&played[96_000..]));
}

#[test]
fn a_keyboard_clip_has_take_versions_in_its_menu() {
    let mut s = keyboard_part();
    let lanes = &s.w.app.timeline.last_lane_rects;
    let lane = lanes.iter().find(|l| l.0 == s.track).unwrap().1;
    let pos = lane.left_center() + egui::vec2(50., 0.);
    for pressed in [true, false] {
        s.w.step(vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                pressed,
                button: egui::PointerButton::Secondary,
                modifiers: egui::Modifiers::NONE,
            },
        ]);
    }
    s.step();
    assert!(
        s.w.nodes
            .iter()
            .any(|(text, _, _)| text.starts_with("Take Versions")),
        "{:?}",
        s.w.nodes.iter().map(|n| &n.0).collect::<Vec<_>>()
    );
}
