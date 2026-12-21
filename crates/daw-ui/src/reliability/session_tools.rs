//! Session Reliability's Takes and Plug-ins pages: take comparison, the
//! session's recording log and gaps, and audio-thread cost per plug-in.
use crate::{BottomTab, DawApp, SelectedClip};
use egui::Ui;
use std::collections::BTreeMap;

impl DawApp {
    fn jump_to(&mut self, tick: u64) {
        let tx = self.audio.engine.as_mut().map(|ch| &mut ch.cmd_tx);
        self.transport
            .issue_seek_tick(tick, &mut self.project.transport, tx);
        self.timeline.scroll_to(tick);
    }

    /// Whether take and plug-in actions may change the project now.
    pub(super) fn session_tools_unlocked(&self) -> bool {
        self.recording.session.is_none()
            && !self.recording.is_finalizing()
            && !self.edits.dragging()
    }

    pub(super) fn take_report(&mut self, ui: &mut Ui, unlocked: bool) {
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
            // Show the gap: the arrangement takes keys again once this closes.
            self.reliability.open = false;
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
    }

    pub(super) fn plugin_tools(&mut self, ui: &mut Ui, unlocked: bool) {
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
                        if ui.add(crate::theme::Button::new("Close").small()).clicked() {
                            p.close_editor();
                        }
                    } else if ui
                        .add(crate::theme::Button::new("Editor").small())
                        .clicked()
                        && let Err(e) = p.open_editor(&format!("{name} · {}", p.plugin_name))
                    {
                        self.studio.notice = e.to_string();
                        self.clap.editor_slot = Some((track, role));
                    }
                    if ui
                        .add(crate::theme::Button::new("Parameters").small())
                        .clicked()
                    {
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
