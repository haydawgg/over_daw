use super::*;

mod phrase_repeat;
mod viewport_bench;

fn run_timeline_frame(
    ctx: &egui::Context,
    view: &mut TimelineView,
    project: &mut Project,
    selected_track: &mut Option<u64>,
    selected_clip: &mut Option<SelectedClip>,
    focus: &mut EditorFocus,
    events: Vec<egui::Event>,
) -> (TimelineOutput, egui::FullOutput) {
    let cache = AudioBufferCache::default();
    let playhead = project.transport.playhead_tick;
    let mut out = TimelineOutput::default();
    let mut frame = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(960.0, 320.0 + SECTIONS_HEIGHT + 6.0),
            )),
            focused: true,
            events,
            ..Default::default()
        },
        |ui| {
            out = view.ui(
                ui,
                project,
                &cache,
                selected_track,
                selected_clip,
                focus,
                playhead,
                8,
                None,
                None,
            );
        },
    );
    frame.textures_delta.clear();
    (out, frame)
}

#[test]
fn plugin_lane_key_stays_stable_after_earlier_lane_removal() {
    let mut project = crate::empty_project();
    let track = project.tracks[0].id;
    let t = project.track_mut(track).unwrap();
    for (slot, param_id, name) in [(1_u8, 5_u32, "First"), (2, 9, "Second")] {
        t.param_automation.push(daw_core::ParamLane {
            plugin_uid: 0,
            slot,
            param_id,
            name: name.to_owned(),
            min: 0.0,
            max: 1.0,
            stepped: false,
            lane: daw_core::AutomationLane::default(),
        });
    }
    let second = AutoParam::Plugin {
        slot: 2,
        param_id: 9,
    };
    // Removing the earlier lane shifts vector indices; the stable key
    // must still resolve to "Second".
    let t = project.track_mut(track).unwrap();
    t.param_automation.remove(0);
    assert_eq!(
        second
            .param_lane(project.track(track).unwrap())
            .unwrap()
            .name,
        "Second"
    );
    assert!(second.exists(&project, project.track(track).unwrap()));
}

#[test]
fn ctrl_j_joins_selected_midi_clips_on_one_track() {
    let ctx = egui::Context::default();
    let mut view = TimelineView::default();
    let mut project = crate::empty_project();
    let t1 = project.tracks[0].id;
    let a = project.add_clip(t1, "A", 0, 1_920).unwrap();
    let b = project.add_clip(t1, "B", 3_840, 1_920).unwrap();
    project.add_note(t1, b, 62, 100, 0, 480).unwrap();
    let mut selected_track = Some(t1);
    let mut selected_clip = Some(SelectedClip::Midi(a));
    let mut focus = EditorFocus::Timeline;
    let chord = |key| egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::COMMAND,
    };
    let mut frame = |project: &mut Project, events| {
        let out = run_timeline_frame(
            &ctx,
            &mut view,
            project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            events,
        )
        .0;
        (out, selected_clip)
    };

    frame(&mut project, vec![]);
    frame(&mut project, vec![chord(egui::Key::A)]);
    let (out, selected) = frame(&mut project, vec![chord(egui::Key::J)]);
    assert!(out.sequence_dirty && out.discrete_edited);
    assert_eq!(project.tracks[0].clips.len(), 1);
    let joined = &project.tracks[0].clips[0];
    assert_eq!(
        (joined.id, joined.start_tick, joined.length_ticks),
        (a, 0, 5_760)
    );
    assert_eq!(joined.notes[0].start_tick, 3_840);
    assert_eq!(selected, Some(SelectedClip::Midi(a)));

    // Clips on different tracks can't be joined.
    let t2 = project.add_track("Bass").unwrap();
    project.add_clip(t2, "C", 0, 1_920).unwrap();
    frame(&mut project, vec![chord(egui::Key::A)]);
    frame(&mut project, vec![chord(egui::Key::J)]);
    assert_eq!(
        project.tracks[0].clips.len() + project.tracks[1].clips.len(),
        2
    );
}

#[test]
fn held_delete_repeat_removes_only_one_clip() {
    let ctx = egui::Context::default();
    let mut view = TimelineView::default();
    let mut project = crate::empty_project();
    let t1 = project.tracks[0].id;
    let c1 = project.add_clip(t1, "A", 0, 1_920).unwrap();
    let _c2 = project.add_clip(t1, "B", 1_920, 1_920).unwrap();
    let _c3 = project.add_clip(t1, "C", 3_840, 1_920).unwrap();
    let mut selected_track = Some(t1);
    let mut selected_clip = Some(SelectedClip::Midi(c1));
    let mut focus = EditorFocus::Timeline;

    run_timeline_frame(
        &ctx,
        &mut view,
        &mut project,
        &mut selected_track,
        &mut selected_clip,
        &mut focus,
        vec![],
    );

    let key_del = |repeat| egui::Event::Key {
        key: egui::Key::Delete,
        physical_key: None,
        pressed: true,
        repeat,
        modifiers: egui::Modifiers::NONE,
    };
    // Initial Delete press removes only clip A and clears selection.
    run_timeline_frame(
        &ctx,
        &mut view,
        &mut project,
        &mut selected_track,
        &mut selected_clip,
        &mut focus,
        vec![key_del(false)],
    );
    assert_eq!(project.tracks[0].clips.len(), 2);
    assert_eq!(selected_clip, None);

    // Key-repeat events while held must not delete additional clips.
    run_timeline_frame(
        &ctx,
        &mut view,
        &mut project,
        &mut selected_track,
        &mut selected_clip,
        &mut focus,
        vec![key_del(true)],
    );
    assert_eq!(project.tracks[0].clips.len(), 2);
}

#[test]
fn ctrl_l_loops_the_selection_and_ctrl_t_adds_a_track() {
    let ctx = egui::Context::default();
    let mut view = TimelineView::default();
    let mut project = crate::empty_project();
    let t1 = project.tracks[0].id;
    let clip = SelectedClip::Midi(project.add_clip(t1, "A", 1_920, 3_840).unwrap());
    project.transport.loop_region.enabled = false;
    view.selection = vec![(t1, clip)];
    let mut selected_track = Some(t1);
    let mut selected_clip = Some(clip);
    let mut focus = EditorFocus::Timeline;
    let ctrl = |key| egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::COMMAND,
    };
    for events in [vec![], vec![ctrl(egui::Key::L)]] {
        let (out, _) = run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            events,
        );
        if out.loop_changed {
            assert!(out.discrete_edited);
        }
    }
    let region = project.transport.loop_region;
    assert!(region.enabled);
    assert_eq!((region.start_tick, region.end_tick), (1_920, 5_760));

    run_timeline_frame(
        &ctx,
        &mut view,
        &mut project,
        &mut selected_track,
        &mut selected_clip,
        &mut focus,
        vec![ctrl(egui::Key::T)],
    );
    assert_eq!(project.tracks.len(), 2);
    assert_eq!(selected_track, Some(project.tracks[1].id));

    // Ctrl+E with the playhead (tick 0) outside the clip explains instead of failing silently.
    view.selection = vec![(t1, clip)];
    selected_track = Some(t1);
    selected_clip = Some(clip);
    let (out, _) = run_timeline_frame(
        &ctx,
        &mut view,
        &mut project,
        &mut selected_track,
        &mut selected_clip,
        &mut focus,
        vec![ctrl(egui::Key::E)],
    );
    assert!(out.status.is_some_and(|s| s.contains("playhead")));
    assert_eq!(project.tracks[0].clips.len(), 1);
}

#[test]
fn clip_rename_commits_on_enter_and_cancels_on_escape() {
    let ctx = egui::Context::default();
    let mut view = TimelineView::default();
    let mut project = crate::empty_project();
    let t1 = project.tracks[0].id;
    let id = project.add_clip(t1, "A", 0, 3_840).unwrap();
    let clip = SelectedClip::Midi(id);
    let mut selected_track = Some(t1);
    let mut selected_clip = Some(clip);
    let mut focus = EditorFocus::Timeline;
    let key = |key| egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    let tap = |k| {
        let mut release = key(k);
        if let egui::Event::Key { pressed, .. } = &mut release {
            *pressed = false;
        }
        vec![key(k), release]
    };
    // F2 with one clip selected opens the clip's name field.
    view.selection = vec![(t1, clip)];
    run_timeline_frame(
        &ctx,
        &mut view,
        &mut project,
        &mut selected_track,
        &mut selected_clip,
        &mut focus,
        tap(egui::Key::F2),
    );
    assert!(
        view.clip_renaming
            .as_ref()
            .is_some_and(|r| (r.0, r.1) == (t1, clip))
    );
    view.clip_renaming = None;
    // With no clip selected, F2 renames the track instead.
    view.selection.clear();
    selected_clip = None;
    run_timeline_frame(
        &ctx,
        &mut view,
        &mut project,
        &mut selected_track,
        &mut selected_clip,
        &mut focus,
        tap(egui::Key::F2),
    );
    assert!(view.renaming.as_ref().is_some_and(|r| r.0 == t1));
    view.renaming = None;
    selected_clip = Some(clip);

    let mut rename = |view: &mut TimelineView, project: &mut Project, draft: &str, end| {
        view.start_clip_rename(project, t1, clip);
        let mut last = TimelineOutput::default();
        for step in 0..3 {
            if step == 2 {
                view.clip_renaming.as_mut().unwrap().2 = draft.to_owned();
            }
            let events = if step == 2 { tap(end) } else { vec![] };
            (last, _) = run_timeline_frame(
                &ctx,
                view,
                project,
                &mut selected_track,
                &mut selected_clip,
                &mut focus,
                events,
            );
        }
        assert!(view.clip_renaming.is_none());
        last
    };
    let out = rename(&mut view, &mut project, "  Verse ", egui::Key::Enter);
    assert!(out.discrete_edited);
    assert_eq!(project.clip(t1, id).unwrap().name, "Verse");
    let out = rename(&mut view, &mut project, "Chorus", egui::Key::Escape);
    assert!(!out.discrete_edited);
    assert_eq!(project.clip(t1, id).unwrap().name, "Verse");
}

#[test]
fn m_adds_a_marker_and_ctrl_arrows_jump_between_markers() {
    let ctx = egui::Context::default();
    let mut view = TimelineView::default();
    let mut project = crate::empty_project();
    let t1 = project.tracks[0].id;
    let mut selected_track = Some(t1);
    let mut selected_clip = None;
    let mut focus = EditorFocus::Timeline;
    let key = |key, modifiers| {
        vec![
            egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers,
            },
            egui::Event::Key {
                key,
                physical_key: None,
                pressed: false,
                repeat: false,
                modifiers,
            },
        ]
    };
    let (out, _) = run_timeline_frame(
        &ctx,
        &mut view,
        &mut project,
        &mut selected_track,
        &mut selected_clip,
        &mut focus,
        key(egui::Key::M, egui::Modifiers::NONE),
    );
    assert!(out.discrete_edited);
    assert_eq!(project.markers.len(), 1);
    assert_eq!(project.markers[0].tick, 0);
    project.add_marker(3_840);
    let (out, _) = run_timeline_frame(
        &ctx,
        &mut view,
        &mut project,
        &mut selected_track,
        &mut selected_clip,
        &mut focus,
        key(egui::Key::ArrowRight, egui::Modifiers::COMMAND),
    );
    assert_eq!(out.seek_tick, Some(3_840));
}

#[test]
fn drag_badge_length_formatting() {
    // 4/4 at 960 PPQ: bar = 3840 ticks, beat = 960.
    assert_eq!(format_clip_length(7_680, 3_840, 960), "2 Bars");
    assert_eq!(format_clip_length(3_840, 3_840, 960), "1 Bar");
    assert_eq!(format_clip_length(1_920, 3_840, 960), "2 Beats");
    assert_eq!(format_clip_length(960, 3_840, 960), "1 Beat");
    assert_eq!(format_clip_length(1_440, 3_840, 960), "1.5 Beats");
}

#[test]
fn fade_handles_hit_at_the_fade_edges_and_stay_inside_the_clip() {
    let mut project = crate::empty_project();
    let t1 = project.tracks[0].id;
    let id = project
        .add_audio_clip(t1, "Loop", "loop.wav", 0, 1_920)
        .unwrap();
    let px_per_tick = 0.1; // 192 px wide clip
    let lane = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(800.0, 56.0));
    let track = project.track(t1).unwrap().clone();
    let cr = clip_rect(lane, 0, 1_920, px_per_tick);
    let [(_, fade_in), (_, fade_out)] = fade_handle_centers(cr, &track.audio_clips[0], px_per_tick);
    assert_eq!(
        fade_handle_hit(&track, lane, px_per_tick, fade_in),
        Some((id, false))
    );
    assert_eq!(
        fade_handle_hit(&track, lane, px_per_tick, fade_out),
        Some((id, true))
    );
    assert_eq!(
        fade_handle_hit(&track, lane, px_per_tick, cr.center()),
        None
    );

    let clip = project.audio_clip_mut(t1, id).unwrap();
    clip.fade_in_ticks = 1_500;
    clip.fade_out_ticks = 1_500;
    clip.clamp_fades();
    assert_eq!((clip.fade_in_ticks, clip.fade_out_ticks), (1_500, 420));
    assert!(project.resize_audio_clip(t1, id, 960));
    let clip = project.audio_clip(t1, id).unwrap();
    assert_eq!((clip.fade_in_ticks, clip.fade_out_ticks), (960, 0));
}

#[test]
fn ctrl_shift_d_asks_to_duplicate_the_selected_track() {
    let ctx = egui::Context::default();
    let mut view = TimelineView::default();
    let mut project = crate::empty_project();
    let t1 = project.tracks[0].id;
    let mut selected_track = Some(t1);
    let mut selected_clip = None;
    let mut focus = EditorFocus::Timeline;
    let (out, _) = run_timeline_frame(
        &ctx,
        &mut view,
        &mut project,
        &mut selected_track,
        &mut selected_clip,
        &mut focus,
        vec![egui::Event::Key {
            key: egui::Key::D,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
        }],
    );
    assert_eq!(out.duplicate_track_id, Some(t1));
    assert_eq!(view.row_height(), TRACK_ROW_HEIGHT);
}

#[test]
fn clip_duplicate_copy_and_paste_shortcuts() {
    let ctx = egui::Context::default();
    let mut view = TimelineView::default();
    let mut project = crate::empty_project();
    let t1 = project.tracks[0].id;
    let c1 = project.add_clip(t1, "Hook", 0, 1_920).unwrap();
    project.add_note(t1, c1, 60, 100, 0, 480).unwrap();
    let mut selected_track = Some(t1);
    let mut selected_clip = Some(SelectedClip::Midi(c1));
    let mut focus = EditorFocus::Timeline;
    let mut run = |view: &mut TimelineView,
                   project: &mut Project,
                   selected_clip: &mut Option<SelectedClip>,
                   events| {
        run_timeline_frame(
            &ctx,
            view,
            project,
            &mut selected_track,
            selected_clip,
            &mut focus,
            events,
        )
    };

    run(&mut view, &mut project, &mut selected_clip, vec![]);

    let ctrl_d = egui::Event::Key {
        key: egui::Key::D,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::COMMAND,
    };
    let out = run(&mut view, &mut project, &mut selected_clip, vec![ctrl_d]).0;
    assert!(out.sequence_dirty && out.discrete_edited);
    assert_eq!(project.tracks[0].clips.len(), 2);
    assert_eq!(project.tracks[0].clips[1].start_tick, 1_920);
    assert_eq!(
        selected_clip,
        Some(SelectedClip::Midi(project.tracks[0].clips[1].id))
    );

    let copied = run(
        &mut view,
        &mut project,
        &mut selected_clip,
        vec![egui::Event::Copy],
    )
    .1;
    let copied = crate::clipboard::copied_text(&copied).expect("copy writes the clipboard");
    let out = run(
        &mut view,
        &mut project,
        &mut selected_clip,
        vec![egui::Event::Paste("from another app".to_owned())],
    )
    .0;
    assert!(!out.sequence_dirty, "foreign clipboard text must not paste");
    let out = run(
        &mut view,
        &mut project,
        &mut selected_clip,
        vec![egui::Event::Paste(copied)],
    )
    .0;
    assert!(out.sequence_dirty);
    assert_eq!(project.tracks[0].clips.len(), 3);
    // Pasted at the playhead (tick 0) with its own clip and note ids.
    let pasted = &project.tracks[0].clips[2];
    assert_eq!(pasted.start_tick, 0);
    assert_eq!(pasted.notes.len(), 1);
    assert_ne!(pasted.notes[0].id, project.tracks[0].clips[0].notes[0].id);

    run(
        &mut view,
        &mut project,
        &mut selected_clip,
        vec![egui::Event::Cut],
    );
    assert_eq!(project.tracks[0].clips.len(), 2);
    assert_eq!(selected_clip, None);
}

#[test]
fn audio_cut_paste_shortcuts_preserve_automation_and_sync_both_schedules() {
    for follow in [true, false] {
        let ctx = egui::Context::default();
        let mut view = TimelineView {
            auto_follow: follow,
            ..Default::default()
        };
        let mut project = crate::empty_project();
        let track = project.tracks[0].id;
        let audio = project
            .add_audio_clip(track, "Kick", "kick.wav", 960, 960)
            .unwrap();
        let lane = &mut project.tracks[0].volume_automation;
        lane.enabled = true;
        lane.insert_point(1200, 0.75);
        lane.points[0].curve = -0.25;
        lane.insert_point(1920, 0.5); // exactly outside the cut
        let mut selected_track = Some(track);
        let mut selected_clip = Some(SelectedClip::Audio(audio));
        let mut focus = EditorFocus::Timeline;
        let mut run = |project: &mut Project, events| {
            run_timeline_frame(
                &ctx,
                &mut view,
                project,
                &mut selected_track,
                &mut selected_clip,
                &mut focus,
                events,
            )
        };
        run(&mut project, vec![]);
        let (cut, frame) = run(&mut project, vec![egui::Event::Cut]);
        assert!(cut.audio_clips_dirty && cut.discrete_edited);
        assert_eq!(cut.sequence_dirty, follow);
        assert!(project.tracks[0].audio_clips.is_empty());
        let points = &project.tracks[0].volume_automation.points;
        assert_eq!(points.len(), if follow { 1 } else { 2 });
        assert_eq!(points.last().unwrap().tick, 1920);

        let text = crate::clipboard::copied_text(&frame).expect("Cut writes clipboard");
        let (paste, _) = run(&mut project, vec![egui::Event::Paste(text)]);
        assert!(paste.audio_clips_dirty && paste.discrete_edited);
        assert_eq!(paste.sequence_dirty, follow);
        assert_eq!(project.tracks[0].audio_clips[0].start_tick, 0);
        let sequence = project.compile_sequence();
        let volume = &sequence.automation[0].volume;
        assert_eq!(volume.len(), 2);
        assert_eq!(volume[0].tick, if follow { 240 } else { 1200 });
        assert_eq!((volume[0].value, volume[0].curve), (0.75, -0.25));
        assert_eq!(volume[1].tick, 1920);
    }
}

#[test]
fn linked_cut_from_lower_mic_pastes_on_separate_tracks_without_losing_automation() {
    let ctx = egui::Context::default();
    let mut view = TimelineView::default();
    let mut project = crate::empty_project();
    let upper = project.tracks[0].id;
    let lower = project.add_track("Room").unwrap();
    let mut selected_track = Some(lower);
    let mut selected_clip = None;
    let mut focus = EditorFocus::Timeline;
    for (track, file, value) in [(upper, "close.wav", 0.25), (lower, "room.wav", 0.75)] {
        let clip = project.add_audio_clip(track, file, file, 960, 960).unwrap();
        let row = project.track_mut(track).unwrap();
        row.edit_group = 1;
        row.volume_automation.enabled = true;
        row.volume_automation.insert_point(1200, value);
        if track == lower {
            selected_clip = Some(SelectedClip::Audio(clip));
        }
    }
    let mut run = |project: &mut Project, track: &mut Option<u64>, events| {
        run_timeline_frame(
            &ctx,
            &mut view,
            project,
            track,
            &mut selected_clip,
            &mut focus,
            events,
        )
    };
    run(&mut project, &mut selected_track, vec![]);
    let (_, frame) = run(&mut project, &mut selected_track, vec![egui::Event::Cut]);
    let text = crate::clipboard::copied_text(&frame).expect("Cut writes clipboard");
    assert!(project.tracks.iter().all(|row| row.audio_clips.is_empty()));
    assert_eq!(
        selected_track,
        Some(upper),
        "Paste starts at the top cut row"
    );

    // An explicit destination that would fold both rows onto one track
    // must refuse the whole operation, not overwrite the first lane.
    let before = project.clone();
    let (refused, _) = run(
        &mut project,
        &mut Some(lower),
        vec![egui::Event::Paste(text.clone())],
    );
    assert!(refused.status.is_some());
    assert!(!refused.audio_clips_dirty && !refused.sequence_dirty);
    assert_eq!(project, before);

    let (paste, _) = run(
        &mut project,
        &mut selected_track,
        vec![egui::Event::Paste(text)],
    );
    assert!(paste.audio_clips_dirty && paste.sequence_dirty);
    for (track, file, value) in [(upper, "close.wav", 0.25), (lower, "room.wav", 0.75)] {
        let row = project.track(track).unwrap();
        assert_eq!(row.audio_clips.len(), 1);
        assert_eq!(row.audio_clips[0].file_path, file);
        let points = &row.volume_automation.points;
        assert_eq!(points.len(), 1);
        assert_eq!((points[0].tick, points[0].value), (240, value));
    }
}

#[test]
fn ctrl_wheel_zooms_the_arrangement_over_the_lanes() {
    let ctx = egui::Context::default();
    let mut view = TimelineView::default();
    let mut project = crate::empty_project();
    let mut selected_track = project.tracks.first().map(|t| t.id);
    let mut selected_clip = None;
    let mut focus = EditorFocus::Timeline;
    let mut frame = |view: &mut TimelineView, events| {
        run_timeline_frame(
            &ctx,
            view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            events,
        );
    };
    frame(&mut view, vec![]);
    frame(
        &mut view,
        vec![egui::Event::PointerMoved(egui::pos2(600.0, 70.0))],
    );
    let before = view.pixels_per_beat;
    frame(
        &mut view,
        vec![egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: egui::vec2(0.0, -3.0),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Wheel,
            modifiers: egui::Modifiers::COMMAND,
        }],
    );
    for _ in 0..30 {
        frame(&mut view, vec![]);
    }
    assert!(
        view.pixels_per_beat < before * 0.8,
        "{}",
        view.pixels_per_beat
    );
}

#[test]
fn a_new_zoom_mid_glide_anchors_on_the_beat_under_the_pointer() {
    // CR-131: a second Ctrl+wheel while the first is still easing must keep the beat
    // under the pointer's new position in place, not the previous position's beat.
    for second_x in [600.0, 720.0] {
        let ctx = egui::Context::default();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let mut selected_track = project.tracks.first().map(|t| t.id);
        let mut selected_clip = None;
        let mut focus = EditorFocus::Timeline;
        let mut frame = |view: &mut TimelineView, events| {
            run_timeline_frame(
                &ctx,
                view,
                &mut project,
                &mut selected_track,
                &mut selected_clip,
                &mut focus,
                events,
            );
        };
        let wheel_in = || egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: egui::vec2(0.0, 1.0),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Wheel,
            modifiers: egui::Modifiers::COMMAND,
        };
        let beat_under = |view: &TimelineView, x: f32| {
            let (_, left, scroll_x) = view.zoom_anchor.expect("lanes drawn");
            (scroll_x + x - left) / view.pixels_per_beat
        };
        frame(&mut view, vec![]);
        frame(
            &mut view,
            vec![egui::Event::PointerMoved(egui::pos2(600.0, 70.0))],
        );
        frame(&mut view, vec![wheel_in()]);
        frame(&mut view, vec![]);
        frame(
            &mut view,
            vec![egui::Event::PointerMoved(egui::pos2(second_x, 70.0))],
        );
        let before = beat_under(&view, second_x);
        frame(&mut view, vec![wheel_in()]);
        for _ in 0..60 {
            frame(&mut view, vec![]);
        }
        assert!(view.zoom_glide.is_none(), "the glide settles");
        let after = beat_under(&view, second_x);
        assert!(
            (after - before).abs() < 0.05,
            "pointer at x={second_x}: beat {before:.3} moved to {after:.3}"
        );
    }
}

#[test]
fn select_all_and_group_delete_and_duplicate() {
    let ctx = egui::Context::default();
    let mut view = TimelineView::default();
    let mut project = crate::empty_project();
    let t1 = project.tracks[0].id;
    let t2 = project.add_track("Bass").unwrap();
    let a = project.add_clip(t1, "A", 0, 1_920).unwrap();
    let _b = project.add_clip(t2, "B", 1_920, 1_920).unwrap();
    let mut selected_track = Some(t1);
    let mut selected_clip = Some(SelectedClip::Midi(a));
    let mut focus = EditorFocus::Timeline;
    let key = |key| egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::COMMAND,
    };
    let mut run = |view: &mut TimelineView,
                   project: &mut Project,
                   selected_clip: &mut Option<SelectedClip>,
                   events| {
        run_timeline_frame(
            &ctx,
            view,
            project,
            &mut selected_track,
            selected_clip,
            &mut focus,
            events,
        )
        .0
    };
    run(&mut view, &mut project, &mut selected_clip, vec![]);
    let out = run(
        &mut view,
        &mut project,
        &mut selected_clip,
        vec![key(egui::Key::A)],
    );
    assert_eq!(view.selection.len(), 2);
    assert_eq!(out.status.as_deref(), Some("Selected 2 clips"));

    // Duplicate shifts the two-clip group by its 3840-tick span on the same tracks.
    let out = run(
        &mut view,
        &mut project,
        &mut selected_clip,
        vec![key(egui::Key::D)],
    );
    assert_eq!(out.status.as_deref(), Some("Duplicated 2 clips"));
    assert_eq!(project.tracks[0].clips[1].start_tick, 3_840);
    assert_eq!(project.tracks[1].clips[1].start_tick, 5_760);
    assert_eq!(view.selection.len(), 2);

    // Delete removes the whole (duplicated) selection and nothing else.
    let out = run(
        &mut view,
        &mut project,
        &mut selected_clip,
        vec![egui::Event::Key {
            key: egui::Key::Delete,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }],
    );
    assert_eq!(out.status.as_deref(), Some("Deleted 2 clips"));
    assert_eq!(project.tracks[0].clips.len(), 1);
    assert_eq!(project.tracks[1].clips.len(), 1);
    assert!(view.selection.is_empty() && selected_clip.is_none());
}

#[test]
fn ctrl_click_toggles_clips_in_the_selection() {
    let ctx = egui::Context::default();
    let mut view = TimelineView::default();
    let mut project = crate::empty_project();
    let t1 = project.tracks[0].id;
    let t2 = project.add_track("Bass").unwrap();
    let a = SelectedClip::Midi(project.add_clip(t1, "A", 0, 1_920).unwrap());
    let b = SelectedClip::Midi(project.add_clip(t2, "B", 1_920, 1_920).unwrap());
    let mut selected_track = Some(t1);
    let mut selected_clip = None;
    let mut focus = EditorFocus::Timeline;
    let mut click = |view: &mut TimelineView,
                     selected_track: &mut Option<u64>,
                     selected_clip: &mut Option<SelectedClip>,
                     pos: egui::Pos2,
                     modifiers: egui::Modifiers| {
        for events in [
            vec![egui::Event::PointerMoved(pos)],
            vec![egui::Event::PointerButton {
                pos,
                pressed: true,
                button: egui::PointerButton::Primary,
                modifiers,
            }],
            vec![egui::Event::PointerButton {
                pos,
                pressed: false,
                button: egui::PointerButton::Primary,
                modifiers,
            }],
        ] {
            let mut raw_events = vec![egui::Event::ModifiersChanged(modifiers)];
            raw_events.extend(events);
            run_timeline_frame(
                &ctx,
                view,
                &mut project,
                selected_track,
                selected_clip,
                &mut focus,
                raw_events,
            );
        }
    };
    click(
        &mut view,
        &mut selected_track,
        &mut selected_clip,
        egui::pos2(0.0, 0.0),
        egui::Modifiers::NONE,
    );
    // Lane rects: find where the clips are drawn from the view's layout.
    let lane_x = |tick: u64| 190.0 + tick as f32 * (48.0 / 960.0) + 20.0;
    let rows = view.last_lane_rects.clone();
    let row_y = |row: usize| rows[row].1.center().y;
    click(
        &mut view,
        &mut selected_track,
        &mut selected_clip,
        egui::pos2(lane_x(0), row_y(0)),
        egui::Modifiers::NONE,
    );
    assert_eq!(view.selection, vec![(t1, a)]);
    click(
        &mut view,
        &mut selected_track,
        &mut selected_clip,
        egui::pos2(lane_x(1_920), row_y(1)),
        egui::Modifiers::COMMAND,
    );
    assert_eq!(view.selection, vec![(t1, a), (t2, b)]);
    assert_eq!((selected_track, selected_clip), (Some(t2), Some(b)));
    click(
        &mut view,
        &mut selected_track,
        &mut selected_clip,
        egui::pos2(lane_x(0), row_y(0)),
        egui::Modifiers::COMMAND,
    );
    assert_eq!(view.selection, vec![(t2, b)]);
    assert_eq!((selected_track, selected_clip), (Some(t2), Some(b)));
}

#[test]
fn clip_drag_released_below_the_lanes_lands_on_the_nearest_lane() {
    let ctx = egui::Context::default();
    let mut view = TimelineView::default();
    let mut project = crate::empty_project();
    let t1 = project.tracks[0].id;
    let t2 = project.add_track("Bass").unwrap();
    let clip = project.add_clip(t1, "A", 0, 1_920).unwrap();
    let mut selected_track = Some(t1);
    let mut selected_clip = None;
    let mut focus = EditorFocus::Timeline;
    let lane_x = |tick: u64| 190.0 + tick as f32 * (48.0 / 960.0) + 20.0;
    run_timeline_frame(
        &ctx,
        &mut view,
        &mut project,
        &mut selected_track,
        &mut selected_clip,
        &mut focus,
        vec![],
    );
    let rows = view.last_lane_rects.clone();
    let row_y = |row: usize| rows[row].1.center().y;
    let start = egui::pos2(lane_x(0), row_y(0));
    // Well below the last lane, where the move used to be refused and dropped.
    let below = egui::pos2(lane_x(0), row_y(1) + TRACK_ROW_HEIGHT * 1.5);
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        pressed,
        button: egui::PointerButton::Primary,
        modifiers: egui::Modifiers::NONE,
    };
    for events in [
        vec![egui::Event::PointerMoved(start)],
        vec![button(start, true)],
        vec![egui::Event::PointerMoved(start + egui::vec2(0.0, 12.0))],
        vec![egui::Event::PointerMoved(egui::pos2(start.x, row_y(1)))],
        vec![egui::Event::PointerMoved(below)],
        vec![button(below, false)],
    ] {
        run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            events,
        );
    }
    assert!(
        project.clip(t1, clip).is_none(),
        "the clip should have left track 1"
    );
    assert_eq!(project.tracks[1].clips.len(), 1);
    assert_eq!(project.tracks[1].id, t2);
}

#[test]
fn clip_drag_over_the_ruler_with_lanes_scrolled_out_of_view_follows_a_visible_lane() {
    // Lanes past the bottom of the view have an empty visible rect; picking
    // the nearest lane used to clamp into it and panic.
    let ctx = egui::Context::default();
    let mut view = TimelineView::default();
    let mut project = crate::empty_project();
    let t1 = project.tracks[0].id;
    for i in 0..12 {
        project.add_track(format!("Extra {i}")).unwrap();
    }
    let clip = project.add_clip(t1, "A", 0, 1_920).unwrap();
    let mut selected_track = Some(t1);
    let mut selected_clip = None;
    let mut focus = EditorFocus::Timeline;
    let lane_x = |tick: u64| 190.0 + tick as f32 * (48.0 / 960.0) + 20.0;
    run_timeline_frame(
        &ctx,
        &mut view,
        &mut project,
        &mut selected_track,
        &mut selected_clip,
        &mut focus,
        vec![],
    );
    let rows = view.last_lane_rects.clone();
    let start = egui::pos2(lane_x(0), rows[0].1.center().y);
    let above = egui::pos2(start.x, rows[0].1.top() - 30.0);
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        pressed,
        button: egui::PointerButton::Primary,
        modifiers: egui::Modifiers::NONE,
    };
    for events in [
        vec![egui::Event::PointerMoved(start)],
        vec![button(start, true)],
        vec![egui::Event::PointerMoved(start + egui::vec2(0.0, 12.0))],
        vec![egui::Event::PointerMoved(above)],
        vec![button(above, false)],
    ] {
        run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            events,
        );
    }
    assert!(
        project.clip(t1, clip).is_some(),
        "the clip stays on the top lane, the nearest visible one"
    );
}

#[test]
fn double_click_track_header_renames_inline() {
    let ctx = egui::Context::default();
    let mut view = TimelineView::default();
    let mut project = crate::empty_project();
    let mut selected_track = project.tracks.first().map(|t| t.id);
    let mut selected_clip = None;
    let mut focus = EditorFocus::Timeline;
    let mut frame = |view: &mut TimelineView, project: &mut Project, events| {
        run_timeline_frame(
            &ctx,
            view,
            project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            events,
        )
        .0
    };
    frame(&mut view, &mut project, vec![]);
    let header = view
        .last_track_header_rect
        .expect("the first track header is laid out")
        .left_top()
        + egui::vec2(70.0, 12.0);
    let button = |pressed| egui::Event::PointerButton {
        pos: header,
        pressed,
        button: egui::PointerButton::Primary,
        modifiers: egui::Modifiers::NONE,
    };
    frame(
        &mut view,
        &mut project,
        vec![egui::Event::PointerMoved(header)],
    );
    frame(&mut view, &mut project, vec![button(true), button(false)]);
    frame(&mut view, &mut project, vec![button(true), button(false)]);
    assert!(
        view.renaming.is_some(),
        "double-click starts an inline rename"
    );
    frame(&mut view, &mut project, vec![]);
    let key = |key, modifiers| egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers,
    };
    frame(
        &mut view,
        &mut project,
        vec![
            key(egui::Key::A, egui::Modifiers::COMMAND),
            egui::Event::Text("Bass".to_owned()),
        ],
    );
    let out = frame(
        &mut view,
        &mut project,
        vec![key(egui::Key::Enter, egui::Modifiers::NONE)],
    );
    frame(&mut view, &mut project, vec![]);
    assert_eq!(project.tracks[0].name, "Bass");
    assert!(view.renaming.is_none());
    assert!(out.discrete_edited || project.tracks[0].name == "Bass");
}

#[test]
fn right_click_on_empty_lane_offers_new_clip_and_paste() {
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let mut view = TimelineView::default();
    let mut project = crate::empty_project();
    let mut selected_track = project.tracks.first().map(|t| t.id);
    let mut selected_clip = None;
    let mut focus = EditorFocus::Timeline;
    let mut frame = |view: &mut TimelineView, events| {
        run_timeline_frame(
            &ctx,
            view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            events,
        )
        .1
    };
    frame(&mut view, vec![]);
    let pos = egui::pos2(600.0, view.last_lane_rects[0].1.center().y);
    let button = |pressed| egui::Event::PointerButton {
        pos,
        pressed,
        button: egui::PointerButton::Secondary,
        modifiers: egui::Modifiers::NONE,
    };
    frame(&mut view, vec![egui::Event::PointerMoved(pos)]);
    // Press and release in one frame, like a fast OS right-click.
    frame(&mut view, vec![button(true), button(false)]);
    assert!(
        view.menu_lane.is_some(),
        "right-click should target the lane"
    );
    let out = frame(&mut view, vec![]);
    let update = out.platform_output.accesskit_update.unwrap();
    let labels: Vec<_> = update.nodes.iter().filter_map(|(_, n)| n.label()).collect();
    assert!(labels.contains(&"New MIDI Clip Here"), "{labels:?}");
}

#[test]
fn timeline_exposes_clips_and_ruler_in_accesskit_and_moves_via_keyboard() {
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let mut view = TimelineView::default();
    let mut project = crate::empty_project();
    let t1 = project.tracks[0].id;
    let t2 = project.add_track("Bass").unwrap();
    let c1 = project.add_clip(t1, "Hook", 0, 1_920).unwrap();
    let mut selected_track = Some(t1);
    let mut selected_clip = Some(SelectedClip::Midi(c1));
    let mut focus = EditorFocus::Timeline;

    let (_, frame) = run_timeline_frame(
        &ctx,
        &mut view,
        &mut project,
        &mut selected_track,
        &mut selected_clip,
        &mut focus,
        vec![],
    );
    let update = frame.platform_output.accesskit_update.unwrap();
    let names: Vec<_> = update
        .nodes
        .iter()
        .filter_map(|(_, node)| node.label())
        .collect();
    assert!(names.contains(&"Hook"));
    assert!(
        names
            .iter()
            .any(|label| label.starts_with("Arrangement ruler"))
    );

    // Alt+ArrowDown moves the selected clip onto Track 2.
    let (out, _) = run_timeline_frame(
        &ctx,
        &mut view,
        &mut project,
        &mut selected_track,
        &mut selected_clip,
        &mut focus,
        vec![egui::Event::Key {
            key: egui::Key::ArrowDown,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::ALT,
        }],
    );
    assert!(out.sequence_dirty && out.discrete_edited);
    assert_eq!(selected_track, Some(t2));
    assert!(project.clip(t2, c1).is_some());
}

#[test]
fn track_headers_align_with_their_clip_lanes() {
    let ctx = egui::Context::default();
    theme::install(&ctx);
    ctx.enable_accesskit();
    let mut project = crate::empty_project();
    for index in 0..3 {
        let track = project.add_track(format!("Track {index} check")).unwrap();
        project
            .add_clip(track, format!("Clip {index} check"), 0, 1_920)
            .unwrap();
    }
    let (_, frame) = run_timeline_frame(
        &ctx,
        &mut TimelineView::default(),
        &mut project,
        &mut None,
        &mut None,
        &mut EditorFocus::Timeline,
        vec![],
    );
    let nodes = frame.platform_output.accesskit_update.unwrap().nodes;
    let row_center = |label: &str| {
        let bounds = nodes
            .iter()
            .find_map(|(_, node)| {
                (node.role() == egui::Role::Button && node.label() == Some(label))
                    .then(|| node.bounds())
                    .flatten()
            })
            .unwrap_or_else(|| panic!("Missing bounds for {label}"));
        (bounds.y0 + bounds.y1) * 0.5
    };
    for index in 0..3 {
        let header = row_center(&format!("Track {index} check"));
        let clip = row_center(&format!("Clip {index} check"));
        assert!(
            (header - clip).abs() < 1.0,
            "Track {index}: header={header}, clip={clip}"
        );
    }
}

#[test]
fn send_automation_lanes_are_offered_and_created_on_first_edit() {
    let mut project = Project::demo_4bar();
    let track_id = project.tracks[0].id;
    let ret = project.add_return_track("Delay").unwrap();
    let track = project.track(track_id).unwrap();
    let lanes = AutoParam::all(&project, track);
    assert!(lanes.contains(&AutoParam::Send { return_id: ret }));
    let return_track = project.track(ret).unwrap();
    assert!(
        !AutoParam::all(&project, return_track)
            .iter()
            .any(|p| matches!(p, AutoParam::Send { .. })),
        "return tracks cannot send to themselves"
    );

    let param = AutoParam::Send { return_id: ret };
    let lane = lane_mut(&mut project, LaneTarget::Track(track_id), param).unwrap();
    lane.insert_point(0, 0.75);
    lane.enabled = true;
    let track = project.track(track_id).unwrap();
    let saved = &track.send_automation[0];
    assert_eq!(saved.return_id, ret);
    assert_eq!(saved.lane.points[0].value, 0.75);
    assert_eq!(
        project.compile_sequence().automation[0].sends[0].return_id,
        ret
    );

    // A return that outputs into a group must not offer that group a send
    // automation lane: it would close Return -> Group -> Return.
    let group = project.add_group_track("Bus").unwrap();
    assert!(project.set_output_bus(ret, Some(group)));
    let group_track = project.track(group).unwrap();
    assert!(
        !AutoParam::all(&project, group_track).contains(&AutoParam::Send { return_id: ret }),
        "cycle-forming send automation must not be offered"
    );
    assert!(
        lane_mut(
            &mut project,
            LaneTarget::Track(group),
            AutoParam::Send { return_id: ret }
        )
        .is_none(),
        "cycle-forming send automation must not be creatable"
    );
}

#[test]
fn automation_lane_ui_adds_drags_switches_and_deletes_points() {
    let ctx = egui::Context::default();
    theme::install(&ctx);
    ctx.enable_accesskit();
    let mut view = TimelineView::default();
    let mut project = crate::empty_project();
    let t1 = project.tracks[0].id;
    let mut selected_track = Some(t1);
    let mut selected_clip = None;
    let mut focus = EditorFocus::Timeline;
    let mut frame = |view: &mut TimelineView, project: &mut Project, events| {
        run_timeline_frame(
            &ctx,
            view,
            project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            events,
        )
    };

    // Click the "A" automation toggle in the track header to reveal the Volume lane.
    let (_, output) = frame(&mut view, &mut project, vec![]);
    let nodes = output.platform_output.accesskit_update.unwrap().nodes;
    let a_bounds = nodes
        .iter()
        .find_map(|(_, node)| {
            node.label()
                .filter(|l| l.starts_with("Automation:"))
                .and_then(|_| node.bounds())
        })
        .expect("Automation button should exist in AccessKit");
    let a_pos = egui::pos2(
        ((a_bounds.x0 + a_bounds.x1) * 0.5) as f32,
        ((a_bounds.y0 + a_bounds.y1) * 0.5) as f32,
    );
    let tap = |pos| {
        vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                pressed: true,
                button: egui::PointerButton::Primary,
                modifiers: egui::Modifiers::NONE,
            },
            egui::Event::PointerButton {
                pos,
                pressed: false,
                button: egui::PointerButton::Primary,
                modifiers: egui::Modifiers::NONE,
            },
        ]
    };
    frame(&mut view, &mut project, tap(a_pos));
    assert_eq!(
        view.automation_lanes.get(&t1).cloned(),
        Some(vec![AutoParam::Volume])
    );

    // Clicking inside the lane adds the first point and switches Read on.
    let (_, output) = frame(&mut view, &mut project, vec![]);
    let nodes = output.platform_output.accesskit_update.unwrap().nodes;
    let lane_bounds = nodes
        .iter()
        .find_map(|(_, node)| {
            (node.label() == Some("Volume automation lane"))
                .then(|| node.bounds())
                .flatten()
        })
        .expect("Volume automation lane should be exposed");
    let add_pos = egui::pos2(lane_bounds.x0 as f32 + 210.0, lane_bounds.y0 as f32 + 36.0);
    let (out, _) = frame(&mut view, &mut project, tap(add_pos));
    assert!(out.sequence_dirty && out.discrete_edited);
    assert!(project.tracks[0].volume_automation.enabled);
    assert_eq!(project.tracks[0].volume_automation.points.len(), 1);

    // Choosing Pan in the lane's header leaves the Volume point alone.
    let center_of = |output: &egui::FullOutput, label: &str| {
        let bounds = output
            .platform_output
            .accesskit_update
            .as_ref()
            .unwrap()
            .nodes
            .iter()
            .filter(|(_, node)| node.label() == Some(label))
            .find_map(|(_, node)| node.bounds())
            .unwrap_or_else(|| panic!("{label} should be exposed"));
        egui::pos2(
            ((bounds.x0 + bounds.x1) * 0.5) as f32,
            ((bounds.y0 + bounds.y1) * 0.5) as f32,
        )
    };
    for (from, to, param) in [
        ("Volume automation", "Pan", AutoParam::Pan),
        ("Pan automation", "Volume", AutoParam::Volume),
    ] {
        let (_, output) = frame(&mut view, &mut project, vec![]);
        frame(&mut view, &mut project, tap(center_of(&output, from)));
        let (_, output) = frame(&mut view, &mut project, vec![]);
        frame(&mut view, &mut project, tap(center_of(&output, to)));
        assert_eq!(view.automation_lanes.get(&t1).cloned(), Some(vec![param]));
        assert_eq!(project.tracks[0].volume_automation.points.len(), 1);
    }
    // The Volume lane now lives in a 44px sub-row under the clip lane;
    // derive its geometry from that row.
    let px_per_tick = view.pixels_per_beat / 960.0;
    let inner_top = lane_bounds.y0 as f32 + 6.0;
    let inner_h = AUTO_LANE_HEIGHT - 12.0;
    let lane_left = lane_bounds.x0 as f32;
    let point_pos = |pt: daw_core::AutomationPoint| {
        egui::pos2(
            lane_left + pt.tick as f32 * px_per_tick,
            (inner_top + inner_h) - inner_h * AutoParam::Volume.norm_of(pt.value),
        )
    };
    let pt = project.tracks[0].volume_automation.points[0];
    let start_pos = point_pos(pt);
    let moved_pos = egui::pos2(start_pos.x + 48.0, inner_top + 4.0);
    frame(
        &mut view,
        &mut project,
        vec![egui::Event::PointerMoved(start_pos)],
    );
    frame(
        &mut view,
        &mut project,
        vec![egui::Event::PointerButton {
            pos: start_pos,
            pressed: true,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        }],
    );
    let (out, _) = frame(
        &mut view,
        &mut project,
        vec![egui::Event::PointerMoved(moved_pos)],
    );
    assert!(out.gesture_active && out.sequence_dirty);
    let (out, _) = frame(
        &mut view,
        &mut project,
        vec![egui::Event::PointerButton {
            pos: moved_pos,
            pressed: false,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        }],
    );
    assert!(out.discrete_edited && !out.gesture_active);
    let moved_pt = project.tracks[0].volume_automation.points[0];
    assert!(moved_pt.tick > pt.tick && moved_pt.value > pt.value);

    let pt_pos = point_pos(moved_pt);
    let press_at = |pos, pressed| {
        vec![egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        }]
    };
    // Pause past egui's double-click window after the drag before double-clicking to delete.
    for _ in 0..35 {
        frame(&mut view, &mut project, vec![]);
    }
    frame(
        &mut view,
        &mut project,
        vec![egui::Event::PointerMoved(pt_pos)],
    );
    frame(&mut view, &mut project, press_at(pt_pos, true));
    frame(&mut view, &mut project, press_at(pt_pos, false));
    frame(&mut view, &mut project, press_at(pt_pos, true));
    let (out, _) = frame(&mut view, &mut project, press_at(pt_pos, false));
    assert!(out.sequence_dirty && out.discrete_edited);
    assert!(project.tracks[0].volume_automation.points.is_empty());

    // The Read/Off button in the header toggles automation Read off.
    let mode_bounds = nodes
        .iter()
        .find_map(|(_, node)| {
            (node.label() == Some("Read automation"))
                .then(|| node.bounds())
                .flatten()
        })
        .expect("Read automation chip should be exposed");
    let mode_pos = egui::pos2(
        ((mode_bounds.x0 + mode_bounds.x1) * 0.5) as f32,
        ((mode_bounds.y0 + mode_bounds.y1) * 0.5) as f32,
    );
    let (out, _) = frame(&mut view, &mut project, tap(mode_pos));
    assert!(out.sequence_dirty && out.discrete_edited);
    assert!(!project.tracks[0].volume_automation.enabled);
}

#[test]
fn compact_row_header_buttons_fit_inside_gutter() {
    let ctx = egui::Context::default();
    theme::install(&ctx);
    ctx.enable_accesskit();
    let mut view = TimelineView {
        row_height_index: 0,
        ..Default::default()
    };
    let mut project = crate::empty_project();
    let mut selected_track = Some(project.tracks[0].id);
    let mut selected_clip = None;
    let mut focus = EditorFocus::Timeline;
    let (_, output) = run_timeline_frame(
        &ctx,
        &mut view,
        &mut project,
        &mut selected_track,
        &mut selected_clip,
        &mut focus,
        vec![],
    );
    let nodes = output.platform_output.accesskit_update.unwrap().nodes;
    let a_bounds = nodes
        .iter()
        .find_map(|(_, node)| {
            node.label()
                .filter(|l| l.starts_with("Automation:"))
                .and_then(|_| node.bounds())
        })
        .expect("Automation button should exist in compact rows");
    assert!(
        a_bounds.x1 <= 190.0,
        "compact header A button overflowed gutter: x1={}",
        a_bounds.x1
    );
}

#[test]
fn marquee_drag_selects_clips_across_tracks() {
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    ctx.enable_accesskit();
    let mut view = TimelineView::default();
    let mut project = crate::empty_project();
    let t1 = project.tracks[0].id;
    let t2 = project.add_track("Bass").unwrap();
    let c1 = project.add_clip(t1, "First Clip", 0, 1_920).unwrap();
    let c2 = project.add_clip(t2, "Second Clip", 0, 1_920).unwrap();
    let mut selected_track = Some(t1);
    let mut selected_clip = None;
    let mut focus = EditorFocus::Timeline;
    let mut run = |view: &mut TimelineView,
                   project: &mut Project,
                   events: Vec<egui::Event>|
     -> egui::FullOutput {
        run_timeline_frame(
            &ctx,
            view,
            project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            events,
        )
        .1
    };
    let frame = run(&mut view, &mut project, vec![]);
    let bounds_of = |frame: &egui::FullOutput, label: &str| -> egui::Rect {
        let node = frame
            .platform_output
            .accesskit_update
            .as_ref()
            .unwrap()
            .nodes
            .iter()
            .find_map(|(_, node)| {
                (node.label() == Some(label))
                    .then(|| node.bounds())
                    .flatten()
            })
            .unwrap_or_else(|| panic!("Missing bounds for {label}"));
        egui::Rect::from_min_max(
            egui::pos2(node.x0 as f32, node.y0 as f32),
            egui::pos2(node.x1 as f32, node.y1 as f32),
        )
    };
    let clip1 = bounds_of(&frame, "First Clip");
    let clip2 = bounds_of(&frame, "Second Clip");
    // Start in empty lane space right of clip 1, drag to cover clip 2 too.
    let origin = egui::pos2(clip1.right() + 16.0, clip1.center().y);
    let current = egui::pos2(clip2.left() + 6.0, clip2.center().y);
    let button = |pos: egui::Pos2, pressed: bool| egui::Event::PointerButton {
        pos,
        pressed,
        button: egui::PointerButton::Primary,
        modifiers: egui::Modifiers::NONE,
    };
    run(
        &mut view,
        &mut project,
        vec![egui::Event::PointerMoved(origin), button(origin, true)],
    );
    run(
        &mut view,
        &mut project,
        vec![egui::Event::PointerMoved(origin + egui::vec2(8.0, 0.0))],
    );
    run(
        &mut view,
        &mut project,
        vec![egui::Event::PointerMoved(current)],
    );
    run(&mut view, &mut project, vec![button(current, false)]);

    assert!(
        view.selection.contains(&(t1, SelectedClip::Midi(c1))),
        "selection {:?}",
        view.selection
    );
    assert!(
        view.selection.contains(&(t2, SelectedClip::Midi(c2))),
        "selection {:?}",
        view.selection
    );
}

#[test]
fn open_sub_lanes_stack_below_clips_and_clips_stay_clickable() {
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    ctx.enable_accesskit();
    let mut view = TimelineView::default();
    let mut project = crate::empty_project();
    let t1 = project.tracks[0].id;
    let clip = project.add_clip(t1, "StackClip", 0, 1_920).unwrap();
    let mut selected_track = Some(t1);
    let mut selected_clip = None;
    let mut focus = EditorFocus::Timeline;
    let mut run = |view: &mut TimelineView,
                   project: &mut Project,
                   events: Vec<egui::Event>|
     -> (TimelineOutput, egui::FullOutput) {
        run_timeline_frame(
            &ctx,
            view,
            project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            events,
        )
    };
    let bounds_of = |frame: &egui::FullOutput, label: &str| -> egui::Rect {
        let node = frame
            .platform_output
            .accesskit_update
            .as_ref()
            .unwrap()
            .nodes
            .iter()
            .find_map(|(_, node)| {
                (node.label() == Some(label))
                    .then(|| node.bounds())
                    .flatten()
            })
            .unwrap_or_else(|| panic!("Missing bounds for {label}"));
        egui::Rect::from_min_max(
            egui::pos2(node.x0 as f32, node.y0 as f32),
            egui::pos2(node.x1 as f32, node.y1 as f32),
        )
    };
    let tap = |pos: egui::Pos2| {
        vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                pressed: true,
                button: egui::PointerButton::Primary,
                modifiers: egui::Modifiers::NONE,
            },
            egui::Event::PointerButton {
                pos,
                pressed: false,
                button: egui::PointerButton::Primary,
                modifiers: egui::Modifiers::NONE,
            },
        ]
    };

    // Open Volume + Pan sub-lanes directly, then render.
    view.automation_lanes
        .insert(t1, vec![AutoParam::Volume, AutoParam::Pan]);
    let (_, frame) = run(&mut view, &mut project, vec![]);
    let clip_bounds = bounds_of(&frame, "StackClip");
    let volume_chip = bounds_of(&frame, "Volume automation");
    let pan_chip = bounds_of(&frame, "Pan automation");
    assert!(
        volume_chip.top() >= clip_bounds.bottom() - 2.0,
        "volume sub-lane not below clip lane: chip {} clip {}",
        volume_chip.top(),
        clip_bounds.bottom()
    );
    assert!(
        pan_chip.top() > volume_chip.top(),
        "pan sub-lane not stacked below volume"
    );

    // Clips remain clickable while sub-lanes are open.
    run(&mut view, &mut project, tap(clip_bounds.center()));
    assert_eq!(selected_clip, Some(SelectedClip::Midi(clip)));
    assert!(view.selection.contains(&(t1, SelectedClip::Midi(clip))));
}

#[test]
fn zero_key_mutes_selected_midi_clip_and_marks_sequence_dirty() {
    // Regression test (audit #4 / test #4): muting a MIDI clip changes
    // the compiled sequence, so the engine must be resynced.
    let ctx = egui::Context::default();
    let mut view = TimelineView::default();
    let mut project = crate::empty_project();
    let t1 = project.tracks[0].id;
    let a = project.add_clip(t1, "A", 0, 1_920).unwrap();
    let mut selected_track = Some(t1);
    let mut selected_clip = Some(SelectedClip::Midi(a));
    let mut focus = EditorFocus::Timeline;
    run_timeline_frame(
        &ctx,
        &mut view,
        &mut project,
        &mut selected_track,
        &mut selected_clip,
        &mut focus,
        vec![],
    );
    let (out, _) = run_timeline_frame(
        &ctx,
        &mut view,
        &mut project,
        &mut selected_track,
        &mut selected_clip,
        &mut focus,
        vec![egui::Event::Key {
            key: egui::Key::Num0,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }],
    );
    assert!(project.clip(t1, a).unwrap().muted, "0 key must mute");
    assert!(
        out.sequence_dirty,
        "MIDI clip mute must sync the engine sequence"
    );
}

#[test]
fn open_sub_lanes_do_not_shift_the_next_track_header_or_lane() {
    // Regression test (audit P0-5 / test #3): gutter sub-headers used
    // to allocate AUTO_LANE_HEIGHT twice, pushing track 2's header
    // 44px per open lane below its clip lane.
    let ctx = egui::Context::default();
    let mut view = TimelineView::default();
    let mut project = crate::empty_project();
    let t1 = project.tracks[0].id;
    let t2 = project.add_track("Second").unwrap();
    project.add_clip(t1, "A", 0, 1_920).unwrap();
    project.add_clip(t2, "B", 0, 1_920).unwrap();
    let mut selected_track = Some(t1);
    let mut selected_clip = None;
    let mut focus = EditorFocus::Timeline;
    view.automation_lanes
        .insert(t1, vec![AutoParam::Volume, AutoParam::Pan]);

    run_timeline_frame(
        &ctx,
        &mut view,
        &mut project,
        &mut selected_track,
        &mut selected_clip,
        &mut focus,
        vec![],
    );

    let header2 = view
        .last_track_header_rects
        .iter()
        .find(|(id, _)| *id == t2)
        .map(|(_, rect)| *rect)
        .expect("track 2 header rect captured");
    let lane2 = view
        .last_lane_rects
        .iter()
        .find(|(id, _)| *id == t2)
        .map(|(_, rect)| *rect)
        .expect("track 2 lane rect captured");
    assert!(
        (header2.center().y - lane2.center().y).abs() < 1.0,
        "track 2 header center {} vs lane center {}",
        header2.center().y,
        lane2.center().y
    );
}

#[test]
fn collapsed_group_hides_member_rows_and_expanding_restores_them() {
    let ctx = egui::Context::default();
    let mut view = TimelineView::default();
    let mut project = crate::empty_project();
    let member = project.tracks[0].id;
    let group = project.add_group_track("Bus").unwrap();
    assert!(project.set_output_bus(member, Some(group)));
    let mut selected_track = Some(member);
    let mut selected_clip = None;
    let mut focus = EditorFocus::Timeline;

    run_timeline_frame(
        &ctx,
        &mut view,
        &mut project,
        &mut selected_track,
        &mut selected_clip,
        &mut focus,
        vec![],
    );
    assert!(
        view.last_track_header_rects
            .iter()
            .any(|(id, _)| *id == member),
        "member header visible before collapse"
    );

    view.collapsed_groups.insert(group);
    run_timeline_frame(
        &ctx,
        &mut view,
        &mut project,
        &mut selected_track,
        &mut selected_clip,
        &mut focus,
        vec![],
    );
    assert!(
        view.last_track_header_rects
            .iter()
            .any(|(id, _)| *id == group),
        "group header stays visible when collapsed"
    );
    assert!(
        !view
            .last_track_header_rects
            .iter()
            .any(|(id, _)| *id == member),
        "member header hidden when group collapsed"
    );
    assert!(
        !view.last_lane_rects.iter().any(|(id, _)| *id == member),
        "member lane hidden when group collapsed"
    );

    view.collapsed_groups.remove(&group);
    run_timeline_frame(
        &ctx,
        &mut view,
        &mut project,
        &mut selected_track,
        &mut selected_clip,
        &mut focus,
        vec![],
    );
    assert!(
        view.last_track_header_rects
            .iter()
            .any(|(id, _)| *id == member),
        "member header restored after expanding"
    );
}

#[test]
fn clip_tracks_context_menu_targets_right_clicked_audio() {
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let mut view = TimelineView::default();
    let mut project = crate::empty_project();
    let track = project.tracks[0].id;
    let audio = project
        .add_audio_clip(track, "Audio", "beat.wav", 0, 3840)
        .unwrap();
    let other = project.add_clip(track, "Other", 3840, 1920).unwrap();
    let mut selected_track = Some(track);
    let mut selected_clip = Some(SelectedClip::Midi(other));
    let mut focus = EditorFocus::Timeline;
    let mut frame = |view: &mut TimelineView, events| {
        run_timeline_frame(
            &ctx,
            view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            events,
        )
        .1
    };
    frame(&mut view, vec![]);
    let pos = view.last_lane_rects[0].1.left_center() + egui::vec2(50., 0.);
    let button = |pressed| egui::Event::PointerButton {
        pos,
        pressed,
        button: egui::PointerButton::Secondary,
        modifiers: egui::Modifiers::NONE,
    };
    frame(&mut view, vec![egui::Event::PointerMoved(pos)]);
    frame(&mut view, vec![button(true), button(false)]);
    let output = frame(&mut view, vec![]);
    assert_eq!(view.menu_clip, Some((track, SelectedClip::Audio(audio))));
    assert_eq!(selected_clip, Some(SelectedClip::Audio(audio)));
    let update = output.platform_output.accesskit_update.unwrap();
    let labels: Vec<_> = update.nodes.iter().filter_map(|(_, n)| n.label()).collect();
    for id in [
        Id::SplitIntoStems,
        #[cfg(feature = "onnx")]
        Id::ExtractGuitar,
        Id::TranscribeClip,
        Id::TranscribeDrums,
        Id::SliceToDrumRack,
        Id::StripSilence,
        Id::ConsolidateClip,
        Id::RecordingTempo,
    ] {
        assert!(
            labels.iter().any(|label| label.trim() == id.menu_label()),
            "{labels:?}"
        );
    }
}

#[test]
fn split_then_duplicate_selects_the_copy_and_leaves_hidden_tracks_untouched() {
    for zoom in [60.0, 120.0] {
        let ctx = egui::Context::default();
        let mut view = TimelineView {
            pixels_per_beat: zoom,
            ..Default::default()
        };
        let mut project = crate::empty_project();
        let track = project.tracks[0].id;
        let clip = project.add_clip(track, "Phrase", 0, 1920).unwrap();
        project.add_note(track, clip, 60, 100, 0, 480).unwrap();
        project.add_note(track, clip, 64, 95, 1080, 480).unwrap();
        let group = project.add_group_track("Backing").unwrap();
        let hidden = project.add_track("Hidden").unwrap();
        assert!(project.set_output_bus(hidden, Some(group)));
        project.add_clip(hidden, "Backing", 0, 1920).unwrap();
        let untouched = project.track(hidden).unwrap().clips.clone();
        view.collapsed_groups.insert(group);
        project.transport.playing = true;
        project.transport.playhead_tick = 960;
        let mut selected_track = Some(track);
        let mut selected_clip = Some(SelectedClip::Midi(clip));
        let mut focus = EditorFocus::Timeline;
        for key in [None, Some(egui::Key::E), Some(egui::Key::D)] {
            let events = key
                .into_iter()
                .map(|key| egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::COMMAND,
                })
                .collect();
            let (out, _) = run_timeline_frame(
                &ctx,
                &mut view,
                &mut project,
                &mut selected_track,
                &mut selected_clip,
                &mut focus,
                events,
            );
            if key.is_some() {
                assert!(out.sequence_dirty && out.discrete_edited);
                let last = project.track(track).unwrap().clips.last().unwrap();
                assert_eq!(selected_clip, Some(SelectedClip::Midi(last.id)));
                assert_eq!(view.selection, vec![(track, selected_clip.unwrap())]);
            }
        }
        let clips = &project.track(track).unwrap().clips;
        assert_eq!(clips.len(), 3);
        for (i, clip) in clips.iter().enumerate() {
            assert_eq!((clip.start_tick, clip.length_ticks), (960 * i as u64, 960));
            assert_eq!(clip.notes.len(), 1);
            let note = clip.notes[0];
            assert_eq!(
                (note.pitch, note.start_tick),
                if i == 0 { (60, 0) } else { (64, 120) }
            );
        }
        assert_eq!(project.track(hidden).unwrap().clips, untouched);
    }
}

#[test]
fn shrinking_the_arrangement_reveals_the_selected_track() {
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let mut view = TimelineView::default();
    let mut project = crate::empty_project();
    let selected = project.add_track("Bass").unwrap();
    project.add_track("Keys").unwrap();
    project.add_track("Drums").unwrap();
    let cache = AudioBufferCache::default();
    for (index, height) in [480., 480., 185., 185., 185., 185.].into_iter().enumerate() {
        let mut frame = ctx.run_ui(
            egui::RawInput {
                time: Some(index as f64),
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(944., height),
                )),
                ..Default::default()
            },
            |ui| {
                view.ui(
                    ui,
                    &mut project,
                    &cache,
                    &mut Some(selected),
                    &mut None,
                    &mut EditorFocus::PianoRoll,
                    0,
                    8,
                    None,
                    None,
                );
            },
        );
        frame.textures_delta.clear();
    }
    let row = view
        .last_track_header_rects
        .iter()
        .find(|(id, _)| *id == selected)
        .unwrap()
        .1;
    assert!(
        row.top() > 50. && row.bottom() <= 185.,
        "selected row {row:?}"
    );
}

#[test]
fn section_keyboard_targets_seek_rename_and_open_the_right_menu_without_touching_clips() {
    use egui::accesskit::{Action, ActionRequest, TreeId};

    let ctx = egui::Context::default();
    theme::install(&ctx);
    ctx.enable_accesskit();
    let mut project = Project::demo_4bar();
    let bar = project.signature_map().bar_tick(1);
    project.markers.clear();
    project.add_section(0, "Intro");
    let verse = project.add_section(2 * bar, "Verse");
    let mut view = TimelineView {
        pixels_per_beat: 36.,
        ..Default::default()
    };
    let mut focus = EditorFocus::Timeline;
    let mut track = Some(project.tracks[0].id);
    let mut clip = Some(SelectedClip::Midi(project.tracks[0].clips[0].id));
    let before = project.tracks.clone();
    let mut draw = |view: &mut TimelineView, project: &mut Project, events| {
        run_timeline_frame(
            &ctx, view, project, &mut track, &mut clip, &mut focus, events,
        )
    };
    let key = |key, modifiers| {
        [true, false]
            .map(|pressed| egui::Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers,
            })
            .to_vec()
    };
    let (_, output) = draw(&mut view, &mut project, vec![]);
    let nodes = output.platform_output.accesskit_update.unwrap().nodes;
    let target = |prefix: &str| {
        let (id, node) = nodes
            .iter()
            .find(|(_, n)| {
                n.label()
                    .is_some_and(|s| s.starts_with(prefix) && s.ends_with("2 bars"))
            })
            .unwrap();
        assert!(node.supports_action(Action::Click));
        assert!(node.supports_action(Action::ShowContextMenu));
        *id
    };
    let intro = target("Intro");
    let second = target("Verse");
    let request = |target_node, action| {
        vec![egui::Event::AccessKitActionRequest(ActionRequest {
            action,
            target_node,
            target_tree: TreeId::ROOT,
            data: None,
        })]
    };
    let (out, _) = draw(&mut view, &mut project, request(intro, Action::Focus));
    assert_eq!(out.seek_tick, None);
    let (out, _) = draw(
        &mut view,
        &mut project,
        key(egui::Key::ArrowRight, egui::Modifiers::NONE),
    );
    assert_eq!(view.selected_section, Some(verse));
    assert_eq!(out.seek_tick, None);
    let (out, _) = draw(
        &mut view,
        &mut project,
        key(egui::Key::Enter, egui::Modifiers::NONE),
    );
    assert_eq!(out.seek_tick, Some(2 * bar));
    assert!(!out.open_clip_editor);
    draw(
        &mut view,
        &mut project,
        key(egui::Key::F2, egui::Modifiers::NONE),
    );
    assert_eq!(view.marker_renaming.as_ref().unwrap().0, verse);
    draw(
        &mut view,
        &mut project,
        vec![egui::Event::Text(" B".into())],
    );
    let (out, _) = draw(
        &mut view,
        &mut project,
        key(egui::Key::Enter, egui::Modifiers::NONE),
    );
    assert!(out.discrete_edited && !out.open_clip_editor);
    assert_eq!(project.section(verse).unwrap().name, "Verse B");
    draw(
        &mut view,
        &mut project,
        key(egui::Key::F10, egui::Modifiers::SHIFT),
    );
    let (_, menu) = draw(&mut view, &mut project, vec![]);
    assert_eq!(view.section_menu, Some(verse));
    assert!(
        menu.platform_output
            .accesskit_update
            .unwrap()
            .nodes
            .iter()
            .any(|(_, n)| n.label() == Some("Loop This Section"))
    );
    draw(
        &mut view,
        &mut project,
        key(egui::Key::Escape, egui::Modifiers::NONE),
    );
    let (out, _) = draw(&mut view, &mut project, request(second, Action::Click));
    assert_eq!(out.seek_tick, Some(2 * bar));

    // Open without a pointer and arrow into the menu's first action.
    draw(
        &mut view,
        &mut project,
        request(second, Action::ShowContextMenu),
    );
    draw(&mut view, &mut project, vec![]);
    draw(
        &mut view,
        &mut project,
        key(egui::Key::ArrowDown, egui::Modifiers::NONE),
    );
    let (out, _) = draw(
        &mut view,
        &mut project,
        key(egui::Key::Enter, egui::Modifiers::NONE),
    );
    assert_eq!(out.seek_tick, Some(2 * bar));
    assert!(!out.open_clip_editor && !out.discrete_edited);
    assert_eq!(project.tracks, before);
}

#[test]
fn sections_lane_seeks_and_only_reorders_on_a_new_boundary() {
    let ctx = egui::Context::default();
    theme::install(&ctx);
    ctx.enable_accesskit();
    let mut project = Project::demo_4bar();
    let bar = project.signature_map().bar_tick(1);
    project.markers.clear();
    let intro = project.add_section(0, "Intro");
    let verse = project.add_section(2 * bar, "Verse");
    let mut view = TimelineView {
        pixels_per_beat: 36.0,
        ..Default::default()
    };
    let mut focus = EditorFocus::Timeline;
    let mut frame = |view: &mut TimelineView, project: &mut Project, events| {
        run_timeline_frame(
            &ctx, view, project, &mut None, &mut None, &mut focus, events,
        )
    };
    let (_, output) = frame(&mut view, &mut project, vec![]);
    let nodes = output.platform_output.accesskit_update.unwrap().nodes;
    let lane = nodes
        .iter()
        .find(|(_, n)| n.label() == Some("Song sections"))
        .unwrap()
        .1
        .bounds()
        .unwrap();
    let at = |bars: f32| {
        egui::pos2(
            lane.x0 as f32 + bars * 144.0,
            ((lane.y0 + lane.y1) / 2.0) as f32,
        )
    };
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        pressed,
        button: egui::PointerButton::Primary,
        modifiers: egui::Modifiers::NONE,
    };
    let start = at(3.0);
    frame(
        &mut view,
        &mut project,
        vec![egui::Event::PointerMoved(start)],
    );
    let (seek, _) = frame(
        &mut view,
        &mut project,
        vec![button(start, true), button(start, false)],
    );
    assert_eq!(seek.seek_tick, Some(2 * bar));
    assert!(!seek.discrete_edited);
    assert_eq!(view.selected_section, Some(verse));
    for (target, moved) in [(at(2.7), false), (at(0.1), true)] {
        frame(
            &mut view,
            &mut project,
            vec![egui::Event::PointerMoved(start)],
        );
        frame(&mut view, &mut project, vec![button(start, true)]);
        frame(
            &mut view,
            &mut project,
            vec![egui::Event::PointerMoved(target)],
        );
        let (out, _) = frame(&mut view, &mut project, vec![button(target, false)]);
        assert_eq!(out.discrete_edited, moved);
        assert_eq!(out.full_engine_sync, moved);
        assert_eq!(
            project.sections()[0].marker_id,
            if moved { verse } else { intro }
        );
    }
    view.reset_project_state();
    assert!(view.selected_section.is_none());
}

#[test]
fn alt_drag_copies_a_song_section_in_one_undo_step() {
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let mut app = crate::DawApp::new();
    app.apply_capture_scenario(crate::capture::Scenario::Sections);
    let mut frame = eframe::Frame::_new_kittest();
    let mut draw = |app: &mut crate::DawApp, events| {
        let mut output = ctx.run_ui(
            egui::RawInput {
                events,
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1340., 880.),
                )),
                ..Default::default()
            },
            |ui| eframe::App::ui(app, ui, &mut frame),
        );
        output.textures_delta.clear();
        output.shapes
    };
    draw(&mut app, vec![]);
    let shapes = draw(&mut app, vec![]);
    let block = |label: &str| {
        shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(t) if t.galley.text() == label && t.pos.y > 100. => {
                    Some(t.visual_bounding_rect().center())
                }
                _ => None,
            })
            .unwrap()
    };
    let start = block("Intro");
    let target = block("Chorus");
    let before = app.project.clone();
    let history = app.edits.undo_len();
    let press = |pos, pressed| egui::Event::PointerButton {
        pos,
        pressed,
        button: egui::PointerButton::Primary,
        modifiers: egui::Modifiers::ALT,
    };
    for event in [
        egui::Event::PointerMoved(start),
        press(start, true),
        egui::Event::PointerMoved(target),
        press(target, false),
    ] {
        draw(
            &mut app,
            vec![egui::Event::ModifiersChanged(egui::Modifiers::ALT), event],
        );
    }
    let names: Vec<_> = app
        .project
        .markers
        .iter()
        .map(|m| m.name.as_str())
        .collect();
    assert_eq!(names, ["Intro", "Verse", "Intro", "Chorus"]);
    assert_eq!(app.edits.undo_len(), history + 1);
    app.perform_undo(0.);
    assert_eq!(app.project.markers, before.markers);
    assert_eq!(app.project.tracks, before.tracks);
}

#[test]
fn fit_starter_is_consumed_once() {
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    let mut view = TimelineView {
        fit_starter: true,
        ..Default::default()
    };
    let mut project = crate::demo::Starter::Song.project();
    let mut track = Some(project.tracks[0].id);
    let mut clip = None;
    let mut focus = EditorFocus::Timeline;
    run_timeline_frame(
        &ctx,
        &mut view,
        &mut project,
        &mut track,
        &mut clip,
        &mut focus,
        vec![],
    );
    assert!(!view.fit_starter);
    assert!(view.pixels_per_beat < 30.);
    view.pixels_per_beat = 51.;
    run_timeline_frame(
        &ctx,
        &mut view,
        &mut project,
        &mut track,
        &mut clip,
        &mut focus,
        vec![],
    );
    assert_eq!(view.pixels_per_beat, 51.);
}

/// Real arrangement input, from a clip body to a snapped destination, in the
/// full app so selection, clipboard, engine-dirty and undo routing all run.
fn drag_copy(
    app: &mut crate::DawApp,
    from: (usize, f32),
    to: (usize, f32),
    cancel: bool,
) -> egui::CursorIcon {
    drag_clips(app, from, to, cancel, false)
}

fn drag_clips(
    app: &mut crate::DawApp,
    from: (usize, f32),
    to: (usize, f32),
    cancel: bool,
    repeat: bool,
) -> egui::CursorIcon {
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let mut frame = eframe::Frame::_new_kittest();
    let mut draw = |app: &mut crate::DawApp, events| {
        let mut output = ctx.run_ui(
            egui::RawInput {
                events,
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1340., 900.),
                )),
                ..Default::default()
            },
            |ui| eframe::App::ui(app, ui, &mut frame),
        );
        output.textures_delta.clear();
        output.platform_output.cursor_icon
    };
    draw(app, vec![]);
    draw(app, vec![]);
    let point = |(row, beat): (usize, f32)| {
        let lane = app.timeline.last_lane_rects[row].1;
        egui::pos2(
            lane.left() + app.timeline.pixels_per_beat * beat,
            lane.center().y,
        )
    };
    let start = point(from);
    let target = point(to);
    let item = ClipboardItem::Notes(Vec::new());
    clipboard::store(&ctx, item.clone());
    let before = app.project.clone();
    let mods = if repeat {
        egui::Modifiers::COMMAND | egui::Modifiers::SHIFT
    } else {
        egui::Modifiers::COMMAND
    };
    let button = |pos, pressed: bool| egui::Event::PointerButton {
        pos,
        pressed,
        button: egui::PointerButton::Primary,
        modifiers: if repeat && !pressed {
            egui::Modifiers::NONE
        } else {
            mods
        },
    };
    let mut event =
        |app: &mut crate::DawApp, e| draw(app, vec![egui::Event::ModifiersChanged(mods), e]);
    event(app, egui::Event::PointerMoved(start));
    event(app, button(start, true));
    let cursor = event(app, egui::Event::PointerMoved(target));
    assert_eq!(
        app.project.tracks, before.tracks,
        "preview must be read-only"
    );
    if cancel {
        event(
            app,
            egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: mods,
            },
        );
    }
    if repeat {
        // Release the chord while still holding the mouse. A visible repeat
        // preview must never fall through to a destructive move.
        draw(
            app,
            vec![egui::Event::ModifiersChanged(egui::Modifiers::NONE)],
        );
    }
    // Even when both are delivered together, releasing the modifier AFTER
    // the mouse mustn't convert the previewed copy into a destructive move.
    draw(
        app,
        vec![
            button(target, false),
            egui::Event::ModifiersChanged(egui::Modifiers::NONE),
        ],
    );
    assert_eq!(clipboard::in_app(&ctx), Some(item));
    cursor
}

#[test]
fn drag_copy_makes_an_independent_clip_without_adding_a_previous_selection() {
    let mut app = crate::DawApp::new();
    app.project = crate::empty_project();
    let t = app.project.tracks[0].id;
    let a = app.project.add_clip(t, "Motif", 0, 1920).unwrap();
    let note = app.project.add_note(t, a, 60, 98, 480, 240).unwrap();
    let b = app.project.add_clip(t, "Previous", 7680, 960).unwrap();
    app.selected_track_id = Some(t);
    app.selected_clip = Some(SelectedClip::Midi(b));
    let before = app.project.clone();
    let cursor = drag_copy(&mut app, (0, 0.5), (0, 4.65), false);
    let row = &app.project.tracks[0];
    assert_eq!(row.clips.len(), 3);
    assert_eq!(cursor, egui::CursorIcon::Copy);
    assert_eq!(&row.clips[..2], &before.tracks[0].clips[..]);
    let copy = &row.clips[2];
    assert_eq!((copy.name.as_str(), copy.start_tick), ("Motif", 3840));
    assert_ne!(copy.id, a);
    assert_ne!(copy.notes[0].id, note);
    assert_eq!(app.selected_clip, Some(SelectedClip::Midi(copy.id)));
    assert_eq!(app.timeline.selection.len(), 1);
    let after = app.project.clone();
    assert_eq!(app.edits.undo_len(), 1);
    app.perform_undo(0.);
    assert_eq!(app.project.tracks, before.tracks);
    app.perform_redo(0.);
    assert_eq!(app.project.tracks, after.tracks);
}

#[test]
fn drag_copy_places_a_mixed_group_relative_to_the_grabbed_clip() {
    let mut app = crate::DawApp::new();
    app.project = crate::empty_project();
    let p = &mut app.project;
    let t1 = p.tracks[0].id;
    let t2 = p.add_track("Two").unwrap();
    let t3 = p.add_track("Three").unwrap();
    let midi = p.add_clip(t1, "Verse", 0, 960).unwrap();
    let audio = p.add_audio_clip(t2, "Room", "room.wav", 960, 1920).unwrap();
    p.audio_clip_mut(t2, audio).unwrap().offset_secs = 0.4;
    p.track_mut(t1)
        .unwrap()
        .pan_automation
        .insert_point(120, 0.5);
    app.selected_track_id = Some(t1);
    app.selected_clip = Some(SelectedClip::Midi(midi));
    app.timeline.selection = vec![
        (t1, SelectedClip::Midi(midi)),
        (t2, SelectedClip::Audio(audio)),
    ];
    app.timeline.auto_follow = true;
    let before = p.clone();
    drag_copy(&mut app, (1, 1.5), (2, 5.5), false);
    let p = &app.project;
    assert_eq!(p.tracks[0], before.tracks[0]);
    assert_eq!(p.tracks[1].audio_clips, before.tracks[1].audio_clips);
    assert_eq!(p.tracks[1].clips[0].start_tick, 3840);
    assert_eq!(p.tracks[1].pan_automation.points[0].tick, 3960);
    let copy = &p.tracks[2].audio_clips[0];
    assert_eq!((copy.start_tick, copy.offset_secs), (4800, 0.4));
    assert_eq!(app.timeline.selection.len(), 2);
    assert_eq!(app.selected_track_id, Some(t3));
    assert_eq!(app.selected_clip, Some(SelectedClip::Audio(copy.id)));
    assert_eq!(app.edits.undo_len(), 1);
    app.perform_undo(0.);
    assert_eq!(app.project.tracks, before.tracks);
}

#[test]
fn drag_copy_linked_takes_stay_together_and_rejected_drops_do_not_move() {
    let mut app = crate::DawApp::new();
    app.project = crate::empty_project();
    let t1 = app.project.tracks[0].id;
    let t2 = app.project.add_track("Room").unwrap();
    for t in [t1, t2] {
        app.project.track_mut(t).unwrap().edit_group = 1;
        app.project
            .add_audio_clip(t, "Mic", "mic.wav", 0, 1920)
            .unwrap();
    }
    let before = app.project.clone();
    // Same snapped point, Escape over a valid drop, then a cross-track drop.
    for (to, cancel) in [((0, 0.85), false), ((0, 4.5), true), ((1, 4.5), false)] {
        drag_copy(&mut app, (0, 0.5), to, cancel);
        assert_eq!(app.project.tracks, before.tracks);
        assert_eq!(app.edits.undo_len(), 0);
    }
    drag_copy(&mut app, (0, 0.5), (0, 4.5), false);
    for track in &app.project.tracks {
        assert_eq!(track.audio_clips.len(), 2);
        assert_eq!(track.audio_clips[1].start_tick, 3840);
    }
    assert_eq!(app.timeline.selection.len(), 2);
    // Repeating the drop at the same position would create indistinguishable
    // stacks and disable all future edits of the linked copies.
    drag_copy(&mut app, (0, 0.5), (0, 4.5), false);
    assert!(app.project.tracks.iter().all(|t| t.audio_clips.len() == 2));
    assert_eq!(app.edits.undo_len(), 1);
}

#[test]
fn drag_copy_preserves_existing_automation_and_respects_follow_setting() {
    let mut app = crate::DawApp::new();
    app.project = crate::empty_project();
    let t = app.project.tracks[0].id;
    app.project.add_clip(t, "Keys", 0, 1920).unwrap();
    let lane = &mut app.project.tracks[0].volume_automation;
    lane.insert_point(240, 0.25);
    lane.insert_point(4080, 1.0);
    let before = app.project.clone();
    app.timeline.auto_follow = true;
    drag_copy(&mut app, (0, 0.5), (0, 4.5), false);
    assert_eq!(app.project.tracks, before.tracks);
    assert_eq!(app.edits.undo_len(), 0);
    app.timeline.auto_follow = false;
    drag_copy(&mut app, (0, 0.5), (0, 4.5), false);
    assert_eq!(app.project.tracks[0].clips.len(), 2);
    assert_eq!(
        app.project.tracks[0].volume_automation,
        before.tracks[0].volume_automation
    );
}

#[test]
fn punch_ruler_preview_cancel_resize_and_undo_leave_loop_and_playhead_alone() {
    let mut app = crate::DawApp::new();
    app.project = Project::demo_4bar();
    app.timeline.fit_starter = false;
    app.timeline.pixels_per_beat = 60.;
    app.timeline.snap = GridDivision::Beat;
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let mut frame = eframe::Frame::_new_kittest();
    let mut draw = |app: &mut crate::DawApp, events| {
        let mut output = ctx.run_ui(
            egui::RawInput {
                events,
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1340., 900.),
                )),
                ..Default::default()
            },
            |ui| eframe::App::ui(app, ui, &mut frame),
        );
        output.textures_delta.clear();
    };
    draw(&mut app, vec![]);
    draw(&mut app, vec![]);
    let (bounds, origin, h_offset) = app.timeline.zoom_anchor.unwrap();
    let px = app.timeline.pixels_per_beat;
    let at = |beat: f32, y: f32| egui::pos2(origin - h_offset + px * beat + 1., bounds.top() + y);
    let start = at(1., 9.);
    let end = at(3., 9.);
    let handle = at(3., 13.);
    let moved = at(5., 13.);
    let range = app.project.transport.loop_region;
    let playhead = app.transport.playhead_tick;
    let project_before = app.project.transport.punch_region;
    let history = app.edits.undo_len();
    let chord = egui::Modifiers::COMMAND | egui::Modifiers::SHIFT;
    let press = |pos, pressed, modifiers| egui::Event::PointerButton {
        pos,
        pressed,
        button: egui::PointerButton::Primary,
        modifiers,
    };
    let escape = egui::Event::Key {
        key: egui::Key::Escape,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    for cancelled in [true, false] {
        draw(
            &mut app,
            vec![
                egui::Event::ModifiersChanged(chord),
                egui::Event::PointerMoved(start),
            ],
        );
        draw(&mut app, vec![press(start, true, chord)]);
        draw(&mut app, vec![egui::Event::PointerMoved(end)]);
        assert_eq!(app.project.transport.punch_region, project_before);
        if cancelled {
            draw(
                &mut app,
                vec![
                    egui::Event::ModifiersChanged(egui::Modifiers::NONE),
                    escape.clone(),
                ],
            );
        }
        draw(
            &mut app,
            vec![
                egui::Event::ModifiersChanged(egui::Modifiers::NONE),
                press(end, false, egui::Modifiers::NONE),
            ],
        );
        if cancelled {
            assert_eq!(app.project.transport.punch_region, project_before);
            assert_eq!(app.edits.undo_len(), history);
        }
    }
    let ppq = u64::from(daw_core::PPQ);
    assert_eq!(
        app.project.transport.punch_region,
        crate::punch::both(ppq, 3 * ppq)
    );
    assert_eq!(app.edits.undo_len(), history + 1);
    draw(&mut app, vec![egui::Event::PointerMoved(handle)]);
    draw(&mut app, vec![press(handle, true, egui::Modifiers::NONE)]);
    draw(&mut app, vec![egui::Event::PointerMoved(moved)]);
    draw(&mut app, vec![press(moved, false, egui::Modifiers::NONE)]);
    assert_eq!(
        app.project.transport.punch_region,
        crate::punch::both(ppq, 5 * ppq)
    );
    assert_eq!(app.edits.undo_len(), history + 2);
    app.perform_undo(0.);
    assert_eq!(
        app.project.transport.punch_region,
        crate::punch::both(ppq, 3 * ppq)
    );
    assert_eq!(app.project.transport.loop_region, range);
    assert_eq!(app.transport.playhead_tick, playhead);
    app.perform_redo(0.);
    assert_eq!(
        app.project.transport.punch_region,
        crate::punch::both(ppq, 5 * ppq)
    );
}

#[test]
fn alt_click_splits_the_clip_at_the_mouse() {
    let ctx = egui::Context::default();
    let mut view = TimelineView::default();
    let mut project = crate::empty_project();
    let t1 = project.tracks[0].id;
    let clip = project.add_clip(t1, "A", 0, 1_920).unwrap();
    let mut selected_track = Some(t1);
    let mut selected_clip = None;
    let mut focus = EditorFocus::Timeline;
    let mut frame = |view: &mut TimelineView, project: &mut Project, events| {
        run_timeline_frame(
            &ctx,
            view,
            project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            events,
        )
        .0
    };
    frame(&mut view, &mut project, vec![]);
    let lane = view.last_lane_rects[0].1;
    // Halfway through the two-beat clip, below its name strip.
    let at = egui::pos2(
        lane.left() + 960.0 * view.pixels_per_beat / f32::from(daw_core::PPQ as u16),
        lane.center().y + 8.0,
    );
    let button = |pressed| egui::Event::PointerButton {
        pos: at,
        pressed,
        button: egui::PointerButton::Primary,
        modifiers: egui::Modifiers::ALT,
    };
    frame(&mut view, &mut project, vec![egui::Event::PointerMoved(at)]);
    let out = frame(
        &mut view,
        &mut project,
        vec![
            egui::Event::ModifiersChanged(egui::Modifiers::ALT),
            button(true),
            button(false),
        ],
    );
    let mut spans: Vec<_> = project.tracks[0]
        .clips
        .iter()
        .map(|c| (c.start_tick, c.length_ticks))
        .collect();
    spans.sort_unstable();
    assert_eq!(spans, vec![(0, 960), (960, 960)], "{:?}", out.status);
    assert!(out.discrete_edited || out.sequence_dirty);
    assert!(
        project.clip(t1, clip).is_some(),
        "the left piece keeps its id"
    );
}

#[test]
fn dragging_a_header_edge_resizes_only_that_track_and_lanes_follow() {
    let ctx = egui::Context::default();
    let mut view = TimelineView::default();
    let mut project = crate::empty_project();
    let t1 = project.tracks[0].id;
    let t2 = project.add_track("Bass").unwrap();
    let mut selected_track = Some(t1);
    let mut selected_clip = None;
    let mut focus = EditorFocus::Timeline;
    let mut frame = |view: &mut TimelineView, project: &mut Project, events| {
        run_timeline_frame(
            &ctx,
            view,
            project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            events,
        )
        .0
    };
    frame(&mut view, &mut project, vec![]);
    let default_h = view.row_height();
    let header = view.last_track_header_rects[0].1;
    let edge = egui::pos2(header.center().x, header.bottom() - 2.0);
    let below = edge + egui::vec2(0.0, 30.0);
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        pressed,
        button: egui::PointerButton::Primary,
        modifiers: egui::Modifiers::NONE,
    };
    frame(
        &mut view,
        &mut project,
        vec![egui::Event::PointerMoved(edge)],
    );
    frame(&mut view, &mut project, vec![button(edge, true)]);
    frame(
        &mut view,
        &mut project,
        vec![egui::Event::PointerMoved(edge + egui::vec2(0.0, 12.0))],
    );
    let out = frame(
        &mut view,
        &mut project,
        vec![egui::Event::PointerMoved(below)],
    );
    assert!(out.gesture_active, "a resize in progress is one gesture");
    let out = frame(&mut view, &mut project, vec![button(below, false)]);
    assert!(out.discrete_edited, "release commits one undo step");
    assert_eq!(
        project.track(t1).unwrap().lane_height,
        Some(default_h + 30.0)
    );
    assert_eq!(project.track(t2).unwrap().lane_height, None);

    frame(&mut view, &mut project, vec![]);
    for ((header_track, header), (lane_track, lane)) in view
        .last_track_header_rects
        .iter()
        .zip(&view.last_lane_rects)
    {
        assert_eq!(header_track, lane_track);
        assert!((header.top() - lane.top()).abs() < 0.5);
        assert!((header.height() - lane.height()).abs() < 0.5);
    }
    assert!((view.last_lane_rects[0].1.height() - (default_h + 30.0)).abs() < 0.5);

    // Double-clicking the edge returns the track to the default size.
    let header = view.last_track_header_rects[0].1;
    let edge = egui::pos2(header.center().x, header.bottom() - 2.0);
    frame(
        &mut view,
        &mut project,
        vec![egui::Event::PointerMoved(edge)],
    );
    frame(
        &mut view,
        &mut project,
        vec![button(edge, true), button(edge, false)],
    );
    let out = frame(
        &mut view,
        &mut project,
        vec![button(edge, true), button(edge, false)],
    );
    assert!(out.discrete_edited);
    assert_eq!(project.track(t1).unwrap().lane_height, None);
}

#[test]
fn range_tool_clears_a_span_across_two_tracks_in_one_edit() {
    let ctx = egui::Context::default();
    let mut view = TimelineView::default();
    let mut project = crate::empty_project();
    let t1 = project.tracks[0].id;
    let t2 = project.add_track("Bass").unwrap();
    let t3 = project.add_track("Keys").unwrap();
    let beat = u64::from(daw_core::PPQ);
    for track in [t1, t2, t3] {
        project.add_clip(track, "A", 0, beat * 8).unwrap();
    }
    view.set_edit_mode(EditMode::Range);
    let mut selected_track = Some(t1);
    let mut selected_clip = None;
    let mut focus = EditorFocus::Timeline;
    let mut frame = |view: &mut TimelineView, project: &mut Project, events| {
        run_timeline_frame(
            &ctx,
            view,
            project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            events,
        )
        .0
    };
    frame(&mut view, &mut project, vec![]);
    let lanes = view.last_lane_rects.clone();
    let x = |tick: u64| lanes[0].1.left() + tick as f32 * view.pixels_per_beat / beat as f32;
    let from = egui::pos2(x(beat * 2), lanes[0].1.center().y + 8.0);
    let to = egui::pos2(x(beat * 6), lanes[1].1.center().y + 8.0);
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        pressed,
        button: egui::PointerButton::Primary,
        modifiers: egui::Modifiers::NONE,
    };
    for events in [
        vec![egui::Event::PointerMoved(from)],
        vec![button(from, true)],
        vec![egui::Event::PointerMoved(from + egui::vec2(10.0, 0.0))],
        vec![egui::Event::PointerMoved(to)],
        vec![button(to, false)],
    ] {
        frame(&mut view, &mut project, events);
    }
    assert_eq!(
        view.active_range(),
        Some(&TimeRange {
            start: beat * 2,
            end: beat * 6,
            tracks: vec![t1, t2],
        }),
        "the drag spans the two lanes it crossed, snapped to beats"
    );
    // Dragging over clips selected time, not clips: nothing moved.
    assert_eq!(project.track(t1).unwrap().clips[0].start_tick, 0);

    let out = frame(
        &mut view,
        &mut project,
        vec![egui::Event::Key {
            key: egui::Key::Delete,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }],
    );
    assert!(
        out.discrete_edited && out.sequence_dirty,
        "{:?}",
        out.status
    );
    let spans = |project: &Project, track| {
        let mut spans: Vec<_> = project
            .track(track)
            .unwrap()
            .clips
            .iter()
            .map(|c| (c.start_tick, c.start_tick + c.length_ticks))
            .collect();
        spans.sort_unstable();
        spans
    };
    for track in [t1, t2] {
        assert_eq!(
            spans(&project, track),
            vec![(0, beat * 2), (beat * 6, beat * 8)]
        );
    }
    assert_eq!(
        spans(&project, t3),
        vec![(0, beat * 8)],
        "tracks outside the range stay"
    );
}

#[test]
fn range_copy_keeps_the_gap_before_the_first_clip() {
    let mut project = crate::empty_project();
    let t1 = project.tracks[0].id;
    let t2 = project.add_track("Bass").unwrap();
    let beat = u64::from(daw_core::PPQ);
    project.add_clip(t2, "B", beat * 3, beat * 2).unwrap();
    let range = TimeRange {
        start: beat * 2,
        end: beat * 6,
        tracks: vec![t1, t2],
    };
    let Some(ClipboardItem::Clips(clips)) = range::range_clipboard(&project, &range) else {
        panic!("the range holds a clip");
    };
    assert_eq!(clips.len(), 1);
    assert_eq!(
        clips[0].track_offset, 1,
        "offset from the range's top track"
    );
    assert_eq!(clips[0].start_offset, beat, "offset from the range start");
    // Copying never changes the project.
    assert_eq!(project.track(t2).unwrap().clips[0].start_tick, beat * 3);
}

#[test]
fn a_range_on_a_linked_take_covers_its_partner_and_cut_keeps_both() {
    let ctx = egui::Context::default();
    let mut view = TimelineView::default();
    let mut project = crate::empty_project();
    let t1 = project.tracks[0].id;
    let t2 = project.add_track("Room").unwrap();
    let t3 = project.add_track("Keys").unwrap();
    let beat = u64::from(daw_core::PPQ);
    for track in [t1, t2, t3] {
        project.add_clip(track, "A", 0, beat * 8).unwrap();
    }
    for track in [t1, t2] {
        project.track_mut(track).unwrap().edit_group = 1;
    }
    view.set_edit_mode(EditMode::Range);
    let mut selected_track = Some(t2);
    let mut selected_clip = None;
    let mut focus = EditorFocus::Timeline;
    let mut frame = |view: &mut TimelineView, project: &mut Project, events| {
        run_timeline_frame(
            &ctx,
            view,
            project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            events,
        )
        .0
    };
    frame(&mut view, &mut project, vec![]);
    let lanes = view.last_lane_rects.clone();
    let lane = lanes.iter().find(|l| l.0 == t2).unwrap().1;
    let x = |tick: u64| lane.left() + tick as f32 * view.pixels_per_beat / beat as f32;
    // Drag only over the lower microphone's lane.
    let from = egui::pos2(x(beat * 2), lane.center().y + 8.0);
    let to = egui::pos2(x(beat * 6), lane.center().y + 8.0);
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        pressed,
        button: egui::PointerButton::Primary,
        modifiers: egui::Modifiers::NONE,
    };
    for events in [
        vec![egui::Event::PointerMoved(from)],
        vec![button(from, true)],
        vec![egui::Event::PointerMoved(from + egui::vec2(10.0, 0.0))],
        vec![egui::Event::PointerMoved(to)],
        vec![button(to, false)],
    ] {
        frame(&mut view, &mut project, events);
    }
    assert_eq!(
        view.active_range().map(|r| r.tracks.clone()),
        Some(vec![t1, t2]),
        "the range shows the linked partner it will act on"
    );

    let out = frame(&mut view, &mut project, vec![egui::Event::Cut]);
    assert!(out.discrete_edited, "{:?}", out.status);
    let Some(ClipboardItem::Clips(clips)) = crate::clipboard::in_app(&ctx) else {
        panic!("the cut reached the clipboard");
    };
    let mut rows: Vec<_> = clips
        .iter()
        .map(|c| (c.track_offset, c.start_offset))
        .collect();
    rows.sort_unstable();
    assert_eq!(rows, vec![(0, 0), (1, 0)], "both linked pieces were copied");
    for track in [t1, t2] {
        let mut spans: Vec<_> = project
            .track(track)
            .unwrap()
            .clips
            .iter()
            .map(|c| (c.start_tick, c.start_tick + c.length_ticks))
            .collect();
        spans.sort_unstable();
        assert_eq!(spans, vec![(0, beat * 2), (beat * 6, beat * 8)]);
    }
    assert_eq!(project.track(t3).unwrap().clips[0].length_ticks, beat * 8);
}

#[test]
fn arrangement_duplicate_preserves_existing_destination_automation() {
    let ctx = egui::Context::default();
    let mut view = TimelineView::default();
    let mut p = crate::empty_project();
    let t = p.tracks[0].id;
    let c = p.add_clip(t, "verse", 0, 3840).unwrap();
    p.add_note(t, c, 60, 96, 0, 480).unwrap();
    let lane = &mut p.tracks[0].volume_automation;
    lane.enabled = true;
    lane.insert_point(480, 0.2);
    lane.insert_point(4320, 1.3);
    let (mut track, mut clip, mut focus) =
        (Some(t), Some(SelectedClip::Midi(c)), EditorFocus::Timeline);
    run_timeline_frame(
        &ctx,
        &mut view,
        &mut p,
        &mut track,
        &mut clip,
        &mut focus,
        vec![],
    );
    let (out, _) = run_timeline_frame(
        &ctx,
        &mut view,
        &mut p,
        &mut track,
        &mut clip,
        &mut focus,
        vec![egui::Event::Key {
            key: egui::Key::D,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND,
        }],
    );
    let v = p.tracks[0]
        .volume_automation
        .points
        .iter()
        .map(|x| (x.tick, x.value))
        .collect::<Vec<_>>();
    assert_eq!(p.tracks[0].clips.len(), 1);
    assert!(out.status.unwrap().contains("overwrite automation"));
    assert_eq!(
        v,
        [(480, 0.2), (4320, 1.3)],
        "duplicating a clip should not silently overwrite an existing volume envelope at the destination"
    );
}

#[test]
fn trimming_a_clip_shorter_than_the_grid_never_makes_it_longer() {
    // One beat long, with a one-bar grid: the edges can only move inwards.
    let trim = |start_edge: bool, to_tick: f32, modifiers: egui::Modifiers| {
        let ctx = egui::Context::default();
        let mut view = TimelineView {
            snap: GridDivision::Bar,
            ..Default::default()
        };
        let mut project = crate::empty_project();
        let track = project.tracks[0].id;
        let clip = project.add_clip(track, "Hit", 3_840, 960).unwrap();
        let mut selected_track = Some(track);
        let mut selected_clip = None;
        let mut focus = EditorFocus::Timeline;
        let mut frame = |view: &mut TimelineView, project: &mut Project, events| {
            run_timeline_frame(
                &ctx,
                view,
                project,
                &mut selected_track,
                &mut selected_clip,
                &mut focus,
                events,
            );
        };
        frame(&mut view, &mut project, vec![]);
        let lane = view.last_lane_rects[0].1;
        let px = view.pixels_per_beat / 960.;
        let at = |tick: f32| egui::pos2(lane.left() + tick * px, lane.bottom() - 6.);
        let grab = if start_edge {
            at(3_840.) + egui::vec2(2., 0.)
        } else {
            at(4_800.) - egui::vec2(2., 0.)
        };
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers,
        };
        let to = at(to_tick);
        for events in [
            vec![egui::Event::PointerMoved(grab)],
            vec![button(grab, true)],
            vec![
                egui::Event::ModifiersChanged(modifiers),
                egui::Event::PointerMoved(grab.lerp(to, 0.5)),
            ],
            vec![egui::Event::PointerMoved(to)],
            vec![button(to, false)],
        ] {
            frame(&mut view, &mut project, events);
        }
        let clip = project.clip(track, clip).unwrap();
        (clip.start_tick, clip.length_ticks)
    };
    let none = egui::Modifiers::NONE;
    assert_eq!(trim(false, 4_320., none), (3_840, 960), "right edge");
    assert_eq!(trim(false, 7_600., none), (3_840, 3_840), "outwards snaps");
    assert_eq!(trim(true, 4_320., none), (3_840, 960), "left edge");
    // Alt ignores the grid, so a short clip can still be trimmed.
    let (start, length) = trim(false, 4_320., egui::Modifiers::ALT);
    assert_eq!(start, 3_840);
    assert!((440..=520).contains(&length), "{length}");
    let (start, length) = trim(true, 4_320., egui::Modifiers::ALT);
    assert_eq!(start + length, 4_800);
    assert!((440..=520).contains(&length), "{length}");
}
