//! Arrangement timeline view rendered with `egui::Painter`.
//!
//! Pins the bar/beat ruler above vertical scrolling, displays the loop bracket,
//! track gutter (Mute/Solo/Delete/+ Track), MIDI & audio clip blocks with previews,
//! and click/drag/resize/delete interactions.

use std::path::Path;

use daw_core::{Command, GridDivision, MAX_TRACKS, PPQ, Project, snap_tick, snap_tick_floor};
use daw_engine::AudioBufferCache;
use eframe::egui;

use crate::{EditorFocus, SelectedClip};

/// Result returned from [`TimelineView::ui`] so the host can dispatch audio updates cleanly.
#[derive(Debug, Default)]
pub struct TimelineOutput {
    pub sequence_dirty: bool,
    pub audio_clips_dirty: bool,
    pub open_audio_import_modal: bool,
    pub seek_tick: Option<u64>,
    pub commands: Vec<Command>,
    pub deleted_track_id: Option<u64>,
    pub gesture_active: bool,
    pub discrete_edited: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TimelineDrag {
    None,
    ScrubbingRuler,
    MovingClip {
        track_id: u64,
        clip_id: u64,
        grab_offset_ticks: i64,
    },
    ResizingClip {
        track_id: u64,
        clip_id: u64,
    },
    MovingAudioClip {
        track_id: u64,
        clip_id: u64,
        grab_offset_ticks: i64,
    },
    ResizingAudioClip {
        track_id: u64,
        clip_id: u64,
    },
}

/// Interactive Arrangement View state.
pub struct TimelineView {
    pub pixels_per_beat: f32,
    pub snap: GridDivision,
    drag: TimelineDrag,
    last_ruler_seek: Option<u64>,
    menu_clip: Option<(u64, SelectedClip)>,
}

impl Default for TimelineView {
    fn default() -> Self {
        Self {
            pixels_per_beat: 48.0,
            snap: GridDivision::Beat,
            drag: TimelineDrag::None,
            last_ruler_seek: None,
            menu_clip: None,
        }
    }
}

impl TimelineView {
    /// Renders the arrangement toolbar, pinned ruler, track gutter, and scrollable clip canvas.
    #[allow(clippy::too_many_arguments)]
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        project: &mut Project,
        audio_cache: &AudioBufferCache,
        selected_track_id: &mut Option<u64>,
        selected_clip: &mut Option<SelectedClip>,
        editor_focus: &mut EditorFocus,
        playhead_tick: u64,
        total_display_bars: u32,
    ) -> TimelineOutput {
        let mut out = TimelineOutput::default();
        let sig = project.transport.time_signature;
        let ticks_per_beat = sig.ticks_per_beat().max(1);
        let ticks_per_bar = sig.ticks_per_bar().max(1);
        let snap_step = self.snap.ticks(sig);

        if !ui.input(|i| i.pointer.primary_down()) {
            self.drag = TimelineDrag::None;
            self.last_ruler_seek = None;
        }

        // Toolbar row.
        let view_width = ui.available_width();
        ui.horizontal_wrapped(|ui| {
            ui.strong("Arrangement");
            ui.separator();

            let can_add_track = project.tracks.len() < MAX_TRACKS;
            if ui
                .add_enabled(can_add_track, egui::Button::new("+ Track"))
                .on_disabled_hover_text("Maximum 16 tracks reached")
                .clicked()
            {
                let idx = project.tracks.len() + 1;
                let tid = project.add_track(format!("Track {idx}"));
                if let Some(t) = project.track(tid) {
                    out.commands.push(Command::UpsertTrack {
                        track_id: t.id,
                        patch: t.patch,
                        volume: t.volume,
                        pan: t.pan,
                        muted: t.muted,
                        solo: t.solo,
                        filter: t.filter,
                    });
                }
                *selected_track_id = Some(tid);
                *selected_clip = None;
                *editor_focus = EditorFocus::Timeline;
                out.discrete_edited = true;
            }

            if ui
                .add_enabled(selected_track_id.is_some(), egui::Button::new("+ Clip"))
                .on_hover_text(
                    "Create a 2-bar MIDI clip on the selected track (or double-click lane)",
                )
                .clicked()
                && let Some(tid) = *selected_track_id
            {
                let start_tick = snap_tick_floor(playhead_tick, snap_step);
                let len = 2 * ticks_per_bar;
                let clip_count = project.track(tid).map_or(0, |t| t.clips.len());
                if let Some(cid) =
                    project.add_clip(tid, format!("Clip {}", clip_count + 1), start_tick, len)
                {
                    *selected_clip = Some(SelectedClip::Midi(cid));
                    *editor_focus = EditorFocus::Timeline;
                    out.sequence_dirty = true;
                    out.discrete_edited = true;
                }
            }

            if ui
                .add_enabled(selected_track_id.is_some(), egui::Button::new("+ Audio..."))
                .on_hover_text("Import a WAV, FLAC, MP3, or OGG audio clip onto the selected track")
                .clicked()
            {
                *editor_focus = EditorFocus::Timeline;
                out.open_audio_import_modal = true;
            }

            ui.separator();
            egui::ComboBox::from_label("Snap")
                .selected_text(self.snap.label())
                .width(44.0)
                .show_ui(ui, |ui| {
                    for div in [GridDivision::Bar, GridDivision::Beat, GridDivision::Off] {
                        ui.selectable_value(&mut self.snap, div, div.label());
                    }
                });
            ui.menu_button("Zoom", |ui| {
                ui.add(
                    egui::Slider::new(&mut self.pixels_per_beat, 0.5..=160.0)
                        .logarithmic(true)
                        .text("Time"),
                );
                if ui.button("Fit Arrangement").clicked() {
                    let beats = total_display_bars.max(1) as f32 * f32::from(sig.numerator.max(1));
                    let gutter = (view_width * 0.22).clamp(128.0, 190.0);
                    self.pixels_per_beat = ((view_width - gutter - 6.0) / beats).clamp(0.5, 160.0);
                    ui.close();
                }
            });
        });

        ui.add_space(4.0);

        let ruler_height = 24.0_f32;
        let lane_height = 52.0_f32;
        let gutter_width = (ui.available_width() * 0.22).clamp(128.0, 190.0);

        let canvas_bars = total_display_bars.saturating_add(2).max(8);
        let canvas_ticks = u64::from(canvas_bars) * ticks_per_bar;
        let beats_per_bar = u32::from(sig.numerator.max(1));
        let canvas_beats = canvas_bars.saturating_mul(beats_per_bar);
        let label_stride = (44.0 / (self.pixels_per_beat * beats_per_bar as f32))
            .ceil()
            .max(1.0) as u32;
        let label_stride = label_stride.next_power_of_two();
        let beat_stride = if self.pixels_per_beat >= 10.0 {
            1
        } else {
            label_stride * beats_per_bar
        };
        let canvas_width = (canvas_beats as f32 * self.pixels_per_beat).max(400.0);
        let px_per_tick = self.pixels_per_beat / (ticks_per_beat as f32);

        // 1. Reserve pinned Header + Bar/Beat Ruler row ABOVE vertical scroll.
        let mut ruler_viewport_rect = egui::Rect::NOTHING;
        let mut ruler_resp_opt = None;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            let (spacer_rect, _) = ui
                .allocate_exact_size(egui::vec2(gutter_width, ruler_height), egui::Sense::hover());
            ui.painter()
                .rect_filled(spacer_rect, 0.0, egui::Color32::from_rgb(26, 30, 38));
            ui.painter().text(
                egui::pos2(spacer_rect.left() + 8.0, spacer_rect.center().y),
                egui::Align2::LEFT_CENTER,
                "Tracks",
                egui::FontId::proportional(11.0),
                egui::Color32::from_rgb(150, 162, 180),
            );

            let ruler_w = ui.available_width().max(120.0);
            let (r_rect, r_resp) = ui.allocate_exact_size(
                egui::vec2(ruler_w, ruler_height),
                egui::Sense::click_and_drag(),
            );
            ruler_viewport_rect = r_rect;
            ruler_resp_opt = Some(r_resp);
        });

        // 2. Vertically scrollable Track Gutter + Horizontally scrollable Track Lanes.
        let mut h_scroll_x = 0.0_f32;
        egui::ScrollArea::vertical()
            .id_salt("timeline_vertical_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    // Left Track Gutter.
                    ui.vertical(|ui| {
                        ui.set_width(gutter_width);

                        for idx in 0..project.tracks.len() {
                            let track_id = project.tracks[idx].id;
                            let track_name = project.tracks[idx].name.clone();
                            let muted = project.tracks[idx].muted;
                            let solo = project.tracks[idx].solo;
                            let is_selected = *selected_track_id == Some(track_id);

                            let (row_rect, row_resp) = ui.allocate_exact_size(
                                egui::vec2(gutter_width, lane_height),
                                egui::Sense::click(),
                            );
                            row_resp.widget_info(|| {
                                egui::WidgetInfo::selected(
                                    egui::Role::Button,
                                    true,
                                    is_selected,
                                    &track_name,
                                )
                            });
                            if row_resp.clicked() {
                                *selected_track_id = Some(track_id);
                                let still_valid = match *selected_clip {
                                    Some(SelectedClip::Midi(cid)) => {
                                        project.clip(track_id, cid).is_some()
                                    }
                                    Some(SelectedClip::Audio(cid)) => {
                                        project.audio_clip(track_id, cid).is_some()
                                    }
                                    None => false,
                                };
                                if !still_valid {
                                    *selected_clip = first_clip_on_track(project, track_id);
                                }
                                *editor_focus = EditorFocus::Timeline;
                            }

                            let bg = if is_selected {
                                egui::Color32::from_rgb(40, 48, 62)
                            } else {
                                egui::Color32::from_rgb(28, 33, 42)
                            };
                            ui.painter().rect_filled(row_rect, 2.0, bg);
                            ui.painter().rect_stroke(
                                row_rect,
                                2.0,
                                egui::Stroke::new(
                                    1.0,
                                    if is_selected {
                                        egui::Color32::from_rgb(90, 150, 210)
                                    } else {
                                        egui::Color32::from_rgb(44, 50, 62)
                                    },
                                ),
                                egui::StrokeKind::Inside,
                            );

                            let track_count = project.tracks.len();
                            let mut child = ui.new_child(
                                egui::UiBuilder::new()
                                    .max_rect(row_rect.shrink2(egui::vec2(8.0, 6.0))),
                            );
                            child.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    ui.set_width((gutter_width - 86.0).max(42.0));
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(track_name)
                                                .strong()
                                                .color(egui::Color32::from_rgb(224, 232, 242)),
                                        )
                                        .truncate(),
                                    );
                                    let clip_cnt = project.tracks[idx].clips.len()
                                        + project.tracks[idx].audio_clips.len();
                                    ui.label(
                                        egui::RichText::new(format!("{clip_cnt} clip(s)"))
                                            .small()
                                            .color(egui::Color32::from_rgb(138, 150, 168)),
                                    );
                                });

                                let m_btn = egui::Button::new(
                                    egui::RichText::new("M").small().strong().color(if muted {
                                        egui::Color32::from_rgb(20, 22, 26)
                                    } else {
                                        egui::Color32::LIGHT_GRAY
                                    }),
                                )
                                .fill(if muted {
                                    egui::Color32::from_rgb(235, 110, 90)
                                } else {
                                    egui::Color32::from_rgb(46, 52, 64)
                                });
                                if ui
                                    .add_sized([20.0, 22.0], m_btn)
                                    .on_hover_text("Mute Track")
                                    .clicked()
                                {
                                    project.tracks[idx].muted = !muted;
                                    out.commands.push(Command::SetTrackMute {
                                        track_id,
                                        muted: project.tracks[idx].muted,
                                    });
                                    out.discrete_edited = true;
                                }

                                let s_btn = egui::Button::new(
                                    egui::RichText::new("S").small().strong().color(if solo {
                                        egui::Color32::from_rgb(20, 22, 26)
                                    } else {
                                        egui::Color32::LIGHT_GRAY
                                    }),
                                )
                                .fill(if solo {
                                    egui::Color32::from_rgb(250, 198, 76)
                                } else {
                                    egui::Color32::from_rgb(46, 52, 64)
                                });
                                if ui
                                    .add_sized([20.0, 22.0], s_btn)
                                    .on_hover_text("Solo Track")
                                    .clicked()
                                {
                                    project.tracks[idx].solo = !solo;
                                    out.commands.push(Command::SetTrackSolo {
                                        track_id,
                                        solo: project.tracks[idx].solo,
                                    });
                                    out.discrete_edited = true;
                                }

                                let del_btn = egui::Button::new(
                                    egui::RichText::new("×")
                                        .small()
                                        .strong()
                                        .color(egui::Color32::from_rgb(235, 160, 160)),
                                )
                                .fill(egui::Color32::from_rgb(56, 38, 42));
                                if ui
                                    .add_enabled(track_count > 1, del_btn)
                                    .on_hover_text("Delete Track")
                                    .on_disabled_hover_text("Cannot delete the last track")
                                    .clicked()
                                {
                                    *editor_focus = EditorFocus::Timeline;
                                    out.deleted_track_id = Some(track_id);
                                }
                            });
                        }
                    });

                    // Right Horizontally Scrollable Track Lanes.
                    let h_out = egui::ScrollArea::horizontal()
                        .id_salt("timeline_horizontal_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 0.0;

                                let mut lanes_top = None;
                                let mut lanes_bottom = 0.0_f32;
                                let mut lanes_left = 0.0_f32;
                                let mut lanes_right = 0.0_f32;

                                for track_idx in 0..project.tracks.len() {
                                    let track_id = project.tracks[track_idx].id;
                                    let is_track_selected = *selected_track_id == Some(track_id);
                                    let track_muted = project.tracks[track_idx].muted;

                                    let (lane_rect, lane_resp) = ui.allocate_exact_size(
                                        egui::vec2(canvas_width, lane_height),
                                        egui::Sense::click_and_drag(),
                                    );
                                    if lanes_top.is_none() {
                                        lanes_top = Some(lane_rect.top());
                                        lanes_left = lane_rect.left();
                                        lanes_right = lane_rect.right();
                                    }
                                    lanes_bottom = lane_rect.bottom();

                                    // Hover cursor over MIDI & audio clip bodies / resize edges.
                                    let hovered_clip = lane_resp.hover_pos().and_then(|pos| {
                                        find_any_clip_hit(
                                            &project.tracks[track_idx],
                                            lane_rect,
                                            px_per_tick,
                                            pos,
                                        )
                                    });
                                    if let Some((_, _, is_resize)) = hovered_clip {
                                        ui.ctx().set_cursor_icon(if is_resize {
                                            egui::CursorIcon::ResizeHorizontal
                                        } else {
                                            egui::CursorIcon::Grab
                                        });
                                    }

                                    // Clip click / double-click / drag / right-click.
                                    if lane_resp.drag_started()
                                        && let Some(pos) = ui
                                            .input(|i| i.pointer.press_origin())
                                            .or_else(|| lane_resp.interact_pointer_pos())
                                    {
                                        *editor_focus = EditorFocus::Timeline;
                                        *selected_track_id = Some(track_id);
                                        if let Some((hit, cstart, is_resize)) = find_any_clip_hit(
                                            &project.tracks[track_idx],
                                            lane_rect,
                                            px_per_tick,
                                            pos,
                                        ) {
                                            *selected_clip = Some(hit);
                                            let pointer_tick = ((pos.x - lane_rect.left()).max(0.0)
                                                / px_per_tick)
                                                .round()
                                                as i64;
                                            self.drag = match (hit, is_resize) {
                                                (SelectedClip::Midi(cid), true) => {
                                                    TimelineDrag::ResizingClip {
                                                        track_id,
                                                        clip_id: cid,
                                                    }
                                                }
                                                (SelectedClip::Midi(cid), false) => {
                                                    TimelineDrag::MovingClip {
                                                        track_id,
                                                        clip_id: cid,
                                                        grab_offset_ticks: pointer_tick
                                                            - cstart as i64,
                                                    }
                                                }
                                                (SelectedClip::Audio(cid), true) => {
                                                    TimelineDrag::ResizingAudioClip {
                                                        track_id,
                                                        clip_id: cid,
                                                    }
                                                }
                                                (SelectedClip::Audio(cid), false) => {
                                                    TimelineDrag::MovingAudioClip {
                                                        track_id,
                                                        clip_id: cid,
                                                        grab_offset_ticks: pointer_tick
                                                            - cstart as i64,
                                                    }
                                                }
                                            };
                                        }
                                    } else if lane_resp.dragged()
                                        && let Some(pos) = lane_resp.interact_pointer_pos()
                                    {
                                        let pointer_tick = ((pos.x - lane_rect.left()).max(0.0)
                                            / px_per_tick)
                                            .round()
                                            as i64;
                                        match self.drag {
                                            TimelineDrag::MovingClip {
                                                track_id: tid,
                                                clip_id: cid,
                                                grab_offset_ticks,
                                            } if tid == track_id => {
                                                ui.ctx()
                                                    .set_cursor_icon(egui::CursorIcon::Grabbing);
                                                let raw = (pointer_tick - grab_offset_ticks).max(0)
                                                    as u64;
                                                let snapped = snap_tick(raw, snap_step);
                                                if project.move_clip(tid, cid, snapped) {
                                                    out.sequence_dirty = true;
                                                }
                                            }
                                            TimelineDrag::ResizingClip {
                                                track_id: tid,
                                                clip_id: cid,
                                            } if tid == track_id => {
                                                ui.ctx().set_cursor_icon(
                                                    egui::CursorIcon::ResizeHorizontal,
                                                );
                                                if let Some(cstart) =
                                                    project.clip(tid, cid).map(|c| c.start_tick)
                                                {
                                                    let raw_len = (pointer_tick.max(0) as u64)
                                                        .saturating_sub(cstart);
                                                    let min_len = ticks_per_beat;
                                                    let snapped =
                                                        snap_tick(raw_len, snap_step).max(min_len);
                                                    if project.resize_clip(tid, cid, snapped) {
                                                        out.sequence_dirty = true;
                                                    }
                                                }
                                            }
                                            TimelineDrag::MovingAudioClip {
                                                track_id: tid,
                                                clip_id: cid,
                                                grab_offset_ticks,
                                            } if tid == track_id => {
                                                ui.ctx()
                                                    .set_cursor_icon(egui::CursorIcon::Grabbing);
                                                let raw = (pointer_tick - grab_offset_ticks).max(0)
                                                    as u64;
                                                let snapped = snap_tick(raw, snap_step);
                                                if project.move_audio_clip(tid, cid, snapped) {
                                                    out.audio_clips_dirty = true;
                                                }
                                            }
                                            TimelineDrag::ResizingAudioClip {
                                                track_id: tid,
                                                clip_id: cid,
                                            } if tid == track_id => {
                                                ui.ctx().set_cursor_icon(
                                                    egui::CursorIcon::ResizeHorizontal,
                                                );
                                                if let Some(cstart) = project
                                                    .audio_clip(tid, cid)
                                                    .map(|c| c.start_tick)
                                                {
                                                    let raw_len = (pointer_tick.max(0) as u64)
                                                        .saturating_sub(cstart);
                                                    let min_len = ticks_per_beat;
                                                    let snapped =
                                                        snap_tick(raw_len, snap_step).max(min_len);
                                                    if project.resize_audio_clip(tid, cid, snapped)
                                                    {
                                                        out.audio_clips_dirty = true;
                                                    }
                                                }
                                            }
                                            _ => {}
                                        }
                                    } else if lane_resp.double_clicked()
                                        && let Some(pos) = lane_resp.interact_pointer_pos()
                                    {
                                        *editor_focus = EditorFocus::Timeline;
                                        *selected_track_id = Some(track_id);
                                        if let Some((hit, _, _)) = find_any_clip_hit(
                                            &project.tracks[track_idx],
                                            lane_rect,
                                            px_per_tick,
                                            pos,
                                        ) {
                                            *selected_clip = Some(hit);
                                        } else {
                                            let raw_tick = ((pos.x - lane_rect.left()).max(0.0)
                                                / px_per_tick)
                                                .round()
                                                as u64;
                                            let start_tick = snap_tick_floor(raw_tick, snap_step);
                                            let clip_num =
                                                project.tracks[track_idx].clips.len() + 1;
                                            if let Some(cid) = project.add_clip(
                                                track_id,
                                                format!("Clip {clip_num}"),
                                                start_tick,
                                                2 * ticks_per_bar,
                                            ) {
                                                *selected_clip = Some(SelectedClip::Midi(cid));
                                                out.sequence_dirty = true;
                                                out.discrete_edited = true;
                                            }
                                        }
                                    } else if lane_resp.clicked()
                                        && let Some(pos) = lane_resp.interact_pointer_pos()
                                    {
                                        *editor_focus = EditorFocus::Timeline;
                                        *selected_track_id = Some(track_id);
                                        *selected_clip = find_any_clip_hit(
                                            &project.tracks[track_idx],
                                            lane_rect,
                                            px_per_tick,
                                            pos,
                                        )
                                        .map(|(hit, _, _)| hit);
                                    } else if lane_resp.secondary_clicked()
                                        && let Some(pos) = lane_resp.interact_pointer_pos()
                                    {
                                        *editor_focus = EditorFocus::Timeline;
                                        self.menu_clip = find_any_clip_hit(
                                            &project.tracks[track_idx],
                                            lane_rect,
                                            px_per_tick,
                                            pos,
                                        )
                                        .map(|(hit, _, _)| (track_id, hit));
                                        if let Some((_, clip)) = self.menu_clip {
                                            *selected_track_id = Some(track_id);
                                            *selected_clip = Some(clip);
                                        }
                                    }

                                    if let Some((owner, clip)) = self.menu_clip
                                        && owner == track_id
                                    {
                                        lane_resp.context_menu(|ui| {
                                            if ui.button("Delete Clip").clicked() {
                                                match clip {
                                                    SelectedClip::Midi(id) => {
                                                        out.sequence_dirty |=
                                                            project.delete_clip(track_id, id);
                                                    }
                                                    SelectedClip::Audio(id) => {
                                                        out.audio_clips_dirty |=
                                                            project.delete_audio_clip(track_id, id);
                                                    }
                                                }
                                                *selected_clip = None;
                                                out.discrete_edited = true;
                                                ui.close();
                                            }
                                        });
                                    }

                                    // Paint lane background & bar/beat lines.
                                    let lp = ui.painter_at(lane_rect);
                                    let lane_bg = if is_track_selected {
                                        egui::Color32::from_rgb(30, 36, 46)
                                    } else {
                                        egui::Color32::from_rgb(22, 26, 34)
                                    };
                                    lp.rect_filled(lane_rect, 0.0, lane_bg);

                                    for beat in visible_beats(
                                        lane_rect.left(),
                                        lp.clip_rect(),
                                        self.pixels_per_beat,
                                        canvas_beats,
                                        beat_stride,
                                    ) {
                                        let x =
                                            lane_rect.left() + (beat as f32) * self.pixels_per_beat;
                                        let is_bar = beat.is_multiple_of(beats_per_bar);
                                        lp.line_segment(
                                            [
                                                egui::pos2(x, lane_rect.top()),
                                                egui::pos2(x, lane_rect.bottom()),
                                            ],
                                            egui::Stroke::new(
                                                1.0,
                                                if is_bar {
                                                    egui::Color32::from_rgb(48, 56, 70)
                                                } else {
                                                    egui::Color32::from_rgb(31, 36, 46)
                                                },
                                            ),
                                        );
                                    }
                                    lp.line_segment(
                                        [
                                            egui::pos2(lane_rect.left(), lane_rect.bottom()),
                                            egui::pos2(lane_rect.right(), lane_rect.bottom()),
                                        ],
                                        egui::Stroke::new(1.0, egui::Color32::from_rgb(40, 46, 58)),
                                    );

                                    // Paint MIDI clips in this track.
                                    for clip in &project.tracks[track_idx].clips {
                                        let cr = clip_rect(
                                            lane_rect,
                                            clip.start_tick,
                                            clip.length_ticks,
                                            px_per_tick,
                                        );
                                        let selected =
                                            *selected_clip == Some(SelectedClip::Midi(clip.id));
                                        let fill = if track_muted {
                                            egui::Color32::from_rgb(66, 72, 82)
                                        } else if selected {
                                            egui::Color32::from_rgb(54, 114, 168)
                                        } else {
                                            egui::Color32::from_rgb(42, 84, 124)
                                        };
                                        lp.rect_filled(cr, 4.0, fill);
                                        lp.rect_stroke(
                                            cr,
                                            4.0,
                                            egui::Stroke::new(
                                                if selected { 2.0 } else { 1.0 },
                                                if selected {
                                                    egui::Color32::from_rgb(132, 226, 255)
                                                } else {
                                                    egui::Color32::from_rgb(80, 140, 196)
                                                },
                                            ),
                                            egui::StrokeKind::Inside,
                                        );

                                        let header_h = 15.0;
                                        let header_rect = egui::Rect::from_min_max(
                                            cr.min,
                                            egui::pos2(
                                                cr.right(),
                                                (cr.top() + header_h).min(cr.bottom()),
                                            ),
                                        );
                                        lp.rect_filled(
                                            header_rect,
                                            3.0,
                                            egui::Color32::from_rgba_unmultiplied(0, 0, 0, 56),
                                        );
                                        lp.with_clip_rect(header_rect).text(
                                            egui::pos2(cr.left() + 5.0, cr.top() + 2.0),
                                            egui::Align2::LEFT_TOP,
                                            &clip.name,
                                            egui::FontId::proportional(10.5),
                                            egui::Color32::WHITE,
                                        );

                                        let preview_rect = egui::Rect::from_min_max(
                                            egui::pos2(cr.left() + 2.0, cr.top() + header_h + 2.0),
                                            egui::pos2(cr.right() - 2.0, cr.bottom() - 3.0),
                                        );
                                        if preview_rect.height() > 4.0 && !clip.notes.is_empty() {
                                            let (min_p, max_p) = clip
                                                .notes
                                                .iter()
                                                .fold((127_u8, 0_u8), |(lo, hi), n| {
                                                    (lo.min(n.pitch), hi.max(n.pitch))
                                                });
                                            let span =
                                                f32::from((max_p.saturating_sub(min_p)).max(12));
                                            let clip_len_f = clip.length_ticks.max(1) as f32;
                                            let pp = lp.with_clip_rect(preview_rect);
                                            for n in &clip.notes {
                                                if n.start_tick >= clip.length_ticks {
                                                    continue;
                                                }
                                                let end_t = (n.start_tick + n.duration_ticks)
                                                    .min(clip.length_ticks);
                                                let x0 = preview_rect.left()
                                                    + preview_rect.width()
                                                        * (n.start_tick as f32 / clip_len_f);
                                                let x1 = (preview_rect.left()
                                                    + preview_rect.width()
                                                        * (end_t as f32 / clip_len_f))
                                                    .max(x0 + 2.0);
                                                let norm_y =
                                                    1.0 - (f32::from(n.pitch - min_p) / span);
                                                let y = preview_rect.top()
                                                    + norm_y * (preview_rect.height() - 2.0);
                                                pp.line_segment(
                                                    [egui::pos2(x0, y), egui::pos2(x1, y)],
                                                    egui::Stroke::new(
                                                        2.0,
                                                        egui::Color32::from_rgb(190, 238, 255),
                                                    ),
                                                );
                                            }
                                        }
                                        if selected
                                            || hovered_clip.is_some_and(|(hit, _, _)| {
                                                hit == SelectedClip::Midi(clip.id)
                                            })
                                        {
                                            paint_clip_trim_handle(&lp, cr);
                                        }
                                    }

                                    // Paint Audio clips in this track (with downsampled peak waveforms).
                                    for ac in &project.tracks[track_idx].audio_clips {
                                        let cr = clip_rect(
                                            lane_rect,
                                            ac.start_tick,
                                            ac.length_ticks,
                                            px_per_tick,
                                        );
                                        let selected =
                                            *selected_clip == Some(SelectedClip::Audio(ac.id));
                                        let decoded =
                                            audio_cache.get_cached(Path::new(&ac.file_path));
                                        let missing = decoded.is_none();

                                        let fill = if missing {
                                            egui::Color32::from_rgb(94, 44, 52)
                                        } else if track_muted {
                                            egui::Color32::from_rgb(66, 72, 82)
                                        } else if selected {
                                            egui::Color32::from_rgb(38, 124, 118)
                                        } else {
                                            egui::Color32::from_rgb(28, 92, 90)
                                        };
                                        lp.rect_filled(cr, 4.0, fill);
                                        lp.rect_stroke(
                                            cr,
                                            4.0,
                                            egui::Stroke::new(
                                                if selected { 2.0 } else { 1.0 },
                                                if selected {
                                                    egui::Color32::from_rgb(138, 250, 224)
                                                } else if missing {
                                                    egui::Color32::from_rgb(220, 108, 108)
                                                } else {
                                                    egui::Color32::from_rgb(68, 174, 164)
                                                },
                                            ),
                                            egui::StrokeKind::Inside,
                                        );

                                        let header_h = 15.0;
                                        let header_rect = egui::Rect::from_min_max(
                                            cr.min,
                                            egui::pos2(
                                                cr.right(),
                                                (cr.top() + header_h).min(cr.bottom()),
                                            ),
                                        );
                                        lp.rect_filled(
                                            header_rect,
                                            3.0,
                                            egui::Color32::from_rgba_unmultiplied(0, 0, 0, 56),
                                        );
                                        let title_label = if missing {
                                            format!("{} (missing)", ac.name)
                                        } else {
                                            ac.name.clone()
                                        };
                                        lp.with_clip_rect(header_rect).text(
                                            egui::pos2(cr.left() + 5.0, cr.top() + 2.0),
                                            egui::Align2::LEFT_TOP,
                                            title_label,
                                            egui::FontId::proportional(10.5),
                                            egui::Color32::WHITE,
                                        );

                                        let preview_rect = egui::Rect::from_min_max(
                                            egui::pos2(cr.left() + 2.0, cr.top() + header_h + 2.0),
                                            egui::pos2(cr.right() - 2.0, cr.bottom() - 3.0),
                                        );
                                        if let Some(buf) = decoded
                                            && preview_rect.height() > 4.0
                                            && !buf.peaks.is_empty()
                                        {
                                            let full_secs = buf.duration_secs().max(1e-6);
                                            let clip_secs = (ac.length_ticks as f64
                                                / f64::from(PPQ))
                                                * (60.0 / project.transport.bpm.max(1.0));
                                            let start_frac =
                                                (ac.offset_secs / full_secs).clamp(0.0, 1.0);
                                            let span_frac = (clip_secs / full_secs).max(0.0);
                                            draw_waveform_peaks(
                                                &lp.with_clip_rect(preview_rect),
                                                preview_rect,
                                                &buf.peaks,
                                                start_frac,
                                                span_frac,
                                                ac.gain,
                                                egui::Color32::from_rgb(176, 248, 232),
                                            );
                                        }
                                        if selected
                                            || hovered_clip.is_some_and(|(hit, _, _)| {
                                                hit == SelectedClip::Audio(ac.id)
                                            })
                                        {
                                            paint_clip_trim_handle(&lp, cr);
                                        }
                                    }
                                }

                                // Vertical playhead line across all track lanes.
                                if let Some(top_y) = lanes_top {
                                    let playhead_x =
                                        lanes_left + (playhead_tick as f32) * px_per_tick;
                                    if playhead_x >= lanes_left && playhead_x <= lanes_right {
                                        let overlay = ui.painter_at(egui::Rect::from_min_max(
                                            egui::pos2(lanes_left, top_y),
                                            egui::pos2(lanes_right, lanes_bottom),
                                        ));
                                        overlay.line_segment(
                                            [
                                                egui::pos2(playhead_x, top_y),
                                                egui::pos2(playhead_x, lanes_bottom),
                                            ],
                                            egui::Stroke::new(
                                                1.8,
                                                egui::Color32::from_rgb(110, 232, 255),
                                            ),
                                        );
                                    }
                                }
                            });
                        });
                    h_scroll_x = h_out.state.clamped_offset().x;
                });
            });

        // 3. Paint & handle interaction on the pinned Bar/Beat Ruler synced to `h_scroll_x`.
        if let Some(ruler_resp) = ruler_resp_opt {
            let ruler_origin_x = ruler_viewport_rect.left() - h_scroll_x;
            if ruler_resp.hovered() || ruler_resp.dragged() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if ruler_resp.drag_started() {
                self.drag = TimelineDrag::ScrubbingRuler;
                *editor_focus = EditorFocus::Timeline;
            }
            if (ruler_resp.clicked()
                || (ruler_resp.dragged() && self.drag == TimelineDrag::ScrubbingRuler))
                && let Some(pos) = ruler_resp.interact_pointer_pos()
            {
                *editor_focus = EditorFocus::Timeline;
                let tick = (((pos.x - ruler_origin_x).max(0.0) / px_per_tick).round() as u64)
                    .min(canvas_ticks);
                if ruler_resp.clicked()
                    || ruler_resp.drag_started()
                    || self.last_ruler_seek != Some(tick)
                {
                    self.last_ruler_seek = Some(tick);
                    out.seek_tick = Some(tick);
                }
            }

            let rp = ui.painter_at(ruler_viewport_rect);
            rp.rect_filled(
                ruler_viewport_rect,
                0.0,
                egui::Color32::from_rgb(24, 28, 36),
            );

            let loop_region = project.transport.loop_region;
            if loop_region.enabled && loop_region.is_valid() {
                let lx0 = ruler_origin_x + (loop_region.start_tick as f32) * px_per_tick;
                let lx1 = ruler_origin_x + (loop_region.end_tick as f32) * px_per_tick;
                let bracket = egui::Rect::from_min_max(
                    egui::pos2(lx0, ruler_viewport_rect.top()),
                    egui::pos2(lx1, ruler_viewport_rect.bottom()),
                );
                rp.rect_filled(
                    bracket,
                    0.0,
                    egui::Color32::from_rgba_unmultiplied(250, 194, 72, 42),
                );
                rp.line_segment(
                    [
                        egui::pos2(lx0, ruler_viewport_rect.top() + 1.0),
                        egui::pos2(lx1, ruler_viewport_rect.top() + 1.0),
                    ],
                    egui::Stroke::new(3.0, egui::Color32::from_rgb(250, 194, 72)),
                );
            }

            for beat in visible_beats(
                ruler_origin_x,
                ruler_viewport_rect,
                self.pixels_per_beat,
                canvas_beats,
                beat_stride,
            ) {
                let x = ruler_origin_x + (beat as f32) * self.pixels_per_beat;
                let is_bar = beat.is_multiple_of(beats_per_bar);
                let tick_top = if is_bar {
                    ruler_viewport_rect.top()
                } else {
                    ruler_viewport_rect.center().y
                };
                rp.line_segment(
                    [
                        egui::pos2(x, tick_top),
                        egui::pos2(x, ruler_viewport_rect.bottom()),
                    ],
                    egui::Stroke::new(
                        if is_bar { 1.5 } else { 1.0 },
                        if is_bar {
                            egui::Color32::from_rgb(108, 122, 144)
                        } else {
                            egui::Color32::from_rgb(56, 64, 78)
                        },
                    ),
                );
                if is_bar
                    && beat < canvas_beats
                    && (beat / beats_per_bar).is_multiple_of(label_stride)
                {
                    let bar_num = (beat / beats_per_bar) + 1;
                    rp.text(
                        egui::pos2(x + 4.0, ruler_viewport_rect.top() + 4.0),
                        egui::Align2::LEFT_TOP,
                        format!("{bar_num}"),
                        egui::FontId::monospace(10.5),
                        egui::Color32::from_rgb(192, 204, 220),
                    );
                }
            }

            let ruler_playhead_x = ruler_origin_x + (playhead_tick as f32) * px_per_tick;
            if ruler_playhead_x >= ruler_viewport_rect.left()
                && ruler_playhead_x <= ruler_viewport_rect.right()
            {
                rp.line_segment(
                    [
                        egui::pos2(ruler_playhead_x, ruler_viewport_rect.top()),
                        egui::pos2(ruler_playhead_x, ruler_viewport_rect.bottom()),
                    ],
                    egui::Stroke::new(2.0, egui::Color32::from_rgb(110, 232, 255)),
                );
            }
        }

        // Delete selected MIDI or audio clip on Delete/Backspace when timeline has exclusive focus.
        if *editor_focus == EditorFocus::Timeline
            && !ui.ctx().egui_wants_keyboard_input()
            && ui.input(|i| i.key_pressed(egui::Key::Delete) || i.key_pressed(egui::Key::Backspace))
            && let (Some(tid), Some(sel)) = (*selected_track_id, *selected_clip)
        {
            let deleted = match sel {
                SelectedClip::Midi(cid) => {
                    if project.delete_clip(tid, cid) {
                        out.sequence_dirty = true;
                        true
                    } else {
                        false
                    }
                }
                SelectedClip::Audio(cid) => {
                    if project.delete_audio_clip(tid, cid) {
                        out.audio_clips_dirty = true;
                        true
                    } else {
                        false
                    }
                }
            };
            if deleted {
                *selected_clip = first_clip_on_track(project, tid);
                out.discrete_edited = true;
            }
        }

        out.gesture_active = matches!(
            self.drag,
            TimelineDrag::MovingClip { .. }
                | TimelineDrag::ResizingClip { .. }
                | TimelineDrag::MovingAudioClip { .. }
                | TimelineDrag::ResizingAudioClip { .. }
        );

        out
    }
}

/// Renders downsampled min/max waveform peak columns inside `rect` without scanning PCM samples.
pub fn draw_waveform_peaks(
    painter: &egui::Painter,
    rect: egui::Rect,
    peaks: &[(f32, f32)],
    start_frac: f64,
    span_frac: f64,
    gain: f32,
    color: egui::Color32,
) {
    if peaks.is_empty() || rect.width() < 2.0 || rect.height() < 2.0 {
        return;
    }

    let mid_y = rect.center().y;
    let half_h = (rect.height() * 0.48).max(1.0);
    let cols = (rect.width() / 2.0).round().clamp(4.0, 512.0) as usize;
    let dx = rect.width() / (cols as f32);
    let n_bins = peaks.len();
    let gain_scale = gain.clamp(0.0, 2.0);

    painter.line_segment(
        [
            egui::pos2(rect.left(), mid_y),
            egui::pos2(rect.right(), mid_y),
        ],
        egui::Stroke::new(0.6, color.linear_multiply(0.35)),
    );

    for col in 0..cols {
        let u0 = (col as f64) / (cols as f64);
        let u1 = ((col + 1) as f64) / (cols as f64);
        let f0 = start_frac + u0 * span_frac;
        let f1 = start_frac + u1 * span_frac;
        if f0 >= 1.0 {
            continue;
        }
        let b0 = ((f0 * n_bins as f64).floor() as usize).min(n_bins - 1);
        let b1 = ((f1.min(1.0) * n_bins as f64).ceil() as usize)
            .max(b0 + 1)
            .min(n_bins);

        let mut lo = f32::INFINITY;
        let mut hi = f32::NEG_INFINITY;
        for &(bin_lo, bin_hi) in &peaks[b0..b1] {
            lo = lo.min(bin_lo);
            hi = hi.max(bin_hi);
        }
        if !lo.is_finite() || !hi.is_finite() {
            continue;
        }
        let y_top =
            (mid_y - (hi * gain_scale).clamp(-1.0, 1.0) * half_h).clamp(rect.top(), rect.bottom());
        let y_bot =
            (mid_y - (lo * gain_scale).clamp(-1.0, 1.0) * half_h).clamp(rect.top(), rect.bottom());
        let x = rect.left() + (col as f32 + 0.5) * dx;
        painter.line_segment(
            [egui::pos2(x, y_top), egui::pos2(x, y_bot.max(y_top + 1.0))],
            egui::Stroke::new(1.5, color),
        );
    }
}

fn first_clip_on_track(project: &Project, track_id: u64) -> Option<SelectedClip> {
    let track = project.track(track_id)?;
    track
        .clips
        .first()
        .map(|c| SelectedClip::Midi(c.id))
        .or_else(|| track.audio_clips.first().map(|c| SelectedClip::Audio(c.id)))
}

fn visible_beats(
    origin: f32,
    viewport: egui::Rect,
    pixels_per_beat: f32,
    last_beat: u32,
    stride: u32,
) -> impl Iterator<Item = u32> {
    let first = ((viewport.left() - origin - 40.0) / pixels_per_beat).floor() as u32;
    let last = ((viewport.right() - origin) / pixels_per_beat).ceil() as u32;
    (first / stride * stride..=last.min(last_beat)).step_by(stride as usize)
}

fn clip_rect(
    lane_rect: egui::Rect,
    start_tick: u64,
    length_ticks: u64,
    px_per_tick: f32,
) -> egui::Rect {
    let x0 = lane_rect.left() + (start_tick as f32) * px_per_tick;
    let w = ((length_ticks as f32) * px_per_tick).max(10.0);
    egui::Rect::from_min_max(
        egui::pos2(x0, lane_rect.top() + 3.0),
        egui::pos2(x0 + w, lane_rect.bottom() - 3.0),
    )
}

fn find_any_clip_hit(
    track: &daw_core::Track,
    lane_rect: egui::Rect,
    px_per_tick: f32,
    pos: egui::Pos2,
) -> Option<(SelectedClip, u64, bool)> {
    // Match visual z-order: Audio clips draw above MIDI clips.
    for ac in track.audio_clips.iter().rev() {
        let cr = clip_rect(lane_rect, ac.start_tick, ac.length_ticks, px_per_tick);
        if cr.contains(pos) {
            let is_resize = clip_trim_rect(cr).contains(pos);
            return Some((SelectedClip::Audio(ac.id), ac.start_tick, is_resize));
        }
    }
    for clip in track.clips.iter().rev() {
        let cr = clip_rect(lane_rect, clip.start_tick, clip.length_ticks, px_per_tick);
        if cr.contains(pos) {
            let is_resize = clip_trim_rect(cr).contains(pos);
            return Some((SelectedClip::Midi(clip.id), clip.start_tick, is_resize));
        }
    }
    None
}

fn clip_trim_rect(clip: egui::Rect) -> egui::Rect {
    let width = (clip.width() * 0.35).clamp(4.0, 8.0);
    egui::Rect::from_min_max(egui::pos2(clip.right() - width, clip.top()), clip.max)
}

fn paint_clip_trim_handle(painter: &egui::Painter, clip: egui::Rect) {
    let handle = clip_trim_rect(clip);
    let grip = egui::Rect::from_center_size(
        egui::pos2(handle.center().x, handle.bottom() - 9.0),
        egui::vec2(2.0, 9.0),
    );
    painter.rect_filled(grip, 1.0, egui::Color32::from_white_alpha(190));
}
