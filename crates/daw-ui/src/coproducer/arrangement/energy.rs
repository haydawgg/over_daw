use super::*;
use scan::energy::Flow;

fn graph(ui: &mut egui::Ui, flow: &mut Flow) {
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), 112.),
        egui::Sense::click_and_drag(),
    );
    let plot = rect.shrink(8.);
    let count = flow.points.len();
    let index =
        |x: f32| (((x - plot.left()) / plot.width() * count as f32) as usize).min(count - 1);
    if let Some(pos) = response.interact_pointer_pos() {
        flow.selected = index(pos.x);
    }
    let painter = ui.painter();
    painter.rect_filled(rect, 8., theme::palette::card());
    for i in 0..4 {
        let y = plot.bottom() - i as f32 * plot.height() / 4.;
        painter.hline(plot.x_range(), y, (1., ui.visuals().faint_bg_color));
    }
    let peak = flow.points.iter().map(|p| p.score).fold(1., f64::max);
    // Keep the highest activity in each column when bars are sub-pixel.
    let group = count.div_ceil((plot.width() / 3.).max(1.) as usize);
    let step = plot.width() / count as f32;
    for (i, chunk) in flow.points.chunks(group).enumerate() {
        let start = i * group;
        let left = plot.left() + start as f32 * step;
        let width = chunk.len() as f32 * step;
        let selected = (start..start + chunk.len()).contains(&flow.selected);
        let drop = chunk.iter().any(|p| p.change.is_some_and(|v| v <= -0.20));
        let color = if selected {
            theme::palette::FIELD_ACCENT
        } else if drop {
            theme::role::SOLO
        } else {
            theme::role::accent()
        };
        let height =
            plot.height() * (chunk.iter().map(|p| p.score).fold(0., f64::max) / peak) as f32;
        let pad = (width * 0.10).min(4.);
        let bar = egui::Rect::from_min_max(
            egui::pos2(left + pad, plot.bottom() - height.max(2.)),
            egui::pos2(left + width - pad, plot.bottom()),
        );
        painter.rect_filled(bar, 2., color);
        if selected && drop {
            painter.hline(bar.x_range(), bar.top(), (3., theme::role::SOLO));
        }
        if start > 0 && chunk.last().unwrap().section != flow.points[start - 1].section {
            painter.vline(left, plot.y_range(), (1., ui.visuals().weak_text_color()));
        }
    }
    if let Some(pos) = response.hover_pos() {
        let i = index(pos.x);
        let p = &flow.points[i];
        response.on_hover_text(format!(
            "Bar {} · {} tracks · {} note starts",
            i + 1,
            p.layers,
            p.attacks
        ));
    }
}

pub(super) fn panel(
    ui: &mut egui::Ui,
    flow: &mut Flow,
    project: &Project,
    blocked: Option<&str>,
) -> bool {
    ui.label(theme::heading("Energy flow"));
    if flow.incomplete {
        ui.weak("Too many events to estimate activity reliably.");
        return false;
    }
    if flow.truncated {
        ui.label("Showing the first 4,096 bars.");
    }
    if flow.points.is_empty() || flow.points.iter().all(|p| p.layers == 0) {
        ui.weak("No active layers found. Check clips, mutes and solo settings.");
        return false;
    }

    ui.small("Estimated activity by bar · click or drag to inspect");
    ui.add_space(5.);
    graph(ui, flow);
    ui.horizontal_wrapped(|ui| {
        ui.colored_label(theme::palette::FIELD_ACCENT, "● Selected");
        ui.colored_label(theme::role::SOLO, "● Drop of 20% or more");
    });
    ui.add_space(6.);
    ui.horizontal(|ui| {
        let last = flow.points.len() - 1;
        if ui
            .add_enabled(
                flow.selected > 0,
                theme::Button::icon(theme::Icon::ChevronLeft).tooltip("Previous bar"),
            )
            .clicked()
        {
            flow.selected -= 1;
        }
        if ui
            .add_enabled(
                flow.selected < last,
                theme::Button::icon(theme::Icon::ChevronRight).tooltip("Next bar"),
            )
            .clicked()
        {
            flow.selected += 1;
        }
        let p = &flow.points[flow.selected];
        let mut label = format!("Bar {}", flow.selected + 1);
        if p.section > 0 {
            label.push_str(" · ");
            label.push_str(&project.markers[p.section - 1].name);
        }
        ui.add(egui::Label::new(theme::heading(label)).truncate());
    });
    let i = flow.selected;
    let mut compare = false;
    egui::Frame::new()
        .fill(theme::palette::card())
        .corner_radius(crate::theme::radius::MD)
        .inner_margin(12)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            let p = &flow.points[i];
            let summary = if p.layers == 0 {
                "No active layers".to_string()
            } else if p.steady >= 4 {
                format!("Steady for {} bars", p.steady)
            } else if let Some(change) = p.change {
                format!("Activity {:+.0}% from bar {}", change * 100., i)
            } else if i > 0 {
                "Activity resumes".to_string()
            } else {
                "Opening bar".to_string()
            };
            ui.label(theme::heading(summary));
            if i > 0 {
                let prev = &flow.points[i - 1];
                ui.label(format!(
                    "{} → {} tracks · {} → {} note starts",
                    prev.layers, p.layers, prev.attacks, p.attacks
                ));
            } else {
                ui.label(format!("{} tracks · {} note starts", p.layers, p.attacks));
            }
            let batches = flow.selected_choices(project);
            if batches.is_empty() {
                ui.weak(
                    "No safe lift here. Keep the space or try a bar with an editable MIDI phrase.",
                );
                return;
            }
            choices(ui, batches.iter());
            ui.add_space(10.);
            if let Some(reason) = blocked {
                ui.label(reason);
            }
            compare = ui
                .add_enabled(blocked.is_none(), theme::Button::primary("Compare lifts"))
                .clicked();
        });
    ui.add_space(6.);
    ui.weak("Based on active tracks, note rate and velocity. Audio counts by clip placement only. This graph doesn’t measure loudness.");
    compare
}
