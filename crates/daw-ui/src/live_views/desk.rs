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
            if self.piano_roll.link_seeks {
                self.reveal_midi_tick(s.start_tick);
            }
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

    /// The cue bar: NOW and NEXT, the bar dial, then the sections as a row of
    /// launch pads that reads like the Sections lane below it.
    pub(super) fn cue_desk(&mut self, ui: &mut egui::Ui) {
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
        let height = ui.available_height();
        // Perform hands the bar far more height than the dock does. Everything
        // you read from a distance grows with it.
        let scale = (height / DOCKED_HEIGHT).clamp(1., 2.);
        let column = egui::Layout::top_down(egui::Align::Min);
        ui.horizontal_top(|ui| {
            egui::Frame::new()
                .inner_margin(egui::Margin::symmetric(
                    10,
                    if height < 100. { 5 } else { 8 },
                ))
                .corner_radius(crate::theme::radius::SM)
                .fill(theme::palette::card())
                .show(ui, |ui| {
                    ui.set_width(150. * scale);
                    ui.set_min_height(height - 16.);
                    ui.vertical(|ui| {
                        self.now_and_next(ui, current_name, queued, height < 100., scale);
                        self.section_ahead(ui, &sections, &meter, queued.is_some(), height, scale);
                    });
                });
            // The bar dial needs its full height and some width.
            if height >= 104. && ui.available_width() > 600. * scale {
                ui.allocate_ui_with_layout(vec2(214. * scale, height), column, |ui| {
                    bar_clock(ui, &meter, tick, current, &rings, height, scale);
                });
            }
            ui.add_space(4.);
            ui.allocate_ui_with_layout(vec2(ui.available_width(), height), column, |ui| {
                self.cue_list(ui, &sections, current);
            });
        });
    }

    fn now_and_next(
        &self,
        ui: &mut egui::Ui,
        current: &str,
        queued: Option<&SongSection>,
        slim: bool,
        scale: f32,
    ) {
        if slim {
            ui.spacing_mut().item_spacing.y = 1.;
        }
        eyebrow(ui, "NOW", highlight());
        ui.add(
            egui::Label::new(
                RichText::new(current)
                    .size(if slim { 15. } else { 20. * scale })
                    .strong(),
            )
            .truncate(),
        );
        if !slim {
            ui.add_space(2.);
        }
        if let Some(s) = queued {
            eyebrow(ui, "NEXT DOWNBEAT", highlight());
            ui.add(
                egui::Label::new(
                    RichText::new(&s.name)
                        .size(if slim { 13. } else { 15. * scale })
                        .strong(),
                )
                .truncate(),
            );
        }
    }

    /// Where the song is in this section and what follows if nothing is
    /// queued. A tall card also has room for how far along the section is.
    fn section_ahead(
        &self,
        ui: &mut egui::Ui,
        sections: &[SongSection],
        meter: &SignatureMap,
        queued: bool,
        height: f32,
        scale: f32,
    ) {
        let tick = self.transport.playhead_tick;
        let small = 12. * scale.min(1.5);
        let line = |ui: &mut egui::Ui, text: String, size: f32, color| {
            ui.add(egui::Label::new(RichText::new(text).size(size).color(color)).truncate())
        };
        let Some(index) = sections
            .iter()
            .position(|s| (s.start_tick..s.end_tick).contains(&tick))
        else {
            // Before the first section, or in a gap: only a later one is ahead.
            if !queued && let Some(next) = sections.iter().find(|s| s.start_tick > tick) {
                line(ui, format!("NEXT  /  {}", next.name), small, muted());
            }
            return;
        };
        let section = &sections[index];
        let first = meter.bar_index(section.start_tick);
        let bar = meter.bar_index(tick);
        let last = meter.bar_index(section.end_tick.saturating_sub(1).max(tick));
        let (bars, left) = (last - first + 1, last - bar + 1);
        let count = |n: u64| format!("{n} bar{}", if n == 1 { "" } else { "s" });

        let held = self
            .latest_telemetry
            .is_some_and(|t| t.held_section.is_some());
        let looped = self.project.transport.loop_region;
        let next = if held {
            "Repeats until released".to_owned()
        } else if looped.enabled
            && looped.is_valid()
            && (tick + 1..=section.end_tick).contains(&looped.end_tick)
        {
            "Loop repeats".to_owned()
        } else {
            match sections.get(index + 1) {
                Some(next) => next.name.clone(),
                None => "End of song".to_owned(),
            }
        };
        if height < 190. {
            if !queued {
                line(ui, format!("NEXT  /  {next}"), small, muted());
            }
            return;
        }
        ui.add_space(2.);
        line(
            ui,
            format!("Bar {} of {bars}", bar - first + 1),
            small,
            muted(),
        );
        let (track, _) =
            ui.allocate_exact_size(vec2(ui.available_width(), 6.), egui::Sense::hover());
        ui.painter().rect_filled(track, 3., theme::palette::bg3());
        let span = (section.end_tick - section.start_tick).max(1) as f32;
        let mut done = track;
        done.set_width(track.width() * (tick - section.start_tick) as f32 / span);
        ui.painter()
            .rect_filled(done, 3., crate::timeline::section_color(&section.name));
        line(
            ui,
            format!("{} left", count(left)),
            15. * scale.min(1.6),
            theme::palette::text(),
        );
        if !queued {
            ui.add_space(6.);
            eyebrow(ui, "NEXT", muted());
            line(ui, next, 15. * scale, theme::palette::text());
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
        let holding = self
            .latest_telemetry
            .is_some_and(|t| t.held_section.is_some());
        ui.horizontal(|ui| {
            eyebrow(ui, "CUE DESK", highlight());
            let can_hold = current.is_some()
                && self.audio.engine.is_some()
                && !project_loop.enabled
                && !locked;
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
                .on_hover_text("Repeat the current section until you release it or launch another")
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
            // The digit keys outlast the rest of the hint in a narrow bar.
            let mut shorter = "";
            let (text, color) = if !self.live_views.notice.is_empty() {
                (self.live_views.notice.clone(), highlight())
            } else if project_loop.enabled {
                (
                    "Project Loop is on: only sections starting inside it can launch".into(),
                    highlight(),
                )
            } else if holding {
                (
                    "Hold repeats the section and follows its next launch".into(),
                    highlight(),
                )
            } else {
                shorter = if self.layout.panes == crate::app_state::Panes::Timeline {
                    "1–9 launch"
                } else {
                    "1–9 on hover"
                };
                let hint = if self.layout.panes == crate::app_state::Panes::Timeline {
                    "1–9 launch sections 1–9"
                } else {
                    "1–9 with the pointer here"
                };
                let action = if playing {
                    "Launch on the downbeat"
                } else {
                    "Pick a section, then press Space"
                };
                (format!("{action} · {hint}"), muted())
            };
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(
                        theme::Button::icon(theme::Icon::Close)
                            .small()
                            .accessible_label("Close Cue Desk")
                            .tooltip("Close the Cue Desk (cancels a queued cue)"),
                    )
                    .clicked()
                {
                    self.timeline.cue_panel_open = false;
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    let shown = cue_hint(ui, &text, shorter);
                    let cut = shown != text;
                    let label = ui.add(
                        egui::Label::new(RichText::new(shown).size(12.0).color(color)).truncate(),
                    );
                    if cut {
                        label.on_hover_text(&text);
                    }
                });
            });
        });
        if sections.is_empty() {
            ui.label(
                "Add a section with + in the Sections lane, or use File → Start Screen → Sketch a song to try a set.",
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
        // A held key's repeats are swallowed too, but
        // never re-pick: a second pick of the same section cancels its cue.
        let key = self.live_views.cue_keys.then(|| {
            ui.input_mut(|i| {
                let first = i.events.iter().find_map(|e| match e {
                    egui::Event::Key {
                        key,
                        pressed: true,
                        repeat: false,
                        modifiers,
                        ..
                    } if modifiers.is_none() => digit_keys.iter().position(|k| k == key),
                    _ => None,
                });
                for k in digit_keys {
                    i.consume_key(egui::Modifiers::NONE, k);
                }
                first
            })
        });
        let key = key.flatten();
        let meter = self.project.signature_map();
        let mut pick = key.and_then(|i| sections.get(i)).filter(|s| {
            !locked
                && (!project_loop.enabled
                    || (project_loop.start_tick..project_loop.end_tick).contains(&s.start_tick))
        });
        let large = ui.available_height() >= 142. && ui.available_width() >= 420.;
        // Keep large launch targets, but expose every page without a hidden scroll gesture.
        let gap = ui.spacing().item_spacing.x;
        let columns = ((ui.available_width() / (148. + gap)).floor() as usize).max(1);
        let per_page = if large { columns * 2 } else { sections.len() };
        let last_page = (sections.len() - 1) / per_page;
        let page = &mut self.live_views.pad_page;
        *page = (*page).min(last_page);
        let browsing = &mut self.live_views.browsing_pads;
        if large {
            let focus = self
                .live_views
                .pending
                .as_ref()
                .map(|q| q.marker)
                .or_else(|| current.map(|s| s.marker_id));
            if !*browsing
                && let Some(marker) = focus
                && let Some(index) = sections.iter().position(|s| s.marker_id == marker)
            {
                *page = index / per_page;
            }
            let anchor = self
                .live_views
                .pending
                .as_ref()
                .map(|q| q.start)
                .unwrap_or_else(|| self.transport.display_tick());
            let eligible = |s: &&SongSection| {
                !project_loop.enabled
                    || (project_loop.start_tick..project_loop.end_tick).contains(&s.start_tick)
            };
            let prev = sections
                .iter()
                .filter(eligible)
                .rev()
                .find(|s| s.start_tick < anchor && s.end_tick <= anchor);
            let next = sections
                .iter()
                .filter(eligible)
                .find(|s| s.start_tick > anchor);
            ui.horizontal(|ui| {
                let short = last_page > 0 && ui.available_width() < 660.;
                let nav = if short {
                    [("Prev", prev), ("Next", next)]
                } else {
                    [("Previous section", prev), ("Next section", next)]
                };
                for (label, target) in nav {
                    if ui
                        .add_enabled(!locked && target.is_some(), egui::Button::new(label))
                        .on_hover_text(
                            target.map_or("No section in this direction", |s| s.name.as_str()),
                        )
                        .clicked()
                    {
                        *browsing = false;
                        pick = target;
                    }
                }
                if last_page > 0 {
                    ui.separator();
                    if ui
                        .add_enabled(
                            *page > 0,
                            egui::Button::new(if short { "Earlier" } else { "Earlier pads" }),
                        )
                        .clicked()
                    {
                        *browsing = true;
                        *page -= 1;
                    }
                    let first = *page * per_page;
                    ui.label(
                        RichText::new(format!(
                            "{}–{} of {}",
                            first + 1,
                            (first + per_page).min(sections.len()),
                            sections.len()
                        ))
                        .strong(),
                    );
                    if ui
                        .add_enabled(
                            *page < last_page,
                            egui::Button::new(if short { "More" } else { "More pads" }),
                        )
                        .clicked()
                    {
                        *browsing = true;
                        *page += 1;
                    }
                    if ui
                        .add(egui::Button::selectable(!*browsing, "Follow NOW"))
                        .on_hover_text("Follow the current or queued section as playback advances")
                        .clicked()
                    {
                        *browsing = !*browsing;
                    }
                }
                if let Some(section) = current.filter(|_| ui.available_width() >= 90.) {
                    let fraction =
                        self.transport
                            .playhead_tick
                            .saturating_sub(section.start_tick) as f32
                            / section.end_tick.saturating_sub(section.start_tick).max(1) as f32;
                    let (bar, _) = ui.allocate_exact_size(
                        vec2((ui.available_width() - 48.).clamp(24., 240.), 6.),
                        egui::Sense::hover(),
                    );
                    ui.painter()
                        .rect_filled(bar, 3., theme::palette::line_soft());
                    let mut elapsed = bar;
                    elapsed.set_width(bar.width() * fraction.clamp(0., 1.));
                    ui.painter().rect_filled(elapsed, 3., highlight());
                    ui.weak(format!("{:.0}%", 100. * fraction));
                }
            });
        }
        let pads_h = ui.available_height().max(44.);
        // Docked, pads stay button sized. With Perform's height they fill it.
        let roomy = pads_h > 100.;
        let pad_size = if large {
            let width = (ui.available_width() / columns.min(sections.len()) as f32 - gap)
                .min(if roomy { 460. } else { 224. });
            let rows = if sections.len() <= columns { 1. } else { 2. };
            vec2(width, (pads_h / rows - 5.).clamp(45., 420.))
        } else {
            vec2(148., 40.)
        };
        let key_scale = if large {
            (pad_size.y / 98.).clamp(1., 1.6)
        } else {
            1.
        };
        egui::ScrollArea::vertical()
            .id_salt("cue_stack")
            .max_height(pads_h)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    for (i, s) in sections
                        .iter()
                        .enumerate()
                        .skip(*page * per_page)
                        .take(per_page)
                    {
                        let queued = self
                            .live_views
                            .pending
                            .as_ref()
                            .is_some_and(|q| q.marker == s.marker_id);
                        let active = current.is_some_and(|c| c.marker_id == s.marker_id);
                        let state = if queued {
                            "NEXT"
                        } else if active {
                            "NOW"
                        } else {
                            ""
                        };
                        let in_loop = !project_loop.enabled
                            || (project_loop.start_tick..project_loop.end_tick)
                                .contains(&s.start_tick);
                        let span = crate::timeline::bar_span(&meter, s);
                        let title = format!("{}  {}", i + 1, s.name);
                        let unit = if span.contains('–') { "bars" } else { "bar" };
                        let position = format!("{unit} {span}");
                        let label = if state.is_empty() {
                            format!("{title}\n{position}")
                        } else {
                            format!("{title}  ·  {state}\n{position}")
                        };
                        let shortcut = i < digit_keys.len();
                        // Text starts after the key cap, or the color stripe.
                        let inset = if shortcut { 20. + 18. * key_scale } else { 14. };
                        let text_width = pad_size.x - inset - 8.;
                        let title = if shortcut { s.name.clone() } else { title };
                        // A long name gets smaller letters before it loses any.
                        let mut title_size = if large {
                            (pad_size.y * 0.22).clamp(15., 32.)
                        } else {
                            13.
                        };
                        let title_font = loop {
                            let font = FontId::proportional(title_size);
                            if title_size <= 13.
                                || theme::fit_label(ui, &title, font.clone(), text_width) == title
                            {
                                break font;
                            }
                            title_size = (title_size - 1.).max(13.);
                        };
                        let detail_font = FontId::proportional(if large {
                            (pad_size.y * 0.13).clamp(12., 18.)
                        } else {
                            12.
                        });
                        let title = theme::fit_label(ui, &title, title_font.clone(), text_width);
                        // The state leads the second line, so neither a long
                        // name nor a long bar range can cut it off.
                        let line = |text: &str| {
                            theme::fit_label(ui, text, detail_font.clone(), text_width)
                        };
                        let position = if state.is_empty() {
                            position
                        } else {
                            let full = format!("{state} · {position}");
                            if line(&full) == full {
                                full
                            } else {
                                format!("{state} · {span}")
                            }
                        };
                        let position = line(&position);
                        let usable = !locked && in_loop;
                        let color = crate::timeline::section_color(&s.name);
                        let tile = if queued {
                            theme::role::primary_container()
                        } else {
                            let tint = if active { 0.30 } else { 0.14 };
                            theme::mix(theme::palette::bg2(), color, tint)
                        };
                        let pad = ui
                            .add_enabled(
                                usable,
                                egui::Button::selectable(queued, "")
                                    .fill(tile)
                                    .min_size(pad_size),
                            )
                            .on_hover_text(&label)
                            .on_disabled_hover_text(if locked {
                                "Finish recording first"
                            } else {
                                "Outside the active project loop"
                            });
                        pad.widget_info(|| {
                            egui::WidgetInfo::selected(egui::Role::Button, usable, queued, &label)
                        });
                        let (title_ink, detail_ink) = if !usable {
                            (muted(), theme::palette::text_faint())
                        } else if queued {
                            let ink = theme::role::on_primary_container();
                            (ink, ink)
                        } else if active {
                            (theme::palette::text_bright(), highlight())
                        } else {
                            (theme::palette::text(), muted())
                        };
                        let painter = ui.painter().with_clip_rect(pad.rect);
                        let title = painter.layout_no_wrap(title, title_font, title_ink);
                        let detail = painter.layout_no_wrap(position, detail_font, detail_ink);
                        let gap = if large { 0.04 * pad_size.y } else { 0. };
                        let text_h = title.size().y + gap + detail.size().y;
                        let at = pos2(pad.rect.left() + inset, pad.rect.center().y - text_h / 2.);
                        let below = vec2(0., title.size().y + gap);
                        painter.galley(at, title, title_ink);
                        painter.galley(at + below, detail, detail_ink);
                        if shortcut {
                            let center = pad.rect.left_center() + vec2(9. + 8. * key_scale, 0.);
                            let keycap =
                                egui::Rect::from_center_size(center, vec2(16., 19.) * key_scale);
                            let ink = if usable { highlight() } else { muted() };
                            ui.painter().rect(
                                keycap,
                                3.,
                                theme::alpha(ink, 20),
                                (1., ink),
                                egui::StrokeKind::Inside,
                            );
                            ui.painter().text(
                                center,
                                egui::Align2::CENTER_CENTER,
                                i + 1,
                                FontId::monospace(12. * key_scale),
                                ink,
                            );
                        }
                        ui.painter().rect_filled(
                            egui::Rect::from_min_size(
                                pad.rect.left_top() + vec2(3., 6.),
                                vec2(3., pad.rect.height() - 12.),
                            ),
                            1.,
                            color,
                        );
                        if active {
                            ui.painter().rect_stroke(
                                pad.rect,
                                4.,
                                (1.5, highlight()),
                                egui::StrokeKind::Inside,
                            );
                        }
                        if !locked && in_loop && pad.clicked() {
                            pick = Some(s);
                        }
                    }
                });
            });
        if let Some(s) = pick {
            if large
                && !*browsing
                && let Some(index) = sections
                    .iter()
                    .position(|section| section.marker_id == s.marker_id)
            {
                *page = index / per_page;
            }
            self.choose_cue(s);
        }
    }
}

/// The Cue Desk's inner height when it is docked with its bar dial.
const DOCKED_HEIGHT: f32 = 204.;

/// The longest form of the cue hint that fits: all of it, its last part (the
/// digit keys), then `shorter`. Notices have no `shorter` and stay whole.
fn cue_hint(ui: &egui::Ui, text: &str, shorter: &str) -> String {
    if shorter.is_empty() {
        return text.to_owned();
    }
    let width = ui.available_width();
    let fits = |s: &str| {
        ui.painter()
            .layout_no_wrap(s.to_owned(), FontId::proportional(12.), muted())
            .size()
            .x
            <= width
    };
    let keys = text.rsplit(" · ").next().unwrap_or(text);
    [text, keys]
        .into_iter()
        .find(|s| fits(s))
        .unwrap_or(shorter)
        .to_owned()
}

fn bar_clock(
    ui: &mut egui::Ui,
    meter: &SignatureMap,
    tick: u64,
    current: Option<&SongSection>,
    rings: &[(u16, Color32); 4],
    height: f32,
    scale: f32,
) {
    let (rect, _) = ui.allocate_exact_size(
        vec2(ui.available_width(), height.max(104.)),
        egui::Sense::hover(),
    );
    let p = ui.painter_at(rect);
    let c = pos2(rect.left() + 55. * scale, rect.center().y);
    let bar = meter.bar_index(tick);
    let start = meter.bar_tick(bar);
    let end = meter.bar_tick(bar.saturating_add(1));
    let sig = meter.at(tick);
    let phase = (tick.saturating_sub(start) as f32 / (end - start).max(1) as f32).clamp(0., 1.);
    let polar =
        |radius: f32, f: f32| -> Pos2 { c + Vec2::angled(TAU * f - FRAC_PI_2) * radius * scale };
    for (i, (mask, color)) in rings.iter().enumerate() {
        let radius = 34. + i as f32 * 5.5;
        p.circle_stroke(c, radius * scale, (0.6, theme::palette::line_soft()));
        for j in 0..16 {
            if mask & (1 << j) != 0 {
                p.line_segment(
                    [
                        polar(radius, (j as f32 + 0.08) / 16.),
                        polar(radius, (j as f32 + 0.90) / 16.),
                    ],
                    (3. * scale, *color),
                );
            }
        }
    }
    p.circle_stroke(c, 28. * scale, (1., theme::palette::line_soft()));
    let len = sig.ticks_per_beat();
    let beats = (end - start).div_ceil(len).clamp(1, 64);
    for i in 0..beats {
        let f = (i * len) as f32 / (end - start).max(1) as f32;
        p.line_segment(
            [polar(22., f), polar(28., f)],
            Stroke::new(if i == 0 { 3. } else { 1. }, highlight()),
        );
    }
    p.line_segment([c, polar(25., phase)], (2., highlight()));
    p.circle_filled(c, 3. * scale, highlight());
    let label = egui::Align2::LEFT_CENTER;
    let x = c.x + 59. * scale;
    p.text(
        pos2(x, c.y - 10. * scale),
        label,
        format!("BAR {:02}", bar + 1),
        FontId::monospace(20.0 * scale),
        theme::palette::text_bright(),
    );
    let beat = (tick.saturating_sub(start) / len) + 1;
    p.text(
        pos2(x, c.y + 10. * scale),
        label,
        format!("BEAT {beat}  ·  {}/{}", sig.numerator, sig.denominator),
        FontId::monospace(12.0 * scale.min(1.5)),
        muted(),
    );
    // At Perform's size the bar above the pads already shows this.
    if let Some(s) = current.filter(|_| scale <= 1.) {
        let progress = tick.saturating_sub(s.start_tick) as f32 / s.length_ticks().max(1) as f32;
        let y = rect.bottom() - 1.;
        p.line_segment(
            [pos2(rect.left(), y), pos2(rect.right(), y)],
            (2., muted().gamma_multiply(0.25)),
        );
        p.line_segment(
            [
                pos2(rect.left(), y),
                pos2(rect.left() + rect.width() * progress, y),
            ],
            (2., highlight()),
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
