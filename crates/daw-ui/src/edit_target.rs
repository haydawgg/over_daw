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
    /// Return the track and (when present) the clip position and name.
    pub(crate) fn editing_target(&self) -> Option<(String, Option<(u32, String)>)> {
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
            Some((bar, name))
        });
        Some((track.name.clone(), detail))
    }

    pub(crate) fn take_destination(&self, track: &daw_core::Track) -> bool {
        self.recording.session.as_ref().map_or_else(
            || track.armed && track.accepts_clips(),
            |session| session.includes(track.id),
        )
    }

    fn destination_names(&self) -> impl Iterator<Item = &str> {
        self.project
            .tracks
            .iter()
            .filter(|t| self.take_destination(t))
            .map(|t| t.name.as_str())
    }

    pub(crate) fn recording_target(&self) -> Option<String> {
        let mut names = self.destination_names();
        let first = names.next()?;
        let more = names.count();
        Some(if more == 0 {
            first.to_owned()
        } else {
            format!("{first} +{more}")
        })
    }

    /// `reserve` is room the row has to keep free after the chips. The loop chip gives
    /// way to it, since the transport above shows the loop too.
    pub(crate) fn draw_target_chips(&self, ui: &mut egui::Ui, reserve: f32) {
        if let Some((track, detail)) = self.editing_target() {
            let text = match detail {
                Some((bar, clip)) => {
                    if clip.is_empty() {
                        format!("bar {bar} · {track}")
                    } else {
                        format!("bar {bar} · {track} · {clip}")
                    }
                }
                None => track,
            };
            target_chip(ui, "EDITING", &text, role::accent(), false, None);
        }
        if let Some(track) = self.recording_target() {
            let active = self.is_recording();
            let (caption, color) = if active {
                ("RECORDING TO", role::RECORD)
            } else {
                ("ARMED", theme::palette::text_muted())
            };
            let names = self.destination_names().collect::<Vec<_>>();
            target_chip(
                ui,
                caption,
                &track,
                color,
                active,
                (names.len() > 1).then_some(&names),
            );
        } else {
            target_chip(
                ui,
                "REC",
                "Nothing armed",
                theme::palette::text_muted(),
                false,
                None,
            );
        }
        let region = &self.project.transport.loop_region;
        let room = reserve == 0. || ui.available_size_before_wrap().x >= reserve + 120.;
        if region.enabled && region.is_valid() && room {
            let meter = self.project.signature_map();
            let first = meter.bar_index(region.start_tick);
            let end = meter.bar_index(region.end_tick);
            let range = if meter.bar_tick(first) == region.start_tick
                && meter.bar_tick(end) == region.end_tick
            {
                if first + 1 == end {
                    format!("bar {end}")
                } else {
                    format!("bars {}–{end}", first + 1)
                }
            } else {
                format!(
                    "{}–{}",
                    meter.position(region.start_tick),
                    meter.position(region.end_tick)
                )
            };
            target_chip(ui, "LOOP", &range, role::accent(), false, None);
        }
    }
}

/// A caption and a name on a quiet fill: it tells, it is not pressed. Solid `color`
/// while recording.
fn target_chip(
    ui: &mut egui::Ui,
    caption: &str,
    name: &str,
    color: egui::Color32,
    solid: bool,
    destinations: Option<&[&str]>,
) {
    let caption_font = theme::typography::micro();
    let name_font = theme::typography::label();
    let (caption_color, name_color) = if solid {
        (role::ON_DANGER_CONTAINER, role::readout())
    } else {
        (color, theme::palette::text())
    };
    let caption_galley =
        ui.painter()
            .layout_no_wrap(caption.to_owned(), caption_font, caption_color);
    let max_name = (ui.max_rect().width() * 0.16).clamp(90., 230.);
    let mut job = egui::text::LayoutJob::single_section(
        name.to_owned(),
        egui::TextFormat::simple(name_font, name_color),
    );
    job.wrap = egui::text::TextWrapping::truncate_at_width(max_name);
    let name_galley = ui.painter().layout_job(job);
    let name_w = name_galley.size().x.min(max_name);
    let size = egui::vec2(
        caption_galley.size().x + name_w + 22.0,
        name_galley.size().y.max(caption_galley.size().y) + 6.0,
    );
    let (rect, response) = ui.allocate_exact_size(
        size,
        if destinations.is_some() {
            egui::Sense::click()
        } else {
            egui::Sense::hover()
        },
    );
    let label = format!("{caption} {name}");
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            if destinations.is_some() {
                egui::Role::Button
            } else {
                egui::Role::Label
            },
            true,
            &label,
        )
    });
    if let Some(destinations) = destinations {
        egui::Popup::menu(&response).show(|ui| {
            for name in destinations {
                ui.label(*name);
            }
        });
        response.on_hover_text(destinations.join("\n"));
    } else {
        response.on_hover_text(label);
    }
    let painter = ui.painter_at(rect);
    if solid {
        painter.rect_filled(rect, 4.0, color);
    } else {
        painter.rect_filled(rect, 4.0, color.gamma_multiply(0.12));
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
