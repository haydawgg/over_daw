// Linked phrases from the arrangement: the clip menu, the marks, what the
// status bar says, and recording, pasting and playing a linked clip.
use super::*;
use crate::{CommandId, SelectedClip};
use daw_core::Project;

const BAR: u64 = 3840;

struct Song {
    w: Window,
    track: u64,
    verse: u64,
}

fn song() -> Song {
    let mut p = Project::demo_4bar();
    p.tracks.truncate(1);
    p.tracks[0].clips.clear();
    p.markers.clear();
    let track = p.tracks[0].id;
    let verse = p.add_clip(track, "Hook", 0, BAR).unwrap();
    p.add_note(track, verse, 60, 90, 0, 480).unwrap();
    p.add_note(track, verse, 64, 90, 1920, 480).unwrap();
    let mut w = Window::new(1600., 900.);
    w.app.project = p;
    w.app.edits = Default::default();
    w.settle();
    Song { w, track, verse }
}

impl Song {
    fn clips(&self) -> Vec<u64> {
        let track = self.w.app.project.track(self.track).unwrap();
        let mut clips: Vec<_> = track.clips.iter().map(|c| (c.start_tick, c.id)).collect();
        clips.sort_unstable();
        clips.into_iter().map(|(_, id)| id).collect()
    }

    fn pitches(&self, clip: u64) -> Vec<u8> {
        let clip = self.w.app.project.clip(self.track, clip).unwrap();
        clip.notes.iter().map(|n| n.pitch).collect()
    }

    fn select(&mut self, clips: &[u64]) {
        let app = &mut self.w.app;
        app.timeline.selection = clips
            .iter()
            .map(|&id| (self.track, SelectedClip::Midi(id)))
            .collect();
        app.selected_track_id = Some(self.track);
        app.selected_clip = clips.first().map(|&id| SelectedClip::Midi(id));
        app.focus.editor = crate::EditorFocus::Timeline;
        self.w.settle();
    }

    fn run(&mut self, id: CommandId) {
        assert!(self.w.app.command_enabled(id, &self.w.ctx), "{id:?}");
        self.w.app.run_command(id, &self.w.ctx.clone(), self.w.time);
        self.w.step(vec![]);
        self.w.step(vec![]);
    }

    /// Opens a clip's menu with the right mouse button and picks an entry.
    fn menu(&mut self, clip: u64, entry: &str) {
        let start = self
            .w
            .app
            .project
            .clip(self.track, clip)
            .unwrap()
            .start_tick;
        let (_, lane) = self.w.app.timeline.last_lane_rects[0];
        let x = start as f32 / 960. * self.w.app.timeline.pixels_per_beat;
        let at = egui::pos2(lane.left() + x + 40., lane.center().y);
        let press = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Secondary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        self.w.step(vec![egui::Event::PointerMoved(at)]);
        self.w.step(vec![press(true)]);
        self.w.step(vec![press(false)]);
        self.w.settle();
        let entry = self.w.find(entry).center();
        self.w.click_at(entry);
        self.w.step(vec![]);
    }

    fn has(&self, label: &str) -> bool {
        self.w
            .nodes
            .iter()
            .any(|(text, ..)| text.starts_with(label))
    }

    fn status(&self) -> String {
        self.w.app.toast_state().0.unwrap_or_default()
    }

    fn transpose(&mut self, clip: u64, by: i8) {
        let track = self.track;
        self.w.app.edit(crate::edit::Sync::SEQUENCE, |app| {
            assert!(app.project.transpose_clip(track, clip, by));
        });
        self.w.step(vec![]);
    }
}

#[test]
fn the_clip_menu_links_marks_and_unlinks() {
    let mut s = song();
    let verse = s.verse;
    s.menu(verse, "Duplicate Linked");
    let [_, copy] = s.clips()[..] else { panic!() };
    assert_eq!(s.w.app.project.linked_copies(verse).len(), 2);
    assert_eq!(s.w.app.edits.undo_len(), 1);
    assert!(s.status().contains("linked"), "{}", s.status());
    s.w.settle();
    assert!(s.has("Hook, linked phrase, 2 copies"));
    // A copy of a linked clip is linked with no extra step.
    s.menu(copy, "Duplicate");
    let third = s.clips()[2];
    assert_eq!(s.w.app.project.linked_copies(verse).len(), 3);
    s.transpose(third, 5);
    assert_eq!(s.pitches(verse), [65, 69]);
    assert_eq!(s.pitches(copy), [65, 69]);

    s.menu(copy, "Make Independent");
    assert_eq!(
        s.status(),
        "“Hook” is independent now · 2 others stay linked"
    );
    s.transpose(copy, -5);
    assert_eq!(s.pitches(verse), [65, 69]);
    s.w.app.perform_undo(1.);
    s.w.app.perform_undo(1.);
    assert_eq!(s.w.app.project.linked_copies(copy).len(), 3);
}

#[test]
fn clips_copied_before_linking_existed_can_be_linked() {
    let mut s = song();
    let verse = s.verse;
    s.select(&[verse]);
    s.run(CommandId::Duplicate);
    let copy = s.clips()[1];
    assert!(s.w.app.project.linked_copies(verse).is_empty());
    s.select(&[verse, copy]);
    s.run(CommandId::LinkClips);
    assert_eq!(s.w.app.project.linked_copies(verse), [verse, copy]);
    assert!(s.status().starts_with("Linked 2 clips"), "{}", s.status());
    assert!(!s.w.app.command_enabled(CommandId::LinkClips, &s.w.ctx));
    s.run(CommandId::MakeIndependent);
    assert_eq!(s.status(), "2 linked clips are independent now");
    s.transpose(copy, 1);
    s.select(&[verse, copy]);
    assert!(!s.w.app.command_enabled(CommandId::LinkClips, &s.w.ctx));
}

#[test]
fn splitting_a_linked_clip_says_what_happened() {
    let mut s = song();
    let verse = s.verse;
    s.select(&[verse]);
    s.run(CommandId::DuplicateLinked);
    s.run(CommandId::Duplicate);
    s.select(&[verse]);
    s.w.app.transport.playhead_tick = BAR / 2;
    s.run(CommandId::Split);
    assert!(
        s.status()
            .contains("“Hook” is independent now · 2 others stay linked"),
        "{}",
        s.status()
    );
    let clips = s.clips();
    assert_eq!(clips.len(), 4);
    assert_eq!(s.w.app.project.linked_copies(clips[2]).len(), 2);
    assert_eq!(s.pitches(clips[3]), [60, 64]);
}

#[test]
fn cut_paste_and_repeat_keep_the_phrase() {
    let mut s = song();
    let verse = s.verse;
    s.select(&[verse]);
    s.run(CommandId::DuplicateLinked);
    let copy = s.clips()[1];
    s.select(&[copy]);
    s.run(CommandId::Cut);
    s.w.app.transport.playhead_tick = 4 * BAR;
    s.run(CommandId::Paste);
    let pasted = s.clips()[1];
    assert_eq!(s.w.app.project.linked_copies(verse), [verse, pasted]);
    assert!(s.status().ends_with("linked"), "{}", s.status());
    // The phrase changes after a copy: the paste brings the copied notes.
    s.select(&[pasted]);
    s.run(CommandId::Copy);
    s.transpose(verse, 2);
    s.w.app.transport.playhead_tick = 8 * BAR;
    s.run(CommandId::Paste);
    assert!(s.status().contains("independent"), "{}", s.status());
    assert_eq!(s.pitches(s.clips()[2]), [60, 64]);
    assert_eq!(s.pitches(pasted), [62, 66]);

    let region = &mut s.w.app.project.transport.loop_region;
    (region.enabled, region.start_tick, region.end_tick) = (true, 0, 3 * BAR);
    s.select(&[verse]);
    s.run(CommandId::RepeatToLoopEnd);
    assert_eq!(s.w.app.project.linked_copies(verse).len(), 4);
    assert!(s.status().ends_with("linked"), "{}", s.status());
}

#[test]
fn a_linked_song_plays_and_exports_like_one_written_out_by_hand() {
    let mut s = song();
    let verse = s.verse;
    s.select(&[verse]);
    s.run(CommandId::DuplicateLinked);
    s.run(CommandId::Duplicate);
    let clips = s.clips();
    s.transpose(clips[1], 3);
    s.transpose(clips[2], 1);
    let linked = s.w.app.project.clone();
    // The same edits to three separate clips.
    let mut plain = song().w.app.project.clone();
    let track = plain.tracks[0].id;
    let source = plain.tracks[0].clips[0].id;
    plain.transpose_clip(track, source, 4);
    for bar in 1..3 {
        let source = daw_core::model::TimelineClip::Midi(source);
        let copy = daw_core::model::ClipPlacement::Copy;
        plain.place_timeline_clip(track, source, track, bar * BAR, copy);
    }
    let played = |p: &Project| -> Vec<_> {
        let events = p.compile_sequence().events;
        events
            .iter()
            .map(|e| (e.tick, e.pitch, e.velocity))
            .collect()
    };
    assert_eq!(played(&linked), played(&plain));
    assert_eq!(
        daw_core::export_project_to_midi_bytes(&linked).unwrap(),
        daw_core::export_project_to_midi_bytes(&plain).unwrap()
    );
}
