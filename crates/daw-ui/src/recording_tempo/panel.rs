//! The window: the take with its beats, and what setting the tempo will do.

use daw_core::{GridDivision, OtherParts, SignatureMap, beat_in_thirds};
use daw_transcribe::beats::{FASTEST, SLOWEST};
use eframe::egui::{self, Align2, FontId, Pos2, Rect, Sense, Stroke, Ui, pos2, vec2};

use super::marks::{Marks, Verdict};
use super::{CHANGED, Take};
use crate::DawApp;
use crate::modal_focus::Window;
use crate::theme::{self, Button, Icon, Size, palette, role};

const DETAIL: f32 = 132.0;
const OVERVIEW: f32 = 30.0;
/// The nearest and furthest the detail zooms.
const SPANS: (f64, f64) = (1.5, 60.0);

enum Action {
    Play,
    Apply,
    Listen,
}

/// What the song adds to what the take knows.
struct Song {
    meter: SignatureMap,
    /// Whether there is MIDI that could go either way.
    choice: bool,
    fixed_parts: bool,
    busy: bool,
}

pub(super) fn clock(secs: f64) -> String {
    let whole = secs.max(0.0) as u64;
    format!("{}:{:02}", whole / 60, whole % 60)
}

impl DawApp {
    pub(crate) fn draw_recording_tempo(&mut self, ctx: &egui::Context, now: f64) {
        if !self.recording_tempo.open || self.start_screen_visible() {
            self.stop_recording_tempo_playback();
            return;
        }
        self.update_recording_tempo(ctx, now);
        let (choice, fixed_parts) = self.project.midi_choices();
        let song = Song {
            meter: self.project.signature_map(),
            choice,
            fixed_parts,
            busy: self.recording_tempo_busy(),
        };
        let free = self
            .recording_tempo
            .take
            .as_ref()
            .is_some_and(|take| take.others.is_none())
            && self.project.midi_was_played_freely();
        let Some(take) = &mut self.recording_tempo.take else {
            self.recording_tempo.open = false;
            return;
        };
        if !song.choice {
            take.others = Some(if song.fixed_parts {
                OtherParts::OnBars
            } else {
                OtherParts::WithRecording
            });
        }
        let others = *take.others.get_or_insert(if free {
            OtherParts::WithRecording
        } else {
            OtherParts::OnBars
        });
        take.plan = (take.marks.list.len() >= 2).then(|| {
            self.project
                .plan_tempo(&take.performance(others), take.run.start_secs)
        });
        let mut open = true;
        let mut action = None;
        let room = ctx.content_rect();
        let width = 820.0_f32.min(room.width() - 48.0);
        egui::Window::new(theme::window_title("Tempo from Recording"))
            .id(Window::RecordingTempo.id())
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_pos(pos2(
                room.center().x - width * 0.5,
                (room.center().y - 270.0).max(40.0),
            ))
            .show(ctx, |ui| {
                ui.set_width(width);
                // Everything but the buttons scrolls on a small screen.
                action = egui::ScrollArea::vertical()
                    .max_height((room.height() - 170.0).max(160.0))
                    .show(ui, |ui| take.panel(ui, &song))
                    .inner;
                if !take.marks.list.is_empty() && take.stale.is_none() {
                    action = take.buttons(ui, &song).or(action.take());
                }
            });
        if !open {
            self.recording_tempo.open = false;
            self.stop_recording_tempo_playback();
            return;
        }
        match action {
            Some(Action::Play) => self.toggle_recording_tempo_playback(),
            Some(Action::Apply) => self.apply_recording_tempo(now),
            Some(Action::Listen) => {
                self.stop_recording_tempo_playback();
                self.recording_tempo.take = None;
                self.open_recording_tempo(now);
            }
            None => {}
        }
    }
}

impl Take {
    fn panel(&mut self, ui: &mut Ui, song: &Song) -> Option<Action> {
        ui.spacing_mut().item_spacing.y = 8.0;
        ui.horizontal(|ui| {
            ui.label(theme::heading(&self.run.name));
            let clips = match self.run.pieces.len() {
                1 => String::new(),
                n => format!("{n} clips · "),
            };
            ui.weak(format!("{clips}{}", clock(self.run.secs)));
        });
        let warn = ui.visuals().warn_fg_color;
        if let Some(reason) = self.stale {
            let mut again = false;
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(warn, reason);
                if reason == CHANGED {
                    again = ui.add(Button::new("Find Beats Again").small()).clicked();
                }
            });
            return again.then_some(Action::Listen);
        }
        if let Some(problem) = &self.problem {
            ui.colored_label(warn, problem);
        }
        let listening = self.job.as_ref().is_some_and(|job| job.listening);
        if self.marks.list.is_empty() {
            if listening {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Finding the beats…");
                });
            }
            return None;
        }
        let mut action = None;
        self.verdict(ui);
        self.overview(ui);
        self.detail(ui, song, listening);
        ui.add_enabled_ui(!listening, |ui| {
            action = self.tools(ui, song.busy);
            ui.separator();
            self.choices(ui, song);
        });
        self.outcome(ui, song);
        action
    }

    fn buttons(&mut self, ui: &mut Ui, song: &Song) -> Option<Action> {
        let mut action = None;
        let listening = self.job.as_ref().is_some_and(|job| job.listening);
        theme::footer(ui, |ui| {
            let ready = matches!(self.plan, Some(Ok(_)))
                && self.trusted()
                && self.job.is_none()
                && !song.busy;
            let set = ui.add_enabled(ready, Button::primary("Set Song Tempo"));
            if set
                .on_disabled_hover_text(if song.busy {
                    "Finish recording or processing first"
                } else if !self.trusted() {
                    "Listen to the beats first, then tick the box"
                } else {
                    "Fix the beats first"
                })
                .clicked()
            {
                action = Some(Action::Apply);
            }
            let changed = self.marks != self.found;
            if ui
                .add_enabled(
                    changed && !listening,
                    Button::new("Start Over").tooltip("Go back to the beats as they were found"),
                )
                .clicked()
            {
                self.remember();
                self.marks = self.found.clone();
                self.selected = None;
                self.bar = None;
            }
            if ui
                .add_enabled(
                    !self.undo.is_empty() && !listening,
                    Button::new("Undo Beat Edit"),
                )
                .clicked()
                && let Some(last) = self.undo.pop()
            {
                self.marks = last;
                self.selected = None;
            }
        });
        action
    }

    fn verdict(&mut self, ui: &mut Ui) {
        let warn = ui.visuals().warn_fg_color;
        match self.marks.verdict() {
            Verdict::Clear => {
                ui.label("The beat is clear. Listen with clicks before you set the tempo.");
            }
            Verdict::Places(places) => {
                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(warn, "The beat is unclear at");
                    for (from, to) in places.iter().take(4) {
                        let text = format!("{} to {}", clock(*from), clock(*to));
                        if ui.link(text).on_hover_text("Show it").clicked() {
                            self.show(*from, *to);
                            self.cursor = (*from - 1.0).max(0.0);
                        }
                    }
                    if places.len() > 4 {
                        ui.weak(format!("and {} more", places.len() - 4));
                    }
                    ui.label("Check the yellow beats.");
                });
            }
            Verdict::Unclear => {
                ui.colored_label(
                    warn,
                    "No steady beat found. These are guesses, so they may be wrong.",
                );
                theme::checkbox(
                    ui,
                    &mut self.checked,
                    "I listened with clicks, and the beats are right",
                );
            }
        }
    }

    fn show(&mut self, from: f64, to: f64) {
        let span = self.view.1.max((to - from) * 1.2).clamp(SPANS.0, SPANS.1);
        self.view = (from - (span - (to - from)) * 0.3, span);
        self.keep_in_view();
    }

    fn keep_in_view(&mut self) {
        let span = self
            .view
            .1
            .clamp(SPANS.0, SPANS.1)
            .min(self.run.secs.max(SPANS.0));
        let last = (self.run.secs - span).max(0.0);
        self.view = (self.view.0.clamp(0.0, last), span);
    }

    /// The whole take, its tempo over time, and where the detail is.
    fn overview(&mut self, ui: &mut Ui) {
        let (rect, response) = ui.allocate_exact_size(
            vec2(ui.available_width(), OVERVIEW),
            Sense::click_and_drag(),
        );
        response
            .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Group, true, "Whole recording"));
        let secs = self.run.secs.max(1e-3);
        let x = |t: f64| rect.left() + (t / secs) as f32 * rect.width();
        if let Some(at) = response.interact_pointer_pos() {
            let t = f64::from((at.x - rect.left()) / rect.width()) * secs;
            self.view.0 = t - self.view.1 * 0.5;
            self.keep_in_view();
        }
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, theme::radius::SM, palette::bg0());
        self.waves(&painter, rect, (0.0, secs), palette::text_faint());
        for pair in self.marks.list.windows(2).filter(|m| !m[0].sure) {
            let doubt = Rect::from_x_y_ranges(x(pair[0].secs)..=x(pair[1].secs), rect.y_range());
            painter.rect_filled(doubt, 0.0, ui.visuals().warn_fg_color.gamma_multiply(0.22));
        }
        // The tempo, over four beats at a time.
        let speeds: Vec<(f64, f64)> = self
            .marks
            .list
            .windows(5)
            .map(|m| (m[2].secs, 4.0 / (m[4].secs - m[0].secs)))
            .collect();
        let (low, high) = speeds
            .iter()
            .fold((f64::MAX, 0.0_f64), |(a, b), s| (a.min(s.1), b.max(s.1)));
        if high > 0.0 {
            // Small changes stay small: a tenth is the least it stretches to.
            let middle = (low + high) * 0.5;
            let reach = (high - low).max(middle * 0.1) * 0.5;
            let line: Vec<Pos2> = speeds
                .iter()
                .map(|(t, v)| {
                    let up = ((v - middle) / reach) as f32;
                    pos2(x(*t), rect.center().y - up * (rect.height() * 0.5 - 4.0))
                })
                .collect();
            painter.add(egui::Shape::line(line, Stroke::new(1.5, role::accent())));
        }
        let shown = Rect::from_x_y_ranges(
            x(self.view.0)..=x(self.view.0 + self.view.1),
            rect.y_range(),
        );
        painter.rect_stroke(
            shown.shrink(0.5),
            2.0,
            Stroke::new(1.0, palette::text_muted()),
            egui::StrokeKind::Inside,
        );
        painter.vline(
            x(self.cursor),
            rect.y_range(),
            Stroke::new(1.0, role::PLAYHEAD),
        );
        response.on_hover_text("The whole take, with its tempo as a line. Click to go there.");
    }

    fn waves(&self, painter: &egui::Painter, rect: Rect, view: (f64, f64), color: egui::Color32) {
        let x = |t: f64| rect.left() + ((t - view.0) / view.1) as f32 * rect.width();
        for piece in &self.run.pieces {
            if piece.end < view.0 || piece.start > view.0 + view.1 {
                continue;
            }
            let (from, to) = (piece.start.max(view.0), piece.end.min(view.0 + view.1));
            let part = Rect::from_x_y_ranges(x(from)..=x(to), rect.y_range());
            crate::timeline::draw_waveform(painter, part, &piece.audio, piece.gain, color, |u| {
                piece.fraction(from + u * (to - from))
            });
        }
    }

    /// A few seconds up close, where the beats can be moved.
    fn detail(&mut self, ui: &mut Ui, song: &Song, locked: bool) {
        const HEADER: f32 = 20.0;
        let (rect, response) =
            ui.allocate_exact_size(vec2(ui.available_width(), DETAIL), Sense::click_and_drag());
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Group, true, "Beats"));
        // Follow what is playing.
        if self.playing.is_some()
            && !(self.view.0..self.view.0 + self.view.1 * 0.95).contains(&self.cursor)
        {
            self.view.0 = self.cursor - self.view.1 * 0.05;
            self.keep_in_view();
        }
        if response.hovered() {
            let (scroll, zoom, at) = ui.input(|i| {
                (
                    i.smooth_scroll_delta(),
                    i.zoom_delta(),
                    i.pointer.hover_pos(),
                )
            });
            if zoom != 1.0
                && let Some(at) = at
            {
                let f = f64::from((at.x - rect.left()) / rect.width());
                let held = self.view.0 + f * self.view.1;
                let span = (self.view.1 / f64::from(zoom)).clamp(SPANS.0, SPANS.1);
                self.view = (held - f * span, span);
                self.keep_in_view();
            } else if scroll != egui::Vec2::ZERO {
                let by = if scroll.x.abs() > scroll.y.abs() {
                    scroll.x
                } else {
                    scroll.y
                };
                self.view.0 -= f64::from(by / rect.width()) * self.view.1;
                self.keep_in_view();
                // The window behind it must not scroll too.
                ui.input_mut(|i| i.smooth_scroll_delta = egui::Vec2::ZERO);
            }
        }
        let view = self.view;
        let x = |t: f64| rect.left() + ((t - view.0) / view.1) as f32 * rect.width();
        let time = |x: f32| view.0 + f64::from((x - rect.left()) / rect.width()) * view.1;
        let hit = |marks: &Marks, at: Pos2| -> Option<usize> {
            marks
                .nearest(time(at.x))
                .filter(|&i| (x(marks.list[i].secs) - at.x).abs() <= 7.0)
        };
        let hovered = response
            .hover_pos()
            .and_then(|at| hit(&self.marks, at))
            .filter(|_| !locked);
        if !locked {
            if response.drag_started()
                && let Some(at) = ui.input(|i| i.pointer.press_origin())
            {
                self.selected = hit(&self.marks, at);
                self.dragging = self.selected.is_some();
                if self.dragging {
                    self.remember();
                }
            }
            if self.dragging
                && let (Some(i), Some(at)) = (self.selected, response.interact_pointer_pos())
            {
                let aim = time(at.x);
                let free = ui.input(|i| i.modifiers.alt);
                // Stick to an attack that is only a few pixels away.
                let reach = (6.0 / f64::from(rect.width()) * view.1).min(0.03);
                let secs = self
                    .finder
                    .as_ref()
                    .filter(|_| !free)
                    .and_then(|f| f.attack_near(aim, reach))
                    .filter(|s| (s - aim).abs() <= reach)
                    .unwrap_or(aim);
                self.marks.move_to(i, secs);
            }
            if response.drag_stopped() || !ui.input(|i| i.pointer.any_down()) {
                if self.dragging && self.undo.last() == Some(&self.marks) {
                    self.undo.pop();
                }
                self.dragging = false;
            }
            if response.double_clicked()
                && let Some(at) = response.interact_pointer_pos()
                && hovered.is_none()
            {
                self.add_beat(time(at.x));
            } else if response.clicked()
                && let Some(at) = response.interact_pointer_pos()
            {
                self.selected = hovered;
                if hovered.is_none() && self.playing.is_none() {
                    self.cursor = time(at.x).clamp(0.0, self.run.secs);
                }
            }
            if response.secondary_clicked()
                && let Some(at) = response.interact_pointer_pos()
            {
                self.selected = hit(&self.marks, at);
                self.menu_at = time(at.x);
            }
        }

        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, theme::radius::SM, palette::bg0());
        let body = Rect::from_min_max(rect.min + vec2(0.0, HEADER), rect.max);
        self.waves(&painter, body, view, palette::text_faint());
        let warn = ui.visuals().warn_fg_color;
        let bar = self.bar_beats();
        let ticks = match &self.plan {
            Some(Ok(plan)) => Some(&plan.ticks),
            _ => None,
        };
        let mut next_label = f32::MIN;
        for (i, mark) in self.marks.list.iter().enumerate() {
            let at = x(mark.secs);
            if at < rect.left() - 20.0 || at > rect.right() + 20.0 {
                continue;
            }
            let tick = ticks.and_then(|t| t.get(i)).copied();
            let starts = tick.map_or(i % bar == self.marks.downbeat % bar, |t| {
                song.meter.floor(t, GridDivision::Bar) == t
            });
            let color = if mark.sure { role::accent() } else { warn };
            let chosen = self.selected == Some(i) || hovered == Some(i);
            let width = match (starts, chosen) {
                (_, true) => 3.0,
                (true, _) => 2.0,
                _ => 1.0,
            };
            let from = if starts { rect.top() + 4.0 } else { body.top() };
            painter.vline(
                at,
                from..=body.bottom(),
                Stroke::new(width, color.gamma_multiply(if starts { 1.0 } else { 0.75 })),
            );
            if mark.by_hand {
                painter.circle_filled(pos2(at, body.bottom() - 5.0), 3.5, color);
            }
            if starts
                && let Some(tick) = tick
                && at + 4.0 > next_label
            {
                let text = (song.meter.bar_index(tick) + 1).to_string();
                let drawn = painter.text(
                    pos2(at + 5.0, rect.top() + 3.0),
                    Align2::LEFT_TOP,
                    text,
                    FontId::proportional(12.0),
                    palette::text(),
                );
                next_label = drawn.right() + 4.0;
            }
        }
        if (view.0..=view.0 + view.1).contains(&self.cursor) {
            painter.vline(
                x(self.cursor),
                rect.y_range(),
                Stroke::new(1.5, role::PLAYHEAD),
            );
        }
        if hovered.is_some() || self.dragging {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
        if locked {
            return;
        }
        response.context_menu(|ui| {
            if let Some(i) = self.selected {
                if ui.button("Start a Bar Here").clicked() {
                    self.remember();
                    let bar = self.bar_beats();
                    self.marks.start_bar_at(i, bar);
                    ui.close();
                }
                if ui.button("Delete Beat").clicked() {
                    self.remember();
                    self.marks.remove(i);
                    self.selected = None;
                    ui.close();
                }
            } else if ui.button("Add Beat Here").clicked() {
                self.add_beat(self.menu_at);
                ui.close();
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.weak(
                "Drag a beat to move it. Double-click to add one. Right-click for more. Ctrl+scroll zooms.",
            );
        });
    }

    fn add_beat(&mut self, secs: f64) {
        let secs = self
            .finder
            .as_ref()
            .and_then(|f| f.attack_near(secs, 0.03))
            .unwrap_or(secs)
            .clamp(0.0, self.run.secs);
        self.remember();
        self.selected = self.marks.add(secs);
        if self.selected.is_none() {
            self.undo.pop();
        }
    }

    fn tools(&mut self, ui: &mut Ui, busy: bool) -> Option<Action> {
        let mut action = None;
        ui.horizontal_wrapped(|ui| {
            let playing = self.playing.is_some();
            let (text, icon) = if playing {
                ("Stop", Icon::Stop)
            } else {
                ("Listen", Icon::Play)
            };
            if ui
                .add_enabled(
                    !busy,
                    Button::new(text)
                        .with_icon(icon)
                        .tooltip("Play the recording from the line, without changing the song"),
                )
                .clicked()
            {
                action = Some(Action::Play);
            }
            ui.add_enabled_ui(!playing, |ui| {
                theme::checkbox(ui, &mut self.clicks, "Clicks on beats");
            });
            theme::divider_v(ui, 20.0);
            let mut bpm = self
                .typed
                .or_else(|| self.marks.bpm())
                .unwrap_or(120.0)
                .round();
            let field = egui::DragValue::new(&mut bpm)
                .range(SLOWEST..=FASTEST)
                .suffix(" beats a minute");
            let speed = theme::value_box(ui, field)
                .on_hover_text("Type about how fast you played to look for the beats again");
            if speed.changed() {
                self.typed = Some(bpm);
            }
            if (speed.lost_focus() || speed.drag_stopped())
                && let Some(bpm) = self.typed.take()
            {
                self.search_again(Some(bpm));
            }
            if ui
                .add_enabled(
                    self.marks.list.len() >= 4,
                    Button::new("Half").tooltip("Count every other beat"),
                )
                .clicked()
            {
                self.remember();
                self.marks.halve();
                self.guess_bar_lines();
                self.selected = None;
            }
            let Some(finder) = self.finder.clone() else {
                return;
            };
            if ui
                .add(Button::new("Double").tooltip("Count a beat between each two"))
                .clicked()
            {
                self.remember();
                self.marks.double(&finder);
                self.guess_bar_lines();
                self.selected = None;
            }
            let (parts, name) = if beat_in_thirds(self.meter) {
                (3, "Shift ⅓ Beat")
            } else {
                (2, "Shift ½ Beat")
            };
            if ui
                .add(
                    Button::new(name)
                        .tooltip("For when the clicks land between the beats instead of on them"),
                )
                .clicked()
            {
                self.remember();
                self.marks.shift(parts, &finder);
                self.selected = None;
            }
            theme::divider_v(ui, 20.0);
            ui.label("Bar lines");
            for (by, icon, tip) in [
                (-1, Icon::ChevronLeft, "Start the bars one beat earlier"),
                (1, Icon::ChevronRight, "Start the bars one beat later"),
            ] {
                if ui.add(Button::icon(icon).tooltip(tip)).clicked() {
                    self.remember();
                    let bar = self.bar_beats();
                    self.marks.slide_bars(by, bar);
                }
            }
        });
        if self.marks.list.iter().any(|m| m.by_hand) {
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add(Button::new("Find the Others Again").small())
                    .clicked()
                {
                    self.search_again(self.marks.bpm());
                }
                ui.weak("Keeps the beats you placed and looks for the rest around them.");
            });
        }
        action
    }

    fn choices(&mut self, ui: &mut Ui, song: &Song) {
        egui::Grid::new("recording_tempo_choices")
            .num_columns(2)
            .spacing(vec2(16.0, 8.0))
            .show(ui, |ui| {
                ui.label("First full bar");
                ui.horizontal(|ui| {
                    let now = match &self.plan {
                        Some(Ok(plan)) => plan.bar,
                        _ => self.bar.unwrap_or(0),
                    };
                    let mut shown = now + 1;
                    let field = egui::DragValue::new(&mut shown)
                        .range(1..=9_999)
                        .prefix("Bar ")
                        .speed(0.05);
                    if theme::value_box(ui, field).changed() {
                        self.bar = Some(shown - 1);
                    }
                    if self.bar.is_some() && ui.add(Button::new("Automatic").small()).clicked() {
                        self.bar = None;
                    }
                });
                ui.end_row();
                ui.label("Grid");
                theme::segmented_with_tips(
                    ui,
                    "recording_tempo_grid",
                    &mut self.every_beat,
                    &[(false, "Follow Smoothly"), (true, "Meet Every Beat")],
                    &[
                        "Changes tempo only where the playing does, within 10 ms of each beat",
                        "Changes tempo at every beat, so the grid copies each small early or late one",
                    ],
                    Size::Small,
                );
                ui.end_row();
                if song.choice
                    && let Some(others) = &mut self.others
                {
                    ui.label("MIDI in the song");
                    theme::segmented_with_tips(
                        ui,
                        "recording_tempo_others",
                        others,
                        &[
                            (OtherParts::OnBars, "Stay on Its Bars"),
                            (OtherParts::WithRecording, "Stay with the Recording"),
                        ],
                        &[
                            "For parts written on the grid. They play at the new tempo.",
                            "For parts you played along to the recording. They keep their timing.",
                        ],
                        Size::Small,
                    );
                    ui.end_row();
                }
            });
    }

    /// What will happen, in words.
    fn outcome(&self, ui: &mut Ui, song: &Song) {
        let plan = match &self.plan {
            Some(Ok(plan)) => plan,
            Some(Err(reason)) => {
                ui.colored_label(ui.visuals().warn_fg_color, *reason);
                return;
            }
            None => return,
        };
        let changes = plan.points.len() + 1;
        let tempo = if plan.fastest - plan.slowest < 0.5 {
            format!("{:.1} BPM throughout", plan.average)
        } else {
            format!("{:.0} to {:.0} BPM", plan.slowest, plan.fastest)
        };
        let changes = match changes {
            1 => String::new(),
            n => format!(", in {n} steps"),
        };
        let moves = if let Some(approach) = plan.approach {
            format!(
                "The bar before it plays at {approach:.0} BPM to meet your first beat. No recording moves."
            )
        } else if plan.shift_secs.abs() < 0.001 {
            "No recording moves.".to_owned()
        } else {
            format!(
                "Every recording moves {:.2} s {} together, so your first full bar starts on a bar line.",
                plan.shift_secs.abs(),
                if plan.shift_secs > 0.0 {
                    "later"
                } else {
                    "earlier"
                },
            )
        };
        ui.label(format!(
            "The song will play at {tempo}{changes}. {moves} Recordings keep their sound and speed."
        ));
        let rest = match plan.others {
            OtherParts::WithRecording if song.choice && song.fixed_parts => {
                "MIDI you played keeps its timing against the recording. Step patterns and loops stay on their bars."
            }
            OtherParts::WithRecording if song.choice => {
                "MIDI keeps its timing against the recording, and markers move with it."
            }
            OtherParts::WithRecording => "Markers move with the recording.",
            OtherParts::OnBars => {
                "MIDI, step patterns, loops and markers stay on their bars and follow the new tempo."
            }
        };
        ui.weak(rest);
    }
}
