//! The Sections lane under the ruler: song sections (marker to marker) as
//! blocks you can click to jump to, drag to rearrange, and right-click to
//! loop, duplicate, delete or rename. See `daw_core::SongSection`.

use super::*;
use daw_core::SongSection;

/// Height of the Sections lane.
pub(crate) const SECTIONS_HEIGHT: f32 = 26.0;

/// Section colours. Sections with the same name share a colour, so every
/// Chorus reads as a chorus at a glance.
const SECTION_COLORS: [egui::Color32; 6] = [
    role::ACCENT,
    role::SOLO,
    role::METRONOME,
    role::MONITOR,
    role::MUTE,
    role::LOOP,
];

pub(crate) fn section_color(name: &str) -> egui::Color32 {
    let hash = name.trim().to_lowercase().bytes().fold(0_usize, |h, b| {
        h.wrapping_mul(31).wrapping_add(usize::from(b))
    });
    SECTION_COLORS[hash % SECTION_COLORS.len()]
}

/// "8 bars", "1 bar" or "2.5 bars".
fn bar_count(meter: &daw_core::SignatureMap, section: &SongSection) -> String {
    let bars = meter.bars_at(section.end_tick) - meter.bars_at(section.start_tick);
    if (bars - bars.round()).abs() < 0.01 {
        let whole = bars.round() as u64;
        format!("{whole} bar{}", if whole == 1 { "" } else { "s" })
    } else {
        format!("{bars:.1} bars")
    }
}

/// Marks a whole-project time edit: every engine view of the song changes.
fn time_edit_applied(out: &mut TimelineOutput, status: String) {
    out.sequence_dirty = true;
    out.audio_clips_dirty = true;
    out.full_engine_sync = true;
    out.discrete_edited = true;
    out.status = Some(status);
}

impl TimelineView {
    pub(super) fn add_song_section(
        &mut self,
        project: &mut Project,
        tick: u64,
        out: &mut TimelineOutput,
    ) {
        let name = project.next_section_name();
        self.selected_section = Some(project.add_section(tick, &name));
        if self
            .viewport_ticks
            .is_some_and(|(left, right)| !(left..right).contains(&tick))
        {
            self.scroll_to(tick);
        }
        out.discrete_edited = true;
        out.status = Some(format!("Added {name} · double-click to rename"));
    }

    /// Paints the Sections lane into `response`'s rect and handles its input.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_sections_lane(
        &mut self,
        ui: &mut egui::Ui,
        frame: &mut TimelineFrame<'_>,
        response: egui::Response,
        origin_x: f32,
        px_per_tick: f32,
        lanes_viewport: egui::Rect,
        playhead_tick: u64,
    ) {
        let project = &mut *frame.project;
        let out = &mut *frame.out;
        let rect = response.rect;
        let meter = project.signature_map();
        let sections = project.sections();
        let x = |tick: u64| origin_x + tick as f32 * px_per_tick;
        let blocks: Vec<(&SongSection, egui::Rect)> = sections
            .iter()
            .map(|section| {
                let block = egui::Rect::from_min_max(
                    egui::pos2(x(section.start_tick) + 1.0, rect.top() + 3.0),
                    egui::pos2(
                        (x(section.end_tick) - 1.0).max(x(section.start_tick) + 4.0),
                        rect.bottom() - 3.0,
                    ),
                );
                (section, block)
            })
            .collect();
        let hit = |pos: egui::Pos2| {
            blocks
                .iter()
                .find(|(_, block)| block.contains(pos))
                .map(|(section, _)| *section)
        };
        let response = response.on_hover_text(if blocks.is_empty() {
            "Song sections: click + to add Intro, Verse, Chorus…"
        } else {
            "Click to jump · double-click to rename · drag to move music · Alt-drag to copy · right-click for more"
        });
        response
            .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Song sections"));

        // Click jumps; double-click renames; right-click opens the menu.
        if (response.clicked() || response.secondary_clicked())
            && let Some(pos) = response.interact_pointer_pos()
        {
            *frame.editor_focus = EditorFocus::Timeline;
            match hit(pos) {
                Some(section) => {
                    self.selected_section = Some(section.marker_id);
                    if response.clicked() {
                        out.seek_tick = Some(section.start_tick);
                    }
                    if response.double_clicked() {
                        self.marker_renaming =
                            Some((section.marker_id, section.name.clone(), false));
                    }
                }
                None => self.selected_section = None,
            }
            self.section_menu = self
                .selected_section
                .filter(|_| response.secondary_clicked());
        }
        if self
            .selected_section
            .is_some_and(|id| !sections.iter().any(|s| s.marker_id == id))
        {
            self.selected_section = None;
        }

        egui::Popup::context_menu(&response).show(|ui| {
            ui.set_min_width(220.0);
            let target = sections
                .iter()
                .find(|s| Some(s.marker_id) == self.section_menu);
            if ui
                .add_enabled(
                    !sections.iter().any(|s| s.start_tick == playhead_tick),
                    egui::Button::new("Add Section at Playhead"),
                )
                .on_disabled_hover_text("A section already starts here")
                .clicked()
            {
                self.add_song_section(project, playhead_tick, out);
                ui.close();
            }
            let Some(section) = target else {
                return;
            };
            ui.separator();
            let id = section.marker_id;
            ui.label(theme::micro_heading(format!(
                "{} · {}",
                section.name,
                bar_count(&meter, section)
            )));
            if ui.button("Rename…").clicked() {
                self.marker_renaming = Some((id, section.name.clone(), false));
                ui.close();
            }
            if ui.button("Loop This Section").clicked() {
                let region = &mut project.transport.loop_region;
                region.start_tick = section.start_tick;
                region.end_tick = section.end_tick;
                region.enabled = true;
                out.loop_changed = true;
                out.discrete_edited = true;
                out.status = Some(format!("Looping {}", section.name));
                ui.close();
            }
            if ui.button("Duplicate Section").clicked() {
                if project.duplicate_section(id) {
                    time_edit_applied(out, format!("Duplicated {}", section.name));
                } else {
                    out.status = Some(
                        "Can't duplicate: a looped clip would expand past its limit".to_owned(),
                    );
                }
                ui.close();
            }
            for (label, later) in [("Move Earlier", false), ("Move Later", true)] {
                let index = sections.iter().position(|s| s.marker_id == id);
                let possible =
                    index.is_some_and(|i| if later { i + 1 < sections.len() } else { i > 0 });
                if ui.add_enabled(possible, egui::Button::new(label)).clicked() {
                    match project.swap_section(id, later) {
                        Ok(()) => time_edit_applied(out, format!("Moved {}", section.name)),
                        Err(reason) => out.status = Some(reason.to_owned()),
                    }
                    ui.close();
                }
            }
            ui.separator();
            if ui
                .button("Remove Section Label")
                .on_hover_text("Keep the music; this section joins the one before it")
                .clicked()
            {
                out.discrete_edited |= project.delete_marker(id);
                ui.close();
            }
            if ui
                .add(egui::Button::new(
                    egui::RichText::new("Delete Section and Its Bars").color(role::DANGER),
                ))
                .on_hover_text("Remove this section's music; later sections move earlier")
                .clicked()
            {
                if project.delete_section(id) {
                    self.selected_section = None;
                    time_edit_applied(out, format!("Deleted {}", section.name));
                } else {
                    out.status =
                        Some("Can't delete: a looped clip would expand past its limit".to_owned());
                }
                ui.close();
            }
        });

        // Drag a block to another boundary: the section and its music move there.
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.section_drag = None;
            self.selected_section = None;
        }
        if response.drag_started_by(egui::PointerButton::Primary)
            && let Some(press) = ui.input(|i| i.pointer.press_origin())
            && let Some(section) = hit(press)
        {
            self.section_drag = Some(section.marker_id);
            self.selected_section = Some(section.marker_id);
            *frame.editor_focus = EditorFocus::Timeline;
        }
        let dragged = self
            .section_drag
            .and_then(|id| sections.iter().find(|s| s.marker_id == id));
        let copy = ui.input(|i| i.modifiers.alt);
        let drop_target = dragged.and_then(|section| {
            let pointer = ui.input(|i| i.pointer.interact_pos())?;
            if !rect.expand(8.0).contains(pointer) {
                return None;
            }
            sections
                .iter()
                .map(|s| s.start_tick)
                .chain(sections.last().map(|s| s.end_tick))
                .min_by(|&a, &b| {
                    (x(a) - pointer.x)
                        .abs()
                        .total_cmp(&(x(b) - pointer.x).abs())
                })
                // A short drag inside the original block is a no-op.
                .filter(|&tick| copy || tick < section.start_tick || tick > section.end_tick)
        });
        if response.drag_stopped() {
            if let (Some(section), Some(before)) = (&dragged, drop_target) {
                let edit = if copy {
                    project.copy_section_to(section.marker_id, before)
                } else {
                    project
                        .move_section_to(section.marker_id, before)
                        .map(|_| section.marker_id)
                };
                match edit {
                    Ok(id) => {
                        self.selected_section = Some(id);
                        let action = if copy { "Copied" } else { "Moved" };
                        time_edit_applied(out, format!("{action} {}", section.name));
                    }
                    Err(reason) => out.status = Some(reason.to_owned()),
                }
            }
            self.section_drag = None;
        }

        // Paint.
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, theme::palette::BG0);
        if blocks.is_empty() {
            painter.text(
                egui::pos2(rect.left() + 8.0, rect.center().y),
                egui::Align2::LEFT_CENTER,
                "No sections yet: click + to add one, or right-click here",
                egui::FontId::proportional(11.0),
                theme::palette::TEXT_FAINT,
            );
        }
        let font = egui::FontId::new(11.5, theme::semibold());
        for (section, block) in &blocks {
            if !block.intersects(rect) {
                continue;
            }
            let color = section_color(&section.name);
            let selected = self.selected_section == Some(section.marker_id);
            let lifted = self.section_drag == Some(section.marker_id);
            let fill = theme::mix(
                theme::palette::BG1,
                color,
                if selected { 0.5 } else { 0.32 },
            );
            painter.rect_filled(
                *block,
                4.0,
                if lifted {
                    fill.gamma_multiply(0.5)
                } else {
                    fill
                },
            );
            painter.rect_stroke(
                *block,
                4.0,
                egui::Stroke::new(
                    if selected { 2.0 } else { 1.0 },
                    if selected { theme::role::FOCUS } else { color },
                ),
                egui::StrokeKind::Inside,
            );
            let clipped = painter.with_clip_rect(block.shrink(2.0).intersect(rect));
            let name =
                clipped.layout_no_wrap(section.name.clone(), font.clone(), theme::palette::TEXT);
            let name_w = name.size().x;
            let text_x = block.left().max(rect.left()) + 7.0;
            clipped.galley(
                egui::pos2(text_x, block.center().y - name.size().y / 2.0),
                name,
                theme::palette::TEXT,
            );
            let bars = clipped.layout_no_wrap(
                format!("· {}", bar_count(&meter, section)),
                egui::FontId::proportional(11.0),
                theme::palette::TEXT_MUTED,
            );
            if text_x + name_w + 6.0 + bars.size().x < block.right() - 4.0 {
                clipped.galley(
                    egui::pos2(
                        text_x + name_w + 6.0,
                        block.center().y - bars.size().y / 2.0,
                    ),
                    bars,
                    theme::palette::TEXT_MUTED,
                );
            }
        }
        // The selected section, faintly across the tracks.
        if let Some(section) = self
            .selected_section
            .and_then(|id| sections.iter().find(|s| s.marker_id == id))
        {
            let band = egui::Rect::from_min_max(
                egui::pos2(x(section.start_tick), lanes_viewport.top()),
                egui::pos2(x(section.end_tick), lanes_viewport.bottom()),
            );
            let lanes = ui.painter().with_clip_rect(lanes_viewport);
            lanes.rect_filled(band, 0.0, theme::alpha(theme::palette::HIGHLIGHT, 7));
            for edge in [band.left(), band.right()] {
                lanes.vline(
                    edge,
                    lanes_viewport.y_range(),
                    egui::Stroke::new(1.0, theme::role::FOCUS.gamma_multiply(0.5)),
                );
            }
        }
        // While dragging: the block under the pointer and where it will land.
        if let (Some(section), Some(pointer)) = (
            dragged.filter(|_| self.section_drag.is_some()),
            ui.input(|i| i.pointer.interact_pos()),
        ) {
            let width = x(section.end_tick) - x(section.start_tick);
            let ghost = egui::Rect::from_center_size(
                egui::pos2(pointer.x, rect.center().y),
                egui::vec2(width.max(24.0), rect.height() - 6.0),
            );
            painter.rect_filled(ghost, 4.0, theme::alpha(section_color(&section.name), 90));
            if let Some(tick) = drop_target {
                let line = egui::Stroke::new(2.0, theme::role::FOCUS);
                painter.vline(x(tick), rect.y_range(), line);
                ui.painter().with_clip_rect(lanes_viewport).vline(
                    x(tick),
                    lanes_viewport.y_range(),
                    line,
                );
            }
            ui.ctx().set_cursor_icon(if copy {
                egui::CursorIcon::Copy
            } else {
                egui::CursorIcon::Grabbing
            });
        } else if response.hovered() && ui.input(|i| i.pointer.hover_pos()).and_then(hit).is_some()
        {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        let playhead = x(playhead_tick);
        if rect.x_range().contains(playhead) {
            painter.vline(
                playhead,
                rect.y_range(),
                egui::Stroke::new(2.0, theme::role::PLAYHEAD_LINE),
            );
        }

        // Rename in place over the block.
        let rename_rect = self.marker_renaming.as_ref().and_then(|(id, ..)| {
            blocks
                .iter()
                .find(|(section, _)| section.marker_id == *id)
                .map(|(_, block)| block.intersect(rect))
                .filter(|block| block.is_positive())
        });
        if rename_rect.is_none() {
            self.marker_renaming = None;
        } else {
            self.show_marker_rename(ui, project, rename_rect, out);
        }
    }
}
