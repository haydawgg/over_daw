use super::*;
use crate::{DawApp, SelectedClip};

struct Editor {
    ctx: egui::Context,
    view: PianoRollView,
    project: Project,
    track: u64,
    clip: u64,
}

impl Editor {
    fn new() -> Self {
        let mut project = crate::blank_project();
        let track = project.tracks[0].id;
        let clip = &mut project.tracks[0].clips[0];
        clip.length_ticks = 3840;
        let clip = clip.id;
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        Self {
            ctx,
            view: PianoRollView::default(),
            project,
            track,
            clip,
        }
    }

    fn frame(&mut self, events: Vec<egui::Event>) -> (PianoRollOutput, egui::FullOutput) {
        self.frame_at_height(events, 460.0)
    }

    fn frame_at_height(
        &mut self,
        events: Vec<egui::Event>,
        height: f32,
    ) -> (PianoRollOutput, egui::FullOutput) {
        let mut response = Default::default();
        let mut frame = self.ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(850.0, height),
                )),
                focused: true,
                events,
                ..Default::default()
            },
            |ui| {
                response = self.view.ui(
                    ui,
                    &mut self.project,
                    Some(self.track),
                    Some(self.clip),
                    &mut EditorFocus::PianoRoll,
                    0,
                    None,
                )
            },
        );
        frame.textures_delta.clear();
        (response, frame)
    }

    fn click(&mut self, pos: egui::Pos2) -> PianoRollOutput {
        self.frame(vec![egui::Event::PointerMoved(pos)]);
        let input = |pressed| {
            vec![egui::Event::PointerButton {
                pos,
                pressed,
                button: egui::PointerButton::Primary,
                modifiers: egui::Modifiers::NONE,
            }]
        };
        self.frame(input(true));
        self.frame(input(false)).0
    }

    fn double_click(&mut self, pos: egui::Pos2) -> PianoRollOutput {
        self.click(pos);
        self.click(pos)
    }
}

fn gutter_pos(view: &PianoRollView, pitch: u8) -> egui::Pos2 {
    let (rect, offset) = view.last_viewport.unwrap();
    let row = view.row_of_pitch(pitch).unwrap() as f32;
    egui::pos2(
        rect.left() - 36.0,
        rect.top() - offset.y + (row + 0.5) * view.row_height,
    )
}

fn gutter_button(pos: egui::Pos2, pressed: bool, modifiers: egui::Modifiers) -> egui::Event {
    egui::Event::PointerButton {
        pos,
        pressed,
        button: egui::PointerButton::Primary,
        modifiers,
    }
}

#[test]
fn gutter_selects_only_this_pitch_in_this_clip_then_quantizes_offscreen_hits() {
    let (mut app, ctx, track, clip) = drum_paint_app();
    app.project.clip_mut(track, clip).unwrap().length_ticks = 19_200;
    let hit = app.project.add_note(track, clip, 42, 80, 250, 100).unwrap();
    let kick = app.project.add_note(track, clip, 36, 95, 250, 100).unwrap();
    let late = app
        .project
        .add_note(track, clip, 42, 90, 15_410, 100)
        .unwrap();
    let other = app.project.add_clip(track, "ghost", 0, 3840).unwrap();
    app.project
        .add_note(track, other, 42, 100, 250, 100)
        .unwrap();
    app.piano_roll.show_ghosts = true;
    app.piano_roll.drum_step_mode = true;
    drum_frame(&mut app, &ctx, track, clip, vec![]);
    let hat = gutter_pos(&app.piano_roll, 42);
    drum_frame(
        &mut app,
        &ctx,
        track,
        clip,
        vec![egui::Event::PointerMoved(hat)],
    );
    assert!(
        app.piano_roll
            .hover_hint
            .unwrap()
            .contains("select the row")
    );
    app.focus.editor = EditorFocus::Timeline;
    app.piano_roll.selected_notes = vec![kick];
    for pressed in [true, false] {
        let out = drum_frame(
            &mut app,
            &ctx,
            track,
            clip,
            vec![gutter_button(hat, pressed, egui::Modifiers::COMMAND)],
        );
        if pressed {
            assert_eq!(out.status.as_deref(), Some("2 notes selected"));
        }
        assert!(out.audition_events.is_empty());
        assert!(!out.sequence_dirty && !out.gesture_active && !out.discrete_edited);
    }
    assert_eq!(app.focus.editor, EditorFocus::PianoRoll);
    assert_eq!(app.piano_roll.selected_notes, [hit, late]);
    assert_eq!(app.edits.undo_len(), 0);

    let out = drum_frame(
        &mut app,
        &ctx,
        track,
        clip,
        vec![egui::Event::Key {
            key: egui::Key::Q,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }],
    );
    assert!(out.sequence_dirty && out.discrete_edited);
    let starts: Vec<_> = clip_notes(&app, track, clip)
        .iter()
        .map(|n| n.start_tick)
        .collect();
    assert_eq!(starts, [240, 250, 15_360]);
    assert_eq!(clip_notes(&app, track, other)[0].start_tick, 250);
    assert_eq!(app.edits.undo_len(), 1);
}

#[test]
fn gutter_shift_toggles_whole_folded_rows_not_individual_notes() {
    let mut editor = Editor::new();
    let (t, c) = (editor.track, editor.clip);
    let a = editor.project.add_note(t, c, 60, 90, 0, 120).unwrap();
    let b = editor.project.add_note(t, c, 60, 90, 240, 120).unwrap();
    let other = editor.project.add_note(t, c, 72, 90, 480, 120).unwrap();
    editor.view.pitch_view_mode = PitchViewMode::FoldUsed;
    editor.frame(vec![]);
    editor.view.selected_notes = vec![a, other];
    let pos = gutter_pos(&editor.view, 60);
    let mods = egui::Modifiers::COMMAND | egui::Modifiers::SHIFT;
    for expected in [vec![a, b, other], vec![other]] {
        editor.frame(vec![egui::Event::PointerMoved(pos)]);
        let (out, _) = editor.frame(vec![
            gutter_button(pos, true, mods),
            gutter_button(pos, false, mods),
        ]);
        assert!(out.audition_events.is_empty());
        assert_eq!(editor.view.selected_notes, expected);
    }
    // The space below the last folded row isn't a key.
    let blank = pos + egui::vec2(0., 40.);
    editor.frame(vec![egui::Event::PointerMoved(blank)]);
    editor.frame(vec![gutter_button(blank, true, egui::Modifiers::COMMAND)]);
    assert_eq!(editor.view.selected_notes, [other]);
}

#[test]
fn gutter_does_not_switch_between_selecting_and_auditioning_mid_press() {
    let mut editor = Editor::new();
    let (t, c) = (editor.track, editor.clip);
    let id = editor.project.add_note(t, c, 61, 80, 0, 120).unwrap();
    editor.frame(vec![]);
    let a = gutter_pos(&editor.view, 61);
    let b = gutter_pos(&editor.view, 60);
    let none = egui::Modifiers::NONE;
    editor.frame(vec![egui::Event::PointerMoved(a)]);
    for event in [
        gutter_button(a, true, egui::Modifiers::COMMAND),
        egui::Event::PointerMoved(b),
        gutter_button(b, false, none),
    ] {
        let (out, _) = editor.frame(vec![event]);
        assert!(out.audition_events.is_empty());
        assert_eq!(editor.view.selected_notes, [id]);
    }
    let (on, _) = editor.frame(vec![gutter_button(b, true, none)]);
    let (glide, _) = editor.frame(vec![egui::Event::PointerMoved(a)]);
    let (off, _) = editor.frame(vec![gutter_button(a, false, none)]);
    assert_eq!(on.audition_events, [(t, true, 60, 105)]);
    assert_eq!(
        glide.audition_events,
        [(t, false, 60, 0), (t, true, 61, 105)]
    );
    assert_eq!(off.audition_events, [(t, false, 61, 0)]);
    assert_eq!(editor.view.selected_notes, [id]);
}

#[test]
fn opening_or_resizing_a_clip_frames_both_extreme_notes() {
    let mut editor = Editor::new();
    for pitch in [24, 96] {
        editor
            .project
            .add_note(editor.track, editor.clip, pitch, 100, 0, 240)
            .unwrap();
    }
    for height in [460.0, 320.0] {
        editor.frame_at_height(vec![], height);
        let (viewport, offset) = editor.view.last_viewport.unwrap();
        let row = editor.view.row_height;
        let top = pitch_to_y(0.0, 96, row, &editor.view.visible_pitches) - offset.y;
        let bottom = pitch_to_y(0.0, 24, row, &editor.view.visible_pitches) + row - offset.y;
        assert!(
            top >= row - 1.0 && bottom <= viewport.height() - row + 1.0,
            "visible height {}, note bounds {top}..{bottom}, row {row}",
            viewport.height()
        );
    }
    let (viewport, _) = editor.view.last_viewport.unwrap();
    editor.click(viewport.center());
    assert!(editor.view.fitted_height.is_none());
}

#[test]
fn erase_tool_deletes_the_clicked_note_as_one_edit_and_keys_switch_tools() {
    let mut editor = Editor::new();
    editor.frame(vec![]);
    let pos = egui::pos2(112.0, 160.0);
    // In Edit, creation takes a double-click (a plain click only deselects).
    editor.double_click(pos);
    assert_eq!(editor.project.tracks[0].clips[0].notes.len(), 1);

    let key = |key| {
        vec![
            egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            },
            egui::Event::Key {
                key,
                physical_key: None,
                pressed: false,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            },
        ]
    };
    editor.frame(key(egui::Key::Num3));
    assert_eq!(editor.view.tool, NoteTool::Erase);
    let released = editor.click(pos);
    assert!(released.discrete_edited);
    assert!(editor.project.tracks[0].clips[0].notes.is_empty());
    // Clicking empty grid with the eraser draws nothing.
    let released = editor.click(pos);
    assert!(!released.discrete_edited);
    assert!(editor.project.tracks[0].clips[0].notes.is_empty());

    editor.frame(key(egui::Key::Num2));
    assert_eq!(editor.view.tool, NoteTool::Draw);
    editor.frame(key(egui::Key::Num1));
    assert_eq!(editor.view.tool, NoteTool::Edit);
}

#[test]
fn scale_degrees_mark_roots_and_skip_outside_notes() {
    // D Dorian: D E F G A B C.
    assert_eq!(scale_degree(62, 2, ScaleKind::Dorian), Some(true));
    assert_eq!(scale_degree(65, 2, ScaleKind::Dorian), Some(false));
    assert_eq!(scale_degree(66, 2, ScaleKind::Dorian), None);
    assert_eq!(scale_degree(0, 0, ScaleKind::Major), Some(true));
    assert_eq!(scale_degree(127, 0, ScaleKind::Major), Some(false)); // G9
    assert_eq!(scale_degree(61, 9, ScaleKind::MinorPentatonic), None); // C# in A minor pent.
}

#[test]
fn chord_pitches_for_every_quality_from_c() {
    let cases: [(ChordKind, &[u8]); 9] = [
        (ChordKind::Major, &[60, 64, 67]),
        (ChordKind::Minor, &[60, 63, 67]),
        (ChordKind::Major7, &[60, 64, 67, 71]),
        (ChordKind::Minor7, &[60, 63, 67, 70]),
        (ChordKind::Dominant7, &[60, 64, 67, 70]),
        (ChordKind::CustomDim, &[60, 63, 66]),
        (ChordKind::Augmented, &[60, 64, 68]),
        (ChordKind::Sus4, &[60, 65, 67]),
        (ChordKind::Sus2, &[60, 62, 67]),
    ];
    for (kind, expected) in cases {
        assert_eq!(chord_pitches(0, kind), expected, "{kind:?} from C");
        assert_eq!(
            &chord_pitches(0, kind)[..],
            kind.intervals()
                .iter()
                .map(|interval| 60 + interval)
                .collect::<Vec<u8>>(),
            "{kind:?} intervals from C"
        );
    }
    assert_eq!(ChordKind::CustomDim.label(), "Diminished");
}

#[test]
fn chord_pitches_wrap_root_pitch_classes() {
    // B major = B, D#, F# (pitch classes 11, 3, 6).
    let pitches = chord_pitches(11, ChordKind::Major);
    assert_eq!(pitches, vec![71, 75, 78]);
    assert_eq!(
        pitches.iter().map(|p| p % 12).collect::<Vec<u8>>(),
        vec![11, 3, 6]
    );
    // Root pitch classes are normalized modulo 12.
    assert_eq!(
        chord_pitches(12, ChordKind::Major),
        chord_pitches(0, ChordKind::Major)
    );
    assert_eq!(chord_pitches(23, ChordKind::Major), pitches);
}

#[test]
fn chord_pitches_are_in_range_and_strictly_ascending() {
    for root in 0..24u8 {
        for kind in ChordKind::ALL {
            let pitches = chord_pitches(root, kind);
            assert_eq!(
                pitches.len(),
                kind.intervals().len(),
                "{kind:?} root {root}"
            );
            assert!(
                pitches.iter().all(|&p| (0..=127).contains(&p)),
                "{kind:?} root {root}: {pitches:?}"
            );
            assert!(
                pitches.windows(2).all(|pair| pair[0] < pair[1]),
                "{kind:?} root {root} not strictly ascending: {pitches:?}"
            );
        }
    }
}

#[test]
fn insert_chord_creates_notes_with_expected_pitches_and_duration() {
    let mut editor = Editor::new();
    let ids = insert_chord(
        &mut editor.project,
        (editor.track, editor.clip),
        None,
        0,
        ChordKind::Major,
        480,
        960,
    );
    assert_eq!(ids.len(), 3);
    let clip = editor.project.clip(editor.track, editor.clip).unwrap();
    assert_eq!(clip.notes.len(), 3);
    assert_eq!(
        clip.notes.iter().map(|n| n.pitch).collect::<Vec<u8>>(),
        vec![60, 64, 67]
    );
    assert_eq!(clip.notes.iter().map(|n| n.id).collect::<Vec<u64>>(), ids);
    for note in &clip.notes {
        assert_eq!(note.start_tick, 480);
        assert_eq!(note.duration_ticks, 960);
        assert_eq!(note.velocity, 100);
    }
}

#[test]
fn insert_chord_truncates_duration_at_clip_end() {
    let mut editor = Editor::new();
    // Clip is 3840 ticks; a bar starting 240 ticks before the end keeps 240.
    let ids = insert_chord(
        &mut editor.project,
        (editor.track, editor.clip),
        None,
        0,
        ChordKind::Minor7,
        3_600,
        1_920,
    );
    assert_eq!(ids.len(), 4);
    let clip = editor.project.clip(editor.track, editor.clip).unwrap();
    assert_eq!(clip.notes.len(), 4);
    for note in &clip.notes {
        assert_eq!(note.start_tick, 3_600);
        assert_eq!(note.duration_ticks, 240);
    }
}

#[test]
fn insert_chord_on_looped_clip_clamps_to_the_loop_cycle() {
    // A looped clip (3840 ticks, 1920-tick cycle) edits only its
    // first cycle: notes must truncate at the cycle end and never
    // be created in the repeat zone.
    let mut editor = Editor::new();
    {
        let clip = editor.project.clip_mut(editor.track, editor.clip).unwrap();
        clip.looped = true;
        clip.loop_length_ticks = Some(1_920);
    }
    assert_eq!(
        editable_clip_ticks(editor.project.clip(editor.track, editor.clip).unwrap()),
        1_920
    );
    let ids = insert_chord(
        &mut editor.project,
        (editor.track, editor.clip),
        None,
        0,
        ChordKind::Major,
        1_800,
        960,
    );
    assert_eq!(ids.len(), 3);
    let clip = editor.project.clip(editor.track, editor.clip).unwrap();
    for note in &clip.notes {
        assert_eq!(note.start_tick, 1_800);
        assert_eq!(note.duration_ticks, 120, "truncated at the loop cycle");
    }
    assert!(
        insert_chord(
            &mut editor.project,
            (editor.track, editor.clip),
            None,
            0,
            ChordKind::Major,
            1_920,
            480,
        )
        .is_empty(),
        "no creation at the cycle boundary"
    );
    assert!(
        insert_chord(
            &mut editor.project,
            (editor.track, editor.clip),
            None,
            0,
            ChordKind::Major,
            2_400,
            480,
        )
        .is_empty(),
        "no creation in the repeat zone"
    );
    assert_eq!(
        editor
            .project
            .clip(editor.track, editor.clip)
            .unwrap()
            .notes
            .len(),
        3
    );
}

#[test]
fn insert_chord_past_clip_end_or_zero_duration_inserts_nothing() {
    let mut editor = Editor::new();
    assert!(
        insert_chord(
            &mut editor.project,
            (editor.track, editor.clip),
            None,
            0,
            ChordKind::Major,
            3_840,
            480,
        )
        .is_empty()
    );
    assert!(
        insert_chord(
            &mut editor.project,
            (editor.track, editor.clip),
            None,
            0,
            ChordKind::Major,
            4_800,
            480,
        )
        .is_empty()
    );
    assert!(
        insert_chord(
            &mut editor.project,
            (editor.track, editor.clip),
            None,
            0,
            ChordKind::Major,
            0,
            0,
        )
        .is_empty()
    );
    assert!(
        editor
            .project
            .clip(editor.track, editor.clip)
            .unwrap()
            .notes
            .is_empty()
    );
}

#[test]
fn double_speed_halves_and_half_speed_doubles_durations() {
    let mut editor = Editor::new();
    let id = editor
        .project
        .add_note(editor.track, editor.clip, 60, 100, 0, 480)
        .unwrap();
    editor.view.selected_notes = vec![id];
    let mut out = PianoRollOutput::default();
    editor.view.apply_note_action(
        &editor.ctx,
        &mut editor.project,
        editor.track,
        editor.clip,
        NoteAction::DoubleSpeed,
        0,
        240,
        &mut out,
    );
    assert_eq!(
        editor
            .project
            .clip(editor.track, editor.clip)
            .unwrap()
            .notes[0]
            .duration_ticks,
        240,
        "double speed halves durations"
    );
    editor.view.apply_note_action(
        &editor.ctx,
        &mut editor.project,
        editor.track,
        editor.clip,
        NoteAction::HalfSpeed,
        0,
        240,
        &mut out,
    );
    assert_eq!(
        editor
            .project
            .clip(editor.track, editor.clip)
            .unwrap()
            .notes[0]
            .duration_ticks,
        480,
        "half speed doubles durations"
    );
}

#[test]
fn arrow_right_on_clip_long_note_does_not_jump_to_zero() {
    let mut editor = Editor::new();
    editor.frame(vec![]); // establish the active clip (clears selection)
    // Duration spans the whole clip (3840 ticks): the old clamp target
    // was length - duration = 0, teleporting the note to tick 0.
    let id = editor
        .project
        .add_note(editor.track, editor.clip, 60, 100, 480, 3_840)
        .unwrap();
    editor.view.selected_notes = vec![id];
    editor.frame(vec![
        egui::Event::Key {
            key: egui::Key::ArrowRight,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        },
        egui::Event::Key {
            key: egui::Key::ArrowRight,
            physical_key: None,
            pressed: false,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        },
    ]);
    let start = editor
        .project
        .clip(editor.track, editor.clip)
        .unwrap()
        .notes[0]
        .start_tick;
    assert!(
        start > 480,
        "note moved right, not back to 0: start={start}"
    );
}

#[test]
fn scale_lock_snaps_and_steps_within_the_scale() {
    // C major: nearest snaps C#->D (tie up), next above C is D, below D is C.
    assert_eq!(nearest_scale_pitch(61, 0, ScaleKind::Major), 62);
    assert_eq!(nearest_scale_pitch(60, 0, ScaleKind::Major), 60);
    assert_eq!(next_scale_pitch(60, 0, ScaleKind::Major, true), 62);
    assert_eq!(next_scale_pitch(62, 0, ScaleKind::Major, false), 60);
    assert_eq!(next_scale_pitch(61, 0, ScaleKind::Major, true), 62);
    assert_eq!(next_scale_pitch(61, 0, ScaleKind::Major, false), 60);
}

#[test]
fn velocity_ramp_interpolates_across_notes_and_prefers_the_selection() {
    let note = |id, start_tick| MidiNote {
        channel: None,
        id,
        pitch: 60,
        velocity: 64,
        start_tick,
        duration_ticks: 120,
    };
    let notes = [note(1, 0), note(2, 480), note(3, 960), note(4, 1_920)];
    let lane = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(400.0, 100.0));
    // 0.1 px per tick: notes at x = 0, 48, 96 (and 192, outside the ramp).
    let ramp = velocity_ramp(
        &notes,
        &[],
        0.0,
        0.1,
        lane,
        egui::pos2(96.0, 0.0),
        egui::pos2(0.0, 100.0),
    );
    assert_eq!(ramp, vec![(1, 1), (2, 64), (3, 127)]);
    let ramp = velocity_ramp(
        &notes,
        &[2],
        0.0,
        0.1,
        lane,
        egui::pos2(0.0, 100.0),
        egui::pos2(96.0, 0.0),
    );
    assert_eq!(ramp, vec![(2, 64)]);
}

#[test]
fn edit_tool_click_adds_a_note_unless_it_has_a_selection_to_clear() {
    let mut editor = Editor::new();
    editor.frame(vec![]);
    // Edit tool, nothing selected: a plain click inside the clip draws a
    // note and leaves it unselected, so the next click draws another.
    let response = editor.click(egui::pos2(112.0, 160.0));
    assert!(response.sequence_dirty && response.discrete_edited);
    assert_eq!(editor.project.tracks[0].clips[0].notes.len(), 1);
    assert!(editor.view.selected_notes.is_empty());
    // With a selection, a plain click on empty grid only deselects.
    let id = editor.project.tracks[0].clips[0].notes[0].id;
    editor.view.selected_notes = vec![id];
    let response = editor.click(egui::pos2(200.0, 200.0));
    assert!(!response.sequence_dirty && !response.discrete_edited);
    assert_eq!(editor.project.tracks[0].clips[0].notes.len(), 1);
    assert!(editor.view.selected_notes.is_empty());
    // Outside the clip nothing is drawn, even by a double-click.
    let response = editor.double_click(egui::pos2(435.0, 160.0));
    assert!(!response.sequence_dirty && !response.discrete_edited);
    assert_eq!(editor.project.tracks[0].clips[0].notes.len(), 1);
}

#[test]
fn delete_after_clicking_a_note_preserves_its_clip_and_other_notes() {
    let mut editor = Editor::new();
    let (track, clip) = (editor.track, editor.clip);
    editor
        .project
        .add_note(track, clip, 60, 100, 0, 240)
        .unwrap();
    let keep = editor
        .project
        .add_note(track, clip, 67, 100, 960, 240)
        .unwrap();
    let (_, frame) = editor.frame(vec![]);
    let nodes = frame.platform_output.accesskit_update.unwrap().nodes;
    let bounds = nodes
        .iter()
        .find_map(|(_, n)| {
            n.label()
                .filter(|label| label.starts_with("C4 at tick 0,"))?;
            n.bounds()
        })
        .unwrap();
    editor.click(egui::pos2(
        ((bounds.x0 + bounds.x1) * 0.5) as f32,
        ((bounds.y0 + bounds.y1) * 0.5) as f32,
    ));
    editor.frame(vec![egui::Event::Key {
        key: egui::Key::Delete,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    }]);
    let notes = &editor.project.clip(track, clip).unwrap().notes;
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].id, keep);
}

#[test]
fn numeric_add_note_follows_the_selection_only_when_requested() {
    for (follow, members, selected, expected) in [
        (true, 0, true, Some(5)),
        (false, 8, true, Some(5)),
        (false, 0, true, None),
        (true, 0, false, None),
    ] {
        let mut editor = Editor::new();
        editor.view.show_note_editor = true;
        editor.frame(vec![]);
        editor.view.follow_note_channel = follow;
        editor.project.tracks[0].patch.mpe.members = members;
        let original = editor
            .project
            .add_note_with_channel(editor.track, editor.clip, 67, 100, 960, 240, Some(5))
            .unwrap();
        if selected {
            editor.view.selected_notes.push(original);
        }

        let (_, frame) = editor.frame(vec![]);
        let nodes = frame.platform_output.accesskit_update.unwrap().nodes;
        let button = nodes
            .iter()
            .find_map(|(_, node)| {
                node.label().filter(|name| *name == "Add Note")?;
                node.bounds()
            })
            .expect("numeric Add Note button");
        let result = editor.click(egui::pos2(
            ((button.x0 + button.x1) / 2.) as f32,
            ((button.y0 + button.y1) / 2.) as f32,
        ));
        assert!(result.discrete_edited && result.sequence_dirty);
        let loaded = Project::from_json(&editor.project.to_json_pretty().unwrap()).unwrap();
        let notes = &loaded.clip(editor.track, editor.clip).unwrap().notes;
        assert_eq!(notes.len(), 2);
        let added = notes.iter().find(|n| n.id != original).unwrap();
        assert_eq!(editor.view.selected_notes, [added.id]);
        assert_eq!(
            added.channel, expected,
            "follow={follow}, members={members}, selected={selected}"
        );
    }
}

#[test]
fn note_editor_exposes_named_note_operations() {
    let mut editor = Editor::new();
    editor
        .project
        .add_note(editor.track, editor.clip, 108, 100, 0, 240)
        .unwrap();
    editor.view.show_note_editor = true;
    let (_, frame) = editor.frame(vec![]);
    let update = frame.platform_output.accesskit_update.unwrap();
    let names: Vec<_> = update
        .nodes
        .iter()
        .filter_map(|(_, node)| node.label())
        .collect();
    assert!(names.contains(&"Add Note"));
    assert!(names.contains(&"Delete Note"));
    assert!(
        names
            .iter()
            .any(|label| label.contains("length 240, velocity 100"))
    );
}

fn key(key: egui::Key) -> egui::Event {
    egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::COMMAND,
    }
}

#[test]
fn drag_on_empty_grid_box_selects_and_plain_click_deselects_but_double_click_draws() {
    let mut editor = Editor::new();
    let (track, clip) = (editor.track, editor.clip);
    let _a = editor
        .project
        .add_note(track, clip, 60, 100, 0, 240)
        .unwrap();
    let b = editor
        .project
        .add_note(track, clip, 60, 100, 2_880, 240)
        .unwrap();
    editor.frame(vec![]);

    let start = egui::pos2(150.0, 100.0);
    let end = egui::pos2(400.0, 330.0);
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        pressed,
        button: egui::PointerButton::Primary,
        modifiers: egui::Modifiers::NONE,
    };
    editor.frame(vec![egui::Event::PointerMoved(start)]);
    editor.frame(vec![button(start, true)]);
    editor.frame(vec![egui::Event::PointerMoved(egui::pos2(250.0, 200.0))]);
    editor.frame(vec![egui::Event::PointerMoved(end)]);
    let (out, _) = editor.frame(vec![button(end, false)]);
    assert_eq!(editor.view.selected_notes, vec![b]);
    assert!(!out.sequence_dirty, "box selection must not edit notes");
    assert_eq!(editor.project.tracks[0].clips[0].notes.len(), 2);

    // A plain click on empty grid in Edit only deselects; it draws nothing.
    let out = editor.click(egui::pos2(150.0, 100.0));
    assert!(!out.sequence_dirty, "a plain Edit click must not draw");
    assert!(editor.view.selected_notes.is_empty());
    assert_eq!(editor.project.tracks[0].clips[0].notes.len(), 2);

    // A double-click draws straight away (on the pair's first click here,
    // since the plain click just before counts as the first of the pair),
    // and the new note becomes the only selected one.
    let _out = editor.double_click(egui::pos2(150.0, 100.0));
    let notes = &editor.project.tracks[0].clips[0].notes;
    assert_eq!(notes.len(), 3);
    let drawn = notes.iter().find(|n| n.id != b && n.id != _a).unwrap().id;
    assert_eq!(editor.view.selected_notes, vec![drawn]);
}

#[test]
fn delete_works_after_marquee_select_even_when_external_widget_or_text_edit_had_focus() {
    let mut editor = Editor::new();
    let (track, clip) = (editor.track, editor.clip);
    let a = editor
        .project
        .add_note(track, clip, 60, 100, 0, 240)
        .unwrap();
    let b = editor
        .project
        .add_note(track, clip, 60, 100, 2_880, 240)
        .unwrap();
    editor.frame(vec![]);

    // Simulate a non-text widget (like a timeline clip or button) holding egui focus,
    // and verify Ctrl+A + Delete still deletes the selected notes.
    let mut run_with_external = |focus_ext: bool, events: Vec<egui::Event>| {
        let mut frame = editor.ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(850.0, 460.0),
                )),
                focused: true,
                events,
                ..Default::default()
            },
            |ui| {
                let (_, ext) = ui.allocate_exact_size(
                    egui::vec2(20.0, 20.0),
                    egui::Sense::focusable_noninteractive().union(egui::Sense::click()),
                );
                if focus_ext {
                    ext.request_focus();
                }
                let _ = editor.view.ui(
                    ui,
                    &mut editor.project,
                    Some(track),
                    Some(clip),
                    &mut EditorFocus::PianoRoll,
                    0,
                    None,
                );
            },
        );
        frame.textures_delta.clear();
    };
    run_with_external(true, vec![]);
    run_with_external(false, vec![]);
    assert!(editor.ctx.egui_wants_keyboard_input());
    run_with_external(false, vec![key(egui::Key::A)]);
    assert_eq!(editor.view.selected_notes, vec![a, b]);

    // Now focus a TextEdit, then marquee-drag over `b` (without clicking) and verify
    // Delete removes `b` while leaving `a`.
    let mut draft = "Track 1".to_owned();
    let mut run_with_text = |editor: &mut Editor, focus_text: bool, events: Vec<egui::Event>| {
        let mut frame = editor.ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(850.0, 460.0),
                )),
                focused: true,
                events,
                ..Default::default()
            },
            |ui| {
                let resp = ui.add(egui::TextEdit::singleline(&mut draft));
                if focus_text {
                    resp.request_focus();
                }
                let _ = editor.view.ui(
                    ui,
                    &mut editor.project,
                    Some(track),
                    Some(clip),
                    &mut EditorFocus::PianoRoll,
                    0,
                    None,
                );
            },
        );
        frame.textures_delta.clear();
    };
    run_with_text(&mut editor, true, vec![]);
    run_with_text(&mut editor, false, vec![]);
    assert!(editor.ctx.text_edit_focused());

    // Pressing Delete while TextEdit is actively focused must NOT delete notes.
    let delete_event = |pressed| egui::Event::Key {
        key: egui::Key::Delete,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    run_with_text(&mut editor, false, vec![delete_event(true)]);
    run_with_text(&mut editor, false, vec![delete_event(false)]);
    assert_eq!(editor.project.clip(track, clip).unwrap().notes.len(), 2);

    // Drag a marquee box over note `b` in the piano roll, then press Delete.
    let start = egui::pos2(150.0, 100.0);
    let end = egui::pos2(400.0, 330.0);
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        pressed,
        button: egui::PointerButton::Primary,
        modifiers: egui::Modifiers::NONE,
    };
    run_with_text(&mut editor, false, vec![egui::Event::PointerMoved(start)]);
    run_with_text(&mut editor, false, vec![button(start, true)]);
    run_with_text(
        &mut editor,
        false,
        vec![egui::Event::PointerMoved(egui::pos2(250.0, 200.0))],
    );
    run_with_text(&mut editor, false, vec![egui::Event::PointerMoved(end)]);
    run_with_text(&mut editor, false, vec![button(end, false)]);
    assert_eq!(editor.view.selected_notes, vec![b]);
    assert!(!editor.ctx.text_edit_focused());

    run_with_text(&mut editor, false, vec![delete_event(true)]);
    run_with_text(&mut editor, false, vec![delete_event(false)]);
    let notes = &editor.project.clip(track, clip).unwrap().notes;
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].id, a);
}

#[test]
fn select_all_copy_paste_and_duplicate_shortcuts() {
    let mut editor = Editor::new();
    let (track, clip) = (editor.track, editor.clip);
    editor
        .project
        .add_note(track, clip, 60, 100, 0, 240)
        .unwrap();
    editor
        .project
        .add_note(track, clip, 64, 100, 2_880, 240)
        .unwrap();
    editor.frame(vec![]);

    editor.frame(vec![key(egui::Key::A)]);
    assert_eq!(editor.view.selected_notes.len(), 2);

    let (out, frame) = editor.frame(vec![egui::Event::Copy]);
    assert_eq!(out.status.as_deref(), Some("Copied 2 notes"));
    let copied = clipboard::copied_text(&frame).expect("copy writes the system clipboard");

    // Text copied in another app pastes nothing.
    let (out, _) = editor.frame(vec![egui::Event::Paste("not ours".to_owned())]);
    assert!(!out.sequence_dirty);
    assert_eq!(editor.project.tracks[0].clips[0].notes.len(), 2);

    // Our clipboard text pastes at the clip start (playhead 0).
    let (out, _) = editor.frame(vec![egui::Event::Paste(copied)]);
    assert!(out.sequence_dirty && out.discrete_edited);
    assert_eq!(out.status.as_deref(), Some("Pasted 2 notes"));
    assert_eq!(editor.project.tracks[0].clips[0].notes.len(), 4);
    assert_eq!(editor.view.selected_notes.len(), 2);

    // Duplicate shifts by the selection length (3120 ticks, already on the 1/16 grid).
    // The copy at 6000 runs past the 3840-tick clip, so the clip grows to 2 bars.
    let (out, _) = editor.frame(vec![key(egui::Key::D)]);
    let clip = &editor.project.tracks[0].clips[0];
    assert_eq!(clip.notes.len(), 6);
    assert_eq!(clip.length_ticks, 7_680);
    assert!(
        clip.notes
            .iter()
            .any(|n| n.start_tick == 3_120 && n.pitch == 60)
    );
    assert!(
        clip.notes
            .iter()
            .any(|n| n.start_tick == 6_000 && n.pitch == 64)
    );
    assert_eq!(
        out.status.as_deref(),
        Some("Duplicated 2 notes · clip extended to 2 bars")
    );

    editor.frame(vec![egui::Event::Cut]);
    assert_eq!(editor.project.tracks[0].clips[0].notes.len(), 4);
}

#[test]
fn release_regression_half_speed_refusal_keeps_selection_and_undo_clean() {
    let mut editor = Editor::new();
    let (track, clip) = (editor.track, editor.clip);
    assert!(editor.project.set_clip_looped(track, clip, true));
    assert!(editor.project.resize_clip(track, clip, 11_520));
    let a = editor
        .project
        .add_note(track, clip, 36, 100, 0, 120)
        .unwrap();
    let b = editor
        .project
        .add_note(track, clip, 36, 110, 1_920, 120)
        .unwrap();
    editor
        .project
        .add_note(track, clip, 38, 90, 960, 120)
        .unwrap();
    editor.frame(vec![]);
    editor.view.selected_notes = vec![a, b];
    let before = editor.project.clone();

    let mut out = PianoRollOutput::default();
    editor.view.apply_note_action(
        &editor.ctx,
        &mut editor.project,
        track,
        clip,
        NoteAction::HalfSpeed,
        0,
        240,
        &mut out,
    );
    assert!(out.status.as_deref().unwrap().contains("loop cycle"));
    assert!(!out.sequence_dirty && !out.discrete_edited);
    assert_eq!(editor.view.selected_notes, [a, b]);
    assert_eq!(editor.project, before);
}

#[test]
fn looped_duplicate_and_paste_never_create_silent_notes() {
    let mut editor = Editor::new();
    let (track, clip) = (editor.track, editor.clip);
    assert!(editor.project.set_clip_looped(track, clip, true));
    assert!(editor.project.resize_clip(track, clip, 7_680));
    let id = editor
        .project
        .add_note(track, clip, 60, 100, 3_600, 240)
        .unwrap();
    editor.frame(vec![]);
    editor.view.selected_notes = vec![id];
    let before = editor.project.clone();

    let (out, _) = editor.frame(vec![key(egui::Key::D)]);
    assert!(out.status.as_deref().unwrap().contains("loop cycle"));
    assert!(!out.sequence_dirty && !out.discrete_edited);
    assert_eq!(editor.view.selected_notes, vec![id]);
    assert_eq!(editor.project, before);

    // Pasting a phrase must be atomic: the first note would fit, the
    // second starts at the exclusive end of the editable cycle.
    let first = before.clip(track, clip).unwrap().notes[0];
    let note_at = |start_tick| daw_core::MidiNote {
        start_tick,
        ..first
    };
    let paste = |last| NoteAction::Paste(ClipboardItem::Notes(vec![note_at(0), note_at(last)]));
    let mut out = PianoRollOutput::default();
    editor.view.apply_note_action(
        &editor.ctx,
        &mut editor.project,
        track,
        clip,
        paste(240),
        3_600,
        240,
        &mut out,
    );
    assert!(!out.sequence_dirty && !out.discrete_edited);
    assert_eq!(editor.project, before);
    assert_eq!(editor.view.selected_notes, vec![id]);

    // A note ENDING at the cycle boundary is valid on both repetitions.
    let mut out = PianoRollOutput::default();
    editor.view.apply_note_action(
        &editor.ctx,
        &mut editor.project,
        track,
        clip,
        paste(240),
        3_360,
        240,
        &mut out,
    );
    assert!(out.sequence_dirty && out.discrete_edited);
    let result = editor.project.clip(track, clip).unwrap();
    assert_eq!(result.effective_note_occurrences().len(), 6);
    assert_eq!(result.loop_cycle_ticks(), 3_840);
}

#[test]
fn ctrl_wheel_zooms_time_around_the_pointer() {
    let mut editor = Editor::new();
    editor.frame(vec![]);
    let pointer = egui::pos2(300.0, 200.0);
    editor.frame(vec![egui::Event::PointerMoved(pointer)]);
    let before = editor.view.pixels_per_beat;
    editor.frame(vec![egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Line,
        delta: egui::vec2(0.0, 3.0),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Wheel,
        modifiers: egui::Modifiers::COMMAND,
    }]);
    for _ in 0..30 {
        editor.frame(vec![]);
    }
    assert!(
        editor.view.pixels_per_beat > before * 1.2,
        "{}",
        editor.view.pixels_per_beat
    );
    assert_eq!(
        editor.view.row_height, 15.0,
        "plain Ctrl+wheel must not change row height"
    );
}

#[test]
fn quantize_preserves_notes_that_round_past_the_source_cycle() {
    let mut editor = Editor::new();
    let (track, clip) = (editor.track, editor.clip);
    assert!(editor.project.set_clip_looped(track, clip, true));
    assert!(editor.project.resize_clip(track, clip, 7_680));
    editor
        .project
        .add_note(track, clip, 60, 100, 250, 120)
        .unwrap();
    editor
        .project
        .add_note(track, clip, 64, 100, 3_800, 40)
        .unwrap();
    editor.frame(vec![]);
    let (out, _) = editor.frame(vec![egui::Event::Key {
        key: egui::Key::Q,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    }]);
    assert!(out.sequence_dirty && out.discrete_edited);
    let clip = editor.project.clip(track, clip).unwrap();
    let mut heard: Vec<_> = clip
        .effective_note_occurrences()
        .into_iter()
        .map(|(note, start, end)| (start, end, note.pitch))
        .collect();
    heard.sort_unstable();
    assert_eq!(
        heard,
        vec![
            (240, 360, 60),
            (3_800, 3_840, 64),
            (4_080, 4_200, 60),
            (7_640, 7_680, 64),
        ]
    );
}

#[test]
fn quantize_snaps_selected_note_starts_and_resize_moves_all_selected() {
    let mut editor = Editor::new();
    let (track, clip) = (editor.track, editor.clip);
    let a = editor
        .project
        .add_note(track, clip, 60, 100, 250, 240)
        .unwrap();
    let b = editor
        .project
        .add_note(track, clip, 64, 100, 1_000, 480)
        .unwrap();
    editor.frame(vec![]);

    // Q with nothing selected quantizes the whole clip to the 1/16 grid (240 ticks).
    let (out, _) = editor.frame(vec![egui::Event::Key {
        key: egui::Key::Q,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    }]);
    assert!(out.sequence_dirty && out.discrete_edited);
    let starts: Vec<_> = editor.project.tracks[0].clips[0]
        .notes
        .iter()
        .map(|n| n.start_tick)
        .collect();
    assert_eq!(starts, vec![240, 960]);

    // A resize drag applies the grabbed note's length change to every selected note.
    editor.view.selected_notes = vec![a, b];
    editor.view.drag = PianoDrag::Resizing {
        note_id: a,
        anchor_tick: 470,
        initial: vec![(a, 240, 240), (b, 960, 480)],
    };
    let px_per_tick = editor.view.pixels_per_beat / 960.0;
    let (grid_left, top) = editor
        .view
        .last_viewport
        .map(|(rect, offset)| (rect.left() - offset.x, rect.top() + 40.0))
        .unwrap();
    // Drag the end of note A from 480 to 960 (+480 ticks).
    let to = egui::pos2(grid_left + 960.0 * px_per_tick, top);
    let from = egui::pos2(grid_left + 470.0 * px_per_tick, top);
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        pressed,
        button: egui::PointerButton::Primary,
        modifiers: egui::Modifiers::NONE,
    };
    editor.frame(vec![egui::Event::PointerMoved(from), button(from, true)]);
    editor.view.drag = PianoDrag::Resizing {
        note_id: a,
        anchor_tick: 470,
        initial: vec![(a, 240, 240), (b, 960, 480)],
    };
    editor.frame(vec![egui::Event::PointerMoved(egui::pos2(
        from.x + 20.0,
        top,
    ))]);
    editor.view.drag = PianoDrag::Resizing {
        note_id: a,
        anchor_tick: 470,
        initial: vec![(a, 240, 240), (b, 960, 480)],
    };
    editor.frame(vec![egui::Event::PointerMoved(to)]);
    let notes = &editor.project.tracks[0].clips[0].notes;
    let dur = |id| notes.iter().find(|n| n.id == id).unwrap().duration_ticks;
    assert_eq!(dur(a), 720);
    assert_eq!(dur(b), 960);
}

#[test]
fn captured_groove_applies_the_recorded_offset() {
    let mut editor = Editor::new();
    let (track, clip) = (editor.track, editor.clip);
    editor
        .project
        .add_note(track, clip, 60, 100, 268, 120)
        .unwrap();
    editor.view.capture_groove(&editor.project, track, clip);
    assert_eq!(editor.view.groove, vec![0, 28]);
    editor
        .project
        .add_note(track, clip, 64, 100, 240, 120)
        .unwrap();
    editor.frame(vec![]);
    editor.frame(vec![egui::Event::Key {
        key: egui::Key::Q,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    }]);
    assert!(
        editor
            .project
            .clip(track, clip)
            .unwrap()
            .notes
            .iter()
            .all(|n| n.start_tick == 268)
    );
}

#[test]
fn quantize_applies_swing_on_sixteenth_grids_only() {
    let mut editor = Editor::new();
    let (track, clip) = (editor.track, editor.clip);
    editor.view.snap = GridDivision::Sixteenth;
    editor.view.swing = 1.0;
    editor
        .project
        .add_note(track, clip, 60, 100, 240, 120)
        .unwrap();
    editor
        .project
        .add_note(track, clip, 64, 100, 720, 120)
        .unwrap();
    editor.frame(vec![]);
    let (out, _) = editor.frame(vec![egui::Event::Key {
        key: egui::Key::Q,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    }]);
    assert!(out.sequence_dirty && out.discrete_edited);
    let starts: Vec<_> = editor.project.tracks[0].clips[0]
        .notes
        .iter()
        .map(|n| n.start_tick)
        .collect();
    // Full swing pushes odd 1/16 slots to the triplet position (+80).
    assert_eq!(starts, vec![320, 800]);

    // Triplet grids ignore swing: 1/8T step is 320 ticks, notes already
    // on that grid stay put.
    editor.view.snap = GridDivision::EighthTriplet;
    let (out, _) = editor.frame(vec![egui::Event::Key {
        key: egui::Key::Q,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    }]);
    assert!(!out.sequence_dirty, "triplet quantize is a no-op here");
    let starts: Vec<_> = editor.project.tracks[0].clips[0]
        .notes
        .iter()
        .map(|n| n.start_tick)
        .collect();
    assert_eq!(starts, vec![320, 800]);
}

#[test]
fn mean_pitch_centers_on_note_average() {
    let notes: Vec<daw_core::MidiNote> = [60_u8, 64, 67]
        .iter()
        .enumerate()
        .map(|(index, &pitch)| daw_core::MidiNote {
            id: index as u64 + 1,
            pitch,
            velocity: 100,
            start_tick: 0,
            duration_ticks: 120,
            channel: None,
        })
        .collect();
    assert_eq!(mean_pitch(&notes), Some(191.0 / 3.0));
    assert_eq!(mean_pitch(&[]), None);
}

#[test]
fn flat_names_for_minor_scales_sharps_otherwise() {
    let minor = Some((9_u8, ScaleKind::NaturalMinor));
    // Bb3 = 58, Eb4 = 63, Ab3 = 56, Db4 = 61, Gb3 = 54.
    assert_eq!(pitch_name_for_scale(58, minor), "B♭3");
    assert_eq!(pitch_name_for_scale(63, minor), "E♭4");
    assert_eq!(pitch_name_for_scale(56, minor), "A♭3");
    assert_eq!(pitch_name_for_scale(61, minor), "D♭4");
    assert_eq!(pitch_name_for_scale(54, minor), "G♭3");
    assert_eq!(pitch_name_for_scale(60, minor), "C4");
    let major = Some((0_u8, ScaleKind::Major));
    assert_eq!(pitch_name_for_scale(58, major), "A♯3");
    assert_eq!(pitch_name_for_scale(58, None), "A♯3");
    // Both spellings parse back to the same pitch.
    assert_eq!(parse_pitch_name("Bb3"), Some(58));
    assert_eq!(parse_pitch_name("A#3"), Some(58));
}

#[test]
fn drum_velocity_cycle_steps_61_104_125() {
    assert_eq!(cycle_drum_velocity(61), 104);
    assert_eq!(cycle_drum_velocity(104), 125);
    assert_eq!(cycle_drum_velocity(125), 61);
    assert_eq!(cycle_drum_velocity(50), 61);
    assert_eq!(cycle_drum_velocity(100), 104);
    assert_eq!(cycle_drum_velocity(127), 61);
}

#[test]
fn pitch_name_parser_handles_musical_names_and_midi_numbers() {
    assert_eq!(parse_pitch_name("C4"), Some(60));
    assert_eq!(parse_pitch_name("F#3"), Some(54));
    assert_eq!(parse_pitch_name("Bb2"), Some(46));
    assert_eq!(parse_pitch_name("60"), Some(60));
    assert_eq!(parse_pitch_name("128"), None);
    assert_eq!(parse_pitch_name("H4"), None);
}

#[test]
fn controller_lane_mappings_round_trip_and_step_sustain() {
    assert_eq!(ControllerLane::Velocity.kind(), None);
    assert_eq!(
        ControllerLane::Sustain.kind(),
        Some(MidiControlKind::ControlChange(64))
    );
    assert_eq!(
        ControllerLane::ModWheel.kind(),
        Some(MidiControlKind::ControlChange(1))
    );
    assert_eq!(
        ControllerLane::PitchBend.kind(),
        Some(MidiControlKind::PitchBend)
    );
    assert_eq!(
        ControllerLane::Expression.kind(),
        Some(MidiControlKind::ControlChange(11))
    );

    for lane in [ControllerLane::ModWheel, ControllerLane::Expression] {
        for value in [0, 1, 64, 127] {
            assert_eq!(lane.value_at_fraction(lane.fraction_of(value)), value);
        }
    }
    // Bipolar bend: center is 0, extremes saturate.
    assert_eq!(ControllerLane::PitchBend.fraction_of(0), 8192.0 / 16383.0);
    assert_eq!(ControllerLane::PitchBend.value_at_fraction(0.5), 0);
    assert_eq!(ControllerLane::PitchBend.value_at_fraction(1.0), 8191);
    assert_eq!(ControllerLane::PitchBend.value_at_fraction(0.0), -8192);
    // Sustain is stepped at mid-height.
    assert_eq!(ControllerLane::Sustain.value_at_fraction(0.49), 0);
    assert_eq!(ControllerLane::Sustain.value_at_fraction(0.5), 127);
}

#[test]
fn clicking_the_sustain_lane_creates_a_pedal_point() {
    let mut editor = Editor::new();
    editor.view.controller_lane = ControllerLane::Sustain;
    editor.view.snap = GridDivision::Sixteenth;
    editor.frame(vec![]);
    let (rect, offset) = editor.view.last_viewport.unwrap();
    let px_per_tick = editor.view.pixels_per_beat / 960.0;
    // Lane top sits 4px below the grid viewport; near its top = pedal down.
    let pos = egui::pos2(
        rect.left() - offset.x + 480.0 * px_per_tick,
        rect.bottom() + 4.0 + 6.0,
    );
    editor.click(pos);
    let points: Vec<_> = editor.project.tracks[0].clips[0]
        .control_events
        .iter()
        .map(|p| (p.tick, p.kind, p.value))
        .collect();
    assert_eq!(points, vec![(480, MidiControlKind::ControlChange(64), 127)]);
}

#[test]
fn folded_views_keep_used_pitches_visible() {
    let mut editor = Editor::new();
    for pitch in [36_u8, 38, 60, 61] {
        editor
            .project
            .add_note(editor.track, editor.clip, pitch, 100, 0, 240)
            .unwrap();
    }
    editor.view.pitch_view_mode = PitchViewMode::FoldUsed;
    editor.frame(vec![]);
    assert_eq!(editor.view.visible_pitches, vec![61, 60, 38, 36]);

    // FoldScale adds the C-major rows but never hides the out-of-scale 61.
    editor.view.scale = Some((0, ScaleKind::Major));
    editor.view.pitch_view_mode = PitchViewMode::FoldScale;
    editor.frame(vec![]);
    assert!(editor.view.visible_pitches.contains(&61));
    assert!(editor.view.visible_pitches.contains(&62)); // D is in C major
    assert!(!editor.view.visible_pitches.contains(&63)); // Eb is not, and unused

    // Empty clip in FoldUsed falls back to the C4 octave.
    let mut empty = Editor::new();
    empty.view.pitch_view_mode = PitchViewMode::FoldUsed;
    empty.frame(vec![]);
    assert_eq!(
        empty.view.visible_pitches,
        (60..=71).rev().collect::<Vec<_>>()
    );
}

/// DawApp-level frame runner mirroring main.rs: frame_before is cloned
/// at frame start, view.ui runs, then the frame commit applies the
/// frame's gesture/discrete signals (the real undo funnel path).
fn drum_paint_app() -> (DawApp, egui::Context, u64, u64) {
    let mut app = DawApp::new();
    app.project = crate::blank_project();
    let track = app.project.tracks[0].id;
    let clip = app.project.tracks[0].clips[0].id;
    app.project.tracks[0].clips[0].length_ticks = 3840;
    app.selected_track_id = Some(track);
    app.selected_clip = Some(SelectedClip::Midi(clip));
    app.piano_roll.pitch_view_mode = PitchViewMode::DrumKit;
    app.piano_roll.tool = NoteTool::Draw;
    app.piano_roll.drum_step_mode = false;
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    (app, ctx, track, clip)
}

fn drum_frame(
    app: &mut DawApp,
    ctx: &egui::Context,
    track: u64,
    clip: u64,
    events: Vec<egui::Event>,
) -> PianoRollOutput {
    let frame_before = app.project.clone();
    let mut out = PianoRollOutput::default();
    let mut frame = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(850.0, 460.0),
            )),
            focused: true,
            events,
            ..Default::default()
        },
        |ui| {
            out = app.piano_roll.ui(
                ui,
                &mut app.project,
                Some(track),
                Some(clip),
                &mut app.focus.editor,
                0,
                None,
            );
        },
    );
    frame.textures_delta.clear();
    app.edits.begin_frame(Some(frame_before));
    app.commit_frame_edits(out.gesture_active, out.discrete_edited);
    out
}

/// Screen position of the centre of the Kick row (GM index 17) at `tick`.
fn kick_pos(app: &DawApp, tick: f32) -> egui::Pos2 {
    let (rect, offset) = app.piano_roll.last_viewport.unwrap();
    let px_per_tick = app.piano_roll.pixels_per_beat / 960.0;
    egui::pos2(
        rect.left() - offset.x + tick * px_per_tick,
        rect.top() - offset.y + 17.5 * app.piano_roll.row_height,
    )
}

fn paint_drag(
    app: &mut DawApp,
    ctx: &egui::Context,
    track: u64,
    clip: u64,
    from_tick: f32,
    to_tick: f32,
) {
    let start = kick_pos(app, from_tick);
    let mid = kick_pos(app, (from_tick + to_tick) / 2.0);
    let end = kick_pos(app, to_tick);
    let button = |pos: egui::Pos2, pressed: bool| egui::Event::PointerButton {
        pos,
        pressed,
        button: egui::PointerButton::Primary,
        modifiers: egui::Modifiers::NONE,
    };
    drum_frame(
        app,
        ctx,
        track,
        clip,
        vec![egui::Event::PointerMoved(start)],
    );
    drum_frame(app, ctx, track, clip, vec![button(start, true)]);
    drum_frame(app, ctx, track, clip, vec![egui::Event::PointerMoved(mid)]);
    if end != mid {
        drum_frame(app, ctx, track, clip, vec![egui::Event::PointerMoved(end)]);
    }
    drum_frame(app, ctx, track, clip, vec![button(end, false)]);
}

fn clip_notes(app: &DawApp, track: u64, clip: u64) -> Vec<daw_core::MidiNote> {
    app.project
        .clip(track, clip)
        .map_or_else(Vec::new, |clip| clip.notes.clone())
}

#[test]
fn unsnapped_drum_paint_keeps_the_onset_without_flooding_the_row() {
    for (start, end, expected) in [
        (504., 1_496., [504, 744, 984, 1_224, 1_464]),
        (1_464., 472., [1_464, 1_224, 984, 744, 504]),
    ] {
        let (mut app, ctx, track, clip) = drum_paint_app();
        app.piano_roll.snap = GridDivision::Off;
        app.piano_roll.pixels_per_beat = 120.0;
        for _ in 0..2 {
            drum_frame(&mut app, &ctx, track, clip, vec![]);
        }
        paint_drag(&mut app, &ctx, track, clip, start, end);
        let hits = clip_notes(&app, track, clip);
        assert_eq!(hits.len(), expected.len());
        assert_eq!(
            hits.iter().map(|n| n.start_tick).collect::<Vec<_>>(),
            expected
        );
        app.perform_undo(1.);
        assert!(clip_notes(&app, track, clip).is_empty());
    }
}

#[test]
fn unsnapped_drum_erase_sweeps_only_hits_inside_the_row_and_range() {
    let (mut app, ctx, track, clip) = drum_paint_app();
    app.piano_roll.snap = GridDivision::Off;
    app.piano_roll.pixels_per_beat = 120.0;
    for (pitch, start) in [(36, 504), (36, 823), (36, 1_432), (36, 1_800), (38, 840)] {
        app.project
            .add_note(track, clip, pitch, 100, start, 120)
            .unwrap();
    }
    for _ in 0..2 {
        drum_frame(&mut app, &ctx, track, clip, vec![]);
    }
    let original = clip_notes(&app, track, clip);
    paint_drag(&mut app, &ctx, track, clip, 504., 1_496.);
    assert_eq!(clip_notes(&app, track, clip), &original[3..]);
    app.perform_undo(1.);
    assert_eq!(clip_notes(&app, track, clip), original);
}

#[test]
fn drum_paint_drag_is_one_undo_step_restoring_first_cell() {
    // Regression: DrumPaint was missing from the gesture tail in ui(),
    // so the press frame's first painted cell landed before the
    // gesture snapshot and Undo kept it. Multi-cell and single-cell
    // drags must each be exactly one undo step restoring the clip.
    let (mut app, ctx, track, clip) = drum_paint_app();
    drum_frame(&mut app, &ctx, track, clip, vec![]);
    drum_frame(&mut app, &ctx, track, clip, vec![]);
    let original = clip_notes(&app, track, clip);
    assert_eq!(app.edits.undo_len(), 0);

    paint_drag(&mut app, &ctx, track, clip, 480.0, 1_440.0);
    let painted: Vec<(u64, u8)> = clip_notes(&app, track, clip)
        .iter()
        .map(|note| (note.start_tick, note.pitch))
        .collect();
    assert_eq!(
        painted,
        vec![(480, 36), (720, 36), (960, 36), (1_200, 36), (1_440, 36)],
        "painted cells along the kick row"
    );
    assert_eq!(
        app.edits.undo_len(),
        1,
        "the whole paint drag is one undo step"
    );
    app.perform_undo(0.0);
    assert_eq!(
        clip_notes(&app, track, clip),
        original,
        "Undo removes every painted note including the first cell"
    );

    // Single-cell press-release (with a sub-cell move so the drag
    // starts) is likewise one step.
    paint_drag(&mut app, &ctx, track, clip, 480.0, 481.0);
    assert_eq!(clip_notes(&app, track, clip).len(), 1);
    assert_eq!(app.edits.undo_len(), 1, "single-cell paint: one step");
    app.perform_undo(1.0);
    assert_eq!(
        clip_notes(&app, track, clip),
        original,
        "Undo removes the single painted note"
    );
}

#[test]
fn drum_paint_erase_drag_is_one_undo_step_restoring_first_erased_note() {
    let (mut app, ctx, track, clip) = drum_paint_app();
    // Seed a distinctive hit (velocity/duration must survive Undo).
    let seed = app.project.add_note(track, clip, 36, 77, 480, 240).unwrap();
    drum_frame(&mut app, &ctx, track, clip, vec![]);
    drum_frame(&mut app, &ctx, track, clip, vec![]);
    let original = clip_notes(&app, track, clip);
    assert_eq!(app.edits.undo_len(), 0);

    paint_drag(&mut app, &ctx, track, clip, 480.0, 960.0);
    assert!(
        clip_notes(&app, track, clip).is_empty(),
        "erase drag removes the seeded hit"
    );
    assert_eq!(app.edits.undo_len(), 1, "erase drag is one undo step");
    app.perform_undo(0.0);
    let restored = clip_notes(&app, track, clip);
    assert_eq!(restored, original, "Undo restores the erased hit exactly");
    assert_eq!(restored[0].id, seed);
    assert_eq!(restored[0].velocity, 77);
    assert_eq!(restored[0].duration_ticks, 240);
}

#[test]
fn center_scroll_row_targets_visible_rows_in_folded_views() {
    let note = |id: u64, pitch: u8| daw_core::MidiNote {
        id,
        pitch,
        velocity: 100,
        start_tick: 0,
        duration_ticks: 120,
        channel: None,
    };
    // FoldUsed-style visible set {64, 60}: mean 62 is NOT visible; the
    // centre must land on a visible row (60, row 1), never pitch_row's
    // invisible fallback (row 65 in a 2-row canvas).
    let visible = vec![64_u8, 60];
    let row = center_scroll_row(&[note(1, 60), note(2, 64)], &visible);
    assert_eq!(row, pitch_row(60, &visible) as f32 + 0.5);
    assert!(row < visible.len() as f32);

    // DrumKit-style GM set: notes 51+59 mean 55, which is not a GM row;
    // nearest visible is 56 (row 2).
    let notes = [note(1, 51), note(2, 59)];
    let row = center_scroll_row(&notes, &GM_DRUM_PITCHES);
    assert_eq!(row, pitch_row(56, &GM_DRUM_PITCHES) as f32 + 0.5);
    assert!(row < GM_DRUM_PITCHES.len() as f32);

    // FoldScale-style set (C-major rows + clip pitches 61/65): mean 63
    // is invisible; nearest visible (tie -> lower) is 62.
    let mut visible_scale: Vec<u8> = (0..=127_u8)
        .rev()
        .filter(|&pitch| {
            scale_degree(pitch, 0, ScaleKind::Major).is_some() || pitch == 61 || pitch == 65
        })
        .collect();
    visible_scale.sort_unstable_by(|a, b| b.cmp(a));
    let row = center_scroll_row(&[note(1, 61), note(2, 65)], &visible_scale);
    assert_eq!(row, pitch_row(62, &visible_scale) as f32 + 0.5);
    assert!(row < visible_scale.len() as f32);
}

#[test]
fn drumkit_rows_are_the_gm_kit_and_clicks_create_kick_hits() {
    let mut editor = Editor::new();
    editor.view.pitch_view_mode = PitchViewMode::DrumKit;
    editor.frame(vec![]);
    assert_eq!(editor.view.visible_pitches, GM_DRUM_PITCHES.to_vec());
    assert_eq!(drum_pad_name(36), "Kick");
    assert_eq!(drum_pad_name(38), "Snare");
    assert_eq!(drum_pad_name(42), "Closed Hat");
    assert_eq!(drum_pad_name(46), "Open Hat");

    // Double-clicking the Kick row (index 17) draws a note at pitch 36.
    let (rect, offset) = editor.view.last_viewport.unwrap();
    let px_per_tick = editor.view.pixels_per_beat / 960.0;
    let pos = egui::pos2(
        rect.left() - offset.x + 480.0 * px_per_tick,
        rect.top() - offset.y + (17.5 * editor.view.row_height),
    );
    editor.double_click(pos);
    let notes = &editor.project.tracks[0].clips[0].notes;
    assert_eq!(notes.len(), 1);
    assert_eq!((notes[0].start_tick, notes[0].pitch), (480, 36));

    // Non-kit pitches already in the clip stay visible above the kit.
    let mut editor = Editor::new();
    editor
        .project
        .add_note(editor.track, editor.clip, 90, 100, 0, 240)
        .unwrap();
    editor.view.pitch_view_mode = PitchViewMode::DrumKit;
    editor.frame(vec![]);
    assert_eq!(editor.view.visible_pitches[0], 90);
    assert!(editor.view.visible_pitches.contains(&36));
}

#[test]
fn drum_track_clip_switch_defaults_to_drumkit_rows() {
    let mut editor = Editor::new();
    editor.project.tracks[0].clap_instrument = Some(daw_core::ClapPluginConfig {
        bundle_path: "drums.clap".to_owned(),
        plugin_id: "org.overdaw.drums".to_owned(),
        ..Default::default()
    });
    editor.frame(vec![]);
    assert_eq!(editor.view.pitch_view_mode, PitchViewMode::DrumKit);
    assert_eq!(editor.view.visible_pitches, GM_DRUM_PITCHES.to_vec());
}

#[test]
fn move_across_meter_and_resize_from_inside_handle_at_two_zooms() {
    let mut errors = Vec::new();
    for tracks in [1, 50] {
        for zoom in [60.0, 120.0] {
            for snap in [GridDivision::Sixteenth, GridDivision::Off] {
                let (mut app, ctx, track, clip) = drum_paint_app();
                while app.project.tracks.len() < tracks {
                    app.project.add_track("Backing").unwrap();
                }
                app.project.signature_points.push(daw_core::SignaturePoint {
                    tick: 1320, // Halfway between old sixteenth-grid lines.
                    signature: daw_core::TimeSignature {
                        numerator: 3,
                        denominator: 4,
                    },
                });
                app.project.transport.playing = true;
                app.piano_roll.tool = NoteTool::Edit;
                app.piano_roll.pixels_per_beat = zoom;
                app.piano_roll.snap = snap;
                let id = app
                    .project
                    .add_note(track, clip, 36, 100, 480, 480)
                    .unwrap();
                for _ in 0..2 {
                    drum_frame(&mut app, &ctx, track, clip, vec![]);
                }
                let original = clip_notes(&app, track, clip);
                paint_drag(&mut app, &ctx, track, clip, 600.0, 1680.0);
                let moved = clip_notes(&app, track, clip);
                assert_eq!(moved[0].start_tick, 1560);
                // Grab three pixels inside the handle and extend by half a beat.
                let inset = 3.0 * 960.0 / zoom;
                paint_drag(&mut app, &ctx, track, clip, 2040.0 - inset, 2520.0 - inset);
                let resized = clip_notes(&app, track, clip);
                if resized[0].duration_ticks != 960 {
                    errors.push((tracks, zoom, snap, resized[0].duration_ticks));
                }
                assert_eq!(app.piano_roll.selected_notes, vec![id]);
                assert_eq!(app.edits.undo_len(), 2);
                app.perform_undo(0.0);
                assert_eq!(clip_notes(&app, track, clip), moved);
                app.perform_undo(0.0);
                assert_eq!(clip_notes(&app, track, clip), original);
                app.perform_redo(0.0);
                app.perform_redo(0.0);
                assert_eq!(clip_notes(&app, track, clip), resized);
            }
        }
    }
    assert!(errors.is_empty(), "wrong resize durations: {errors:?}");
}

/// Measures headless input handling and command delivery, excluding GPU presentation.
#[test]
#[ignore = "release workload: cargo test --release -p daw-ui editing_during_playback -- --ignored --nocapture"]
fn editing_during_playback() {
    use std::time::Instant;
    let (mut app, ctx, track, clip) = drum_paint_app();
    app.project.transport.loop_region.enabled = false;
    let backing = app.project.add_track("Backing").unwrap();
    let backing_clip = app.project.add_clip(backing, "Pulse", 0, 15360).unwrap();
    for beat in 0..16 {
        app.project
            .add_note(backing, backing_clip, 60, 80, beat * 960, 900)
            .unwrap();
    }
    while app.project.tracks.len() < 50 {
        app.project.duplicate_track(backing).unwrap();
    }
    let mut engine = crate::edit::tests::attach_engine(&mut app);
    app.recording.count_in_bars = 0;
    app.recording.midi_overdub = true;
    app.start_recording(0.0);
    app.transport.playhead_tick = 480;
    app.record_note_on(36, 100, 0);
    app.transport.playhead_tick = 960;
    app.record_note_off(36, 0);
    assert!(app.finish_recording(0.1, true));
    let original = clip_notes(&app, track, clip);
    assert_eq!(original.len(), 1);
    app.piano_roll.tool = NoteTool::Edit;
    app.piano_roll.snap = GridDivision::Off;
    app.send_command(daw_core::Command::SetPlaying(true));
    let mut buffer = [0.0; 256];
    engine.render_interleaved_f32(&mut buffer, 2);
    let telemetry = app.audio.engine.as_ref().unwrap().telemetry.clone();
    let before = telemetry.read_and_reset_peaks();
    assert!(before.playing);
    let mut timings = Vec::new();
    std::thread::scope(|scope| {
        let (done, stop) = std::sync::mpsc::channel::<()>();
        scope.spawn(move || {
            while matches!(stop.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)) {
                engine.render_interleaved_f32(&mut buffer, 2);
                assert!(buffer.iter().all(|v| v.is_finite()));
            }
        });
        for cycle in 0..48 {
            app.piano_roll.pixels_per_beat = if cycle % 2 == 0 { 60.0 } else { 120.0 };
            drum_frame(&mut app, &ctx, track, clip, vec![]);
            let start = Instant::now();
            paint_drag(&mut app, &ctx, track, clip, 600.0, 1080.0);
            app.sync_sequence_to_engine();
            timings.push(start.elapsed());
            assert_eq!(clip_notes(&app, track, clip)[0].start_tick, 960);
            app.perform_undo(0.2);
            assert_eq!(clip_notes(&app, track, clip), original);
            let ch = app.audio.engine.as_mut().unwrap();
            ch.cmd_tx.flush();
            while ch.garbage_rx.pop().is_ok() {}
        }
        drop(done);
    });
    timings.sort_unstable();
    let after = telemetry.read_and_reset_peaks();
    let (_, dropped) = app.audio.engine.as_ref().unwrap().cmd_tx.queue_stats();
    assert_eq!(dropped, 0);
    assert!(after.sample_position > before.sample_position && after.peak_left > 0.0);
    eprintln!(
        "50 tracks, 48 drags including sequence sync, p95 {:?}, rendered {} frames, {} overruns, {dropped} dropped commands",
        timings[(timings.len() * 95).div_ceil(100) - 1],
        after.sample_position - before.sample_position,
        after.overruns - before.overruns
    );
}

#[test]
fn playback_edits_use_the_release_position_between_frames() {
    let (mut app, ctx, track, clip) = drum_paint_app();
    app.project.transport.playing = true;
    app.piano_roll.tool = NoteTool::Edit;
    app.piano_roll.pixels_per_beat = 120.;
    app.piano_roll.snap = GridDivision::Off;
    app.project
        .add_note(track, clip, 36, 100, 480, 480)
        .unwrap();
    for _ in 0..2 {
        drum_frame(&mut app, &ctx, track, clip, vec![]);
    }
    for (from, to, start, len) in [(600., 1080., 960, 480), (1416., 1896., 960, 960)] {
        let press = kick_pos(&app, from);
        let mid = kick_pos(&app, (from + to) / 2.);
        let end = kick_pos(&app, to);
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        };
        drum_frame(
            &mut app,
            &ctx,
            track,
            clip,
            vec![egui::Event::PointerMoved(press)],
        );
        drum_frame(&mut app, &ctx, track, clip, vec![button(press, true)]);
        drum_frame(
            &mut app,
            &ctx,
            track,
            clip,
            vec![egui::Event::PointerMoved(mid)],
        );
        let out = drum_frame(
            &mut app,
            &ctx,
            track,
            clip,
            vec![egui::Event::PointerMoved(end), button(end, false)],
        );
        assert!(!out.gesture_active);
        let n = &clip_notes(&app, track, clip)[0];
        assert_eq!((n.start_tick, n.duration_ticks), (start, len));
    }
    app.perform_undo(1.);
    assert_eq!(clip_notes(&app, track, clip)[0].duration_ticks, 480);
    app.perform_undo(2.);
    assert_eq!(clip_notes(&app, track, clip)[0].start_tick, 480);
}
#[test]
fn targeting_uses_whole_folded_row_without_crossing_pitch_boundary() {
    let grid = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(200., 100.));
    let notes = [64, 60].map(|pitch| daw_core::MidiNote {
        id: pitch as u64,
        pitch,
        velocity: 100,
        start_tick: 0,
        duration_ticks: 120,
        channel: None,
    });
    for h in [7., 16., 32.] {
        for drum in [false, true] {
            for (y, pitch) in [(0., 64), (h - 0.01, 64), (h, 60), (2. * h - 0.01, 60)] {
                assert_eq!(
                    find_note_hit(&notes, grid, 0.1, h, &[64, 60], drum, egui::pos2(2., y))
                        .unwrap()
                        .0
                        .pitch,
                    pitch
                );
            }
        }
    }
}

/// Clicks a button of the toolbar by its label.
fn click_label(editor: &mut Editor, label: &str) {
    let (_, frame) = editor.frame(vec![]);
    let nodes = frame.platform_output.accesskit_update.unwrap().nodes;
    let r = nodes
        .iter()
        .find_map(|(_, n)| {
            n.label().filter(|name| *name == label)?;
            n.bounds()
        })
        .unwrap_or_else(|| panic!("missing {label}"));
    editor.click(egui::pos2(
        ((r.x0 + r.x1) * 0.5) as f32,
        ((r.y0 + r.y1) * 0.5) as f32,
    ));
    // Let a menu it opened take its size.
    for _ in 0..3 {
        editor.frame(vec![]);
    }
}

#[test]
fn rarely_used_controls_live_in_menus_that_still_work() {
    let mut editor = Editor::new();
    let labels = |editor: &mut Editor| -> Vec<String> {
        let (_, frame) = editor.frame(vec![]);
        let nodes = frame.platform_output.accesskit_update.unwrap().nodes;
        nodes
            .iter()
            .filter_map(|(_, n)| n.label().map(str::to_owned))
            .collect()
    };
    let bar = labels(&mut editor);
    for moved in ["Insert Chord", "Chord", "Link", "Lock"] {
        assert!(!bar.iter().any(|l| l == moved), "{moved} is on the toolbar");
    }
    click_label(&mut editor, "Piano roll view options");
    assert!(editor.view.link_seeks);
    click_label(&mut editor, "Follow the playhead when seeking");
    assert!(!editor.view.link_seeks);
    click_label(&mut editor, PitchViewMode::DrumKit.label());
    assert_eq!(editor.view.pitch_view_mode, PitchViewMode::DrumKit);
}

/// Press at `from_tick`, move to the middle, then move to `to_tick` and
/// release in the same frame, as a quick flick does.
fn flick(app: &mut DawApp, ctx: &egui::Context, track: u64, clip: u64, from: f32, to: f32) {
    // The Kick row in the drum view; a row near the top in the piano view.
    let at = |app: &DawApp, tick: f32| {
        let mut pos = kick_pos(app, tick);
        if app.piano_roll.pitch_view_mode == PitchViewMode::Piano {
            let (rect, _) = app.piano_roll.last_viewport.unwrap();
            pos.y = rect.top() + 3.5 * app.piano_roll.row_height;
        }
        pos
    };
    let start = at(app, from);
    let mid = at(app, (from + to) / 2.0);
    let end = at(app, to);
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        pressed,
        button: egui::PointerButton::Primary,
        modifiers: egui::Modifiers::NONE,
    };
    drum_frame(
        app,
        ctx,
        track,
        clip,
        vec![egui::Event::PointerMoved(start)],
    );
    drum_frame(app, ctx, track, clip, vec![button(start, true)]);
    drum_frame(app, ctx, track, clip, vec![egui::Event::PointerMoved(mid)]);
    let out = drum_frame(
        app,
        ctx,
        track,
        clip,
        vec![egui::Event::PointerMoved(end), button(end, false)],
    );
    assert!(!out.gesture_active, "the drag ends on release");
    assert!(matches!(app.piano_roll.drag, PianoDrag::None));
}

#[test]
fn drawing_a_note_keeps_the_length_from_the_release_frame() {
    let (mut app, ctx, track, clip) = drum_paint_app();
    app.piano_roll.pitch_view_mode = PitchViewMode::Piano;
    for _ in 0..2 {
        drum_frame(&mut app, &ctx, track, clip, vec![]);
    }
    flick(&mut app, &ctx, track, clip, 480.0, 1_440.0);
    let notes = clip_notes(&app, track, clip);
    assert_eq!(notes.len(), 1);
    assert_eq!(
        (notes[0].start_tick, notes[0].duration_ticks),
        (480, 960),
        "the length follows the pointer where the button came up"
    );
    app.perform_undo(1.0);
    assert!(clip_notes(&app, track, clip).is_empty());
}

#[test]
fn drum_paint_reaches_the_cell_under_the_release() {
    let (mut app, ctx, track, clip) = drum_paint_app();
    for _ in 0..2 {
        drum_frame(&mut app, &ctx, track, clip, vec![]);
    }
    flick(&mut app, &ctx, track, clip, 480.0, 1_440.0);
    let starts: Vec<u64> = clip_notes(&app, track, clip)
        .iter()
        .map(|note| note.start_tick)
        .collect();
    assert_eq!(starts, vec![480, 720, 960, 1_200, 1_440]);
    app.perform_undo(1.0);
    assert!(clip_notes(&app, track, clip).is_empty(), "one undo step");
}

#[test]
fn arrow_moves_keep_group_spacing_and_carry_per_key_pressure() {
    for (key, starts) in [
        (egui::Key::ArrowLeft, [60, 180]),
        (egui::Key::ArrowRight, [3500, 3620]),
        (egui::Key::ArrowUp, [60, 180]),
    ] {
        let mut editor = Editor::new();
        editor.frame(vec![]);
        for start in starts {
            let id = editor
                .project
                .add_note(editor.track, editor.clip, 60, 100, start, 120)
                .unwrap();
            editor.view.selected_notes.push(id);
        }
        editor
            .project
            .add_control_point(
                editor.track,
                editor.clip,
                daw_core::MidiControlKind::PolyPressure(60),
                starts[0] + 10,
                95,
            )
            .unwrap();
        let events = [true, false].map(|pressed| egui::Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        });
        let out = editor.frame(events.to_vec()).0;
        let c = editor.project.clip(editor.track, editor.clip).unwrap();
        assert!(out.sequence_dirty);
        assert_eq!(c.notes[1].start_tick - c.notes[0].start_tick, 120);
        let pitch = if key == egui::Key::ArrowUp { 61 } else { 60 };
        assert_eq!(c.notes[0].pitch, pitch);
        assert_eq!(
            c.control_events[0].kind,
            MidiControlKind::PolyPressure(pitch)
        );
        assert_eq!(c.control_events[0].tick, c.notes[0].start_tick + 10);
    }
}

#[test]
fn drawing_follows_the_selected_note_only_when_requested_or_in_mpe() {
    for (follow, members, expected) in [(false, 0, None), (true, 0, Some(4)), (false, 8, Some(4))] {
        let mut editor = Editor::new();
        editor.project.tracks[0].patch.mpe.members = members;
        editor.view.tool = NoteTool::Draw;
        editor.view.follow_note_channel = follow;
        let id = editor
            .project
            .add_note_with_channel(editor.track, editor.clip, 60, 90, 0, 240, Some(4))
            .unwrap();
        editor.frame(vec![]);
        editor.view.selected_notes = vec![id];
        let (rect, offset) = editor.view.last_viewport.unwrap();
        let pos = egui::pos2(
            rect.left() - offset.x + editor.view.pixels_per_beat * 2.0,
            rect.center().y,
        );
        let out = editor.click(pos);
        assert!(out.sequence_dirty);
        let notes = &editor.project.tracks[0].clips[0].notes;
        assert_eq!(notes.len(), 2);
        assert_eq!(
            notes[1].channel, expected,
            "follow={follow} members={members}"
        );
    }
}

#[test]
fn drum_paint_keeps_the_selected_channel_for_the_whole_drag() {
    let (mut app, ctx, track, clip) = drum_paint_app();
    let id = app
        .project
        .add_note_with_channel(track, clip, 36, 80, 0, 120, Some(9))
        .unwrap();
    app.piano_roll.follow_note_channel = true;
    drum_frame(&mut app, &ctx, track, clip, vec![]);
    drum_frame(&mut app, &ctx, track, clip, vec![]);
    app.piano_roll.selected_notes = vec![id];
    paint_drag(&mut app, &ctx, track, clip, 480.0, 1_440.0);
    let notes = clip_notes(&app, track, clip);
    assert_eq!(notes.len(), 6);
    assert!(notes.iter().all(|note| note.channel == Some(9)));
}

#[test]
fn edit_double_click_uses_the_mpe_channel_selected_before_the_first_click() {
    let mut editor = Editor::new();
    editor.project.tracks[0].patch.mpe.members = 8;
    let id = editor
        .project
        .add_note_with_channel(editor.track, editor.clip, 60, 90, 0, 240, Some(3))
        .unwrap();
    editor.frame(vec![]);
    editor.view.selected_notes = vec![id];
    let (rect, offset) = editor.view.last_viewport.unwrap();
    let pos = egui::pos2(
        rect.left() - offset.x + editor.view.pixels_per_beat * 2.0,
        rect.center().y,
    );
    editor.double_click(pos);
    assert_eq!(editor.project.tracks[0].clips[0].notes[1].channel, Some(3));
}

#[test]
fn imported_kit_opens_with_drum_rows_and_keeps_its_patch_when_available() {
    // Channel 10, kit 8, kick drum held for 480 ticks.
    let bytes = b"MThd\0\0\0\x06\0\0\0\x01\x03\xc0MTrk\0\0\0\x0c\
        \0\xc9\x08\0\x99\x24\x60\x83\x60\xff\x2f\0";
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("kit.mid");
    std::fs::write(&path, bytes).unwrap();
    let mut app = DawApp::new();
    let count = app.project.tracks.len();
    app.import_midi(&path, 0.);
    assert_eq!(app.project.tracks.len(), count + 1);
    let track = &app.project.tracks[count];
    let config = track.clap_instrument.as_ref().expect("percussion player");
    if config.plugin_id == daw_plugins::GM_PLAYER_ID {
        let (program, drums, ..) = daw_plugins::gm_state_params(&config.state_blob);
        assert!(drums);
        assert_eq!(program, 8);
    } else {
        assert_eq!(config.plugin_id, "org.overdaw.drums");
    }
    let mut editor = Editor::new();
    editor.track = track.id;
    editor.clip = track.clips[0].id;
    editor.project = app.project.clone();
    editor.frame(vec![]);
    assert_eq!(editor.view.pitch_view_mode, PitchViewMode::DrumKit);
}

#[test]
fn insert_chord_menu_follows_the_selected_channel() {
    let mut editor = Editor::new();
    editor.view.follow_note_channel = true;
    let id = editor
        .project
        .add_note_with_channel(editor.track, editor.clip, 72, 90, 2000, 240, Some(6))
        .unwrap();
    editor.frame(vec![]);
    editor.view.selected_notes = vec![id];
    click_label(&mut editor, "Notes");
    click_label(&mut editor, "Insert Chord");
    let (_, frame) = editor.frame(vec![]);
    let pos = frame
        .shapes
        .iter()
        .find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text() == "Major" => {
                Some(t.pos + t.galley.size() * 0.5)
            }
            _ => None,
        })
        .unwrap();
    editor.click(pos);
    let notes = &editor.project.tracks[0].clips[0].notes;
    assert_eq!(notes.len(), 4);
    assert!(notes.iter().all(|note| note.channel == Some(6)));
}

#[test]
fn nonloop_final_note_gui_q() {
    let mut editor = Editor::new();
    let t = editor.track;
    let c = editor.clip;
    assert!(!editor.project.clip(t, c).unwrap().looped);
    editor.project.add_note(t, c, 46, 110, 740, 120).unwrap();
    editor.project.add_note(t, c, 42, 110, 3800, 30).unwrap();
    let heard = |e: &Editor| {
        e.project
            .clip(t, c)
            .unwrap()
            .effective_note_occurrences()
            .into_iter()
            .map(|(n, s, end)| (n.pitch, s, end))
            .collect::<Vec<_>>()
    };
    let before = heard(&editor);
    editor.frame(vec![]);
    let (out, _) = editor.frame(vec![egui::Event::Key {
        key: egui::Key::Q,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    }]);
    let after = heard(&editor);
    assert_eq!(before.len(), after.len());
    assert!(out.sequence_dirty);
    assert!(after.contains(&(42, 3800, 3830)));
}

// Ordinary mouse actions through the native egui piano roll. A modifier event is
// set, as it is by winit, in every frame of the Shift-drag.
fn shift_lane_frame(ed: &mut Editor, events: Vec<egui::Event>) -> PianoRollOutput {
    let mut with_shift = vec![egui::Event::ModifiersChanged(egui::Modifiers::SHIFT)];
    with_shift.extend(events);
    ed.frame(with_shift).0
}

fn lane_pos(ed: &Editor, tick: u64, y: f32) -> egui::Pos2 {
    let (r, offset) = ed.view.last_viewport.unwrap();
    egui::pos2(
        r.left() - offset.x + tick as f32 * ed.view.pixels_per_beat / 960.0,
        r.bottom() + 4.0 + y,
    )
}

#[test]
fn default_ramp_preserves_explicit_midi_channel_expression() {
    let mut ed = Editor::new();
    ed.view.controller_lane = ControllerLane::PitchBend;
    ed.view.snap = GridDivision::Sixteenth;
    ed.view.follow_note_channel = false;
    ed.project.tracks[0].patch.mpe.members = 0;
    let kind = MidiControlKind::PitchBend;
    for (channel, at, value) in [(2, 480, 800), (7, 720, -600), (2, 960, -800), (7, 960, 600)] {
        ed.project
            .add_note_with_channel(ed.track, ed.clip, 60 + channel, 96, 0, 1680, Some(channel))
            .unwrap();
        ed.project
            .add_control_point_with_channel(ed.track, ed.clip, kind, at, value, Some(channel))
            .unwrap();
    }
    ed.frame(vec![]);
    let from = lane_pos(&ed, 90, 10.);
    let low = lane_pos(&ed, 260, 11.);
    let to = lane_pos(&ed, 1470, 30.);
    shift_lane_frame(&mut ed, vec![egui::Event::PointerMoved(from)]);
    shift_lane_frame(
        &mut ed,
        vec![gutter_button(from, true, egui::Modifiers::SHIFT)],
    );
    shift_lane_frame(&mut ed, vec![egui::Event::PointerMoved(low)]);
    shift_lane_frame(&mut ed, vec![egui::Event::PointerMoved(to)]);
    let out = shift_lane_frame(
        &mut ed,
        vec![gutter_button(to, false, egui::Modifiers::SHIFT)],
    );
    let points = &ed.project.clip(ed.track, ed.clip).unwrap().control_events;
    let count = points.iter().filter(|p| p.channel.is_some()).count();
    assert!(out.discrete_edited);
    assert!(
        points.iter().any(|p| p.channel.is_none()),
        "default-channel ramp is audible"
    );
    assert_eq!(
        count, 4,
        "drawing on the default stream must not erase two other channels"
    );
}

#[test]
fn pedal_click_outside_editable_window_never_creates_silent_point() {
    for (length, cycle) in [(960, None), (3840, Some(960))] {
        let mut ed = Editor::new();
        ed.view.controller_lane = ControllerLane::Sustain;
        ed.view.snap = GridDivision::Sixteenth;
        let clip = ed.project.clip_mut(ed.track, ed.clip).unwrap();
        clip.length_ticks = length;
        clip.looped = cycle.is_some();
        clip.loop_length_ticks = cycle;
        ed.frame(vec![]);
        let inside = lane_pos(&ed, 485, 8.);
        let outside = lane_pos(&ed, 1445, 8.);
        ed.click(inside);
        let out = ed.click(outside);
        let clip = ed.project.clip(ed.track, ed.clip).unwrap();
        let scheduled = clip.effective_control_occurrences();
        assert!(!out.sequence_dirty);
        assert!(
            clip.control_events
                .iter()
                .all(|p| scheduled.iter().any(|(s, _)| s.id == p.id)),
            "UI must not commit an inaudible point"
        );
    }
}

#[test]
fn right_click_targets_dot_under_mouse_not_another_channel_at_same_tick() {
    let mut ed = Editor::new();
    ed.view.controller_lane = ControllerLane::PitchBend;
    ed.view.follow_note_channel = false;
    ed.project.tracks[0].patch.mpe.members = 0;
    for (ch, val) in [(2, -8192), (7, 8191)] {
        ed.project
            .add_control_point_with_channel(
                ed.track,
                ed.clip,
                MidiControlKind::PitchBend,
                480,
                val,
                Some(ch),
            )
            .unwrap();
    }
    ed.frame(vec![]);
    let upper_dot = lane_pos(&ed, 480, 6.);
    ed.frame(vec![egui::Event::PointerMoved(upper_dot)]);
    for pressed in [true, false] {
        ed.frame(vec![egui::Event::PointerButton {
            pos: upper_dot,
            button: egui::PointerButton::Secondary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }]);
    }
    let left = ed
        .project
        .clip(ed.track, ed.clip)
        .unwrap()
        .control_events
        .iter()
        .map(|p| (p.channel, p.value))
        .collect::<Vec<_>>();
    assert_eq!(
        left,
        [(Some(2), -8192)],
        "right click should remove only the upper, positive-bend breakpoint"
    );
}

/// Drags a chord one row at a time and returns its pitches at the end.
fn drag_chord(mode: PitchViewMode, pitches: &[u8], extra: &[u8], rows: &[f32]) -> Vec<u8> {
    let mut e = Editor::new();
    let ids: Vec<u64> = pitches
        .iter()
        .map(|&p| e.project.add_note(e.track, e.clip, p, 100, 0, 960).unwrap())
        .collect();
    for &p in extra {
        e.project
            .add_note(e.track, e.clip, p, 100, 1_920, 960)
            .unwrap();
    }
    e.view.pitch_view_mode = mode;
    e.view.tool = NoteTool::Edit;
    e.frame(vec![]);
    if mode == PitchViewMode::Piano && pitches[0] > 100 {
        e.view.pending_scroll.1 = Some(0.0);
    }
    e.frame(vec![]);
    e.frame(vec![]);
    e.view.selected_notes.clone_from(&ids);
    let (rect, offset) = e.view.last_viewport.unwrap();
    let height = e.view.row_height;
    let row = e.view.row_of_pitch(pitches[1]).unwrap() as f32;
    let at = |up: f32| {
        egui::pos2(
            rect.left() + 20.0,
            rect.top() - offset.y + (row + 0.5 - up) * height,
        )
    };
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        pressed,
        button: egui::PointerButton::Primary,
        modifiers: egui::Modifiers::NONE,
    };
    e.frame(vec![egui::Event::PointerMoved(at(0.0))]);
    e.frame(vec![button(at(0.0), true)]);
    for &up in rows {
        e.frame(vec![egui::Event::PointerMoved(at(up))]);
        // Holding still must not keep moving the notes.
        e.frame(vec![]);
        e.frame(vec![]);
    }
    e.frame(vec![button(at(*rows.last().unwrap()), false)]);
    e.frame(vec![]);
    let clip = e.project.clip(e.track, e.clip).unwrap();
    ids.iter()
        .map(|id| clip.notes.iter().find(|n| n.id == *id).unwrap().pitch)
        .collect()
}

#[test]
fn a_dragged_chord_keeps_its_shape_in_every_view() {
    use PitchViewMode::{FoldUsed, Piano};
    let chord = [60, 64, 67];
    // Up and back down is where it started.
    assert_eq!(drag_chord(Piano, &chord, &[], &[1.0, 0.0]), chord);
    assert_eq!(drag_chord(FoldUsed, &chord, &[], &[1.0, 0.0]), chord);
    assert_eq!(drag_chord(FoldUsed, &chord, &[72], &[1.0, 0.0]), chord);
    // Nothing above its top note to go to: the whole chord stays.
    assert_eq!(drag_chord(FoldUsed, &chord, &[], &[1.0]), chord);
    // One row up, and no further than the top row.
    assert_eq!(drag_chord(FoldUsed, &chord, &[72], &[1.0]), [64, 67, 72]);
    assert_eq!(
        drag_chord(FoldUsed, &chord, &[72], &[1.0, 2.0, 3.0]),
        [64, 67, 72]
    );
    // The top of the full keyboard stops it as one, too.
    assert_eq!(drag_chord(Piano, &[60, 64, 67], &[], &[2.0]), [62, 66, 69]);
    let top = MAX_PITCH;
    assert_eq!(
        drag_chord(Piano, &[top - 8, top - 4, top - 1], &[], &[1.0, 2.0, 3.0]),
        [top - 7, top - 3, top]
    );
}

#[test]
fn linked_seek_reveals_a_late_bar_and_fit_shows_the_whole_clip() {
    let mut e = Editor::new();
    let beat = e.project.transport.time_signature.ticks_per_beat();
    let length = beat * 80;
    e.project.clip_mut(e.track, e.clip).unwrap().length_ticks = length;
    let key = (e.track, e.clip);
    e.view.reveal = Some((key, beat * 60));
    for _ in 0..4 {
        e.frame(vec![]);
    }
    let (rect, scroll) = e.view.last_viewport.unwrap();
    let x = 60. * e.view.pixels_per_beat - scroll.x;
    assert!((0.0..rect.width()).contains(&x), "bar 16 at {x}");
    e.view.fit_time = true;
    e.view.reveal = Some((key, beat * 75));
    for _ in 0..4 {
        e.frame(vec![]);
    }
    let (rect, scroll) = e.view.last_viewport.unwrap();
    assert!(scroll.x < 1.);
    assert!(e.view.pixels_per_beat * 80. <= rect.width() + 1.);
}

#[test]
fn fit_includes_late_seeks_even_with_more_beats_than_screen_points() {
    let mut e = Editor::new();
    let beat = e.project.transport.time_signature.ticks_per_beat();
    for beats in [1024, 16384] {
        e.project.clip_mut(e.track, e.clip).unwrap().length_ticks = beat * beats;
        e.view.fit_time = true;
        for _ in 0..4 {
            e.frame(vec![]);
        }
        let late = beat * (beats - 24);
        e.view.reveal = Some(((e.track, e.clip), late));
        for _ in 0..4 {
            e.frame(vec![]);
        }
        let (rect, scroll) = e.view.last_viewport.unwrap();
        let scale = e.view.pixels_per_beat / beat as f32;
        assert!(scroll.x < 1.);
        assert!(e.view.pixels_per_beat * beats as f32 <= rect.width());
        let x = late as f32 * scale;
        assert!((0.0..rect.width()).contains(&x));
        assert!(x_to_tick(0., x, scale).abs_diff(late) <= 1);
        let fitted = e.view.pixels_per_beat;
        e.view.zoom_time(1.25, fitted);
        assert!(!e.view.fit_time);
        assert!(e.view.pixels_per_beat > fitted);
        e.view.zoom_time(0.8, fitted);
        assert!((e.view.pixels_per_beat - fitted).abs() < 1e-5);
    }
}

#[test]
fn thin_rows_still_draw_notes_you_can_see() {
    let mut editor = Editor::new();
    editor
        .project
        .add_note(editor.track, editor.clip, 100, 100, 0, 240)
        .unwrap();
    let clip = editor.project.clip(editor.track, editor.clip).unwrap();
    let note = clip.notes.iter().find(|n| n.pitch == 100).unwrap();
    let grid = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800., 400.));
    let visible: Vec<u8> = (0..=127).rev().collect();
    for row in [1.8_f32, 2.7, 4., 5., 9., 15.] {
        let rect = note_rect(note, grid, 0.1, row, &visible);
        assert!(
            rect.height() >= MIN_NOTE_HEIGHT - 0.01,
            "row {row}: {rect:?}"
        );
        let middle = (27. + 0.5) * row;
        assert!(rect.y_range().contains(middle), "row {row}: {rect:?}");
    }
    // Ordinary rows keep their one-point gaps.
    let rect = note_rect(note, grid, 0.1, 15., &visible);
    assert_eq!(
        (rect.top(), rect.bottom()),
        (27. * 15. + 1., 28. * 15. - 1.)
    );
}

#[test]
fn a_hit_on_the_first_beat_shows_whole_with_its_velocity_handle() {
    let (mut app, ctx, track, clip) = drum_paint_app();
    app.project.add_note(track, clip, 36, 100, 0, 240).unwrap();
    for _ in 0..3 {
        drum_frame(&mut app, &ctx, track, clip, vec![]);
    }
    let mut frame = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(850.0, 460.0),
            )),
            ..Default::default()
        },
        |ui| {
            app.piano_roll.ui(
                ui,
                &mut app.project,
                Some(track),
                Some(clip),
                &mut app.focus.editor,
                0,
                None,
            );
        },
    );
    frame.textures_delta.clear();
    let at = kick_pos(&app, 0.);
    // The painted part of every matching shape, after clipping.
    let seen = |want: &dyn Fn(&egui::Shape) -> bool| {
        frame
            .shapes
            .iter()
            .filter(|s| want(&s.shape))
            .map(|s| s.shape.visual_bounding_rect().intersect(s.clip_rect))
            .filter(|r| r.is_positive())
            .fold(egui::Rect::NOTHING, |a, r| a.union(r))
    };
    let hit = seen(&|s| {
        matches!(s, egui::Shape::Path(p) if p.closed
            && p.points.len() == 4
            && (p.visual_bounding_rect().center() - at).length() < 2.)
    });
    assert!(
        hit.left() <= at.x - 7. && hit.right() >= at.x + 7.,
        "{hit:?} at {at:?}"
    );
    let handle = seen(
        &|s| matches!(s, egui::Shape::Circle(c) if (c.center.x - at.x).abs() < 0.5 && c.center.y > at.y),
    );
    assert!(
        handle.left() <= at.x - 3.4 && handle.right() >= at.x + 3.4,
        "{handle:?} at {at:?}"
    );
}

#[test]
fn piano_roll_quantize_retimes_aftertouch_on_two_distinct_repeated_keys() {
    let mut e = Editor::new();
    e.view.snap = GridDivision::Beat;
    let (t, c) = (e.track, e.clip);
    for (at, duration) in [(750, 700), (1510, 280)] {
        let id = e.project.add_note(t, c, 70, 89, at, duration).unwrap();
        e.view.selected_notes.push(id);
    }
    e.project
        .add_control_point(t, c, MidiControlKind::PolyPressure(70), 1570, 116)
        .unwrap();
    let mut out = PianoRollOutput::default();
    e.view.apply_note_action(
        &e.ctx,
        &mut e.project,
        t,
        c,
        NoteAction::Quantize,
        0,
        960,
        &mut out,
    );
    assert!(out.sequence_dirty && out.discrete_edited);
    let clip = e.project.clip(t, c).unwrap();
    assert_eq!(
        clip.notes.iter().map(|n| n.start_tick).collect::<Vec<_>>(),
        [960, 1920]
    );
    assert_eq!(clip.control_events[0].tick, 1980);
}
