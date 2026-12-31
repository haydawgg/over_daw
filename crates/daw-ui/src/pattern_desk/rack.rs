use super::*;
use crate::step_editor::{
    ECHO, PICKED_ROW, lane_tint, number_ink, pad_base, paint_accent, paint_hit, paint_marks,
};
use crate::theme::PickerExt as _;
use daw_core::steps::{Hit, Pattern, TICKS};
use egui::{Rect, Sense, pos2, vec2};

#[derive(Clone, Copy)]
pub(super) struct Cell {
    pub lane: u8,
    pub step: u8,
    pub bank: u8,
    pub accent: bool,
}
/// A rack can contain megabytes of embedded audio. Parse it only when its immutable
/// state allocation changes. Weak ownership means changing projects releases old samples.
#[derive(Default)]
pub(super) struct PadNames {
    source: Option<std::sync::Weak<[u8]>>,
    names: [String; 16],
}
impl PadNames {
    fn get(&mut self, state: &Arc<[u8]>) -> &[String; 16] {
        let identity = Arc::downgrade(state);
        if !self
            .source
            .as_ref()
            .is_some_and(|old| old.ptr_eq(&identity))
        {
            self.names = daw_engine::sample_refs::pad_metas(state).map(|p| p.name);
            self.source = Some(identity);
        }
        &self.names
    }
}

/// Voice row and velocity lane heights for the space under the rack's header.
/// Sixteen voices fill a tall window; a short one scrolls at the smallest row.
pub(super) fn rack_heights(available: f32) -> (f32, f32) {
    const HEADER: f32 = 18.;
    const GAP: f32 = 3.;
    let lane = crate::step_editor::lane_height(available)
        .max(available * 0.15)
        .min(130.);
    let row = (available - lane - 6. - HEADER) / 16. - GAP;
    (row.floor().clamp(21., 44.), lane)
}

impl DawApp {
    pub(super) fn desk_hit(&mut self, tid: u64, cid: u64, cell: Cell) -> bool {
        if self.desk_edit_lock().is_some()
            || !self.project.track(tid).is_some_and(|t| t.accepts_clips())
        {
            return false;
        }
        let Some(p) = self
            .project
            .clip(tid, cid)
            .and_then(|c| c.pattern.as_deref())
        else {
            return false;
        };
        // Triplet and 32nd lanes are edited in the full step editor.
        if cell.lane >= 16
            || cell.step >= p.lane_loop(cell.lane)
            || cell.bank >= 4
            || p.grid(cell.lane) != daw_core::steps::StepGrid::Sixteenth
        {
            return false;
        }
        let mut draft = p.clone();
        let previous = p.hit(cell.bank, cell.lane, cell.step);
        let next = match (cell.accent, previous) {
            (true, h) => {
                let mut h = h.unwrap_or_default();
                h.accent = !h.accent;
                Some(h)
            }
            (false, Some(_)) => None,
            (false, None) => Some(Hit::default()),
        };
        draft.set(cell.bank, cell.lane, cell.step, next);
        let changed = self.edit(edit::Sync::SEQUENCE, |app| {
            app.project.update_pattern(tid, cid, draft)
        });
        changed && !self.edits.last_edit_rejected()
    }

    /// One frame of an Accent Press stroke. The frame edit system folds the
    /// whole drag into one Undo, like the step editor's lane.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn desk_press_velocity(
        &mut self,
        tid: u64,
        cid: u64,
        bank: u8,
        lane: u8,
        from: (u8, u8),
        to: (u8, u8),
        edits: &mut FrameEdits,
    ) -> bool {
        if self.recording.timing_locked()
            || !self.project.track(tid).is_some_and(|t| t.accepts_clips())
        {
            return false;
        }
        let Some(source) = self
            .project
            .clip(tid, cid)
            .and_then(|c| c.pattern.as_deref())
        else {
            return false;
        };
        let mut draft = source.clone();
        draft.press_velocity(bank, lane, from, to);
        if draft == *source || !self.project.update_pattern(tid, cid, draft) {
            return false;
        }
        edits.discrete = true;
        self.edits.queue_sync(edit::Sync::SEQUENCE);
        true
    }

    fn rotate_voice(&mut self, tid: u64, cid: u64, bank: u8, lane: u8, right: bool) {
        if self.desk_edit_lock().is_some()
            || !self.project.track(tid).is_some_and(|t| t.accepts_clips())
        {
            return;
        }
        let Some(p) = self
            .project
            .clip(tid, cid)
            .and_then(|c| c.pattern.as_deref())
        else {
            return;
        };
        if p.length < 2 || p.grid(lane) != daw_core::steps::StepGrid::Sixteenth {
            return;
        }
        let mut draft = p.clone();
        let steps = p.lane_loop(lane);
        let by = if right { 1 } else { steps - 1 };
        for step in 0..steps {
            draft.set(bank, lane, (step + by) % steps, p.hit(bank, lane, step));
        }
        if draft != *p {
            self.edit(edit::Sync::SEQUENCE, |app| {
                app.project.update_pattern(tid, cid, draft)
            });
        }
    }

    pub(super) fn desk_rack(&mut self, ui: &mut Ui, time: f64, edits: &mut FrameEdits) {
        let mut edit_cell = None;
        let mut shift = None;
        let mut stroke = None;
        let mut to_native = false;
        let mut to_playlist = false;
        let mut listen = false;
        let target = self.pattern_target();
        let shallow = ui.ctx().input(|i| i.content_rect().height() < 520.);
        let locked = self.desk_edit_lock().is_some();
        // The lane's own stroke holds the drag lock; nothing else may.
        let lane_enabled = self.desk.press.is_some() || !locked;
        region().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                if shallow {
                    let channel = self
                        .selected_track_id
                        .and_then(|id| self.project.track(id))
                        .map_or("Rack", |t| t.name.as_str());
                    heading(ui, channel);
                } else {
                    heading(ui, "Rack");
                }
                if ui
                    .add_enabled(
                        !locked && self.selected_clip.is_some(),
                        theme::Button::new("Play Song from Here").with_icon(theme::Icon::Play),
                    )
                    .on_hover_text(
                        "Play the whole song from this clip's start; every channel stays audible",
                    )
                    .clicked()
                {
                    listen = true;
                }
                self.pattern_actions(ui, time);
                if chip(ui, "Open Playlist", false, "Place this clip in the playlist").clicked() {
                    to_playlist = true;
                }
            });
            if let Some((tid, cid)) = target {
                let clip = self.project.clip(tid, cid).expect("live pattern target");
                let source = source_label(
                    &clip.name,
                    self.project.signature_map().position(clip.start_tick),
                );
                let p = clip.pattern.as_deref().unwrap();
                let bank = if p.chain.is_empty() {
                    p.solo
                } else {
                    p.chain[usize::from(self.desk.chain_slot).min(p.chain.len() - 1)]
                };
                let instrument = self
                    .project
                    .track(tid)
                    .and_then(|t| t.clap_instrument.as_ref());
                let labels = instrument
                    .filter(|i| i.plugin_id == daw_plugins::DRUM_RACK_ID)
                    .map(|i| self.desk.pads.get(&i.state_blob));
                let names = crate::step_editor::lane_names(labels);
                let name = |index: usize| names[index].as_str();
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(source).strong().color(paper()));
                    caption(
                        ui,
                        format!("{} STEPS   /   BANK {}", p.length, (b'A' + bank) as char),
                    );
                    if !p.chain.is_empty() {
                        egui::ComboBox::from_id_salt("desk_chain_slot")
                            .selected_text("Chain slot")
                            .show_picker(ui, |ui| {
                                for (index, code) in p.chain.iter().enumerate() {
                                    ui.selectable_value(
                                        &mut self.desk.chain_slot,
                                        index as u8,
                                        format!("{} / {}", index + 1, (b'A' + code) as char),
                                    );
                                }
                            });
                    }
                    if ui
                        .add(crate::theme::Button::new("Full Step Editor").small())
                        .clicked()
                    {
                        to_native = true;
                    }
                });
                let per_page = if ui.available_width() < 720. { 8 } else { 16 };
                let pages = p.length.div_ceil(per_page).max(1);
                self.desk.page = self.desk.page.min(pages - 1);
                let offset = self.desk.page * per_page;
                ui.horizontal_wrapped(|ui| {
                    if pages > 1 {
                        for page in 0..pages {
                            let start = page * per_page;
                            if ui
                                .selectable_label(
                                    self.desk.page == page,
                                    format!("{}–{}", start + 1, start + per_page),
                                )
                                .clicked()
                            {
                                self.desk.page = page;
                            }
                        }
                    }
                    let lane = self.desk.lane.min(15);
                    ui.label(RichText::new(format!("Shift {}",name(usize::from(lane)))).strong().color(lane_tint(usize::from(lane))));
                    let can_shift = !locked
                        && p.grid(lane) == daw_core::steps::StepGrid::Sixteenth
                        && (0..p.lane_loop(lane)).any(|step| p.hit(bank, lane, step).is_some());
                    for (right, button) in [(false, "Shift Left"), (true, "Shift Right")] {
                        if ui
                            .add_enabled(can_shift, theme::Button::new(button).small())
                            .on_hover_text(format!(
                                "Rotate {} one step across the whole variation, wrapping at the ends",
                                name(usize::from(lane))
                            ))
                            .clicked()
                        {
                            shift = Some((tid, cid, bank, lane, right));
                        }
                    }
                    if !shallow || ui.available_width() > 265. {
                        caption(ui, "CLICK: HIT     SHIFT + CLICK: ACCENT");
                    }
                });
                let play = self
                    .transport
                    .display_tick()
                    .saturating_sub(clip.start_tick);
                let in_range = self.project.transport.playing
                    && self.transport.display_tick() >= clip.start_tick
                    && self.transport.display_tick()
                        < clip.start_tick.saturating_add(clip.length_ticks);
                let step_no = play / TICKS;
                let bank_now = p
                    .chain
                    .get((step_no / u64::from(p.length.max(1))) as usize % p.chain.len().max(1))
                    .copied()
                    .unwrap_or(p.solo);
                // Position in the whole chain, for lanes with their own length.
                let chain_step =
                    step_no % (u64::from(p.length.max(1)) * p.chain.len().max(1) as u64);
                let live = if in_range && bank == bank_now {
                    Some((step_no % u64::from(p.length.max(1))) as u8)
                } else {
                    None
                };
                let (row_h, lane_h) = rack_heights(ui.available_height());
                let max_h = (ui.available_height() - lane_h - 6.).max(153.);
                let mut cols = Vec::with_capacity(usize::from(per_page));
                egui::ScrollArea::vertical()
                    .id_salt("desk_voices")
                    .max_height(max_h)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        let width = ui.available_width();
                        // Preserve finger/key targets at high zoom; switch pages, not density.
                        let lane_w = (width * 0.20).clamp(67., 137.);
                        let gap = 3.;
                        let cell_w = ((width - lane_w - gap * (f32::from(per_page) + 2.))
                            / f32::from(per_page))
                        .clamp(12., 160.);
                        ui.spacing_mut().item_spacing = egui::vec2(gap, 3.);
                        ui.horizontal(|ui| {
                            let (corner, _) =
                                ui.allocate_exact_size(vec2(lane_w, 15.), Sense::hover());
                            ui.painter().text(
                                corner.left_center() + vec2(5., 0.),
                                egui::Align2::LEFT_CENTER,
                                "Voice",
                                egui::FontId::proportional(12.0),
                                soft(),
                            );
                            for col in 0..per_page {
                                let header = ui.add_sized(
                                    [cell_w, 15.],
                                    egui::Label::new(
                                        RichText::new((offset + col + 1).to_string())
                                            .monospace()
                                            .size(12.0)
                                            .color(number_ink(col, live == Some(col + offset))),
                                    ),
                                );
                                cols.push(header.rect.x_range());
                            }
                        });
                        for lane in 0..16 {
                            let lit_row = ui.painter().add(egui::Shape::Noop);
                            let row = ui.horizontal(|ui| {
                                let chosen = self.desk.lane == lane as u8;
                                let (label, voice) =
                                    ui.allocate_exact_size(vec2(lane_w, row_h), Sense::click());
                                let font = egui::FontId::proportional(12.0);
                                ui.painter().text(
                                    label.left_center() + vec2(5., 0.),
                                    egui::Align2::LEFT_CENTER,
                                    theme::fit_label(ui, name(lane), font.clone(), lane_w - 8.),
                                    font,
                                    if chosen { lane_tint(lane) } else { paper() },
                                );
                                let voice = voice.on_hover_text(format!(
                                    "{}: click to show its velocities below",
                                    name(lane)
                                ));
                                voice.widget_info(|| {
                                    egui::WidgetInfo::selected(
                                        egui::Role::Button,
                                        true,
                                        chosen,
                                        format!("Show {} velocities", name(lane)),
                                    )
                                });
                                if voice.clicked() {
                                    self.desk.lane = lane as u8;
                                }
                                let grid = p.grid(lane as u8);
                                if grid != daw_core::steps::StepGrid::Sixteenth {
                                    let span = cell_w * f32::from(per_page)
                                        + gap * f32::from(per_page - 1);
                                    ui.add_sized(
                                        [span, row_h],
                                        egui::Label::new(
                                            RichText::new(format!(
                                                "{} grid · edit this lane in the full step editor",
                                                grid.label()
                                            ))
                                            .size(12.0)
                                            .color(soft()),
                                        )
                                        .truncate(),
                                    );
                                    return;
                                }
                                let cycle = p.lane_loop(lane as u8);
                                let live =
                                    live.map(|_| (chain_step % u64::from(cycle)) as u8);
                                for col in 0..per_page {
                                    // A repeat of a short lane edits the step it repeats.
                                    let column = col + offset;
                                    let step = column % cycle;
                                    let echo = column >= cycle;
                                    let live = live.filter(|_| !echo);
                                    let hit = p.hit(bank, lane as u8, step);
                                    let label = match hit {
                                        Some(h) => format!(
                                            "{} step {}: on, velocity {}{}",
                                            name(lane),
                                            step + 1,
                                            h.velocity,
                                            if h.accent { ", accent" } else { "" }
                                        ),
                                        None => format!("{} step {}: off", name(lane), step + 1),
                                    };
                                    let response = ui
                                        .add_enabled(
                                            !locked,
                                            egui::Button::new("")
                                                .frame(false)
                                                .min_size(egui::vec2(cell_w, row_h)),
                                        )
                                        .on_hover_text(&label);
                                    response.widget_info(|| {
                                        egui::WidgetInfo::selected(
                                            egui::Role::CheckBox,
                                            !locked,
                                            hit.is_some(),
                                            label.as_str(),
                                        )
                                    });
                                    let pad = Rect::from_center_size(
                                        response.rect.center(),
                                        vec2(cell_w, row_h),
                                    );
                                    let mut painter = ui.painter().clone();
                                    if locked {
                                        painter.multiply_opacity(0.5);
                                    }
                                    let base = pad_base(col / 4);
                                    if echo {
                                        painter.rect_filled(pad, 4., base.gamma_multiply(0.45));
                                        if hit.is_some() {
                                            let tint = lane_tint(lane).gamma_multiply(ECHO);
                                            painter.rect_filled(pad, 4., tint);
                                        }
                                    } else {
                                        painter.rect_filled(pad, 4., base);
                                        if let Some(h) = hit {
                                            paint_hit(&painter, pad, lane, h, 0.);
                                            paint_marks(&painter, pad, h, grid.max_nudge());
                                        }
                                    }
                                    let rim = if live == Some(step) {
                                        Some((1.5, theme::role::PLAYHEAD))
                                    } else if response.has_focus() {
                                        Some((1.5, theme::role::focus()))
                                    } else if response.hovered() {
                                        Some((1., paper()))
                                    } else {
                                        None
                                    };
                                    if let Some(rim) = rim {
                                        painter.rect_stroke(pad, 4., rim, egui::StrokeKind::Inside);
                                    }
                                    if response.clicked() {
                                        self.desk.lane = lane as u8;
                                        edit_cell = Some((
                                            tid,
                                            cid,
                                            Cell {
                                                bank,
                                                lane: lane as u8,
                                                step,
                                                accent: ui.input(|i| i.modifiers.shift),
                                            },
                                        ));
                                    }
                                }
                            });
                            if self.desk.lane == lane as u8 {
                                ui.painter().set(
                                    lit_row,
                                    egui::Shape::rect_filled(
                                        row.response.rect.expand(1.5),
                                        4.,
                                        lane_tint(lane).gamma_multiply(PICKED_ROW),
                                    ),
                                );
                            }
                        }
                    });
                let lane = self.desk.lane.min(15);
                let view = LaneView {
                    pattern: p,
                    bank,
                    lane,
                    name: name(usize::from(lane)),
                    cols: &cols,
                    offset,
                };
                let sixteenths = p.grid(lane) == daw_core::steps::StepGrid::Sixteenth;
                let (pressed, _plot) = velocity_lane(
                    ui,
                    &view,
                    lane_h,
                    lane_enabled && sixteenths,
                    &mut self.desk.press,
                );
                #[cfg(test)]
                {
                    self.desk.lane_plot = Some((_plot, cols.clone()));
                }
                stroke = pressed.map(|(from, to)| (tid, cid, bank, lane, from, to));
            } else {
                self.desk_clip_preview(ui);
                ui.horizontal_wrapped(|ui| {
                    let can_add = !locked && self.project.tracks.len() < daw_core::MAX_TRACKS;
                    if ui
                        .add_enabled(can_add, egui::Button::new("Add a Drum Channel"))
                        .clicked()
                    {
                        self.run_command(CommandId::DrumTrack, ui.ctx(), time);
                    }
                    if self.selected_clip.is_some() && ui.button("Edit Selected Clip").clicked() {
                        to_native = true;
                    }
                });
            }
        });
        if let Some((tid, cid, bank, lane, right)) = shift {
            self.rotate_voice(tid, cid, bank, lane, right);
        }
        if let Some((tid, cid, bank, lane, from, to)) = stroke {
            self.desk_press_velocity(tid, cid, bank, lane, from, to, edits);
        }
        edits.gesture |= self.desk.press.is_some();
        if let Some((t, c, cell)) = edit_cell
            && !self.desk_hit(t, c, cell)
        {
            self.set_status(
                "Step unchanged. Open the full editor to inspect MIDI edits or recording state.",
                true,
                time,
            );
        }
        if listen {
            self.desk_listen(ui.ctx(), time);
        }
        if to_native {
            self.desk_native(BottomTab::PianoRoll);
        }
        if to_playlist {
            self.desk_show_board(Board::Playlist);
        }
    }

    fn desk_clip_preview(&self, ui: &mut Ui) {
        if let (Some(track), Some(SelectedClip::Midi(cid))) =
            (self.selected_track_id, self.selected_clip)
            && let Some(clip) = self.project.clip(track, cid)
        {
            let source = source_label(
                &clip.name,
                self.project.signature_map().position(clip.start_tick),
            );
            ui.label(RichText::new(source).strong().color(paper()));
            caption(ui, format!("NOTE PHRASE  /  {} NOTES", clip.notes.len()));
            note_strip(ui, clip, 74.);
            ui.weak("This is a MIDI phrase. Edit its notes in the piano roll or place a copy in the playlist.");
        } else if let (Some(track), Some(SelectedClip::Audio(cid))) =
            (self.selected_track_id, self.selected_clip)
            && let Some(clip) = self.project.audio_clip(track, cid)
        {
            ui.label(source_label(
                &clip.name,
                self.project.signature_map().position(clip.start_tick),
            ));
            ui.weak("Open the audio editor for the waveform, or pick a drum pattern in Channels.");
        } else {
            ui.label("Start with a beat");
            ui.weak("Add a drum channel to write steps, or choose an existing clip in Channels.");
        }
    }
}

/// What the rack's velocity lane shows: one voice on the visible page.
struct LaneView<'a> {
    pattern: &'a Pattern,
    bank: u8,
    lane: u8,
    name: &'a str,
    /// The rack's step columns on screen, so bars sit under their pads.
    cols: &'a [egui::Rangef],
    offset: u8,
}

/// One frame of a velocity stroke: from (step, velocity) to (step, velocity).
type Stroke = ((u8, u8), (u8, u8));

/// Accent Press under the rack: draw a contour across the steps a drag
/// crosses; empty steps become hits. Returns this frame's stroke segment.
fn velocity_lane(
    ui: &mut Ui,
    view: &LaneView<'_>,
    height: f32,
    enabled: bool,
    press: &mut Option<(u8, u8)>,
) -> (Option<Stroke>, Rect) {
    let width = ui.available_width();
    let (_, rect) = ui.allocate_space(vec2(width, height));
    let (Some(first), Some(last)) = (view.cols.first(), view.cols.last()) else {
        return (None, rect);
    };
    let plot = Rect::from_min_max(
        pos2(first.min, rect.top() + 3.),
        pos2(last.max, rect.bottom() - 3.),
    );
    let r = ui.interact(
        plot,
        egui::Id::NULL.with("desk velocity lane"),
        if enabled {
            Sense::click_and_drag()
        } else {
            Sense::hover()
        },
    );
    let column_at = |x: f32| {
        view.cols
            .iter()
            .position(|c| x < c.max + 1.5)
            .unwrap_or(view.cols.len() - 1) as u8
    };
    let cycle = view.pattern.lane_loop(view.lane);
    let enabled = enabled && view.offset < cycle;
    let mut stroke = None;
    if enabled
        && let Some(pos) = r.interact_pointer_pos()
        && ((r.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_down()))
            || (r.clicked() && press.is_none()))
    {
        let to = (
            (view.offset + column_at(pos.x)).min(cycle - 1),
            crate::step_editor::velocity_at(plot, pos.y),
        );
        stroke = Some((press.unwrap_or(to), to));
        *press = Some(to);
    }
    if !ui.input(|i| i.pointer.primary_down()) {
        *press = None;
    }

    let painter = ui.painter();
    let gutter = Rect::from_min_max(rect.min, pos2(first.min - 3., rect.bottom()));
    let names = painter.with_clip_rect(gutter.intersect(ui.clip_rect()));
    names.text(
        gutter.left_top() + vec2(5., 4.),
        egui::Align2::LEFT_TOP,
        view.name,
        egui::FontId::proportional(12.0),
        lane_tint(usize::from(view.lane)),
    );
    names.text(
        gutter.left_top() + vec2(5., 20.),
        egui::Align2::LEFT_TOP,
        "Velocity",
        egui::FontId::proportional(12.0),
        soft(),
    );
    painter.rect_filled(plot, 4., theme::palette::bg1());
    let level = |velocity: f32| plot.bottom() - plot.height() * (velocity - 1.) / 126.;
    painter.hline(plot.x_range(), level(64.), (1., theme::palette::bg3()));
    for (col, x) in view.cols.iter().enumerate() {
        let step = view.offset + col as u8;
        let column = Rect::from_x_y_ranges(*x, (plot.top() + 1.)..=(plot.bottom() - 1.));
        if col / 4 % 2 == 1 {
            painter.rect_filled(column, 2., theme::palette::bg2().gamma_multiply(0.6));
        }
        if step >= cycle {
            if let Some(h) = view.pattern.hit(view.bank, view.lane, step % cycle) {
                let top = level(f32::from(h.velocity)).min(column.bottom() - 2.);
                painter.rect_filled(
                    column.with_min_y(top).shrink2(vec2(1., 0.)),
                    2.,
                    lane_tint(usize::from(view.lane)).gamma_multiply(0.18),
                );
            }
            continue;
        }
        let Some(h) = view.pattern.hit(view.bank, view.lane, step) else {
            painter.circle_stroke(
                pos2(column.center().x, column.bottom() - 4.),
                2.,
                (1., soft().gamma_multiply(0.5)),
            );
            continue;
        };
        let tint = lane_tint(usize::from(view.lane));
        let top = level(f32::from(h.velocity)).min(column.bottom() - 2.);
        let bar = Rect::from_min_max(pos2(column.left() + 1., top), column.right_bottom());
        let strength = 0.3 + 0.5 * f32::from(h.velocity) / 127.;
        let strength = if enabled { strength } else { strength * 0.5 };
        painter.rect_filled(bar, 2., tint.gamma_multiply(strength));
        painter.hline(bar.x_range(), top, (2., tint));
        if h.accent {
            paint_accent(painter, pos2(bar.center().x, top + 5.));
        }
        if column.width() >= 30. {
            let inside = top - plot.top() < 13.;
            painter.text(
                pos2(bar.center().x, if inside { top + 3. } else { top - 2. }),
                if inside {
                    egui::Align2::CENTER_TOP
                } else {
                    egui::Align2::CENTER_BOTTOM
                },
                h.velocity.to_string(),
                egui::FontId::monospace(10.5),
                theme::palette::text_muted(),
            );
        }
    }
    if enabled && let Some(pos) = r.hover_pos().filter(|pos| plot.contains(*pos)) {
        let velocity = crate::step_editor::velocity_at(plot, pos.y);
        painter.hline(
            plot.x_range(),
            level(f32::from(velocity)),
            (1., soft().gamma_multiply(0.6)),
        );
        painter.text(
            pos2(plot.right() - 4., plot.top() + 2.),
            egui::Align2::RIGHT_TOP,
            format!("vel {velocity}"),
            egui::FontId::monospace(10.5),
            paper(),
        );
    }
    let span = (view.offset + 1, view.offset + view.cols.len() as u8);
    r.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::Role::Group,
            enabled,
            format!("{} velocity, steps {}–{}", view.name, span.0, span.1),
        )
    });
    r.on_hover_text(format!(
        "Drag across the steps to draw {} velocities. Steps you cross become hits. \
         One drag is one Undo. Click a voice name to show another.",
        view.name
    ));
    (stroke, plot)
}

/// A source thumbnail, not the rendered waveform. Sample at most 600 real note
/// IDs; large imported MIDI clips have the same bounded drawing cost as small ones.
pub(super) fn note_strip(ui: &mut Ui, clip: &daw_core::Clip, height: f32) {
    let notes = clip
        .notes
        .iter()
        .step_by(clip.notes.len().div_ceil(600).max(1));
    let (lo, hi) = notes.clone().fold((127u8, 0u8), |(lo, hi), n| {
        (lo.min(n.pitch), hi.max(n.pitch))
    });
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), height),
        egui::Sense::hover(),
    );
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::Role::Image,
            true,
            format!("{} source notes", clip.notes.len()),
        )
    });
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 4., slate());
    let inside = rect.shrink(5.);
    for i in 1..16 {
        let x = inside.left() + inside.width() * i as f32 / 16.;
        painter.vline(
            x,
            inside.y_range(),
            (if i % 4 == 0 { 1.0 } else { 0.5 }, edge()),
        );
    }
    let span = if clip.looped {
        clip.loop_cycle_ticks()
    } else {
        clip.length_ticks
    }
    .max(1) as f32;
    for n in notes {
        let x = inside.left() + inside.width() * n.start_tick as f32 / span;
        let y = inside.bottom()
            - inside.height() * (f32::from(n.pitch.saturating_sub(lo)) + 1.)
                / (f32::from(hi.saturating_sub(lo)) + 2.);
        let width = (inside.width() * n.duration_ticks as f32 / span).max(2.);
        painter.line_segment(
            [egui::pos2(x, y), egui::pos2(x + width, y)],
            (2.5, if n.velocity >= 100 { BRASS } else { mint() }),
        );
    }
}
