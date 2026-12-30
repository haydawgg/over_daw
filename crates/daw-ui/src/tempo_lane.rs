//! Arrangement controls for step tempo changes.

use daw_core::{GridDivision, MAX_BPM, MIN_BPM, Project, TempoPoint};
use eframe::egui;

use crate::theme::{palette, role};

pub(crate) const HEIGHT: f32 = 60.0;

#[derive(Default)]
pub(crate) struct TempoLane {
    pub visible: bool,
    drag: Option<TempoDrag>,
    editor: Option<TempoEdit>,
    menu: Option<TempoEdit>,
}

#[derive(Clone, Copy)]
struct TempoEdit {
    previous_tick: Option<u64>,
    point: TempoPoint,
}

/// How far a drag may stray across its own direction before that counts.
/// A pixel up or down is over 6 BPM, so a hand moving a point along the
/// song needs the room.
const STRAY: f32 = 10.0;

/// A point held by the pointer: it moves with the pointer from where it
/// was, instead of jumping to it.
#[derive(Clone, Copy)]
struct TempoDrag {
    from: TempoPoint,
    /// Pointer minus point when it was picked up.
    grip: egui::Vec2,
    /// Whether the drag set off along the song, once it is known.
    sideways: Option<bool>,
    point: TempoPoint,
}

impl TempoDrag {
    /// How far the point follows a pointer that moved by `by`.
    fn travel(&mut self, by: egui::Vec2) -> egui::Vec2 {
        if self.sideways.is_none() && by.length() >= 3.0 {
            self.sideways = Some(by.x.abs() >= by.y.abs());
        }
        let past_stray = |d: f32| d.signum() * (d.abs() - STRAY).max(0.0);
        match self.sideways {
            None => egui::Vec2::ZERO,
            Some(true) => egui::vec2(by.x, past_stray(by.y)),
            Some(false) => egui::vec2(past_stray(by.x), by.y),
        }
    }
}

pub(crate) struct LaneLayout {
    pub locked: bool,
    pub origin_x: f32,
    pub px_per_tick: f32,
    pub end_tick: u64,
    pub snap: GridDivision,
}

impl TempoLane {
    pub(crate) fn editing(&self) -> bool {
        self.visible && self.editor.is_some()
    }

    pub(crate) fn cancel_editor(&mut self) {
        self.editor = None;
    }

    pub(crate) fn draw(
        &mut self,
        ui: &mut egui::Ui,
        response: &egui::Response,
        layout: LaneLayout,
        project: &mut Project,
        status: &mut Option<String>,
    ) -> bool {
        let rect = response.rect;
        let plot = rect.shrink2(egui::vec2(0.0, 8.0));
        let pos = |point: TempoPoint| {
            let y = (point.bpm - MIN_BPM) / (MAX_BPM - MIN_BPM);
            egui::pos2(
                layout.origin_x + point.tick as f32 * layout.px_per_tick,
                egui::lerp(plot.bottom()..=plot.top(), y as f32),
            )
        };
        let meter = project.signature_map();
        let tick_at = |x: f32| {
            meter
                .snap(
                    ((x - layout.origin_x) / layout.px_per_tick).max(0.0) as u64,
                    layout.snap,
                )
                .clamp(
                    meter.next(0, layout.snap).min(layout.end_tick),
                    layout.end_tick,
                )
        };
        let hit = |at: egui::Pos2| {
            project
                .tempo_points
                .iter()
                .copied()
                .filter(|&point| pos(point).distance(at) <= 9.0)
                .min_by(|&a, &b| pos(a).distance_sq(at).total_cmp(&pos(b).distance_sq(at)))
        };
        let edit_at = |at| match hit(at) {
            Some(point) => TempoEdit {
                previous_tick: Some(point.tick),
                point,
            },
            None => {
                let tick = tick_at(at.x);
                let tempo = project.tempo_map();
                TempoEdit {
                    previous_tick: None,
                    point: TempoPoint {
                        tick,
                        bpm: tempo.bpm_at_tick(tick),
                    },
                }
            }
        };

        if let Some(at) = response.interact_pointer_pos() {
            if response.double_clicked() {
                self.editor = Some(edit_at(at));
            }
            if response.secondary_clicked() {
                self.menu = Some(edit_at(at));
            }
        }
        if response.drag_started()
            && let Some(at) = ui.input(|i| i.pointer.press_origin())
            && let Some(point) = hit(at)
        {
            self.drag = Some(TempoDrag {
                from: point,
                grip: at - pos(point),
                sideways: None,
                point,
            });
        }
        if let Some(drag) = &mut self.drag
            && let Some(at) = ui.input(|i| i.pointer.interact_pos())
        {
            let start = pos(drag.from);
            let travel = drag.travel(at - drag.grip - start);
            drag.point = drag.from;
            if travel.x != 0.0 {
                drag.point.tick = tick_at(start.x + travel.x);
            }
            if travel.y != 0.0 {
                let bpm_per_px = (MAX_BPM - MIN_BPM) / f64::from(plot.height());
                let bpm = drag.from.bpm - f64::from(travel.y) * bpm_per_px;
                drag.point.bpm = ((bpm * 10.0).round() / 10.0).clamp(MIN_BPM, MAX_BPM);
            }
        }

        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, palette::bg0());
        let stroke = egui::Stroke::new(1.5, role::accent());
        let mut prior = pos(TempoPoint {
            tick: 0,
            bpm: project.transport.bpm,
        });
        // The full BPM range spans only a few dozen pixels, so each segment carries its value.
        let label = |at: egui::Pos2, bpm: f64| {
            let above = at.y - plot.top() > plot.bottom() - at.y;
            painter.text(
                at + egui::vec2(6.0, if above { -3.0 } else { 3.0 }),
                if above {
                    egui::Align2::LEFT_BOTTOM
                } else {
                    egui::Align2::LEFT_TOP
                },
                format!("{bpm:.0}"),
                egui::FontId::proportional(10.5),
                palette::text_muted(),
            );
        };
        label(prior, project.transport.bpm);
        for &point in &project.tempo_points {
            let at = pos(point);
            painter.hline(prior.x..=at.x, prior.y, stroke);
            painter.vline(at.x, prior.y.min(at.y)..=prior.y.max(at.y), stroke);
            painter.circle_filled(at, 4.0, role::accent());
            if self.drag.is_none_or(|drag| drag.from.tick != point.tick) {
                label(at, point.bpm);
            }
            prior = at;
        }
        painter.hline(prior.x..=rect.right().max(prior.x), prior.y, stroke);
        if let Some(drag) = self.drag {
            let at = pos(drag.point);
            painter.circle_stroke(
                at,
                5.0,
                egui::Stroke::new(2.0, crate::theme::palette::HIGHLIGHT),
            );
            painter.text(
                at + egui::vec2(7.0, 0.0),
                egui::Align2::LEFT_CENTER,
                format!("{:.1} BPM", drag.point.bpm),
                egui::FontId::proportional(12.0),
                palette::text(),
            );
        }

        let mut changed = false;
        if layout.locked {
            self.drag = None;
            self.editor = None;
            self.menu = None;
            return false;
        }
        if response.drag_stopped()
            && let Some(drag) = self.drag.take()
        {
            let edit = TempoEdit {
                previous_tick: Some(drag.from.tick),
                point: drag.point,
            };
            changed |= apply_edit(project, edit, false, status);
        } else if !ui.input(|i| i.pointer.primary_down()) {
            self.drag = None;
        }
        response.context_menu(|ui| {
            let Some(edit) = self.menu else { return };
            let label = if edit.previous_tick.is_some() {
                "Edit Tempo Change…"
            } else {
                "Add Tempo Change…"
            };
            if ui.button(label).clicked() {
                self.editor = Some(edit);
                ui.close();
            }
            if edit.previous_tick.is_some() && ui.button("Delete Tempo Change").clicked() {
                changed |= apply_edit(project, edit, true, status);
                ui.close();
            }
        });
        if let Some(mut edit) = self.editor {
            let mut open = true;
            let mut applied = false;
            crate::modal_focus::block_editors(ui.ctx());
            let enter =
                crate::modal_focus::window_owns_keys(ui.ctx(), crate::modal_focus::Window::Tempo)
                    && ui.input(|i| i.key_pressed(egui::Key::Enter));
            egui::Window::new(crate::theme::window_title("Tempo Change"))
                .id(crate::modal_focus::Window::Tempo.id())
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .show(ui.ctx(), |ui| {
                    ui.label(meter.position(edit.point.tick).to_string());
                    crate::theme::value_box(
                        ui,
                        egui::DragValue::new(&mut edit.point.bpm)
                            .range(MIN_BPM..=MAX_BPM)
                            .fixed_decimals(1)
                            .speed(0.2)
                            .suffix(" BPM"),
                    );
                    if ui
                        .add(crate::theme::Button::primary("Apply").small())
                        .clicked()
                        || enter
                    {
                        // Apply closes the modal even when the value was
                        // already correct (apply_edit reports no change).
                        applied = true;
                        changed |= apply_edit(project, edit, false, status);
                        ui.close();
                    }
                });
            self.editor = (open && !changed && !applied).then_some(edit);
        }
        changed
    }
}

fn apply_edit(
    project: &mut Project,
    edit: TempoEdit,
    delete: bool,
    status: &mut Option<String>,
) -> bool {
    if !delete
        && edit.previous_tick == Some(edit.point.tick)
        && project.tempo_points.contains(&edit.point)
    {
        return false;
    }
    let mut points = project.tempo_points.clone();
    points.retain(|point| Some(point.tick) != edit.previous_tick);
    if !delete {
        points.push(edit.point);
    }
    match project.set_tempo_map(project.transport.bpm, points) {
        Ok(changed) => changed,
        Err(reason) => {
            *status = Some(reason.to_owned());
            false
        }
    }
}

pub(crate) fn ruler_marks(
    painter: &egui::Painter,
    rect: egui::Rect,
    origin_x: f32,
    px_per_tick: f32,
    points: &[TempoPoint],
) {
    let y = rect.top() + 17.0;
    let mut next_label = rect.left();
    for point in points {
        let x = origin_x + point.tick as f32 * px_per_tick;
        if !rect.x_range().contains(x) {
            continue;
        }
        painter.vline(x, y..=(y + 11.0), egui::Stroke::new(1.0, role::accent()));
        if x >= next_label {
            painter.text(
                egui::pos2(x + 3.0, y),
                egui::Align2::LEFT_TOP,
                format!("{:.1} BPM", point.bpm),
                egui::FontId::proportional(10.5),
                role::accent(),
            );
            next_label = x + 58.0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Draws the lane at 0.1 px a tick with a point at tick 7680, 140 BPM,
    /// drags it from `grip` off its centre through `path`, and returns
    /// where it ends up.
    fn drag(grip: egui::Vec2, path: &[egui::Vec2]) -> TempoPoint {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut lane = TempoLane {
            visible: true,
            ..Default::default()
        };
        let mut project = Project {
            tempo_points: vec![TempoPoint {
                tick: 7_680,
                bpm: 140.0,
            }],
            ..Default::default()
        };
        let plot = HEIGHT - 16.0;
        let centre = egui::pos2(
            768.0,
            HEIGHT - 8.0 - plot * ((140.0 - MIN_BPM) / (MAX_BPM - MIN_BPM)) as f32,
        );
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        };
        let press = centre + grip;
        let last = press + path.last().copied().unwrap_or_default();
        let mut frames = vec![
            vec![],
            vec![egui::Event::PointerMoved(press)],
            vec![button(press, true)],
        ];
        frames.extend(
            path.iter()
                .map(|&by| vec![egui::Event::PointerMoved(press + by)]),
        );
        frames.extend([vec![button(last, false)], vec![]]);
        for (index, events) in frames.into_iter().enumerate() {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(2_000.0, 200.0),
                )),
                time: Some(index as f64 / 60.0),
                events,
                ..Default::default()
            };
            ctx.run_ui(input, |ui| {
                let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(2_000.0, HEIGHT));
                let response = ui.interact(
                    rect,
                    egui::Id::unique("lane"),
                    egui::Sense::click_and_drag(),
                );
                let layout = LaneLayout {
                    locked: false,
                    origin_x: 0.0,
                    px_per_tick: 0.1,
                    end_tick: 20_000,
                    snap: GridDivision::Beat,
                };
                lane.draw(ui, &response, layout, &mut project, &mut None);
            })
            .textures_delta
            .clear();
        }
        assert_eq!(project.tempo_points.len(), 1);
        project.tempo_points[0]
    }

    #[test]
    fn dragging_a_point_along_the_song_keeps_its_tempo() {
        for grip in [0.0, 4.0, 7.0, -7.0] {
            // With the wobble of a real hand.
            let path = [(10.0, 0.0), (40.0, 3.0), (90.0, -6.0), (96.0, 4.0)]
                .map(|(x, y)| egui::vec2(x, y));
            let moved = drag(egui::vec2(grip / 2.0, grip), &path);
            assert_eq!(
                (moved.tick, moved.bpm),
                (8_640, 140.0),
                "gripped {grip} px off"
            );
        }
    }

    #[test]
    fn dragging_a_point_up_changes_only_its_tempo() {
        for grip in [0.0, 5.0, -5.0] {
            let path = [(0.0, -8.0), (4.0, -11.0)].map(|(x, y)| egui::vec2(x, y));
            let moved = drag(egui::vec2(3.0, grip), &path);
            // 44 px span 280 BPM: 11 px are 70.
            assert_eq!(
                (moved.tick, moved.bpm),
                (7_680, 210.0),
                "gripped {grip} px off"
            );
        }
        // Setting off along the song, then clearly up as well.
        let both = drag(
            egui::Vec2::ZERO,
            &[egui::vec2(96.0, 0.0), egui::vec2(96.0, -21.0)],
        );
        assert_eq!((both.tick, both.bpm), (8_640, 210.0));
    }

    #[test]
    fn tempo_editor_captures_keys_before_the_timeline_draws() {
        let mut app = crate::DawApp::new();
        let ctx = egui::Context::default();
        app.timeline.tempo_lane.visible = true;
        app.timeline.tempo_lane.editor = Some(TempoEdit {
            previous_tick: None,
            point: TempoPoint {
                tick: 480,
                bpm: 90.,
            },
        });
        app.midi_learn.mode = true;
        for key in [egui::Key::Space, egui::Key::Escape] {
            let raw = egui::RawInput {
                events: vec![egui::Event::Key {
                    key,
                    pressed: true,
                    physical_key: None,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            };
            ctx.run_ui(raw, |ui| {
                app.handle_keyboard_input(ui.ctx(), 0.);
                assert!(!crate::modal_focus::shortcuts_allowed(ui.ctx()));
            })
            .textures_delta
            .clear();
            assert!(!app.project.transport.playing);
            assert!(app.midi_learn.mode);
        }
        assert!(!app.timeline.tempo_lane.editing());
        assert!(app.project.tempo_points.is_empty());
    }

    #[test]
    fn escape_closes_the_tempo_editor_on_the_devices_tab_too() {
        let mut app = crate::DawApp::new();
        let ctx = egui::Context::default();
        app.bottom_tab = crate::BottomTab::Devices;
        app.timeline.tempo_lane.visible = true;
        app.timeline.tempo_lane.editor = Some(TempoEdit {
            previous_tick: None,
            point: TempoPoint {
                tick: 480,
                bpm: 90.,
            },
        });
        let raw = egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::Escape,
                pressed: true,
                physical_key: None,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        };
        ctx.run_ui(raw, |ui| {
            app.handle_keyboard_input(ui.ctx(), 0.);
            assert!(!crate::modal_focus::shortcuts_allowed(ui.ctx()));
        })
        .textures_delta
        .clear();
        assert!(
            !app.timeline.tempo_lane.editing(),
            "Escape must close the tempo window, not release notes behind it"
        );
    }

    #[test]
    fn tempo_marker_cannot_create_or_break_a_linked_recording_scope() {
        let mut project = Project::default();
        project.tracks.clear();
        project.transport.bpm = 120.0;
        let near = project.add_track("Near").unwrap();
        let far = project.add_track("Far").unwrap();
        for t in [near, far] {
            project.track_mut(t).unwrap().edit_group = 1;
        }
        let a = project
            .add_audio_clip(near, "Near", "near.wav", 1920, 5760)
            .unwrap();
        let b = project
            .add_audio_clip(far, "Far", "far.wav", 1920, 4320)
            .unwrap();
        project.audio_clip_mut(near, a).unwrap().source_window_secs = Some(3.0);
        let c = project.audio_clip_mut(far, b).unwrap();
        c.source_window_secs = Some(2.25);
        c.follow_tempo = true;
        let before = project.clone();
        let mut status = None;
        assert!(!apply_edit(
            &mut project,
            TempoEdit {
                previous_tick: None,
                point: TempoPoint {
                    tick: 1920,
                    bpm: 90.0
                }
            },
            false,
            &mut status
        ));
        assert!(status.as_deref().unwrap().contains("linked microphones"));
        assert_eq!(project, before);
        let mut status = None;
        assert!(apply_edit(
            &mut project,
            TempoEdit {
                previous_tick: None,
                point: TempoPoint {
                    tick: 1920,
                    bpm: 100.0
                }
            },
            false,
            &mut status
        ));
        assert!(status.is_none());
        assert!(project.linked_audio_members(near, a).is_none());
    }
}
