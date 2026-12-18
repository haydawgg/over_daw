use super::*;
use daw_core::{Project, Shared, Track};
use daw_core::{SignatureMap, SongSection};
use egui::{Color32, FontId, Pos2, RichText, Stroke, Vec2, pos2, vec2};
use std::f32::consts::{FRAC_PI_2, TAU};

impl DawApp {
    pub(super) fn choose_cue(&mut self, s: &SongSection) {
        if self.recording.timing_locked() {
            self.clear_live_cues();
            return;
        }
        if self
            .live_views
            .pending
            .as_ref()
            .is_some_and(|q| q.marker == s.marker_id)
        {
            self.cancel_live_launch("Cue cancelled");
            return;
        }
        let region = self.project.transport.loop_region;
        if region.enabled && !(region.start_tick..region.end_tick).contains(&s.start_tick) {
            self.live_views.notice =
                "Outside the active project loop. Turn Loop off in the DAW to launch it.".into();
            return;
        }
        if !self.transport.playing_target(&self.project.transport) {
            self.clear_live_cues();
            self.transport.issue_seek_tick(
                s.start_tick,
                &mut self.project.transport,
                self.audio.engine.as_mut().map(|ch| &mut ch.cmd_tx),
            );
            self.live_views.notice = format!("Start set to {}. Press Play when ready.", s.name);
            return;
        }
        if self.audio.engine.is_none() || self.playback_over_budget.is_some() {
            return;
        }
        self.live_views.serial = self.live_views.serial.saturating_add(1);
        let token = self.live_views.serial;
        self.live_views.pending = Some(Cue {
            marker: s.marker_id,
            start: s.start_tick,
            end: s.end_tick,
            token,
        });
        self.send_command(Command::QueueSection {
            token,
            start: s.start_tick,
            end: s.end_tick,
        });
        self.live_views.notice.clear();
    }

    fn cancel_live_launch(&mut self, text: &str) {
        if self.live_views.pending.take().is_some() {
            self.send_command(Command::CancelSection);
        }
        self.live_views.notice = text.into();
    }

    fn update_cue_feedback(&mut self, sections: &[SongSection]) {
        let Some(c) = self.live_views.pending.as_ref() else {
            return;
        };
        let Some(s) = sections
            .iter()
            .find(|s| s.marker_id == c.marker && s.start_tick == c.start && s.end_tick == c.end)
        else {
            self.cancel_live_launch("Section changed; cue cancelled.");
            return;
        };
        if self.recording.timing_locked() || self.audio.engine.is_none() {
            self.clear_live_cues();
            return;
        }
        if let Some(t) = self.latest_telemetry.as_ref()
            && t.cue_retired >= c.token
        {
            self.live_views.notice = if t.cue_launched == c.token {
                format!("Launched {} on the downbeat.", s.name)
            } else {
                "Cue cancelled: transport, meter, tempo or loop changed, or no downbeat was reachable.".into()
            };
            self.live_views.pending = None;
        }
    }

    pub(super) fn cue_desk(&mut self, ui: &mut egui::Ui, time: f64) {
        let sections = self.project.sections();
        self.update_cue_feedback(&sections);
        let tick = self.transport.playhead_tick;
        let meter = self.project.signature_map();
        let rings = self.live_views.score.at(&self.project, &meter, tick);
        let current = sections
            .iter()
            .find(|s| (s.start_tick..s.end_tick).contains(&tick));
        let current_name = current.map_or(
            if sections.is_empty() {
                "No sections"
            } else {
                "Between sections"
            },
            |s| s.name.as_str(),
        );
        let queued = self
            .live_views
            .pending
            .as_ref()
            .and_then(|q| sections.iter().find(|s| s.marker_id == q.marker));
        eyebrow(ui, "PERFORMANCE    /    LIVE SECTION LAUNCHER", DESK);
        ui.label(RichText::new("Cue Desk").size(32.).strong());
        self.live_transport(ui, time);
        let wide = ui.available_width() >= 570.;
        let now = |ui: &mut egui::Ui| {
            let fill = theme::palette::CUE_SURFACE;
            egui::Frame::new()
                .inner_margin(12)
                .corner_radius(7.)
                .fill(fill)
                .show(ui, |ui| {
                    ui.set_min_width((ui.available_width() - 2.).max(0.));
                    eyebrow(ui, "ON STAGE    /    NOW", DESK);
                    ui.label(
                        RichText::new(current_name)
                            .size(if wide { 27. } else { 21. })
                            .strong(),
                    );
                    bar_clock(ui, &meter, tick, current, &rings);
                    ui.small("Score rings · first four source tracks");
                    if let Some(s) = queued {
                        eyebrow(ui, "NEXT DOWNBEAT", DESK);
                        ui.label(RichText::new(&s.name).strong());
                    } else {
                        ui.label(
                            RichText::new("NEXT  /  No cue queued")
                                .size(12.)
                                .color(MUTED),
                        );
                    }
                });
        };
        // Finish reading the pending cue before any button can replace it.
        ui.add_space(5.);
        if wide {
            ui.columns(2, |cols| {
                now(&mut cols[0]);
                self.cue_list(&mut cols[1], &sections, current);
            });
        } else {
            now(ui);
            ui.add_space(5.);
            self.cue_list(ui, &sections, current);
        }
        if !self.live_views.notice.is_empty() {
            ui.label(RichText::new(&self.live_views.notice).color(DESK));
        }
    }

    fn cue_list(
        &mut self,
        ui: &mut egui::Ui,
        sections: &[SongSection],
        current: Option<&SongSection>,
    ) {
        let locked = self.recording.timing_locked();
        let playing = self.transport.playing_target(&self.project.transport);
        let project_loop = self.project.transport.loop_region;
        eyebrow(ui, "CUE STACK  /  PROJECT MARKERS", DESK);
        ui.label(if playing {
            "Choose a section for the next downbeat."
        } else {
            "Choose a starting section, then press Play."
        });
        if sections.is_empty() {
            ui.label(
                "Add named sections in Studio → Sections, or use File → Start Screen → Sketch a song to try a set.",
            );
            return;
        }
        let digit_keys = [
            egui::Key::Num1,
            egui::Key::Num2,
            egui::Key::Num3,
            egui::Key::Num4,
            egui::Key::Num5,
            egui::Key::Num6,
            egui::Key::Num7,
            egui::Key::Num8,
            egui::Key::Num9,
        ];
        let key = ui.input(|i| {
            i.events.iter().find_map(|e| {
                if let egui::Event::Key {
                    key,
                    pressed: true,
                    repeat: false,
                    modifiers,
                    ..
                } = e
                    && modifiers.is_none()
                {
                    digit_keys.iter().position(|k| k == key)
                } else {
                    None
                }
            })
        });
        let meter = self.project.signature_map();
        let mut pick = None;
        egui::ScrollArea::vertical()
            .id_salt("cue_stack")
            .max_height(200.)
            .show(ui, |ui| {
                for (i, s) in sections.iter().enumerate() {
                    let queued = self
                        .live_views
                        .pending
                        .as_ref()
                        .is_some_and(|q| q.marker == s.marker_id);
                    let active = current.is_some_and(|c| c.marker_id == s.marker_id);
                    let suffix = if queued {
                        "  ·  NEXT"
                    } else if active {
                        "  ·  NOW"
                    } else {
                        ""
                    };
                    let in_loop = !project_loop.enabled
                        || (project_loop.start_tick..project_loop.end_tick).contains(&s.start_tick);
                    let name = format!(
                        "{:02}   {}{}     {}",
                        i + 1,
                        s.name,
                        suffix,
                        meter.position(s.start_tick)
                    );
                    let pressed = ui
                        .add_enabled(
                            !locked && in_loop,
                            egui::Button::selectable(queued, name)
                                .min_size(vec2(ui.available_width(), 27.)),
                        )
                        .on_disabled_hover_text(if locked {
                            "Finish recording first"
                        } else {
                            "Outside the active project loop"
                        })
                        .clicked();
                    if !locked && in_loop && (pressed || key == Some(i)) {
                        pick = Some(s);
                    }
                }
            });
        if let Some(s) = pick {
            self.choose_cue(s);
        }
        ui.horizontal_wrapped(|ui| {
            let can_hold = current.is_some()
                && self.audio.engine.is_some()
                && !project_loop.enabled
                && !locked;
            let holding = self
                .latest_telemetry
                .is_some_and(|t| t.held_section.is_some());
            if ui
                .add_enabled(
                    can_hold || holding,
                    egui::Button::selectable(
                        holding,
                        if holding {
                            "Release hold"
                        } else {
                            "Hold section"
                        },
                    ),
                )
                .on_disabled_hover_text("Start inside a section with project Loop off")
                .clicked()
            {
                self.cancel_live_launch("");
                self.live_views.holding = !holding;
                let range = current
                    .filter(|_| !holding)
                    .map(|s| (s.start_tick, s.end_tick));
                self.send_command(Command::HoldSection(range));
            }
            if ui
                .add_enabled(
                    self.live_views.pending.is_some(),
                    egui::Button::new("Cancel cue"),
                )
                .clicked()
            {
                self.cancel_live_launch("Cue cancelled");
            }
        });
        ui.label(
            RichText::new("1–9 select sections · latest cue wins · choose twice to cancel")
                .size(11.)
                .color(MUTED),
        );
        if project_loop.enabled {
            ui.label(
                RichText::new("Project Loop is on. Only sections starting inside it can launch.")
                    .size(11.)
                    .color(DESK),
            );
        }
        if self
            .latest_telemetry
            .is_some_and(|t| t.held_section.is_some())
        {
            ui.label(
                RichText::new("Hold repeats the section and follows its next launch.")
                    .size(11.)
                    .color(DESK),
            );
        }
    }
}

fn bar_clock(
    ui: &mut egui::Ui,
    meter: &SignatureMap,
    tick: u64,
    current: Option<&SongSection>,
    rings: &[(u16, Color32); 4],
) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 130.), egui::Sense::hover());
    let p = ui.painter_at(rect);
    let c = pos2(rect.left() + 55., rect.center().y);
    let bar = meter.bar_index(tick);
    let start = meter.bar_tick(bar);
    let end = meter.bar_tick(bar.saturating_add(1));
    let sig = meter.at(tick);
    let phase = (tick.saturating_sub(start) as f32 / (end - start).max(1) as f32).clamp(0., 1.);
    let polar = |radius: f32, f: f32| -> Pos2 { c + Vec2::angled(TAU * f - FRAC_PI_2) * radius };
    for (i, (mask, color)) in rings.iter().enumerate() {
        let radius = 34. + i as f32 * 5.5;
        p.circle_stroke(c, radius, (0.6, theme::palette::CUE_RING));
        for j in 0..16 {
            if mask & (1 << j) != 0 {
                p.line_segment(
                    [
                        polar(radius, (j as f32 + 0.08) / 16.),
                        polar(radius, (j as f32 + 0.90) / 16.),
                    ],
                    (3., *color),
                );
            }
        }
    }
    p.circle_stroke(c, 28., (1., theme::palette::CUE_HUB));
    let len = sig.ticks_per_beat();
    let beats = (end - start).div_ceil(len).clamp(1, 64);
    for i in 0..beats {
        let f = (i * len) as f32 / (end - start).max(1) as f32;
        p.line_segment(
            [polar(22., f), polar(28., f)],
            Stroke::new(if i == 0 { 3. } else { 1. }, DESK),
        );
    }
    p.line_segment([c, polar(25., phase)], (2., DESK));
    p.circle_filled(c, 3., DESK);
    let label = egui::Align2::LEFT_CENTER;
    let x = c.x + 59.;
    p.text(
        pos2(x, c.y - 10.),
        label,
        format!("BAR {:02}", bar + 1),
        FontId::monospace(17.),
        theme::palette::TEXT_BRIGHT,
    );
    let beat = (tick.saturating_sub(start) / len) + 1;
    p.text(
        pos2(x, c.y + 10.),
        label,
        format!("BEAT {beat}  ·  {}/{}", sig.numerator, sig.denominator),
        FontId::monospace(11.),
        MUTED,
    );
    if let Some(s) = current {
        let progress = tick.saturating_sub(s.start_tick) as f32 / s.length_ticks().max(1) as f32;
        let y = rect.bottom() - 1.;
        p.line_segment(
            [pos2(rect.left(), y), pos2(rect.right(), y)],
            (2., MUTED.gamma_multiply(0.25)),
        );
        p.line_segment(
            [
                pos2(rect.left(), y),
                pos2(rect.left() + rect.width() * progress, y),
            ],
            (2., DESK),
        );
    }
}

/// A bounded onset/occupancy overview, recomputed only on a new bar or
/// changed source-track snapshot. No expansion of an entire looped song.
#[derive(Default)]
pub(super) struct ScoreDial {
    window: (u64, u64),
    tracks: Vec<Shared<Track>>,
    rings: [(u16, Color32); 4],
}
impl ScoreDial {
    fn at(&mut self, p: &Project, m: &SignatureMap, tick: u64) -> [(u16, Color32); 4] {
        let i = m.bar_index(tick);
        let range = (m.bar_tick(i), m.bar_tick(i.saturating_add(1)));
        let sources = || {
            p.tracks
                .iter()
                .filter(|t| !t.is_group() && !t.is_return())
                .take(4)
        };
        if self.window == range
            && sources().count() == self.tracks.len()
            && sources()
                .zip(&self.tracks)
                .all(|(a, b)| Shared::ptr_eq(a, b))
        {
            return self.rings;
        }
        self.window = range;
        self.tracks.clear();
        self.tracks.extend(sources().cloned());
        self.rings = Default::default();
        let duration = range.1.saturating_sub(range.0).max(1);
        for (row, t) in self.tracks.iter().enumerate() {
            let mut mask = 0u16;
            for n in 0..16 {
                let a = range.0.saturating_add((duration * n).div_ceil(16));
                let b = range.0.saturating_add((duration * (n + 1)).div_ceil(16));
                if b <= a {
                    continue;
                }
                let audio = t
                    .playback_audio_clips()
                    .iter()
                    .any(|c| !c.muted && c.start_tick < b && c.end_tick() > a);
                let midi = !t.is_frozen()
                    && t.clips.iter().any(|c| {
                        let end = c.start_tick.saturating_add(c.length_ticks);
                        if c.muted || end <= a || c.start_tick >= b {
                            return false;
                        }
                        let cycle = if c.looped {
                            c.loop_cycle_ticks()
                        } else {
                            c.length_ticks.max(1)
                        };
                        c.notes.iter().any(|note| {
                            if note.start_tick >= cycle {
                                return false;
                            }
                            let first = c.start_tick.saturating_add(note.start_tick);
                            let rep = a.saturating_sub(first).div_ceil(cycle);
                            (c.looped || rep == 0)
                                && rep < daw_core::MAX_LOOP_ITERATIONS_PER_CLIP
                                && first.saturating_add(cycle.saturating_mul(rep)) < b.min(end)
                        })
                    });
                if audio || midi {
                    mask |= 1 << n;
                }
            }
            self.rings[row] = (mask, crate::track_colors::track_accent_color(t));
        }
        self.rings
    }
}
