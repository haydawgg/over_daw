//! Where your edits go and where a take would record, side by side.
//!
//! Step edits land on the selected track and clip; recording lands on the
//! armed track. When those differ ("Editing Drums 2" while "Recording to
//! Lead Synth"), both must be visible at a glance, in the Pattern Desk and
//! in the classic clip editor alike.

use eframe::egui;

use crate::theme::{self, role};
use crate::{DawApp, SelectedClip};

impl DawApp {
    /// `(track, detail)` for the selected track and clip, such as
    /// `("Drums 2", "Beat · bar 5")`. `None` with nothing selected.
    pub(crate) fn editing_target(&self) -> Option<(String, Option<String>)> {
        let track_id = self.selected_track_id?;
        let track = self.project.track(track_id)?;
        let detail = self.selected_clip.and_then(|clip| {
            let (name, start) = match clip {
                SelectedClip::Midi(id) => {
                    let c = self.project.clip(track_id, id)?;
                    (c.name.clone(), c.start_tick)
                }
                SelectedClip::Audio(id) => {
                    let c = self.project.audio_clip(track_id, id)?;
                    (c.name.clone(), c.start_tick)
                }
            };
            let bar = self.project.signature_map().position(start).bar;
            Some(if name.trim().is_empty() {
                format!("bar {bar}")
            } else {
                format!("{name} · bar {bar}")
            })
        });
        Some((track.name.clone(), detail))
    }

    /// The armed track(s) a take would record to, such as `"Lead Synth"` or
    /// `"Lead Synth +1"`. `None` when nothing is armed.
    pub(crate) fn recording_target(&self) -> Option<String> {
        let mut armed = self.project.tracks.iter().filter(|t| t.armed);
        let first = armed.next()?;
        let more = armed.count();
        Some(if more == 0 {
            first.name.clone()
        } else {
            format!("{} +{more}", first.name)
        })
    }

    /// Whether a take would land somewhere other than the selected track.
    fn targets_differ(&self) -> bool {
        self.project
            .tracks
            .iter()
            .any(|t| t.armed && Some(t.id) != self.selected_track_id)
    }

    /// "EDITING Drums 2 · Beat · bar 5" beside "ARMED Lead Synth" (muted)
    /// when those are different tracks; with one track doing both, there is
    /// nothing to tell apart and no chip. While a take runs, a filled red
    /// "RECORDING TO Lead Synth" always shows.
    pub(crate) fn draw_target_chips(&self, ui: &mut egui::Ui) {
        let differ = self.targets_differ();
        if !differ && !self.is_recording() {
            return;
        }
        if differ && let Some((track, detail)) = self.editing_target() {
            let text = match &detail {
                Some(detail) => format!("{track} · {detail}"),
                None => track,
            };
            target_chip(ui, "EDITING", &text, role::ACCENT, false);
        }
        if let Some(track) = self.recording_target() {
            // Red means a take is running everywhere else in the app, so an
            // armed-but-stopped track reads as a quiet "ARMED" chip and only
            // turns into the red "RECORDING TO" while the take records.
            if self.is_recording() {
                target_chip(ui, "RECORDING TO", &track, role::RECORD, true);
            } else {
                target_chip(ui, "ARMED", &track, theme::palette::TEXT_MUTED, false);
            }
        }
    }
}

/// A small pill: a caption and a name, outlined in `color` (filled when `solid`).
fn target_chip(ui: &mut egui::Ui, caption: &str, name: &str, color: egui::Color32, solid: bool) {
    let caption_font = theme::typography::micro();
    let name_font = theme::typography::label();
    let (caption_color, name_color) = if solid {
        (role::ON_DANGER_CONTAINER, role::READOUT)
    } else {
        (color, theme::palette::TEXT)
    };
    let caption_galley =
        ui.painter()
            .layout_no_wrap(caption.to_owned(), caption_font, caption_color);
    let max_name = (ui.available_width() - caption_galley.size().x - 24.0).clamp(40.0, 260.0);
    let name_galley = ui
        .painter()
        .layout(name.to_owned(), name_font, name_color, f32::INFINITY);
    let name_w = name_galley.size().x.min(max_name);
    let size = egui::vec2(
        caption_galley.size().x + name_w + 22.0,
        name_galley.size().y.max(caption_galley.size().y) + 6.0,
    );
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::hover());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::Role::Label, true, format!("{caption} {name}"))
    });
    response.on_hover_text(match caption {
        "EDITING" => "Step and note edits go to this track and clip",
        "ARMED" => "Press Record to record a take on this armed track",
        _ => "A take is recording to this track",
    });
    let painter = ui.painter_at(rect);
    if solid {
        painter.rect_filled(rect, 4.0, color);
    } else {
        painter.rect_filled(rect, 4.0, color.gamma_multiply(0.12));
        painter.rect_stroke(
            rect.shrink(0.5),
            4.0,
            egui::Stroke::new(1.0, color.gamma_multiply(0.8)),
            egui::StrokeKind::Inside,
        );
    }
    let mut x = rect.left() + 7.0;
    painter.galley(
        egui::pos2(x, rect.center().y - caption_galley.size().y / 2.0),
        caption_galley.clone(),
        caption_color,
    );
    x += caption_galley.size().x + 7.0;
    let name_rect = egui::Rect::from_min_max(
        egui::pos2(x, rect.top()),
        egui::pos2(rect.right() - 6.0, rect.bottom()),
    );
    ui.painter_at(name_rect).galley(
        egui::pos2(x, rect.center().y - name_galley.size().y / 2.0),
        name_galley,
        name_color,
    );
}
