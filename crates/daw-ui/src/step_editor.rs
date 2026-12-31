//! Clip-local step sequencer. Only view state lives here. The pattern and the
//! MIDI take it produces are committed together through the normal frame undo.
use super::*;
use crate::app_state::Panes;
use crate::theme::{palette, role};
#[cfg(test)]
use daw_core::steps::MAX_NUDGE;
use daw_core::steps::{Hit, MAX_CHAIN, PITCHES, Pattern, StepGrid, TICKS};
use egui::{Key, Rect, Sense, pos2, vec2};

/// The hit colour for a drum lane, shared by this editor and Pattern Desk's
/// rack so one pattern looks the same in both.
pub(crate) fn lane_tint(lane: usize) -> egui::Color32 {
    use crate::theme::track;
    // By family, so a glance finds the kick, the backbeat, the hats and the fills.
    // The order is the drum map's: see `lane_names`.
    [
        track::SKY,        // Kick
        track::ROSE,       // Snare
        track::EMERALD,    // Closed hat
        track::LIME,       // Open hat
        track::VIOLET,     // Clap
        track::STEEL,      // Rim
        track::PERIWINKLE, // Low tom
        role::SOLO,        // Crash
        role::LOOP,        // Ride
        track::PERIWINKLE, // Toms
        track::PERIWINKLE,
        track::PERIWINKLE,
        track::PERIWINKLE,
        track::PERIWINKLE,
        track::ROSE, // Electric snare
        track::SAGE, // Pedal hat
    ][lane % 16]
}

const BANKS: [(u8, &str); 4] = [(0, "A"), (1, "B"), (2, "C"), (3, "D")];
const GRID_KEYS: &str = "Arrows move · Enter toggles · Shift+Enter fills every fourth step on this page\nShift+Left/Right jumps four steps · Shift+Up/Down adjusts velocity\nAlt+Left/Right moves the hit early or late (add Shift for one tick) · Tab leaves the grid";
/// Alt+Left/Right moves a hit this many ticks; Alt+Shift moves it one.
const NUDGE_KEY_TICKS: i16 = 10;

// The look of a step, shared with the Rack in Patterns so that a beat reads the same
// in both: the same names, numbers, accents and lit row.

/// How strongly the row being edited is lit in its lane's color.
pub(crate) const PICKED_ROW: f32 = 0.12;
/// How strongly the repeats of a short lane show the hit they repeat.
pub(crate) const ECHO: f32 = 0.22;

/// An empty pad. Beats alternate, so the eye finds the fourth one.
pub(crate) fn pad_base(beat: u8) -> egui::Color32 {
    if beat.is_multiple_of(2) {
        palette::bg3()
    } else {
        palette::bg2()
    }
}

/// The number above column `col`: beats are brighter and the playing step is lit.
pub(crate) fn number_ink(col: u8, playing: bool) -> egui::Color32 {
    if playing {
        role::PLAYHEAD
    } else if col.is_multiple_of(4) {
        palette::text()
    } else {
        palette::text_faint()
    }
}

/// A hit's face: its lane's color, stronger the harder it is played, split into its
/// repeats, with a dark foot for the chance that it stays silent.
pub(crate) fn paint_hit(painter: &egui::Painter, face: Rect, lane: usize, h: Hit, brighten: f32) {
    let fill = lane_tint(lane).gamma_multiply(0.28 + 0.72 * h.velocity as f32 / 127.);
    for rep in 0..h.repeats {
        let w = face.width() / h.repeats as f32;
        let bar = Rect::from_min_size(
            face.min + vec2(w * rep as f32, 0.),
            vec2((w - 1.).max(1.), face.height()),
        );
        painter.rect_filled(bar, 3., theme::lighten(fill, brighten));
        if h.chance < 100 {
            painter.rect_filled(
                Rect::from_min_size(
                    bar.left_bottom() - vec2(0., 4.),
                    vec2(w * (100 - h.chance) as f32 / 100., 4.),
                ),
                1.,
                palette::bg0(),
            );
        }
    }
}

/// What a hit carries besides its velocity: a dot for an accent, and for a hit off the
/// grid a line from the pad's center toward where it plays, at most half the pad's width.
pub(crate) fn paint_marks(painter: &egui::Painter, face: Rect, h: Hit, max_nudge: i16) {
    if h.accent {
        paint_accent(painter, face.center());
    }
    if h.nudge != 0 {
        let reach = face.width() / 2. - 2.;
        let y = face.top() + 3.;
        let x = face.center().x + reach * f32::from(h.nudge) / f32::from(max_nudge);
        painter.line_segment(
            [pos2(face.center().x, y), pos2(x, y)],
            egui::Stroke::new(2., palette::HIGHLIGHT),
        );
        painter.circle_filled(pos2(x, y), 2., palette::HIGHLIGHT);
    }
}

pub(crate) fn paint_accent(painter: &egui::Painter, at: egui::Pos2) {
    painter.circle_filled(at, 2.5, palette::HIGHLIGHT);
}

/// The grid and the velocity lane share these columns: name gutter, step width.
fn columns(width: f32) -> (f32, f32) {
    let gutter = (width * 0.17).clamp(78., 126.);
    (gutter, (width - gutter) / 16.)
}

/// A shorter velocity lane on a short panel, so the grid keeps its rows.
pub(crate) fn lane_height(available: f32) -> f32 {
    if available < 300. { 46. } else { 66. }
}

/// Lane height to velocity, 1 at the bottom and 127 at the top.
pub(crate) fn velocity_at(plot: Rect, y: f32) -> u8 {
    (((plot.bottom() - y) / plot.height() * 126.).round() + 1.).clamp(1., 127.) as u8
}

/// "12 ticks late · 6.3 ms" for the inspector and screen readers.
fn describe_nudge(nudge: i16, ms_per_tick: f64) -> String {
    if nudge == 0 {
        return "on the grid".to_owned();
    }
    let ms = f64::from(nudge.unsigned_abs()) * ms_per_tick;
    format!(
        "{} tick{} {} · {ms:.1} ms",
        nudge.unsigned_abs(),
        if nudge.abs() == 1 { "" } else { "s" },
        if nudge < 0 { "early" } else { "late" }
    )
}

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
    /// Accent Press in progress: the last step and velocity the stroke set.
    press: Option<(u8, u8)>,
    reveal_cursor: bool,
    /// A compact window opens a new pattern full-height until the user chooses Split.
    expanded: bool,
    /// Open this selected clip below the arrangement, even on a compact screen.
    split_on_open: Option<(u64, u64)>,
    // Compare before re-rendering. A dense 16-slot chain can contain 65,536 notes.
    verified: Option<daw_core::Clip>,
    /// Pads changed recently, for their pop or fade.
    pops: Vec<PadPop>,
    /// The step the playhead entered last, and when, for the trigger flash.
    beat: Option<(u8, f64)>,
    /// Another variation shown faintly behind this one.
    ghost: Option<u8>,
    /// The selected drum should take the previous or next sample in its folder.
    swap: Option<bool>,
    /// A pad to start on when this clip opens.
    cursor_request: Option<((u64, u64), u8, u8)>,
    /// Where the velocity lane's plot was drawn last frame (test pointers).
    #[cfg(test)]
    lane_plot: Option<Rect>,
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

/// Steps of `lane` on one 16-sixteenth page.
fn per_page(p: &Pattern, lane: u8) -> u8 {
    p.grid(lane).per_page()
}

/// The step on `to`'s grid that starts closest before `step` on `from`'s grid.
/// What the step lanes are called, here and in Patterns: a Drum Rack's own
/// pad names, otherwise the piano roll's drum names.
pub(super) fn lane_names(pads: Option<&[String; 16]>) -> [String; 16] {
    PITCHES.map(|pitch| match pads {
        Some(pads) => {
            let pad = usize::from(pitch - 36);
            if pads[pad].is_empty() {
                format!("Pad {}", pad + 1)
            } else {
                pads[pad].clone()
            }
        }
        None => piano_roll::drum_pad_name(pitch).to_owned(),
    })
}

fn regrid_step(p: &Pattern, from: u8, to: u8, step: u8) -> u8 {
    let tick = u64::from(step) * p.grid(from).ticks();
    let moved = (tick / p.grid(to).ticks()).min(u64::from(p.lane_loop(to).saturating_sub(1)));
    moved as u8
}

/// The audio file before or after `path` in its folder by name, wrapping round.
fn neighbour_sample(path: &std::path::Path, next: bool) -> Option<std::path::PathBuf> {
    let name = |p: &std::path::Path| p.file_name().map(|n| n.to_string_lossy().to_lowercase());
    let mut files: Vec<_> = std::fs::read_dir(path.parent()?)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|p| {
            p.extension().is_some_and(|e| {
                ["wav", "flac", "mp3", "ogg"]
                    .iter()
                    .any(|a| e.eq_ignore_ascii_case(a))
            })
        })
        .collect();
    files.sort_by_cached_key(|p| name(p));
    let here = name(path);
    // The sample itself may have been moved: carry on from where it was.
    let at = files.partition_point(|p| name(p) < here);
    let found = files.get(at).is_some_and(|p| name(p) == here);
    let len = files.len();
    let pick = match (next, found) {
        _ if len == 0 || (len == 1 && found) => return None,
        (true, true) => at + 1,
        (true, false) => at,
        (false, _) => at + len - 1,
    };
    Some(files.swap_remove(pick % len))
}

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
        !self.edits.dragging()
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

    /// Puts the previous or next audio file beside drum rack `pad`'s sample on
    /// it. The new sound is decoded off the UI thread, so playback carries on.
    pub(crate) fn swap_pad_sample(&mut self, track: u64, pad: usize, next: bool, ui_time: f64) {
        let sample = self
            .project
            .track(track)
            .and_then(|t| t.clap_instrument.as_ref())
            .and_then(|c| daw_engine::sample_refs::pad_sample_ref(&c.state_blob, pad));
        let Some(sample) = sample else {
            self.set_status(
                "This pad has no sample file. Load one in the Drum Rack first",
                true,
                ui_time,
            );
            return;
        };
        match neighbour_sample(std::path::Path::new(&sample.path), next) {
            Some(path) => self.load_drum_pad_sample(track, pad, path, ui_time),
            None => self.set_status("No other samples in this pad's folder", true, ui_time),
        }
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
        let compact = modal_focus::compact(ui.ctx());
        let expanded = !self.timeline_visible(compact);
        let view = &mut self.step_editor;
        if view.clip != Some((tid, cid)) {
            let (lane, step) = view
                .cursor_request
                .filter(|(clip, ..)| *clip == (tid, cid))
                .map_or((0, 0), |(_, lane, step)| {
                    (lane, step.min(source.lane_loop(lane) - 1))
                });
            *view = StepEditor {
                clip: Some((tid, cid)),
                expanded: view.expanded((tid, cid), compact),
                bank: source.chain.first().copied().unwrap_or(source.solo),
                lane,
                step,
                page: step / source.grid(lane).per_page(),
                ..Default::default()
            };
        }
        if view.verified.as_ref() != Some(clip) && !clip.pattern_in_sync() {
            if expanded && ui.button("Show arrangement").clicked() {
                self.set_panes(Panes::Split);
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
            .map(|c| daw_engine::sample_refs::pad_metas(&c.state_blob).map(|p| p.name));
        let labels = lane_names(names.as_ref());
        if view.verified.as_ref() != Some(clip) {
            view.verified = Some(clip.clone());
        }
        if source.chain.is_empty() {
            view.bank = source.solo;
        }
        let tick = self.transport.display_tick();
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
        let span = if (bars - 1.).abs() < 0.0001 {
            "1 bar".to_owned()
        } else {
            format!("{} bars", (bars * 100.).round() / 100.)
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
        let summary = format!(
            "{}{span} · {scope}{playing}",
            if p.chain.is_empty() { "" } else { "Chain · " }
        );
        // A pattern looped over whole bars can end on a variation of its own.
        let unique = (clip.looped
            && p.chain.is_empty()
            && exact
            && (2..=MAX_CHAIN as u64).contains(&repeats)
            && meter.bar_tick(meter.bar_index(start_tick)) == start_tick
            && (1..=repeats)
                .all(|i| meter.shift_bars(start_tick, i as i64) == start_tick + i * duration))
        .then_some(repeats as usize);
        let ms_per_tick =
            60_000. / (self.project.tempo_map().bpm_at_tick(start_tick) * f64::from(daw_core::PPQ));
        let (convert, loop_clicked, toggle_layout) =
            view.toolbar(ui, p, play, loop_active, expanded, &summary, unique);
        view.keyboard(ui, p);
        view.inspector(ui, p, &labels, names.is_some(), ms_per_tick, edits);
        // The velocity lane stays in view under the grid; the grid scrolls.
        let lane = lane_height(ui.available_height());
        let room = ui.available_height() - lane - ui.spacing().item_spacing.y;
        // A compact split can leave less than three rows after the inspector
        // wraps. Scroll those rows instead of pushing velocity below the pane.
        let minimum = 22. + 28. * if expanded { 3. } else { 1. };
        egui::ScrollArea::vertical()
            .id_salt(("steps", tid, cid))
            .min_scrolled_height(minimum)
            .max_height(room.max(minimum))
            .show(ui, |ui| view.grid(ui, p, &labels, play, edits));
        view.velocity_lane(ui, p, &labels, lane, edits);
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
            self.edits.queue_sync(edit::Sync::SEQUENCE);
        }
        if toggle_layout {
            self.set_panes(if expanded {
                Panes::Split
            } else {
                Panes::Editor
            });
        }
        if let Some(next) = self.step_editor.swap.take() {
            let pad = usize::from(PITCHES[usize::from(self.step_editor.lane)] - 36);
            self.swap_pad_sample(tid, pad, next, ui.input(|i| i.time));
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
    /// Puts the cursor on one pad when `clip` next opens (screenshot
    /// scenarios). Opening still expands the editor on a compact window.
    pub(super) fn select(&mut self, clip: (u64, u64), lane: u8, step: u8) {
        *self = StepEditor {
            cursor_request: Some((clip, lane.min(15), step.min(63))),
            ..Default::default()
        };
    }

    pub(super) fn show_arrangement_for(&mut self, target: (u64, u64)) {
        if self.clip == Some(target) {
            self.expanded = false;
        } else {
            self.split_on_open = Some(target);
        }
    }

    pub(super) fn expanded(&self, target: (u64, u64), compact: bool) -> bool {
        if self.clip == Some(target) {
            self.expanded
        } else {
            compact && self.split_on_open != Some(target)
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn toolbar(
        &mut self,
        ui: &mut egui::Ui,
        p: &mut Pattern,
        play: Option<usize>,
        loop_active: bool,
        expanded: bool,
        summary: &str,
        unique: Option<usize>,
    ) -> (bool, bool, bool) {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.;
            ui.label(theme::heading("Steps"));
            let toggle_layout = ui
                .button(if expanded { "Show arrangement" } else { "Expand" })
                .clicked();
            self.pages(ui, p);
            ui.separator();
            self.banks(ui, p, play);
            let loop_clicked = ui
                .selectable_label(loop_active, "Loop")
                .on_hover_text("Loop the transport over this pattern")
                .clicked();
            let mut convert = false;
            theme::menu_button(ui, theme::Button::new("More"), |ui| {
                ui.set_min_width(180.);
                self.copy_menu(ui, p);
                self.ghost_menu(ui);
                if ui
                    .button("Reroll")
                    .on_hover_text(
                        "Generate a new repeatable take for steps below 100% chance",
                    )
                    .clicked()
                {
                    p.seed = p.seed.wrapping_add(1);
                }
                ui.separator();
                convert = ui
                    .button("To MIDI")
                    .on_hover_text("Keep the rendered notes and open the piano roll. Undo restores all variations.")
                    .clicked();
                if convert {
                    ui.close();
                }
                ui.menu_button("Grid keys", |ui| {
                    ui.label(GRID_KEYS);
                });
            });
            // While one is on, the way to change it stays in sight.
            if self.ghost.is_some_and(|ghost| ghost != self.bank) {
                self.ghost_menu(ui);
            }
            if let Some(repeats) = unique
                && ui
                    .add_enabled(
                        free_bank(p).is_some(),
                        egui::Button::new("Make last bar unique"),
                    )
                    .on_disabled_hover_text(
                        "All banks are in use. Duplicate the clip before editing a variation.",
                    )
                    .clicked()
                && let Some(bank) = split_last(p, repeats)
            {
                self.bank = bank;
            }
            ui.weak(summary);
            (convert, loop_clicked, toggle_layout)
        })
        .inner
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
        self.step = self.step.min(p.lane_loop(self.lane) - 1);
        let per = per_page(p, self.lane);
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
                    self.step = page * per + self.step % per;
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

    fn copy_menu(&mut self, ui: &mut egui::Ui, p: &mut Pattern) {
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
    }

    fn ghost_menu(&mut self, ui: &mut egui::Ui) {
        let ghost = self.ghost.filter(|&g| g != self.bank);
        let title = ghost.map_or("Ghost".to_owned(), |g| {
            format!("Ghost {}", BANKS[g as usize].1)
        });
        ui.menu_button(title, |ui| {
            ui.weak("Outline another variation's hits behind this one");
            for (v, name) in BANKS {
                if ui
                    .add_enabled(
                        v != self.bank,
                        egui::Button::selectable(ghost == Some(v), name),
                    )
                    .clicked()
                {
                    self.ghost = (ghost != Some(v)).then_some(v);
                    ui.close();
                }
            }
        });
    }

    fn chain_menu(&self, ui: &mut egui::Ui, p: &mut Pattern) {
        ui.weak("Append a variation in playback order");
        ui.horizontal(|ui| {
            for (v, name) in BANKS {
                if ui
                    .add_enabled(
                        p.chain.len() < MAX_CHAIN,
                        crate::theme::Button::new(name).with_icon(crate::theme::Icon::Plus),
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

    // Stay on this page, one hit per beat. On 1/16 starting on step 3 gives
    // 3, 7, 11, 15; triplet and 32nd lanes keep the same place in each beat.
    fn fill_steps(&self, p: &Pattern) -> Vec<u8> {
        let per = per_page(p, self.lane);
        let beat = per / 4;
        (0..4)
            .map(|n| self.page * per + self.step % beat + n * beat)
            .filter(|&step| step < p.lane_loop(self.lane))
            .collect()
    }

    fn fill(&mut self, p: &mut Pattern, now: f64) {
        for step in self.fill_steps(p) {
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
            || self.press.is_some()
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
                let alt_only =
                    modifiers.alt && !modifiers.ctrl && !modifiers.command && !modifiers.mac_cmd;
                if alt_only && matches!(key, Key::ArrowLeft | Key::ArrowRight) {
                    if !repeat {
                        let n = if modifiers.shift { 1 } else { NUDGE_KEY_TICKS };
                        self.nudge(p, if *key == Key::ArrowLeft { -n } else { n });
                    }
                    handled = true;
                    return false;
                }
                if modifiers.any() && !modifiers.shift_only() {
                    return true;
                }
                let shift = modifiers.shift;
                match key {
                    Key::ArrowLeft | Key::ArrowRight => {
                        let per = per_page(p, self.lane);
                        let n = if shift { per / 4 } else { 1 };
                        self.step = if *key == Key::ArrowLeft {
                            self.step.saturating_sub(n)
                        } else {
                            (self.step + n).min(p.lane_loop(self.lane) - 1)
                        };
                        self.page = self.step / per;
                    }
                    Key::ArrowUp | Key::ArrowDown if shift => {
                        if !repeat && let Some(mut h) = p.hit(self.bank, self.lane, self.step) {
                            let delta = if *key == Key::ArrowUp { 8 } else { -8 };
                            h.velocity = h.velocity.saturating_add_signed(delta).clamp(1, 127);
                            p.set(self.bank, self.lane, self.step, Some(h));
                        }
                    }
                    Key::ArrowUp | Key::ArrowDown => {
                        let to = if *key == Key::ArrowUp {
                            self.lane.saturating_sub(1)
                        } else {
                            (self.lane + 1).min(15)
                        };
                        self.step = regrid_step(p, self.lane, to, self.step);
                        self.lane = to;
                    }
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

    /// Pocket Bench from the keyboard: moves the selected hit early or late.
    fn nudge(&mut self, p: &mut Pattern, delta: i16) {
        if let Some(mut h) = p.hit(self.bank, self.lane, self.step) {
            let range = p.lane_nudge_range(self.lane, self.step);
            h.nudge = h
                .nudge
                .saturating_add(delta)
                .clamp(*range.start(), *range.end());
            p.set(self.bank, self.lane, self.step, Some(h));
        }
    }

    /// The lane menu's label: its step size, and whatever else isn't standard.
    fn lane_summary(&self, p: &Pattern) -> String {
        let grid = p.grid(self.lane);
        let steps = p.lane_loop(self.lane);
        let swing = p.swing[usize::from(self.lane)];
        let mut text = format!("Lane: {}", grid.label());
        if steps < p.lane_steps(self.lane) {
            text += &format!(" · {steps} steps");
        }
        if swing > 0 && grid.swings() {
            text += &format!(" · swing {swing}%");
        }
        text
    }

    fn inspector(
        &mut self,
        ui: &mut egui::Ui,
        p: &mut Pattern,
        labels: &[String; 16],
        samples: bool,
        ms_per_tick: f64,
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
                    .color(role::accent()),
                )
                .truncate(),
            );
            let hit = p.hit(self.bank, self.lane, self.step);
            if hit.is_some() {
                theme::badge(ui, "Hit", role::accent());
            } else {
                theme::badge(ui, "Rest", palette::text_faint());
            }
            let mut h = hit.unwrap_or_default();
            let mut ruler = None;
            let mut control =
                |ui: &mut egui::Ui, label: &str, value: &mut u8, range, suffix: &str| {
                    ui.weak(label);
                    let r = ui.add(crate::theme::boxed(egui::DragValue::new(value).range(range).suffix(suffix)));
                    track_slider_undo(&r, &mut edits.gesture, &mut edits.discrete);
                };
            if hit.is_some() {
                ui.horizontal_wrapped(|ui| {
                    control(ui, "Vel", &mut h.velocity, 1..=127, "");
                    control(ui, "Chance", &mut h.chance, 0..=100, "%");
                    control(ui, "Ratchet", &mut h.repeats, 1..=4, "×");
                    ui.toggle_value(&mut h.accent, "Accent")
                        .on_hover_text("Add 24 velocity");
                    ui.weak("Timing");
                    ruler = Some(timing_ruler(
                        ui,
                        &mut h.nudge,
                        p.lane_nudge_range(self.lane, self.step),
                        ms_per_tick,
                    ));
                    theme::caption(ui, &describe_nudge(h.nudge, ms_per_tick));
                });
                p.set(self.bank, self.lane, self.step, Some(h));
            }
            let mut lane_length = None;
            let mut regridded = false;
            let menu = ui.add(
                theme::Button::new(self.lane_summary(p))
                    .menu()
                    .tooltip("Step size, length and swing of this lane"),
            );
            egui::Popup::menu(&menu)
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .show(|ui| {
            let mut grid = p.grid(self.lane);
            ui.label("Step size").on_hover_text("Hits move to the nearest new step");
            theme::segmented(
                ui,
                "lane_grid",
                &mut grid,
                &StepGrid::ALL.map(|g| (g, g.label())),
                theme::Size::Small,
            );
            if grid != p.grid(self.lane) {
                let lane = self.lane;
                let step = self.step;
                let tick = u64::from(step) * p.grid(lane).ticks();
                p.set_grid(lane, grid);
                // The cursor keeps its place in time on the new grid.
                self.step = (tick / grid.ticks()).min(u64::from(p.lane_loop(lane) - 1)) as u8;
                self.page = self.step / grid.per_page();
                regridded = true;
            }
            let all = p.lane_steps(self.lane);
            let mut steps = p.lane_loop(self.lane);
            ui.horizontal(|ui| {
            ui.label("Lane length");
            let r = ui
                .add(
                    crate::theme::boxed(egui::DragValue::new(&mut steps)
                        .range(1..=all)
                        .custom_formatter(move |n, _| {
                            if n as u8 >= all { "Full".into() } else { format!("{n:.0}") }
                        })
                        .custom_parser(move |s| {
                            if s.trim().eq_ignore_ascii_case("full") {
                                Some(f64::from(all))
                            } else {
                                s.trim().parse().ok()
                            }
                        })),
                )
                .on_hover_text(
                    "Steps before this lane starts over. Set 3, 5 or 7 against a full kick lane for a polyrhythm.",
                );
            lane_length = Some(r);
            });
            if steps != p.lane_loop(self.lane) {
                p.set_lane_loop(self.lane, steps);
                self.step = self.step.min(p.lane_loop(self.lane) - 1);
                self.page = self.step / per_page(p, self.lane);
            }
            ui.add_enabled_ui(grid.swings(), |ui| {
                ui.horizontal(|ui| {
                control(
                    ui,
                    "Lane swing",
                    &mut p.swing[self.lane as usize],
                    0..=75,
                    "%",
                );
                });
            });
                });
            if samples {
                ui.weak("Sample");
                for (label, next, verb) in [("Prev", false, "previous"), ("Next", true, "next")] {
                    if ui
                        .add(theme::Button::new(label).small().tooltip(format!(
                            "Swap {} for the {verb} sample in its folder. Works while playing.",
                            labels[self.lane as usize]
                        )))
                        .clicked()
                    {
                        self.swap = Some(next);
                    }
                }
            }
            for r in ruler.into_iter().chain(lane_length) {
                track_slider_undo(&r, &mut edits.gesture, &mut edits.discrete);
            }
            // One undo step per grid change.
            edits.discrete |= regridded;
            let slots = self.fill_steps(p);
            let vacant = slots.iter().any(|&step| p.hit(self.bank, self.lane, step).is_none());
            let numbers = |gap: &str| {
                let steps = slots.iter().map(|s| (s + 1).to_string());
                steps.collect::<Vec<_>>().join(gap)
            };
            let room = ui.available_size_before_wrap().x;
            let mut button = egui::Button::new(if room < 95. { "Fill" } else { "Fill every 4" });
            if room >= 190. {
                button = button.shortcut_text("Shift+Enter");
            }
            if ui.add_enabled(vacant, button)
                .on_hover_text(format!(
                    "Fill {} steps {} on this page, one per beat. Keeps existing hits.\nShift+Enter in the grid",
                    labels[self.lane as usize],
                    numbers(", ")
                ))
                .on_disabled_hover_text("Those steps already have hits")
                .clicked()
            {
                self.fill(p, ui.input(|i| i.time));
            }
            if ui.available_size_before_wrap().x >= 150. {
                theme::caption(ui, &format!("Steps {}", numbers(" · ")));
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
        let (gutter, dx) = columns(width);
        let dy = 28.;
        let (_, rect) = ui.allocate_space(vec2(width, 22. + dy * 16.));
        let r = ui.interact(rect, self.grid_id(), Sense::click_and_drag());
        if r.is_pointer_button_down_on() || r.secondary_clicked() {
            r.request_focus();
        }
        let origin = rect.min + vec2(gutter, 22.);
        let first = self.page * 16;
        // Each lane divides the same page width into its own steps.
        let grids: [StepGrid; 16] = std::array::from_fn(|lane| p.grid(lane as u8));
        let page = self.page;
        let lane_dx = move |lane: u8| dx * 16. / f32::from(grids[usize::from(lane)].per_page());
        let lane_first = move |lane: u8| page * grids[usize::from(lane)].per_page();
        // Sixteenths into the chain, while it plays the bank on screen.
        let playing = play.filter(|&n| {
            p.chain
                .get(n / p.length as usize)
                .copied()
                .unwrap_or(p.solo)
                == self.bank
        });
        let current = playing.map(|n| (n % p.length as usize) as u8);
        if let Some(pointer) = r.interact_pointer_pos().filter(|pos| rect.contains(*pos)) {
            let local = pointer - origin;
            if local.y >= 0. && local.y < dy * 16. {
                let lane = (local.y / dy) as u8;
                if r.is_pointer_button_down_on() || r.clicked() || r.secondary_clicked() {
                    self.lane = lane;
                }
                if local.x >= 0. && local.x < dx * 16. {
                    let col = ((local.x / lane_dx(lane)) as u8).min(per_page(p, lane) - 1);
                    // A repeat of a short lane edits the pad it repeats.
                    let column = lane_first(lane) + col;
                    let cycle = p.lane_loop(lane);
                    let step = column % cycle;
                    if r.secondary_clicked() {
                        self.step = step;
                    }
                    if (r.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_down()))
                        || (r.clicked() && self.paint.is_none())
                    {
                        self.step = step;
                        let hit = p.hit(self.bank, lane, step);
                        let (on, prev_lane, prev_step) =
                            self.paint.unwrap_or((hit.is_none(), lane, column));
                        let from = if prev_lane == lane { prev_step } else { column };
                        let now = ui.input(|i| i.time);
                        for col in from.min(column)..=from.max(column) {
                            self.paint_pad(p, lane, col % cycle, on, now);
                        }
                        self.paint = Some((on, lane, column));
                    }
                }
            }
        }
        if !ui.input(|i| i.pointer.primary_down()) {
            self.paint = None;
        }
        edits.gesture |= self.paint.is_some();
        let focused = r.has_focus() && modal_focus::shortcuts_allowed(ui.ctx());
        let cursor_dx = lane_dx(self.lane);
        let cursor = Rect::from_min_size(
            origin
                + vec2(
                    f32::from(self.step.saturating_sub(lane_first(self.lane))) * cursor_dx,
                    self.lane as f32 * dy,
                ),
            vec2(cursor_dx, dy),
        );
        // The 1/16 header column under the cursor, whatever the lane's grid.
        let cursor_col = first
            + (f32::from(self.step.saturating_sub(lane_first(self.lane))) * cursor_dx / dx) as u8;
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
                        "on, velocity {}, chance {}%, repeats {}{}{}",
                        h.velocity,
                        h.chance,
                        h.repeats,
                        if h.accent { ", accent" } else { "" },
                        if h.nudge == 0 {
                            String::new()
                        } else {
                            format!(
                                ", {} ticks {}",
                                h.nudge.unsigned_abs(),
                                if h.nudge < 0 { "early" } else { "late" }
                            )
                        }
                    )
                },
            );
            egui::WidgetInfo::selected(
                egui::Role::Button,
                r.enabled(),
                hit.is_some(),
                format!(
                    "{}, step {} of {}{}, {state}, bank {}",
                    labels[self.lane as usize],
                    self.step + 1,
                    p.lane_loop(self.lane),
                    match p.grid(self.lane) {
                        StepGrid::Sixteenth => String::new(),
                        g => format!(" ({})", g.label()),
                    },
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
        let ghost = self.ghost.filter(|&g| g != self.bank);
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
                role::primary_container()
            } else {
                palette::bg2()
            },
        );
        painter.text(
            heading.center(),
            egui::Align2::CENTER_CENTER,
            caption,
            egui::FontId::proportional(12.0),
            if focused {
                role::on_primary_container()
            } else {
                palette::text_muted()
            },
        );
        for col in 0..16u8 {
            let step = first + col;
            let selected = cursor_col == step && focused;
            if selected {
                painter.rect_filled(
                    Rect::from_min_size(
                        pos2(origin.x + f32::from(col) * dx + 2., rect.top()),
                        vec2(dx - 4., 20.),
                    ),
                    4.,
                    role::focus(),
                );
            }
            let color = if selected {
                palette::TEXT_ON_LIGHT
            } else {
                number_ink(col, current == Some(step))
            };
            painter.text(
                pos2(origin.x + (col as f32 + 0.5) * dx, origin.y - 11.),
                egui::Align2::CENTER_CENTER,
                (step + 1).to_string(),
                egui::FontId::monospace(12.0),
                color,
            );
        }
        for lane in 0..16u8 {
            let y = origin.y + lane as f32 * dy;
            let row = Rect::from_min_size(pos2(rect.left(), y), vec2(width, dy));
            if !ui.is_rect_visible(row) {
                continue;
            }
            let tint = lane_tint(lane as usize);
            if self.lane == lane {
                painter.rect_filled(
                    row,
                    4.,
                    tint.gamma_multiply(if focused { 0.20 } else { PICKED_ROW }),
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
                    egui::FontId::proportional(12.0),
                    if self.lane == lane {
                        tint
                    } else {
                        palette::text()
                    },
                );
            let per = per_page(p, lane);
            let ldx = lane_dx(lane);
            let beat = per / 4;
            let cycle = p.lane_loop(lane);
            let short = cycle < p.lane_steps(lane);
            if short {
                painter.text(
                    label.right_center() - vec2(4., 0.),
                    egui::Align2::RIGHT_CENTER,
                    format!("↻{cycle}"),
                    egui::FontId::monospace(10.5),
                    palette::text_muted(),
                );
            }
            // The playhead's 1/16 step, as a step on this lane's grid. A
            // short lane counts on through the chain.
            let current =
                playing.map(|n| (n as u64 * TICKS / p.grid(lane).ticks() % u64::from(cycle)) as u8);
            let max_nudge = p.grid(lane).max_nudge();
            for col in 0..per {
                let step = lane_first(lane) + col;
                let x = origin.x + col as f32 * ldx;
                let gap = if ldx < 14. { 1. } else { 2. };
                let pad = Rect::from_min_size(pos2(x, y), vec2(ldx, dy)).shrink2(vec2(gap, 3.));
                let base = pad_base(col / beat);
                if step >= cycle {
                    // What the lane plays again here, first time round.
                    painter.rect_filled(pad, 4., base.gamma_multiply(0.45));
                    if p.hit(self.bank, lane, step % cycle).is_some() {
                        painter.rect_filled(pad, 4., tint.gamma_multiply(ECHO));
                    }
                    if step == cycle {
                        painter.vline(x, pad.y_range(), (2., tint));
                    }
                    continue;
                }
                let base = if focused && self.step == step {
                    theme::mix(base, role::focus(), 0.16)
                } else {
                    base
                };
                painter.rect_filled(pad, 4., base);
                if ghost.is_some_and(|g| p.hit(g, lane, step).is_some()) {
                    painter.rect_stroke(
                        pad.shrink(1.),
                        4.,
                        (1.5, palette::text_muted().gamma_multiply(0.7)),
                        egui::StrokeKind::Inside,
                    );
                }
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
                    paint_hit(painter, face, lane as usize, h, brighten);
                    let edge = rim.max(hit_flash * 0.8);
                    if edge > 0.0 {
                        painter.rect_stroke(
                            face,
                            4.,
                            egui::Stroke::new(1.5, theme::lighten(tint, 0.6).gamma_multiply(edge)),
                            egui::StrokeKind::Inside,
                        );
                    }
                    paint_marks(painter, face, h, max_nudge);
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
                        egui::Stroke::new(1.5, role::focus()),
                        egui::StrokeKind::Outside,
                    );
                    painter.rect_stroke(
                        pad,
                        4.,
                        egui::Stroke::new(1.5, palette::bg0()),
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
                                palette::text()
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

    /// Accent Press: the selected lane's velocities on this page, in the
    /// grid's columns. One drag draws a contour across every step it crosses
    /// (empty steps become hits) and is one undo step.
    fn velocity_lane(
        &mut self,
        ui: &mut egui::Ui,
        p: &mut Pattern,
        labels: &[String; 16],
        height: f32,
        edits: &mut FrameEdits,
    ) {
        let width = ui.available_width();
        let (gutter, dx) = columns(width);
        let (_, rect) = ui.allocate_space(vec2(width, height));
        let plot = Rect::from_min_max(
            pos2(rect.left() + gutter, rect.top() + 3.),
            pos2(rect.right(), rect.bottom() - 3.),
        );
        let r = ui.interact(
            plot,
            egui::Id::NULL.with(("velocity lane", self.clip)),
            Sense::click_and_drag(),
        );
        #[cfg(test)]
        {
            self.lane_plot = Some(plot);
        }
        // The selected lane's own steps across the page.
        let per = per_page(p, self.lane);
        let first = self.page * per;
        let cycle = p.lane_loop(self.lane);
        let dx = dx * 16. / f32::from(per);
        if first < cycle
            && let Some(pos) = r.interact_pointer_pos()
            && ((r.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_down()))
                || (r.clicked() && self.press.is_none()))
        {
            let col = ((pos.x - plot.left()) / dx)
                .floor()
                .clamp(0., f32::from(per - 1));
            let step = (first + col as u8).min(cycle - 1);
            let to = (step, velocity_at(plot, pos.y));
            let from = self.press.unwrap_or(to);
            let now = ui.input(|i| i.time);
            let (bank, lane) = (self.bank, self.lane);
            for step in p.press_velocity(bank, lane, from, to) {
                self.pops
                    .retain(|q| !(q.bank == bank && q.lane == lane && q.step == step));
                self.pops.push(PadPop {
                    bank,
                    lane,
                    step,
                    on: true,
                    at: now,
                });
            }
            if self.press.is_none() {
                // Keys keep working on the step the stroke ends on.
                ui.memory_mut(|m| m.request_focus(self.grid_id()));
            }
            self.step = step;
            self.press = Some(to);
        }
        if !ui.input(|i| i.pointer.primary_down()) {
            self.press = None;
        }
        edits.gesture |= self.press.is_some();

        let lane = self.lane as usize;
        let tint = lane_tint(lane);
        let painter = ui.painter();
        let label = Rect::from_min_max(rect.min, pos2(rect.left() + gutter - 3., rect.bottom()));
        let names = painter.with_clip_rect(label.intersect(ui.clip_rect()));
        names.text(
            label.left_top() + vec2(5., 4.),
            egui::Align2::LEFT_TOP,
            &labels[lane],
            egui::FontId::proportional(12.0),
            tint,
        );
        names.text(
            label.left_top() + vec2(5., 20.),
            egui::Align2::LEFT_TOP,
            "Velocity",
            egui::FontId::proportional(12.0),
            palette::text_faint(),
        );
        painter.rect_filled(plot, 4., palette::bg1());
        let level = |velocity: f32| plot.bottom() - plot.height() * (velocity - 1.) / 126.;
        painter.line_segment(
            [
                pos2(plot.left(), level(64.)),
                pos2(plot.right(), level(64.)),
            ],
            egui::Stroke::new(1., palette::bg3()),
        );
        let gap = if dx < 14. { 1. } else { 2. };
        for col in 0..per {
            let step = first + col;
            let left = plot.left() + col as f32 * dx;
            let column = Rect::from_min_max(
                pos2(left + gap, plot.top() + 1.),
                pos2(left + dx - gap, plot.bottom() - 1.),
            );
            if col / (per / 4) % 2 == 1 {
                painter.rect_filled(column, 2., palette::bg2().gamma_multiply(0.6));
            }
            if step >= cycle {
                if let Some(h) = p.hit(self.bank, self.lane, step % cycle) {
                    let top = level(f32::from(h.velocity)).min(column.bottom() - 2.);
                    let bar = column.with_min_y(top).shrink2(vec2(1., 0.));
                    painter.rect_filled(bar, 2., tint.gamma_multiply(0.18));
                }
                continue;
            }
            if let Some(h) = p.hit(self.bank, self.lane, step) {
                let top = level(f32::from(h.velocity)).min(column.bottom() - 2.);
                let bar = Rect::from_min_max(
                    pos2(column.left() + 1., top),
                    pos2(column.right() - 1., column.bottom()),
                );
                painter.rect_filled(
                    bar,
                    2.,
                    tint.gamma_multiply(0.3 + 0.5 * f32::from(h.velocity) / 127.),
                );
                painter.line_segment(
                    [bar.left_top(), bar.right_top()],
                    egui::Stroke::new(2., tint),
                );
                if h.accent {
                    paint_accent(painter, pos2(bar.center().x, top + 5.));
                }
                if dx >= 30. {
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
                        palette::text_muted(),
                    );
                }
            } else {
                painter.circle_stroke(
                    pos2(column.center().x, column.bottom() - 4.),
                    2.,
                    egui::Stroke::new(1., palette::text_faint().gamma_multiply(0.6)),
                );
            }
            if step == self.step {
                painter.rect_stroke(
                    column,
                    2.,
                    egui::Stroke::new(1., palette::text_muted()),
                    egui::StrokeKind::Inside,
                );
            }
        }
        if let Some(pos) = r.hover_pos().filter(|pos| plot.contains(*pos)) {
            let y = level(f32::from(velocity_at(plot, pos.y)));
            painter.line_segment(
                [pos2(plot.left(), y), pos2(plot.right(), y)],
                egui::Stroke::new(1., palette::text_faint().gamma_multiply(0.5)),
            );
            painter.text(
                pos2(plot.right() - 4., plot.top() + 2.),
                egui::Align2::RIGHT_TOP,
                format!("vel {}", velocity_at(plot, pos.y)),
                egui::FontId::monospace(10.5),
                palette::text(),
            );
        }
        r.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::Role::Group,
                true,
                format!(
                    "{} velocity, steps {}–{}",
                    labels[lane],
                    first + 1,
                    first + per
                ),
            )
        });
        r.on_hover_text(
            "Drag across the steps to draw their velocities. Steps you cross become hits. One drag is one Undo.",
        );
    }
}

/// Pocket Bench on the selected hit: a ruler half a step wide either side.
/// Drag to move the hit early or late, double-click to put it back on the grid.
fn timing_ruler(
    ui: &mut egui::Ui,
    nudge: &mut i16,
    range: std::ops::RangeInclusive<i16>,
    ms_per_tick: f64,
) -> egui::Response {
    let (rect, mut r) = ui.allocate_exact_size(vec2(96., 18.), Sense::click_and_drag());
    let half = rect.width() / 2. - 5.;
    // Half a step of the lane's grid spans the ruler's half width.
    let max_nudge = f32::from(*range.end()).max(1.);
    let before = *nudge;
    if r.double_clicked() {
        *nudge = 0;
    } else if let Some(pos) = r.interact_pointer_pos()
        && (r.dragged() || r.is_pointer_button_down_on())
    {
        let value = ((pos.x - rect.center().x) / half * max_nudge).round();
        *nudge = (value as i16).clamp(*range.start(), *range.end());
    }
    if *nudge != before {
        r.mark_changed();
    }
    if ui.is_rect_visible(rect) {
        let enabled = ui.is_enabled();
        let painter = ui.painter();
        painter.rect_filled(rect, 3., palette::bg2());
        let (cx, cy) = (rect.center().x, rect.center().y);
        painter.line_segment(
            [pos2(cx - half, cy), pos2(cx + half, cy)],
            egui::Stroke::new(1., palette::bg4()),
        );
        for k in [-1., -0.5, 0.5, 1.] {
            let x = cx + half * k;
            painter.line_segment(
                [pos2(x, cy - 3.), pos2(x, cy + 3.)],
                egui::Stroke::new(1., palette::bg4()),
            );
        }
        painter.line_segment(
            [pos2(cx, rect.top() + 2.), pos2(cx, rect.bottom() - 2.)],
            egui::Stroke::new(1., palette::text_faint()),
        );
        let x = cx + half * f32::from(*nudge) / max_nudge;
        let ink = if !enabled {
            palette::text_faint()
        } else if *nudge < 0 {
            role::AUTO_PARAM
        } else {
            role::accent()
        };
        painter.line_segment([pos2(cx, cy), pos2(x, cy)], egui::Stroke::new(3., ink));
        painter.circle_filled(pos2(x, cy), 4., ink);
        if r.has_focus() || r.hovered() {
            painter.rect_stroke(
                rect,
                3.,
                egui::Stroke::new(1., palette::text_muted()),
                egui::StrokeKind::Inside,
            );
        }
    }
    let text = describe_nudge(*nudge, ms_per_tick);
    r.widget_info(|| {
        egui::WidgetInfo::slider(
            ui.is_enabled(),
            f64::from(*nudge),
            format!("Timing, {text}"),
        )
    });
    r.on_hover_text("Drag left to play early, right to play late, up to half a step. Double-click returns it to the grid. Alt+Left/Right in the grid.")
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
        assert!(app.edits.can_undo());
    }

    #[test]
    fn a_short_lane_keeps_the_cursor_and_fill_inside_it() {
        let mut p = Pattern::default();
        p.set_lane_loop(2, 7);
        let mut view = StepEditor {
            lane: 2,
            step: 1,
            ..Default::default()
        };
        assert_eq!(view.fill_steps(&p), [1, 5]);
        view.fill(&mut p, 0.);
        assert!(p.hit(0, 2, 5).is_some() && p.hit(0, 2, 9).is_none());
        assert_eq!(
            regrid_step(&p, 0, 2, 12),
            6,
            "moving down stays in the lane"
        );
        assert_eq!(p.press_velocity(0, 2, (4, 90), (12, 90)), [4, 6]);
    }

    #[test]
    fn swapping_a_sample_walks_its_folder_and_wraps() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        for name in ["Kick b.wav", "kick A.WAV", "kick c.flac", "notes.txt"] {
            std::fs::write(at(name), b"").unwrap();
        }
        let step = |name: &str, next| neighbour_sample(&at(name), next);
        assert_eq!(step("kick A.WAV", true), Some(at("Kick b.wav")));
        assert_eq!(step("kick c.flac", true), Some(at("kick A.WAV")));
        assert_eq!(step("kick A.WAV", false), Some(at("kick c.flac")));
        // The current file is gone: neighbours of where it was.
        assert_eq!(step("kick bb.wav", true), Some(at("kick c.flac")));
        assert_eq!(step("kick bb.wav", false), Some(at("Kick b.wav")));
        assert_eq!(neighbour_sample(&at("missing/kick.wav"), true), None);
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
        let locate = |shapes: &[egui::epaint::ClippedShape], label: &str| {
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
            // A menu measures itself for a frame before it shows.
            draw(app, vec![]);
            draw(app, vec![])
        };
        let history = app.edits.undo_len();
        click(
            &mut app,
            pos2(locate(&shapes, "2").x, locate(&shapes, "Kick").y),
        );
        let edited = app.project.clip(track, clip).unwrap().clone();
        assert_eq!(edited.notes.len(), original.notes.len() + 1);
        assert_eq!(app.edits.undo_len(), history + 1);
        let menu = click(&mut app, locate(&shapes, "More"));
        click(&mut app, locate(&menu, "To MIDI"));
        assert!(app.pattern_target().is_none());
        assert_eq!(app.edits.undo_len(), history + 2);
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
        // Start on Kick step 1, not on the scenario's screenshot pad.
        app.step_editor = StepEditor::default();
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
        let history = app.edits.undo_len();
        assert_eq!(draw(&mut app, key(Key::F7, M::NONE)).focus, id);
        for _ in 0..4 {
            assert_eq!(draw(&mut app, key(Key::ArrowRight, M::SHIFT)).focus, id);
        }
        assert_eq!(app.edits.undo_len(), history);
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
        assert_eq!(app.edits.undo_len(), history + 1, "idempotent fill");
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
    fn accent_press_and_timing_edit_the_real_pattern_one_undo_at_a_time() {
        use egui::{Event, Modifiers as M};

        let ctx = egui::Context::default();
        theme::install(&ctx);
        ctx.enable_accesskit();
        let mut app = DawApp::new();
        app.apply_capture_scenario(crate::capture::Scenario::Steps);
        // Start on Kick step 1, not on the scenario's screenshot pad.
        app.step_editor = StepEditor::default();
        let (t, c) = app.pattern_target().unwrap();
        let mut p = Pattern::default();
        for step in [0, 4] {
            p.set(0, 0, step, Some(Hit::default()));
        }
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
        let pointer = |pos, pressed: Option<bool>| {
            let mut events = vec![Event::PointerMoved(pos)];
            if let Some(pressed) = pressed {
                events.push(Event::PointerButton {
                    pos,
                    pressed,
                    button: egui::PointerButton::Primary,
                    modifiers: M::NONE,
                });
            }
            events
        };
        let clip = |app: &DawApp| app.project.clip(t, c).unwrap().clone();
        let kick_at = |app: &DawApp, step: u64| {
            let clip = clip(app);
            assert!(clip.pattern_in_sync());
            clip.notes
                .iter()
                .find(|n| n.pitch == PITCHES[0] && n.start_tick.abs_diff(step * TICKS) <= TICKS / 2)
                .map(|n| n.start_tick as i64 - (step * TICKS) as i64)
        };
        draw(&mut app, vec![]);
        draw(&mut app, vec![]);
        let history = app.edits.undo_len();

        // Accent Press: one stroke from quiet to loud across steps 1-8 of Kick.
        let plot = app.step_editor.lane_plot.expect("velocity lane drawn");
        assert!(plot.width() > 300. && plot.height() > 30., "{plot:?}");
        let dx = plot.width() / 16.;
        let at = |col: f32, level: f32| {
            pos2(
                plot.left() + dx * (col + 0.5),
                plot.bottom() - plot.height() * level,
            )
        };
        draw(&mut app, pointer(at(0., 0.1), None));
        draw(&mut app, pointer(at(0., 0.1), Some(true)));
        draw(&mut app, pointer(at(3., 0.5), None));
        draw(&mut app, pointer(at(7., 0.95), None));
        assert!(app.edits.dragging(), "the stroke is one gesture");
        draw(&mut app, pointer(at(7., 0.95), Some(false)));
        draw(&mut app, vec![]);
        let pressed = clip(&app).pattern.unwrap();
        let ramp: Vec<u8> = (0..8)
            .map(|s| {
                pressed
                    .hit(0, 0, s)
                    .expect("every crossed step is a hit")
                    .velocity
            })
            .collect();
        assert!(
            ramp.windows(2).all(|w| w[0] <= w[1]) && ramp[0] < 30 && ramp[7] > 110,
            "{ramp:?}"
        );
        assert!(pressed.hit(0, 0, 8).is_none());
        assert_eq!(app.edits.undo_len(), history + 1, "one drag, one Undo");
        app.perform_undo(0.);
        assert_eq!(clip(&app).pattern.as_deref(), Some(&p));

        // Pocket Bench from the keyboard on Kick step 5.
        assert_eq!(app.step_editor.step, 7, "the cursor follows the stroke");
        draw(&mut app, key(Key::F7, M::NONE));
        (app.step_editor.lane, app.step_editor.step) = (0, 0);
        for _ in 0..4 {
            draw(&mut app, key(Key::ArrowRight, M::NONE));
        }
        assert_eq!(app.step_editor.step, 4);
        let history = app.edits.undo_len();
        draw(&mut app, key(Key::ArrowRight, M::ALT));
        draw(&mut app, key(Key::ArrowRight, M::ALT | M::SHIFT));
        assert_eq!(kick_at(&app, 4), Some(11), "late by 10 + 1 ticks");
        for _ in 0..3 {
            draw(&mut app, key(Key::ArrowLeft, M::ALT));
        }
        assert_eq!(kick_at(&app, 4), Some(-19), "early");
        for _ in 0..20 {
            draw(&mut app, key(Key::ArrowLeft, M::ALT));
        }
        assert_eq!(
            kick_at(&app, 4),
            Some(-i64::from(MAX_NUDGE)),
            "at most half a step"
        );
        assert_eq!(
            app.edits.undo_len(),
            history + 1 + 1 + 3 + 11,
            "one Undo per press that moved it"
        );
        let tree = draw(&mut app, vec![]);
        let grid = app.step_editor.grid_id().accesskit_id();
        let node = &tree.nodes.iter().find(|(id, _)| *id == grid).unwrap().1;
        assert!(
            node.label()
                .unwrap()
                .contains(&format!("{MAX_NUDGE} ticks early")),
            "{:?}",
            node.label()
        );
        app.perform_undo(0.);
        assert_eq!(
            kick_at(&app, 4),
            Some(-i64::from(MAX_NUDGE) + 1),
            "the clamped press undoes"
        );

        // The inspector's ruler shows the same timing; double-click resets it.
        let tree = draw(&mut app, vec![]);
        let (_, ruler) = tree
            .nodes
            .iter()
            .find(|(_, n)| n.label().is_some_and(|l| l.starts_with("Timing, ")))
            .expect("timing ruler");
        assert_eq!(ruler.numeric_value(), Some(-f64::from(MAX_NUDGE) + 1.));
        assert!(ruler.label().unwrap().contains("ticks early"));
        let b = ruler.bounds().unwrap();
        // Off-centre: a press there alone would make it late, not reset it.
        let late = pos2(
            (b.x0 + (b.x1 - b.x0) * 0.8) as f32,
            ((b.y0 + b.y1) / 2.) as f32,
        );
        draw(&mut app, pointer(late, None));
        draw(&mut app, pointer(late, Some(true)));
        draw(&mut app, pointer(late, Some(false)));
        assert!(kick_at(&app, 4).unwrap() > 40, "a press sets the timing");
        draw(&mut app, pointer(late, Some(true)));
        draw(&mut app, pointer(late, Some(false)));
        draw(&mut app, vec![]);
        assert_eq!(
            kick_at(&app, 4),
            Some(0),
            "double-click puts it back on the grid"
        );

        // The first step never plays before the pattern starts.
        draw(&mut app, key(Key::F7, M::NONE));
        for _ in 0..4 {
            draw(&mut app, key(Key::ArrowLeft, M::NONE));
        }
        assert_eq!(app.step_editor.step, 0);
        draw(&mut app, key(Key::ArrowLeft, M::ALT));
        assert_eq!(clip(&app).pattern.unwrap().hit(0, 0, 0).unwrap().nudge, 0);
        draw(&mut app, key(Key::ArrowRight, M::ALT));
        assert_eq!(kick_at(&app, 0), Some(10));
    }

    #[test]
    fn at_1080p_150_percent_the_velocity_lane_and_three_grid_rows_stay_in_view() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut app = DawApp::new();
        app.apply_capture_scenario(crate::capture::Scenario::Steps);
        let mut frame = eframe::Frame::_new_kittest();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1280. / 1.5, 720. / 1.5));
        for _ in 0..3 {
            let raw = egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            };
            ctx.run_ui(raw, |ui| eframe::App::ui(&mut app, ui, &mut frame))
                .textures_delta
                .clear();
        }
        assert!(
            app.step_editor.expanded,
            "a compact window opens the editor expanded"
        );
        let lane = app.step_editor.lane_plot.expect("velocity lane drawn");
        assert!(screen.contains_rect(lane), "{lane:?} inside {screen:?}");
        assert!(lane.height() >= 38., "{lane:?}");
        // The grid's three-row minimum sits right above the lane.
        assert!(lane.top() - (22. + 28. * 3.) > 0., "{lane:?}");
    }

    #[test]
    fn compact_split_keeps_velocity_above_the_status_bar() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut app = DawApp::new();
        app.apply_capture_scenario(crate::capture::Scenario::Steps);
        app.set_panes(Panes::Split);
        let mut frame = eframe::Frame::_new_kittest();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(960., 720.));
        for _ in 0..4 {
            let raw = egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            };
            ctx.run_ui(raw, |ui| eframe::App::ui(&mut app, ui, &mut frame))
                .textures_delta
                .clear();
        }
        assert!(app.timeline_visible(true));
        let lane = app.step_editor.lane_plot.expect("velocity lane drawn");
        assert!(lane.bottom() <= screen.bottom() - 20., "{lane:?}");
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
    fn triplet_and_32nd_lanes_take_clicks_on_their_own_grid() {
        let ctx = egui::Context::default();
        let mut view = StepEditor::default();
        let mut p = Pattern::default();
        p.set_grid(0, StepGrid::SixteenthTriplet);
        p.set_grid(1, StepGrid::ThirtySecond);
        let labels = std::array::from_fn(|_| "Pad".to_owned());
        let mut click = |p: &mut Pattern, pos: egui::Pos2| {
            // Hover first so the grid exists under the pointer, then press and release.
            for pressed in [None, Some(true), Some(false)] {
                let mut events = vec![egui::Event::PointerMoved(pos)];
                if let Some(pressed) = pressed {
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
            }
            (view.lane, view.step)
        };
        // Steps start at x = 134 and a 1/16 column is 39 px wide (see the
        // drag test above): a triplet step is 26 px, a 32nd 19.5 px.
        let cursor = click(&mut p, pos2(134. + 26. * 5. + 13., 36.));
        let on = |p: &Pattern, lane| {
            (0..p.lane_steps(lane))
                .filter(|&s| p.hit(0, lane, s).is_some())
                .collect::<Vec<_>>()
        };
        assert_eq!(on(&p, 0), vec![5], "sixth triplet step");
        assert_eq!(cursor, (0, 5));
        let cursor = click(&mut p, pos2(134. + 19.5 * 20. + 9., 70.));
        assert_eq!(cursor, (1, 20));
        assert_eq!(on(&p, 1), vec![20], "21st 32nd step");
        // Moving between lanes keeps the cursor's place in time.
        assert_eq!(regrid_step(&p, 0, 2, 5), 3);
        assert_eq!(regrid_step(&p, 2, 1, 3), 6);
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
