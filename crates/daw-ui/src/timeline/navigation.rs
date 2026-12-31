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
        // Alt+arrows move the selection with its linked Edit-group takes.
        let mut group = if self.selection.len() > 1 {
            self.selection.clone()
        } else {
            selected_clip
                .map(|clip| vec![(track, clip)])
                .unwrap_or_default()
        };
        if alt_down && !link_selection(project, &mut group) {
            out.status = Some(LINK_WARNING.into());
            return;
        }
        if alt_down && target != index && has_linked_audio(project, &group) {
            out.status = Some("Linked recordings can only move along their original tracks".into());
            return;
        }
        if alt_down && group.len() > 1 {
            let ticks = match key {
                egui::Key::ArrowLeft => -((current - left) as i64),
                egui::Key::ArrowRight => (right - current) as i64,
                _ => 0,
            };
            let tracks = target as i64 - index as i64;
            if let Some(moved) =
                clipboard::move_clips(project, &group, ticks, tracks, self.auto_follow)
            {
                out.sequence_dirty |= self.auto_follow;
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
                        out.sequence_dirty = true;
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
            if self.fit_rows {
                // Step from the size on screen.
                self.fit_rows = false;
                self.row_height_index = usize::from(self.fit_row_height >= TRACK_ROW_HEIGHT);
            }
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
        // Wheel notches stack onto the glide's target so fast scrolling still zooms
        // as far as before; the view eases there over a few frames.
        let (from, anchor_tick) = match self.zoom_glide {
            Some(glide) if glide.applied == self.pixels_per_beat => {
                // Same spot: keep the exact anchor so fast scrolling can't drift.
                // Moved: anchor on the beat shown under the pointer right now, from
                // the scale and scroll this glide last displayed.
                let anchor = if (local_x - glide.local_x).abs() < 0.5 {
                    glide.anchor_tick
                } else {
                    let shown_left =
                        (glide.anchor_tick - tick_at(glide.applied, glide.local_x)).max(0.0);
                    shown_left + tick_at(glide.applied, local_x)
                };
                (glide.target, anchor)
            }
            _ => (
                self.pixels_per_beat,
                tick_at(self.pixels_per_beat, scroll_x + local_x),
            ),
        };
        let target = (from * zoom).clamp(0.01, 160.0);
        self.zoom_glide = Some(ZoomGlide {
            target,
            anchor_tick,
            local_x,
            applied: self.pixels_per_beat,
        });
        if ui.style().animation_time <= 0.0 {
            self.step_zoom_glide(ui, ticks_per_beat);
        }
    }

    /// Moves an in-flight wheel zoom one frame toward its target (instantly when
    /// motion is reduced), keeping the anchored tick under the pointer.
    pub(super) fn step_zoom_glide(&mut self, ui: &egui::Ui, ticks_per_beat: u64) {
        let Some(mut glide) = self.zoom_glide else {
            return;
        };
        if glide.applied != self.pixels_per_beat {
            // A zoom button or shortcut changed the zoom meanwhile.
            self.zoom_glide = None;
            return;
        }
        let dt = ui.input(|i| i.stable_dt).clamp(0.0, 0.1);
        let instant = ui.style().animation_time <= 0.0;
        // Ease in log space so zooming in and out feel the same; ~60 ms time constant.
        let blend = if instant {
            1.0
        } else {
            1.0 - (-dt / 0.06).exp()
        };
        let (from, to) = (self.pixels_per_beat.ln(), glide.target.ln());
        let mut ppb = (from + (to - from) * blend).exp();
        let done = (ppb / glide.target - 1.0).abs() < 0.002;
        if done {
            ppb = glide.target;
        }
        self.pixels_per_beat = ppb;
        let left_tick = glide.anchor_tick - glide.local_x / (ppb / ticks_per_beat as f32);
        self.pending_scroll_tick = Some(left_tick.max(0.0).round() as u64);
        if done {
            self.zoom_glide = None;
        } else {
            glide.applied = ppb;
            self.zoom_glide = Some(glide);
            ui.ctx().request_repaint();
        }
    }

    /// Follow-playhead: once the playhead leaves the view, turns the page so it
    /// sits at the left edge, easing over a short glide instead of jumping (instant
    /// when motion is reduced). Returns this frame's left-edge tick, if any.
    pub(super) fn follow_scroll_offset(
        &mut self,
        ui: &egui::Ui,
        project: &Project,
        playhead_tick: u64,
    ) -> Option<f64> {
        let following = self.follow_playhead && project.transport.playing;
        if !following {
            self.follow_scroll = None;
            return None;
        }
        let now = ui.input(|i| i.time);
        let duration = f64::from(ui.style().animation_time) * 1.5;
        if self.follow_scroll.is_none()
            && let Some((start, end)) = self.viewport_ticks
            && (playhead_tick < start || playhead_tick >= end)
        {
            if duration <= 0.0 || playhead_tick < start {
                // Reduced motion, or a jump back (loop wrap, seek): no glide.
                return Some(playhead_tick as f64);
            }
            self.follow_scroll = Some((start as f64, playhead_tick as f64, now));
        }
        let (from, to, started) = self.follow_scroll?;
        let t = ((now - started) / duration).clamp(0.0, 1.0);
        if t >= 1.0 {
            self.follow_scroll = None;
        } else {
            ui.ctx().request_repaint();
        }
        // Ease-out cubic: fast start so the playhead never runs off the page.
        let eased = 1.0 - (1.0 - t).powi(3);
        Some(from + (to - from) * eased)
    }

    /// While a clip move, trim, fade, loop or marquee drag sits near the lanes'
    /// left or right edge, scrolls the timeline so the drag can carry on past
    /// the visible bars. The marquee's screen-space origin is shifted by the same
    /// amount so the band stays anchored to the content it started on.
    pub(super) fn apply_drag_autoscroll(
        &mut self,
        ui: &egui::Ui,
        viewport: egui::Rect,
        scroll_x: f32,
        content_width: f32,
        px_per_tick: f32,
    ) {
        let dragging = self.section_drag.is_some()
            || matches!(
                self.drag,
                TimelineDrag::Moving { .. }
                    | TimelineDrag::Trimming { .. }
                    | TimelineDrag::Fade { .. }
                    | TimelineDrag::Marquee { .. }
                    | TimelineDrag::LoopEdge { .. }
                    | TimelineDrag::LoopNew { .. }
                    | TimelineDrag::PunchNew { .. }
                    | TimelineDrag::PunchEdge(_)
            );
        if !dragging
            || !viewport.is_positive()
            || px_per_tick <= 0.0
            || self.pending_scroll_tick.is_some()
            || !ui.input(|i| i.pointer.primary_down())
        {
            return;
        }
        let Some(pointer) = ui.input(|i| i.pointer.interact_pos()) else {
            return;
        };
        const EDGE: f32 = 28.0;
        const SPEED: f32 = 900.0; // points per second at (and beyond) the edge
        let push = if pointer.x < viewport.left() + EDGE {
            -((viewport.left() + EDGE - pointer.x) / EDGE).min(2.0)
        } else if pointer.x > viewport.right() - EDGE {
            ((pointer.x - (viewport.right() - EDGE)) / EDGE).min(2.0)
        } else {
            return;
        };
        let dt = ui.input(|i| i.stable_dt).clamp(0.0, 0.05);
        let max_scroll = (content_width - viewport.width()).max(0.0);
        let target = (scroll_x + push * SPEED * dt).clamp(0.0, max_scroll);
        let tick = (target / px_per_tick).round().max(0.0) as u64;
        let applied = (tick as f32 * px_per_tick).min(max_scroll);
        let dx = applied - scroll_x;
        if dx.abs() < 0.5 {
            return;
        }
        self.pending_scroll_tick = Some(tick);
        if let TimelineDrag::Marquee { origin, .. } = &mut self.drag {
            origin.x -= dx;
        }
        ui.ctx().request_repaint();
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
