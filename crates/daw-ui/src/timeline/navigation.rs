use super::*;

impl TimelineView {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn navigate_clips(
        &mut self,
        ui: &egui::Ui,
        project: &mut Project,
        selected_track: &mut Option<u64>,
        selected_clip: &mut Option<SelectedClip>,
        playhead: u64,
        meter: &daw_core::SignatureMap,
        out: &mut TimelineOutput,
    ) {
        let Some(key) = [
            egui::Key::ArrowLeft,
            egui::Key::ArrowRight,
            egui::Key::ArrowUp,
            egui::Key::ArrowDown,
        ]
        .into_iter()
        .find(|&key| crate::key_pressed_once(ui, key)) else {
            return;
        };
        let Some(track) = *selected_track else {
            return;
        };
        let index = project
            .tracks
            .iter()
            .position(|row| row.id == track)
            .unwrap_or_default();
        let visible: Vec<usize> = (0..project.tracks.len())
            .filter(|&i| !self.track_hidden(project, i))
            .collect();
        let target = match key {
            egui::Key::ArrowUp | egui::Key::ArrowDown => {
                let pos = visible.iter().position(|&i| i == index).unwrap_or_default();
                let next_pos = if key == egui::Key::ArrowUp {
                    pos.saturating_sub(1)
                } else {
                    (pos + 1).min(visible.len().saturating_sub(1))
                };
                visible.get(next_pos).copied().unwrap_or(index)
            }
            _ => index,
        };
        let target_id = project.tracks[target].id;
        let current = selected_clip
            .and_then(|clip| clip.bounds(project, track))
            .map_or(playhead, |(tick, _)| tick);
        let alt_down = ui.input(|input| {
            input.modifiers.alt
                || input.events.iter().any(|event| {
                    matches!(
                        event,
                        egui::Event::Key {
                            key: event_key,
                            pressed: true,
                            repeat: false,
                            modifiers,
                            ..
                        } if *event_key == key && modifiers.alt
                    )
                })
        });
        let left = meter.floor(current.saturating_sub(1), self.snap);
        let right = meter.next(current, self.snap);
        if alt_down && self.selection.len() > 1 {
            let ticks = match key {
                egui::Key::ArrowLeft => -((current - left) as i64),
                egui::Key::ArrowRight => (right - current) as i64,
                _ => 0,
            };
            let tracks = target as i64 - index as i64;
            let group = self.selection.clone();
            if let Some(moved) =
                clipboard::move_clips(project, &group, ticks, tracks, self.auto_follow)
            {
                mark_group_edit(out, &moved);
                if let Some(&(t, c)) = moved.iter().find(|(_, c)| Some(*c) == *selected_clip) {
                    *selected_track = Some(t);
                    self.reveal_clip(ui, project, t, c);
                }
                self.selection = moved;
            }
            return;
        }
        if alt_down {
            if let Some(clip) = *selected_clip {
                let tick = match key {
                    egui::Key::ArrowLeft => left,
                    egui::Key::ArrowRight => right,
                    _ => current,
                };
                if clip.move_to(project, track, target_id, tick) {
                    if self.auto_follow
                        && let Some((_, len)) = clip.bounds(project, target_id)
                    {
                        project.carry_automation_on_move(
                            track,
                            target_id,
                            current,
                            current + len,
                            tick as i64 - current as i64,
                        );
                    }
                    mark_clip_edit(out, clip);
                    *selected_track = Some(target_id);
                    self.pending_scroll_tick = Some(tick);
                }
            }
            return;
        }
        let row = &project.tracks[target];
        if row.is_frozen() {
            *selected_clip = None;
            return;
        }
        let mut clips = row
            .clips
            .iter()
            .map(|clip| (clip.start_tick, SelectedClip::Midi(clip.id)))
            .chain(
                row.audio_clips
                    .iter()
                    .map(|clip| (clip.start_tick, SelectedClip::Audio(clip.id))),
            )
            .collect::<Vec<_>>();
        clips.sort_by_key(|&(tick, _)| tick);
        let next = match key {
            egui::Key::ArrowLeft | egui::Key::ArrowRight => {
                let index = clips
                    .iter()
                    .position(|&(_, clip)| Some(clip) == *selected_clip);
                match (key, index) {
                    (egui::Key::ArrowLeft, Some(index)) => clips.get(index.saturating_sub(1)),
                    (egui::Key::ArrowRight, Some(index)) => {
                        clips.get(index + 1).or_else(|| clips.last())
                    }
                    _ => clips.first(),
                }
            }
            _ => clips
                .iter()
                .min_by_key(|&&(tick, _)| tick.abs_diff(current)),
        };
        *selected_track = Some(target_id);
        *selected_clip = next.map(|&(_, clip)| clip);
        if let Some(&(tick, clip)) = next {
            if self
                .viewport_ticks
                .is_none_or(|(start, end)| tick < start || tick >= end)
            {
                self.pending_scroll_tick = Some(tick);
            }
            ui.memory_mut(|memory| memory.request_focus(clip_widget_id(clip)));
        }
    }

    /// Ctrl+wheel (or trackpad pinch) zooms time around the mouse position.
    pub(super) fn apply_wheel_zoom(&mut self, ui: &egui::Ui, ticks_per_beat: u64) {
        let Some((area, left, scroll_x)) = self.zoom_anchor else {
            return;
        };
        let (zoom, pointer, alt, wheel) = ui.input(|i| {
            let wheel = i
                .raw
                .events
                .iter()
                .filter_map(|e| match e {
                    egui::Event::MouseWheel { delta, .. } => Some(delta.y),
                    _ => None,
                })
                .sum::<f32>();
            (
                i.zoom_delta(),
                i.pointer.hover_pos(),
                i.modifiers.alt,
                wheel,
            )
        });
        let Some(pointer) = pointer.filter(|p| area.contains(*p)) else {
            return;
        };
        // Alt+wheel steps the track height.
        if alt && wheel != 0.0 {
            self.row_height_index = if wheel > 0.0 {
                (self.row_height_index + 1).min(ROW_HEIGHTS.len() - 1)
            } else {
                self.row_height_index.saturating_sub(1)
            };
            return;
        }
        if (zoom - 1.0).abs() < 1e-4 {
            return;
        }
        let local_x = pointer.x - left;
        let tick_at = |ppb: f32, px: f32| px / (ppb / ticks_per_beat as f32);
        let anchor_tick = tick_at(self.pixels_per_beat, scroll_x + local_x);
        self.pixels_per_beat = (self.pixels_per_beat * zoom).clamp(0.01, 160.0);
        let left_tick = anchor_tick - tick_at(self.pixels_per_beat, local_x);
        self.pending_scroll_tick = Some(left_tick.max(0.0).round() as u64);
    }

    pub(crate) fn scroll_to(&mut self, tick: u64) {
        self.pending_scroll_tick = Some(tick);
    }

    /// Scrolls `clip` into view (if needed) and gives it keyboard focus.
    pub(super) fn reveal_clip(
        &mut self,
        ui: &egui::Ui,
        project: &Project,
        track: u64,
        clip: SelectedClip,
    ) {
        if let Some((tick, length)) = clip.bounds(project, track)
            && self
                .viewport_ticks
                .is_none_or(|(start, end)| tick < start || tick.saturating_add(length) > end)
        {
            self.pending_scroll_tick = Some(tick);
        }
        ui.memory_mut(|memory| memory.request_focus(clip_widget_id(clip)));
    }

    /// Keeps the multi-selection consistent with the primary selection owned by the app
    /// (which undo, recording, and other panes may change).
    pub(super) fn sync_selection(
        &mut self,
        project: &Project,
        track: Option<u64>,
        clip: Option<SelectedClip>,
    ) {
        self.selection
            .retain(|&(t, c)| c.bounds(project, t).is_some());
        match (track, clip) {
            (Some(t), Some(c)) if !self.selection.contains(&(t, c)) => {
                self.selection = vec![(t, c)];
            }
            (_, None) => self.selection.clear(),
            _ => {}
        }
    }
}
