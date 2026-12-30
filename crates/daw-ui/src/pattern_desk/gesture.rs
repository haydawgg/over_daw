//! A pointer stroke holds only its origin. Preview and drop resolve against
//! the same document revision and never write to the operating system clipboard.
use super::{placement::Placement, *};
use crate::clipboard::ClipRef;

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum Tool {
    #[default]
    Select,
    Paint,
    Erase,
}

#[derive(Clone, Copy)]
pub(super) enum Stroke {
    Copy(ClipRef),
    Paint(ClipRef, u64),
    Erase(u64, u64),
}

#[derive(Clone, Copy)]
pub(super) struct Gesture {
    stroke: Stroke,
    revision: u64,
}

pub(super) enum Batch {
    Place(Placement),
    Erase(Vec<ClipRef>),
}

impl Batch {
    fn range(&self, project: &Project) -> (u64, u64) {
        match self {
            Self::Place(p) => (p.start, p.end),
            Self::Erase(group) => clipboard::group_span(project, group).unwrap(),
        }
    }
}

pub(super) struct Cell {
    pub row: u64,
    pub bar: u64,
    pub rect: egui::Rect,
}

impl DawApp {
    pub(super) fn plan_stroke(
        &self,
        stroke: Stroke,
        row: u64,
        bar: u64,
    ) -> Result<Batch, &'static str> {
        if let Some(reason) = self.desk_edit_lock() {
            return Err(reason);
        }
        match stroke {
            Stroke::Copy(src) | Stroke::Paint(src, _) if src.0 != row => {
                Err("Stay on the source channel.")
            }
            Stroke::Copy(src) => self.placement(src, bar, bar).map(Batch::Place),
            Stroke::Paint(src, origin) => self
                .placement(src, origin.min(bar), origin.max(bar))
                .map(Batch::Place),
            Stroke::Erase(track, origin) => {
                if track != row {
                    return Err("Erase one channel at a time.");
                }
                let track = self
                    .project
                    .track(row)
                    .filter(|t| t.accepts_clips())
                    .ok_or("Choose an unfrozen instrument channel.")?;
                let meter = self.project.signature_map();
                let start = meter.bar_tick(origin.min(bar));
                let end = meter.bar_tick(origin.max(bar).saturating_add(1));
                let mut group = Vec::new();
                for clip in playlist::blocks(track).filter(|c| c.start < end && start < c.end) {
                    let SelectedClip::Midi(_) = clip.sel else {
                        return Err("Audio clips must be edited in the timeline.");
                    };
                    if group.len() >= clipboard::MAX_NEW_CLIPS as usize {
                        return Err("Limit: 1,024 clips per edit.");
                    }
                    group.push((row, clip.sel));
                }
                if group.is_empty() {
                    return Err("No patterns to erase.");
                }
                Ok(Batch::Erase(group))
            }
        }
    }

    pub(super) fn commit_batch(&mut self, batch: Batch) -> Result<String, &'static str> {
        match batch {
            Batch::Place(p) => {
                self.commit_placement(p, false)?;
                Ok(format!(
                    "Placed {} independent {}",
                    p.count,
                    if p.count == 1 { "copy" } else { "copies" }
                ))
            }
            Batch::Erase(group) => {
                self.edit(edit::Sync::SEQUENCE, |app| {
                    clipboard::delete_clips(&mut app.project, &group, false);
                    app.timeline.selection.retain(|item| !group.contains(item));
                    if app.desk_source().is_ok_and(|sel| group.contains(&sel)) {
                        app.desk_select(group[0].0, None);
                    }
                });
                if self.edits.last_edit_rejected() {
                    return Err("Could not erase these clips.");
                }
                Ok(format!("Erased {} clips", group.len()))
            }
        }
    }

    pub(super) fn begin_stroke(&mut self, stroke: Stroke) {
        self.desk.gesture = Some(Gesture {
            stroke,
            revision: self.edits.history().revision(),
        });
    }

    pub(super) fn draw_stroke(&mut self, ui: &mut Ui, cells: &[Cell], time: f64) {
        let Some(gesture) = self.desk.gesture.take() else {
            return;
        };
        let (cancel, down, release, pointer) = ui.input(|i| {
            (
                i.key_pressed(egui::Key::Escape) || !i.focused,
                i.pointer.primary_down(),
                i.pointer.primary_released(),
                i.pointer.interact_pos(),
            )
        });
        if cancel
            || self.edits.history().revision() != gesture.revision
            || self.desk_edit_lock().is_some()
            || ui.ctx().any_popup_open()
            || !self.on_desk_board()
            || self.desk.board != Some(Board::Playlist)
        {
            return;
        }
        if down && !release {
            self.desk.gesture = Some(gesture);
        }
        let Some(target) = cells
            .iter()
            .find(|c| pointer.is_some_and(|pos| c.rect.contains(pos)))
        else {
            return;
        };
        let plan = self.plan_stroke(gesture.stroke, target.row, target.bar);
        if release {
            match plan.and_then(|batch| self.commit_batch(batch)) {
                Ok(message) => self.set_undoable_status(message, time),
                Err(reason) => self.set_status(reason, true, time),
            }
            return;
        }
        let meter = self.project.signature_map();
        let (first, last, color, message) = match &plan {
            Ok(batch) => {
                let (start, end) = batch.range(&self.project);
                let first = meter.bar_index(start);
                let last = meter.bar_index(end - 1);
                let (color, action) = match batch {
                    Batch::Place(p) => (mint(), format!("Copy ×{}", p.count)),
                    Batch::Erase(group) => (CORAL, format!("Erase {} whole clips", group.len())),
                };
                (
                    first,
                    last,
                    color,
                    format!("{action} · bars {}–{} · Esc cancels", first + 1, last + 1),
                )
            }
            Err(reason) => (
                target.bar,
                target.bar,
                CORAL,
                format!("Bar {} · {reason}", target.bar + 1),
            ),
        };
        for cell in cells
            .iter()
            .filter(|c| c.row == target.row && (first..=last).contains(&c.bar))
        {
            ui.painter()
                .rect_filled(cell.rect, 3., color.gamma_multiply(0.35));
            ui.painter().rect_stroke(
                cell.rect,
                3.,
                egui::Stroke::new(2., color),
                egui::StrokeKind::Inside,
            );
        }
        ui.colored_label(color, message);
    }
}
