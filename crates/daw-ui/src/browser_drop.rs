//! Dropping browser items on tracks: plug-ins and track templates dragged
//! from the browser land on an arrangement track header, a mixer strip, or
//! the "+ Add Track" row. The Devices chain has its own drop zone
//! ([`DawApp::accept_plugin_drop`]); this covers everywhere else a track is.

use std::path::PathBuf;

use eframe::egui;

use crate::DawApp;
use crate::sample_browser::PluginDragPayload;
use crate::theme;

/// A track template dragged from the browser's Templates tab.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TemplateDragPayload {
    pub(crate) name: String,
    pub(crate) path: PathBuf,
}

/// Where a dragged item would land.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DropTarget {
    Track(u64),
    Master,
    /// The "+ Add Track" row.
    NewTrack,
}

/// What is being dragged.
enum Dragged {
    Plugin(std::sync::Arc<PluginDragPayload>),
    Template(std::sync::Arc<TemplateDragPayload>),
}

impl DawApp {
    /// Every place a browser item can be dropped this frame, first match wins.
    fn browser_drop_targets(&self) -> Vec<(DropTarget, egui::Rect)> {
        let headers = self
            .timeline
            .header_drop_rects
            .iter()
            .map(|&(id, rect)| (DropTarget::Track(id), rect));
        let strips = self.mixer.strip_drop_rects.iter().map(|&(id, rect)| {
            let target = if id == daw_core::MASTER_BUS_ID {
                DropTarget::Master
            } else {
                DropTarget::Track(id)
            };
            (target, rect)
        });
        let add = self
            .timeline
            .add_track_drop_rect
            .map(|rect| (DropTarget::NewTrack, rect));
        headers
            .chain(strips)
            .chain(add)
            .filter(|(_, rect)| rect.is_positive())
            .collect()
    }

    /// What dropping `dragged` on `target` would do, or `None` if it can't land there.
    fn browser_drop_label(&self, dragged: &Dragged, target: DropTarget) -> Option<String> {
        let track = match target {
            DropTarget::Track(id) => Some(self.project.track(id)?),
            _ => None,
        };
        match dragged {
            Dragged::Plugin(payload) if payload.instrument => match (target, track) {
                (DropTarget::NewTrack, _) => Some(format!("New track with {}", payload.label())),
                (_, Some(track)) if track.accepts_clips() => {
                    Some(format!("Load {} on {}", payload.label(), track.name))
                }
                _ => None,
            },
            Dragged::Plugin(payload) => match (target, track) {
                (DropTarget::Master, _) => Some(format!("Add {} on Master", payload.label())),
                (_, Some(track))
                    if !track.is_frozen()
                        && !track.is_vca()
                        && track.clap_effects.len() < daw_core::MAX_TRACK_EFFECTS =>
                {
                    Some(format!("Add {} on {}", payload.label(), track.name))
                }
                _ => None,
            },
            Dragged::Template(template) => match (target, track) {
                (DropTarget::NewTrack, _) => Some(format!("New “{}” track", template.name)),
                (_, Some(track)) => Some(format!(
                    "New “{}” track below {}",
                    template.name, track.name
                )),
                _ => None,
            },
        }
    }

    /// Highlights the track under a dragged browser item and, on release,
    /// loads the plug-in there or adds the template's track. Returns whether
    /// the project changed outside [`DawApp::edit`] (template tracks), so the
    /// frame's edit commit can record it.
    pub(crate) fn accept_browser_drops(&mut self, ctx: &egui::Context, ui_time: f64) -> bool {
        let dragged = if let Some(payload) = egui::DragAndDrop::payload::<PluginDragPayload>(ctx) {
            Dragged::Plugin(payload)
        } else if let Some(payload) = egui::DragAndDrop::payload::<TemplateDragPayload>(ctx) {
            Dragged::Template(payload)
        } else {
            return false;
        };
        let Some(pos) = ctx.pointer_latest_pos() else {
            return false;
        };
        let Some((target, rect)) = self
            .browser_drop_targets()
            .into_iter()
            .find(|(_, rect)| rect.contains(pos))
        else {
            return false;
        };
        let Some(label) = self.browser_drop_label(&dragged, target) else {
            return false;
        };
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::unique("browser_drop_highlight"),
        ));
        painter.rect_stroke(
            rect.shrink(1.0),
            4.0,
            egui::Stroke::new(2.0, theme::role::accent()),
            egui::StrokeKind::Inside,
        );
        let galley = painter.layout_no_wrap(
            label.clone(),
            theme::typography::label(),
            theme::palette::text(),
        );
        let chip = egui::Rect::from_min_size(
            egui::pos2(rect.left() + 6.0, rect.bottom() - galley.size().y - 10.0),
            galley.size() + egui::vec2(10.0, 6.0),
        );
        painter.rect_filled(chip, 4.0, theme::palette::bg3());
        painter.galley(
            chip.min + egui::vec2(5.0, 3.0),
            galley,
            theme::palette::text(),
        );

        if !ctx.input(|i| i.pointer.any_released()) {
            return false;
        }
        match dragged {
            Dragged::Plugin(_) => {
                let Some(payload) = egui::DragAndDrop::take_payload::<PluginDragPayload>(ctx)
                else {
                    return false;
                };
                // Loading reveals Devices; a drop made in the Mixer stays
                // there, where the strip already shows the new insert.
                let tab = self.bottom_tab;
                match target {
                    DropTarget::NewTrack => {
                        self.add_browser_plugin_track(&payload, ui_time);
                    }
                    DropTarget::Master => {
                        self.selected_track_id = Some(daw_core::MASTER_BUS_ID);
                        self.load_browser_plugin(&payload, ui_time);
                    }
                    DropTarget::Track(id) => {
                        self.selected_track_id = Some(id);
                        self.selected_clip = None;
                        self.load_browser_plugin(&payload, ui_time);
                    }
                }
                if tab == crate::BottomTab::Mixer {
                    self.bottom_tab = tab;
                }
                false
            }
            Dragged::Template(_) => {
                let Some(payload) = egui::DragAndDrop::take_payload::<TemplateDragPayload>(ctx)
                else {
                    return false;
                };
                // The new track goes below the drop row, or at the end.
                self.selected_track_id = match target {
                    DropTarget::Track(id) => Some(id),
                    _ => self.project.tracks.last().map(|t| t.id),
                };
                self.add_track_from_template(&payload.path, ui_time)
            }
        }
    }

    /// The template name follows the pointer while it is dragged.
    pub(crate) fn draw_template_drag_preview(&self, ctx: &egui::Context) {
        let Some(payload) = egui::DragAndDrop::payload::<TemplateDragPayload>(ctx) else {
            return;
        };
        let Some(pos) = ctx.pointer_latest_pos() else {
            return;
        };
        egui::Area::new(egui::Id::unique("browser_template_drag_preview"))
            .order(egui::Order::Tooltip)
            .interactable(false)
            .fixed_pos(pos + egui::vec2(14.0, 10.0))
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.label(&payload.name);
                });
            });
    }
}
