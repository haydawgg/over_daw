use super::*;
use crate::{auto_write::AutoLaneKind, mixer, track_colors::track_accent_color, track_slider_undo};
use egui::{Align2, Color32, FontId, Key, Pos2, Rect, RichText, Stroke, pos2, vec2};

pub(super) struct Source {
    pub(super) id: u64,
    pub(super) name: String,
    pub(super) color: Color32,
    pub(super) pan: f32,
    pub(super) gain: f32,
    pub(super) fixed: bool,
    pub(super) pan_read: bool,
    pub(super) level_read: bool,
    pub(super) muted: bool,
    pub(super) peak: f32,
    /// A VCA: a level-only group handle. It has no pan, and moving it scales
    /// its members, whose own dots keep their pre-VCA positions.
    pub(super) vca: bool,
    /// The VCA this track follows, by name.
    pub(super) under_vca: Option<String>,
}

impl DawApp {
    pub(super) fn field_sources(&self) -> Vec<Source> {
        let tick = self.transport.playhead_tick;
        self.project
            .tracks
            .iter()
            .map(|t| {
                let pan_lane = t.pan_automation.is_active();
                let level_lane = t.volume_automation.is_active();
                let read = self.project.transport.playing && !self.auto_writes_track(t.id);
                let vca = t.is_vca();
                let pan_read = read && pan_lane && !vca;
                let level_read = read && level_lane;
                let (l, r) = self
                    .latest_telemetry
                    .as_ref()
                    .map_or((0., 0.), |s| s.track_peak(t.id));
                Source {
                    id: t.id,
                    name: t.name.clone(),
                    color: track_accent_color(t),
                    muted: t.muted,
                    fixed: t.is_frozen(),
                    pan: if vca {
                        0.
                    } else if pan_read {
                        t.pan_automation.value_at(tick).unwrap_or(t.pan)
                    } else {
                        t.pan
                    },
                    gain: if level_read {
                        t.volume_automation.value_at(tick).unwrap_or(t.volume)
                    } else {
                        t.volume
                    },
                    pan_read,
                    level_read,
                    peak: l.max(r),
                    vca,
                    under_vca: t
                        .vca
                        .and_then(|id| self.project.track(id))
                        .map(|v| v.name.clone()),
                }
            })
            .collect()
    }

    /// The source the field edits: the Mixer's selected track.
    fn field_source(&self, sources: &[Source]) -> Option<u64> {
        self.selected_track_id
            .filter(|id| sources.iter().any(|s| s.id == *id))
    }

    /// One two-axis gesture shares the main editor's frame transaction. Never
    /// upsert/rebuild the track to move a dot: routing, sends and arming stay
    /// put. It takes the faders' path: the same commands, and the same live
    /// automation write (Touch, Latch, Write or Trim) while playing.
    pub(super) fn set_field_mix(
        &mut self,
        id: u64,
        pan: Option<f32>,
        gain: Option<f32>,
        time: f64,
    ) {
        let live_write = self.auto_writes_track(id);
        let read = self.project.transport.playing && !live_write;
        let Some(t) = self.project.track(id) else {
            return;
        };
        if t.is_frozen() {
            return;
        }
        let pan = pan
            .filter(|v| v.is_finite() && !t.is_vca() && !(read && t.pan_automation.is_active()))
            .map(|x| x.clamp(-1., 1.))
            .filter(|v| (*v - t.pan).abs() > 0.00001);
        let gain = gain
            .filter(|v| v.is_finite() && !(read && t.volume_automation.is_active()))
            .map(|x| x.clamp(0., 1.5))
            .filter(|v| (*v - t.volume).abs() > 0.00001);
        if pan.is_none() && gain.is_none() {
            return;
        }
        if live_write {
            // Open both lanes before moving either control. A later axis can
            // join an existing gesture without a frame snapshot; Touch needs
            // its original return level and Trim needs its original offset.
            if let Some(p) = pan {
                self.note_auto_write(id, AutoLaneKind::Pan, p, time);
            }
            if let Some(v) = gain {
                self.note_auto_write(id, AutoLaneKind::Volume, v, time);
            }
        }
        let Some(t) = self.project.track_mut(id) else {
            return;
        };
        if let Some(p) = pan {
            t.pan = p;
        }
        if let Some(v) = gain {
            t.volume = v;
        }
        if let Some(p) = pan {
            self.send_command(Command::SetTrackPan {
                track_id: id,
                pan: p,
            });
        }
        if let Some(v) = gain {
            self.send_command(Command::SetTrackVolume {
                track_id: id,
                volume: v,
            });
        }
    }

    pub(super) fn sound_field(&mut self, ui: &mut egui::Ui, time: f64, edits: &mut FrameEdits) {
        let sources = self.field_sources();
        if sources.is_empty() {
            ui.label("Add a track to place it in the stereo field.");
            return;
        }
        let selected = self.field_source(&sources);
        let reveal = self.live_views.field_selection != selected;
        self.live_views.field_selection = selected;
        let available = ui.available_height().min(ui.clip_rect().height());
        let bank = available >= 430. && ui.available_width() >= 620.;
        let height = (available - if bank { 126. } else { 0. }).clamp(170., 920.);
        if ui.available_width() >= 620. {
            let controls_w = 270.;
            let column = egui::Layout::top_down(egui::Align::Min);
            ui.horizontal_top(|ui| {
                let plot_w = ui.available_width() - controls_w - 12.;
                ui.allocate_ui_with_layout(vec2(plot_w, height), column, |ui| {
                    ui.set_width(plot_w);
                    self.field_plot(ui, &sources, height, time, edits);
                });
                ui.add_space(12.);
                ui.allocate_ui_with_layout(vec2(controls_w, height), column, |ui| {
                    ui.set_width(controls_w);
                    self.field_controls(ui, &sources, time, edits, reveal);
                });
            });
        } else {
            self.field_plot(ui, &sources, height.min(240.), time, edits);
            ui.add_space(6.);
            self.field_controls(ui, &sources, time, edits, reveal);
        }
        if bank {
            ui.add_space(8.);
            self.field_bank(ui, &sources, time, edits, reveal);
        }
    }

    fn field_bank(
        &mut self,
        ui: &mut egui::Ui,
        sources: &[Source],
        time: f64,
        edits: &mut FrameEdits,
        reveal: bool,
    ) {
        let selected = self.field_source(sources);
        egui::ScrollArea::horizontal()
            .id_salt("field_levels")
            .show(ui, |ui| {
                ui.horizontal_top(|ui| {
                    for s in sources {
                        ui.push_id(s.id, |ui| {
                            let card = egui::Frame::new()
                                .fill(theme::palette::CARD)
                                .corner_radius(5.)
                                .inner_margin(7.)
                                .show(ui, |ui| {
                                    ui.vertical(|ui| {
                                        ui.set_width(141.);
                                        if ui
                                            .add(
                                                egui::Button::selectable(
                                                    selected == Some(s.id),
                                                    &s.name,
                                                )
                                                .truncate(),
                                            )
                                            .on_hover_text(&s.name)
                                            .clicked()
                                        {
                                            self.selected_track_id = Some(s.id);
                                        }
                                        let db = mixer::gain_to_db(s.gain);
                                        let (meter, _) = ui.allocate_exact_size(
                                            vec2(ui.available_width(), 4.),
                                            egui::Sense::hover(),
                                        );
                                        ui.painter().rect_filled(meter, 2., theme::palette::BG0);
                                        let mut peak = meter;
                                        peak.set_width(
                                            meter.width() * mixer::gain_to_fader(s.peak),
                                        );
                                        ui.painter().rect_filled(
                                            peak,
                                            2.,
                                            if s.muted { MUTED } else { s.color },
                                        );
                                        ui.label(
                                            RichText::new(format!(
                                                "{}   {db:+.1} dB",
                                                if s.vca {
                                                    "VCA".into()
                                                } else {
                                                    mixer::format_pan(s.pan)
                                                }
                                            ))
                                            .size(13.0)
                                            .color(
                                                if selected == Some(s.id) {
                                                    FIELD
                                                } else {
                                                    theme::palette::TEXT
                                                },
                                            ),
                                        );
                                        let mut level = mixer::gain_to_fader(s.gain);
                                        ui.spacing_mut().slider_width = ui.available_width();
                                        let r = ui
                                            .add_enabled(
                                                !s.fixed && !s.level_read,
                                                egui::Slider::new(&mut level, 0.0..=1.0)
                                                    .show_value(false),
                                            )
                                            .on_hover_text(format!("{} level", s.name));
                                        if r.changed() {
                                            self.set_field_mix(
                                                s.id,
                                                None,
                                                Some(mixer::fader_to_gain(level)),
                                                time,
                                            );
                                        }
                                        track_slider_undo(
                                            &r,
                                            &mut edits.gesture,
                                            &mut edits.discrete,
                                        );
                                    });
                                });
                            if reveal && selected == Some(s.id) {
                                card.response.scroll_to_me(None);
                            }
                        });
                    }
                });
            });
    }

    fn field_plot(
        &mut self,
        ui: &mut egui::Ui,
        sources: &[Source],
        height: f32,
        time: f64,
        edits: &mut FrameEdits,
    ) {
        let source = self.field_source(sources);
        let h = (height - 18.).max(140.);
        let (outer, response) =
            ui.allocate_exact_size(vec2(ui.available_width(), h), egui::Sense::click_and_drag());
        let painter = ui.painter_at(outer);
        let bg = theme::palette::FIELD_SURFACE;
        painter.rect_filled(outer, 8., bg);
        let plot = Rect::from_min_max(outer.min + vec2(41., 20.), outer.max - vec2(20., 23.));
        if !plot.is_positive() {
            return;
        }
        let center = plot.center();
        let grid = theme::palette::FIELD_GRID;
        for p in [-1., -0.5, 0., 0.5, 1.] {
            let x = point(plot, p, 1.).x;
            painter.line_segment(
                [pos2(x, plot.top()), pos2(x, plot.bottom())],
                Stroke::new(1., grid),
            );
        }
        for (db, label) in [
            (3.5, "+3.5"),
            (0., "0 dB"),
            (-12., "−12"),
            (-24., "−24"),
            (-60., "−∞"),
        ] {
            let y = point(plot, 0., mixer::db_to_gain(db)).y;
            painter.line_segment([pos2(plot.left(), y), pos2(plot.right(), y)], (1., grid));
            painter.text(
                pos2(plot.left() - 4., y),
                Align2::RIGHT_CENTER,
                label,
                FontId::monospace(10.5),
                MUTED,
            );
        }
        for (x, s) in [
            (plot.left(), "L"),
            (center.x, "CENTER"),
            (plot.right(), "R"),
        ] {
            painter.text(
                pos2(x, outer.bottom() - 12.),
                Align2::CENTER_CENTER,
                s,
                FontId::monospace(10.5),
                FIELD,
            );
        }
        let dots = dot_positions(plot, sources);
        for (s, p) in sources.iter().zip(&dots) {
            let actual = point(plot, s.pan, s.gain);
            if actual.distance(*p) > 3. {
                painter.line_segment([actual, *p], (1., theme::alpha(s.color, 115)));
            }
        }
        field_labels(&painter, plot, sources, &dots, source);
        for selected in [false, true] {
            for (n, s) in sources
                .iter()
                .enumerate()
                .filter(|(_, s)| (Some(s.id) == source) == selected)
            {
                let p = dots[n];
                let c = if s.muted { MUTED } else { s.color };
                let r = if selected { 14. } else { 11. };
                if s.vca {
                    // A group handle: a bar across the centre, level only.
                    let handle = Rect::from_center_size(p, vec2(46., 12.));
                    if selected {
                        painter.rect_stroke(
                            handle.expand(4.),
                            6.,
                            (1.5, FIELD),
                            egui::StrokeKind::Outside,
                        );
                    }
                    painter.rect(
                        handle,
                        6.,
                        bg,
                        Stroke::new(if selected { 2. } else { 1. }, c),
                        egui::StrokeKind::Inside,
                    );
                    painter.text(p, Align2::CENTER_CENTER, "VCA", FontId::monospace(10.5), c);
                    continue;
                }
                if selected {
                    painter.circle_stroke(p, r + 4., (1.5, FIELD));
                }
                if s.peak > 0.005 && !s.muted {
                    painter.circle_stroke(
                        p,
                        r + 5. + s.peak.min(1.) * 6.,
                        (1., c.gamma_multiply(0.65)),
                    );
                }
                painter.circle(p, r, bg, Stroke::new(if selected { 2. } else { 1. }, c));
                painter.text(
                    p,
                    Align2::CENTER_CENTER,
                    (n + 1).to_string(),
                    FontId::monospace(10.5),
                    c,
                );
            }
        }
        if response.clicked() || response.drag_started() {
            let hit = ui
                .input(|i| i.pointer.press_origin())
                .or(response.interact_pointer_pos());
            if let Some(p) = hit {
                // A roster-selected dot wins ties when sources have identical positions.
                if let Some((s, _)) = sources
                    .iter()
                    .zip(&dots)
                    .filter(|(s, at)| {
                        if s.vca {
                            (at.x - p.x).abs() <= 27. && (at.y - p.y).abs() <= 12.
                        } else {
                            at.distance(p) <= 18.
                        }
                    })
                    .min_by(|(a, at_a), (b, at_b)| {
                        at_a.distance_sq(p)
                            .total_cmp(&at_b.distance_sq(p))
                            .then_with(|| (Some(b.id) == source).cmp(&(Some(a.id) == source)))
                    })
                {
                    self.selected_track_id = Some(s.id);
                    ui.ctx().data_mut(|d| {
                        d.insert_temp(
                            response.id.with("drag"),
                            (s.id, point(plot, s.pan, s.gain) - p),
                        )
                    });
                } else {
                    ui.ctx()
                        .data_mut(|d| d.remove::<(u64, egui::Vec2)>(response.id.with("drag")));
                }
            }
            response.request_focus();
        }
        if response.dragged()
            && let Some(p) = response.interact_pointer_pos()
            && let Some((id, offset)) = ui
                .ctx()
                .data(|d| d.get_temp::<(u64, egui::Vec2)>(response.id.with("drag")))
        {
            let (pan, gain) = values(plot, p + offset);
            self.set_field_mix(id, Some(pan), Some(gain), time);
            edits.gesture = true;
        }
        if response.drag_stopped() {
            ui.ctx()
                .data_mut(|d| d.remove::<(u64, egui::Vec2)>(response.id.with("drag")));
        }
        if response.has_focus()
            && let Some(s) = sources.iter().find(|s| Some(s.id) == source)
        {
            let (dx, dy, fine) = ui.input_mut(|i| {
                let mods = i.modifiers;
                if mods.command || mods.alt || mods.ctrl {
                    return (0, 0, false);
                }
                let dx = i32::from(i.consume_key(mods, Key::ArrowRight))
                    - i32::from(i.consume_key(mods, Key::ArrowLeft));
                let dy = i32::from(i.consume_key(mods, Key::ArrowUp))
                    - i32::from(i.consume_key(mods, Key::ArrowDown));
                (dx, dy, mods.shift)
            });
            let dx = if s.vca { 0 } else { dx };
            if dx != 0 || dy != 0 {
                self.set_field_mix(
                    s.id,
                    (dx != 0).then_some(s.pan + dx as f32 * if fine { 0.01 } else { 0.05 }),
                    (dy != 0).then(|| {
                        mixer::db_to_gain(
                            mixer::gain_to_db(s.gain) + dy as f32 * if fine { 0.1 } else { 1. },
                        )
                    }),
                    time,
                );
                edits.discrete = true;
            }
        }
        response.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::Role::Group,
                true,
                "Stereo field: arrow keys adjust selected source pan and level",
            )
        });
        ui.label(
            RichText::new(
                "Left–right: pan · height: level · drag a dot, arrows nudge, Shift for fine steps",
            )
            .size(12.0)
            .color(MUTED),
        );
    }

    fn field_controls(
        &mut self,
        ui: &mut egui::Ui,
        sources: &[Source],
        time: f64,
        edits: &mut FrameEdits,
        reveal: bool,
    ) {
        let source = self.field_source(sources);
        eyebrow(ui, "SOUND FIELD  /  TRACKS", FIELD);
        egui::ScrollArea::vertical()
            .id_salt("field_roster")
            .max_height(96.)
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    for (i, s) in sources.iter().enumerate() {
                        let row = ui.selectable_label(
                            Some(s.id) == source,
                            format!("{:02}  {}", i + 1, s.name),
                        );
                        if reveal && source == Some(s.id) {
                            row.scroll_to_me(None);
                        }
                        if row.clicked() {
                            self.selected_track_id = Some(s.id);
                        }
                    }
                });
            });
        let Some(s) = sources.iter().find(|s| Some(s.id) == source) else {
            ui.label("Select a track to place it.");
            return;
        };
        {
            ui.separator();
            ui.label(RichText::new(&s.name).size(20.0).strong());
            if s.vca {
                ui.label("VCA · scales its tracks' level; they keep their own positions");
            } else if let Some(vca) = &s.under_vca {
                ui.label(format!("Follows VCA {vca}: shown before the VCA"));
            }
            if s.fixed {
                ui.label("Frozen track · unfreeze to move it");
            }
            if s.pan_read || s.level_read {
                ui.label("Read automation controls the marked axis during playback.");
            }
            if self.auto_writes_track(s.id) {
                ui.label(format!(
                    "{:?} automation write",
                    self.effective_auto_mode(s.id)
                ));
            }
            let mut pan = s.pan * 100.;
            let mut db = mixer::gain_to_db(s.gain);
            let (pan_exact, pan_shown) = (f64::from(pan), mixer::format_pan(s.pan));
            let (db_exact, db_shown) = (f64::from(db), format!("{db:.1} dB"));
            let pan_label = ui.label(if s.vca {
                "Pan · none on a VCA"
            } else if s.pan_read {
                "Pan · automated"
            } else {
                "Pan"
            });
            let r = ui
                .add_enabled(
                    !s.fixed && !s.pan_read && !s.vca,
                    crate::theme::ValueSlider::new(&mut pan, -100.0..=100.)
                        // Never quantize a saved/automated value merely by showing it.
                        .step_by(1.)
                        // Same "L30 / C / R30" as the mixer and inspector; clicking into
                        // the box and out again keeps the exact value.
                        .custom_formatter(|v, _| mixer::format_pan((v / 100.0) as f32))
                        .custom_parser(theme::keep_unedited(
                            pan_exact,
                            pan_shown,
                            mixer::parse_pan,
                        )),
                )
                .labelled_by(pan_label.id);
            if r.changed() {
                self.set_field_mix(s.id, Some(pan / 100.), None, time);
            }
            track_slider_undo(&r, &mut edits.gesture, &mut edits.discrete);
            let level_label = ui.label(if s.level_read {
                "Level · automated"
            } else {
                "Level"
            });
            let r = ui
                .add_enabled(
                    !s.fixed && !s.level_read,
                    crate::theme::ValueSlider::new(&mut db, -60.0..=3.5)
                        .step_by(0.1)
                        .custom_formatter(|v, _| format!("{v:.1} dB"))
                        .custom_parser(theme::keep_unedited(db_exact, db_shown, |text| {
                            text.trim().trim_end_matches("dB").trim().parse().ok()
                        })),
                )
                .labelled_by(level_label.id);
            if r.changed() {
                self.set_field_mix(s.id, None, Some(mixer::db_to_gain(db)), time);
            }
            track_slider_undo(&r, &mut edits.gesture, &mut edits.discrete);
            ui.horizontal_wrapped(|ui| {
                if ui
                    .button(if s.muted {
                        "Unmute source"
                    } else {
                        "Mute source"
                    })
                    .clicked()
                {
                    for cmd in crate::track_actions::click_mute(&mut self.project, s.id, false) {
                        self.send_command(cmd);
                    }
                    edits.discrete = true;
                }
                if ui
                    .add_enabled(
                        self.edits.can_undo() && !self.recording.timing_locked(),
                        egui::Button::new("Undo"),
                    )
                    .clicked()
                {
                    self.perform_undo(time);
                }
                if ui
                    .add_enabled(
                        self.edits.can_redo() && !self.recording.timing_locked(),
                        egui::Button::new("Redo"),
                    )
                    .clicked()
                {
                    self.perform_redo(time);
                }
            });
            if let Some(track) = self.project.track(s.id) {
                ui.separator();
                eyebrow(ui, "SIGNAL PATH", FIELD);
                if let Some(inst) = &track.clap_instrument {
                    ui.label(crate::clap_ui::plugin_label(inst));
                }
                ui.label(format!(
                    "Inserts  {}   ·   Sends  {}",
                    track.clap_effects.len(),
                    track.sends.len()
                ));
                for fx in track.clap_effects.iter().take(3) {
                    ui.add(egui::Label::new(crate::clap_ui::plugin_label(fx)).truncate());
                }
            }
        }
    }
}

/// Reserve the handles first, then give the selected name first choice of space.
fn field_labels(
    painter: &egui::Painter,
    plot: Rect,
    sources: &[Source],
    dots: &[Pos2],
    selected: Option<u64>,
) {
    let mut used: Vec<_> = dots
        .iter()
        .zip(sources)
        .map(|(p, s)| {
            Rect::from_center_size(
                *p,
                if s.vca {
                    vec2(52., 20.)
                } else {
                    vec2(36., 36.)
                },
            )
        })
        .collect();
    for priority in [true, false] {
        for (s, p) in sources
            .iter()
            .zip(dots)
            .filter(|(s, _)| (Some(s.id) == selected) == priority)
        {
            let color = if priority {
                FIELD
            } else if s.muted {
                MUTED
            } else {
                theme::palette::TEXT
            };
            let name: String = s.name.chars().take(24).collect();
            let galley = painter.layout_no_wrap(name, FontId::proportional(12.0), color);
            let size = galley.size() + vec2(10., 4.);
            let x = size.x / 2. + if s.vca { 29. } else { 21. };
            let y = size.y / 2. + 21.;
            for offset in [
                vec2(x, 0.),
                vec2(-x, 0.),
                vec2(0., -y),
                vec2(0., y),
                vec2(x, -y),
                vec2(-x, -y),
                vec2(x, y),
                vec2(-x, y),
            ] {
                let tag = Rect::from_center_size(*p + offset, size);
                if plot.contains_rect(tag) && !used.iter().any(|r| r.intersects(tag)) {
                    used.push(tag.expand(2.));
                    painter.line_segment([*p, tag.clamp(*p)], (1., theme::alpha(s.color, 165)));
                    painter.rect_filled(tag, 4., theme::palette::BG1);
                    painter.galley(tag.min + vec2(5., 2.), galley, color);
                    break;
                }
            }
        }
    }
}

/// Where each dot is drawn: its pan and level, except that dots sharing a spot
/// fan out around it so every one can be seen and grabbed.
pub(super) fn dot_positions(plot: Rect, sources: &[Source]) -> Vec<Pos2> {
    const TOUCHING: f32 = 12.;
    let true_at: Vec<Pos2> = sources.iter().map(|s| point(plot, s.pan, s.gain)).collect();
    let mut shown = true_at.clone();
    let mut placed = vec![false; sources.len()];
    for first in 0..sources.len() {
        if placed[first] || sources[first].vca {
            continue;
        }
        let group: Vec<usize> = (first..sources.len())
            .filter(|&i| {
                !placed[i] && !sources[i].vca && true_at[i].distance(true_at[first]) < TOUCHING
            })
            .collect();
        for &i in &group {
            placed[i] = true;
        }
        if group.len() < 2 {
            continue;
        }
        // Neighbours on the ring clear the selected dot's outline.
        let step = std::f32::consts::TAU / group.len() as f32;
        let radius = (18. / (step * 0.5).sin()).min(plot.width().min(plot.height()) * 0.49);
        let center = plot.shrink(radius).clamp(true_at[first]);
        for (slot, &i) in group.iter().enumerate() {
            let angle = std::f32::consts::PI + step * slot as f32;
            shown[i] = center + radius * egui::Vec2::angled(angle);
        }
    }
    // Dots close by, but not on the same spot, can still touch that ring:
    // ease overlapping pairs apart. Dots nobody touches do not move.
    const APART: f32 = 31.;
    for _ in 0..12 {
        for a in 0..sources.len() {
            for b in 0..a {
                if sources[a].vca || sources[b].vca {
                    continue;
                }
                let gap = shown[a] - shown[b];
                let distance = gap.length();
                if distance > 0.01 && distance < APART {
                    let push = gap / distance * (APART - distance) * 0.5;
                    shown[a] += push;
                    shown[b] -= push;
                }
            }
        }
    }
    for dot in &mut shown {
        *dot = plot.clamp(*dot);
    }
    shown
}

fn point(r: Rect, pan: f32, gain: f32) -> Pos2 {
    pos2(
        r.left() + r.width() * (pan.clamp(-1., 1.) + 1.) * 0.5,
        r.bottom() - r.height() * mixer::gain_to_fader(gain),
    )
}
fn values(r: Rect, p: Pos2) -> (f32, f32) {
    (
        ((p.x - r.left()) / r.width() * 2. - 1.).clamp(-1., 1.),
        mixer::fader_to_gain((r.bottom() - p.y) / r.height()),
    )
}
