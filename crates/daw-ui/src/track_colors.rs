//! Track color palette, accent colors and the color swatch picker.

use super::*;

/// Track identity color from the track's stored palette slot (see [`theme::track`]).
pub(crate) const TRACK_PALETTE: [(egui::Color32, &str); daw_core::TRACK_COLOR_COUNT as usize] = [
    (theme::track::SKY, "Sky"),
    (theme::track::ROSE, "Rose"),
    (theme::track::EMERALD, "Emerald"),
    (theme::track::VIOLET, "Violet"),
    (theme::track::LIME, "Lime"),
    (theme::track::PERIWINKLE, "Periwinkle"),
    (theme::track::SAGE, "Sage"),
    (theme::track::STEEL, "Steel"),
];

pub(crate) fn track_accent_color(track: &daw_core::Track) -> egui::Color32 {
    TRACK_PALETTE[usize::from(track.color.unwrap_or(0)) % TRACK_PALETTE.len()].0
}

/// Per-clip accent: the clip's own color override, else its track's.
pub(crate) fn clip_accent_color(track: &daw_core::Track, clip_color: Option<u8>) -> egui::Color32 {
    clip_color.map_or_else(
        || track_accent_color(track),
        |slot| TRACK_PALETTE[usize::from(slot) % TRACK_PALETTE.len()].0,
    )
}

/// A row of track-colour swatches; returns the palette index that was clicked.
pub(crate) fn color_swatches(ui: &mut egui::Ui, current: Option<u8>) -> Option<u8> {
    let mut picked = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 5.0;
        for (index, (color, name)) in TRACK_PALETTE.iter().enumerate() {
            let (rect, resp) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::click());
            let resp = resp.on_hover_text(*name);
            let chosen = usize::from(current.unwrap_or(u8::MAX)) == index;
            resp.widget_info(|| {
                egui::WidgetInfo::selected(egui::Role::RadioButton, true, chosen, *name)
            });
            let painter = ui.painter();
            painter.rect_filled(
                rect.shrink(if resp.hovered() { 0.0 } else { 1.5 }),
                4.0,
                *color,
            );
            if current == Some(index as u8) {
                painter.rect_stroke(
                    rect.expand(1.5),
                    5.0,
                    egui::Stroke::new(2.0, theme::palette::text()),
                    egui::StrokeKind::Outside,
                );
            }
            if resp.clicked() {
                picked = Some(index as u8);
            }
        }
    });
    picked
}
