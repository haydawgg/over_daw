//! The keyboard, Edit menu and command palette must share the time selection.
use super::*;
use crate::clipboard::{self, ClipboardItem};
use crate::timeline::{EditMode, TimeRange};
use crate::{EditorFocus, SelectedClip};

const BEAT: u64 = daw_core::PPQ as u64;

fn arrangement() -> (Window, [u64; 3]) {
    let mut w = Window::new(1440., 900.);
    w.app.project = crate::empty_project();
    let a = w.app.project.tracks[0].id;
    let b = w.app.project.add_track("Middle").unwrap();
    let c = w.app.project.add_track("Outside").unwrap();
    w.app.selected_track_id = Some(b);
    w.app.selected_clip = None;
    w.app.recording.arm_follows = false;
    w.app.focus.editor = EditorFocus::Timeline;
    w.app.timeline.set_edit_mode(EditMode::Range);
    w.app.timeline.pixels_per_beat = 16.;
    w.app.timeline.snap = daw_core::GridDivision::Beat;
    w.step(vec![]);
    (w, [a, b, c])
}

fn upward_drag(w: &mut Window, rows: [u64; 3], start: u64, end: u64) {
    let pos = |row, tick| {
        let rect = w
            .app
            .timeline
            .last_lane_rects
            .iter()
            .find(|l| l.0 == row)
            .unwrap()
            .1;
        egui::pos2(
            rect.left() + tick as f32 / BEAT as f32 * w.app.timeline.pixels_per_beat,
            rect.center().y + 6.,
        )
    };
    let from = pos(rows[1], start);
    let to = pos(rows[0], end);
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
        w.step(vec![event]);
    }
    assert_eq!(
        w.app.timeline.active_range(),
        Some(&TimeRange {
            start,
            end,
            tracks: vec![rows[0], rows[1]]
        })
    );
    assert_eq!(
        w.app.selected_track_id,
        Some(rows[1]),
        "drag started on the lower row"
    );
    assert_eq!(w.app.selected_clip, None);
}

#[derive(Debug, Clone, Copy)]
enum Via {
    Keys,
    Menu,
    Palette,
}

fn edit_menu(w: &mut Window, label: &str) {
    let at = |w: &Window, label: &str| {
        w.nodes
            .iter()
            .filter(|(s, _, _)| s == label || s.starts_with(&format!("{label} ")))
            // "Duplicate Ctrl+D", not "Duplicate Linked Alt+D".
            .min_by_key(|(s, _, _)| s.len())
            .unwrap_or_else(|| {
                panic!(
                    "No {label} in {:?}",
                    w.nodes.iter().map(|x| &x.0).collect::<Vec<_>>()
                )
            })
            .2
            .center()
    };
    w.click_at(at(w, "Edit"));
    w.step(vec![]);
    w.click_at(at(w, label));
    w.step(vec![]);
}

fn invoke(w: &mut Window, via: Via, command: &str, input: Vec<egui::Event>) {
    match via {
        Via::Keys => w.step(input),
        Via::Menu => edit_menu(w, command),
        Via::Palette => invoke_palette(w, command),
    }
    w.step(vec![]);
}

#[test]
fn range_paste_at_upward_highlight_from_keyboard_edit_menu_and_palette() {
    for via in [Via::Keys, Via::Menu, Via::Palette] {
        for use_range in [false, true] {
            let (mut w, rows @ [a, b, c]) = arrangement();
            let source = w.app.project.add_clip(c, "Source", 0, BEAT).unwrap();
            let copied =
                ClipboardItem::from_clips(&w.app.project, &[(c, SelectedClip::Midi(source))])
                    .unwrap();
            let external = {
                let ctx = egui::Context::default();
                let mut frame = ctx.run_ui(Default::default(), |ui| {
                    clipboard::store(ui.ctx(), copied.clone())
                });
                let copied_text = clipboard::copied_text(&frame).unwrap();
                frame.textures_delta.clear();
                copied_text
            };
            clipboard::store(&w.ctx, copied);
            let (row, tick) = if use_range {
                upward_drag(&mut w, rows, 16 * BEAT, 20 * BEAT);
                (a, 16 * BEAT)
            } else {
                w.app.timeline.set_edit_mode(EditMode::Clips);
                (b, 0)
            };
            w.step(vec![]);
            let before = w.app.project.clone();
            invoke(&mut w, via, "Paste", vec![egui::Event::Paste(external)]);
            assert_eq!(
                w.app
                    .project
                    .track(row)
                    .unwrap()
                    .clips
                    .iter()
                    .map(|c| c.start_tick)
                    .collect::<Vec<_>>(),
                [tick],
                "{via:?} range={use_range}"
            );
            assert_eq!(w.app.edits.undo_len(), 1, "{via:?}");
            w.app.perform_undo(w.time);
            assert_eq!(w.app.project, before, "{via:?}");
        }
    }
}

#[test]
fn range_duplicate_flows_from_keys_edit_menu_and_palette_without_a_selected_clip() {
    for via in [Via::Keys, Via::Menu, Via::Palette] {
        let (mut w, rows @ [a, b, c]) = arrangement();
        let start = 4 * BEAT;
        let end = 12 * BEAT;
        let len = end - start;
        // A clip crossing the left boundary, then two gaps: between rows
        // and before the audio clip. Later clips and the third row stay.
        let m = w
            .app
            .project
            .add_clip(a, "Long", start - BEAT, 3 * BEAT)
            .unwrap();
        let audio = w
            .app
            .project
            .add_audio_clip(b, "Pickup", "silent.wav", start + 4 * BEAT, BEAT)
            .unwrap();
        w.app.project.add_clip(b, "Keep", end + len, BEAT).unwrap();
        w.app.project.add_clip(c, "Untouched", end, BEAT).unwrap();
        let item = ClipboardItem::Notes(vec![]);
        clipboard::store(&w.ctx, item.clone());
        upward_drag(&mut w, rows, start, end);
        let before = w.app.project.clone();
        invoke(
            &mut w,
            via,
            "Duplicate",
            modified_key(egui::Key::D, egui::Modifiers::COMMAND),
        );
        let p = &w.app.project;
        assert_eq!(p.track(a).unwrap().clips.len(), 2, "{via:?}");
        assert_eq!(p.clip(a, m), before.clip(a, m));
        assert_eq!(p.audio_clip(b, audio), before.audio_clip(b, audio));
        let copy = &p.track(a).unwrap().clips[1];
        assert_ne!(copy.id, m);
        assert_eq!((copy.start_tick, copy.length_ticks), (end, 2 * BEAT));
        let ac = &p.track(b).unwrap().audio_clips[1];
        assert_eq!(
            (ac.file_path.as_str(), ac.start_tick, ac.length_ticks),
            ("silent.wav", end + 4 * BEAT, BEAT)
        );
        assert_eq!(p.track(b).unwrap().clips, before.track(b).unwrap().clips);
        assert_eq!(p.track(c), before.track(c));
        assert_eq!(clipboard::in_app(&w.ctx), Some(item));
        assert_eq!(w.app.edits.undo_len(), 1);
        assert_eq!(
            w.app.timeline.active_range(),
            Some(&TimeRange {
                start: end,
                end: end + len,
                tracks: vec![a, b]
            })
        );
        let after = p.clone();
        w.app.perform_undo(w.time);
        assert_eq!(w.app.project, before);
        w.app.perform_redo(w.time);
        assert_eq!(w.app.project, after);
    }
}
