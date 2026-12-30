//! The Sections lane under the ruler: song sections (marker to marker) as
//! blocks you can click to jump to, drag to rearrange, and right-click to
//! loop, duplicate, delete or rename. See `daw_core::SongSection`.

use super::*;
use daw_core::SongSection;

/// Height of the Sections lane.
pub(crate) const SECTIONS_HEIGHT: f32 = 26.0;
/// The lane before any section exists: just tall enough for its + button,
/// so projects that never use sections give the space back to tracks.
pub(crate) const SECTIONS_EMPTY_HEIGHT: f32 = 20.0;

/// Height of the Sections lane for `project`.
pub(crate) fn sections_lane_height(project: &daw_core::Project) -> f32 {
    if project.markers.is_empty() {
        SECTIONS_EMPTY_HEIGHT
    } else {
        SECTIONS_HEIGHT
    }
}

pub(super) const LOCK_HINT: &str = "Finish recording to jump, loop or move music.";

// The theme deliberately leaves egui's disabled_alpha at 1, so plain
// menu rows need the same explicit muted ink as themed buttons.
pub(super) fn menu_entry(
    ui: &mut egui::Ui,
    enabled: bool,
    label: impl Into<egui::RichText>,
    shortcut: &str,
) -> egui::Response {
    let mut label = label.into();
    if !enabled {
        label = label.color(theme::palette::text_faint());
    }
    let mut button = egui::Button::new(label);
    if !shortcut.is_empty() && enabled {
        button = button.shortcut_text(shortcut);
    }
    ui.add_enabled(enabled, button)
}

fn section_id(marker: u64) -> egui::Id {
    egui::Id::NULL.with(("song section", marker))
}

// Never let an overflow affordance take the last usable drag target.
fn more_button(block: egui::Rect) -> Option<egui::Rect> {
    (block.width() >= 92.0).then(|| {
        egui::Rect::from_center_size(
            block.right_center() - egui::vec2(12., 0.),
            egui::vec2(24., block.height()),
        )
    })
}

/// Section colours. Sections with the same name share a colour, so every
/// Chorus reads as a chorus at a glance.
const SECTION_COLORS: [egui::Color32; 6] = [
    role::SECTION,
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

/// The bars a section covers, as a cue sheet reads them: "9–16", or "9"
/// for a section within one bar.
pub(crate) fn bar_span(meter: &daw_core::SignatureMap, section: &SongSection) -> String {
    let first = meter.position(section.start_tick).bar;
    let last = meter
        .position(section.end_tick.saturating_sub(1).max(section.start_tick))
        .bar;
    if last > first {
        format!("{first}–{last}")
    } else {
        first.to_string()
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

    /// Pointer, keyboard and assistive technology use the same actions. Query
    /// the current pass's lock, never the state at the time the menu opened.
    fn section_menu_content(
        &mut self,
        ui: &mut egui::Ui,
        frame: &mut TimelineFrame<'_>,
        sections: &[SongSection],
        meter: &daw_core::SignatureMap,
        playhead_tick: u64,
    ) {
        let project = &mut *frame.project;
        let out = &mut *frame.out;
        let locked = frame.section_time_locked;
        ui.set_width(248.0);
        ui.spacing_mut().item_spacing.y = 3.0;
        let target = sections
            .iter()
            .find(|s| Some(s.marker_id) == self.section_menu);
        let add_at_playhead = |ui: &mut egui::Ui| {
            menu_entry(
                ui,
                !sections.iter().any(|s| s.start_tick == playhead_tick),
                "Add Section at Playhead",
                "",
            )
            .on_disabled_hover_text("A section already starts here")
            .clicked()
        };
        let Some(section) = target else {
            if add_at_playhead(ui) {
                self.add_song_section(project, playhead_tick, out);
                ui.close();
            }
            return;
        };
        let id = section.marker_id;
        ui.horizontal(|ui| {
            let (swatch, _) = ui.allocate_exact_size(egui::vec2(4., 29.), egui::Sense::hover());
            ui.painter()
                .rect_filled(swatch, 2., section_color(&section.name));
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 1.;
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(&section.name)
                            .family(theme::semibold())
                            .color(theme::palette::text_bright())
                            .size(13.0),
                    )
                    .truncate(),
                );
                ui.label(theme::micro_heading(format!(
                    "{}  ·  {}",
                    meter.position(section.start_tick),
                    bar_count(meter, section)
                )));
            });
        });
        if locked {
            ui.label(egui::RichText::new(LOCK_HINT).size(12.0).color(role::SOLO));
        }
        ui.separator();
        if menu_entry(ui, !locked, "Jump to Start", "Enter").clicked() {
            out.seek_tick = Some(section.start_tick);
            ui.close();
        }
        if ui
            .add(egui::Button::new("Rename…").shortcut_text(Id::Rename.shortcut(ui.ctx())))
            .clicked()
        {
            self.marker_renaming = Some((id, section.name.clone(), false));
            ui.close();
        }
        if menu_entry(ui, !locked, "Loop This Section", "").clicked() {
            let region = &mut project.transport.loop_region;
            region.start_tick = section.start_tick;
            region.end_tick = section.end_tick;
            region.enabled = true;
            out.loop_changed = true;
            out.discrete_edited = true;
            out.status = Some(format!("Looping {}", section.name));
            ui.close();
        }
        if menu_entry(ui, !locked, "Duplicate Section", "").clicked() {
            if project.duplicate_section(id) {
                time_edit_applied(out, format!("Duplicated {}", section.name));
            } else {
                out.status =
                    Some("Can't duplicate: a looped clip would expand past its limit".to_owned());
            }
            ui.close();
        }
        for (label, later) in [("Move Earlier", false), ("Move Later", true)] {
            let index = sections.iter().position(|s| s.marker_id == id);
            let possible =
                index.is_some_and(|i| if later { i + 1 < sections.len() } else { i > 0 });
            if menu_entry(ui, possible && !locked, label, "").clicked() {
                match project.swap_section(id, later) {
                    Ok(()) => time_edit_applied(out, format!("Moved {}", section.name)),
                    Err(reason) => out.status = Some(reason.to_owned()),
                }
                ui.close();
            }
        }
        ui.separator();
        if add_at_playhead(ui) {
            self.add_song_section(project, playhead_tick, out);
            ui.close();
        }
        if menu_entry(ui, !locked, "Remove Section Label", "")
            .on_hover_text("Keep the music; this section joins the one before it")
            .clicked()
        {
            out.discrete_edited |= project.delete_marker(id);
            ui.close();
        }
        if menu_entry(
            ui,
            !locked,
            egui::RichText::new("Delete Section and Its Bars").color(role::ON_DANGER_CONTAINER),
            "",
        )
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
    }

    /// Paint the lane; return whether it owns the arrangement's editing keys.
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
    ) -> bool {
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
        let locked = frame.section_time_locked;
        let mut open_menu = false;
        let mut section_has_focus = false;
        let mut move_to = None;
        let pointer = response.interact_pointer_pos();
        let clicked = response.clicked() || response.secondary_clicked();
        let clicked_section = pointer
            .filter(|_| clicked)
            .and_then(hit)
            .map(|s| s.marker_id);
        if clicked {
            *frame.editor_focus = EditorFocus::Timeline;
            self.selected_section = None;
            self.section_menu = None;
        }
        // Keep the lane as one pointer surface so drags can cross blocks. Each
        // visible section has its own stable keyboard and screen-reader target.
        response
            .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Group, true, "Song sections"));
        let keyboard = crate::modal_focus::shortcuts_allowed(ui.ctx());
        let help = if locked {
            LOCK_HINT
        } else {
            "Enter to jump · Left/Right to browse · Shift+F10 for actions"
        };
        for (index, &(section, block)) in blocks.iter().enumerate() {
            let visible = block.intersect(rect).intersect(ui.clip_rect());
            if !visible.is_positive() {
                continue;
            }
            let id = section.marker_id;
            let target = section_id(id);
            let item = ui.interact(visible, target, egui::Sense::focusable_noninteractive());
            let (activate, menu) = ui.input(|i| {
                (
                    keyboard
                        && i.has_accesskit_action_request(target, egui::accesskit::Action::Click),
                    keyboard
                        && i.has_accesskit_action_request(
                            target,
                            egui::accesskit::Action::ShowContextMenu,
                        ),
                )
            });
            let pressed = clicked_section == Some(id);
            if (item.gained_focus() && keyboard) || activate || menu || pressed {
                *frame.editor_focus = EditorFocus::Timeline;
                self.selected_section = Some(id);
                item.request_focus();
            }
            let focused = item.has_focus() && keyboard;
            section_has_focus |= focused;
            let more = pressed
                && pointer.is_some_and(|p| more_button(visible).is_some_and(|r| r.contains(p)));
            let menu_key =
                focused && ui.input_mut(|i| i.consume_key(egui::Modifiers::SHIFT, egui::Key::F10));
            if menu_key || menu || more || (pressed && response.secondary_clicked()) {
                self.section_menu = Some(id);
                open_menu = true;
            } else if (pressed && response.double_clicked())
                || (focused && Id::Rename.consume(ui.ctx()))
            {
                self.marker_renaming = Some((id, section.name.clone(), false));
            } else if activate
                || pressed
                || (focused && crate::key_pressed_once(ui, egui::Key::Enter))
            {
                if locked {
                    out.status = Some(LOCK_HINT.to_owned());
                } else {
                    out.seek_tick = Some(section.start_tick);
                }
            }
            if focused {
                self.hover_hint = Some(help);
                let mut step = |key, delta| {
                    if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, key)) {
                        ui.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
                        move_to = index.checked_add_signed(delta).and_then(|n| blocks.get(n));
                    }
                };
                step(egui::Key::ArrowLeft, -1);
                step(egui::Key::ArrowRight, 1);
            }
            item.widget_info(|| {
                egui::WidgetInfo::selected(
                    egui::Role::Button,
                    true,
                    self.selected_section == Some(id),
                    format!(
                        "{} · bars {} · {} · {}",
                        section.name,
                        bar_span(&meter, section),
                        meter.position(section.start_tick),
                        bar_count(&meter, section)
                    ),
                )
            });
            ui.ctx().accesskit_node_builder(target, |node| {
                node.set_description(help);
                if !locked {
                    node.add_action(egui::accesskit::Action::Click);
                }
                node.add_action(egui::accesskit::Action::ShowContextMenu);
            });
        }
        if let Some((section, block)) = move_to {
            let id = section.marker_id;
            self.selected_section = Some(id);
            if !rect.contains_rect(*block) {
                self.scroll_to(section.start_tick);
            }
            ui.memory_mut(|m| m.request_focus(section_id(id)));
            ui.ctx().request_repaint();
        }
        let response = response.on_hover_text(if blocks.is_empty() {
            "Song sections: click + to add Intro, Verse, Chorus…"
        } else if locked {
            LOCK_HINT
        } else {
            "Click to jump · double-click to rename · drag to move · Alt-drag to copy · Shift+F10 for actions"
        });
        if self
            .selected_section
            .is_some_and(|id| !sections.iter().any(|s| s.marker_id == id))
        {
            self.selected_section = None;
        }
        let popup_id = egui::Popup::default_response_id(&response);
        let close_by_key = egui::Popup::is_id_open(ui.ctx(), popup_id)
            && ui.input(|i| i.key_pressed(egui::Key::Escape));
        let mut popup = egui::Popup::context_menu(&response);
        if let Some((section, block)) = blocks
            .iter()
            .find(|(s, _)| Some(s.marker_id) == self.section_menu)
        {
            popup = popup
                .anchor(block.intersect(rect))
                .anchor_widget(section_id(section.marker_id))
                .accessible_name(format!("{} actions", section.name));
        }
        if open_menu {
            popup = popup.open_memory(egui::SetOpenCommand::Bool(true));
        }
        popup.show(|ui| {
            self.section_menu_content(ui, frame, &sections, &meter, playhead_tick);
        });

        if close_by_key && let Some(id) = self.section_menu {
            ui.memory_mut(|m| m.request_focus(section_id(id)));
        }

        let project = &mut *frame.project;
        let out = &mut *frame.out;
        // Drag a block to another boundary: the section and its music move there.
        // Recheck at drop: count-in may have begun after the original press.
        if locked {
            self.section_drag = None;
        }
        if keyboard && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.section_drag = None;
            self.selected_section = None;
        }
        if !locked
            && response.drag_started_by(egui::PointerButton::Primary)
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
        painter.rect_filled(rect, 0.0, theme::palette::bg0());
        // The empty-lane hint shows on hover only, so it guides without
        // nagging projects that don't use sections.
        if blocks.is_empty() && response.hovered() {
            painter.text(
                egui::pos2(rect.left() + 8.0, rect.center().y),
                egui::Align2::LEFT_CENTER,
                "No sections yet: click + to add one, or right-click here",
                egui::FontId::proportional(12.0),
                theme::palette::text_faint(),
            );
        }
        let font = egui::FontId::new(12.0, theme::semibold());
        for (section, block) in &blocks {
            if !block.intersects(rect) {
                continue;
            }
            let color = section_color(&section.name);
            let selected = self.selected_section == Some(section.marker_id);
            let lifted = self.section_drag == Some(section.marker_id);
            let visible = block.intersect(rect);
            let hovered = response.hover_pos().filter(|p| visible.contains(*p));
            let focused = ui.memory(|m| m.has_focus(section_id(section.marker_id)));
            let fill = theme::mix(
                theme::palette::bg1(),
                color,
                if lifted {
                    0.12
                } else if selected {
                    0.38
                } else if hovered.is_some() {
                    0.30
                } else {
                    0.20
                },
            );
            painter.rect_filled(*block, 4.0, fill);
            if selected || focused {
                painter.rect_stroke(
                    visible,
                    4.0,
                    (if focused { 2.0 } else { 1.0 }, role::focus()),
                    egui::StrokeKind::Inside,
                );
            }
            let clipped = painter.with_clip_rect(visible.shrink(2.0));
            let y = block.center().y;
            clipped.rect_filled(
                egui::Rect::from_center_size(
                    egui::pos2(visible.left() + 5., y),
                    egui::vec2(3., 12.),
                ),
                2.,
                color,
            );
            let left = visible.left() + 11.;
            let mut right = visible.right() - 6.;
            if let Some(button) = more_button(visible) {
                if hovered.is_some_and(|p| button.contains(p)) {
                    clipped.rect_filled(button.shrink(2.0), 3.0, theme::alpha(color, 70));
                }
                theme::paint_icon(
                    &clipped,
                    Icon::MoreVert,
                    button.center(),
                    11.0,
                    theme::palette::text(),
                );
                right = button.left() - 3.;
            }
            let name = clipped.layout_no_wrap(
                section.name.clone(),
                font.clone(),
                theme::palette::text_bright(),
            );
            let bars = clipped.layout_no_wrap(
                bar_span(&meter, section),
                egui::FontId::proportional(12.0),
                theme::palette::text(),
            );
            if left + name.size().x + bars.size().x + 12.0 <= right {
                clipped.galley(
                    egui::pos2(right - bars.size().x, y - bars.size().y / 2.),
                    bars,
                    theme::palette::text(),
                );
            }
            if right > left {
                let text = clipped
                    .with_clip_rect(egui::Rect::from_x_y_ranges(left..=right, visible.y_range()));
                text.galley(
                    egui::pos2(left, y - name.size().y / 2.),
                    name,
                    theme::palette::text_bright(),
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
                    egui::Stroke::new(1.0, theme::role::focus().gamma_multiply(0.5)),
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
                let line = egui::Stroke::new(2.0, theme::role::focus());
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
        section_has_focus |= rename_rect.is_some();
        if rename_rect.is_none() {
            self.marker_renaming = None;
        } else {
            let marker = self.marker_renaming.as_ref().map(|(id, ..)| *id);
            self.show_marker_rename(ui, project, rename_rect, out);
            if self.marker_renaming.is_none()
                && let Some(id) = marker
                && ui.input(|i| i.key_pressed(egui::Key::Enter) || i.key_pressed(egui::Key::Escape))
            {
                ui.memory_mut(|m| m.request_focus(section_id(id)));
            }
        }
        section_has_focus
    }
}
