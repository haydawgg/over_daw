//! View > Appearance: the color themes and accents, each shown as a small
//! drawing of the app. A pick applies at once and is kept for the next launch.

use eframe::egui::{
    self, Color32, CornerRadius, Rect, Response, Sense, Stroke, StrokeKind, Ui, pos2, vec2,
};

use crate::DawApp;
use crate::theme::themes::{Accent, Appearance, Theme};
use crate::theme::{self, OnStyle, palette, radius, role};

const CARD: egui::Vec2 = vec2(132.0, 118.0);
const GAP: f32 = 10.0;

impl DawApp {
    /// Applies `appearance` now. The settings file follows with the layout.
    pub(crate) fn set_appearance(&mut self, ctx: &egui::Context, appearance: Appearance) {
        self.layout.appearance = appearance;
        theme::set_appearance(ctx, appearance);
    }

    pub(super) fn draw_appearance_window(&mut self, ctx: &egui::Context) {
        if !self.layout.show_appearance {
            return;
        }
        let mut open = true;
        let mut picked = self.layout.appearance;
        let columns = (Theme::ALL.len() as f32) * (CARD.x + GAP) - GAP;
        let width = columns.min(ctx.content_rect().width() - 64.0);
        egui::Window::new(crate::theme::window_title("Appearance"))
            .id(crate::modal_focus::Window::Appearance.id())
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_pos(ctx.content_rect().center() - vec2(width, 300.0) * 0.5)
            .show(ctx, |ui| {
                ui.set_width(width);
                ui.label(theme::micro_heading("Theme"));
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(GAP, GAP);
                    for theme in Theme::ALL {
                        // A theme brings its own accent until one is chosen.
                        let shown = Appearance { theme, ..picked };
                        if theme_card(ui, shown, picked.theme == theme).clicked() {
                            picked.theme = theme;
                        }
                    }
                });
                ui.add_space(4.0);
                ui.label(theme::micro_heading("Accent"));
                ui.horizontal_wrapped(|ui| {
                    let own = picked.theme.own_accent();
                    for (accent, name) in std::iter::once((None, "Match Theme"))
                        .chain(Accent::ALL.map(|accent| (Some(accent), accent.name())))
                    {
                        let color = accent.unwrap_or(own).colors().accent;
                        let chip = theme::Button::new(name).leading_dot(color).toggled(
                            picked.accent == accent,
                            role::accent(),
                            OnStyle::Tint,
                        );
                        if ui.add(chip).clicked() {
                            picked.accent = accent;
                        }
                    }
                });
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(
                        "Record, mute, solo and meter colors are the same in every theme.",
                    )
                    .size(12.0)
                    .color(palette::text_muted()),
                );
            });
        if picked != self.layout.appearance {
            self.set_appearance(ctx, picked);
        }
        if !open {
            self.layout.show_appearance = false;
        }
    }
}

/// One theme, drawn in its own colors whatever the current theme is.
fn theme_card(ui: &mut Ui, shown: Appearance, selected: bool) -> Response {
    let name = shown.theme.name();
    let (rect, response) = ui.allocate_exact_size(CARD, Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::RadioButton, ui.is_enabled(), selected, name)
    });
    if ui.is_rect_visible(rect) {
        let preview = Rect::from_min_size(rect.min, vec2(CARD.x, 92.0));
        paint_preview(ui, preview, shown);
        let hovered = response.hovered();
        let edge = if selected || response.has_focus() {
            Stroke::new(2.0, role::accent())
        } else if hovered {
            Stroke::new(1.0, palette::BORDER_STRONG)
        } else {
            Stroke::new(1.0, palette::BORDER)
        };
        // Outside the drawing, so a selected card does not cover its own panels.
        ui.painter().rect_stroke(
            preview,
            CornerRadius::same(radius::MD),
            edge,
            StrokeKind::Outside,
        );
        let ink = if selected || hovered {
            palette::text()
        } else {
            palette::text_muted()
        };
        ui.painter().text(
            pos2(rect.center().x, preview.bottom() + 15.0),
            egui::Align2::CENTER_CENTER,
            name,
            theme::typography::body_medium(),
            ink,
        );
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// The app in miniature: transport, two track headers, their clips, a meter.
fn paint_preview(ui: &Ui, rect: Rect, shown: Appearance) {
    let colors = shown.theme.colors();
    let surfaces = &colors.surfaces;
    let accent = shown.accent().colors();
    let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    let at =
        |x: f32, y: f32, w: f32, h: f32| Rect::from_min_size(rect.min + vec2(x, y), vec2(w, h));
    let block = |area: Rect, corners: u8, fill: Color32| {
        painter.rect_filled(area, CornerRadius::same(corners), fill);
    };
    block(rect, radius::MD, surfaces.bg1);

    // Transport: a button, the readout well, the accent-colored button.
    block(at(8.0, 7.0, 16.0, 9.0), 3, surfaces.bg3);
    block(at(28.0, 7.0, 9.0, 9.0), 3, role::RECORD);
    block(at(46.0, 6.0, 40.0, 11.0), 3, surfaces.bg0);
    block(at(51.0, 10.0, 22.0, 3.0), 1, surfaces.text);
    block(at(100.0, 7.0, 24.0, 9.0), 3, accent.accent);
    block(at(105.0, 10.5, 14.0, 2.0), 1, accent.on_primary);

    // Two tracks, the first selected.
    let lanes = at(44.0, 23.0, CARD.x - 44.0, 46.0);
    painter.rect_filled(lanes, 0.0, colors.grid.lane);
    for x in [73.0, 102.0] {
        painter.vline(
            rect.left() + x,
            lanes.y_range(),
            Stroke::new(1.0, colors.grid.minor_line),
        );
    }
    let tracks = [
        (surfaces.selected_row, theme::track::SKY, 50.0, 44.0),
        (surfaces.card, theme::track::EMERALD, 68.0, 52.0),
    ];
    for (row, (header, color, x, w)) in tracks.into_iter().enumerate() {
        let y = 23.0 + 23.0 * row as f32;
        painter.rect_filled(at(0.0, y, 44.0, 22.0), 0.0, header);
        block(at(5.0, y + 4.0, 3.0, 14.0), 1, color);
        block(at(12.0, y + 6.0, 20.0, 3.0), 1, surfaces.text);
        block(at(12.0, y + 13.0, 14.0, 2.0), 1, surfaces.text_faint);
        block(
            at(x, y + 3.0, w, 16.0),
            3,
            theme::mix(colors.grid.lane, color, 0.55),
        );
    }

    // The panel below: a selected segment, plain text and a meter.
    block(at(8.0, 76.0, 46.0, 9.0), 3, surfaces.bg0);
    block(at(9.0, 77.0, 22.0, 7.0), 2, accent.primary_container);
    block(at(14.0, 79.5, 12.0, 2.0), 1, accent.on_primary_container);
    block(at(35.0, 79.5, 13.0, 2.0), 1, surfaces.text_muted);
    block(at(76.0, 78.5, 48.0, 4.0), 2, surfaces.bg0);
    block(at(76.0, 78.5, 30.0, 4.0), 2, theme::meter::LOW);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_opens_from_its_command_and_a_pick_reaches_the_settings() {
        let mut app = DawApp::new();
        let ctx = egui::Context::default();
        app.run_command(crate::CommandId::Appearance, &ctx, 0.0);
        assert!(app.layout.show_appearance);
        assert_eq!(app.current_settings().appearance, Appearance::default());

        let pick = Appearance {
            theme: Theme::Pine,
            accent: Some(Accent::Rose),
        };
        app.set_appearance(&ctx, pick);
        assert_eq!(app.current_settings().appearance, pick);
        assert_eq!(role::accent(), Accent::Rose.colors().accent);

        // Back to the default for tests that share this thread.
        app.set_appearance(&ctx, Appearance::default());
        app.run_command(crate::CommandId::Appearance, &ctx, 0.0);
        assert!(!app.layout.show_appearance);
    }
}
