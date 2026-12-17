//! Session tools accessible from View and the command palette.
mod take_compare;

use crate::{BottomTab, DawApp, SelectedClip, edit::Sync};
use eframe::egui;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Default, Debug, Serialize, Deserialize, PartialEq)]
pub(crate) struct Library {
    grooves: BTreeMap<String, Vec<i64>>,
    layouts: BTreeMap<String, Workspace>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
struct Workspace {
    tab: u8,
    height: Option<f32>,
    inspector: bool,
    mixer_inspector: bool,
    samples: bool,
    keyboard: bool,
    overview: bool,
    zoom: f32,
}

#[derive(Default)]
pub(crate) struct Studio {
    pub open: bool,
    tab: usize,
    pub library: Library,
    name: String,
    section: String,
    pub last_takes: Vec<String>,
    pub(crate) take_preview: Option<take_compare::Preview>,
    target: f32,
    notice: String,
    measured: BTreeMap<u64, (daw_engine::clap_host::ProcessingStats, f64)>,
}
impl Studio {
    pub fn new(library: Library) -> Self {
        Self {
            library,
            target: -14.,
            ..Self::default()
        }
    }
    pub(crate) fn show_takes(&mut self) {
        self.open = true;
        self.tab = 1;
        self.notice.clear();
    }

    pub fn recorded(&mut self, name: String, secs: f64, dropped: u64, errors: u64) {
        self.last_takes.push(format!(
            "{name}   {secs:.2} s   ·   {dropped} lost frames   ·   {errors} stream errors"
        ));
        if dropped > 0 || errors > 0 {
            self.show_takes();
        }
    }
}
impl DawApp {
    pub(crate) fn draw_studio(&mut self, ctx: &egui::Context) {
        self.check_take_preview();
        if !self.studio.open {
            return;
        }
        let mut open = true;
        egui::Window::new("Studio")
            .open(&mut open)
            .default_pos(egui::pos2(
                (ctx.content_rect().right() - 560.).max(12.),
                126.,
            ))
            .default_width(540.)
            .resizable(true)
            .vscroll(true)
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    for (i, title) in ["Sections", "Takes", "Snapshots", "Library", "Plug-ins"]
                        .iter()
                        .enumerate()
                    {
                        if ui
                            .selectable_value(&mut self.studio.tab, i, *title)
                            .changed()
                        {
                            self.studio.notice.clear();
                        }
                    }
                });
                ui.separator();
                let unlocked = self.recording.session.is_none()
                    && !self.recording.is_finalizing()
                    && !self.undo.gesture_in_progress;
                match self.studio.tab {
                    0 => self.arrange_tools(ui, unlocked),
                    1 => self.take_report(ui, unlocked),
                    2 => self.mix_tools(ui, unlocked),
                    3 => self.library_tools(ui),
                    _ => self.plugin_tools(ui, unlocked),
                }
                if !self.studio.notice.is_empty() {
                    ui.separator();
                    ui.label(&self.studio.notice);
                }
            });
        self.studio.open = open;
        self.check_take_preview();
    }

    fn jump_to(&mut self, tick: u64) {
        let tx = self.audio.engine.as_mut().map(|ch| &mut ch.cmd_tx);
        self.transport
            .issue_seek_tick(tick, &mut self.project.transport, tx);
        self.timeline.scroll_to(tick);
    }

    fn arrange_tools(&mut self, ui: &mut egui::Ui, unlocked: bool) {
        ui.heading("Song sections");
        ui.weak("Each marker starts a section. Drag a row above or below another to move the music, markers and automation.");
        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.studio.section)
                    .char_limit(64)
                    .desired_width(140.)
                    .hint_text("Verse"),
            );
            if ui
                .add_enabled(unlocked, egui::Button::new("Mark at playhead"))
                .clicked()
            {
                let tick = self.transport.playhead_tick;
                let name = std::mem::take(&mut self.studio.section);
                self.edit(Sync::NONE, |app| {
                    let id = app
                        .project
                        .markers
                        .iter()
                        .find(|m| m.tick == tick)
                        .map(|m| m.id)
                        .unwrap_or_else(|| app.project.add_marker(tick));
                    if !name.trim().is_empty() {
                        app.project.rename_marker(id, name.trim());
                    }
                });
            }
        });
        let mut rows: Vec<_> = self
            .project
            .markers
            .iter()
            .map(|m| (m.tick, m.name.clone()))
            .collect();
        rows.dedup_by_key(|r| r.0);
        if rows.first().is_none_or(|r| r.0 != 0) {
            rows.insert(0, (0, "Start".into()));
        }
        let meter = self.project.signature_map();
        let last = rows.last().unwrap().0;
        let end = self
            .project
            .tracks
            .iter()
            .flat_map(|t| {
                t.clips
                    .iter()
                    .map(|c| c.start_tick.saturating_add(c.length_ticks))
                    .chain(t.audio_clips.iter().map(|c| c.end_tick()))
            })
            .max()
            .unwrap_or(0);
        let end = if end <= last {
            last.saturating_add(meter.at(last).ticks_per_bar())
        } else {
            end
        };
        let mut movement = None;
        ui.add_enabled_ui(unlocked, |ui| {
            for (i, (start, label)) in rows.iter().enumerate() {
                let stop = rows.get(i + 1).map_or(end, |r| r.0);
                let row = ui.add_sized(
                    [ui.available_width(), 26.],
                    egui::Button::new(format!(
                        "≡     {}      {label}      →     {}",
                        meter.position(*start),
                        meter.position(stop)
                    ))
                    .sense(egui::Sense::click_and_drag()),
                );
                if row.clicked() {
                    self.jump_to(*start);
                }
                row.dnd_set_drag_payload((*start, stop));
                let below = ui.input(|i| {
                    i.pointer
                        .hover_pos()
                        .is_some_and(|p| p.y > row.rect.center().y)
                });
                if row.dnd_hover_payload::<(u64, u64)>().is_some() {
                    ui.painter().hline(
                        row.rect.x_range(),
                        if below {
                            row.rect.bottom()
                        } else {
                            row.rect.top()
                        },
                        (2., ui.visuals().selection.stroke.color),
                    );
                }
                if let Some(source) = row.dnd_release_payload::<(u64, u64)>() {
                    movement = Some((source.0, source.1, if below { stop } else { *start }));
                }
            }
        });
        if let Some((a, b, c)) = movement
            && !(a..=b).contains(&c)
        {
            let result = self.edit(Sync::TRACKS, |app| {
                if app.project.markers.iter().all(|m| m.tick != 0) {
                    let mut draft = app.project.clone();
                    let id = draft.add_marker(0);
                    draft.rename_marker(id, "Start");
                    draft.move_section(a, b, c)?;
                    app.project = draft;
                    Ok(())
                } else {
                    app.project.move_section(a, b, c)
                }
            });
            self.studio.notice = result.err().unwrap_or("").into();
        }
        ui.separator();
        ui.heading("Track folders");
        ui.weak("Set a path such as Drums/Room in the track inspector. Folding only changes the arrangement view.");
        let mut paths = BTreeSet::new();
        for t in &self.project.tracks {
            let mut path = t.folder.as_str();
            while !path.is_empty() {
                paths.insert(path);
                path = path.rsplit_once('/').map_or("", |v| v.0);
            }
        }
        for path in paths {
            let folded = &mut self.timeline.folded_folders;
            let closed = folded.contains(path);
            if ui
                .button(format!("{}  {path}", if closed { "▸" } else { "▾" }))
                .clicked()
                && !folded.remove(path)
            {
                folded.insert(path.into());
            }
        }
        if !self.timeline.folded_folders.is_empty() && ui.button("Expand all").clicked() {
            self.timeline.folded_folders.clear();
        }
    }

    fn take_report(&mut self, ui: &mut egui::Ui, unlocked: bool) {
        self.take_comparison(ui, unlocked);
        ui.heading("Latest recording");
        if self.studio.last_takes.is_empty() {
            ui.weak("No audio recorded in this session.");
        }
        for line in &self.studio.last_takes {
            ui.label(line);
        }
        ui.separator();
        ui.heading("Gaps in active clips");
        let tempo = self.project.tempo_map();
        let meter = self.project.signature_map();
        let mut jump = None;
        let mut count = 0;
        for t in &self.project.tracks {
            for c in &t.audio_clips {
                if c.recording_errors > 0 {
                    ui.label(format!(
                        "{} · {} input stream errors",
                        c.name, c.recording_errors
                    ));
                }
                if count >= 256 {
                    break;
                }
                for (a, b) in c
                    .gap_ticks(&tempo, 0, u64::MAX)
                    .into_iter()
                    .take(256 - count)
                {
                    count += 1;
                    if ui
                        .add_enabled(
                            unlocked,
                            egui::Button::new(format!(
                                "Jump to {}    {}   ·   {} ticks",
                                meter.position(a),
                                t.name,
                                b - a
                            )),
                        )
                        .clicked()
                    {
                        jump = Some((t.id, c.id, a));
                    }
                }
            }
        }
        if count == 256 {
            ui.weak("Showing the first 256 gaps.");
        }
        if count == 0 {
            ui.weak("No padded gaps in the active takes.");
        }
        if let Some((t, c, a)) = jump {
            self.selected_track_id = Some(t);
            self.selected_clip = Some(SelectedClip::Audio(c));
            self.timeline.selection = vec![(t, SelectedClip::Audio(c))];
            self.bottom_tab = BottomTab::PianoRoll;
            self.focus.editor = crate::EditorFocus::Timeline;
            // The editor's tab-change handler already ran this frame: end a
            // note drag here so its preview note cannot hang.
            if let Some((tid, pitch)) = self.piano_roll.cancel_active_drag() {
                self.send_command(daw_core::Command::NoteOff {
                    track_id: tid,
                    pitch,
                });
            }
            self.timeline.folded_folders.clear();
            self.timeline.collapsed_groups.clear();
            self.jump_to(a);
        }
        ui.separator();
        let calibrated = if self.recording.calibrated_path.is_some() {
            "Measured"
        } else {
            "Manual"
        };
        ui.label(format!(
            "{calibrated} offset   {:+.2} ms   ·   {} stereo outputs",
            self.recording.offset_ms,
            self.available_output_pairs()
        ));
        ui.weak("For late takes, measure loopback in Audio & MIDI Settings with monitoring off. After reconnecting a device, check its channel map and recalibrate.");
        if ui.button("Audio & MIDI Settings").clicked() {
            self.layout.show_audio_settings = true;
        }
        if ui.button("Open device diagnostics").clicked() {
            self.reliability.open = true;
        }
    }

    fn mix_tools(&mut self, ui: &mut egui::Ui, unlocked: bool) {
        ui.heading("Mixer snapshots");
        ui.weak("Capture levels, pan, mute, solo, sends, trim, polarity and width. Recall leaves automation and plug-ins in place.");
        ui.add_enabled_ui(unlocked, |ui| {
            ui.horizontal_wrapped(|ui| {
                for (slot, name) in ["A", "B"].iter().enumerate() {
                    let saved = self.project.mixes[slot].is_some();
                    if ui
                        .button(format!(
                            "{} {name}",
                            if saved { "Replace" } else { "Store" }
                        ))
                        .clicked()
                    {
                        self.edit(Sync::NONE, |a| a.project.capture_mix(slot));
                    }
                    if ui
                        .add_enabled(saved, egui::Button::new(format!("Recall {name}")))
                        .clicked()
                    {
                        self.edit(Sync::TRACKS, |a| a.project.recall_mix(slot));
                    }
                }
            })
        });
        ui.separator();
        ui.heading("Master loudness");
        crate::theme::native_slider(
            ui,
            egui::Slider::new(&mut self.studio.target, -30.0..=-6.0)
                .step_by(0.5)
                .text("Target LUFS"),
        );
        if let Some(s) = &self.latest_telemetry
            && s.integrated_lufs.is_finite()
            && s.integrated_lufs > -90.
        {
            let gain = self.studio.target - s.integrated_lufs;
            ui.label(format!(
                "Integrated {:.1} LUFS   ·   Short-term {:.1}   ·   Momentary {:.1}",
                s.integrated_lufs, s.short_term_lufs, s.momentary_lufs
            ));
            ui.label(format!("Gain to target   {gain:+.1} dB"));
            let peak = self
                .meters
                .hold_left
                .max(self.meters.hold_right)
                .max(1e-6)
                .log10()
                * 20.;
            ui.label(format!(
                "Recent sample peak   {peak:.1} dBFS   ·   With gain   {:.1} dBFS",
                peak + gain
            ));
            if peak + gain > 0. {
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    "This gain would clip recent peaks. Lower the target or limit the master.",
                );
            }
            ui.weak(
                "Estimates use recent sample peaks. Check the full render for intersample peaks.",
            );
        } else {
            ui.weak("Play the mix to measure loudness.");
        }
    }

    fn library_tools(&mut self, ui: &mut egui::Ui) {
        ui.heading("Saved on this computer");
        ui.add(
            egui::TextEdit::singleline(&mut self.studio.name)
                .char_limit(48)
                .hint_text("Preset name"),
        );
        let name = self.studio.name.trim().to_owned();
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(!name.is_empty(), egui::Button::new("Save layout"))
                .clicked()
            {
                self.studio.library.layouts.insert(
                    name.clone(),
                    Workspace {
                        tab: match self.bottom_tab {
                            BottomTab::PianoRoll => 0,
                            BottomTab::Devices => 1,
                            BottomTab::Mixer => 2,
                        },
                        height: self.layout.arrange_height,
                        inspector: self.layout.show_synth_panel,
                        mixer_inspector: self.layout.show_mixer_inspector,
                        samples: self.samples.open,
                        keyboard: self.layout.show_keyboard_panel,
                        overview: self.transport.show_overview,
                        zoom: self.timeline.pixels_per_beat,
                    },
                );
            }
            if ui
                .add_enabled(
                    !name.is_empty() && !self.piano_roll.groove.is_empty(),
                    egui::Button::new("Save groove"),
                )
                .clicked()
            {
                self.studio
                    .library
                    .grooves
                    .insert(name.clone(), self.piano_roll.groove.clone());
            }
            if ui.button("Keyboard shortcuts").clicked() {
                self.layout.show_shortcuts = true;
                self.shortcuts.customize = true;
            }
        });
        ui.weak("Capture a groove in the piano roll, save it here and recall it in any project. Quantize with the sixteenth-note grid.");
        for (name, l) in self.studio.library.layouts.clone() {
            ui.horizontal(|ui| {
                if ui.button(format!("Layout · {name}")).clicked() {
                    self.layout.arrange_height = l.height;
                    self.layout.show_synth_panel = l.inspector;
                    self.layout.show_mixer_inspector = l.mixer_inspector;
                    self.layout.show_keyboard_panel = l.keyboard;
                    self.bottom_tab = match l.tab {
                        1 => BottomTab::Devices,
                        2 => BottomTab::Mixer,
                        _ => BottomTab::PianoRoll,
                    };
                    // Studio paints after the editor's tab-change handler.
                    self.focus.editor = match self.bottom_tab {
                        BottomTab::Mixer => crate::EditorFocus::Mixer,
                        BottomTab::PianoRoll
                            if matches!(self.selected_clip, Some(SelectedClip::Midi(_))) =>
                        {
                            crate::EditorFocus::PianoRoll
                        }
                        _ => crate::EditorFocus::Timeline,
                    };
                    // The editor's tab-change handler already ran this frame: end a
                    // note drag here so its preview note cannot hang.
                    if let Some((tid, pitch)) = self.piano_roll.cancel_active_drag() {
                        self.send_command(daw_core::Command::NoteOff {
                            track_id: tid,
                            pitch,
                        });
                    }
                    self.set_sample_browser_open(l.samples);
                    self.transport.show_overview = l.overview;
                    self.timeline.pixels_per_beat = l.zoom.clamp(0.01, 160.);
                }
                if ui.small_button("Remove").clicked() {
                    self.studio.library.layouts.remove(&name);
                }
            });
        }
        for (name, g) in self.studio.library.grooves.clone() {
            ui.horizontal(|ui| {
                if ui.button(format!("Groove · {name}")).clicked() {
                    self.piano_roll.groove = g
                        .into_iter()
                        .take(256)
                        .map(|v| v.clamp(-120, 120))
                        .collect();
                    self.piano_roll.groove_strength = 1.;
                }
                if ui.small_button("Remove").clicked() {
                    self.studio.library.grooves.remove(&name);
                }
            });
        }
    }

    fn plugin_tools(&mut self, ui: &mut egui::Ui, unlocked: bool) {
        ui.heading("Audio thread");
        ui.weak("Time per block as a percentage of the audio budget. Isolated slots show host and transfer cost only. Latency includes bridge buffering.");
        let rate = self
            .latest_telemetry
            .as_ref()
            .map_or(48000, |s| s.sample_rate);
        let mut chains: BTreeMap<u64, (f64, u64)> = BTreeMap::new();
        let mut rows = Vec::new();
        self.studio
            .measured
            .retain(|id, _| self.clap.instances.contains_key(id));
        for (&(track, role), rec) in &self.clap.mounted {
            let id = rec.instance_id;
            let Some(plugin) = self.clap.instances.get(&id) else {
                continue;
            };
            let stats = plugin.measure_processing(rate);
            let (old, cost) = self.studio.measured.entry(id).or_insert((stats, 0.));
            let frames = stats.frames.saturating_sub(old.frames);
            if frames >= u64::from(rate) / 4 && frames != 0 {
                *cost = stats.nanos.saturating_sub(old.nanos) as f64 * f64::from(rate)
                    / frames as f64
                    / 1e7;
                *old = stats;
            }
            let chain = chains.entry(track).or_default();
            chain.0 += *cost;
            chain.1 += stats.latency_frames;
            rows.push((track, role, id, *cost, stats.latency_frames));
        }
        if let Some((id, (cost, latency))) = chains.iter().max_by(|a, b| a.1.0.total_cmp(&b.1.0))
            && *cost > 0.
        {
            let name = self
                .project
                .track(*id)
                .map_or("Master", |t| t.name.as_str());
            ui.label(format!(
                "Busiest chain   {name}   ·   {cost:.2}%   ·   {latency} samples"
            ));
        }
        if rows.is_empty() {
            ui.weak("No plug-ins are mounted.");
        }
        if ui.button("Close all native windows").clicked() {
            for p in self.clap.instances.values_mut().filter(|p| p.editor_open()) {
                p.close_editor();
            }
        }
        rows.sort_by(|a, b| b.3.total_cmp(&a.3));
        for (track, role, id, cost, latency) in rows {
            let name = self
                .project
                .track(track)
                .map_or("Master", |t| t.name.as_str());
            let p = self.clap.instances.get_mut(&id).unwrap();
            ui.push_id(id, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(format!(
                        "{name} · {}   {cost:.2}%   {latency} smp",
                        p.plugin_name
                    ));
                    if p.editor_open() {
                        if ui.small_button("Close").clicked() {
                            p.close_editor();
                        }
                    } else if ui.small_button("Editor").clicked()
                        && let Err(e) = p.open_editor(&format!("{name} · {}", p.plugin_name))
                    {
                        self.studio.notice = e.to_string();
                        self.clap.editor_slot = Some((track, role));
                    }
                    if ui.small_button("Parameters").clicked() {
                        self.clap.editor_slot = Some((track, role));
                    }
                })
            });
        }
        ui.separator();
        if ui
            .add_enabled(
                unlocked,
                egui::Button::new("Capture current plug-in states"),
            )
            .clicked()
        {
            let failures = self.snapshot_all_clap_states_into_project();
            self.update_dirty_state();
            self.studio.notice = if self.poll_snapshot_failed(&failures) {
                "Some states could not be captured. See the status bar."
            } else {
                "States captured in the project. Save to keep them on disk."
            }
            .into();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn studio_tabs_render_and_mix_recall_undoes_as_one_edit() {
        let mut app = DawApp::new();
        let ctx = egui::Context::default();
        app.studio.open = true;
        app.project.tracks[0].folder = "Drums/Room".into();
        app.project.add_marker(0);
        app.project.add_marker(960);
        app.project.capture_mix(0);
        app.project.tracks[0].volume = 0.123;
        app.project.tracks[0].pan = 0.456;
        for tab in 0..=4 {
            app.studio.tab = tab;
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| app.draw_studio(ui.ctx()));
            output.textures_delta.clear();
        }
        let before = app.project.clone();
        app.edit(Sync::TRACKS, |app| app.project.recall_mix(0));
        assert_ne!(app.project, before);
        app.perform_undo(0.);
        assert_eq!(app.project, before);
    }
}
