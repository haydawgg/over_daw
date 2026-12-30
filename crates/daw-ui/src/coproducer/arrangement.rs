//! Local arrangement review. Scanning never stages edits, starts a renderer,
//! or depends on a selection. At most one scan runs per window.
use super::*;
use crate::theme::PickerExt as _;
mod energy;
mod scan;

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) enum Tab {
    #[default]
    Repeats,
    Transitions,
    Energy,
}

type Revision = (u64, u64);

enum Request {
    Variation(usize),
    Transition(usize),
    Energy(usize),
}

#[derive(Default)]
pub(super) struct View {
    pending: Option<mpsc::Receiver<(Revision, scan::Report)>>,
    ready: Option<(Revision, scan::Report)>,
    hidden: Vec<u64>,
    request: Option<(Revision, Request)>,
    pub(super) tab: Tab,
    boundary: usize,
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
                    self.boundary = report
                        .transitions
                        .iter()
                        .rposition(|t| t.choices.iter().any(Option::is_some))
                        .unwrap_or(0);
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
            .name("coproducer-arrangement".into())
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
        theme::tabs(
            ui,
            "arrangement_ideas",
            &mut self.tab,
            &[
                (Tab::Repeats, "Repeats"),
                (Tab::Transitions, "Transitions"),
                (Tab::Energy, "Energy"),
            ],
            &[],
            theme::Size::Small,
        );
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
            ui.label("Partial results. This arrangement exceeded the scan limit.");
        }
        if self.tab == Tab::Energy {
            if energy::panel(ui, &mut report.energy, &report.snapshot, blocked) {
                self.request = Some((revision, Request::Energy(report.energy.selected)));
            }
            return;
        }
        if self.tab == Tab::Transitions {
            if transition_panel(ui, &report.transitions, &mut self.boundary, blocked) {
                self.request = Some((revision, Request::Transition(self.boundary)));
            }
            return;
        }
        ui.label(theme::heading("Repeated phrases"));
        ui.small("Exact MIDI matches within each track · 1–8 bars");
        ui.add_space(8.);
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
                    .fill(theme::palette::card())
                    .corner_radius(crate::theme::radius::MD)
                    .inner_margin(12)
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.label(theme::micro_heading(format!(
                            "{} appearances",
                            row.returns.len() + 1
                        )));
                        ui.label(
                            egui::RichText::new(&row.name)
                                .size(20.)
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
                            .show_picker(ui, |ui| {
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
                        choices(ui, row.batches.iter());
                        ui.add_space(10.);
                        ui.horizontal_wrapped(|ui| {
                            let preview = theme::Button::primary("Try variation").tooltip(
                                "Compare with Original at matched volume and verify the other bars",
                            );
                            if ui.add_enabled(blocked.is_none(), preview).clicked() {
                                self.request = Some((revision, Request::Variation(i)));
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

fn choices<'a>(ui: &mut egui::Ui, batches: impl Iterator<Item = &'a Value>) {
    for (letter, batch) in ["A", "B", "C"].into_iter().zip(batches) {
        ui.add_space(8.);
        let title = batch["label"].as_str().unwrap();
        ui.label(theme::heading(format!("{letter} · {title}")).color(theme::role::accent()));
        ui.label(batch["description"].as_str().unwrap());
    }
}

fn transition_panel(
    ui: &mut egui::Ui,
    boundaries: &[scan::Transition],
    selected: &mut usize,
    blocked: Option<&str>,
) -> bool {
    ui.label(theme::heading("Section transitions"));
    if boundaries.is_empty() {
        ui.weak("Place a section marker at the start of a bar with music before and after it.");
        return false;
    }
    ui.add_space(6.);
    let label = |i: usize| format!("{} · Bar {}", boundaries[i].name, boundaries[i].bar + 2);
    ui.scope(|ui| {
        theme::recess_pickers(ui);
        egui::ComboBox::from_id_salt("section-transition")
            .icon(theme::combo_icon)
            .width(ui.available_width())
            .truncate()
            .show_index(ui, selected, boundaries.len(), label);
    });
    let boundary = &boundaries[*selected];
    ui.add_space(8.);
    let mut compare = false;
    egui::Frame::new()
        .fill(theme::palette::card())
        .corner_radius(crate::theme::radius::MD)
        .inner_margin(12)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(theme::micro_heading(format!(
                "Preview bars {}–{}",boundary.bar+1,boundary.bar+2
            )));
            if boundary.choices.iter().all(Option::is_none) {
                ui.weak("No safe change found here. Try another section or a plain MIDI clip that covers the outgoing bar.");
                return;
            }
            ui.label(format!(
                "Only bar {} changes. Listen through the first bar of the next section.",boundary.bar+1
            ));
            choices(ui, boundary.choices.iter().flatten());
            ui.add_space(12.);
            if let Some(reason)=blocked {
                ui.label(reason);
            }
            let button = theme::Button::primary("Compare transitions");
            compare=ui.add_enabled(blocked.is_none(),button).clicked();
        });
    ui.add_space(6.);
    ui.weak("Compare each option with Original. OverDAW checks the rest of the song before you can apply one.");
    compare
}

impl DawApp {
    pub(super) fn preview_requested_arrangement(&mut self, ctx: &egui::Context) {
        if let Some((revision, i)) = self.coproducer.arrangement.request.take() {
            self.coproducer.arrangement.error = self
                .try_arrangement(ctx, revision, i, audition::offline)
                .err();
        }
    }

    fn try_arrangement(
        &mut self,
        ctx: &egui::Context,
        revision: Revision,
        request: Request,
        render: audition::Renderer,
    ) -> Result<(), String> {
        self.idea_guard()?;
        let stale = "Song changed. Choose a fresh arrangement idea.";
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
        let (kind, label, range, batches) = match request {
            Request::Variation(index) => {
                let row = report.rows.get(index).ok_or(stale)?;
                let target = &row.returns[row.selected];
                (
                    endings::Kind::Variation,
                    format!("{} · {} repeats {}", row.name, target.label, row.source),
                    (target.start, row.bars),
                    row.batches.clone(),
                )
            }
            Request::Energy(index) => {
                let flow = &report.energy;
                let p = flow
                    .points
                    .get(index)
                    .filter(|_| !flow.incomplete)
                    .ok_or(stale)?;
                (
                    endings::Kind::Energy,
                    format!("Energy · bar {}", index + 1),
                    (p.tick, if index + 1 < flow.points.len() { 2 } else { 1 }),
                    p.choices(&report.snapshot),
                )
            }
            Request::Transition(index) => {
                let t = report.transitions.get(index).ok_or(stale)?;
                (
                    endings::Kind::Transition,
                    format!("{} · bars {}–{}", t.name, t.bar + 1, t.bar + 2),
                    (t.start, 2),
                    t.choices.iter().flatten().cloned().collect(),
                )
            }
        };
        self.compare_local(ctx, render, kind, label, range, batches.iter())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
