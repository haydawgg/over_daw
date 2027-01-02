//! Project-level mixer recall. Use permanent IDs so reordering a track or
//! inserting a return between capture and recall cannot retarget a setting.
use super::*;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MixSnapshot {
    master: f32,
    strips: Vec<Strip>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Strip {
    id: u64,
    level: f32,
    pan: f32,
    muted: bool,
    solo: bool,
    trim: f32,
    width: f32,
    invert: bool,
    sends: Vec<TrackSend>,
}

impl MixSnapshot {
    pub(super) fn sanitize_floats_for_save(&mut self) -> usize {
        use super::sanitize::finite32;
        let mut repaired = usize::from(finite32(&mut self.master, default_master_volume()));
        for strip in &mut self.strips {
            repaired += usize::from(finite32(&mut strip.level, 0.8));
            repaired += usize::from(finite32(&mut strip.pan, 0.0));
            repaired += usize::from(finite32(&mut strip.trim, 0.0));
            repaired += usize::from(finite32(&mut strip.width, 1.0));
            for send in &mut strip.sends {
                repaired += usize::from(finite32(&mut send.level, 0.0));
            }
        }
        repaired
    }
}

impl Project {
    pub fn capture_mix(&mut self, slot: usize) {
        let Some(target) = self.mixes.get_mut(slot) else {
            return;
        };
        *target = Some(MixSnapshot {
            master: self.master_volume,
            strips: self
                .tracks
                .iter()
                .map(|t| Strip {
                    id: t.id,
                    level: t.volume,
                    pan: t.pan,
                    muted: t.muted,
                    solo: t.solo,
                    trim: t.input_trim_db,
                    width: t.stereo_width,
                    invert: t.phase_invert,
                    sends: t.sends.clone(),
                })
                .collect(),
        });
    }

    pub fn recall_mix(&mut self, slot: usize) {
        self.restore_mix(slot);
    }
    pub fn restore_mix(&mut self, slot: usize) -> usize {
        let mut skipped = 0;
        let Some(Some(snapshot)) = self.mixes.get(slot).cloned() else {
            return 1;
        };
        self.master_volume = snapshot.master.clamp(0., 1.5);
        for s in snapshot.strips.iter().take(MAX_TRACKS) {
            let Some(t) = self.tracks.iter_mut().find(|t| t.id == s.id) else {
                continue;
            };
            t.volume = s.level.clamp(0., 1.5);
            t.pan = s.pan.clamp(-1., 1.);
            t.muted = s.muted;
            t.solo = s.solo;
            t.input_trim_db = s.trim.clamp(-24., 24.);
            t.stereo_width = s.width.clamp(0., 2.);
            t.phase_invert = s.invert;
            t.sends.clear();
        }
        // The bus graph may have changed since capture. Apply through the
        // normal routing checks after removing all recalled sends.
        for s in snapshot.strips.iter().take(MAX_TRACKS) {
            // Deleted source strips are already ignored above. Their saved
            // sends cannot affect the surviving mix and must not block recall.
            // A missing destination on a surviving source still counts as a
            // genuinely unavailable route, so the MCP draft remains atomic.
            if self.track(s.id).is_none() {
                continue;
            }
            for send in s.sends.iter().take(MAX_RETURNS) {
                if let Some(track) = self.checked_send_track(s.id, send.return_id, send.level) {
                    track.set_send_with_tap(*send);
                } else {
                    skipped += 1;
                }
            }
        }
        skipped
    }
}

impl Project {
    /// Move [start,end) before another boundary, preserving elapsed musical
    /// time in both ranges. Split on a private draft so a refused split is atomic.
    pub fn move_section(&mut self, start: u64, end: u64, before: u64) -> Result<(), &'static str> {
        if start >= end || (start..=end).contains(&before) {
            return Err("Choose a boundary outside this section");
        }
        let (a, b, c) = if before < start {
            (before, start, end)
        } else {
            (start, end, before)
        };
        let shift = |x: u64| {
            if (a..b).contains(&x) {
                x + (c - b)
            } else if (b..c).contains(&x) {
                x - (b - a)
            } else {
                x
            }
        };
        let mut draft = self.clone();
        let tempo = self.tempo_map();
        let meter = self.signature_map();
        let refused = "This section would expand a loop beyond the project limit";
        self.validate_loop_budgets().map_err(|_| refused)?;
        for track in &self.tracks {
            if track.is_frozen() {
                return Err("Unfreeze tracks before moving song sections");
            }
            for cut in [a, b, c] {
                let row = draft.track(track.id).expect("draft is a clone of self");
                let midi: Vec<_> = row
                    .clips
                    .iter()
                    .filter(|x| {
                        x.start_tick < cut && cut < x.start_tick.saturating_add(x.length_ticks)
                    })
                    .map(|x| x.id)
                    .collect();
                let audio: Vec<_> = row
                    .audio_clips
                    .iter()
                    .filter(|x| x.start_tick < cut && cut < x.end_tick())
                    .map(|x| x.id)
                    .collect();
                for id in midi {
                    draft.split_midi_clip(track.id, id, cut).ok_or(refused)?;
                }
                for id in audio {
                    draft.split_audio_clip(track.id, id, cut).ok_or(refused)?;
                }
            }
            let mut next_id = draft.next_id.max(1);
            let mut allocate = || {
                let id = next_id;
                next_id = next_id.saturating_add(1);
                id
            };
            let row = draft.track_mut(track.id).expect("draft is a clone of self");
            row.change_version_clips(|clips| {
                let cut_up = [a, b, c].into_iter().fold(clips, |clips, cut| {
                    clips
                        .into_iter()
                        .flat_map(|x| {
                            if x.start_tick < cut && cut < x.end_tick() {
                                Self::split_audio_at(&mut allocate, &x, cut, &tempo)
                            } else {
                                vec![x]
                            }
                        })
                        .collect()
                });
                let mut moved: Vec<AudioClip> = cut_up;
                for x in &mut moved {
                    x.start_tick = shift(x.start_tick);
                }
                moved.sort_by_key(|x| x.start_tick);
                moved
            });
            row.change_version_midi(|mut clips| {
                for cut in [a, b, c] {
                    clips = clips
                        .into_iter()
                        .flat_map(|x| {
                            let inside = x.start_tick < cut
                                && cut < x.start_tick.saturating_add(x.length_ticks);
                            let halves = inside.then(|| {
                                Self::split_midi_at(&mut allocate, &x, cut - x.start_tick)
                            });
                            match halves.flatten() {
                                Some((left, right)) => vec![left, right],
                                None => vec![x],
                            }
                        })
                        .collect();
                }
                for x in &mut clips {
                    x.start_tick = shift(x.start_tick);
                }
                clips.sort_by_key(|x| x.start_tick);
                clips
            });
            draft.next_id = next_id;
        }
        let lane = |l: &mut AutomationLane| {
            if l.points.is_empty() {
                return;
            }
            // Guard both sides of the splice against interpolation to a
            // formerly distant breakpoint.
            let edges: Vec<u64> = [a, b, c]
                .into_iter()
                .flat_map(|tick| [tick.checked_sub(1), Some(tick)])
                .flatten()
                .collect();
            l.anchor_at(&edges);
            for p in &mut l.points {
                p.tick = shift(p.tick);
            }
            l.points.sort_by_key(|p| p.tick);
        };
        for t in &mut draft.tracks {
            for x in &mut t.clips {
                x.start_tick = shift(x.start_tick);
            }
            for x in &mut t.audio_clips {
                x.start_tick = shift(x.start_tick);
            }
            t.clips.sort_by_key(|x| x.start_tick);
            t.audio_clips.sort_by_key(|x| x.start_tick);
            lane(&mut t.volume_automation);
            lane(&mut t.pan_automation);
            for send in &mut t.send_automation {
                lane(&mut send.lane);
            }
            for param in &mut t.param_automation {
                lane(&mut param.lane);
            }
        }
        lane(&mut draft.master_volume_automation);
        for param in &mut draft.master_param_automation {
            lane(&mut param.lane);
        }
        for m in &mut draft.markers {
            m.tick = shift(m.tick)
        }
        draft.markers.sort_by_key(|m| m.tick);
        for p in &mut draft.tempo_points {
            p.tick = shift(p.tick);
        }
        for p in &mut draft.signature_points {
            p.tick = shift(p.tick);
        }
        for old in [b, a, c] {
            let tick = shift(old);
            let bpm = tempo.bpm_at_tick(old);
            let signature = meter.at(old);
            draft.tempo_points.retain(|p| p.tick != tick);
            draft.signature_points.retain(|p| p.tick != tick);
            if tick == 0 {
                draft.transport.bpm = bpm;
                draft.transport.time_signature = signature;
            } else {
                draft.tempo_points.push(TempoPoint { tick, bpm });
                draft
                    .signature_points
                    .push(crate::SignaturePoint { tick, signature });
            }
        }
        normalize_tempo_points(&mut draft.tempo_points);
        let mut last = draft.transport.bpm;
        draft.tempo_points.retain(|p| {
            let changed = p.bpm != last;
            last = p.bpm;
            changed
        });
        // A repeated meter can be an authored downbeat (a pickup or a
        // shortened bar). Keep those events, including ones outside the
        // move. Only elide redundant points we manufactured at the seams.
        let mut anchors = [a, b, c]
            .map(|old| {
                (
                    shift(old),
                    self.signature_points.iter().any(|p| p.tick == old),
                    meter.floor(old, GridDivision::Bar) == old,
                )
            })
            .to_vec();
        // If a splice resumes partway through an old bar, its next natural
        // downbeat may no longer line up with the new grid. Restore it. No
        // need to enumerate bars: subsequent ones follow from this anchor.
        for (old, until) in [(a, b), (b, c), (c, u64::MAX)] {
            if meter.floor(old, GridDivision::Bar) == old {
                continue;
            }
            let next = meter.bar_tick(meter.bar_index(old).saturating_add(1));
            if next <= old || next >= until {
                continue;
            }
            let tick = shift(next);
            if !draft.signature_points.iter().any(|p| p.tick == tick) {
                draft.signature_points.push(crate::SignaturePoint {
                    tick,
                    signature: meter.at(next),
                });
                anchors.push((tick, false, true));
            }
        }
        crate::normalize_signature_points(&mut draft.signature_points);
        let mut previous = crate::SignaturePoint {
            tick: 0,
            signature: draft.transport.time_signature,
        };
        draft.signature_points.retain(|p| {
            let keep = anchors
                .iter()
                .find(|(tick, _, _)| *tick == p.tick)
                .is_none_or(|(_, authored, downbeat)| {
                    *authored
                        || p.signature != previous.signature
                        || (*downbeat
                            && !(p.tick - previous.tick)
                                .is_multiple_of(previous.signature.ticks_per_bar()))
                });
            if keep {
                previous = *p;
            }
            keep
        });
        draft.validate_loop_budgets().map_err(|_| refused)?;
        let mut setups = Vec::new();
        for track in &self.tracks {
            let moved = draft.track(track.id).expect("draft is a clone of self");
            for (tick, points) in control_time::move_time_setups(track, moved, a, b, c) {
                setups.push((track.id, tick, points));
            }
        }
        if !setups.is_empty() {
            for (track_id, tick, mut points) in setups {
                let id = draft
                    .add_clip(track_id, "MIDI state at section move", tick, 1)
                    .ok_or(refused)?;
                for p in &mut points {
                    p.id = draft.allocate_id();
                }
                let track = draft.track_mut(track_id).expect("setup track exists");
                let mut clip = track.clips.pop().expect("setup clip just appended");
                debug_assert_eq!(clip.id, id);
                clip.control_events = points;
                // Insert *before* authored events at the boundary.
                let at = track.clips.partition_point(|c| c.start_tick < tick);
                track.clips.insert(at, clip);
            }
            draft.validate_loop_budgets().map_err(|_| refused)?;
        }
        draft.align_chord_players();
        *self = draft;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn section_move_preserves_authored_pickup_and_does_not_shift_bar_addresses() {
        let mut p = Project::default();
        // A MIDI conductor can repeat 4/4 at the end of a half-beat pickup.
        let sig = p.transport.time_signature;
        p.signature_points = [480, 21120]
            .map(|tick| crate::SignaturePoint {
                tick,
                signature: sig,
            })
            .to_vec();
        let before = p.signature_map();
        assert_eq!(before.bar_tick(4), 12000);
        for (start, end, dest) in [(4320, 8160, 12000), (8160, 12000, 4320)] {
            let mut edited = p.clone();
            edited.move_section(start, end, dest).unwrap();
            assert_eq!(edited.signature_points, p.signature_points);
            let after = edited.signature_map();
            for tick in [0, 479, 480, 4319, 4320, 8160, 12000, 21119, 21120, 24960] {
                assert_eq!(after.position(tick), before.position(tick), "tick {tick}");
            }
        }
    }

    #[test]
    fn section_move_shifts_an_authored_pickup_even_if_it_is_a_splice_boundary() {
        let mut p = Project::default();
        let sig = p.transport.time_signature;
        p.signature_points.push(crate::SignaturePoint {
            tick: 4800,
            signature: sig,
        });
        p.move_section(3840, 4800, 7680).unwrap();
        // The explicitly authored barline at 4800 is now at 3840, despite the same meter.
        assert!(p.signature_points.iter().any(|p| p.tick == 3840));
        // Start of the moved material was a downbeat; keep it even after the partial bar.
        assert_eq!(p.signature_map().position(6720).beat, 1);
        assert_eq!(
            p.signature_map().floor(6720, crate::GridDivision::Bar),
            6720
        );
        // The destination resumes three beats into the old bar. The first
        // downbeat in untouched tail music still belongs at 8640.
        assert_eq!(p.signature_map().bar_tick(3), 8640);
    }

    #[test]
    fn section_move_does_not_add_spurious_meter_points_to_a_regular_song() {
        let mut p = Project::default();
        p.move_section(3840, 7680, 11520).unwrap();
        assert!(p.signature_points.is_empty());
        p.move_section(480, 960, 1440).unwrap();
        assert!(p.signature_points.is_empty());
    }

    #[test]
    fn section_move_chases_all_three_midi_seams_in_both_directions() {
        use MidiControlKind::{ControlChange as Cc, PitchBend as Bend, ProgramChange as Program};
        let mut p = Project::default();
        p.tracks.clear();
        let t = p.add_track("Wire").unwrap();
        p.track_mut(t).unwrap().midi_output_channel = 2;
        // Independent clips: a player's notes in each section, and earlier
        // setup that cannot be discovered by slicing the single note clip.
        for (section, value) in [(0, 0), (1, 8191), (2, -4096), (3, 0)] {
            let c = p
                .add_clip(t, "Standalone phrase", section * 960, 960)
                .unwrap();
            p.add_note(t, c, 69, 95, 125, 380).unwrap();
            if section < 3 {
                let offset = if section == 0 { 0 } else { 810 };
                let state = p.add_clip(t, "Setup", section * 960 + offset, 1).unwrap();
                p.add_control_point_with_channel(t, state, Bend, 0, value, Some(2))
                    .unwrap();
                p.add_control_point(t, state, Cc(0), 0, (section + 1) as i16)
                    .unwrap();
                p.add_control_point(t, state, Program, 0, (section + 51) as i16)
                    .unwrap();
                // A selector after the PC is pending, not currently heard.
                let next = p
                    .add_clip(t, "Pending bank", section * 960 + offset + 1, 1)
                    .unwrap();
                p.add_control_point(t, next, Cc(0), 0, (section + 15) as i16)
                    .unwrap();
            }
        }
        let muted = p.add_clip(t, "Inaudible", 1890, 15).unwrap();
        p.add_control_point(t, muted, Bend, 0, -7777).unwrap();
        p.clip_mut(t, muted).unwrap().muted = true;
        let baseline = p.clone();
        // Both API calls perform the same rotation of the two adjacent spans.
        for (start, end, dest) in [(1920, 2880, 960), (960, 1920, 2880)] {
            let mut p = baseline.clone();
            p.move_section(start, end, dest).unwrap();
            let sequence = p.compile_sequence();
            for (at, bend, bank, patch, pending) in [
                (1085, 8191, 2, 52, 16),
                (2045, 0, 1, 51, 15),
                (3005, -4096, 3, 53, 17),
            ] {
                let (mut sel, mut prog, mut pend, mut pb) = (None, None, None, None);
                for ev in sequence.control_events.iter().filter(|ev| ev.tick <= at) {
                    assert_eq!(ev.channel.unwrap_or(2), 2);
                    match ev.kind {
                        Bend => pb = Some(ev.value),
                        Cc(0) => pend = Some(ev.value),
                        Program => {
                            sel = pend;
                            prog = Some(ev.value);
                        }
                        _ => {}
                    }
                }
                assert_eq!(
                    (pb, sel, prog, pend),
                    (Some(bend), Some(bank), Some(patch), Some(pending)),
                    "state at {at}"
                );
            }
        }
    }

    #[test]
    fn section_move_leaves_unknown_state_alone_and_authored_boundaries_win() {
        use MidiControlKind::{ControlChange as Cc, PitchBend as Bend};
        let mut p = Project::default();
        p.tracks.clear();
        let t = p.add_track("Wire").unwrap();
        // First two sections are exchanged: a later known CC must not
        // synthesize an un-restorable new entry before the old start.
        let first = p.add_clip(t, "Previously at start", 0, 960).unwrap();
        p.add_note(t, first, 69, 95, 30, 150).unwrap();
        p.add_control_point(t, first, Cc(11), 800, 43).unwrap();
        let second = p.add_clip(t, "Moves to start", 960, 960).unwrap();
        p.add_note(t, second, 70, 80, 10, 150).unwrap();
        p.add_control_point(t, second, Bend, 0, -3500).unwrap();
        // Two other channels, neither of which has a note in the moved span.
        let ext = p.add_clip(t, "Other channel", 910, 2).unwrap();
        p.add_control_point_with_channel(t, ext, Bend, 0, 2400, Some(11))
            .unwrap();
        let end = p.add_clip(t, "Coda", 1920, 960).unwrap();
        p.add_note(t, end, 71, 84, 10, 150).unwrap();
        p.add_control_point(t, end, Bend, 0, 2300).unwrap();
        p.move_section(960, 1920, 0).unwrap();
        let ev = p.compile_sequence().control_events;
        assert!(!ev.iter().any(|p| p.kind == Cc(11) && p.tick == 0));
        assert_eq!(
            ev.iter()
                .filter(|p| p.kind == Bend && p.tick == 0)
                .map(|p| p.value)
                .collect::<Vec<_>>(),
            [-3500]
        );
        assert_eq!(
            ev.iter()
                .filter(|p| p.kind == Bend && p.tick == 1920)
                .map(|p| p.value)
                .collect::<Vec<_>>(),
            [2300]
        );
        assert_eq!(ev.iter().filter(|p| p.channel == Some(11)).count(), 1);
    }

    #[test]
    fn section_move_splits_boundaries_and_carries_tempo_markers_and_automation() {
        let mut p = Project::demo_4bar();
        p.tracks[0].clips.clear();
        let id = p.tracks[0].id;
        p.transport.bpm = 120.;
        p.tempo_points = vec![TempoPoint {
            tick: 960,
            bpm: 90.,
        }];
        p.add_audio_clip(id, "room", "room.wav", 0, 2880).unwrap();
        let verse = p.add_marker(0);
        let chorus = p.add_marker(960);
        p.tracks[0].pan_automation.insert_point(1440, 0.75);
        p.master_volume_automation.insert_point(480, 0.35);
        p.move_section(960, 1920, 0).unwrap();
        assert_eq!(p.markers[0].id, chorus);
        assert_eq!(p.markers[1].id, verse);
        assert_eq!(p.tempo_map().bpm_at_tick(0), 90.);
        assert_eq!(p.tempo_map().bpm_at_tick(960), 120.);
        assert_eq!(p.tempo_map().bpm_at_tick(1920), 90.);
        assert_eq!(p.tracks[0].pan_automation.value_at(480), Some(0.75));
        assert_eq!(p.master_volume_automation.value_at(1440), Some(0.35));
        let clips = &p.tracks[0].audio_clips;
        assert_eq!(clips.len(), 3);
        assert!((clips[0].offset_secs - 0.5).abs() < 1e-6);
        assert_eq!(clips[1].offset_secs, 0.);
        p.move_section(0, 960, 1920).unwrap();
        assert_eq!(p.markers[0].id, verse);
        assert_eq!(p.tempo_map().bpm_at_tick(960), 90.);
        let before = p.clone();
        assert!(p.move_section(0, 960, 480).is_err());
        assert_eq!(before, p);
    }
    #[test]
    fn mix_recall_survives_reordering_and_ignores_new_channels() {
        let mut p = Project::demo_4bar();
        let track = p.tracks[0].id;
        let bus = p.add_return_track("Cue").unwrap();
        p.set_send_level(track, bus, 0.4);
        p.tracks[0].pan = 0.25;
        p.capture_mix(0);
        p.set_send_level(track, bus, 0.);
        p.tracks[0].pan = -0.3;
        p.capture_mix(1);
        p.tracks.reverse();
        let fresh = p.add_track("Later").unwrap();
        p.track_mut(fresh).unwrap().pan = 0.9;
        let mut p: Project = serde_json::from_slice(&serde_json::to_vec(&p).unwrap()).unwrap();
        p.recall_mix(0);
        assert_eq!(p.track(track).unwrap().pan, 0.25);
        assert_eq!(p.track(track).unwrap().send_level(bus), 0.4);
        assert_eq!(p.track(fresh).unwrap().pan, 0.9);
        p.recall_mix(1);
        assert_eq!(p.track(track).unwrap().pan, -0.3);
        assert_eq!(p.track(track).unwrap().send_level(bus), 0.);
    }
    #[test]
    fn cue_send_recall_keeps_a_zero_pre_tap_but_not_a_deleted_return() {
        let mut p = Project::default();
        let src = p.tracks[0].id;
        let cue = p.add_return_track("Headphones").unwrap();
        // A zero Pre send is a deliberate state supported by Sends on Faders.
        p.track_mut(src).unwrap().sends.push(TrackSend {
            return_id: cue,
            level: 0.0,
            pre_fader: true,
        });
        let mut lane = AutomationLane {
            enabled: true,
            ..Default::default()
        };
        lane.insert_point(0, 0.7);
        p.track_mut(src).unwrap().send_automation.push(SendLane {
            return_id: cue,
            lane,
        });
        let expected = p.track(src).unwrap().routing();
        p.capture_mix(0);
        let json = p.to_json_pretty().unwrap();
        let mut p = Project::from_json(&json).unwrap();
        p.track_mut(src).unwrap().sends.clear();
        p.recall_mix(0);
        assert_eq!(p.track(src).unwrap().routing(), expected);
        assert!(p.set_send_pre_fader(src, cue, false));
        assert!(
            p.track(src).unwrap().sends.is_empty(),
            "a silent Post tap needs no static entry"
        );
        assert!(
            p.track(src)
                .unwrap()
                .routing()
                .3
                .contains(&(cue, 0.0, false)),
            "send automation still has a route"
        );
        assert!(p.delete_track(cue));
        p.recall_mix(0);
        assert!(p.track(src).unwrap().sends.is_empty());
    }

    #[test]
    fn dropout_positions_follow_loop_repetitions_and_take_offsets() {
        let mut p = Project::demo_4bar();
        p.transport.bpm = 120.;
        let tempo = p.tempo_map();
        let t = p.tracks[0].id;
        let id = p
            .add_audio_clip(t, "voice", "voice.wav", 100, 2880)
            .unwrap();
        let c = p.audio_clip_mut(t, id).unwrap();
        c.recording_gaps = vec![(0.25, 0.375)];
        c.looped = true;
        c.loop_length_ticks = Some(960);
        assert_eq!(
            c.gap_ticks(&tempo, 0, 4000),
            [(580, 820), (1540, 1780), (2500, 2740)]
        );
        c.offset_secs = 1.;
        assert!(c.gap_ticks(&tempo, 0, 4000).is_empty());
    }
}
