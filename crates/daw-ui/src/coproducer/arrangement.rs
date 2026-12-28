//! Local arrangement review. Scanning never stages edits, starts a renderer,
//! or depends on a selection. At most one scan runs per window.
use super::*;
mod scan;

type Revision = (u64, u64);

#[derive(Default)]
pub(super) struct View {
    pending: Option<mpsc::Receiver<(Revision, scan::Report)>>,
    ready: Option<(Revision, scan::Report)>,
    hidden: Vec<u64>,
    request: Option<(Revision, usize)>,
    error: Option<String>,
}

impl View {
    fn update(&mut self, ctx: &egui::Context, project: &Project, revision: Revision) {
        if self.ready.as_ref().is_some_and(|(key, _)| *key == revision) {
            return;
        }
        self.ready = None;
        self.hidden.clear();
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok((key, report)) if key == revision => {
                    self.pending = None;
                    self.ready = Some((key, report));
                    self.error = None;
                    return;
                }
                Err(mpsc::TryRecvError::Empty) => return,
                _ => self.pending = None,
            }
        }
        let (tx, rx) = mpsc::channel();
        let snapshot = project.clone();
        let wake = ctx.clone();
        match std::thread::Builder::new()
            .name("coproducer-repeats".into())
            .spawn(move || {
                let report = scan::scan(&snapshot);
                if tx.send((revision, report)).is_ok() {
                    wake.request_repaint();
                }
            }) {
            Ok(_) => self.pending = Some(rx),
            Err(e) => self.error = Some(e.to_string()),
        }
    }

    pub(super) fn draw(
        &mut self,
        ui: &mut egui::Ui,
        project: &Project,
        revision: Revision,
        blocked: Option<&str>,
    ) {
        self.update(ui.ctx(), project, revision);
        ui.label(theme::heading("Repeated phrases"));
        ui.small("Exact MIDI matches within each track · 1–8 bars");
        ui.add_space(8.);
        if let Some(reason) = &self.error {
            ui.colored_label(theme::role::DANGER, reason);
        }
        let Some((_, report)) = &mut self.ready else {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Checking the arrangement…");
            });
            return;
        };
        if report.limited {
            ui.label("Some dense tracks exceeded the scan limit.");
        }
        if report.rows.is_empty() {
            ui.label("No matching phrases found in eligible bars.");
        } else if let Some(reason) = blocked {
            ui.label(reason);
        }
        for (i, row) in report.rows.iter_mut().enumerate() {
            if self.hidden.contains(&row.track) {
                continue;
            }
            ui.push_id((revision, row.track), |ui| {
                egui::Frame::new()
                    .fill(theme::palette::CARD)
                    .corner_radius(9)
                    .inner_margin(12)
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.label(theme::micro_heading(format!(
                            "{} appearances",
                            row.returns.len() + 1
                        )));
                        ui.label(
                            egui::RichText::new(&row.name)
                                .size(18.)
                                .strong()
                                .color(row.color),
                        );
                        ui.add_space(5.);
                        ui.label(format!("First · {}", row.source));
                        ui.add_space(6.);
                        ui.label(theme::micro_heading("Vary this repeat"));
                        let mut selected = row.selected;
                        egui::ComboBox::from_id_salt("return")
                            .width(ui.available_width())
                            .selected_text(&row.returns[selected].label)
                            .show_ui(ui, |ui| {
                                let height = ui.spacing().interact_size.y;
                                egui::ScrollArea::vertical().show_rows(
                                    ui,
                                    height,
                                    row.returns.len(),
                                    |ui, indices| {
                                        for index in indices {
                                            ui.selectable_value(
                                                &mut selected,
                                                index,
                                                &row.returns[index].label,
                                            );
                                        }
                                    },
                                );
                            });
                        if selected != row.selected {
                            row.select(selected, &report.snapshot.signature_map());
                        }
                        for (letter, batch) in ["A", "B"].into_iter().zip(&row.batches) {
                            ui.add_space(8.);
                            let title = batch["label"].as_str().unwrap();
                            ui.label(
                                theme::heading(format!("{letter} · {title}"))
                                    .color(theme::role::ACCENT),
                            );
                            ui.label(batch["description"].as_str().unwrap());
                        }
                        ui.add_space(10.);
                        ui.horizontal_wrapped(|ui| {
                            let preview = theme::Button::primary("Try variation").tooltip(
                                "Compare with Original at matched volume and verify the other bars",
                            );
                            if ui.add_enabled(blocked.is_none(), preview).clicked() {
                                self.request = Some((revision, i));
                            }
                            if ui
                                .add(theme::Button::new("Dismiss").kind(theme::Kind::Ghost))
                                .clicked()
                            {
                                self.hidden.push(row.track);
                            }
                        });
                    });
            });
            ui.add_space(8.);
        }
        if !self.hidden.is_empty() && ui.button("Restore dismissed phrases").clicked() {
            self.hidden.clear();
        }
        ui.weak("One match per track. Scans complete bars of plain MIDI. Loops, patterns, takes and overlapping clips are skipped.");
    }
}

impl DawApp {
    pub(super) fn preview_requested_variations(&mut self, ctx: &egui::Context) {
        if let Some((revision, i)) = self.coproducer.arrangement.request.take() {
            self.coproducer.arrangement.error = self
                .try_variations(ctx, revision, i, audition::offline)
                .err();
        }
    }

    fn try_variations(
        &mut self,
        ctx: &egui::Context,
        revision: Revision,
        index: usize,
        render: audition::Renderer,
    ) -> Result<(), String> {
        self.idea_guard()?;
        let stale = "Song changed. Choose a fresh variation.";
        if revision != (self.doc.generation, self.edits.history().revision()) {
            return Err(stale.into());
        }
        let (_, report) = self
            .coproducer
            .arrangement
            .ready
            .as_ref()
            .filter(|(key, _)| *key == revision)
            .ok_or(stale)?;
        if daw_core::edit::undoable_change(&report.snapshot, &self.project) {
            self.coproducer.arrangement.ready = None;
            return Err(stale.into());
        }
        let row = report.rows.get(index).ok_or(stale)?;
        let target = &row.returns[row.selected];
        let range = (target.start, row.bars);
        let label = format!("{} · {} repeats {}", row.name, target.label, row.source);
        let batches = row.batches.clone();
        self.compare_local(
            ctx,
            render,
            endings::Kind::Variation,
            label,
            range,
            batches.iter(),
        )?;
        self.coproducer.panel_open = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
