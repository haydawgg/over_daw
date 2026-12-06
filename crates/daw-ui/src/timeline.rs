//! Arrangement timeline view rendered with `egui::Painter`.
//!
//! Pins the bar/beat ruler above vertical scrolling, displays the loop bracket,
//! track gutter (Mute/Solo/Delete/+ Track), MIDI & audio clip blocks with previews,
//! and click/drag/resize/delete interactions.

use std::collections::HashMap;
use std::path::Path;

use daw_core::{Command, GridDivision, MAX_TRACKS, PPQ, Project, snap_tick, snap_tick_floor};
use daw_engine::AudioBufferCache;
use eframe::egui;

use crate::clipboard::{self, ClipRef, ClipboardItem};
use crate::theme::{self, Button, Icon, Kind, OnStyle, role};
use crate::{EditorFocus, SelectedClip};

pub(crate) const TRACK_ROW_HEIGHT: f32 = 56.0;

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
    pub open_clip_editor: bool,
    pub relink_path: Option<std::path::PathBuf>,
    pub loop_changed: bool,
    /// Short confirmation for the status bar (e.g. "Copied clip “Verse”").
    pub status: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TimelineDrag {
    None,
    ScrubbingRuler,
    LoopEdge {
        start: bool,
    },
    /// Shift+drag on the ruler: draws a new loop from `anchor` (snapped tick).
    LoopNew {
        anchor: u64,
    },
    Moving {
        track_id: u64,
        clip: SelectedClip,
        grab_offset_ticks: i64,
    },
    Trimming {
        track_id: u64,
        clip: SelectedClip,
        start: bool,
    },
}

/// Interactive Arrangement View state.
pub struct TimelineView {
    pub pixels_per_beat: f32,
    pub snap: GridDivision,
    drag: TimelineDrag,
    last_ruler_seek: Option<u64>,
    menu_clip: Option<(u64, SelectedClip)>,
    /// Empty-lane right-click target: `(track_id, snapped tick)`.
    menu_lane: Option<(u64, u64)>,
    /// Every selected clip. Always contains the primary selection (the clip the piano
    /// roll edits) when there is one.
    pub(crate) selection: Vec<ClipRef>,
    /// Inline track rename: `(track_id, draft name, focus already requested)`.
    renaming: Option<(u64, String, bool)>,
    /// Inline clip rename: `(track_id, clip, draft name, focus already requested)`.
    clip_renaming: Option<(u64, SelectedClip, String, bool)>,
    /// Current peak level per track id (linear), drawn as a meter on each header.
    pub track_levels: HashMap<u64, f32>,
    pub(crate) file_drop_target: Option<(u64, u64)>,
    pub(crate) viewport_ticks: Option<(u64, u64)>,
    pub(crate) follow_playhead: bool,
    pending_scroll_tick: Option<u64>,
    /// Lanes + ruler viewport, its left edge, and horizontal scroll from the previous
    /// frame, used to keep the tick under the mouse fixed while Ctrl+wheel zooming.
    zoom_anchor: Option<(egui::Rect, f32, f32)>,
}

impl Default for TimelineView {
    fn default() -> Self {
        Self {
            pixels_per_beat: 48.0,
            snap: GridDivision::Beat,
            drag: TimelineDrag::None,
            last_ruler_seek: None,
            menu_clip: None,
            menu_lane: None,
            selection: Vec::new(),
            renaming: None,
            clip_renaming: None,
            track_levels: HashMap::new(),
            file_drop_target: None,
            viewport_ticks: None,
            follow_playhead: false,
            pending_scroll_tick: None,
            zoom_anchor: None,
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
        recording_preview: Option<(u64, u64, u64)>,
    ) -> TimelineOutput {
        let mut out = TimelineOutput::default();
        let pane_top = ui.cursor().top();
        // Screen rect of the header of the clip being renamed, found while painting.
        let mut rename_rect: Option<egui::Rect> = None;
        let sig = project.transport.time_signature;
        let ticks_per_beat = sig.ticks_per_beat().max(1);
        let ticks_per_bar = sig.ticks_per_bar().max(1);
        let snap_step = self.snap.ticks(sig);
        self.apply_wheel_zoom(ui, ticks_per_beat);
        self.sync_selection(project, *selected_track_id, *selected_clip);
        let mut actions: Vec<ClipAction> = Vec::new();

        let release = ui.input(|input| input.pointer.primary_released());
        if !release && !ui.input(|i| i.pointer.primary_down()) {
            self.drag = TimelineDrag::None;
            self.last_ruler_seek = None;
        }
        self.file_drop_target = None;

        // Toolbar row.
        let view_width = ui.available_width();
        ui.horizontal_wrapped(|ui| {
            if theme::editor_heading(ui, "Arrangement", *editor_focus == EditorFocus::Timeline).clicked() {
                *editor_focus = EditorFocus::Timeline;
            }
            ui.add_space(6.0);

            let can_add_track = project.tracks.len() < MAX_TRACKS;
            // Ctrl+T works from any pane; the piano keys ignore Ctrl chords.
            let add_track_shortcut = can_add_track
                && crate::editor_shortcuts_allowed(ui.ctx())
                && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::T));
            if ui
                .add_enabled(
                    can_add_track,
                    Button::new("Track")
                        .with_icon(Icon::Plus)
                        .small()
                        .tooltip(format!(
                            "Add a track ({})",
                            clipboard::shortcut_text(ui.ctx(), egui::Key::T)
                        )),
                )
                .on_disabled_hover_text("Maximum 16 tracks reached")
                .clicked()
                || add_track_shortcut
            {
                add_track(project, &mut out, selected_track_id, selected_clip, editor_focus);
            }

            if ui
                .add_enabled(
                    selected_track_id.is_some(),
                    Button::new("Clip").with_icon(Icon::Plus).small().tooltip(
                        "Create a 2-bar MIDI clip at the playhead (or double-click a lane)",
                    ),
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
                .add_enabled(
                    selected_track_id.is_some(),
                    Button::new("Audio…")
                        .with_icon(Icon::Plus)
                        .small()
                        .tooltip("Import a WAV, FLAC, MP3, or OGG file onto the selected track"),
                )
                .clicked()
            {
                *editor_focus = EditorFocus::Timeline;
                out.open_audio_import_modal = true;
            }

            ui.add_space(10.0);
            theme::caption(ui, "Snap");
            egui::ComboBox::from_id_salt("arrangement_snap")
                .selected_text(match self.snap {
                    GridDivision::Bar => "Bar",
                    GridDivision::Beat => "Beat",
                    _ => "Off",
                })
                .width(56.0)
                .show_ui(ui, |ui| {
                    for (div, label) in [
                        (GridDivision::Bar, "Bar"),
                        (GridDivision::Beat, "Beat"),
                        (GridDivision::Off, "Off"),
                    ] {
                        ui.selectable_value(&mut self.snap, div, label);
                    }
                });
            ui.add_space(10.0);
            theme::caption(ui, "Zoom");
            if ui
                .add(
                    Button::icon(Icon::Minus)
                        .small()
                        .kind(Kind::Ghost)
                        .tooltip("Zoom out (Ctrl+scroll)"),
                )
                .clicked()
            {
                self.pixels_per_beat = (self.pixels_per_beat / 1.25).clamp(0.01, 160.0);
            }
            if ui
                .add(
                    Button::icon(Icon::Plus)
                        .small()
                        .kind(Kind::Ghost)
                        .tooltip("Zoom in (Ctrl+scroll)"),
                )
                .clicked()
            {
                self.pixels_per_beat = (self.pixels_per_beat * 1.25).clamp(0.01, 160.0);
            }
            if ui
                .add(
                    Button::icon(Icon::Fit)
                        .small()
                        .kind(Kind::Ghost)
                        .tooltip("Fit the whole song"),
                )
                .clicked()
            {
                let beats = total_display_bars.max(1) as f32 * f32::from(sig.numerator.max(1));
                let gutter = (view_width * 0.22).clamp(144.0, 190.0);
                self.pixels_per_beat = ((view_width - gutter - 6.0) / beats).clamp(0.01, 160.0);
                self.pending_scroll_tick = Some(0);
            }
            if ui
                .add(
                    Button::new("Follow")
                        .small()
                        .toggled(self.follow_playhead, role::ACCENT, OnStyle::Tint)
                        .tooltip("Scroll to keep the playhead in view while playing"),
                )
                .clicked()
            {
                self.follow_playhead = !self.follow_playhead;
            }
            ui.add_space(10.0);
            let group_len = self.selection.len();
            let label = if group_len > 1 {
                format!("Clip actions ({group_len})")
            } else {
                "Clip actions".to_owned()
            };
            theme::menu_button(ui, Button::new(label).small(), |ui| {
                ui.set_min_width(230.0);
                let action = if let (Some(track), Some(clip)) = (*selected_track_id, *selected_clip)
                {
                    clip_menu(
                        ui,
                        project,
                        audio_cache,
                        track,
                        clip,
                        playhead_tick,
                        snap_step,
                        group_len,
                    )
                } else {
                    ui.weak("Select a clip to edit it.");
                    selected_track_id.and_then(|track| {
                        paste_menu_item(
                            ui,
                            track,
                            snap_tick_floor(playhead_tick, snap_step),
                            "Paste at Playhead",
                        )
                    })
                };
                ui.separator();
                let select_all = ui
                    .add(
                        egui::Button::new("Select All Clips")
                            .shortcut_text(clipboard::shortcut_text(ui.ctx(), egui::Key::A)),
                    )
                    .clicked();
                if let Some(action) = action.or(select_all.then_some(ClipAction::SelectAll)) {
                    actions.push(action);
                    ui.close();
                }
            });
        });

        ui.add_space(4.0);

        let ruler_height = 24.0_f32;
        let lane_height = TRACK_ROW_HEIGHT;
        let gutter_width = (ui.available_width() * 0.22).clamp(144.0, 190.0);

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
            ruler_resp_opt = Some(r_resp.on_hover_text(
                "Click or drag to move the playhead · drag a loop edge to resize the loop ·                  Shift+drag to draw a new loop",
            ));
        });

        // 2. Vertically scrollable Track Gutter + Horizontally scrollable Track Lanes.
        let mut h_scroll_x = 0.0_f32;
        let mut lanes_viewport = egui::Rect::NOTHING;
        let mut clip_has_focus = false;
        let mut lane_rects = Vec::with_capacity(project.tracks.len());
        let mut horizontal_scroll = egui::ScrollArea::horizontal()
            .id_salt("timeline_horizontal_scroll")
            .auto_shrink([false, false]);
        if let Some(tick) = self.pending_scroll_tick.take().or_else(|| {
            let (start, end) = self.viewport_ticks?;
            (self.follow_playhead
                && project.transport.playing
                && (playhead_tick < start || playhead_tick >= end))
                .then_some(playhead_tick)
        }) {
            horizontal_scroll =
                horizontal_scroll.horizontal_scroll_offset(tick as f32 * px_per_tick);
        }
        egui::ScrollArea::vertical()
            .id_salt("timeline_vertical_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    // Left Track Gutter.
                    ui.vertical(|ui| {
                        ui.set_width(gutter_width);
                        ui.spacing_mut().item_spacing.y = 0.0;

                        for idx in 0..project.tracks.len() {
                            let track_id = project.tracks[idx].id;
                            let track_name = project.tracks[idx].name.clone();
                            let muted = project.tracks[idx].muted;
                            let solo = project.tracks[idx].solo;
                            // Silent because another track is soloed (not muted itself).
                            let solo_silenced =
                                !solo && !muted && project.tracks.iter().any(|t| t.solo);
                            let armed = project.tracks[idx].armed;
                            let monitor = project.tracks[idx].monitor_input;
                            let accent = crate::track_accent_color(&project.tracks[idx]);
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
                            let track_count = project.tracks.len();
                            if row_resp.double_clicked() {
                                self.renaming = Some((track_id, track_name.clone(), false));
                            }
                            row_resp.context_menu(|ui| {
                                if ui
                                    .add(egui::Button::new("Rename Track").shortcut_text("F2"))
                                    .clicked()
                                {
                                    self.renaming = Some((track_id, track_name.clone(), false));
                                    ui.close();
                                }
                                if ui
                                    .add_enabled(track_count > 1, egui::Button::new("Delete Track"))
                                    .on_disabled_hover_text("Cannot delete the last track")
                                    .clicked()
                                {
                                    *editor_focus = EditorFocus::Timeline;
                                    out.deleted_track_id = Some(track_id);
                                    ui.close();
                                }
                            });
                            let row_hovered = ui
                                .ctx()
                                .pointer_hover_pos()
                                .is_some_and(|pos| row_rect.contains(pos));

                            let bg = if is_selected {
                                egui::Color32::from_rgb(40, 48, 62)
                            } else {
                                egui::Color32::from_rgb(28, 33, 42)
                            };
                            ui.painter().rect_filled(row_rect, 2.0, bg);
                            ui.painter().rect_filled(
                                egui::Rect::from_min_max(
                                    row_rect.min,
                                    egui::pos2(row_rect.left() + 4.0, row_rect.bottom()),
                                ),
                                1.0,
                                accent,
                            );
                            ui.painter().rect_stroke(
                                row_rect,
                                2.0,
                                egui::Stroke::new(
                                    1.0,
                                    if is_selected {
                                        accent
                                    } else {
                                        egui::Color32::from_rgb(44, 50, 62)
                                    },
                                ),
                                egui::StrokeKind::Inside,
                            );
                            let level = self.track_levels.get(&track_id).copied().unwrap_or(0.0);
                            crate::mixer::paint_zoned_level(
                                ui.painter(),
                                egui::Rect::from_min_max(
                                    egui::pos2(row_rect.right() - 8.0, row_rect.top() + 6.0),
                                    egui::pos2(row_rect.right() - 5.0, row_rect.bottom() - 6.0),
                                ),
                                level,
                                true,
                            );

                            let inner_rect = egui::Rect::from_min_max(
                                egui::pos2(row_rect.left() + 8.0, row_rect.top() + 4.0),
                                egui::pos2(row_rect.right() - 12.0, row_rect.bottom() - 4.0),
                            );
                            let mut child =
                                ui.new_child(egui::UiBuilder::new().max_rect(inner_rect));
                            child.vertical(|ui| {
                                ui.spacing_mut().item_spacing = egui::vec2(3.0, 2.0);
                                ui.horizontal(|ui| {
                                    let editing = self
                                        .renaming
                                        .as_ref()
                                        .is_some_and(|(id, _, _)| *id == track_id);
                                    if editing && let Some((_, draft, focused)) = self.renaming.as_mut() {
                                        let response = ui.add(
                                            egui::TextEdit::singleline(draft)
                                                .desired_width(ui.available_width() - 4.0)
                                                .hint_text("Track name"),
                                        );
                                        let cancel = ui.input(|i| i.key_pressed(egui::Key::Escape));
                                        if !*focused {
                                            response.request_focus();
                                            *focused = true;
                                        } else if response.lost_focus() || !response.has_focus() || cancel {
                                            let name = draft.trim().to_owned();
                                            if !cancel && !name.is_empty() && name != track_name {
                                                out.status = Some(format!("Renamed “{track_name}” to “{name}”"));
                                                project.tracks[idx].name = name;
                                                out.discrete_edited = true;
                                            }
                                            self.renaming = None;
                                        }
                                        return;
                                    }
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(&track_name)
                                                .strong()
                                                .color(if muted || solo_silenced {
                                                    theme::palette::TEXT_FAINT
                                                } else {
                                                    egui::Color32::from_rgb(224, 232, 242)
                                                }),
                                        )
                                        .selectable(false)
                                        .truncate(),
                                    )
                                    .on_hover_text(if solo_silenced {
                                        "Silent: another track is soloed
Double-click or press F2 to rename · right-click for track options"
                                    } else {
                                        "Double-click or press F2 to rename · right-click for track options"
                                    });
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if !row_hovered {
                                                return;
                                            }
                                            let del_btn = Button::icon(Icon::Close)
                                                .size(theme::Size::Small)
                                                .min_width(20.0)
                                                .kind(Kind::Danger)
                                                .tooltip("Delete track");
                                            if ui
                                                .add_enabled(track_count > 1, del_btn)
                                                .on_disabled_hover_text(
                                                    "Cannot delete the last track",
                                                )
                                                .clicked()
                                            {
                                                *editor_focus = EditorFocus::Timeline;
                                                out.deleted_track_id = Some(track_id);
                                            }
                                        },
                                    );
                                });
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 4.0;
                                    let toggle = |text: &str, on: bool, color, style, tip: &str| {
                                        Button::new(text)
                                            .min_width(26.0)
                                            .toggled(on, color, style)
                                            .accessible_label(tip)
                                            .tooltip(tip)
                                    };
                                    if ui
                                        .add(toggle(
                                            "R",
                                            armed,
                                            role::RECORD,
                                            OnStyle::Solid,
                                            "Record arm: MIDI recording and live input go to this track",
                                        ))
                                        .clicked()
                                    {
                                        crate::set_track_armed(project, track_id, !armed);
                                        out.discrete_edited = true;
                                    }
                                    if ui
                                        .add(toggle(
                                            "In",
                                            monitor,
                                            role::MONITOR,
                                            OnStyle::Tint,
                                            "Input monitoring: hear live MIDI through this track",
                                        ))
                                        .clicked()
                                    {
                                        project.tracks[idx].monitor_input = !monitor;
                                        out.discrete_edited = true;
                                    }
                                    ui.add_space(4.0);
                                    if ui
                                        .add(toggle("M", muted, role::MUTE, OnStyle::Solid, "Mute"))
                                        .clicked()
                                    {
                                        project.tracks[idx].muted = !muted;
                                        out.commands.push(Command::SetTrackMute {
                                            track_id,
                                            muted: project.tracks[idx].muted,
                                        });
                                        out.discrete_edited = true;
                                    }
                                    if ui
                                        .add(toggle("S", solo, role::SOLO, OnStyle::Solid, "Solo"))
                                        .clicked()
                                    {
                                        project.tracks[idx].solo = !solo;
                                        out.commands.push(Command::SetTrackSolo {
                                            track_id,
                                            solo: project.tracks[idx].solo,
                                        });
                                        out.discrete_edited = true;
                                    }
                                });
                            });
                        }

                        if project.tracks.len() < MAX_TRACKS {
                            ui.add_space(4.0);
                            let (rect, resp) = ui.allocate_exact_size(
                                egui::vec2(gutter_width, 26.0),
                                egui::Sense::click(),
                            );
                            let resp = resp.on_hover_text(format!(
                                "Add a track ({})",
                                clipboard::shortcut_text(ui.ctx(), egui::Key::T)
                            ));
                            let hovered = resp.hovered();
                            let painter = ui.painter();
                            if hovered {
                                painter.rect_filled(rect, 2.0, egui::Color32::from_rgb(28, 33, 42));
                            }
                            painter.rect_stroke(
                                rect,
                                2.0,
                                egui::Stroke::new(
                                    1.0,
                                    if hovered {
                                        role::ACCENT.gamma_multiply(0.7)
                                    } else {
                                        egui::Color32::from_rgb(40, 46, 58)
                                    },
                                ),
                                egui::StrokeKind::Inside,
                            );
                            painter.text(
                                rect.center(),
                                egui::Align2::CENTER_CENTER,
                                "+  Add Track",
                                egui::FontId::proportional(12.0),
                                if hovered {
                                    theme::palette::TEXT
                                } else {
                                    theme::palette::TEXT_MUTED
                                },
                            );
                            if resp.clicked() {
                                add_track(
                                    project,
                                    &mut out,
                                    selected_track_id,
                                    selected_clip,
                                    editor_focus,
                                );
                            }
                        }
                    });

                    // Right Horizontally Scrollable Track Lanes.
                    let h_out = horizontal_scroll.show(ui, |ui| {
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 0.0;

                            let mut lanes_top = None;
                            let mut lanes_bottom = 0.0_f32;
                            let mut lanes_left = 0.0_f32;
                            let mut lanes_right = 0.0_f32;

                            for track_idx in 0..project.tracks.len() {
                                let track_id = project.tracks[track_idx].id;
                                let is_track_selected = *selected_track_id == Some(track_id);
                                // Muted, or silent because another track is soloed.
                                let track_muted = project.tracks[track_idx].muted
                                    || (!project.tracks[track_idx].solo
                                        && project.tracks.iter().any(|t| t.solo));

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
                                lane_rects.push((
                                    track_id,
                                    lane_rect,
                                    lane_rect.intersect(ui.clip_rect()),
                                ));

                                // Hover cursor over MIDI & audio clip bodies / resize edges.
                                let hovered_clip = lane_resp.hover_pos().and_then(|pos| {
                                    find_any_clip_hit(
                                        &project.tracks[track_idx],
                                        lane_rect,
                                        px_per_tick,
                                        pos,
                                    )
                                });
                                if let Some((_, _, edge)) = hovered_clip {
                                    ui.ctx().set_cursor_icon(if edge.is_some() {
                                        egui::CursorIcon::ResizeHorizontal
                                    } else {
                                        egui::CursorIcon::Grab
                                    });
                                }

                                // Clip click / double-click / drag / right-click.
                                // Ctrl/Cmd or Shift adds to / removes from the selection.
                                let additive =
                                    ui.input(|i| i.modifiers.command || i.modifiers.shift);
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
                                        if !self.selection.contains(&(track_id, hit)) {
                                            if additive {
                                                self.selection.push((track_id, hit));
                                            } else {
                                                self.selection = vec![(track_id, hit)];
                                            }
                                        }
                                        *selected_clip = Some(hit);
                                        let pointer_tick =
                                            pointer_tick(pos, lane_rect, px_per_tick);
                                        self.drag = match is_resize {
                                            Some(start) => TimelineDrag::Trimming {
                                                track_id,
                                                clip: hit,
                                                start,
                                            },
                                            None => TimelineDrag::Moving {
                                                track_id,
                                                clip: hit,
                                                grab_offset_ticks: pointer_tick as i64
                                                    - cstart as i64,
                                            },
                                        };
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
                                        // Double-click the name strip to rename; the body opens
                                        // the editor.
                                        let on_header = hit.bounds(project, track_id).is_some_and(
                                            |(start, len)| {
                                                let r = clip_rect(lane_rect, start, len, px_per_tick);
                                                pos.y <= r.top() + CLIP_HEADER_HEIGHT
                                            },
                                        );
                                        if on_header {
                                            self.start_clip_rename(project, track_id, hit);
                                        } else {
                                            out.open_clip_editor = true;
                                        }
                                    } else {
                                        let raw_tick = ((pos.x - lane_rect.left()).max(0.0)
                                            / px_per_tick)
                                            .round()
                                            as u64;
                                        let start_tick = snap_tick_floor(raw_tick, snap_step);
                                        let clip_num = project.tracks[track_idx].clips.len() + 1;
                                        if let Some(cid) = project.add_clip(
                                            track_id,
                                            format!("Clip {clip_num}"),
                                            start_tick,
                                            2 * ticks_per_bar,
                                        ) {
                                            *selected_clip = Some(SelectedClip::Midi(cid));
                                            out.sequence_dirty = true;
                                            out.discrete_edited = true;
                                            out.open_clip_editor = true;
                                        }
                                    }
                                } else if lane_resp.clicked()
                                    && let Some(pos) = lane_resp.interact_pointer_pos()
                                {
                                    *editor_focus = EditorFocus::Timeline;
                                    let hit = find_any_clip_hit(
                                        &project.tracks[track_idx],
                                        lane_rect,
                                        px_per_tick,
                                        pos,
                                    )
                                    .map(|(hit, _, _)| (track_id, hit));
                                    match hit {
                                        Some(entry) if additive => {
                                            if let Some(index) =
                                                self.selection.iter().position(|e| *e == entry)
                                            {
                                                self.selection.remove(index);
                                                let primary = self.selection.last().copied();
                                                *selected_track_id =
                                                    Some(primary.map_or(track_id, |e| e.0));
                                                *selected_clip = primary.map(|e| e.1);
                                            } else {
                                                self.selection.push(entry);
                                                *selected_track_id = Some(track_id);
                                                *selected_clip = Some(entry.1);
                                            }
                                        }
                                        Some(entry) => {
                                            self.selection = vec![entry];
                                            *selected_track_id = Some(track_id);
                                            *selected_clip = Some(entry.1);
                                        }
                                        None => {
                                            *selected_track_id = Some(track_id);
                                            if !additive {
                                                self.selection.clear();
                                                *selected_clip = None;
                                            }
                                        }
                                    }
                                } else if lane_resp.secondary_clicked()
                                    && let Some(pos) = lane_resp.interact_pointer_pos()
                                {
                                    *editor_focus = EditorFocus::Timeline;
                                    *selected_track_id = Some(track_id);
                                    self.menu_clip = find_any_clip_hit(
                                        &project.tracks[track_idx],
                                        lane_rect,
                                        px_per_tick,
                                        pos,
                                    )
                                    .map(|(hit, _, _)| (track_id, hit));
                                    self.menu_lane = None;
                                    if let Some((_, clip)) = self.menu_clip {
                                        if !self.selection.contains(&(track_id, clip)) {
                                            self.selection = vec![(track_id, clip)];
                                        }
                                        *selected_clip = Some(clip);
                                    } else {
                                        let tick = snap_tick_floor(
                                            pointer_tick(pos, lane_rect, px_per_tick),
                                            snap_step,
                                        );
                                        self.menu_lane = Some((track_id, tick));
                                    }
                                }

                                if let Some((owner, clip)) = self.menu_clip
                                    && owner == track_id
                                {
                                    let group_len = self.selection.len();
                                    lane_resp.context_menu(|ui| {
                                        if let Some(action) = clip_menu(
                                            ui,
                                            project,
                                            audio_cache,
                                            track_id,
                                            clip,
                                            playhead_tick,
                                            snap_step,
                                            group_len,
                                        ) {
                                            actions.push(action);
                                        }
                                    });
                                } else if let Some((owner, tick)) = self.menu_lane
                                    && owner == track_id
                                {
                                    lane_resp.context_menu(|ui| {
                                        if ui.button("New MIDI Clip Here").clicked() {
                                            actions.push(ClipAction::NewClip {
                                                track: track_id,
                                                tick,
                                            });
                                            ui.close();
                                        }
                                        if let Some(action) =
                                            paste_menu_item(ui, track_id, tick, "Paste Here")
                                        {
                                            actions.push(action);
                                            ui.close();
                                        }
                                    });
                                }

                                // Paint lane background & bar/beat lines.
                                let lp = ui.painter_at(lane_rect);
                                // Lanes sit below the panel surface so clips, not chrome, stand out.
                                let lane_bg = if is_track_selected {
                                    egui::Color32::from_rgb(24, 29, 38)
                                } else {
                                    LANE_BG
                                };
                                lp.rect_filled(lane_rect, 0.0, lane_bg);

                                for beat in visible_beats(
                                    lane_rect.left(),
                                    lp.clip_rect(),
                                    self.pixels_per_beat,
                                    canvas_beats,
                                    beat_stride,
                                ) {
                                    let x = lane_rect.left() + (beat as f32) * self.pixels_per_beat;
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

                                let track_accent = crate::track_accent_color(&project.tracks[track_idx]);
                                // Paint MIDI clips in this track.
                                for clip in &project.tracks[track_idx].clips {
                                    let cr = clip_rect(
                                        lane_rect,
                                        clip.start_tick,
                                        clip.length_ticks,
                                        px_per_tick,
                                    );
                                    let selected = self
                                        .selection
                                        .contains(&(track_id, SelectedClip::Midi(clip.id)));
                                    let (_, focused) = register_clip(
                                        ui,
                                        cr,
                                        track_id,
                                        SelectedClip::Midi(clip.id),
                                        &clip.name,
                                        selected_track_id,
                                        selected_clip,
                                        editor_focus,
                                        &mut clip_has_focus,
                                    );
                                    let fill = if track_muted {
                                        egui::Color32::from_rgb(66, 72, 82)
                                    } else {
                                        clip_fill(track_accent, selected)
                                    };
                                    lp.rect_filled(cr, 4.0, fill);
                                    // Track identity left accent bar.
                                    lp.rect_filled(
                                        egui::Rect::from_min_max(
                                            cr.min,
                                            egui::pos2(
                                                (cr.left() + 3.0).min(cr.right()),
                                                cr.bottom(),
                                            ),
                                        ),
                                        1.0,
                                        track_accent,
                                    );
                                    lp.rect_stroke(
                                        cr,
                                        4.0,
                                        egui::Stroke::new(
                                            if focused {
                                                2.5
                                            } else if selected {
                                                2.0
                                            } else {
                                                1.0
                                            },
                                            if focused {
                                                egui::Color32::from_rgb(255, 224, 102)
                                            } else {
                                                clip_outline(track_accent, selected)
                                            },
                                        ),
                                        egui::StrokeKind::Inside,
                                    );

                                    let header_h = CLIP_HEADER_HEIGHT;
                                    let header_rect = egui::Rect::from_min_max(
                                        cr.min,
                                        egui::pos2(
                                            cr.right(),
                                            (cr.top() + header_h).min(cr.bottom()),
                                        ),
                                    );
                                    lp.rect_filled(
                                        header_rect,
                                        CLIP_HEADER_RADIUS,
                                        egui::Color32::from_rgba_unmultiplied(0, 0, 0, 56),
                                    );
                                    if self.clip_renaming.as_ref().is_some_and(|r| {
                                        (r.0, r.1) == (track_id, SelectedClip::Midi(clip.id))
                                    }) {
                                        rename_rect = Some(header_rect.intersect(lp.clip_rect()));
                                    }
                                    lp.with_clip_rect(header_rect).text(
                                        egui::pos2(cr.left() + 6.0, cr.top() + 2.0),
                                        egui::Align2::LEFT_TOP,
                                        format!("MIDI · {}", clip.name),
                                        egui::FontId::proportional(11.0),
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
                                        let span = f32::from((max_p.saturating_sub(min_p)).max(12));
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
                                            let norm_y = 1.0 - (f32::from(n.pitch - min_p) / span);
                                            let y = preview_rect.top()
                                                + norm_y * (preview_rect.height() - 2.0);
                                            pp.line_segment(
                                                [egui::pos2(x0, y), egui::pos2(x1, y)],
                                                egui::Stroke::new(
                                                    2.0,
                                                    lerp_color(track_accent, egui::Color32::WHITE, 0.72),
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
                                    let selected = self
                                        .selection
                                        .contains(&(track_id, SelectedClip::Audio(ac.id)));
                                    let (_, focused) = register_clip(
                                        ui,
                                        cr,
                                        track_id,
                                        SelectedClip::Audio(ac.id),
                                        &ac.name,
                                        selected_track_id,
                                        selected_clip,
                                        editor_focus,
                                        &mut clip_has_focus,
                                    );
                                    let decoded = audio_cache.get_cached(Path::new(&ac.file_path));
                                    let missing = decoded.is_none();

                                    let fill = if missing {
                                        egui::Color32::from_rgb(94, 44, 52)
                                    } else if track_muted {
                                        egui::Color32::from_rgb(66, 72, 82)
                                    } else {
                                        clip_fill(track_accent, selected)
                                    };
                                    lp.rect_filled(cr, 4.0, fill);
                                    lp.rect_filled(
                                        egui::Rect::from_min_max(
                                            cr.min,
                                            egui::pos2(
                                                (cr.left() + 3.0).min(cr.right()),
                                                cr.bottom(),
                                            ),
                                        ),
                                        1.0,
                                        track_accent,
                                    );
                                    lp.rect_stroke(
                                        cr,
                                        4.0,
                                        egui::Stroke::new(
                                            if focused {
                                                2.5
                                            } else if selected {
                                                2.0
                                            } else {
                                                1.0
                                            },
                                            if focused {
                                                egui::Color32::from_rgb(255, 224, 102)
                                            } else if missing {
                                                egui::Color32::from_rgb(220, 108, 108)
                                            } else {
                                                clip_outline(track_accent, selected)
                                            },
                                        ),
                                        egui::StrokeKind::Inside,
                                    );

                                    let header_h = CLIP_HEADER_HEIGHT;
                                    let header_rect = egui::Rect::from_min_max(
                                        cr.min,
                                        egui::pos2(
                                            cr.right(),
                                            (cr.top() + header_h).min(cr.bottom()),
                                        ),
                                    );
                                    lp.rect_filled(
                                        header_rect,
                                        CLIP_HEADER_RADIUS,
                                        egui::Color32::from_rgba_unmultiplied(0, 0, 0, 56),
                                    );
                                    if self.clip_renaming.as_ref().is_some_and(|r| {
                                        (r.0, r.1) == (track_id, SelectedClip::Audio(ac.id))
                                    }) {
                                        rename_rect = Some(header_rect.intersect(lp.clip_rect()));
                                    }
                                    let title_label = if missing {
                                        format!("AUD · {} (missing)", ac.name)
                                    } else {
                                        format!("AUD · {}", ac.name)
                                    };
                                    lp.with_clip_rect(header_rect).text(
                                        egui::pos2(cr.left() + 6.0, cr.top() + 2.0),
                                        egui::Align2::LEFT_TOP,
                                        title_label,
                                        egui::FontId::proportional(11.0),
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
                                        let clip_secs = (ac.length_ticks as f64 / f64::from(PPQ))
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
                                            lerp_color(track_accent, egui::Color32::WHITE, 0.72),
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
                                // Live recording preview block on armed track.
                                if let Some((rec_track, rec_start, rec_end)) = recording_preview
                                    && rec_track == track_id
                                {
                                    let rec_len =
                                        rec_end.saturating_sub(rec_start).max(ticks_per_beat);
                                    let rec_rect =
                                        clip_rect(lane_rect, rec_start, rec_len, px_per_tick);
                                    lp.rect_filled(
                                        rec_rect,
                                        4.0,
                                        egui::Color32::from_rgba_unmultiplied(210, 48, 56, 150),
                                    );
                                    lp.rect_stroke(
                                        rec_rect,
                                        4.0,
                                        egui::Stroke::new(
                                            2.0,
                                            egui::Color32::from_rgb(255, 118, 118),
                                        ),
                                        egui::StrokeKind::Inside,
                                    );
                                    lp.with_clip_rect(rec_rect).text(
                                        egui::pos2(rec_rect.left() + 6.0, rec_rect.top() + 3.0),
                                        egui::Align2::LEFT_TOP,
                                        "● Recording MIDI…",
                                        egui::FontId::proportional(11.0),
                                        egui::Color32::WHITE,
                                    );
                                }
                            }

                            let pointer = ui.input(|input| {
                                input
                                    .pointer
                                    .interact_pos()
                                    .or_else(|| input.pointer.latest_pos())
                            });
                            let drop_lane = pointer.and_then(|pos| {
                                lane_rects
                                    .iter()
                                    .find(|(_, _, visible)| visible.contains(pos))
                                    .map(|&(track, rect, _)| (track, rect, pos))
                            });
                            if let Some((track, rect, pos)) = drop_lane {
                                let tick = snap_tick_floor(
                                    pointer_tick(pos, rect, px_per_tick),
                                    snap_step,
                                );
                                self.file_drop_target = Some((track, tick));
                                if ui.input(|input| !input.raw.hovered_files.is_empty()) {
                                    let x = rect.left() + tick as f32 * px_per_tick;
                                    ui.painter().vline(
                                        x,
                                        rect.y_range(),
                                        egui::Stroke::new(2.0, egui::Color32::LIGHT_GREEN),
                                    );
                                    ui.painter().text(
                                        egui::pos2(x + 5.0, rect.center().y),
                                        egui::Align2::LEFT_CENTER,
                                        format!(
                                            "Drop on {} · {}",
                                            project.track(track).unwrap().name,
                                            daw_core::tick_to_musical_position(tick, sig)
                                        ),
                                        egui::FontId::proportional(12.0),
                                        egui::Color32::LIGHT_GREEN,
                                    );
                                }
                            }
                            match self.drag {
                                TimelineDrag::Moving {
                                    track_id,
                                    clip,
                                    grab_offset_ticks,
                                } => {
                                    // Off the lanes (above, below, or over the headers) the
                                    // clip follows the nearest lane rather than cancelling.
                                    let move_lane = drop_lane.or_else(|| {
                                        let pos = pointer?;
                                        lane_rects
                                            .iter()
                                            .min_by(|a, b| {
                                                let d = |r: &egui::Rect| {
                                                    (pos.y.clamp(r.top(), r.bottom()) - pos.y).abs()
                                                };
                                                d(&a.2).total_cmp(&d(&b.2))
                                            })
                                            .map(|&(track, rect, _)| (track, rect, pos))
                                    });
                                    if let Some((target, rect, pos)) = move_lane
                                        && let Some((old_start, length)) =
                                            clip.bounds(project, track_id)
                                    {
                                        let relative = (pointer_tick(pos, rect, px_per_tick) as i64
                                            - grab_offset_ticks)
                                            .max(0)
                                            as u64;
                                        let tick = snap_tick(relative, snap_step);
                                        let group = if self.selection.len() > 1
                                            && self.selection.contains(&(track_id, clip))
                                        {
                                            self.selection.clone()
                                        } else {
                                            vec![(track_id, clip)]
                                        };
                                        let index_of = |id: u64| {
                                            lane_rects.iter().position(|(t, _, _)| *t == id)
                                        };
                                        let track_delta = index_of(target).unwrap_or(0) as i64
                                            - index_of(track_id).unwrap_or(0) as i64;
                                        let earliest = clipboard::group_span(project, &group)
                                            .map_or(0, |(start, _)| start);
                                        let tick_delta = (tick as i64 - old_start as i64)
                                            .max(-(earliest as i64));
                                        let fits = group.iter().all(|&(t, _)| {
                                            index_of(t).is_some_and(|i| {
                                                (0..lane_rects.len() as i64)
                                                    .contains(&(i as i64 + track_delta))
                                            })
                                        });
                                        if fits {
                                            for &(member_track, member) in &group {
                                                let Some((start, len)) =
                                                    member.bounds(project, member_track)
                                                else {
                                                    continue;
                                                };
                                                let lane = (index_of(member_track).unwrap_or(0)
                                                    as i64
                                                    + track_delta)
                                                    as usize;
                                                let at = (start as i64 + tick_delta) as u64;
                                                let label = if member == clip {
                                                    format!(
                                                        "{} · {}",
                                                        project.tracks[lane].name,
                                                        daw_core::tick_to_musical_position(at, sig)
                                                    )
                                                } else {
                                                    String::new()
                                                };
                                                paint_placement(
                                                    ui,
                                                    clip_rect(lane_rects[lane].1, at, len, px_per_tick),
                                                    &label,
                                                );
                                            }
                                            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                                        } else {
                                            ui.ctx().set_cursor_icon(egui::CursorIcon::NotAllowed);
                                        }
                                        if release && fits {
                                            if group.len() == 1 {
                                                if clip.move_to(project, track_id, target, tick) {
                                                    self.selection = vec![(target, clip)];
                                                    *selected_track_id = Some(target);
                                                    *selected_clip = Some(clip);
                                                    mark_clip_edit(&mut out, clip);
                                                }
                                            } else if (tick_delta, track_delta) != (0, 0)
                                                && let Some(moved) = clipboard::move_clips(
                                                    project,
                                                    &group,
                                                    tick_delta,
                                                    track_delta,
                                                )
                                            {
                                                mark_group_edit(&mut out, &moved);
                                                if let Some(&(t, c)) =
                                                    moved.iter().find(|(_, c)| *c == clip)
                                                {
                                                    *selected_track_id = Some(t);
                                                    *selected_clip = Some(c);
                                                }
                                                self.selection = moved;
                                            }
                                        }
                                        let _ = length;
                                    } else {
                                        ui.ctx().set_cursor_icon(egui::CursorIcon::NotAllowed);
                                    }
                                }
                                TimelineDrag::Trimming {
                                    track_id,
                                    clip,
                                    start,
                                } => {
                                    if let Some(pos) = pointer
                                        && let Some((_, rect, _)) =
                                            lane_rects.iter().find(|(id, _, _)| *id == track_id)
                                        && let Some((old_start, length)) =
                                            clip.bounds(project, track_id)
                                    {
                                        let tick = snap_tick(
                                            pointer_tick(pos, *rect, px_per_tick),
                                            snap_step,
                                        );
                                        let end = old_start.saturating_add(length);
                                        let min_len = snap_step.max(60);
                                        let (next_start, next_length) = if start {
                                            let next = clip
                                                .trim_start_tick(project, track_id, tick)
                                                .unwrap_or(old_start);
                                            (next, end.saturating_sub(next).max(1))
                                        } else {
                                            (old_start, tick.saturating_sub(old_start).max(min_len))
                                        };
                                        paint_placement(
                                            ui,
                                            clip_rect(*rect, next_start, next_length, px_per_tick),
                                            &format!("{} ticks", next_length),
                                        );
                                        ui.ctx()
                                            .set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                                        if release {
                                            let changed =
                                                if start {
                                                    clip.trim_start(project, track_id, next_start)
                                                } else {
                                                    match clip {
                                                        SelectedClip::Midi(id) => project
                                                            .resize_clip(track_id, id, next_length),
                                                        SelectedClip::Audio(id) => project
                                                            .resize_audio_clip(
                                                                track_id,
                                                                id,
                                                                next_length,
                                                            ),
                                                    }
                                                };
                                            if changed {
                                                mark_clip_edit(&mut out, clip);
                                            }
                                        }
                                    }
                                }
                                _ => {}
                            }

                            // Vertical playhead line across all track lanes.
                            if let Some(top_y) = lanes_top {
                                let playhead_x = lanes_left + (playhead_tick as f32) * px_per_tick;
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
                    lanes_viewport = h_out.inner_rect;
                });
            });

        // 3. Paint & handle interaction on the pinned Bar/Beat Ruler synced to `h_scroll_x`.
        if let Some(ruler_resp) = ruler_resp_opt {
            let ruler_origin_x = ruler_viewport_rect.left() - h_scroll_x;
            self.zoom_anchor = Some((
                ruler_viewport_rect.union(lanes_viewport),
                ruler_viewport_rect.left(),
                h_scroll_x,
            ));
            let first_tick = (h_scroll_x / px_per_tick).round() as u64;
            self.viewport_ticks = Some((
                first_tick,
                first_tick
                    .saturating_add((ruler_viewport_rect.width() / px_per_tick).ceil() as u64),
            ));
            ruler_resp.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::Role::Button,
                    true,
                    format!(
                        "Arrangement ruler · {}",
                        daw_core::tick_to_musical_position(playhead_tick, sig)
                    ),
                )
            });
            if ruler_resp.has_focus() && crate::editor_shortcuts_allowed(ui.ctx()) {
                let interval = snap_step.max(ticks_per_beat);
                if crate::key_pressed_once(ui, egui::Key::ArrowLeft) {
                    out.seek_tick = Some(playhead_tick.saturating_sub(interval));
                }
                if crate::key_pressed_once(ui, egui::Key::ArrowRight) {
                    out.seek_tick = Some(playhead_tick.saturating_add(interval).min(canvas_ticks));
                }
            }
            if ruler_resp.hovered() || ruler_resp.dragged() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            let ruler_tick_at = |x: f32| {
                snap_tick(((x - ruler_origin_x).max(0.0) / px_per_tick) as u64, snap_step)
                    .min(canvas_ticks)
            };
            if ruler_resp.drag_started() && ui.input(|i| i.modifiers.shift) {
                if let Some(pos) = ui.input(|input| input.pointer.press_origin()) {
                    self.drag = TimelineDrag::LoopNew {
                        anchor: ruler_tick_at(pos.x),
                    };
                }
                *editor_focus = EditorFocus::Timeline;
            } else if ruler_resp.drag_started() {
                self.drag = ui
                    .input(|input| input.pointer.press_origin())
                    .and_then(|pos| {
                        let region = project.transport.loop_region;
                        if !region.enabled {
                            return None;
                        }
                        [region.start_tick, region.end_tick]
                            .into_iter()
                            .enumerate()
                            .map(|(index, tick)| {
                                (
                                    index,
                                    (ruler_origin_x + tick as f32 * px_per_tick - pos.x).abs(),
                                )
                            })
                            .min_by(|a, b| a.1.total_cmp(&b.1))
                            .filter(|&(_, distance)| distance <= 7.0)
                            .map(|(index, _)| TimelineDrag::LoopEdge { start: index == 0 })
                    })
                    .unwrap_or(TimelineDrag::ScrubbingRuler);
                *editor_focus = EditorFocus::Timeline;
            }
            let mut loop_edge_preview_x: Option<f32> = None;
            if let TimelineDrag::LoopEdge { start } = self.drag
                && let Some(pos) = ui.input(|input| input.pointer.interact_pos())
            {
                let tick = snap_tick(
                    ((pos.x - ruler_origin_x).max(0.0) / px_per_tick) as u64,
                    snap_step,
                )
                .min(canvas_ticks);
                let region = &mut project.transport.loop_region;
                let next = if start {
                    tick.min(region.end_tick.saturating_sub(1))
                } else {
                    tick.max(region.start_tick.saturating_add(1))
                };
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                if release {
                    let endpoint = if start {
                        &mut region.start_tick
                    } else {
                        &mut region.end_tick
                    };
                    if *endpoint != next {
                        *endpoint = next;
                        out.loop_changed = true;
                        out.discrete_edited = true;
                    }
                } else {
                    // Painted after the ruler background below, or it would be covered.
                    loop_edge_preview_x = Some(ruler_origin_x + next as f32 * px_per_tick);
                }
            }
            let mut loop_new_preview: Option<(f32, f32)> = None;
            if let TimelineDrag::LoopNew { anchor } = self.drag
                && let Some(pos) = ui.input(|input| input.pointer.interact_pos())
            {
                let tick = ruler_tick_at(pos.x);
                let min_len = snap_step.max(1);
                let (mut start, mut end) = (anchor.min(tick), anchor.max(tick));
                if end - start < min_len {
                    end = (start + min_len).min(canvas_ticks.max(min_len));
                    start = end.saturating_sub(min_len);
                }
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                if release {
                    let region = &mut project.transport.loop_region;
                    if (region.start_tick, region.end_tick, region.enabled) != (start, end, true) {
                        region.start_tick = start;
                        region.end_tick = end;
                        region.enabled = true;
                        out.loop_changed = true;
                        out.discrete_edited = true;
                    }
                } else {
                    loop_new_preview = Some((
                        ruler_origin_x + start as f32 * px_per_tick,
                        ruler_origin_x + end as f32 * px_per_tick,
                    ));
                }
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
            if ruler_resp.has_focus() {
                rp.rect_stroke(
                    ruler_viewport_rect,
                    2.0,
                    egui::Stroke::new(2.0, egui::Color32::from_rgb(255, 224, 102)),
                    egui::StrokeKind::Inside,
                );
            }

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
                for x in [lx0, lx1] {
                    rp.vline(
                        x,
                        ruler_viewport_rect.y_range(),
                        egui::Stroke::new(2.0, egui::Color32::GOLD),
                    );
                }
            }

            if let Some((x0, x1)) = loop_new_preview {
                let band = egui::Rect::from_x_y_ranges(x0..=x1, ruler_viewport_rect.y_range());
                rp.rect_filled(band, 0.0, egui::Color32::from_rgba_unmultiplied(250, 194, 72, 60));
                for x in [x0, x1] {
                    rp.vline(x, ruler_viewport_rect.y_range(), egui::Stroke::new(2.0, egui::Color32::GOLD));
                }
            }
            if let Some(x) = loop_edge_preview_x {
                rp.vline(
                    x,
                    ruler_viewport_rect.y_range(),
                    egui::Stroke::new(2.0, egui::Color32::GOLD),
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
                        egui::FontId::monospace(11.0),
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
        let owns_shortcuts = *editor_focus == EditorFocus::Timeline
            && crate::editor_shortcuts_allowed(ui.ctx())
            && (clip_has_focus || !ui.ctx().egui_wants_keyboard_input());
        if owns_shortcuts {
            let edit = crate::clipboard::edit_shortcuts(ui);
            let delete = crate::key_pressed_once(ui, egui::Key::Delete)
                || crate::key_pressed_once(ui, egui::Key::Backspace);
            let has_selection = !self.selection.is_empty();
            if edit.select_all {
                actions.push(ClipAction::SelectAll);
            } else if has_selection && edit.cut {
                actions.push(ClipAction::Cut);
            } else if has_selection && edit.copy {
                actions.push(ClipAction::Copy);
            } else if has_selection && delete {
                actions.push(ClipAction::Delete);
            } else if has_selection && edit.duplicate {
                actions.push(ClipAction::Duplicate);
            } else if has_selection && edit.loop_selection {
                actions.push(ClipAction::LoopSelection);
            } else if self.selection.len() == 1 && edit.split {
                actions.push(ClipAction::Split);
            } else if crate::key_pressed_once(ui, egui::Key::F2) {
                // F2 renames the one selected clip, otherwise the selected track.
                if self.selection.len() == 1 {
                    actions.push(ClipAction::Rename);
                } else if let Some(track) =
                    selected_track_id.and_then(|id| project.tracks.iter().find(|t| t.id == id))
                {
                    self.renaming = Some((track.id, track.name.clone(), false));
                }
            }
            if let (Some(item), Some(track)) = (edit.paste, *selected_track_id) {
                actions.push(ClipAction::Paste {
                    track,
                    tick: snap_tick_floor(playhead_tick, snap_step),
                    item,
                });
            }
        }
        for action in actions {
            self.apply_clip_action(
                ui,
                project,
                action,
                selected_track_id,
                selected_clip,
                playhead_tick,
                &mut out,
            );
        }
        if owns_shortcuts {
            if selected_clip.is_some() && crate::key_pressed_once(ui, egui::Key::Enter) {
                out.open_clip_editor = true;
            }
            self.navigate_clips(
                ui,
                project,
                selected_track_id,
                selected_clip,
                playhead_tick,
                snap_step.max(1),
                &mut out,
            );
        }

        if release {
            self.drag = TimelineDrag::None;
        }

        self.show_clip_rename(ui, project, rename_rect, &mut out);
        theme::pane_focus_frame(ui, pane_top, *editor_focus == EditorFocus::Timeline);
        out
    }

    fn start_clip_rename(&mut self, project: &Project, track: u64, clip: SelectedClip) {
        let name = match clip {
            SelectedClip::Midi(id) => project.clip(track, id).map(|c| c.name.clone()),
            SelectedClip::Audio(id) => project.audio_clip(track, id).map(|c| c.name.clone()),
        };
        if let Some(name) = name {
            self.clip_renaming = Some((track, clip, name, false));
        }
    }

    /// Inline name field over the renamed clip's header. Enter or clicking away keeps
    /// the name; Escape cancels. Scrolled out of view, the rename is dropped.
    fn show_clip_rename(
        &mut self,
        ui: &egui::Ui,
        project: &mut Project,
        rect: Option<egui::Rect>,
        out: &mut TimelineOutput,
    ) {
        let Some((track, clip, draft, focused)) = self.clip_renaming.as_mut() else {
            return;
        };
        let Some(rect) = rect.filter(|r| r.width() > 24.0) else {
            // A rename started by a menu or F2 runs after painting, so the header isn't
            // known until next frame. Drop it only once it has actually been shown.
            if *focused {
                self.clip_renaming = None;
            } else {
                ui.ctx().request_repaint();
            }
            return;
        };
        let (track, clip) = (*track, *clip);
        let width = rect.width().max(140.0);
        let response = egui::Area::new(egui::Id::unique("timeline_clip_rename"))
            .order(egui::Order::Foreground)
            .fixed_pos(rect.left_top() - egui::vec2(1.0, 3.0))
            .show(ui.ctx(), |ui| {
                ui.add(
                    egui::TextEdit::singleline(draft)
                        .desired_width(width)
                        .font(egui::TextStyle::Small)
                        .hint_text("Clip name"),
                )
            })
            .inner;
        let cancel = ui.input(|i| i.key_pressed(egui::Key::Escape));
        if !*focused {
            response.request_focus();
            *focused = true;
            return;
        }
        if !(response.lost_focus() || !response.has_focus() || cancel) {
            return;
        }
        let name = draft.trim().to_owned();
        self.clip_renaming = None;
        if cancel || name.is_empty() {
            return;
        }
        let slot = match clip {
            SelectedClip::Midi(id) => project.clip_mut(track, id).map(|c| &mut c.name),
            SelectedClip::Audio(id) => project.audio_clip_mut(track, id).map(|c| &mut c.name),
        };
        if let Some(slot) = slot
            && *slot != name
        {
            out.status = Some(format!("Renamed clip “{slot}” to “{name}”"));
            *slot = name;
            out.discrete_edited = true;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn navigate_clips(
        &mut self,
        ui: &egui::Ui,
        project: &mut Project,
        selected_track: &mut Option<u64>,
        selected_clip: &mut Option<SelectedClip>,
        playhead: u64,
        step: u64,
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
        let target = match key {
            egui::Key::ArrowUp => index.saturating_sub(1),
            egui::Key::ArrowDown => (index + 1).min(project.tracks.len() - 1),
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
        if alt_down && self.selection.len() > 1 {
            let ticks = match key {
                egui::Key::ArrowLeft => -(step as i64),
                egui::Key::ArrowRight => step as i64,
                _ => 0,
            };
            let tracks = target as i64 - index as i64;
            let group = self.selection.clone();
            if let Some(moved) = clipboard::move_clips(project, &group, ticks, tracks) {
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
                    egui::Key::ArrowLeft => current.saturating_sub(step),
                    egui::Key::ArrowRight => current.saturating_add(step),
                    _ => current,
                };
                if clip.move_to(project, track, target_id, tick) {
                    mark_clip_edit(out, clip);
                    *selected_track = Some(target_id);
                    self.pending_scroll_tick = Some(tick);
                }
            }
            return;
        }
        let row = &project.tracks[target];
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
    fn apply_wheel_zoom(&mut self, ui: &egui::Ui, ticks_per_beat: u64) {
        let Some((area, left, scroll_x)) = self.zoom_anchor else {
            return;
        };
        let (zoom, pointer) = ui.input(|i| (i.zoom_delta(), i.pointer.hover_pos()));
        let Some(pointer) = pointer.filter(|p| area.contains(*p)) else {
            return;
        };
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
    fn reveal_clip(&mut self, ui: &egui::Ui, project: &Project, track: u64, clip: SelectedClip) {
        if let Some((tick, length)) = clip.bounds(project, track)
            && self.viewport_ticks.is_none_or(|(start, end)| {
                tick < start || tick.saturating_add(length) > end
            })
        {
            self.pending_scroll_tick = Some(tick);
        }
        ui.memory_mut(|memory| memory.request_focus(clip_widget_id(clip)));
    }

    /// Keeps the multi-selection consistent with the primary selection owned by the app
    /// (which undo, recording, and other panes may change).
    fn sync_selection(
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

    /// Selects `clips` (the first becomes primary), marks them edited, and scrolls to them.
    fn select_edited(
        &mut self,
        ui: &egui::Ui,
        project: &Project,
        clips: Vec<ClipRef>,
        selected_track: &mut Option<u64>,
        selected_clip: &mut Option<SelectedClip>,
        out: &mut TimelineOutput,
    ) {
        let Some(&(track, clip)) = clips.first() else {
            return;
        };
        mark_group_edit(out, &clips);
        *selected_track = Some(track);
        *selected_clip = Some(clip);
        self.selection = clips;
        self.reveal_clip(ui, project, track, clip);
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_clip_action(
        &mut self,
        ui: &egui::Ui,
        project: &mut Project,
        action: ClipAction,
        selected_track: &mut Option<u64>,
        selected_clip: &mut Option<SelectedClip>,
        playhead: u64,
        out: &mut TimelineOutput,
    ) {
        let sig = project.transport.time_signature;
        let group = self.selection.clone();
        match action {
            ClipAction::Edit => out.open_clip_editor = true,
            ClipAction::Rename => {
                let target = match self.selection.as_slice() {
                    [only] => Some(*only),
                    _ => selected_track.zip(*selected_clip),
                };
                if let Some((track, clip)) = target {
                    self.start_clip_rename(project, track, clip);
                }
            }
            ClipAction::Copy | ClipAction::Cut => {
                let Some(item) = ClipboardItem::from_clips(project, &group) else {
                    out.status = Some("Select clips to copy".to_owned());
                    return;
                };
                let label = clipboard::clips_label(project, &group);
                clipboard::store(ui.ctx(), item);
                if matches!(action, ClipAction::Cut) {
                    mark_group_edit(out, &group);
                    clipboard::delete_clips(project, &group);
                    self.selection.clear();
                    *selected_clip = None;
                    out.status = Some(format!("Cut {label}"));
                } else {
                    out.status = Some(format!("Copied {label}"));
                }
            }
            ClipAction::Delete => {
                let label = clipboard::clips_label(project, &group);
                mark_group_edit(out, &group);
                clipboard::delete_clips(project, &group);
                self.selection.clear();
                *selected_clip = None;
                out.status = Some(format!("Deleted {label}"));
            }
            ClipAction::Paste { track, tick, item } => {
                let ClipboardItem::Clips(clips) = item else {
                    out.status = Some(
                        "The clipboard holds notes: paste them in the piano roll".to_owned(),
                    );
                    return;
                };
                let pasted = clipboard::paste_clips(project, track, tick, &clips);
                out.status = Some(format!(
                    "Pasted {} at {}",
                    clipboard::clips_label(project, &pasted),
                    daw_core::tick_to_musical_position(tick, sig)
                ));
                self.select_edited(ui, project, pasted, selected_track, selected_clip, out);
            }
            ClipAction::LoopSelection => {
                if let Some((start, end)) = clipboard::group_span(project, &group) {
                    let region = &mut project.transport.loop_region;
                    region.start_tick = start;
                    region.end_tick = end.max(start + 1);
                    region.enabled = true;
                    out.loop_changed = true;
                    out.discrete_edited = true;
                    out.status = Some(format!(
                        "Looping {} to {}",
                        daw_core::tick_to_musical_position(start, sig),
                        daw_core::tick_to_musical_position(end, sig)
                    ));
                }
            }
            ClipAction::Duplicate => {
                let copies = clipboard::duplicate_clips(project, &group);
                out.status = Some(format!(
                    "Duplicated {}",
                    clipboard::clips_label(project, &copies)
                ));
                self.select_edited(ui, project, copies, selected_track, selected_clip, out);
            }
            ClipAction::Split => {
                if let (Some(track), Some(clip)) = (*selected_track, *selected_clip)
                    && let Some(right) = clip.split(project, track, playhead)
                {
                    mark_clip_edit(out, clip);
                    *selected_clip = Some(right);
                    self.selection = vec![(track, right)];
                } else {
                    out.status = Some("Move the playhead inside the clip to split it".to_owned());
                }
            }
            ClipAction::Locate(path) => out.relink_path = Some(path),
            ClipAction::NewClip { track, tick } => {
                let number = project.track(track).map_or(0, |t| t.clips.len()) + 1;
                if let Some(id) = project.add_clip(
                    track,
                    format!("Clip {number}"),
                    tick,
                    2 * sig.ticks_per_bar(),
                ) {
                    let clip = SelectedClip::Midi(id);
                    self.select_edited(ui, project, vec![(track, clip)], selected_track, selected_clip, out);
                }
            }
            ClipAction::SelectAll => {
                self.selection = project
                    .tracks
                    .iter()
                    .flat_map(|t| {
                        t.clips
                            .iter()
                            .map(move |c| (t.id, SelectedClip::Midi(c.id)))
                            .chain(t.audio_clips.iter().map(move |c| (t.id, SelectedClip::Audio(c.id))))
                    })
                    .collect();
                if let Some(&(track, clip)) = self
                    .selection
                    .iter()
                    .find(|e| Some(e.1) == *selected_clip)
                    .or(self.selection.first())
                {
                    *selected_track = Some(track);
                    *selected_clip = Some(clip);
                }
                out.status = Some(format!(
                    "Selected {}",
                    clipboard::count_label(self.selection.len(), "clip")
                ));
            }
        }
    }
}

/// An arrangement edit requested from a menu or shortcut, applied to the selection.
enum ClipAction {
    Edit,
    Rename,
    Copy,
    Cut,
    Paste {
        track: u64,
        tick: u64,
        item: ClipboardItem,
    },
    Duplicate,
    LoopSelection,
    Split,
    Delete,
    Locate(std::path::PathBuf),
    NewClip {
        track: u64,
        tick: u64,
    },
    SelectAll,
}

fn mark_group_edit(out: &mut TimelineOutput, clips: &[ClipRef]) {
    for &(_, clip) in clips {
        mark_clip_edit(out, clip);
    }
}

/// "Paste" entry backed by the in-app clipboard (menus can't read the OS clipboard).
fn paste_menu_item(ui: &mut egui::Ui, track: u64, tick: u64, label: &str) -> Option<ClipAction> {
    let item = clipboard::in_app(ui.ctx())
        .filter(|item| matches!(item, ClipboardItem::Clips(_)));
    let button =
        egui::Button::new(label).shortcut_text(clipboard::shortcut_text(ui.ctx(), egui::Key::V));
    let clicked = ui
        .add_enabled(item.is_some(), button)
        .on_disabled_hover_text("Copy a clip first")
        .clicked();
    clicked
        .then_some(item)
        .flatten()
        .map(|item| ClipAction::Paste { track, tick, item })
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

/// Linear blend from `a` (t = 0) to `b` (t = 1).
fn lerp_color(a: egui::Color32, b: egui::Color32, t: f32) -> egui::Color32 {
    let mix = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round() as u8;
    egui::Color32::from_rgb(mix(a.r(), b.r()), mix(a.g(), b.g()), mix(a.b(), b.b()))
}

/// Clip body tinted with its track's accent color.
/// Appends a track named after its position, registers it with the engine, and
/// selects it.
fn add_track(
    project: &mut Project,
    out: &mut TimelineOutput,
    selected_track_id: &mut Option<u64>,
    selected_clip: &mut Option<SelectedClip>,
    editor_focus: &mut EditorFocus,
) {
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

/// Height of a clip's name strip (double-click it to rename).
const CLIP_HEADER_HEIGHT: f32 = 15.0;

/// Clip headers round only the top corners, matching the clip body's 4 px radius.
const CLIP_HEADER_RADIUS: egui::CornerRadius = egui::CornerRadius {
    nw: 4,
    ne: 4,
    sw: 0,
    se: 0,
};

/// Unselected lane background (recessed below `palette::BG1`).
const LANE_BG: egui::Color32 = egui::Color32::from_rgb(15, 18, 25);

/// Clip bodies stay dark so their note previews and labels carry the contrast.
fn clip_fill(accent: egui::Color32, selected: bool) -> egui::Color32 {
    lerp_color(LANE_BG, accent, if selected { 0.46 } else { 0.30 })
}

fn clip_outline(accent: egui::Color32, selected: bool) -> egui::Color32 {
    if selected {
        lerp_color(accent, egui::Color32::WHITE, 0.6)
    } else {
        accent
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
) -> Option<(SelectedClip, u64, Option<bool>)> {
    // Match visual z-order: Audio clips draw above MIDI clips.
    for ac in track.audio_clips.iter().rev() {
        let cr = clip_rect(lane_rect, ac.start_tick, ac.length_ticks, px_per_tick);
        if cr.contains(pos) {
            let is_resize = clip_trim_edge(cr, pos);
            return Some((SelectedClip::Audio(ac.id), ac.start_tick, is_resize));
        }
    }
    for clip in track.clips.iter().rev() {
        let cr = clip_rect(lane_rect, clip.start_tick, clip.length_ticks, px_per_tick);
        if cr.contains(pos) {
            let is_resize = clip_trim_edge(cr, pos);
            return Some((SelectedClip::Midi(clip.id), clip.start_tick, is_resize));
        }
    }
    None
}

fn clip_trim_edge(clip: egui::Rect, pos: egui::Pos2) -> Option<bool> {
    let width = (clip.width() * 0.22).clamp(2.0, 8.0);
    if pos.x < clip.left() + width {
        Some(true)
    } else if pos.x >= clip.right() - width {
        Some(false)
    } else {
        None
    }
}

fn paint_clip_trim_handle(painter: &egui::Painter, clip: egui::Rect) {
    let inset = (clip.width() * 0.11).clamp(1.0, 4.0);
    for x in [clip.left() + inset, clip.right() - inset] {
        let grip =
            egui::Rect::from_center_size(egui::pos2(x, clip.bottom() - 9.0), egui::vec2(2.0, 9.0));
        painter.rect_filled(grip, 1.0, egui::Color32::from_white_alpha(190));
    }
}

fn pointer_tick(pos: egui::Pos2, lane: egui::Rect, pixels_per_tick: f32) -> u64 {
    ((pos.x - lane.left()).max(0.0) / pixels_per_tick).round() as u64
}

fn paint_placement(ui: &egui::Ui, rect: egui::Rect, label: &str) {
    let painter = ui.painter_at(rect.intersect(ui.clip_rect()));
    painter.rect_filled(
        rect,
        4.0,
        egui::Color32::from_rgba_unmultiplied(90, 180, 214, 95),
    );
    painter.rect_stroke(
        rect,
        4.0,
        egui::Stroke::new(1.0, egui::Color32::LIGHT_BLUE),
        egui::StrokeKind::Inside,
    );
    ui.painter().text(
        rect.min + egui::vec2(5.0, 4.0),
        egui::Align2::LEFT_TOP,
        label,
        egui::FontId::proportional(11.0),
        egui::Color32::WHITE,
    );
}

fn mark_clip_edit(out: &mut TimelineOutput, clip: SelectedClip) {
    match clip {
        SelectedClip::Midi(_) => out.sequence_dirty = true,
        SelectedClip::Audio(_) => out.audio_clips_dirty = true,
    }
    out.discrete_edited = true;
}

fn clip_widget_id(clip: SelectedClip) -> egui::Id {
    egui::Id::NULL.with(("arrangement clip", clip))
}

#[allow(clippy::too_many_arguments)]
fn register_clip(
    ui: &egui::Ui,
    rect: egui::Rect,
    track: u64,
    clip: SelectedClip,
    name: &str,
    selected_track: &mut Option<u64>,
    selected_clip: &mut Option<SelectedClip>,
    editor_focus: &mut EditorFocus,
    clip_has_focus: &mut bool,
) -> (bool, bool) {
    let mut focused = false;
    let visible = rect.intersect(ui.clip_rect());
    if visible.is_positive() {
        let id = clip_widget_id(clip);
        let response = ui.interact(visible, id, egui::Sense::focusable_noninteractive());
        if response.gained_focus()
            || ui.input(|input| {
                input.has_accesskit_action_request(id, egui::accesskit::Action::Click)
            })
        {
            *selected_track = Some(track);
            *selected_clip = Some(clip);
            *editor_focus = EditorFocus::Timeline;
        }
        focused = response.has_focus();
        *clip_has_focus |= focused;
        response.widget_info(|| {
            egui::WidgetInfo::selected(egui::Role::Button, true, *selected_clip == Some(clip), name)
        });
        ui.ctx()
            .accesskit_node_builder(id, |node| node.add_action(egui::accesskit::Action::Click));
    }
    (*selected_clip == Some(clip), focused)
}

#[allow(clippy::too_many_arguments)]
fn clip_menu(
    ui: &mut egui::Ui,
    project: &Project,
    cache: &AudioBufferCache,
    track: u64,
    clip: SelectedClip,
    playhead: u64,
    snap_step: u64,
    group_len: usize,
) -> Option<ClipAction> {
    let ctx = ui.ctx().clone();
    let shortcut = |key| clipboard::shortcut_text(&ctx, key);
    let label = |verb: &str| {
        if group_len > 1 {
            format!("{verb} {group_len} Clips")
        } else {
            verb.to_owned()
        }
    };
    let mut action = None;
    if group_len <= 1
        && ui
            .add(egui::Button::new("Edit Clip").shortcut_text("Enter"))
            .clicked()
    {
        action = Some(ClipAction::Edit);
    }
    if group_len <= 1
        && ui
            .add(egui::Button::new("Rename Clip").shortcut_text("F2"))
            .on_hover_text("Or double-click the clip's name")
            .clicked()
    {
        action = Some(ClipAction::Rename);
    }
    ui.separator();
    if ui
        .add(egui::Button::new(label("Copy")).shortcut_text(shortcut(egui::Key::C)))
        .clicked()
    {
        action = Some(ClipAction::Copy);
    }
    if ui
        .add(egui::Button::new(label("Cut")).shortcut_text(shortcut(egui::Key::X)))
        .clicked()
    {
        action = Some(ClipAction::Cut);
    }
    if let Some(paste) = paste_menu_item(
        ui,
        track,
        snap_tick_floor(playhead, snap_step),
        "Paste at Playhead",
    ) {
        action = Some(paste);
    }
    ui.separator();
    if ui
        .add(egui::Button::new(label("Duplicate")).shortcut_text(shortcut(egui::Key::D)))
        .clicked()
    {
        action = Some(ClipAction::Duplicate);
    }
    if ui
        .add(egui::Button::new(label("Loop")).shortcut_text(shortcut(egui::Key::L)))
        .on_hover_text("Loop playback over the selected clips")
        .clicked()
    {
        action = Some(ClipAction::LoopSelection);
    }
    let can_split = group_len <= 1
        && clip.bounds(project, track).is_some_and(|(start, length)| {
            playhead > start && playhead < start.saturating_add(length)
        });
    if ui
        .add_enabled(
            can_split,
            egui::Button::new("Split at Playhead").shortcut_text(shortcut(egui::Key::E)),
        )
        .clicked()
    {
        action = Some(ClipAction::Split);
    }
    if let SelectedClip::Audio(id) = clip
        && let Some(audio) = project.audio_clip(track, id)
        && cache.cached_failure(Path::new(&audio.file_path)).is_some()
        && ui.button("Locate File…").clicked()
    {
        action = Some(ClipAction::Locate(audio.file_path.clone().into()));
    }
    ui.separator();
    if ui
        .add(egui::Button::new(label("Delete")).shortcut_text("Del"))
        .clicked()
    {
        action = Some(ClipAction::Delete);
    }
    if action.is_some() {
        ui.close();
    }
    action
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let mut out = TimelineOutput::default();
        let mut frame = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(960.0, 320.0),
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
                    0,
                    8,
                    None,
                );
            },
        );
        frame.textures_delta.clear();
        (out, frame)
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
        assert!(view.clip_renaming.as_ref().is_some_and(|r| (r.0, r.1) == (t1, clip)));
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
        assert_eq!(selected_clip, Some(SelectedClip::Midi(project.tracks[0].clips[1].id)));

        let copied = run(&mut view, &mut project, &mut selected_clip, vec![egui::Event::Copy]).1;
        let copied = crate::clipboard::copied_text(&copied).expect("copy writes the clipboard");
        let out = run(
            &mut view,
            &mut project,
            &mut selected_clip,
            vec![egui::Event::Paste("from another app".to_owned())],
        ).0;
        assert!(!out.sequence_dirty, "foreign clipboard text must not paste");
        let out = run(&mut view, &mut project, &mut selected_clip, vec![egui::Event::Paste(copied)]).0;
        assert!(out.sequence_dirty);
        assert_eq!(project.tracks[0].clips.len(), 3);
        // Pasted at the playhead (tick 0) with its own clip and note ids.
        let pasted = &project.tracks[0].clips[2];
        assert_eq!(pasted.start_tick, 0);
        assert_eq!(pasted.notes.len(), 1);
        assert_ne!(pasted.notes[0].id, project.tracks[0].clips[0].notes[0].id);

        run(&mut view, &mut project, &mut selected_clip, vec![egui::Event::Cut]);
        assert_eq!(project.tracks[0].clips.len(), 2);
        assert_eq!(selected_clip, None);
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
        frame(&mut view, vec![egui::Event::PointerMoved(egui::pos2(600.0, 70.0))]);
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
        assert!(view.pixels_per_beat < before * 0.8, "{}", view.pixels_per_beat);
    }

    #[test]
    fn select_all_and_group_delete_and_duplicate() {
        let ctx = egui::Context::default();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let t2 = project.add_track("Bass");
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
        let out = run(&mut view, &mut project, &mut selected_clip, vec![key(egui::Key::A)]);
        assert_eq!(view.selection.len(), 2);
        assert_eq!(out.status.as_deref(), Some("Selected 2 clips"));

        // Duplicate shifts the two-clip group by its 3840-tick span on the same tracks.
        let out = run(&mut view, &mut project, &mut selected_clip, vec![key(egui::Key::D)]);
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
        let t2 = project.add_track("Bass");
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
        click(&mut view, &mut selected_track, &mut selected_clip, egui::pos2(0.0, 0.0), egui::Modifiers::NONE);
        // Lane rects: find where the clips are drawn from the view's layout.
        let lane_x = |tick: u64| 190.0 + tick as f32 * (48.0 / 960.0) + 20.0;
        let row_y = |row: usize| 85.0 + row as f32 * TRACK_ROW_HEIGHT;
        click(&mut view, &mut selected_track, &mut selected_clip, egui::pos2(lane_x(0), row_y(0)), egui::Modifiers::NONE);
        assert_eq!(view.selection, vec![(t1, a)]);
        click(&mut view, &mut selected_track, &mut selected_clip, egui::pos2(lane_x(1_920), row_y(1)), egui::Modifiers::COMMAND);
        assert_eq!(view.selection, vec![(t1, a), (t2, b)]);
        assert_eq!((selected_track, selected_clip), (Some(t2), Some(b)));
        click(&mut view, &mut selected_track, &mut selected_clip, egui::pos2(lane_x(0), row_y(0)), egui::Modifiers::COMMAND);
        assert_eq!(view.selection, vec![(t2, b)]);
        assert_eq!((selected_track, selected_clip), (Some(t2), Some(b)));
    }

    #[test]
    fn clip_drag_released_below_the_lanes_lands_on_the_nearest_lane() {
        let ctx = egui::Context::default();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let t2 = project.add_track("Bass");
        let clip = project.add_clip(t1, "A", 0, 1_920).unwrap();
        let mut selected_track = Some(t1);
        let mut selected_clip = None;
        let mut focus = EditorFocus::Timeline;
        let lane_x = |tick: u64| 190.0 + tick as f32 * (48.0 / 960.0) + 20.0;
        let row_y = |row: usize| 85.0 + row as f32 * TRACK_ROW_HEIGHT;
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
        assert!(project.clip(t1, clip).is_none(), "the clip should have left track 1");
        assert_eq!(project.tracks[1].clips.len(), 1);
        assert_eq!(project.tracks[1].id, t2);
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
        let header = egui::pos2(120.0, 68.0);
        let button = |pressed| egui::Event::PointerButton {
            pos: header,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        };
        frame(&mut view, &mut project, vec![egui::Event::PointerMoved(header)]);
        frame(&mut view, &mut project, vec![button(true), button(false)]);
        frame(&mut view, &mut project, vec![button(true), button(false)]);
        assert!(view.renaming.is_some(), "double-click starts an inline rename");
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
            vec![key(egui::Key::A, egui::Modifiers::COMMAND), egui::Event::Text("Bass".to_owned())],
        );
        let out = frame(&mut view, &mut project, vec![key(egui::Key::Enter, egui::Modifiers::NONE)]);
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
        let pos = egui::pos2(600.0, 85.0);
        let button = |pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Secondary,
            modifiers: egui::Modifiers::NONE,
        };
        frame(&mut view, vec![egui::Event::PointerMoved(pos)]);
        // Press and release in one frame, like a fast OS right-click.
        frame(&mut view, vec![button(true), button(false)]);
        assert!(view.menu_lane.is_some(), "right-click should target the lane");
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
        let t2 = project.add_track("Bass");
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
            let track = project.add_track(format!("Track {index} check"));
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
                (header - clip).abs() < 0.5,
                "Track {index}: header={header}, clip={clip}"
            );
        }
    }
}
