//! Only link clips with matching timeline bounds. Never guess when stacked
//! clips overlap or a member is frozen. The caller commits one frame edit.
use super::*;

pub(crate) fn members(p: &Project, track: u64, id: u64) -> Option<Vec<(u64, u64)>> {
    p.linked_audio_members(track, id)
}

pub(super) fn link_selection(p: &Project, group: &mut Vec<ClipRef>) -> bool {
    let original_len = group.len();
    for i in 0..original_len {
        let (t, c) = group[i];
        if let SelectedClip::Audio(id) = c {
            let Some(linked) = members(p, t, id) else {
                // Never expose a partially expanded group, even to a caller
                // that uses the selection only to draw a preview.
                group.truncate(original_len);
                return false;
            };
            for (t, id) in linked {
                let item = (t, SelectedClip::Audio(id));
                if !group.contains(&item) {
                    group.push(item);
                }
            }
        }
    }
    true
}

pub(super) fn has_linked_audio(project: &Project, group: &[ClipRef]) -> bool {
    group.iter().any(|(track, c)| {
        matches!(c, SelectedClip::Audio(_))
            && project.track(*track).is_some_and(|t| t.edit_group != 0)
    })
}

pub(crate) const LINK_WARNING: &str = "Linked audio needs one matching, unfrozen clip and take on every track. Check Edit group in the inspector.";

pub(super) fn swipe_ready(
    p: &Project,
    track: u64,
    clips: &[(u64, usize, usize)],
    index: usize,
    start: u64,
    end: u64,
) -> bool {
    if p.track(track).is_none_or(|t| t.edit_group == 0) {
        return true;
    }
    clips.iter().all(|&(id, active, _)| {
        if p.audio_clip(track, id)
            .is_none_or(|c| c.start_tick >= end || c.end_tick() <= start)
        {
            return true;
        }
        members(p, track, id).is_some_and(|group| {
            group.iter().all(|&(t, c)| {
                p.audio_clip(t, c)
                    .is_some_and(|c| c.takes.len() > index && c.active_take == active)
            })
        })
    })
}

pub(super) fn linked_take(
    p: &mut Project,
    t: u64,
    id: u64,
    index: usize,
    range: Option<(u64, u64)>,
    out: &mut TimelineOutput,
) -> bool {
    let Some(ids) = members(p, t, id).filter(|ids| {
        ids.iter().all(|&(track, clip)| {
            p.audio_clip(track, clip)
                .is_some_and(|c| index < c.takes.len())
        })
    }) else {
        out.status = Some(LINK_WARNING.into());
        return false;
    };
    let mut changed = false;
    for (track, clip) in ids {
        changed |= match range {
            Some((a, b)) => p.comp_audio_take_range(track, clip, index, a, b),
            None => p.set_audio_clip_take(track, clip, index),
        };
    }
    changed
}

pub(super) fn linked_trim(
    p: &mut Project,
    t: u64,
    id: u64,
    left: bool,
    start: u64,
    length: u64,
    out: &mut TimelineOutput,
) -> bool {
    use daw_core::model::LinkedAudioEdit;
    if p.audio_clip(t, id).is_some_and(|c| {
        if left {
            c.start_tick == start
        } else {
            c.length_ticks == length
        }
    }) {
        return false;
    }
    let edit = if left {
        LinkedAudioEdit::TrimStart { at: start }
    } else {
        LinkedAudioEdit::Resize { length }
    };
    match p.edit_linked_audio(t, id, edit) {
        Ok(_) => true,
        Err(error) => {
            out.status = Some(error.into());
            false
        }
    }
}

/// Splits `c` at `tick`, with its linked takes. Returns the grabbed clip's
/// right-hand piece and every right-hand piece (that one first).
pub(super) fn linked_split(
    p: &mut Project,
    t: u64,
    c: SelectedClip,
    tick: u64,
    out: &mut TimelineOutput,
) -> Option<(SelectedClip, Vec<ClipRef>)> {
    let SelectedClip::Audio(id) = c else {
        let right = c.split(p, t, tick)?;
        return Some((right, vec![(t, right)]));
    };
    let rows =
        match p.edit_linked_audio(t, id, daw_core::model::LinkedAudioEdit::Split { at: tick }) {
            Ok(rows) => rows,
            Err(error) => {
                out.status = Some(error.into());
                return None;
            }
        };
    let mut pieces = Vec::new();
    for (track, ids) in rows {
        for id in ids {
            if p.audio_clip(track, id)
                .is_some_and(|c| c.start_tick >= tick)
            {
                pieces.push((track, SelectedClip::Audio(id)));
            }
        }
    }
    Some((pieces.first()?.1, pieces))
}

/// Drags one fade of every clip in `ids` to `wanted` ticks, or as far as each
/// clip's length and opposite fade leave room. Returns the length they all
/// got, and whether anything changed.
pub(crate) fn fade_linked(
    p: &mut Project,
    ids: &[(u64, u64)],
    fade_out: bool,
    wanted: u64,
) -> (u64, bool) {
    let amount = ids
        .iter()
        .filter_map(|&(t, id)| p.audio_clip(t, id))
        .fold(wanted, |n, c| {
            let opposite = if fade_out {
                c.fade_in_ticks.saturating_sub(c.fade_in_offset_ticks)
            } else {
                c.fade_out_ticks.saturating_sub(c.fade_out_offset_ticks)
            };
            n.min(c.length_ticks.saturating_sub(opposite))
        });
    let mut changed = false;
    for &(t, id) in ids {
        let Some(c) = p.audio_clip_mut(t, id) else {
            continue;
        };
        let (value, off, sliced) = if fade_out {
            (
                &mut c.fade_out_ticks,
                &mut c.fade_out_offset_ticks,
                &mut c.fade_out_sliced,
            )
        } else {
            (
                &mut c.fade_in_ticks,
                &mut c.fade_in_offset_ticks,
                &mut c.fade_in_sliced,
            )
        };
        changed |= *value != amount || *off != 0 || *sliced;
        *value = amount;
        *off = 0;
        *sliced = false;
    }
    (amount, changed)
}

/// The clips a slip of `clip` moves, as they are now: its linked takes, or
/// only itself with `false` when the group no longer lines up.
pub(crate) fn slip_members(p: &Project, track: u64, clip: u64) -> (Vec<SlipMember>, bool) {
    let linked = members(p, track, clip);
    let aligned = linked.is_some();
    let ids = linked.unwrap_or_else(|| vec![(track, clip)]);
    let members = ids
        .into_iter()
        .filter_map(|(track_id, clip_id)| {
            let ac = p.audio_clip(track_id, clip_id)?;
            Some(SlipMember {
                track_id,
                clip_id,
                start_offset_secs: ac.offset_secs,
                warp_markers: ac.warp_markers.clone(),
            })
        })
        .collect();
    (members, aligned)
}

/// Slips every clip in `members` by `wanted` seconds of source (positive
/// moves the audio later), each from its drag-start offset. The shift is
/// clamped to the largest one every member's source allows, so linked takes
/// never drift apart. Returns whether any offset changed, or `None` while a
/// member is missing or its audio is not decoded yet.
pub(crate) fn slip_linked(
    p: &mut Project,
    members: &[SlipMember],
    wanted: f64,
    tempo: &daw_core::TempoMap,
    audio_cache: &AudioBufferCache,
) -> Option<bool> {
    if members.is_empty() {
        return None;
    }
    let (mut lowest, mut highest) = (f64::NEG_INFINITY, f64::INFINITY);
    for member in members {
        let ac = p.audio_clip(member.track_id, member.clip_id)?;
        let buf = audio_cache.get_cached(Path::new(&ac.file_path))?;
        let max_offset = (buf.duration_secs() - ac.source_duration_secs(tempo)).max(0.0);
        // The new offset is `start - delta`, within `0..=max_offset`.
        lowest = lowest.max(member.start_offset_secs - max_offset);
        highest = highest.min(member.start_offset_secs);
    }
    let delta = if lowest <= highest {
        wanted.clamp(lowest, highest)
    } else {
        0.0
    };
    let mut changed = false;
    for member in members {
        let Some(ac) = p.audio_clip_mut(member.track_id, member.clip_id) else {
            continue;
        };
        let offset = (member.start_offset_secs - delta).max(0.0);
        if (ac.offset_secs - offset).abs() > f64::EPSILON {
            ac.offset_secs = offset;
            ac.warp_markers = daw_core::shifted_warp_markers(
                &member.warp_markers,
                offset - member.start_offset_secs,
            );
            changed = true;
        }
    }
    Some(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn linked_comp_trim_and_split_stay_aligned_and_refuse_mismatches() {
        let mut p = Project::demo_4bar();
        let tracks = [p.tracks[0].id, p.add_track("Room").unwrap()];
        let ids = tracks.map(|t| {
            p.track_mut(t).unwrap().edit_group = 1;
            let id = p
                .add_audio_clip(t, "drums", format!("{t}.wav"), 0, 3840)
                .unwrap();
            p.audio_clip_mut(t, id).unwrap().takes = (0..2)
                .map(|n| daw_core::AudioTake {
                    recording_gaps: Vec::new(),
                    recording_errors: 0,
                    name: format!("{n}"),
                    file_path: format!("{t}.wav"),
                    offset_secs: 2. * n as f64,
                })
                .collect();
            id
        });
        let mut out = TimelineOutput::default();
        let mut mismatch = p.clone();
        mismatch
            .audio_clip_mut(tracks[1], ids[1])
            .unwrap()
            .takes
            .pop();
        let before = mismatch.clone();
        assert!(!linked_take(
            &mut mismatch,
            tracks[0],
            ids[0],
            1,
            Some((960, 1920)),
            &mut out
        ));
        assert_eq!(before, mismatch);
        assert!(linked_take(
            &mut p,
            tracks[0],
            ids[0],
            1,
            Some((960, 1920)),
            &mut out
        ));
        let shape = |p: &Project, t| {
            p.track(t)
                .unwrap()
                .audio_clips
                .iter()
                .map(|c| (c.start_tick, c.length_ticks, c.active_take, c.offset_secs))
                .collect::<Vec<_>>()
        };
        assert_eq!(shape(&p, tracks[0]), shape(&p, tracks[1]));
        assert_eq!(shape(&p, tracks[0])[1].2, 1);
        assert!(linked_trim(
            &mut p, tracks[0], ids[0], true, 120, 840, &mut out
        ));
        linked_split(
            &mut p,
            tracks[0],
            SelectedClip::Audio(ids[0]),
            480,
            &mut out,
        )
        .unwrap();
        assert_eq!(shape(&p, tracks[0]), shape(&p, tracks[1]));
        assert_eq!(p.tracks[0].audio_clips.len(), 4);
    }

    /// Two tracks in Edit group 1, each holding one aligned audio clip.
    fn linked_pair() -> (Project, [u64; 2], [u64; 2]) {
        let mut p = Project::demo_4bar();
        let tracks = [p.tracks[0].id, p.add_track("Room").unwrap()];
        let ids = tracks.map(|t| {
            p.track_mut(t).unwrap().edit_group = 1;
            p.add_audio_clip(t, "drums", format!("{t}.wav"), 960, 3_840)
                .unwrap()
        });
        (p, tracks, ids)
    }

    fn run_action(
        view: &mut TimelineView,
        p: &mut Project,
        action: ClipAction,
        track: u64,
        clip: SelectedClip,
        playhead: u64,
    ) -> TimelineOutput {
        let ctx = egui::Context::default();
        let mut out = TimelineOutput::default();
        let (mut selected_track, mut selected_clip) = (Some(track), Some(clip));
        let mut action = Some(action);
        let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
            let Some(action) = action.take() else {
                return;
            };
            view.apply_clip_action(
                ui,
                p,
                action,
                &mut selected_track,
                &mut selected_clip,
                playhead,
                &mut out,
            );
        });
        frame.textures_delta.clear();
        out
    }

    fn audio_spans(p: &Project, t: u64) -> Vec<(u64, u64)> {
        p.track(t)
            .unwrap()
            .audio_clips
            .iter()
            .map(|c| (c.start_tick, c.length_ticks))
            .collect()
    }

    #[test]
    fn delete_cut_and_duplicate_reach_every_linked_take() {
        for (name, action) in [("Delete", ClipAction::Delete), ("Cut", ClipAction::Cut)] {
            let (mut p, tracks, ids) = linked_pair();
            let mut view = TimelineView::default();
            let clip = SelectedClip::Audio(ids[0]);
            view.selection = vec![(tracks[0], clip)];
            run_action(&mut view, &mut p, action, tracks[0], clip, 0);
            for t in tracks {
                assert!(audio_spans(&p, t).is_empty(), "{name} left a take on {t}");
            }
        }

        let (mut p, tracks, ids) = linked_pair();
        let mut view = TimelineView::default();
        let clip = SelectedClip::Audio(ids[0]);
        view.selection = vec![(tracks[0], clip)];
        run_action(&mut view, &mut p, ClipAction::Duplicate, tracks[0], clip, 0);
        assert_eq!(audio_spans(&p, tracks[0]), audio_spans(&p, tracks[1]));
        assert_eq!(audio_spans(&p, tracks[1]).len(), 2);
    }

    #[test]
    fn duplicate_refuses_stacked_or_differently_retimed_microphones_atomically() {
        for collision in [true, false] {
            let (mut p, tracks, ids) = linked_pair();
            if collision {
                for t in tracks {
                    p.add_audio_clip(t, "Next", "next.wav", 4800, 3840).unwrap();
                }
            } else {
                p.tempo_points.push(daw_core::TempoPoint {
                    tick: 4800,
                    bpm: 60.,
                });
                p.audio_clip_mut(tracks[0], ids[0]).unwrap().follow_tempo = true;
            }
            p.tracks[0].volume_automation.insert_point(1200, 0.5);
            let before = p.clone();
            let mut view = TimelineView::default();
            let clip = SelectedClip::Audio(ids[1]);
            view.selection = vec![(tracks[1], clip)];
            view.auto_follow = true;
            let out = run_action(&mut view, &mut p, ClipAction::Duplicate, tracks[1], clip, 0);
            assert!(out.status.unwrap().contains("linked recording"));
            assert_eq!(p, before);
            assert_eq!(view.selection, vec![(tracks[1], clip)]);
            assert_eq!(p.linked_audio_members(tracks[0], ids[0]).unwrap().len(), 2);
        }
    }

    #[test]
    fn split_selects_every_right_piece_so_delete_keeps_takes_aligned() {
        let (mut p, tracks, ids) = linked_pair();
        let mut view = TimelineView::default();
        let clip = SelectedClip::Audio(ids[0]);
        view.selection = vec![(tracks[0], clip)];
        run_action(&mut view, &mut p, ClipAction::Split, tracks[0], clip, 1_920);
        assert_eq!(view.selection.len(), 2, "both right pieces are selected");
        let right = view.selection[0].1;
        run_action(&mut view, &mut p, ClipAction::Delete, tracks[0], right, 0);
        assert_eq!(audio_spans(&p, tracks[0]), vec![(960, 960)]);
        assert_eq!(audio_spans(&p, tracks[0]), audio_spans(&p, tracks[1]));
    }

    #[test]
    fn alt_arrow_nudges_linked_takes_together() {
        let (mut p, tracks, ids) = linked_pair();
        let lane = &mut p.track_mut(tracks[0]).unwrap().volume_automation;
        lane.enabled = true;
        lane.insert_point(960, 0.25);
        let mut view = TimelineView::default();
        let clip = SelectedClip::Audio(ids[0]);
        view.selection = vec![(tracks[0], clip)];
        let (mut selected_track, mut selected_clip) = (Some(tracks[0]), Some(clip));
        let mut out = TimelineOutput::default();
        let meter = p.signature_map();
        let ctx = egui::Context::default();
        let press = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::ALT,
        };
        let mut frame = ctx.run_ui(
            egui::RawInput {
                events: vec![
                    egui::Event::ModifiersChanged(egui::Modifiers::ALT),
                    press(egui::Key::ArrowRight),
                ],
                focused: true,
                ..Default::default()
            },
            |ui| {
                view.navigate_clips(
                    ui,
                    &mut p,
                    &mut selected_track,
                    &mut selected_clip,
                    0,
                    &meter,
                    &mut out,
                );
            },
        );
        frame.textures_delta.clear();
        let moved = audio_spans(&p, tracks[0]);
        assert!(out.audio_clips_dirty && out.sequence_dirty);
        let automation = p.compile_sequence().automation;
        let track = automation.iter().find(|a| a.track_id == tracks[0]).unwrap();
        assert_eq!(track.volume[0].tick, moved[0].0);
        assert_ne!(moved, vec![(960, 3_840)], "the clip moved");
        assert_eq!(
            moved,
            audio_spans(&p, tracks[1]),
            "its linked take moved too"
        );
    }

    #[test]
    fn slip_moves_linked_takes_by_the_same_shift_and_stops_at_the_shortest_source() {
        let (mut p, tracks, ids) = linked_pair();
        let mut cache = AudioBufferCache::default();
        let tempo = p.tempo_map();
        // 3840 ticks at 120 BPM is 2 s: the first source has 4 s, the
        // second only 3 s, so offsets can grow by 2 s and 1 s.
        for (t, secs) in [(tracks[0], 4), (tracks[1], 3)] {
            let frames = 1_000 * secs;
            cache.insert(
                format!("{t}.wav"),
                std::sync::Arc::new(daw_core::DecodedAudio::from_channels(
                    1_000,
                    vec![0.0; frames],
                    vec![0.0; frames],
                    Vec::new(),
                )),
            );
        }
        p.audio_clip_mut(tracks[0], ids[0]).unwrap().offset_secs = 1.0;
        p.audio_clip_mut(tracks[1], ids[1]).unwrap().offset_secs = 0.5;
        let members: Vec<SlipMember> = tracks
            .iter()
            .zip(ids)
            .map(|(&track_id, clip_id)| SlipMember {
                track_id,
                clip_id,
                start_offset_secs: p.audio_clip(track_id, clip_id).unwrap().offset_secs,
                warp_markers: Vec::new(),
            })
            .collect();
        let offsets = |p: &Project| {
            tracks
                .iter()
                .zip(ids)
                .map(|(&t, c)| p.audio_clip(t, c).unwrap().offset_secs)
                .collect::<Vec<_>>()
        };

        // Earlier audio: both offsets drop by the same 0.25 s.
        assert_eq!(
            slip_linked(&mut p, &members, 0.25, &tempo, &cache),
            Some(true)
        );
        assert_eq!(offsets(&p), vec![0.75, 0.25]);
        // Later audio: the second take has only 0.5 s of room, so both stop there.
        assert_eq!(
            slip_linked(&mut p, &members, -5.0, &tempo, &cache),
            Some(true)
        );
        assert_eq!(offsets(&p), vec![1.5, 1.0]);
        // Before the start of the second take's source: both stop at 0.5 s earlier.
        assert_eq!(
            slip_linked(&mut p, &members, 5.0, &tempo, &cache),
            Some(true)
        );
        assert_eq!(offsets(&p), vec![0.5, 0.0]);
    }
    #[test]
    fn off_cycle_split_selects_all_linked_remainders() {
        let (mut p, tracks, ids) = linked_pair();
        for (&t, id) in tracks.iter().zip(ids) {
            let clip = p.audio_clip_mut(t, id).unwrap();
            clip.looped = true;
            clip.loop_length_ticks = Some(960);
            clip.source_window_secs = Some(0.5);
        }
        let mut view = TimelineView::default();
        let clip = SelectedClip::Audio(ids[0]);
        view.selection = vec![(tracks[0], clip)];
        run_action(&mut view, &mut p, ClipAction::Split, tracks[0], clip, 1440);
        let right = view.selection[0].1;
        run_action(&mut view, &mut p, ClipAction::Delete, tracks[0], right, 0);
        assert_eq!(audio_spans(&p, tracks[0]), vec![(960, 480)]);
        assert_eq!(audio_spans(&p, tracks[0]), audio_spans(&p, tracks[1]));
    }
    #[test]
    fn refuse_incomplete_linked_edits_in_either_selection_order() {
        for reverse in [false, true] {
            for action in [ClipAction::Delete, ClipAction::Cut, ClipAction::Duplicate] {
                let (mut p, tracks, ids) = linked_pair();
                let lonely = p
                    .add_audio_clip(tracks[0], "later", "later.wav", 5760, 960)
                    .unwrap();
                let mut view = TimelineView::default();
                let clip = SelectedClip::Audio(ids[0]);
                view.selection = vec![(tracks[0], clip), (tracks[0], SelectedClip::Audio(lonely))];
                if reverse {
                    view.selection.reverse();
                }
                let before = p.clone();
                let selection = view.selection.clone();
                let result = run_action(&mut view, &mut p, action, tracks[0], clip, 0);
                assert_eq!(result.status.as_deref(), Some(LINK_WARNING));
                assert!(p == before && selection == view.selection);
                assert!(!result.sequence_dirty && !result.audio_clips_dirty);
            }
        }
    }
    #[test]
    fn vertical_nudge_cannot_reroute_linked_mics() {
        let mut p = crate::empty_project();
        let tracks = [
            p.tracks[0].id,
            p.add_track("Room").unwrap(),
            p.add_track("Vocal").unwrap(),
        ];
        let mut ids = vec![];
        for &t in &tracks[0..2] {
            p.track_mut(t).unwrap().edit_group = 1;
            ids.push(
                p.add_audio_clip(t, "drums", format!("{t}.wav"), 960, 3840)
                    .unwrap(),
            );
        }
        let mut view = TimelineView::default();
        let clip = SelectedClip::Audio(ids[0]);
        view.selection = vec![(tracks[0], clip)];
        let (mut selected_track, mut selected_clip) = (Some(tracks[0]), Some(clip));
        let mut out = TimelineOutput::default();
        let meter = p.signature_map();
        let ctx = egui::Context::default();
        let mut frame = ctx.run_ui(
            egui::RawInput {
                events: vec![
                    egui::Event::ModifiersChanged(egui::Modifiers::ALT),
                    egui::Event::Key {
                        key: egui::Key::ArrowDown,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: egui::Modifiers::ALT,
                    },
                ],
                focused: true,
                ..Default::default()
            },
            |ui| {
                view.navigate_clips(
                    ui,
                    &mut p,
                    &mut selected_track,
                    &mut selected_clip,
                    0,
                    &meter,
                    &mut out,
                )
            },
        );
        frame.textures_delta.clear();
        assert!(out.status.is_some());
        assert_eq!(audio_spans(&p, tracks[0]), vec![(960, 3840)]);
        assert_eq!(audio_spans(&p, tracks[1]), vec![(960, 3840)]);
        assert!(audio_spans(&p, tracks[2]).is_empty());
    }
    #[test]
    fn join_with_different_mutes_cannot_change_audible_notes() {
        for first_muted in [true, false] {
            let mut p = crate::empty_project();
            let t = p.tracks[0].id;
            let a = p.add_clip(t, "A", 0, 960).unwrap();
            let b = p.add_clip(t, "B", 960, 960).unwrap();
            p.add_note(t, a, 60, 100, 0, 240).unwrap();
            p.add_note(t, b, 64, 100, 0, 240).unwrap();
            let mut view = TimelineView::default();
            let muted = SelectedClip::Midi(if first_muted { a } else { b });
            view.selection = vec![(t, muted)];
            run_action(&mut view, &mut p, ClipAction::ToggleMute, t, muted, 0);
            let ons = |p: &Project| {
                p.compile_sequence()
                    .events
                    .into_iter()
                    .filter(|e| e.track_id == t && e.velocity > 0)
                    .map(|e| (e.tick, e.pitch))
                    .collect::<Vec<_>>()
            };
            let before = ons(&p);
            assert!(p.join_clips(t, &[a, b]).is_none());
            view.selection = vec![(t, SelectedClip::Midi(a)), (t, SelectedClip::Midi(b))];
            let out = run_action(
                &mut view,
                &mut p,
                ClipAction::Join,
                t,
                SelectedClip::Midi(a),
                0,
            );
            assert!(out.status.unwrap().contains("mute"));
            assert_eq!(ons(&p), before);
            assert_eq!(view.selection.len(), 2);
        }
    }
}
