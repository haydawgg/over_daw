//! Clip-local step sequencer. Only view state lives here. The pattern and the
//! MIDI take it produces are committed together through the normal frame undo.
use super::*;
use crate::theme::{palette, role};
use daw_core::steps::{Hit, MAX_CHAIN, PITCHES, Pattern, TICKS};
use egui::{Key, Rect, Sense, pos2, vec2};

const BANKS: [(u8, &str); 4] = [(0, "A"), (1, "B"), (2, "C"), (3, "D")];
const GRID_KEYS: &str = "Arrows move · Enter toggles · Shift+Enter fills every fourth step on this page\nShift+Left/Right jumps four steps · Shift+Up/Down adjusts velocity · Tab leaves the grid";

// A shortened pattern can still contain hidden hits. Never overwrite those.
fn free_bank(p: &Pattern) -> Option<u8> {
    (0..4).find(|&b| {
        b != p.solo
            && !p.chain.contains(&b)
            && (0..16).all(|l| (0..64).all(|s| p.hit(b, l, s).is_none()))
    })
}

fn split_last(p: &mut Pattern, repeats: usize) -> Option<u8> {
    if !p.chain.is_empty() || !(2..=MAX_CHAIN).contains(&repeats) {
        return None;
    }
    let bank = free_bank(p)?;
    p.copy_variation(p.solo, bank);
    p.chain = vec![p.solo; repeats - 1];
    p.chain.push(bank);
    Some(bank)
}

#[derive(Default)]
pub(super) struct StepEditor {
    clip: Option<(u64, u64)>,
    lane: u8,
    step: u8,
    bank: u8,
    page: u8,
    paint: Option<(bool, u8, u8)>,
    reveal_cursor: bool,
    expanded: bool,
    // Compare before re-rendering. A dense 16-slot chain can contain 65,536 notes.
    verified: Option<daw_core::Clip>,
    /// Pads changed recently, for their pop or fade.
    pops: Vec<PadPop>,
    /// The step the playhead entered last, and when, for the trigger flash.
    beat: Option<(u8, f64)>,
}

/// One pad turned on or off by hand, and when.
#[derive(Debug, Clone, Copy)]
struct PadPop {
    bank: u8,
    lane: u8,
    step: u8,
    on: bool,
    at: f64,
}

/// How long a pad's pop lasts: the face settles in 0.22 s, the bright rim fades
/// in 0.12 s, and the ring travels out over the whole time.
const POP_SECONDS: f32 = 0.36;
const POP_SCALE_SECONDS: f32 = 0.22;
const POP_RIM_SECONDS: f32 = 0.12;
/// An erased pad shrinks and goes out this quickly.
const ERASE_SECONDS: f32 = 0.14;
/// A pad the playhead triggers flashes this long.
const BEAT_FLASH_SECONDS: f32 = 0.16;

impl DawApp {
    fn drum_track(&self) -> Option<u64> {
        let t = self.project.track(self.selected_track_id?)?;
        let id = &t.clap_instrument.as_ref()?.plugin_id;
        (t.accepts_clips()
            && matches!(
                id.as_str(),
                daw_plugins::DRUMS_ID | daw_plugins::DRUM_RACK_ID
            ))
        .then_some(t.id)
    }

    pub(super) fn can_add_pattern(&self) -> bool {
        !self.undo.gesture_in_progress
            && self.recording.session.is_none()
            && (self.drum_track().is_some() || self.project.tracks.len() < daw_core::MAX_TRACKS)
    }

    pub(super) fn new_pattern(&mut self) {
        self.add_pattern_on_drums(self.drum_track());
    }

    /// Adds a new Drums track with a step pattern, even when the project
    /// already has one (Add > Drum Track).
    pub(super) fn new_drum_track(&mut self) {
        self.add_pattern_on_drums(None);
    }

    /// A step pattern on `existing`, or on a new Drums track when `None`.
    fn add_pattern_on_drums(&mut self, existing: Option<u64>) {
        let sync = if existing.is_some() {
            edit::Sync::SEQUENCE
        } else {
            edit::Sync::TRACKS
        };
        self.edit(sync, |app| {
            let tid = if let Some(id) = existing {
                id
            } else {
                let Some(id) = app.project.add_track("Drums") else {
                    return;
                };
                app.project.track_mut(id).unwrap().clap_instrument =
                    Some(daw_core::ClapPluginConfig {
                        bundle_path: daw_core::BUILTIN_CLAP_BUNDLE.into(),
                        plugin_id: daw_plugins::DRUMS_ID.into(),
                        plugin_name: "Drums".into(),
                        ..Default::default()
                    });
                app.project.normalize_plugin_refs();
                id
            };
            let start = app
                .project
                .signature_map()
                .floor(app.transport.playhead_tick, app.timeline.snap);
            if let Some(cid) = app.project.add_pattern(tid, start) {
                // A pattern started at the loop start repeats to fill the
                // loop, so a fresh beat plays all the way round.
                let cycle = app
                    .project
                    .clip(tid, cid)
                    .map_or(0, |clip| clip.length_ticks);
                let fill = app.project.new_clip_length(start, cycle);
                if fill > cycle && app.project.set_clip_looped(tid, cid, true) {
                    app.project.resize_clip(tid, cid, fill);
                }
                app.selected_track_id = Some(tid);
                app.selected_clip = Some(SelectedClip::Midi(cid));
                app.bottom_tab = BottomTab::PianoRoll;
                app.focus.editor = EditorFocus::PianoRoll;
            }
        });
    }

    pub(super) fn pattern_target(&self) -> Option<(u64, u64)> {
        let tid = self.selected_track_id?;
        let SelectedClip::Midi(cid) = self.selected_clip? else {
            return None;
        };
        self.project.clip(tid, cid)?.pattern.as_ref()?;
        Some((tid, cid))
    }

    pub(super) fn draw_steps(
        &mut self,
        ui: &mut egui::Ui,
        tid: u64,
        cid: u64,
        edits: &mut FrameEdits,
    ) {
        let track = self.project.track(tid).unwrap();
        let clip = self.project.clip(tid, cid).unwrap();
        let source = clip.pattern.as_ref().unwrap();
        if !track.accepts_clips() || self.recording.session.is_some() {
            ui.weak("Finish recording or unfreeze this track to edit the pattern.");
            return;
        }
        let view = &mut self.step_editor;
        if view.clip != Some((tid, cid)) {
            *view = StepEditor {
                clip: Some((tid, cid)),
                expanded: modal_focus::compact(ui.ctx()),
                bank: source.chain.first().copied().unwrap_or(source.solo),
                ..Default::default()
            };
        }
        if view.verified.as_ref() != Some(clip) && !clip.pattern_in_sync() {
            if view.expanded && ui.button("Show arrangement").clicked() {
                view.expanded = false;
            }
            ui.label("The MIDI has changed outside the sequencer. Keep the current notes to continue editing.");
            if ui.button("Keep MIDI and open piano roll").clicked() {
                self.project.clip_mut(tid, cid).unwrap().pattern = None;
                edits.discrete = true;
            }
            return;
        }
        let names = track
            .clap_instrument
            .as_ref()
            .filter(|c| c.plugin_id == daw_plugins::DRUM_RACK_ID)
            .map(|c| daw_engine::sample_refs::pad_metas(&c.state_blob));
        let labels = PITCHES.map(|pitch| {
            if let Some(pads) = &names {
                let i = (pitch - 36) as usize;
                if !pads[i].name.is_empty() {
                    return pads[i].name.clone();
                }
                return format!("Pad {}", i + 1);
            }
            if pitch == 44 {
                "Pedal Hat".into()
            } else {
                piano_roll::drum_pad_name(pitch).to_owned()
            }
        });
        if view.verified.as_ref() != Some(clip) {
            view.verified = Some(clip.clone());
        }
        if source.chain.is_empty() {
            view.bank = source.solo;
        }
        let tick = self.transport.playhead_tick;
        let play = (self.project.transport.playing
            && tick >= clip.start_tick
            && tick < clip.start_tick.saturating_add(clip.length_ticks))
        .then(|| ((tick - clip.start_tick) % source.duration() / TICKS) as usize);
        let mut draft = view.verified.take().unwrap();
        let p = draft.pattern.as_deref_mut().unwrap();
        if ui.rect_contains_pointer(ui.available_rect_before_wrap())
            && ui.input(|i| i.pointer.any_pressed())
        {
            self.focus.editor = EditorFocus::PianoRoll;
        }
        let start_tick = clip.start_tick;
        let end_tick = start_tick.saturating_add(clip.length_ticks);
        let region = self.project.transport.loop_region;
        let loop_active =
            region.enabled && region.start_tick == start_tick && region.end_tick == end_tick;
        let duration = p.duration();
        let repeats = clip.length_ticks / duration;
        let meter = self.project.signature_map();
        let bars = meter.bars_at(start_tick.saturating_add(duration)) - meter.bars_at(start_tick);
        let exact = clip.length_ticks.is_multiple_of(duration);
        ui.horizontal_wrapped(|ui| {
            let span = if (bars - 1.).abs() < 0.0001 {
                "1 bar".to_owned()
            } else {
                format!("{bars:.2} bars")
            };
            let scope = if !exact {
                format!("{repeats} full cycles + partial")
            } else if repeats == 1 {
                "plays once".to_owned()
            } else {
                format!("repeats {repeats} times")
            };
            let playing = if play.is_some() {
                format!(" · cycle {}", 1 + (tick - start_tick) / duration)
            } else {
                String::new()
            };
            ui.label(format!(
                "{} {} · {span} · {scope}{playing}",
                if p.chain.is_empty() {
                    "Pattern"
                } else {
                    "Chain · editing"
                },
                BANKS[view.bank as usize].1
            ));
            if clip.looped
                && p.chain.is_empty()
                && exact
                && (2..=MAX_CHAIN as u64).contains(&repeats)
                && meter.bar_tick(meter.bar_index(start_tick)) == start_tick
                && (1..=repeats)
                    .all(|i| meter.shift_bars(start_tick, i as i64) == start_tick + i * duration)
                && ui
                    .add_enabled(
                        free_bank(p).is_some(),
                        egui::Button::new("Make last bar unique"),
                    )
                    .on_disabled_hover_text(
                        "All banks are in use. Duplicate the clip before editing a variation.",
                    )
                    .clicked()
                && let Some(bank) = split_last(p, repeats as usize)
            {
                view.bank = bank;
            }
            // Use spare header space, never take a row away from the pads.
            for (key, action) in [
                ("Arrows", "Move"),
                ("Enter", "Toggle"),
                ("Shift + ← →", "Jump 4"),
                ("Shift + ↑ ↓", "Velocity"),
            ] {
                if ui.available_size_before_wrap().x < 150. {
                    break;
                }
                theme::keycap(ui, key);
                theme::caption(ui, action);
            }
        });
        let (convert, loop_clicked) = view.toolbar(ui, p, play, loop_active);
        view.keyboard(ui, p);
        view.inspector(ui, p, &labels, edits);
        egui::ScrollArea::vertical()
            .id_salt(("steps", tid, cid))
            .show(ui, |ui| view.grid(ui, p, &labels, play, edits));
        if ui.memory(|m| m.has_focus(view.grid_id())) {
            self.focus.editor = EditorFocus::PianoRoll;
        }
        let follow_length = loop_active && p.duration() != source.duration() && !clip.looped;
        let changed = *p != **source;
        if convert {
            self.project.clip_mut(tid, cid).unwrap().pattern = None;
            edits.discrete = true;
        } else if !changed {
            view.verified = Some(draft);
        } else if self
            .project
            .update_pattern(tid, cid, *draft.pattern.take().unwrap())
        {
            view.verified = self.project.clip(tid, cid).cloned();
            edits.discrete = true;
            self.undo.queue_sync(edit::Sync::SEQUENCE);
        }
        if loop_clicked || follow_length {
            let end_tick =
                start_tick.saturating_add(self.project.clip(tid, cid).unwrap().length_ticks);
            let enabled = !loop_clicked || !loop_active;
            self.project.transport.loop_region = daw_core::LoopRegion {
                enabled,
                start_tick,
                end_tick,
            };
            self.send_command(Command::SetLoopRange {
                start_tick,
                end_tick,
            });
            self.send_command(Command::SetLoopEnabled(enabled));
            edits.discrete = true;
        }
    }
}

impl StepEditor {
    pub(super) fn expanded(&self, target: (u64, u64), compact: bool) -> bool {
        if self.clip == Some(target) {
            self.expanded
        } else {
            compact
        }
    }

    fn toolbar(
        &mut self,
        ui: &mut egui::Ui,
        p: &mut Pattern,
        play: Option<usize>,
        loop_active: bool,
    ) -> (bool, bool) {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.;
            ui.label(theme::heading("Steps"));
            if ui.button(if self.expanded { "Show arrangement" } else { "Expand" }).clicked() {
                self.expanded = !self.expanded;
            }
            self.pages(ui, p);
            ui.separator();
            self.banks(ui, p, play);
            if ui.button("Reroll")
                .on_hover_text("Generate a new repeatable take for steps below 100% chance")
                .clicked() {
                p.seed = p.seed.wrapping_add(1);
            }
            let loop_clicked = ui.selectable_label(loop_active, "Loop")
                .on_hover_text("Loop the transport over this pattern").clicked();
            let convert = ui.button("To MIDI")
                .on_hover_text("Keep the rendered notes and open the piano roll. Undo restores all variations.")
                .clicked();
            (convert, loop_clicked)
        }).inner
    }

    fn pages(&mut self, ui: &mut egui::Ui, p: &mut Pattern) {
        theme::segmented(
            ui,
            "length",
            &mut p.length,
            &[(16, "16"), (32, "32"), (64, "64")],
            theme::Size::Small,
        );
        self.page = self.page.min(p.length / 16 - 1);
        self.step = self.step.min(p.length - 1);
        if p.length > 16 {
            for page in 0..p.length / 16 {
                if ui
                    .selectable_label(
                        self.page == page,
                        format!("{}–{}", page * 16 + 1, page * 16 + 16),
                    )
                    .clicked()
                {
                    self.page = page;
                    self.step = page * 16 + self.step % 16;
                }
            }
        }
    }

    fn banks(&mut self, ui: &mut egui::Ui, p: &mut Pattern, play: Option<usize>) {
        if theme::segmented(ui, "variation", &mut self.bank, &BANKS, theme::Size::Small)
            && p.chain.is_empty()
        {
            p.solo = self.bank;
        }
        ui.menu_button("Copy to", |ui| {
            for (v, name) in BANKS {
                if ui
                    .add_enabled(v != self.bank, egui::Button::new(format!("Replace {name}")))
                    .clicked()
                {
                    p.copy_variation(self.bank, v);
                    ui.close();
                }
            }
        });
        ui.menu_button("Chain", |ui| self.chain_menu(ui, p));
        for (i, &v) in p.chain.iter().enumerate() {
            let playing = play.is_some_and(|n| n / p.length as usize == i);
            if ui
                .selectable_label(playing, BANKS[v as usize].1)
                .on_hover_text("Edit this variation")
                .clicked()
            {
                self.bank = v;
            }
        }
    }

    fn chain_menu(&self, ui: &mut egui::Ui, p: &mut Pattern) {
        ui.weak("Append a variation in playback order");
        ui.horizontal(|ui| {
            for (v, name) in BANKS {
                if ui
                    .add_enabled(
                        p.chain.len() < MAX_CHAIN,
                        egui::Button::new(format!("+ {name}")),
                    )
                    .clicked()
                {
                    p.chain.push(v);
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            let mut remove = None;
            for (i, &v) in p.chain.iter().enumerate() {
                if ui
                    .button(BANKS[v as usize].1)
                    .on_hover_text("Remove this slot")
                    .clicked()
                {
                    remove = Some(i);
                }
            }
            if let Some(i) = remove {
                p.chain.remove(i);
            }
        });
        if ui.button("Play selected variation only").clicked() {
            p.chain.clear();
            ui.close();
        }
        if p.chain.is_empty() {
            p.solo = self.bank;
        }
    }

    fn grid_id(&self) -> egui::Id {
        egui::Id::NULL.with(("step grid", self.clip))
    }

    fn focus_key_available(ctx: &egui::Context) -> bool {
        let map = crate::shortcuts::Keymap::get(ctx);
        !CommandId::ALL
            .iter()
            .any(|&id| map.matches(id, Key::F7, egui::Modifiers::NONE))
    }

    // Pointer, keyboard and beat fill share the same non-destructive write and animation.
    fn paint_pad(&mut self, p: &mut Pattern, lane: u8, step: u8, on: bool, now: f64) {
        let bank = self.bank;
        if on == p.hit(bank, lane, step).is_some() {
            return;
        }
        p.set(bank, lane, step, on.then(Hit::default));
        self.pops
            .retain(|q| !(q.bank == bank && q.lane == lane && q.step == step));
        self.pops.push(PadPop {
            bank,
            lane,
            step,
            on,
            at: now,
        });
    }

    // Stay on this 16-step page. Starting on step 3 gives 3, 7, 11, 15.
    fn fill_steps(&self) -> [u8; 4] {
        [0, 4, 8, 12].map(|offset| self.page * 16 + self.step % 4 + offset)
    }

    fn fill(&mut self, p: &mut Pattern, now: f64) {
        for step in self.fill_steps() {
            self.paint_pad(p, self.lane, step, true, now);
        }
    }

    fn toggle(&mut self, p: &mut Pattern, now: f64) {
        let on = p.hit(self.bank, self.lane, self.step).is_none();
        self.paint_pad(p, self.lane, self.step, on, now);
    }

    fn keyboard(&mut self, ui: &egui::Ui, p: &mut Pattern) {
        if !ui.is_enabled()
            || !modal_focus::shortcuts_allowed(ui.ctx())
            || self.paint.is_some()
            || ui.input(|i| i.pointer.any_down())
        {
            return;
        }
        let id = self.grid_id();
        let activate =
            ui.input(|i| i.has_accesskit_action_request(id, egui::accesskit::Action::Click));
        if activate
            || (ui.input(|i| i.key_pressed(Key::F7) && !i.modifiers.any())
                && Self::focus_key_available(ui.ctx()))
        {
            ui.memory_mut(|m| m.request_focus(id));
        }
        if !ui.memory(|m| m.has_focus(id)) {
            return;
        }
        // Match in event order, so a fast move and hit in the same frame edits
        // the new pad. Space stays with the transport, Tab leaves the whole grid.
        let mut handled = activate;
        ui.input_mut(|input| {
            let now = input.time;
            if activate {
                self.toggle(p, now);
            }
            input.events.retain(|event| {
                let egui::Event::Key {
                    key,
                    pressed: true,
                    repeat,
                    modifiers,
                    ..
                } = event
                else {
                    return true;
                };
                if modifiers.any() && !modifiers.shift_only() {
                    return true;
                }
                let shift = modifiers.shift;
                match key {
                    Key::ArrowLeft | Key::ArrowRight => {
                        let n = if shift { 4 } else { 1 };
                        self.step = if *key == Key::ArrowLeft {
                            self.step.saturating_sub(n)
                        } else {
                            (self.step + n).min(p.length - 1)
                        };
                        self.page = self.step / 16;
                    }
                    Key::ArrowUp | Key::ArrowDown if shift => {
                        if !repeat && let Some(mut h) = p.hit(self.bank, self.lane, self.step) {
                            let delta = if *key == Key::ArrowUp { 8 } else { -8 };
                            h.velocity = h.velocity.saturating_add_signed(delta).clamp(1, 127);
                            p.set(self.bank, self.lane, self.step, Some(h));
                        }
                    }
                    Key::ArrowUp => self.lane = self.lane.saturating_sub(1),
                    Key::ArrowDown => self.lane = (self.lane + 1).min(15),
                    Key::Enter => {
                        if !repeat && !activate {
                            if shift {
                                self.fill(p, now);
                            } else {
                                self.toggle(p, now);
                            }
                        }
                    }
                    _ => return true,
                }
                handled = true;
                false
            });
        });
        if handled {
            // egui queued directional focus travel before App::ui.
            ui.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
            self.reveal_cursor = true;
        }
    }

    fn inspector(
        &mut self,
        ui: &mut egui::Ui,
        p: &mut Pattern,
        labels: &[String; 16],
        edits: &mut FrameEdits,
    ) {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 5.;
            ui.add(
                egui::Label::new(
                    egui::RichText::new(format!(
                        "{} · {:02}",
                        labels[self.lane as usize],
                        self.step + 1
                    ))
                    .color(role::ACCENT),
                )
                .truncate(),
            );
            let hit = p.hit(self.bank, self.lane, self.step);
            if hit.is_some() {
                theme::badge(ui, "Hit", role::ACCENT);
            } else {
                theme::badge(ui, "Rest", palette::TEXT_FAINT);
            }
            let mut h = hit.unwrap_or_default();
            let mut control =
                |ui: &mut egui::Ui, label: &str, value: &mut u8, range, suffix: &str| {
                    ui.weak(label);
                    let r = ui.add(egui::DragValue::new(value).range(range).suffix(suffix));
                    track_slider_undo(&r, &mut edits.gesture, &mut edits.discrete);
                };
            ui.add_enabled_ui(hit.is_some(), |ui| {
                ui.horizontal_wrapped(|ui| {
                    control(ui, "Vel", &mut h.velocity, 1..=127, "");
                    control(ui, "Chance", &mut h.chance, 0..=100, "%");
                    control(ui, "Ratchet", &mut h.repeats, 1..=4, "×");
                    ui.toggle_value(&mut h.accent, "Accent")
                        .on_hover_text("Add 24 velocity");
                });
            });
            if hit.is_some() {
                p.set(self.bank, self.lane, self.step, Some(h));
            }
            control(
                ui,
                "Lane swing",
                &mut p.swing[self.lane as usize],
                0..=75,
                "%",
            );
            let slots = self.fill_steps();
            let vacant = slots.iter().any(|&step| p.hit(self.bank, self.lane, step).is_none());
            let [a, b, c, d] = slots.map(|s| s + 1);
            let room = ui.available_size_before_wrap().x;
            let mut button = egui::Button::new(if room < 95. { "Fill" } else { "Fill every 4" });
            if room >= 190. {
                button = button.shortcut_text("Shift+Enter");
            }
            if ui.add_enabled(vacant, button)
                .on_hover_text(format!(
                    "Fill {} steps {a}, {b}, {c}, {d} on this page. Keeps existing hits.\nShift+Enter in the grid",
                    labels[self.lane as usize]
                ))
                .on_disabled_hover_text("Those four steps already have hits")
                .clicked()
            {
                self.fill(p, ui.input(|i| i.time));
            }
            if ui.available_size_before_wrap().x >= 150. {
                theme::caption(ui, &format!("Steps {a} · {b} · {c} · {d}"));
            }
        });
    }

    fn grid(
        &mut self,
        ui: &mut egui::Ui,
        p: &mut Pattern,
        labels: &[String; 16],
        play: Option<usize>,
        edits: &mut FrameEdits,
    ) {
        let width = ui.available_width();
        let gutter = (width * 0.17).clamp(78., 126.);
        let dx = (width - gutter) / 16.;
        let dy = 28.;
        let (_, rect) = ui.allocate_space(vec2(width, 22. + dy * 16.));
        let r = ui.interact(rect, self.grid_id(), Sense::click_and_drag());
        if r.is_pointer_button_down_on() || r.secondary_clicked() {
            r.request_focus();
        }
        let origin = rect.min + vec2(gutter, 22.);
        let first = self.page * 16;
        let current = play
            .filter(|&n| {
                p.chain
                    .get(n / p.length as usize)
                    .copied()
                    .unwrap_or(p.solo)
                    == self.bank
            })
            .map(|n| (n % p.length as usize) as u8);
        if let Some(pointer) = r.interact_pointer_pos().filter(|pos| rect.contains(*pos)) {
            let local = pointer - origin;
            if local.y >= 0. && local.y < dy * 16. {
                let lane = (local.y / dy) as u8;
                if r.is_pointer_button_down_on() || r.clicked() || r.secondary_clicked() {
                    self.lane = lane;
                }
                if local.x >= 0. && local.x < dx * 16. {
                    let step = first + (local.x / dx) as u8;
                    if r.secondary_clicked() {
                        self.step = step;
                    }
                    if (r.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_down()))
                        || (r.clicked() && self.paint.is_none())
                    {
                        self.step = step;
                        let hit = p.hit(self.bank, lane, step);
                        let (on, prev_lane, prev_step) =
                            self.paint.unwrap_or((hit.is_none(), lane, step));
                        let from = if prev_lane == lane { prev_step } else { step };
                        let now = ui.input(|i| i.time);
                        for col in from.min(step)..=from.max(step) {
                            self.paint_pad(p, lane, col, on, now);
                        }
                        self.paint = Some((on, lane, step));
                    }
                }
            }
        }
        if !ui.input(|i| i.pointer.primary_down()) {
            self.paint = None;
        }
        edits.gesture |= self.paint.is_some();
        let focused = r.has_focus() && modal_focus::shortcuts_allowed(ui.ctx());
        let cursor = Rect::from_min_size(
            origin + vec2((self.step - first) as f32 * dx, self.lane as f32 * dy),
            vec2(dx, dy),
        );
        if (std::mem::take(&mut self.reveal_cursor) || r.gained_focus())
            && focused
            && !r.is_pointer_button_down_on()
        {
            ui.scroll_to_rect(cursor, None);
        }
        // One focus stop, not 256. The accessible toggle follows the edit
        // cursor, never the moving playhead, so playback won't chatter.
        r.widget_info(|| {
            let hit = p.hit(self.bank, self.lane, self.step);
            let state = hit.map_or_else(
                || "off".to_owned(),
                |h| {
                    format!(
                        "on, velocity {}, chance {}%, repeats {}{}",
                        h.velocity,
                        h.chance,
                        h.repeats,
                        if h.accent { ", accent" } else { "" }
                    )
                },
            );
            egui::WidgetInfo::selected(
                egui::Role::Button,
                r.enabled(),
                hit.is_some(),
                format!(
                    "{}, step {} of {}, {state}, bank {}",
                    labels[self.lane as usize],
                    self.step + 1,
                    p.length,
                    BANKS[self.bank as usize].1
                ),
            )
        });
        ui.ctx().accesskit_node_builder(r.id, |node| {
            node.set_description(GRID_KEYS);
            if focused {
                node.set_live(egui::accesskit::Live::Polite);
                node.set_bounds(egui::accesskit::Rect {
                    x0: cursor.left().into(),
                    y0: cursor.top().into(),
                    x1: cursor.right().into(),
                    y1: cursor.bottom().into(),
                });
            }
        });
        let now = ui.input(|i| i.time);
        self.pops
            .retain(|q| now - q.at < f64::from(POP_SECONDS.max(ERASE_SECONDS)));
        if current != self.beat.map(|(step, _)| step) {
            self.beat = current.map(|step| (step, now));
        }
        let beat_flash = self.beat.map_or(0.0, |(_, at)| {
            1.0 - crate::motion::ease_out_cubic(crate::motion::progress(
                ui.ctx(),
                at,
                BEAT_FLASH_SECONDS,
            ))
        });
        let mut ripples = Vec::new();
        let painter = ui.painter();
        let heading = Rect::from_min_size(rect.min, vec2(gutter - 5., 20.));
        let caption = if focused {
            "Grid active"
        } else if Self::focus_key_available(ui.ctx()) {
            "F7  ·  Grid"
        } else {
            "Tab to grid"
        };
        painter.rect_filled(
            heading,
            4.,
            if focused {
                role::PRIMARY_CONTAINER
            } else {
                palette::BG2
            },
        );
        painter.text(
            heading.center(),
            egui::Align2::CENTER_CENTER,
            caption,
            egui::FontId::proportional(12.),
            if focused {
                role::ON_PRIMARY_CONTAINER
            } else {
                palette::TEXT_MUTED
            },
        );
        for col in 0..16u8 {
            let step = first + col;
            let selected = self.step == step && focused;
            if selected {
                painter.rect_filled(
                    Rect::from_min_size(pos2(cursor.left() + 2., rect.top()), vec2(dx - 4., 20.)),
                    4.,
                    role::FOCUS,
                );
            }
            let color = if selected {
                palette::TEXT_ON_LIGHT
            } else if current == Some(step) {
                role::PLAYHEAD
            } else if col % 4 == 0 {
                palette::TEXT
            } else {
                palette::TEXT_FAINT
            };
            painter.text(
                pos2(origin.x + (col as f32 + 0.5) * dx, origin.y - 11.),
                egui::Align2::CENTER_CENTER,
                (step + 1).to_string(),
                egui::FontId::monospace(11.),
                color,
            );
        }
        for lane in 0..16u8 {
            let y = origin.y + lane as f32 * dy;
            let row = Rect::from_min_size(pos2(rect.left(), y), vec2(width, dy));
            if !ui.is_rect_visible(row) {
                continue;
            }
            let tint = [role::ACCENT, role::AUTO_PARAM, role::PLAY, role::SOLO][lane as usize % 4];
            if self.lane == lane {
                painter.rect_filled(
                    row,
                    4.,
                    tint.gamma_multiply(if focused { 0.20 } else { 0.12 }),
                );
                if focused {
                    painter.rect_filled(
                        Rect::from_min_size(row.min + vec2(0., 3.), vec2(3., dy - 6.)),
                        2.,
                        tint,
                    );
                }
            }
            let label = Rect::from_min_size(row.min, vec2(gutter - 3., dy));
            painter
                .with_clip_rect(label.intersect(ui.clip_rect()))
                .text(
                    label.left_center() + vec2(5., 0.),
                    egui::Align2::LEFT_CENTER,
                    &labels[lane as usize],
                    egui::FontId::proportional(12.),
                    if self.lane == lane {
                        tint
                    } else {
                        palette::TEXT
                    },
                );
            for col in 0..16u8 {
                let step = first + col;
                let x = origin.x + col as f32 * dx;
                let pad = Rect::from_min_size(pos2(x, y), vec2(dx, dy)).shrink2(vec2(2., 3.));
                let base = if col / 4 % 2 == 0 {
                    palette::BG3
                } else {
                    palette::BG2
                };
                let base = if focused && self.step == step {
                    theme::mix(base, role::FOCUS, 0.16)
                } else {
                    base
                };
                painter.rect_filled(pad, 4., base);
                let pop = self
                    .pops
                    .iter()
                    .find(|q| q.bank == self.bank && q.lane == lane && q.step == step)
                    .map(|q| {
                        let seconds = if q.on { POP_SECONDS } else { ERASE_SECONDS };
                        let t = crate::motion::progress(ui.ctx(), q.at, seconds);
                        (q.on, t * seconds)
                    });
                if let Some(h) = p.hit(self.bank, lane, step) {
                    // A pad switched on pops in: the face springs from small to just
                    // past full size, a bright rim fades, and a ring leaves the pad.
                    let (scale, rim) = match pop {
                        Some((true, elapsed)) => {
                            let grow = (elapsed / POP_SCALE_SECONDS).min(1.0);
                            let fade = (elapsed / POP_RIM_SECONDS).min(1.0);
                            ripples.push((pad, tint, elapsed / POP_SECONDS));
                            (
                                0.72 + 0.28 * crate::motion::ease_out_back(grow),
                                1.0 - crate::motion::ease_out_cubic(fade),
                            )
                        }
                        _ => (1.0, 0.0),
                    };
                    let hit_flash = if current == Some(step) {
                        beat_flash
                    } else {
                        0.0
                    };
                    let face = Rect::from_center_size(pad.center(), pad.size() * scale);
                    let brighten = (0.45 * rim).max(0.3 * hit_flash);
                    for rep in 0..h.repeats {
                        let w = face.width() / h.repeats as f32;
                        let bar = Rect::from_min_size(
                            face.min + vec2(w * rep as f32, 0.),
                            vec2((w - 1.).max(1.), face.height()),
                        );
                        let fill = tint.gamma_multiply(0.28 + 0.72 * h.velocity as f32 / 127.);
                        painter.rect_filled(bar, 3., theme::lighten(fill, brighten));
                        if h.chance < 100 {
                            painter.rect_filled(
                                Rect::from_min_size(
                                    bar.left_bottom() - vec2(0., 4.),
                                    vec2(w * (100 - h.chance) as f32 / 100., 4.),
                                ),
                                1.,
                                palette::BG0,
                            );
                        }
                    }
                    let edge = rim.max(hit_flash * 0.8);
                    if edge > 0.0 {
                        painter.rect_stroke(
                            face,
                            4.,
                            egui::Stroke::new(1.5, theme::lighten(tint, 0.6).gamma_multiply(edge)),
                            egui::StrokeKind::Inside,
                        );
                    }
                    if h.accent {
                        painter.circle_filled(face.center(), 2.5, theme::palette::HIGHLIGHT);
                    }
                } else if let Some((false, elapsed)) = pop {
                    // An erased pad goes out: its light shrinks toward the center.
                    let k = crate::motion::ease_out_cubic((elapsed / ERASE_SECONDS).min(1.0));
                    if k < 1.0 {
                        painter.rect_filled(
                            Rect::from_center_size(pad.center(), pad.size() * (1.0 - 0.45 * k)),
                            3.,
                            tint.gamma_multiply(0.6 * (1.0 - k)),
                        );
                    }
                }
                let selected = self.lane == lane && self.step == step;
                if selected && focused {
                    painter.rect_stroke(
                        pad.expand(1.5),
                        5.,
                        egui::Stroke::new(1.5, role::FOCUS),
                        egui::StrokeKind::Outside,
                    );
                    painter.rect_stroke(
                        pad,
                        4.,
                        egui::Stroke::new(1.5, palette::BG0),
                        egui::StrokeKind::Outside,
                    );
                }
                if selected
                    || current == Some(step)
                    || r.hover_pos().is_some_and(|pos| pad.contains(pos))
                {
                    painter.rect_stroke(
                        pad,
                        4.,
                        egui::Stroke::new(
                            if selected { 2. } else { 1. },
                            if current == Some(step) {
                                role::PLAYHEAD
                            } else {
                                palette::TEXT
                            },
                        ),
                        egui::StrokeKind::Inside,
                    );
                }
            }
        }
        // Rings go last so a neighbouring pad never paints over one.
        for (pad, tint, t) in ripples {
            crate::motion::paint_ripple(painter, pad, 4.0, 6.0, tint, t);
        }
        r.on_hover_ui(|ui| {
            ui.label("Drag to paint or erase · right-click to select a step without changing it");
            ui.label(GRID_KEYS);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_drum_track_always_makes_a_new_drums_track_with_a_pattern() {
        let mut app = DawApp::new();
        app.new_drum_track();
        app.new_drum_track();
        let drums: Vec<_> = app
            .project
            .tracks
            .iter()
            .filter(|t| {
                t.clap_instrument
                    .as_ref()
                    .is_some_and(|c| c.plugin_id == daw_plugins::DRUMS_ID)
            })
            .collect();
        assert_eq!(drums.len(), 2, "a second Drum Track is a new track");
        assert!(
            drums
                .iter()
                .all(|t| t.clips.iter().any(|c| c.pattern.is_some()))
        );
        let (tid, _) = app.pattern_target().expect("the new pattern is selected");
        assert_eq!(Some(tid), drums.last().map(|t| t.id));
        assert!(app.undo.history.can_undo());
    }

    #[test]
    fn a_new_pattern_at_the_loop_start_repeats_through_the_loop() {
        let mut app = DawApp::new();
        let ctx = egui::Context::default();
        app.project.transport.loop_region =
            daw_core::LoopRegion::bars(0, 4, daw_core::TimeSignature::FOUR_FOUR, true);
        app.run_command(CommandId::NewPattern, &ctx, 0.);
        let (tid, cid) = app.pattern_target().expect("pattern selected");
        let clip = app.project.clip(tid, cid).unwrap();
        let bar = app.project.signature_map().shift_bars(0, 1);
        assert!(clip.looped);
        assert_eq!(clip.loop_cycle_ticks(), bar, "one-bar cycle");
        assert_eq!(clip.length_ticks, 4 * bar, "fills the four-bar loop");
    }

    #[test]
    fn creating_and_converting_patterns_preserves_existing_tracks_and_is_undoable() {
        let mut app = DawApp::new();
        let ctx = egui::Context::default();
        let tracks = app.project.tracks.clone();
        app.run_command(CommandId::NewPattern, &ctx, 0.);
        let (t, c) = app.pattern_target().unwrap();
        assert_eq!(app.drum_track(), Some(t));
        assert_eq!(app.project.tracks[..tracks.len()], tracks);
        app.run_command(CommandId::NewPattern, &ctx, 0.);
        assert_eq!(app.project.tracks.len(), tracks.len() + 1);
        assert_eq!(app.project.track(t).unwrap().clips.len(), 2);
        app.perform_undo(0.);
        app.selected_track_id = Some(t);
        app.selected_clip = Some(SelectedClip::Midi(c));
        let mut p = Pattern::default();
        p.set(0, 0, 0, Some(Hit::default()));
        assert!(app.project.update_pattern(t, c, p));
        let before = app.project.clip(t, c).unwrap().clone();
        assert!(!app.command_enabled(CommandId::ClearClip, &ctx));
        app.run_command(CommandId::ConvertPattern, &ctx, 0.);
        assert_eq!(app.project.clip(t, c).unwrap().notes, before.notes);
        assert!(app.pattern_target().is_none());
        app.perform_undo(0.);
        assert_eq!(app.project.clip(t, c).unwrap(), &before);
    }

    #[test]
    fn workspace_grid_click_and_conversion_each_create_one_undo_step() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut app = DawApp::new();
        app.apply_capture_scenario(crate::capture::Scenario::Steps);
        let (track, clip) = app.pattern_target().unwrap();
        let original = app.project.clip(track, clip).unwrap().clone();
        let mut frame = eframe::Frame::_new_kittest();
        let mut draw = |app: &mut DawApp, events| {
            let raw = egui::RawInput {
                events,
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1280., 800.))),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| eframe::App::ui(app, ui, &mut frame));
            out.textures_delta.clear();
            out.shapes
        };
        draw(&mut app, vec![]);
        let shapes = draw(&mut app, vec![]);
        let locate = |label: &str| {
            shapes
                .iter()
                .rev()
                .find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.text() == label => {
                        Some(t.visual_bounding_rect().center())
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing {label}"))
        };
        let mut click = |app: &mut DawApp, pos| {
            for pressed in [true, false] {
                draw(
                    app,
                    vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            pressed,
                            button: egui::PointerButton::Primary,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                );
            }
        };
        let history = app.undo.history.undo_len();
        click(&mut app, pos2(locate("2").x, locate("Kick").y));
        let edited = app.project.clip(track, clip).unwrap().clone();
        assert_eq!(edited.notes.len(), original.notes.len() + 1);
        assert_eq!(app.undo.history.undo_len(), history + 1);
        click(&mut app, locate("To MIDI"));
        assert!(app.pattern_target().is_none());
        assert_eq!(app.undo.history.undo_len(), history + 2);
        app.perform_undo(0.);
        assert_eq!(app.project.clip(track, clip).unwrap(), &edited);
        app.perform_undo(0.);
        assert_eq!(app.project.clip(track, clip).unwrap(), &original);
    }

    #[test]
    fn keyboard_authors_a_beat_across_pages_and_undo_keeps_the_cursor() {
        use egui::{Event, Modifiers as M, accesskit};

        let ctx = egui::Context::default();
        theme::install(&ctx);
        ctx.enable_accesskit();
        let mut app = DawApp::new();
        app.apply_capture_scenario(crate::capture::Scenario::Steps);
        let (t, c) = app.pattern_target().unwrap();
        let mut p = Pattern::default();
        p.length = 32;
        p.solo = 1;
        // The existing accented hit is not replaced by a fill.
        p.set(
            1,
            0,
            24,
            Some(Hit {
                velocity: 63,
                accent: true,
                ..Default::default()
            }),
        );
        assert!(app.project.update_pattern(t, c, p.clone()));
        let mut frame = eframe::Frame::_new_kittest();
        let mut draw = |app: &mut DawApp, events| {
            let raw = egui::RawInput {
                events,
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1280., 800.))),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| eframe::App::ui(app, ui, &mut frame));
            out.textures_delta.clear();
            out.platform_output.accesskit_update.unwrap()
        };
        let key = |key, modifiers| {
            [true, false]
                .map(|pressed| Event::Key {
                    key,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers,
                })
                .to_vec()
        };
        draw(&mut app, vec![]);
        draw(&mut app, vec![]);
        let id = app.step_editor.grid_id().accesskit_id();
        let history = app.undo.history.undo_len();
        assert_eq!(draw(&mut app, key(Key::F7, M::NONE)).focus, id);
        for _ in 0..4 {
            assert_eq!(draw(&mut app, key(Key::ArrowRight, M::SHIFT)).focus, id);
        }
        assert_eq!(app.undo.history.undo_len(), history);
        let tree = draw(&mut app, key(Key::Enter, M::SHIFT));
        let node = &tree.nodes.iter().find(|(node, _)| *node == id).unwrap().1;
        assert_eq!(node.toggled(), Some(accesskit::Toggled::True));
        assert_eq!(node.live(), Some(accesskit::Live::Polite));
        assert!(
            node.label()
                .unwrap()
                .contains("Kick, step 17 of 32, on, velocity 96")
        );
        let mut filled = p.clone();
        for step in [16, 20, 28] {
            filled.set(1, 0, step, Some(Hit::default()));
        }
        let clip = |app: &DawApp| app.project.clip(t, c).unwrap().clone();
        assert_eq!(clip(&app).pattern.as_deref(), Some(&filled));
        assert_eq!(clip(&app).notes.len(), 4);
        assert!(clip(&app).pattern_in_sync());
        draw(&mut app, key(Key::Enter, M::SHIFT));
        assert_eq!(app.undo.history.undo_len(), history + 1, "idempotent fill");
        assert_eq!(draw(&mut app, key(Key::Z, M::COMMAND)).focus, id);
        assert_eq!(clip(&app).pattern.as_deref(), Some(&p));
        let v = &app.step_editor;
        assert_eq!((v.bank, v.page, v.step), (1, 1, 16));

        let mut fast = key(Key::ArrowDown, M::NONE);
        fast.extend(key(Key::ArrowRight, M::NONE));
        fast.extend(key(Key::Enter, M::NONE));
        draw(&mut app, fast);
        draw(&mut app, key(Key::ArrowUp, M::SHIFT));
        assert_eq!(
            clip(&app).pattern.unwrap().hit(1, 1, 17).unwrap().velocity,
            104
        );
        // An assistive technology can operate the same toggle without pointer coordinates.
        let tree = draw(
            &mut app,
            vec![Event::AccessKitActionRequest(accesskit::ActionRequest {
                target_tree: accesskit::TreeId::ROOT,
                target_node: id,
                action: accesskit::Action::Click,
                data: None,
            })],
        );
        let node = &tree.nodes.iter().find(|(node, _)| *node == id).unwrap().1;
        assert!(node.label().unwrap().contains("Snare, step 18 of 32, off"));
        assert_eq!(clip(&app).pattern.as_deref(), Some(&p));
        assert!(!app.project.transport.playing);
        app.project.transport.playing = true;
        draw(&mut app, key(Key::ArrowLeft, M::NONE));
        assert!(app.project.transport.playing);
        assert_eq!(app.step_editor.beat.map(|b| b.0), Some(0));
        assert_eq!(app.step_editor.step, 16);
        let mut held = key(Key::Enter, M::NONE);
        held.pop(); // no release: the next press is a repeat
        draw(&mut app, held);
        let once = clip(&app);
        assert!(once.pattern.as_ref().unwrap().hit(1, 1, 16).is_some());
        draw(&mut app, key(Key::Enter, M::NONE));
        assert_eq!(clip(&app), once, "ignore key repeat");
        draw(&mut app, key(Key::Enter, M::NONE));
        assert_eq!(clip(&app).pattern.as_deref(), Some(&p));
        assert_ne!(draw(&mut app, key(Key::Tab, M::NONE)).focus, id);
        app.layout.show_audio_settings = true;
        draw(&mut app, key(Key::F7, M::NONE));
        draw(&mut app, key(Key::Enter, M::NONE));
        assert_eq!(clip(&app).pattern.as_deref(), Some(&p), "dialog owns keys");
    }

    #[test]
    fn dragging_across_the_grid_paints_and_erases_intermediate_cells() {
        let ctx = egui::Context::default();
        let mut view = StepEditor::default();
        let mut p = Pattern::default();
        let labels = std::array::from_fn(|_| "Pad".to_owned());
        let mut draw = |p: &mut Pattern, x, down: Option<bool>| {
            let pos = pos2(x, 36.);
            let mut events = vec![egui::Event::PointerMoved(pos)];
            if let Some(pressed) = down {
                events.push(egui::Event::PointerButton {
                    pos,
                    pressed,
                    button: egui::PointerButton::Primary,
                    modifiers: egui::Modifiers::NONE,
                });
            }
            let raw = egui::RawInput {
                events,
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(766., 520.))),
                ..Default::default()
            };
            let mut edits = FrameEdits::default();
            ctx.run_ui(raw, |ui| view.grid(ui, p, &labels, None, &mut edits))
                .textures_delta
                .clear();
            edits.gesture
        };
        draw(&mut p, 146., None);
        for on in [true, false] {
            assert!(draw(&mut p, 146., Some(true)));
            assert!(draw(&mut p, 266., None));
            assert!(!draw(&mut p, 266., Some(false)));
            for col in 0..4 {
                assert_eq!(p.hit(0, 0, col).is_some(), on);
            }
            assert!(p.hit(0, 0, 4).is_none());
        }
    }

    #[test]
    fn painted_pads_pop_once_then_go_idle() {
        for reduced in [false, true] {
            let ctx = egui::Context::default();
            crate::theme::install(&ctx);
            crate::theme::set_reduced_motion(&ctx, reduced);
            let mut view = StepEditor::default();
            let mut p = Pattern::default();
            let labels = std::array::from_fn(|_| "Pad".to_owned());
            let mut time = 0.0;
            let mut draw = |view: &mut StepEditor, p: &mut Pattern, x, down: Option<bool>| {
                time += 1.0 / 60.0;
                let pos = pos2(x, 36.);
                // A negative x moves the pointer off the window.
                let mut events = if x < 0. {
                    vec![egui::Event::PointerGone]
                } else {
                    vec![egui::Event::PointerMoved(pos)]
                };
                if let Some(pressed) = down {
                    events.push(egui::Event::PointerButton {
                        pos,
                        pressed,
                        button: egui::PointerButton::Primary,
                        modifiers: egui::Modifiers::NONE,
                    });
                }
                let raw = egui::RawInput {
                    events,
                    time: Some(time),
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(766., 520.))),
                    ..Default::default()
                };
                let mut edits = FrameEdits::default();
                ctx.run_ui(raw, |ui| view.grid(ui, p, &labels, None, &mut edits))
                    .textures_delta
                    .clear();
                // Frames asked for by the pad animations (egui adds its own for input).
                ctx.repaint_causes()
                    .iter()
                    .any(|c| c.file.ends_with("motion.rs"))
            };
            draw(&mut view, &mut p, 146., None);
            draw(&mut view, &mut p, 146., Some(true));
            let animating = draw(&mut view, &mut p, 266., None);
            draw(&mut view, &mut p, 266., Some(false));
            assert_eq!(view.pops.len(), 4, "one pop per painted pad");
            assert!(view.pops.iter().all(|q| q.on && q.lane == 0));
            assert_eq!(animating, !reduced, "pops animate unless motion is reduced");
            let mut still = true;
            for _ in 0..30 {
                still = draw(&mut view, &mut p, -50., None);
            }
            assert!(!still, "idle once every pop has played");
            assert!(view.pops.is_empty());
            // Erasing records its own, shorter fade.
            draw(&mut view, &mut p, 146., Some(true));
            draw(&mut view, &mut p, 146., Some(false));
            assert!(view.pops.iter().any(|q| !q.on && q.step == 0));
            assert!(p.hit(0, 0, 0).is_none());
        }
    }
}

#[test]
fn variation_preserves_hidden_hits_and_refuses_full_banks() {
    let mut p = Pattern::default();
    p.set(0, 0, 0, Some(Hit::default()));
    p.set(1, 0, 63, Some(Hit::default()));
    assert_eq!(split_last(&mut p, 4), Some(2));
    assert_eq!(p.chain, [0, 0, 0, 2]);
    assert_eq!(p.hit(2, 0, 0), p.hit(0, 0, 0));
    p.chain.clear();
    p.set(3, 0, 0, Some(Hit::default()));
    let before = p.clone();
    assert_eq!(split_last(&mut p, 4), None);
    assert_eq!(p, before);
}
