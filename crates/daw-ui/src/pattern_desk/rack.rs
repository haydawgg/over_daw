use super::*;
use daw_core::steps::{Hit, PITCHES, TICKS};

const LANES: [&str; 16] = [
    "Kick",
    "Snare",
    "Closed hat",
    "Open hat",
    "Clap",
    "Rim",
    "Low tom",
    "Crash",
    "Ride",
    "Floor tom",
    "Low-mid tom",
    "Mid tom",
    "High-mid tom",
    "High tom",
    "Alt snare",
    "Pedal hat",
];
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
        if cell.lane >= 16 || cell.step >= p.length || cell.bank >= 4 {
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
        changed && !self.undo.last_edit_rejected
    }

    pub(super) fn desk_rack(&mut self, ui: &mut Ui, time: f64) {
        let mut edit_cell = None;
        let mut to_native = false;
        let mut to_playlist = false;
        let mut listen = false;
        let target = self.pattern_target();
        let shallow = ui.ctx().input(|i| i.content_rect().height() < 520.);
        let locked = self.desk_edit_lock().is_some();
        region().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            if !shallow {
                caption(ui, "02  /  BEAT WORKBENCH");
            }
            ui.horizontal_wrapped(|ui| {
                if shallow {
                    let channel = self
                        .selected_track_id
                        .and_then(|id| self.project.track(id))
                        .map_or("Rack", |t| t.name.as_str());
                    ui.label(RichText::new(channel).size(17.).strong().color(PAPER));
                } else {
                    heading(ui, "Channel rack");
                }
                if ui
                    .add_enabled(
                        !locked && self.selected_clip.is_some(),
                        egui::Button::new("Play song from here"),
                    )
                    .on_hover_text(
                        "Play the whole song from this clip's start; every channel stays audible",
                    )
                    .clicked()
                {
                    listen = true;
                }
                if chip(ui, "Arrange →", false, "Place this clip in the playlist").clicked() {
                    to_playlist = true;
                }
            });
            if let Some((tid, cid)) = target {
                let clip = self.project.clip(tid, cid).expect("live pattern target");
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
                let name = |index: usize| -> &str {
                    labels
                        .as_ref()
                        .map(|l| l[(PITCHES[index] - 36) as usize].as_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or(LANES[index])
                };
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(&clip.name).strong().color(PAPER));
                    caption(
                        ui,
                        format!("{} STEPS   /   BANK {}", p.length, (b'A' + bank) as char),
                    );
                    if !p.chain.is_empty() {
                        egui::ComboBox::from_id_salt("desk_chain_slot")
                            .selected_text("Chain slot")
                            .show_ui(ui, |ui| {
                                for (index, code) in p.chain.iter().enumerate() {
                                    ui.selectable_value(
                                        &mut self.desk.chain_slot,
                                        index as u8,
                                        format!("{} / {}", index + 1, (b'A' + code) as char),
                                    );
                                }
                            });
                    }
                    if ui.small_button("Full step editor").clicked() {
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
                let live = if in_range && bank == bank_now {
                    Some((step_no % u64::from(p.length.max(1))) as u8)
                } else {
                    None
                };
                let max_h = ui.available_height().clamp(153., 530.);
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
                        .clamp(12., 56.);
                        ui.spacing_mut().item_spacing = egui::vec2(gap, 3.);
                        ui.horizontal(|ui| {
                            ui.add_sized(
                                [lane_w, 15.],
                                egui::Label::new(
                                    RichText::new("VOICE / STEP").size(10.).color(SOFT),
                                )
                                .truncate(),
                            );
                            for col in 0..per_page {
                                ui.add_sized(
                                    [cell_w, 15.],
                                    egui::Label::new(
                                        RichText::new(format!("{:02}", offset + col + 1))
                                            .monospace()
                                            .size(10.)
                                            .color(if live == Some(col + offset) {
                                                BRASS
                                            } else {
                                                SOFT
                                            }),
                                    ),
                                );
                            }
                        });
                        for lane in 0..16 {
                            ui.horizontal(|ui| {
                                ui.add_sized(
                                    [lane_w, 21.],
                                    egui::Label::new(
                                        RichText::new(name(lane)).size(12.).color(PAPER),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(name(lane));
                                for col in 0..per_page {
                                    let step = col + offset;
                                    let hit = p.hit(bank, lane as u8, step);
                                    let fill = match hit {
                                        Some(h) if h.accent => BRASS,
                                        Some(_) => MINT,
                                        None if (col / 4).is_multiple_of(2) => SLATE,
                                        None => STRIPE,
                                    };
                                    let symbol = match hit {
                                        Some(h) if h.accent => "!",
                                        Some(_) => "•",
                                        None => "",
                                    };
                                    let label = format!(
                                        "{} step {}: {}",
                                        name(lane),
                                        step + 1,
                                        if hit.is_some() { "on" } else { "off" }
                                    );
                                    let response = ui
                                        .add_enabled(
                                            !locked,
                                            egui::Button::new(
                                                RichText::new(symbol).color(INK).strong(),
                                            )
                                            .fill(fill)
                                            .stroke(egui::Stroke::new(
                                                if live == Some(step) { 2. } else { 1. },
                                                if live == Some(step) { BRASS } else { EDGE },
                                            ))
                                            .corner_radius(3)
                                            .min_size(egui::vec2(cell_w, 21.)),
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
                                    if response.clicked() {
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
                        }
                    });
            } else {
                self.desk_clip_preview(ui);
                ui.horizontal_wrapped(|ui| {
                    let can_add = !locked && self.project.tracks.len() < daw_core::MAX_TRACKS;
                    if ui
                        .add_enabled(can_add, egui::Button::new("Add a drum channel"))
                        .clicked()
                    {
                        self.run_command(CommandId::DrumTrack, ui.ctx(), time);
                    }
                    if self.selected_clip.is_some() && ui.button("Edit selected clip").clicked() {
                        to_native = true;
                    }
                });
            }
        });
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
            ui.label(RichText::new(&clip.name).strong().color(PAPER));
            caption(ui, format!("NOTE PHRASE  /  {} NOTES", clip.notes.len()));
            note_strip(ui, clip, 74.);
            ui.weak("This is a MIDI phrase. Edit its notes in the piano roll or place a copy in the playlist.");
        } else if matches!(self.selected_clip, Some(SelectedClip::Audio(_))) {
            ui.label("Audio clip selected");
            ui.weak("Open the audio editor for the waveform, or pick a drum pattern in Channels.");
        } else {
            ui.label("Start with a beat");
            ui.weak("Add a drum channel to write steps, or choose an existing clip in Channels.");
        }
    }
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
    painter.rect_filled(rect, 4., SLATE);
    let inside = rect.shrink(5.);
    for i in 1..16 {
        let x = inside.left() + inside.width() * i as f32 / 16.;
        painter.vline(
            x,
            inside.y_range(),
            (if i % 4 == 0 { 1.0 } else { 0.5 }, EDGE),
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
            (2.5, if n.velocity >= 100 { BRASS } else { MINT }),
        );
    }
}
