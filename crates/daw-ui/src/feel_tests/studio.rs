//! Fullscreen workflows on a busy project.
use super::*;
use crate::app_state::Panes;

fn tap(w: &mut Window, label: &str) {
    let rect = w.find(label);
    assert!(w.screen.contains_rect(rect), "{label} {rect:?}");
    w.click_at(rect.center());
    w.settle();
}

#[test]
fn perform_pages_follow_navigation_but_allow_browsing() {
    let mut w = Window::new(1920., 1080.);
    w.app.project.markers.clear();
    for i in 0..16 {
        let id = w.app.project.add_marker(i * 3840);
        w.app.project.rename_marker(id, &format!("Part {}", i + 1));
    }
    w.settle();
    w.choose_segment("Perform");
    let range =
        |w: &Window, expected: &str| assert!(w.nodes.iter().any(|n| n.0 == expected), "{expected}");
    range(&w, "1–14 of 16");
    tap(&mut w, "More pads");
    range(&w, "15–16 of 16");
    assert_eq!(w.app.transport.playhead_tick, 0);
    // The pointer is over the arrangement. Digits keep their absolute
    // meaning, and the manually chosen page survives a section change.
    w.step(vec![egui::Event::PointerMoved(egui::pos2(600., 740.))]);
    w.step(key_stroke(egui::Key::Num9));
    w.settle();
    assert_eq!(w.app.transport.playhead_tick, 8 * 3840);
    range(&w, "15–16 of 16");
    tap(&mut w, "Follow NOW");
    range(&w, "1–14 of 16");
    tap(&mut w, "More pads");
    tap(&mut w, "Next section");
    range(&w, "1–14 of 16");
    tap(&mut w, "More pads");
    tap(&mut w, "Earlier pads");
    let pad = w.find("14  Part 14\nbar 14");
    assert!(
        pad.bottom() <= w.find("Cue Desk").top(),
        "last pad outside the cue desk: {pad:?}"
    );
    tap(&mut w, "14  Part 14\nbar 14");
    tap(&mut w, "Next section");
    range(&w, "15–16 of 16");
    assert_eq!(w.app.transport.playhead_tick, 14 * 3840);
    assert!(w.nodes.iter().any(|n| n.0.contains("Part 15  ·  NOW")));
    tap(&mut w, "Previous section");
    range(&w, "1–14 of 16");
}

#[test]
fn digits_need_hover_when_docked_and_never_override_text_entry() {
    let mut w = Window::new(1280., 720.);
    w.app.project.transport.loop_region.enabled = false;
    w.app.run_command(crate::CommandId::CueDesk, &w.ctx, w.time);
    w.settle();
    let away = egui::Event::PointerMoved(egui::pos2(500., 570.));
    w.step(vec![away.clone()]);
    w.step(key_stroke(egui::Key::Num2));
    assert_eq!(w.app.transport.playhead_tick, 0);
    w.choose_segment("Perform");
    w.step(vec![away]);
    w.step(key_stroke(egui::Key::Num2));
    w.settle();
    let second = w.app.project.sections()[1].start_tick;
    assert_eq!(w.app.transport.playhead_tick, second);
    w.app
        .run_command(crate::CommandId::FindCommand, &w.ctx, w.time);
    w.settle();
    assert!(w.ctx.text_edit_focused());
    w.step(key_stroke(egui::Key::Num1));
    assert_eq!(w.app.transport.playhead_tick, second);
}

#[test]
fn perform_exits_restore_the_original_pane() {
    let mut w = Window::new(1920., 1080.);
    for pane in [Panes::Editor, Panes::Timeline, Panes::Split] {
        for close in [true, false] {
            w.app.set_panes(pane);
            w.settle();
            w.choose_segment("Perform");
            if close {
                tap(&mut w, "Close Cue Desk");
            } else {
                w.choose_segment("Arrange");
            }
            assert!(!w.app.timeline.cue_panel_open);
            assert_eq!(w.app.layout.panes, pane);
        }
    }
}

#[test]
fn library_yields_on_entry_but_can_be_reopened_in_each_workspace() {
    for (width, height, producer) in [(1280., 720., "AI"), (1920., 1080., "Co-Producer")] {
        let mut w = Window::new(width, height);
        tap(&mut w, "Sample Browser");
        assert!(w.app.samples.open);
        tap(&mut w, producer);
        assert!(w.app.coproducer.visible());
        assert_eq!(w.app.samples.open, width >= 1650.);
        let devices = w.find("Devices below");
        for (name, _, rect) in &w.nodes {
            if ["ARMED ", "REC ", "EDITING ", "LOOP "]
                .iter()
                .any(|prefix| name.starts_with(prefix))
            {
                assert!(
                    !devices.intersects(*rect),
                    "{name}: {rect:?} overlaps {devices:?}"
                );
            }
        }
        if !w.app.samples.open {
            tap(&mut w, "Sample Browser");
        }
        assert!(w.app.samples.open);
        tap(&mut w, producer);
        w.choose_segment("Perform");
        assert!(!w.app.samples.open);
        tap(&mut w, "Sample Browser");
        assert!(w.app.samples.open && w.app.timeline.cue_panel_open);
    }
}

fn mix() -> Window {
    let mut w = Window::new(1920., 1080.);
    w.app.project.tracks.clear();
    for i in 1..=24 {
        w.app.project.add_track(format!("Channel {i:02}")).unwrap();
    }
    w.app.selected_track_id = Some(w.app.project.tracks[0].id);
    w.app.selected_clip = None;
    w.settle();
    w.choose_segment("Mixer");
    w
}

#[test]
fn field_selection_reveals_the_level_and_fader() {
    let mut w = mix();
    w.choose_segment("Field");
    let last = w.app.project.tracks[23].id;
    w.app.selected_track_id = Some(last);
    w.settle();
    let plot = w
        .nodes
        .iter()
        .find(|n| n.0.starts_with("Stereo field"))
        .unwrap()
        .2;
    assert!(plot.height() > 830., "{plot:?}");
    assert!(
        !w.nodes
            .iter()
            .any(|n| n.0 == "Channel 24" && n.2.top() > 900.)
    );
    assert!(
        w.nodes
            .iter()
            .any(|n| n.0 == "Channel 24" && n.2.left() > plot.right())
    );
    assert!(
        w.nodes
            .iter()
            .any(|n| n.0 == "Level" && n.2.left() > plot.right())
    );
    assert!(
        w.nodes
            .iter()
            .any(|n| n.0 == "24  Channel 24" && n.2.top() > 165. && n.2.bottom() < 290.)
    );
    w.choose_segment("Faders");
    assert!(
        w.app
            .mixer
            .strip_drop_rects
            .iter()
            .any(|(id, rect)| *id == last && rect.width() > 130.)
    );
}

#[test]
fn compact_mixer_fits_twelve_full_channels() {
    let mut w = mix();
    for name in ["Standard", "Compact"] {
        let at = w.nodes.iter().find(|n| n.0 == name).unwrap().2.center();
        w.click_at(at);
        w.settle();
    }
    let strips = &w.app.mixer.strip_drop_rects;
    let full = strips[0].1.width();
    assert!(full >= 100.);
    assert!(
        strips.iter().take(12).all(|(_, r)| r.width() >= full - 1.),
        "{strips:?}"
    );
    assert!(strips.len() >= 12);
    assert!(
        w.nodes
            .iter()
            .filter(|n| n.0 == "S" && n.2.right() < 1700. && n.2.left() > 0.)
            .count()
            >= 12
    );
}

#[test]
fn send_mix_keeps_the_width_picker_visible_but_disabled() {
    let mut w = mix();
    w.app.project.add_return_track("Hall").unwrap();
    w.settle();
    let click = |w: &mut Window, name: &str| {
        let rect = w.nodes.iter().find(|n| n.0 == name).unwrap().2;
        assert!(w.screen.contains_rect(rect));
        w.click_at(rect.center());
        w.settle();
    };
    click(&mut w, "Sends on Faders");
    click(&mut w, "1 · Hall");
    click(&mut w, "Standard");
    assert!(!w.nodes.iter().any(|n| n.0 == "Expanded"));
    tap(&mut w, "Main Mix");
    click(&mut w, "Standard");
    click(&mut w, "Expanded");
    assert_eq!(
        w.app.current_settings().mixer_strip_size,
        crate::mixer::StripSize::Expanded
    );
    w.choose_segment("Field");
    assert!(!w.nodes.iter().any(|n| n.0 == "Expanded"));
}

#[test]
fn dock_drag_and_pane_choice_survive_restart_without_saving_perform() {
    let mut w = Window::new(1920., 1080.);
    let project = w.app.project.clone();
    w.choose_segment("Tracks");
    tap(&mut w, "Co-Producer");
    let start = egui::pos2(w.screen.right() - w.app.layout.producer_width, 410.);
    let end = start - egui::vec2(80., 0.);
    let press = |pos, pressed| egui::Event::PointerButton {
        pos,
        pressed,
        button: egui::PointerButton::Primary,
        modifiers: egui::Modifiers::NONE,
    };
    w.step(vec![egui::Event::PointerMoved(start)]);
    w.step(vec![press(start, true)]);
    w.step(vec![egui::Event::PointerMoved(end)]);
    w.step(vec![press(end, false)]);
    w.settle();
    assert!(
        (w.app.layout.producer_width - 460.).abs() < 3.,
        "{}",
        w.app.layout.producer_width
    );
    w.choose_segment("Split");
    w.choose_segment("Perform");
    assert_eq!(w.app.current_settings().arrange_panes, Panes::Split);
    w.choose_segment("Arrange");
    w.choose_segment("Tracks");
    w.app.mixer.strip_size = crate::mixer::StripSize::Compact;
    let saved = w.app.current_settings();
    assert_eq!(saved.arrange_panes, Panes::Timeline);
    assert_eq!(w.app.project, project);
    assert_eq!(w.app.edits.undo_len(), 0);
    let mut restored = DawApp::from_settings(saved.clone(), vec![]);
    restored.restore_layout(&egui::Context::default());
    assert_eq!(restored.layout.panes, Panes::Timeline);
    assert_eq!(restored.layout.producer_width, saved.producer_width);
    assert_eq!(restored.mixer.strip_size, crate::mixer::StripSize::Compact);
    assert!(!restored.coproducer.enabled && !restored.desk.open);
}

#[test]
fn search_is_labeled_and_clear_of_workspace_navigation() {
    let w = Window::new(1920., 1080.);
    let search = w.find("Search commands…");
    assert!(search.width() >= 150.);
    assert!(
        search.left()
            > w.nodes
                .iter()
                .find(|n| n.0 == "Perform" && n.1 == Role::RadioButton)
                .unwrap()
                .2
                .right()
    );
}

#[test]
fn rack_identifies_the_voice_next_to_the_shift_controls() {
    let mut w = Window::new(1920., 1080.);
    w.app.set_desk_open(true);
    w.app.new_drum_track();
    w.settle();
    for name in ["Kick", "Snare"] {
        tap(&mut w, &format!("Show {name} velocities"));
        let target = w
            .nodes
            .iter()
            .find(|n| n.0 == format!("Shift {name}"))
            .unwrap()
            .2;
        assert!((target.center().y - w.find("Shift Left").center().y).abs() < 8.);
    }
}

#[test]
fn review_keeps_the_target_when_another_clip_is_selected() {
    let mut w = Window::new(1920., 1080.);
    w.app.project = crate::Project::from_json(include_str!(
        "../../../../docs/live-views/glass-transit.overdaw.json"
    ))
    .unwrap();
    w.app.selected_track_id = Some(43);
    w.app.selected_clip = Some(crate::SelectedClip::Midi(44));
    w.settle();
    tap(&mut w, "Co-Producer");
    // The test executable cannot relaunch itself as the desktop bounce worker.
    w.app.stage_first_idea_for_test(&w.ctx);
    w.settle();
    let rim = &w.app.project.tracks[1];
    w.app.selected_track_id = Some(rim.id);
    w.app.selected_clip = Some(crate::SelectedClip::Midi(rim.clips[0].id));
    w.settle();
    let apply = w.find("Apply to Kick · Wake");
    let mismatch = w
        .nodes
        .iter()
        .find(|n| n.0.starts_with("Staged for Kick · Wake · viewing Rim"))
        .unwrap();
    assert!(mismatch.2.bottom() <= w.find("Show first note change").top());
    assert!(w.screen.contains_rect(apply));
    let title = w.nodes.iter().find(|n| n.0 == "Lift the pickup").unwrap().2;
    assert!(title.top() < w.find("Show first note change").top());
    assert!(title.height() >= 20.);
    assert!(w.find("Discard").left() > apply.right());
    let undo = w.app.edits.undo_len();
    tap(&mut w, "Show first note change");
    assert_eq!(w.app.selected_track_id, Some(43));
    assert_eq!(w.app.selected_clip, Some(crate::SelectedClip::Midi(44)));
    assert_eq!(w.app.edits.undo_len(), undo);
    assert!(!w.nodes.iter().any(|n| n.0.starts_with("Staged for ")));
    assert!(w.nodes.iter().any(|n| n.0 == "Apply to Kick · Wake"));
}

#[test]
fn mixed_track_and_clip_review_never_promises_clip_only_approval() {
    let mut w = Window::new(1920., 1080.);
    w.app.project = crate::Project::from_json(include_str!(
        "../../../../docs/live-views/glass-transit.overdaw.json"
    ))
    .unwrap();
    let (track, clip) = (43, 44);
    let n = w.app.project.clip(track, clip).unwrap().notes[0];
    let other_track = &w.app.project.tracks[1];
    w.app.selected_track_id = Some(other_track.id);
    w.app.selected_clip = Some(crate::SelectedClip::Midi(other_track.clips[0].id));
    w.settle();
    tap(&mut w, "Co-Producer");
    let before = w.app.project.clone();
    let receipt = daw_mcp::tools::call_tool(
        &mut crate::coproducer::DawAppMcpAdapter { app: &mut w.app, ui_time: 0. },
        "batch",
        &serde_json::json!({"dry_run":true,"actions":[
            {"tool":"edit_midi_notes","args":{"track":track,"clip_id":clip,"note_ids":[n.id],"velocity":if n.velocity==50{70}else{50}}},
            {"tool":"set_track_mix","args":{"track":track,"volume":0.21}}
        ]}),
    ).unwrap();
    assert!(receipt["preview_id"].is_string());
    w.settle();
    w.choose_segment("Review •");
    assert!(
        w.nodes
            .iter()
            .any(|n| n.0.starts_with("Includes Kick · Wake · viewing "))
    );
    assert!(!w.nodes.iter().any(|n| n.0.starts_with("Apply to ")));
    assert!(w.screen.contains_rect(w.find("Apply all changes")));
    // Still inspect the exact note without silently changing the project.
    tap(&mut w, "Show first note change");
    assert_eq!(w.app.selected_clip, Some(crate::SelectedClip::Midi(clip)));
    assert!(w.screen.contains_rect(w.find("Apply all changes")));
    tap(&mut w, "Discard");
    // Revealing the note follows (and auto-arms) its instrument. That local
    // navigation is intentional; discard must preserve every musical field.
    let current = w.app.project.track(track).unwrap();
    let mut expected = before.track(track).unwrap().clone();
    expected.armed = current.armed;
    assert_eq!(current, &expected);
}

#[test]
fn the_mixer_adds_an_effect_to_the_selected_channel_in_one_undo_step() {
    let mut w = Window::new(1920., 1080.);
    w.app.project.tracks.truncate(2);
    w.app.selected_track_id = Some(w.app.project.tracks[1].id);
    w.choose_segment("Mixer");
    w.settle();
    let eqs = |w: &Window, track: usize| {
        w.app.project.tracks[track]
            .clap_effects
            .iter()
            .filter(|fx| fx.plugin_id == daw_plugins::EQ_ID)
            .count()
    };
    for track in &mut w.app.project.tracks {
        track.clap_effects.clear();
    }
    w.settle();
    let undo = w.app.edits.undo_len();
    tap(&mut w, "Add EQ");
    assert_eq!((eqs(&w, 0), eqs(&w, 1)), (0, 1));
    assert_eq!(w.app.edits.undo_len(), undo + 1);
    assert!(
        !w.nodes.iter().any(|n| n.0 == "Add EQ"),
        "one EQ is enough for a shortcut"
    );
    w.app.perform_undo(w.time);
    w.settle();
    assert_eq!(eqs(&w, 1), 0);
}

#[test]
fn a_full_console_keeps_its_width_instead_of_showing_the_channel_panel() {
    let w = mix();
    assert!(!w.nodes.iter().any(|n| n.0 == "Add Compressor"));
}
