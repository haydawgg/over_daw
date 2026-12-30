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
    /// Stereo width, `0.0` mono to `2.0`.
    pub(super) width: f32,
    /// Plays its own sound, so it can clash and be soloed: not a return, VCA
    /// or group.
    pub(super) sounds: bool,
}

/// Width handles sit this far from the dot at 0%, and this much further for
/// each 100%.
const WIDTH_START: f32 = 24.;
const WIDTH_SPAN: f32 = 22.;

pub(super) const FIELD_HINT: &str = "Left–right: pan · height: level · click overlaps to cycle · drag or use arrows · Shift for fine steps · drag a side handle for width";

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
                    width: t.stereo_width,
                    sounds: t.accepts_clips() || t.is_frozen(),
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

    /// Stereo width, kept live like the inspector's slider.
    pub(super) fn set_field_width(&mut self, id: u64, width: f32) {
        let Some(t) = self
            .project
            .track_mut(id)
            .filter(|t| !t.is_vca() && !t.is_frozen())
        else {
            return;
        };
        t.stereo_width = width.clamp(0., 2.);
        let command = Command::SetTrackUtility {
            track_id: id,
            trim_db: t.input_trim_db,
            phase_invert: t.phase_invert,
            stereo_width: t.stereo_width,
        };
        self.send_command(command);
    }

    pub(super) fn sound_field(&mut self, ui: &mut egui::Ui, time: f64, edits: &mut FrameEdits) {
        let sources = self.field_sources();
        if sources.is_empty() {
            ui.label("Add a track to place it in the stereo field.");
            return;
        }
        self.live_views.field_drawn = true;
        if let Some(channels) = &self.audio.engine {
            let ids: Vec<_> = sources.iter().filter(|s| s.sounds).map(|s| s.id).collect();
            self.live_views
                .clash
                .update(&channels.telemetry, &ids, time);
        }
        let selected = self.field_source(&sources);
        let reveal = self.live_views.field_selection != selected;
        self.live_views.field_selection = selected;
        let available = ui.available_height().min(ui.clip_rect().height());
        let height = available.max(170.);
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
        // Leave the hint its real height: it wraps in a narrow plot.
        let hint = ui.painter().layout(
            FIELD_HINT.to_owned(),
            FontId::proportional(12.),
            muted(),
            ui.available_width(),
        );
        let h = (height - hint.size().y - ui.spacing().item_spacing.y).max(140.);
        let (outer, response) =
            ui.allocate_exact_size(vec2(ui.available_width(), h), egui::Sense::click_and_drag());
        let painter = ui.painter_at(outer);
        let bg = theme::palette::canvas();
        painter.rect_filled(outer, 8., bg);
        let plot = Rect::from_min_max(outer.min + vec2(41., 20.), outer.max - vec2(20., 23.));
        if !plot.is_positive() {
            return;
        }
        let center = plot.center();
        let grid = theme::grid::minor_line();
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
                muted(),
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
                highlight(),
            );
        }
        let dots = dot_positions(plot, sources);
        let clashes = self.field_clashes(sources);
        for clash in &clashes {
            let at = |id| sources.iter().position(|s| s.id == id).map(|i| dots[i]);
            if let (Some(a), Some(b)) = (at(clash.tracks.0), at(clash.tracks.1)) {
                let color = theme::role::DANGER;
                let glow = 0.10 + 0.16 * clash.strength;
                for p in [a, b] {
                    painter.circle_filled(
                        p,
                        30. + 12. * clash.strength,
                        color.gamma_multiply(glow),
                    );
                }
                painter.line_segment(
                    [a, b],
                    (1.5 + 2. * clash.strength, color.gamma_multiply(0.7)),
                );
            }
        }
        field_labels(&painter, plot, sources, &dots, source);
        for selected in [false, true] {
            for (n, s) in sources
                .iter()
                .enumerate()
                // Lowest number last, so on top: of sources in one spot, that is
                // the one the label names and a click picks.
                .rev()
                .filter(|(_, s)| (Some(s.id) == source) == selected)
            {
                let p = dots[n];
                let c = if s.muted { muted() } else { s.color };
                let r = if selected { 14. } else { 11. };
                if s.vca {
                    // A group handle: a bar across the centre, level only.
                    let handle = Rect::from_center_size(p, vec2(46., 12.));
                    if selected {
                        painter.rect_stroke(
                            handle.expand(4.),
                            6.,
                            (1.5, highlight()),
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
                    painter.circle_stroke(p, r + 4., (1.5, highlight()));
                }
                if s.peak > 0.005 && !s.muted {
                    painter.circle_stroke(
                        p,
                        r + 5. + s.peak.min(1.) * 6.,
                        (1., c.gamma_multiply(0.65)),
                    );
                }
                if s.sounds && !s.muted {
                    self.band_halo(&painter, p, r + 8., s.id);
                }
                if selected && !s.fixed {
                    for handle in width_handles(p, s.width) {
                        painter.line_segment([p, handle], (2., highlight().gamma_multiply(0.6)));
                        painter.rect_filled(
                            Rect::from_center_size(handle, vec2(5., 16.)),
                            2.,
                            highlight(),
                        );
                    }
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
        // The selected source's width handles, ahead of the dots.
        let width_id = response.id.with("width");
        let handles = (sources.iter().zip(&dots))
            .find(|(s, _)| Some(s.id) == source && !s.vca && !s.fixed)
            .map(|(s, p)| (s, *p, width_handles(*p, s.width)));
        let on_handle = |pos: Pos2| {
            handles.as_ref().is_some_and(|(_, _, ends)| {
                ends.iter()
                    .any(|h| (h.x - pos.x).abs() <= 6. && (h.y - pos.y).abs() <= 11.)
            })
        };
        let pointer = ui.input(|i| i.pointer.press_origin());
        let mut sizing = ui.ctx().data(|d| d.get_temp::<u64>(width_id));
        if response.drag_started()
            && pointer.is_some_and(on_handle)
            && let Some((s, ..)) = &handles
        {
            sizing = Some(s.id);
            ui.ctx().data_mut(|d| d.insert_temp(width_id, s.id));
        }
        if let (Some(id), Some((s, p, _)), Some(pos)) =
            (sizing, &handles, response.interact_pointer_pos())
            && s.id == id
            && response.dragged()
        {
            self.set_field_width(id, width_at(*p, pos));
            edits.gesture = true;
        }
        if response.drag_stopped() {
            ui.ctx().data_mut(|d| d.remove::<u64>(width_id));
        }
        let pointed = response.hover_pos().filter(|_| !response.dragged());
        if pointed.is_some_and(on_handle) {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
        let under = pointed
            .and_then(|p| hit_source(sources, &dots, p, source, false))
            .map(|i| &sources[i])
            .filter(|s| s.sounds);
        self.live_views.hovered = under.map(|s| match self.live_views.hovered {
            Some((id, since)) if id == s.id => (id, since),
            _ => (s.id, time),
        });
        if under.is_some() && self.live_views.solo_on_hover {
            ui.request_repaint();
        }
        if sizing.is_none()
            && !pointer.is_some_and(on_handle)
            && (response.clicked() || response.drag_started())
        {
            let hit = ui
                .input(|i| i.pointer.press_origin())
                .or(response.interact_pointer_pos());
            if let Some(p) = hit {
                if let Some(index) = hit_source(sources, &dots, p, source, response.clicked()) {
                    let s = &sources[index];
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
        ui.label(hint);
    }

    /// The worst clashes now, between sources that can be told apart.
    fn field_clashes(&self, sources: &[Source]) -> Vec<super::clash::Clash> {
        self.live_views
            .clash
            .clashes(|id| sources.iter().find(|s| s.id == id).map_or(0., |s| s.pan))
    }

    /// Five arcs round a dot, low to high from the left: brighter is louder.
    fn band_halo(&self, painter: &egui::Painter, centre: Pos2, radius: f32, id: u64) {
        let Some(levels) = self.live_views.clash.levels(id) else {
            return;
        };
        for (band, (power, color)) in levels
            .iter()
            .zip(crate::theme::role::FREQUENCY_BANDS)
            .enumerate()
        {
            let strength = ((super::clash::db(*power) + 55.) / 40.).clamp(0., 1.);
            if strength <= 0. {
                continue;
            }
            let start = std::f32::consts::PI * (1. + band as f32 / 5.) + 0.05;
            let points = (0..=8)
                .map(|i| {
                    let angle = start + (std::f32::consts::PI / 5. - 0.1) * i as f32 / 8.;
                    centre + radius * vec2(angle.cos(), angle.sin())
                })
                .collect();
            painter.add(egui::Shape::line(
                points,
                Stroke::new(
                    1.5 + 2.5 * strength,
                    color.gamma_multiply(0.25 + 0.75 * strength),
                ),
            ));
        }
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
        eyebrow(ui, "SOUND FIELD  /  TRACKS", highlight());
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
        let clashes = self.field_clashes(sources);
        if !clashes.is_empty() {
            ui.separator();
            eyebrow(ui, "SHARING SPACE", theme::role::DANGER);
            let name = |id| {
                let found = sources.iter().find(|s| s.id == id);
                found.map_or("", |s| s.name.as_str())
            };
            for clash in &clashes {
                ui.add(
                    egui::Label::new(format!(
                        "{} + {} · {}",
                        name(clash.tracks.0),
                        name(clash.tracks.1),
                        super::clash::band_name(clash.band)
                    ))
                    .truncate(),
                )
                .on_hover_text(if clash.band < 2 {
                    "Both are loud here at once. Lower one, cut it here with EQ, or give them different beats"
                } else {
                    "Both are loud here at once. Pan them apart, lower one, or cut one here with EQ"
                });
            }
        }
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
            if !s.vca {
                let width_label = ui.label("Width");
                let mut width = s.width * 100.;
                let (exact, shown) = (f64::from(width), format!("{width:.0} %"));
                let r = ui
                    .add_enabled(
                        !s.fixed,
                        crate::theme::ValueSlider::new(&mut width, 0.0..=200.)
                            .step_by(1.)
                            .custom_formatter(|v, _| format!("{v:.0} %"))
                            .custom_parser(theme::keep_unedited(exact, shown, |text| {
                                text.trim().trim_end_matches('%').trim().parse().ok()
                            })),
                    )
                    .labelled_by(width_label.id);
                if r.changed() {
                    self.set_field_width(s.id, width / 100.);
                }
                track_slider_undo(&r, &mut edits.gesture, &mut edits.discrete);
            }
            ui.horizontal_wrapped(|ui| {
                ui.toggle_value(&mut self.live_views.solo_on_hover, "Solo on hover")
                    .on_hover_text(
                        "Point at a source to hear it alone. Your solo buttons don't change",
                    );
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
                eyebrow(ui, "SIGNAL PATH", highlight());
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
    // The selected source's width handles need their room too.
    if let Some((s, p)) = (sources.iter().zip(dots)).find(|(s, _)| Some(s.id) == selected && !s.vca)
    {
        used.push(Rect::from_points(&width_handles(*p, s.width)).expand2(vec2(5., 9.)));
    }
    for priority in [true, false] {
        for (s, p) in sources
            .iter()
            .zip(dots)
            .filter(|(s, _)| (Some(s.id) == selected) == priority)
        {
            let color = if priority {
                highlight()
            } else if s.muted {
                muted()
            } else {
                theme::palette::text()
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
                    painter.rect_filled(tag, 4., theme::palette::bg1());
                    painter.galley(tag.min + vec2(5., 2.), galley, color);
                    break;
                }
            }
        }
    }
}

pub(super) fn dot_positions(plot: Rect, sources: &[Source]) -> Vec<Pos2> {
    sources.iter().map(|s| point(plot, s.pan, s.gain)).collect()
}

/// A click cycles the handles under the pointer. Dragging the visible selection
/// instead keeps that exact source, including a VCA selected via the roster.
pub(super) fn hit_source(
    sources: &[Source],
    dots: &[Pos2],
    p: Pos2,
    selected: Option<u64>,
    click: bool,
) -> Option<usize> {
    let mut hits = sources
        .iter()
        .zip(dots)
        .enumerate()
        .filter_map(|(i, (s, at))| {
            let hit = if s.vca {
                (at.x - p.x).abs() <= 27. && (at.y - p.y).abs() <= 12.
            } else {
                at.distance(p) <= 18.
            };
            hit.then_some(i)
        });
    let first = hits.next()?;
    let mut nearest = first;
    let mut current = first;
    loop {
        if selected == Some(sources[current].id) {
            return Some(if click {
                hits.next().unwrap_or(first)
            } else {
                current
            });
        }
        if dots[current].distance_sq(p) < dots[nearest].distance_sq(p) {
            nearest = current;
        }
        let Some(next) = hits.next() else { break };
        current = next;
    }
    Some(nearest)
}

fn width_handles(dot: Pos2, width: f32) -> [Pos2; 2] {
    let reach = vec2(WIDTH_START + WIDTH_SPAN * width, 0.);
    [dot - reach, dot + reach]
}

fn width_at(dot: Pos2, pointer: Pos2) -> f32 {
    (((pointer.x - dot.x).abs() - WIDTH_START) / WIDTH_SPAN).clamp(0., 2.)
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
