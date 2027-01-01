use super::*;
use crate::app_state::Panes;

mod live_take;

/// What the "Devices below" button takes at the right end of the editor's tab row.
const DEVICES_BELOW_ROOM: f32 = 106.0;

impl DawApp {
    fn play_from_take(&mut self, tick: u64, ctx: &egui::Context, ui_time: f64) {
        self.transport.issue_seek_tick(
            tick,
            &mut self.project.transport,
            self.audio.engine.as_mut().map(|ch| &mut ch.cmd_tx),
        );
        if !self.project.transport.playing {
            self.run_command(CommandId::Play, ctx, ui_time);
        }
    }

    fn draw_record_panel(
        &mut self,
        ui: &mut egui::Ui,
        id: u64,
        map: daw_engine::InputChannelMap,
        ui_time: f64,
    ) {
        let track = self.project.track(id).unwrap();
        let last = track.audio_clips.last().map(|c| c.start_tick);
        let ready = track.armed && track.accepts_clips();
        let monitoring = self.recording.monitor_routes.contains(&(id, map));
        let checking = ui
            .scope_id()
            .with(("check_input", self.doc.generation, id, map.label()));
        // A hidden panel must not restart input testing when revisited.
        let frame = ui.ctx().cumulative_frame_nr();
        let mut check = ui.data(|d| {
            d.get_temp::<u64>(checking)
                .is_some_and(|seen| frame.saturating_sub(seen) <= 1)
        });
        let active = self.is_recording();
        let busy = self.recording.is_finalizing();
        let invalid = self
            .recording
            .live_input
            .as_ref()
            .is_some_and(|input| !map.available_on(input.capture_channels()));
        ui.label(theme::heading(format!(
            "{} · {} · {}",
            track.name,
            self.recording
                .input_device
                .as_deref()
                .unwrap_or("Default input"),
            map.label()
        )));
        ui.horizontal_wrapped(|ui| {
            // Checking the input is for before a take; the meter runs during one.
            if !active
                && ui
                    .add_enabled(
                        !busy,
                        egui::Button::new(if check { "Stop check" } else { "Check input" }),
                    )
                    .clicked()
            {
                check = !check;
                self.recording.input_failure = None;
            }
            if self.recording.input_failure.is_some() || active || self.layout.show_audio_settings {
                check = false;
            }
            ui.data_mut(|d| {
                if check {
                    d.insert_temp(checking, frame);
                } else {
                    d.remove::<u64>(checking)
                }
            });
            if check {
                self.recording.panel_meter = Some(map);
            }
            if check || monitoring || active {
                live_take::input_meter(ui, self.recording.input_level);
            }
            ui.label(if monitoring {
                "Monitoring on"
            } else {
                "Monitoring off"
            })
            .on_hover_text(
                "To hear yourself, turn on Monitor input in the menu beside the Record button. \
                 Use headphones: speakers can feed back.",
            );
            if ui.button("Input settings").clicked() {
                self.layout.show_audio_settings = true;
            }
        });
        if busy {
            ui.label("Finalizing recording…");
        } else if !ready {
            ui.label("Arm this track to record.");
        } else if invalid || self.recording.input_failure.is_some() {
            ui.label("Input unavailable. Check the device and channel in Input settings.");
        }
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    active || (ready && !busy && !invalid),
                    theme::Button::primary(if active {
                        "Stop recording".to_owned()
                    } else {
                        CommandId::Record.hint(ui.ctx(), "Record")
                    }),
                )
                .clicked()
            {
                self.run_command(CommandId::Record, ui.ctx(), ui_time);
            }
            if let Some(tick) = last
                && !active
                && !busy
                && ui.button("Play last take").clicked()
            {
                self.play_from_take(tick, ui.ctx(), ui_time);
            }
        });
        if let Some((peaks, rate)) = self
            .recording
            .session
            .as_ref()
            .filter(|_| active)
            .and_then(|session| session.waveform(id))
        {
            live_take::live_take(ui, peaks, rate);
        }
    }

    /// Release interactions when switching away from their owner.
    pub(crate) fn set_panes(&mut self, panes: Panes) {
        self.layout.arrange_panes = panes;
        self.display_panes(panes);
    }

    pub(super) fn restore_arrange_panes(&mut self) {
        // Keep the arrangement reachable when launching without a clip.
        let panes = match self.layout.arrange_panes {
            Panes::Editor if self.selected_clip.is_none() => Panes::Split,
            panes => panes,
        };
        self.display_panes(panes);
    }

    pub(super) fn display_panes(&mut self, panes: Panes) {
        if panes != Panes::Editor {
            self.reveal_timeline();
        }
        if panes == Panes::Timeline {
            if let Some((track_id, pitch)) = self.piano_roll.cancel_active_drag() {
                self.send_command(Command::NoteOff { track_id, pitch });
            }
            self.device_chain.strip_rect = None;
        } else if panes == Panes::Editor {
            self.timeline.cue_panel_open = false;
            self.focus.editor = if self.bottom_tab == BottomTab::Devices {
                EditorFocus::Devices
            } else {
                EditorFocus::PianoRoll
            };
        }
        self.layout.panes = panes;
    }

    /// Make room for an editor action without shrinking an already maximized editor.
    fn reveal_editor_pane(&mut self) {
        if self.layout.panes == Panes::Timeline {
            self.layout.panes = Panes::Split;
        }
    }

    /// An explicit edit always goes to the clicked tick. Linking also follows deliberate seeks.
    pub(crate) fn reveal_midi_tick(&mut self, tick: u64) {
        if let (Some(t), Some(SelectedClip::Midi(c))) = (self.selected_track_id, self.selected_clip)
            && let Some(clip) = self.project.clip(t, c)
            && clip.pattern.is_none()
            && (clip.start_tick..clip.start_tick.saturating_add(clip.length_ticks)).contains(&tick)
        {
            self.piano_roll.reveal = Some(((t, c), tick - clip.start_tick));
        }
    }

    fn draw_pane_tabs(&mut self, ui: &mut egui::Ui, ui_time: f64) {
        ui.horizontal_wrapped(|ui| {
            let ctx = ui.ctx().clone();
            // A compact step editor can expand on open, and recording can force
            // the arrangement back on screen. Reflect the actual split in both cases.
            let mut panes = if !self.timeline_visible(modal_focus::compact(&ctx)) {
                Panes::Editor
            } else if self.layout.panes == Panes::Timeline {
                Panes::Timeline
            } else {
                Panes::Split
            };
            if theme::tabs(
                ui,
                "pane_layout",
                &mut panes,
                &[
                    (Panes::Timeline, "Tracks"),
                    (Panes::Split, "Split"),
                    (Panes::Editor, "Editor"),
                ],
                &[
                    "Maximize arrangement",
                    "Show tracks and editor",
                    "Maximize editor",
                ],
                theme::Size::Small,
            ) {
                self.set_panes(panes);
            }
            if panes == Panes::Timeline {
                return;
            }
            let mut tab = self.bottom_tab;
            if theme::tabs(
                ui,
                "editor_pane_tab",
                &mut tab,
                &[
                    (BottomTab::PianoRoll, "Clip"),
                    (BottomTab::Devices, "Devices"),
                ],
                &[
                    &CommandId::ToggleDevices.hint(&ctx, "Edit the selected clip"),
                    &CommandId::ToggleDevices
                        .hint(&ctx, "Instrument and effects of the selected track"),
                ],
                theme::Size::Small,
            ) {
                self.bottom_tab = tab;
            }
            if self.bottom_tab == BottomTab::PianoRoll
                && !self.is_recording()
                && !self.recording.is_finalizing()
                && let (Some(track), Some(SelectedClip::Audio(id))) =
                    (self.selected_track_id, self.selected_clip)
                && let Some(clip) = self.project.audio_clip(track, id)
            {
                if clip.takes.len() > 1
                    && !clip.looped
                    && self.recording.session.is_none()
                    && ui
                        .add(crate::theme::Button::new("Compare takes").small())
                        .clicked()
                {
                    self.studio.show_takes();
                }
                if ui
                    // A small window needs the words' room for the chips beside it.
                    .add(
                        if ui.max_rect().width() < 800. {
                            theme::Button::icon(theme::Icon::Play)
                        } else {
                            theme::Button::new("Play Song from Here")
                        }
                        .small()
                        .accessible_label("Play Song from Here"),
                    )
                    .on_hover_text("Play the whole song from this clip's start")
                    .clicked()
                {
                    self.play_from_take(clip.start_tick, &ctx, ui_time);
                }
            }
            if self.bottom_tab == BottomTab::PianoRoll && !self.desk.open {
                ui.add_space(6.0);
                self.draw_target_chips(ui, DEVICES_BELOW_ROOM);
            }
            if self.bottom_tab == BottomTab::Devices {
                let name = if self.selected_track_id == Some(daw_core::MASTER_BUS_ID) {
                    Some("Master".to_owned())
                } else {
                    self.active_track_id()
                        .and_then(|id| self.project.track(id))
                        .map(|t| t.name.clone())
                };
                if let Some(name) = name {
                    // Whose devices these are, on the tabs' own row.
                    let font = theme::typography::label();
                    let room = ui.available_size_before_wrap().x - DEVICES_BELOW_ROOM;
                    let shown = theme::fit_label(ui, &name, font.clone(), room.max(40.));
                    ui.label(
                        egui::RichText::new(shown)
                            .font(font)
                            .color(theme::palette::text_muted()),
                    )
                    .on_hover_text(name);
                }
            }
            // A right-to-left child cannot wrap itself out of the preceding
            // target chips when the dock takes most of the available width.
            if ui.available_size_before_wrap().x < DEVICES_BELOW_ROOM {
                ui.end_row();
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let on = self.layout.devices_under;
                if ui
                    .add(
                        theme::Button::new("Devices below")
                            .small()
                            .kind(theme::Kind::Ghost)
                            .toggled(on, theme::role::accent(), theme::OnStyle::Tint)
                            .tooltip(CommandId::DevicesUnderEditor.hint(
                                &ctx,
                                if on {
                                    "Hide the devices under the clip editor"
                                } else {
                                    "Show the selected track's devices under the clip editor"
                                },
                            )),
                    )
                    .clicked()
                {
                    self.run_command(CommandId::DevicesUnderEditor, &ctx, ui_time);
                }
            });
        });
        ui.add_space(2.0);
    }

    /// Reveal the actual arrangement, not just its flag: a pattern board, the
    /// full-width Mixer or an expanded step editor can each cover the timeline.
    pub(super) fn reveal_timeline(&mut self) {
        self.layout.panes = Panes::Split;
        self.desk.board = None;
        if self.bottom_tab == BottomTab::Mixer {
            self.bottom_tab = self.last_pane_tab;
        }
        if let Some(target) = self.pattern_target() {
            self.step_editor.show_arrangement_for(target);
        }
        self.focus.editor = EditorFocus::Timeline;
    }

    pub(super) fn timeline_visible(&self, compact: bool) -> bool {
        if self.on_desk_board()
            || (self.layout.panes == Panes::Editor && !self.recording.timing_locked())
        {
            return false;
        }
        if self.layout.panes == Panes::Timeline {
            return self.bottom_tab != BottomTab::Mixer;
        }
        // Devices sits under the arrangement like the clip editor does; only the
        // mixer and an expanded step editor take the whole main area.
        if self.bottom_tab == BottomTab::Devices {
            return true;
        }
        self.bottom_tab == BottomTab::PianoRoll
            && (self.recording.session.is_some()
                || !self.pattern_target().is_some_and(|target| {
                    self.project
                        .track(target.0)
                        .is_some_and(|t| t.accepts_clips())
                        && self.step_editor.expanded(target, compact)
                }))
    }

    pub(super) fn draw_editor_panel(
        &mut self,
        ui: &mut egui::Ui,
        ui_time: f64,
        compact: bool,
        total_display_bars: u32,
        (previous_tab, previous_focus): (BottomTab, EditorFocus),
        edits: &mut FrameEdits,
    ) {
        // A palette edit belongs to this pass and to exactly one editor. Taking it
        // here also discards it if the user switched tabs or closed the clip.
        // Editor commands from the menu/palette must reach a rendered native editor.
        if self.desk.open && self.palette.edit.is_some() {
            self.desk.board = None;
        }
        let edit = self.palette.edit.take();
        if matches!(edit, Some((EditorFocus::PianoRoll, _))) {
            self.reveal_editor_pane();
        }
        let command_for = |target| edit.filter(|(owner, _)| *owner == target).map(|(_, id)| id);
        egui::CentralPanel::default().show(ui, |ui| {
            // A parked failed take outranks tips: it is data at risk.
            self.draw_unsaved_take_banner(ui, ui_time);
            self.draw_midi_learn_banner(ui, ui_time);
            if !self.on_desk_board() { self.cancel_desk_gesture(); }
            if self.desk.open {
                self.desk_nav(ui);
                if self.on_desk_board() {
                    self.draw_pattern_board(ui, ui_time, edits);
                    return;
                }
            }
            // Tips are about arranging and editing; the mixer gets the full height.
            if self.bottom_tab != BottomTab::Mixer {
                self.draw_tip_strip(ui);
            }
            if previous_tab != self.bottom_tab {
                // A tab click lands on the arrangement. A command that changed
                // the tab earlier this frame (Open Piano Roll, Create Clip, the
                // Editing preset, opening a project) already chose the focus.
                if self.focus.editor == previous_focus {
                    self.focus.editor = if self.bottom_tab == BottomTab::Mixer { EditorFocus::Mixer }
                        else { EditorFocus::Timeline };
                }
                if let Some((tid, pitch)) = self.piano_roll.cancel_active_drag() {
                    self.send_command(Command::NoteOff { track_id: tid, pitch });
                }
            }
            let avail_h = ui.available_height();
            // The arrangement fits its tracks (up to 8, then it scrolls) unless the user has
            // dragged the divider; double-clicking the divider returns to fit-to-tracks.
            let rows = self.project.tracks.len().clamp(1, 8) as f32;
            // Keep room for a usable clip editor (about a dozen piano-roll rows).
            let min_editor = if compact { 136.0 } else { 280.0 }
                // The Devices strip under the editor needs its own minimum.
                + if self.devices_strip_visible() {
                    crate::app_settings::DEVICES_UNDER_MIN_HEIGHT + DEVICES_DIVIDER_HEIGHT
                } else {
                    0.0
                };
            // The arrangement's toolbar, ruler and lanes above the tracks.
            // Its minimum adds part of a track row: any less and the track
            // list gets no room at all (egui then overflows it past the clip,
            // pushing the editor down behind a blank band).
            let arrange_header_h = 112.0
                + crate::timeline::sections_lane_height(&self.project)
                + if self.timeline.tempo_lane.visible { tempo_lane::HEIGHT } else { 0.0 };
            let min_timeline_h = (arrange_header_h + 44.0).min(avail_h * 0.6).max(92.0);
            let max_timeline_h = (avail_h - min_editor).max(min_timeline_h);
            let sublane_h: f32 = self
                .project
                .tracks
                .iter()
                .take(rows as usize)
                .filter(|track| !track.is_frozen())
                .map(|track| {
                    self.timeline
                        .automation_lanes
                        .get(&track.id)
                        .map_or(0, Vec::len) as f32
                        * crate::timeline::AUTO_LANE_HEIGHT
                        + self.timeline.take_lanes_height(track)
                })
                .sum();
            let master_sublane_h = if self.timeline.show_master_automation {
                self.timeline.row_height()
                    + self.timeline.master_auto_lanes.len() as f32
                        * crate::timeline::AUTO_LANE_HEIGHT
            } else {
                0.0
            };
            let rows_h: f32 = self
                .project
                .tracks
                .iter()
                .take(rows as usize)
                .map(|track| self.timeline.wanted_track_height(track))
                .sum();
            let fit_h = 112.0 + crate::timeline::sections_lane_height(&self.project) + rows_h + sublane_h + master_sublane_h
                + if self.timeline.tempo_lane.visible { tempo_lane::HEIGHT } else { 0.0 }
                + if self.project.tempo_points.is_empty() { 0.0 } else { 12.0 };
            let timeline_h = self
                .layout.arrange_height
                // Fit-to-tracks stops at a little over half the height, so a
                // busy song doesn't squeeze the editor below to a few rows.
                .unwrap_or(if compact {
                    fit_h.min(180.0)
                } else {
                    // The Devices strip shares the pane below, so the
                    // arrangement starts smaller to leave the editor rows.
                    fit_h.min((avail_h * if self.devices_strip_visible() { 0.38 } else { 0.55 }).max(220.0))
                })
                .clamp(min_timeline_h, max_timeline_h);
            // The docked Cue Desk adds its own height, taken from the editor
            // below (down to a few rows: while cueing, the song matters more
            // than the note editor); the divider keeps sizing the arrangement.
            let performing = self.performing();
            self.timeline.performing = performing;
            let cue_bar_h = if !self.timeline.cue_panel_open {
                0.0
            } else if performing && avail_h >= 530. {
                // Read from across the room: the sections take what the tracks
                // leave, and never less than the docked bar.
                (avail_h - fit_h - 4.0).clamp(216., (avail_h * 0.55).max(216.))
            } else if self.layout.panes == Panes::Timeline && avail_h >= 530. {
                216.
            } else if timeline_h >= 240.0 {
                132.0
            } else {
                80.0
            };
            // Take the bar from the arrangement before the editor: below about
            // 250 px the note editor is down to a row or two and stops being useful.
            let cue_max_h = (avail_h - if compact { 90.0 } else { 250.0 })
                .max(min_timeline_h + cue_bar_h)
                .max(timeline_h);
            let tracks_only =
                self.layout.panes == Panes::Timeline && self.bottom_tab != BottomTab::Mixer;
            let timeline_h = if performing {
                avail_h.max(64.)
            } else if tracks_only {
                (avail_h - 38.).max(64.)
            } else {
                (timeline_h + cue_bar_h).min(cue_max_h)
            };

            let mut new_pattern = false;
            let mut new_drum_track = false;
            let mut new_audio_track = false;
            let mut timeline_dirty = false;
            let mut audio_clips_dirty = false;
            let mut open_audio_modal = false;
            let mut timeline_seek = None;
            let mut timeline_cmds = Vec::new();
            let mut deleted_track_id = None;
            let mut duplicated_track_id = None;
            let mut save_template_track_id = None;
            let mut add_template = None;
            let mut track_render_action = None;
            let mut audio_command = None;
            let mut clip_process_request = None;
            let mut timeline_status = None;

            if self.timeline_visible(compact) {
                let (mut arrange_rect, _) = ui.allocate_exact_size(
                    egui::vec2(ui.available_width(), timeline_h),
                    egui::Sense::hover(),
                );
                // The Cue Desk docks as a bar on top of the arrangement, just
                // above the Sections lane that opens it.
                if self.timeline.cue_panel_open {
                    // Full height with the bar dial when there is room,
                    // otherwise a slim bar of launch pads.
                    let bar_h = cue_bar_h;
                    if arrange_rect.height() - bar_h >= arrange_header_h + 16.0 {
                        let bar = egui::Rect::from_min_size(
                            arrange_rect.min,
                            egui::vec2(arrange_rect.width(), bar_h),
                        );
                        arrange_rect.min.y = bar.bottom() + 4.0;
                        ui.scope_builder(egui::UiBuilder::new().max_rect(bar), |ui| {
                            ui.set_clip_rect(bar.intersect(ui.clip_rect()));
                            self.draw_cue_panel(ui);
                        });
                    } else {
                        self.timeline.cue_panel_open = false;
                        self.set_status(
                            "Make the arrangement taller to dock the Cue Desk",
                            false,
                            ui_time,
                        );
                    }
                }
                ui.scope_builder(egui::UiBuilder::new().max_rect(arrange_rect), |ui| {
                    ui.set_clip_rect(arrange_rect.intersect(ui.clip_rect()));
                    self.timeline.track_levels = self
                        .project
                        .tracks
                        .iter()
                        .map(|t| (t.id, self.mixer.track_level(t.id)))
                        .collect();
                    self.timeline.can_add_pattern = self.can_add_pattern();
                    let mut t_out = self.timeline.ui(
                        ui,
                        &mut self.project,
                        &self.audio_cache,
                        &mut self.selected_track_id,
                        &mut self.selected_clip,
                        &mut self.focus.editor,
                        self.transport.display_tick(),
                        total_display_bars,
                        Some(&self.recording),
                        command_for(EditorFocus::Timeline),
                    );
                    new_pattern = t_out.new_pattern;
                    new_drum_track = t_out.new_drum_track;
                    new_audio_track = t_out.new_audio_track;
                    timeline_dirty = t_out.sequence_dirty;
                    audio_clips_dirty = t_out.audio_clips_dirty || t_out.tempo_changed;
                    if t_out.full_engine_sync {
                        // Section edit: tempo points, frozen clips, routing
                        // and CLAP mounts all shifted — resync everything
                        // together instead of sequence/audio alone.
                        self.sync_project_to_engine(false, Some(ui_time));
                        timeline_dirty = false;
                        audio_clips_dirty = false;
                    } else if t_out.tempo_changed {
                        self.sync_tempo_to_engine();
                    }
                    if t_out.meter_changed {
                        self.send_command(Command::SwapSignatureMap(self.project.signature_map()));
                    }
                    open_audio_modal = t_out.open_audio_import_modal;
                    timeline_seek = t_out.seek_tick;
                    timeline_cmds = t_out.commands;
                    deleted_track_id = t_out.deleted_track_id;
                    duplicated_track_id = t_out.duplicate_track_id;
                    save_template_track_id = t_out.save_template_track_id;
                    add_template = t_out.add_template.take();
                    if t_out.refresh_templates {
                        self.refresh_track_templates();
                    }
                    track_render_action = t_out.track_render_action;
                    audio_command = t_out.audio_command.take();
                    clip_process_request = t_out.clip_process.take();
                    if t_out.open_clip_editor {
                        self.layout.panes = Panes::Split;
                        if let Some(tick) = t_out.edit_tick {
                            self.reveal_midi_tick(tick);
                        }
                        // From Devices the arrangement is still on screen, but
                        // the clip editor is not: show it, or focus lands on
                        // an editor that never draws.
                        self.bottom_tab = BottomTab::PianoRoll;
                        self.focus.editor = EditorFocus::PianoRoll;
                        ui.ctx().memory_mut(|m| m.stop_text_input());
                    }
                    if let Some(path) = t_out.relink_path {
                        self.files.picker = Some(FilePicker::RelinkAudio(path));
                    }
                    if let Some(hint) = self.timeline.hover_hint {
                        self.status_bar.hover_hint = Some(hint);
                    }
                    if let Some(message) = t_out.status.take() {
                        timeline_status = Some(message);
                    }
                    if t_out.loop_changed {
                        self.sync_loop_to_engine();
                    }
                    edits.gesture |= t_out.gesture_active;
                    edits.discrete |= t_out.discrete_edited;
                });
                let divider_min = min_timeline_h + cue_bar_h;
                // In a short pane the Cue Desk's cap can fall below the
                // minimum; never hand the divider an inverted range.
                let divider_max = (max_timeline_h + cue_bar_h)
                    .min(cue_max_h.max(max_timeline_h))
                    .max(divider_min);
                if !tracks_only && let Some(height) = arrange_divider(ui, timeline_h, divider_min, divider_max) {
                    self.layout.arrange_height = height.map(|h| (h - cue_bar_h).max(min_timeline_h));
                }
            }
            else {
                self.timeline.file_drop_target = None;
                self.timeline.file_drop_new_track_tick = None;
            }

            // A sample-browser drag released this frame lands on the target
            // the timeline computed from the pointer position. Take the
            // candidate once and branch inside it: taking again in an
            // else-if made the new-track branch unreachable.
            if let Some(path) = self.samples.drop_candidate.take() {
                if let Some((track_id, pad)) = self.device_chain.drum_rack_pad_drop.take() {
                    self.stop_sample_preview();
                    self.load_drum_pad_sample(track_id, pad, path, ui_time);
                } else if let Some((track_id, tick)) = self.timeline.file_drop_target {
                    self.stop_sample_preview();
                    let fit = self.samples.fit_for(&path);
                    self.import_fitted(vec![path], fit, track_id, tick);
                } else if let Some(tick) = self.timeline.file_drop_new_track_tick {
                    // Track creation waits for a successful decode (one
                    // atomic undo step via MediaUse::ImportNewTrack).
                    self.stop_sample_preview();
                    let fit = self.samples.fit_for(&path);
                    self.import_sample_new_track(path, fit, tick);
                }
            }

            if open_audio_modal {
                self.files.picker = Some(FilePicker::ImportAudio);
            }
            if let Some(message) = timeline_status {
                if message.starts_with("Deleted ") {
                    self.set_undoable_status(message, ui_time);
                } else {
                    self.set_status(message, false, ui_time);
                }
            }

            for cmd in timeline_cmds {
                self.send_command(cmd);
            }

            if new_pattern {
                self.run_command(CommandId::NewPattern, ui.ctx(), ui_time);
            }
            if new_audio_track {
                self.run_command(CommandId::AddAudioTrack, ui.ctx(), ui_time);
            }
            if new_drum_track && !self.edits.dragging() {
                self.new_drum_track();
            }
            if let Some(action) = track_render_action {
                edits.discrete |= self.request_track_render(action, ui_time);
            }
            if let Some((id, track, clip)) = audio_command
                && self.project.audio_clip(track, clip).is_some()
            {
                self.selected_track_id = Some(track);
                self.selected_clip = Some(SelectedClip::Audio(clip));
                if self.command_enabled(id, ui.ctx()) {
                    if id != CommandId::ConsolidateClip {
                        self.timeline.selection = vec![(track, SelectedClip::Audio(clip))];
                    }
                    self.run_command(id, ui.ctx(), ui_time);
                } else {
                    self.set_status("Finish recording or processing audio first", true, ui_time);
                }
            }
            if let Some((process, clips)) = clip_process_request {
                self.request_clip_process(process, &clips, ui_time);
            }
            if let Some(id) = duplicated_track_id {
                self.duplicate_track(id, ui_time);
                edits.discrete = true;
            }
            if let Some(id) = save_template_track_id {
                self.save_track_template(id, ui_time);
            }
            if let Some(path) = add_template {
                edits.discrete |= self.add_track_from_template(&path, ui_time);
            }
            if let Some(del_tid) = deleted_track_id
                && self.recording.protects_track(del_tid)
            {
                self.set_status("Finish recording before deleting this track", true, ui_time);
            } else if let Some(del_tid) = deleted_track_id
                && self.project.delete_track(del_tid)
            {
                let mut released = Vec::new();
                for (ids,pitch) in self.keys.qwerty_held.values_mut().chain(self.keys.mouse_held_note.iter_mut()) {
                    if ids.contains(&del_tid) {
                        ids.retain(|&id|id!=del_tid);
                        released.push(Command::NoteOff {track_id:del_tid, pitch:*pitch});
                    }
                }
                for cmd in released {
                    self.send_command(cmd);
                }
                self.send_command(Command::RemoveTrack { track_id: del_tid });
                self.sync_clap_plugins_to_engine(Some(ui_time));
                self.timeline.clear_track_ui_state(del_tid);
                self.sync_selection_bounds();
                timeline_dirty = true;
                audio_clips_dirty = true;
                edits.discrete = true;
                self.set_undoable_status("Deleted track", ui_time);
            }

            // Seeking mid-take would misplace the recording against the timeline.
            if let Some(tick) = timeline_seek.filter(|_| self.recording.session.is_none()) {
                if self.piano_roll.link_seeks {
                    self.reveal_midi_tick(tick);
                }
                let cmd_tx = self.audio.engine.as_mut().map(|c| &mut c.cmd_tx);
                self.transport
                    .issue_seek_tick(tick, &mut self.project.transport, cmd_tx);
            }

            if self.bottom_tab == BottomTab::Mixer {
                ui.separator();
            } else {
                // Perform is left from the header; its panes don't split.
                if !performing {
                    self.draw_pane_tabs(ui, ui_time);
                }
            }

            if tracks_only
                || self.layout.panes == Panes::Timeline && self.bottom_tab != BottomTab::Mixer
            {
                if timeline_dirty {
                    self.edits.queue_sync(edit::Sync::SEQUENCE);
                }
                if audio_clips_dirty {
                    self.edits.queue_sync(edit::Sync::AUDIO);
                }
                if tracks_only && self.layout.panes != Panes::Timeline {
                    ui.ctx().request_repaint();
                }
                return;
            }
            match self.bottom_tab {
                BottomTab::PianoRoll => {
                    // With the Devices strip on, the clip editor gets the top
                    // of the pane, then the divider, then the strip.
                    let strip = self.devices_strip_rects(ui.available_rect_before_wrap());
                    if strip.is_none() {
                        self.leave_devices_focus();
                    }
                    let editor_rect = strip.map_or_else(|| ui.available_rect_before_wrap(), |s| s.0);
                    ui.scope_builder(egui::UiBuilder::new().max_rect(editor_rect), |ui| {
                        if strip.is_some() {
                            ui.set_clip_rect(editor_rect.intersect(ui.clip_rect()));
                        }
                        let midi_clip_id = match self.selected_clip {
                            Some(SelectedClip::Midi(cid)) => Some(cid),
                            Some(SelectedClip::Audio(_)) | None => None,
                        };

                        if (midi_clip_id.is_none() || self.pattern_target().is_some()) && let Some((track_id, pitch)) = self.piano_roll.close_clip() {
                            self.send_command(Command::NoteOff { track_id, pitch });
                        }
                        if let (Some(tid), Some(SelectedClip::Audio(ac_id))) =
                            (self.selected_track_id, self.selected_clip)
                        {
                            self.draw_strip_silence(ui, ui_time);
                            let editor_out = self.audio_editor.ui(
                                ui,
                                &mut self.project,
                                tid,
                                ac_id,
                                &self.audio_cache,
                                self.transport.display_tick(),
                            );
                            if let Some(id) = editor_out.transcribe {
                                self.run_command(id, ui.ctx(), ui_time);
                            }
                            if editor_out.strip_silence {
                                self.run_command(CommandId::StripSilence, ui.ctx(), ui_time);
                            }
                            if editor_out.slice_to_sampler {
                                self.slice_clip_to_sampler(tid, ac_id, ui_time);
                            }
                            if editor_out.delete_clip {
                                if let Some(members) = self.project.linked_audio_members(tid, ac_id) {
                                    let clips: Vec<_> = members.into_iter()
                                        .map(|(track, id)| (track, SelectedClip::Audio(id))).collect();
                                    crate::clipboard::delete_clips(&mut self.project, &clips, self.timeline.auto_follow);
                                    timeline_dirty |= self.timeline.auto_follow;
                                    self.timeline.selection.clear();
                                    self.strip_silence = None;
                                    self.selected_clip = first_selected_clip(&self.project, Some(tid));
                                    audio_clips_dirty = true;
                                    edits.discrete = true;
                                } else {
                                    self.set_status(crate::timeline::LINK_WARNING, true, ui_time);
                                }
                            }
                            if let Some(path) = editor_out.relink_path {
                                self.files.picker = Some(FilePicker::RelinkAudio(path));
                            }
                            if let Some(path) = editor_out.retry_path {
                                self.relink_audio(path.clone(), path);
                            }
                            if let Some(process) = editor_out.clip_process {
                                self.request_clip_process(process, &[(tid, ac_id)], ui_time);
                            }
                            if let Some(tick) = editor_out.seek_tick
                                && self.recording.session.is_none()
                            {
                                let cmd_tx = self.audio.engine.as_mut().map(|c| &mut c.cmd_tx);
                                self.transport
                                    .issue_seek_tick(tick, &mut self.project.transport, cmd_tx);
                            }
                            if let Some(status) = editor_out.status {
                                self.set_status(status, true, ui_time);
                            }
                            edits.gesture |= editor_out.gesture_active;
                            edits.discrete |= editor_out.discrete_edited;
                            audio_clips_dirty |= editor_out.audio_clips_dirty;

                            if timeline_dirty {
                                self.edits.queue_sync(edit::Sync::SEQUENCE);
                            }
                            if audio_clips_dirty {
                                self.edits.queue_sync(edit::Sync::AUDIO);
                            }
                        } else if self.selected_clip.is_none()
                            && let Some(track) = self.selected_track_id.and_then(|id| self.project.track(id))
                            && let Some(map) = crate::recording::audio_map(track.input_source)
                        {
                            self.draw_record_panel(ui, track.id, map, ui_time);
                            // Cut/Delete can deselect the last audio clip and reveal
                            // this panel on the very frame the schedules changed.
                            if timeline_dirty {
                                self.edits.queue_sync(edit::Sync::SEQUENCE);
                            }
                            if audio_clips_dirty {
                                self.edits.queue_sync(edit::Sync::AUDIO);
                            }
                        } else if self.selected_clip.is_none() {
                            ui.vertical_centered(|ui| {
                                ui.add_space(12.0);
                                let populated = self.project.tracks.iter().any(|track| {
                                    !track.clips.is_empty() || !track.audio_clips.is_empty()
                                });
                                let can_create = self
                                    .selected_track_id
                                    .and_then(|id| self.project.track(id))
                                    .is_some_and(|track| track.accepts_clips());
                                let (heading, hint) = if populated && !can_create {
                                    ("Select a clip", "Pick a clip above to edit it, or select an instrument or audio track to add one.")
                                } else if populated {
                                    ("Select a clip", "Pick a clip above to edit it, or add one to the selected track.")
                                } else {
                                    ("Start arranging", "Create a clip, import audio or MIDI, or open the starter demo.")
                                };
                                ui.label(theme::heading(heading).size(20.0));
                                ui.add_space(2.0);
                                ui.label(
                                    egui::RichText::new(hint)
                                        .color(theme::palette::text_muted()),
                                );
                                ui.add_space(12.0);
                                ui.horizontal(|ui| {
                                    let width = if populated { 300.0 } else { 440.0 };
                                    ui.add_space(((ui.available_width() - width) / 2.0).max(0.0));
                                    if ui
                                        .add_enabled(
                                            can_create,
                                            theme::Button::primary("Create MIDI Clip").with_icon(theme::Icon::Plus).large(),
                                        )
                                        .on_disabled_hover_text(
                                            "Select an instrument or audio track first (return, group and frozen tracks can't hold clips)",
                                        )
                                        .clicked()
                                        && let Some(track) = self.selected_track_id
                                    {
                                        let meter = self.project.signature_map();
                                        let start = meter.floor(self.transport.playhead_tick, self.timeline.snap);
                                        self.selected_clip = self
                                            .project
                                            .add_clip(
                                                track,
                                                "MIDI Clip",
                                                start,
                                                self.project.new_clip_length(
                                                    start,
                                                    meter.shift_bars(start, 2).saturating_sub(start),
                                                ),
                                            )
                                            .map(SelectedClip::Midi);
                                        self.focus.editor = EditorFocus::PianoRoll;
                                        timeline_dirty = true;
                                        edits.discrete = true;
                                    }
                                    if ui.add(theme::Button::new("Import Audio or MIDI").large()).clicked() {
                                        self.files.picker = Some(FilePicker::ImportMedia);
                                    }
                                    if !populated && ui.add(theme::Button::new("Open Demo Song").large()).clicked() {
                                        self.request_project_action(ProjectAction::Demo, ui_time);
                                        self.edits.rebase_frame(&self.project);
                                    }
                                });
                            });
                            if timeline_dirty {
                                self.edits.queue_sync(edit::Sync::SEQUENCE);
                            }
                            if audio_clips_dirty {
                                self.edits.queue_sync(edit::Sync::AUDIO);
                            }
                        } else if let Some((tid, cid)) = self.pattern_target() {
                            self.draw_steps(ui, tid, cid, edits);
                            if timeline_dirty { self.edits.queue_sync(edit::Sync::SEQUENCE); }
                            if audio_clips_dirty { self.edits.queue_sync(edit::Sync::AUDIO); }
                        } else {
                            self.piano_roll.timing_locked = self.recording.timing_locked();
                            self.piano_roll.pitch_flash = self.meters.pitch_flash;
                            let p_out = self.piano_roll.ui(
                                ui,
                                &mut self.project,
                                self.selected_track_id,
                                midi_clip_id,
                                &mut self.focus.editor,
                                self.transport.display_tick(),
                                command_for(EditorFocus::PianoRoll),
                            );

                            if let Some(hint) = self.piano_roll.hover_hint {
                                self.status_bar.hover_hint = Some(hint);
                            }
                            if let Some((track_id, clip_id)) = p_out.switch_clip {
                                self.selected_track_id = Some(track_id);
                                self.selected_clip = Some(SelectedClip::Midi(clip_id));
                                self.bottom_tab = BottomTab::PianoRoll;
                            }
                            for (track_id, is_on, pitch, vel) in p_out.audition_events {
                                if is_on {
                                    self.send_command(Command::NoteOn {
                                        track_id,
                                        pitch,
                                        velocity: vel,
                                    });
                                } else {
                                    self.send_command(Command::NoteOff { track_id, pitch });
                                }
                            }

                            edits.gesture |= p_out.gesture_active;
                            edits.discrete |= p_out.discrete_edited;
                            if let Some(message) = p_out.status {
                                if message.starts_with("Cleared ") || message.starts_with("Deleted ") {
                                    self.set_undoable_status(message, ui_time);
                                } else {
                                    self.set_status(message, false, ui_time);
                                }
                            }
                            if p_out.open_shortcuts {
                                self.layout.show_shortcuts = true;
                            }
                            if let Some(tick) = p_out.seek_tick.filter(|_| self.recording.session.is_none()) {
                                let cmd_tx = self.audio.engine.as_mut().map(|c| &mut c.cmd_tx);
                                self.transport
                                    .issue_seek_tick(tick, &mut self.project.transport, cmd_tx);
                            }
                            if p_out.loop_changed {
                                self.sync_loop_to_engine();
                            }

                            if timeline_dirty || p_out.sequence_dirty {
                                self.edits.queue_sync(edit::Sync::SEQUENCE);
                            }
                            if audio_clips_dirty {
                                self.edits.queue_sync(edit::Sync::AUDIO);
                            }
                        }
                    });
                    match strip {
                        Some((editor_rect, divider, strip_rect)) => {
                            self.draw_devices_strip(ui, editor_rect, divider, strip_rect, ui_time, edits);
                        }
                        None => self.device_chain.strip_rect = None,
                    }
                }
                BottomTab::Devices => {
                    self.device_chain.strip_rect = None;
                    let (dc_gesture, dc_discrete) = self.draw_device_chain(ui, ui_time);
                    edits.gesture |= dc_gesture;
                    edits.discrete |= dc_discrete;
                    if timeline_dirty {
                        self.edits.queue_sync(edit::Sync::SEQUENCE);
                    }
                    if audio_clips_dirty {
                        self.edits.queue_sync(edit::Sync::AUDIO);
                    }
                }
                BottomTab::Mixer => {
                    self.device_chain.strip_rect = None;
                    if timeline_dirty {
                        self.edits.queue_sync(edit::Sync::SEQUENCE);
                    }
                    if audio_clips_dirty {
                        self.edits.queue_sync(edit::Sync::AUDIO);
                    }
                    // Built-in dynamics meters for the strips' GR bars.
                    let mut gr_levels: Vec<(u64, f32)> = Vec::new();
                    for ((tid, slot), rec) in &self.clap.mounted {
                        if slot.is_effect()
                            && matches!(
                                rec.config.plugin_id.as_str(),
                                daw_plugins::COMPRESSOR_ID | daw_plugins::LIMITER_ID | daw_plugins::DYNAMIC_EQ_ID | daw_plugins::LOOKAHEAD_EQ_ID
                            )
                            && let Some(value) = self
                                .clap
                                .instances
                                .get_mut(&rec.instance_id)
                                .and_then(|loaded| loaded.read_builtin_meter())
                        {
                            gr_levels.push((*tid, value));
                        }
                    }
                    // Native-editor window state per master insert, for the
                    // mixer strip's Window toggles.
                    let master_windows: Vec<(u64, bool, bool)> = self
                        .project
                        .master_effects
                        .iter()
                        .enumerate()
                        .map(|(index, _)| {
                            let role =
                                daw_engine::clap_host::ClapPluginRole::Effect(index as u8);
                            self.clap
                                .mounted
                                .get(&(daw_core::MASTER_BUS_ID, role))
                                .and_then(|record| {
                                    self.clap.instances.get_mut(&record.instance_id).map(|loaded| {
                                        (
                                            record.instance_id,
                                            loaded.has_editor(),
                                            loaded.editor_open(),
                                        )
                                    })
                                })
                                .unwrap_or((0, false, false))
                        })
                        .collect();
                    self.mixer.playhead_tick = self.transport.playhead_tick;
                    self.mixer.midi_learn_mode = self.midi_learn.mode;
                    self.mixer.midi_learn_target = self.midi_learn.target.clone();
                    self.mixer.available_output_pairs = self.available_output_pairs();
                    self.mixer.global_auto_mode = self.timeline.auto_write_mode;
                    let m_out = self.mixer.ui(
                        ui,
                        &mut self.project,
                        &mut self.selected_track_id,
                        compact,
                        &self.clap.discovered,
                        &mut self.samples,
                        &gr_levels,
                        &master_windows,
                    );
                    if self.mixer.field_mode {
                        self.draw_mixer_field(ui, ui_time, edits);
                    }
                    if let Some(rect) = m_out.channel_rect {
                        let (gesture, discrete) = self.draw_channel_panel(ui, rect, ui_time);
                        edits.gesture |= gesture;
                        edits.discrete |= discrete;
                    }
                    let mixer_gesture = m_out.gesture_active;
                    for cmd in m_out.commands {
                        if mixer_gesture {
                            match &cmd {
                                Command::SetTrackVolume { track_id, volume } => {
                                    self.note_auto_write_with_snapshot(
                                        *track_id,
                                        auto_write::AutoLaneKind::Volume,
                                        *volume,
                                        ui_time,
                                        self.edits.frame_before().cloned(),
                                    );
                                }
                                Command::SetTrackPan { track_id, pan } => {
                                    self.note_auto_write_with_snapshot(
                                        *track_id,
                                        auto_write::AutoLaneKind::Pan,
                                        *pan,
                                        ui_time,
                                        self.edits.frame_before().cloned(),
                                    );
                                }
                                Command::SetMasterVolume(volume) => {
                                    self.note_auto_write_with_snapshot(
                                        daw_core::MASTER_BUS_ID,
                                        auto_write::AutoLaneKind::Volume,
                                        *volume,
                                        ui_time,
                                        self.edits.frame_before().cloned(),
                                    );
                                }
                                _ => {}
                            }
                        }
                        self.send_command(cmd);
                    }
                    if let Some((tid, kind, value)) = m_out.auto_write {
                        self.note_auto_write_with_snapshot(
                            tid,
                            kind,
                            value,
                            ui_time,
                            self.edits.frame_before().cloned(),
                        );
                    }
                    // Right-click Automate / MIDI Learn / Master devices
                    // (UX Batch 1.1 + 3.4).
                    if let Some((track_id, param)) = m_out.open_auto_lane {
                        if track_id != daw_core::MASTER_BUS_ID && self.selected_track_id != Some(track_id) {
                            self.selected_track_id = Some(track_id);
                            self.selected_clip = first_selected_clip(&self.project, Some(track_id));
                        }
                        self.reveal_timeline();
                        if track_id == daw_core::MASTER_BUS_ID {
                            self.timeline.show_master_automation = true;
                            if !self.timeline.master_auto_lanes.contains(&param) {
                                self.timeline.master_auto_lanes.push(param);
                            }
                        } else {
                            let lanes =
                                self.timeline.automation_lanes.entry(track_id).or_default();
                            if !lanes.contains(&param) {
                                lanes.push(param);
                            }
                        }
                    }
                    if let Some(target) = m_out.learn_target {
                        self.midi_learn.mode = true;
                        self.arm_midi_learn(target, ui_time);
                    }
                    if m_out.select_master_devices {
                        self.reveal_editor_pane();
                        self.bottom_tab = BottomTab::Devices;
                        self.selected_track_id = Some(daw_core::MASTER_BUS_ID);
                    }
                    if let Some(action) = m_out.track_render_action {
                        edits.discrete |= self.request_track_render(action, ui_time);
                    }
                    if let Some(id) = m_out.duplicate_track_id {
                        self.duplicate_track(id, ui_time);
                        edits.discrete = true;
                    }
                    if let Some(delay) = m_out.add_return {
                        self.add_return(delay, ui_time);
                        edits.discrete = true;
                    }
                    if m_out.open_submix {
                        self.open_submix();
                    }
                    if m_out.add_group {
                        self.add_group(ui_time);
                        edits.discrete = true;
                    }
                    // Deferred mixer FX edits: each is one undoable edit
                    // through the funnel (plug-in state folded in first, one
                    // undo step, frame snapshot rebased so other mixer edits
                    // this frame still record).
                    if let Some((track_id, fx_idx)) = m_out.fx_remove_request {
                        self.edit(edit::Sync::PLUGINS, |app| {
                            app.apply_fx_remove(track_id, fx_idx)
                        });
                    }
                    if let Some((track_id, config)) = m_out.fx_add_request {
                        let plugin_id = config.plugin_id.clone();
                        let mut inserted = false;
                        self.edit(edit::Sync::CLAP | edit::Sync::SEQUENCE, |app| {
                            if let Some(track) = app.project.track_mut(track_id)
                                && !track.is_frozen()
                                && !track.is_vca()
                                && track.clap_effects.len() < daw_core::MAX_TRACK_EFFECTS
                            {
                                track.clap_effects.push(config);
                                inserted = true;
                            }
                        });
                        if inserted && !self.edits.last_edit_rejected() {
                            self.samples.note_recent_plugin(&plugin_id);
                        }
                    }
                    if let Some((src_track, src_idx, dst_track, dst_idx, clone)) =
                        m_out.fx_drop_request
                    {
                        self.edit(edit::Sync::PLUGINS, |app| {
                            app.apply_fx_drop(src_track, src_idx, dst_track, dst_idx, clone)
                        });
                    }
                    // Deferred master-bus structural edits, same ordering.
                    if m_out.master_fx_remove_request.is_some()
                        || m_out.master_fx_bypass_request.is_some()
                        || m_out.master_fx_add_request.is_some()
                    {
                        let mut inserted_plugin = None;
                        self.edit(edit::Sync::PLUGINS, |app| {
                            if let Some(index) = m_out.master_fx_remove_request
                                && index < app.project.master_effects.len()
                            {
                                app.project.master_effects.remove(index);
                            }
                            if let Some(index) = m_out.master_fx_bypass_request
                                && let Some(cfg) = app.project.master_effects.get_mut(index)
                            {
                                cfg.bypassed = !cfg.bypassed;
                            }
                            if let Some(cfg) = m_out.master_fx_add_request.clone()
                                && app.project.master_effects.len() < daw_core::MAX_TRACK_EFFECTS
                            {
                                inserted_plugin = Some(cfg.plugin_id.clone());
                                app.project.master_effects.push(cfg);
                            }
                        });
                        if let Some(id) = inserted_plugin
                            && !self.edits.last_edit_rejected()
                        {
                            self.samples.note_recent_plugin(&id);
                        }
                    }
                    if m_out.master_effects_changed {
                        self.edits.queue_sync(edit::Sync::PLUGINS);
                    }
                    if m_out.effects_changed {
                        self.edits.queue_sync(edit::Sync::PLUGINS);
                    }
                    if let Some(track_id) = m_out.open_device_chain {
                        self.reveal_editor_pane();
                        self.selected_track_id = Some(track_id);
                        self.bottom_tab = BottomTab::Devices;
                    }
                    if let Some(role) = m_out.open_master_editor {
                        self.clap.editor_slot = Some((daw_core::MASTER_BUS_ID, role));
                    }
                    if let Some((id, title)) = m_out.toggle_master_window {
                        self.toggle_clap_window(id, &title, ui_time);
                    }
                    if m_out.show_inspector {
                        self.layout.inspector_tab = m_out.inspector_tab;
                        self.clap.focus_add_insert = self.selected_track_id.filter(|_| m_out.focus_add_insert);
                        *self.inspector_open_mut(compact) = true;
                    }
                    edits.gesture |= m_out.gesture_active;
                    edits.discrete |= m_out.discrete_edited;
                }
            }
        });
    }
}

/// Height of the draggable bar between the clip editor and the Devices strip.
const DEVICES_DIVIDER_HEIGHT: f32 = 9.0;
/// Clip-editor height kept above the Devices strip before the strip shrinks.
const MIN_CLIP_EDITOR_ABOVE_DEVICES: f32 = 170.0;
/// The editor's share of a pane too short for both minimums: a few rows of
/// notes and the velocity lane, leaving the strip its first row of buttons.
const SHORT_PANE_CLIP_EDITOR: f32 = 158.0;

impl DawApp {
    /// The Devices strip shows under the clip editor (View > Devices Under
    /// Clip Editor, on the Clip tab, with a track or Master to show).
    pub(crate) fn devices_strip_visible(&self) -> bool {
        self.layout.panes != Panes::Timeline
            && self.layout.devices_under
            && self.bottom_tab == BottomTab::PianoRoll
            && (self.active_track_id().is_some() || self.master_selected())
    }

    /// Splits the clip pane into `(editor, divider, strip)`, or `None` when
    /// the strip is hidden. The strip keeps its saved height while the editor
    /// keeps a usable minimum; in a short pane the strip gives up height
    /// first, down to a third, so notes and velocity stay on screen.
    fn devices_strip_rects(
        &self,
        pane: egui::Rect,
    ) -> Option<(egui::Rect, egui::Rect, egui::Rect)> {
        use crate::app_settings::{DEVICES_UNDER_MAX_HEIGHT, DEVICES_UNDER_MIN_HEIGHT};
        if !self.devices_strip_visible() {
            return None;
        }
        let room = (pane.height() - DEVICES_DIVIDER_HEIGHT).max(0.0);
        let strip_h = if room >= MIN_CLIP_EDITOR_ABOVE_DEVICES + DEVICES_UNDER_MIN_HEIGHT {
            self.layout.devices_under_height.clamp(
                DEVICES_UNDER_MIN_HEIGHT,
                (room - MIN_CLIP_EDITOR_ABOVE_DEVICES).min(DEVICES_UNDER_MAX_HEIGHT),
            )
        } else {
            (room - SHORT_PANE_CLIP_EDITOR)
                .max(room / 3.0)
                .min(DEVICES_UNDER_MIN_HEIGHT)
                .floor()
        };
        let divider_top = pane.bottom() - strip_h - DEVICES_DIVIDER_HEIGHT;
        let editor = egui::Rect::from_min_max(pane.min, egui::pos2(pane.right(), divider_top));
        let divider = egui::Rect::from_min_size(
            egui::pos2(pane.left(), divider_top),
            egui::vec2(pane.width(), DEVICES_DIVIDER_HEIGHT),
        );
        let strip = egui::Rect::from_min_max(egui::pos2(pane.left(), divider.bottom()), pane.max);
        Some((editor, divider, strip))
    }

    /// View > Devices Under Clip Editor. Turning it on from the Devices tab
    /// returns to the clip editor so both show.
    pub(crate) fn set_devices_under(&mut self, on: bool) {
        self.layout.devices_under = on;
        if on && self.bottom_tab == BottomTab::Devices {
            self.bottom_tab = BottomTab::PianoRoll;
        }
        if !on {
            self.leave_devices_focus();
        }
    }

    /// Shows the selected track's devices: in the strip when the clip editor
    /// is in use (the inspector's "Show in Devices"), otherwise in the
    /// Devices tab.
    pub(crate) fn show_selected_track_devices(&mut self) {
        self.reveal_editor_pane();
        if self.bottom_tab == BottomTab::PianoRoll
            && (self.selected_clip.is_some() || self.layout.devices_under)
        {
            self.set_devices_under(true);
        } else {
            self.bottom_tab = BottomTab::Devices;
        }
    }

    /// After loading a plug-in: keep the strip if it already shows the
    /// devices, otherwise switch to the Devices tab.
    pub(crate) fn reveal_devices(&mut self) {
        self.reveal_editor_pane();
        if !self.devices_strip_visible() {
            self.bottom_tab = BottomTab::Devices;
        }
    }

    /// The audio clip editor has no keys of its own: Delete, Copy, Duplicate
    /// and the arrows act on the clip as they do in the arrangement. Opening
    /// a clip, a song or the Devices strip focuses the editor pane whatever
    /// the clip holds, so pass the keys on while the arrangement can take them.
    pub(crate) fn focus_audio_clip_keys(&mut self, compact: bool) {
        if self.focus.editor == EditorFocus::PianoRoll
            && self.bottom_tab == BottomTab::PianoRoll
            && matches!(self.selected_clip, Some(SelectedClip::Audio(_)))
            && self.timeline_visible(compact)
        {
            self.focus.editor = EditorFocus::Timeline;
        }
    }

    /// The strip went away: hand the keys back to an editor that is shown.
    fn leave_devices_focus(&mut self) {
        if self.focus.editor == EditorFocus::Devices {
            self.focus.editor = if self.selected_clip.is_some() {
                EditorFocus::PianoRoll
            } else {
                EditorFocus::Timeline
            };
        }
    }

    /// Shift+Tab with the strip showing moves the keyboard between the clip
    /// editor and the device cards. Returns `false` when the strip is hidden,
    /// so the shortcut swaps the pane's tabs as before.
    pub(crate) fn toggle_devices_strip_focus(&mut self, ctx: &egui::Context) -> bool {
        if !self.devices_strip_visible() {
            return false;
        }
        if self.focus.editor == EditorFocus::Devices {
            self.focus.editor = EditorFocus::PianoRoll;
            self.device_chain.strip_focus_request = false;
            self.device_chain.strip_clear_focus = true;
            ctx.memory_mut(|m| m.stop_text_input());
        } else {
            self.focus.editor = EditorFocus::Devices;
            self.device_chain.strip_focus_request = true;
        }
        true
    }

    /// The divider and the selected track's device chain under the clip
    /// editor. Edits merge into the frame's undo flags like the editor's.
    fn draw_devices_strip(
        &mut self,
        ui: &mut egui::Ui,
        editor_rect: egui::Rect,
        divider: egui::Rect,
        strip_rect: egui::Rect,
        ui_time: f64,
        edits: &mut FrameEdits,
    ) {
        use crate::app_settings::{
            DEVICES_UNDER_DEFAULT_HEIGHT, DEVICES_UNDER_MAX_HEIGHT, DEVICES_UNDER_MIN_HEIGHT,
        };
        let response = ui
            .interact(
                divider,
                ui.scope_id().with("devices_under_divider"),
                egui::Sense::click_and_drag(),
            )
            .on_hover_text("Drag to resize the Devices strip · double-click to reset");
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Splitter, true, "Resize Devices strip")
        });
        let active = response.hovered() || response.dragged();
        if active {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
        }
        let color = if active {
            theme::role::accent()
        } else {
            theme::palette::BORDER
        };
        ui.painter().hline(
            divider.x_range(),
            divider.center().y,
            egui::Stroke::new(if active { 2.0 } else { 1.0 }, color),
        );
        ui.painter().rect_filled(
            egui::Rect::from_center_size(divider.center(), egui::vec2(28.0, 3.0)),
            1.5,
            if active {
                theme::role::accent()
            } else {
                theme::palette::BORDER_STRONG
            },
        );
        if response.double_clicked() {
            self.layout.devices_under_height = DEVICES_UNDER_DEFAULT_HEIGHT;
        } else if response.dragged() {
            // Dragging down grows the editor and shrinks the strip.
            let max = (strip_rect.height() + editor_rect.height() - MIN_CLIP_EDITOR_ABOVE_DEVICES)
                .clamp(DEVICES_UNDER_MIN_HEIGHT, DEVICES_UNDER_MAX_HEIGHT);
            self.layout.devices_under_height = (strip_rect.height() - response.drag_delta().y)
                .clamp(DEVICES_UNDER_MIN_HEIGHT, max);
        }

        let focused = self.focus.editor == EditorFocus::Devices;
        let mut hide = false;
        ui.scope_builder(egui::UiBuilder::new().max_rect(strip_rect), |ui| {
            ui.set_clip_rect(strip_rect.intersect(ui.clip_rect()));
            ui.horizontal(|ui| {
                let name = if self.master_selected() {
                    "Master".to_owned()
                } else {
                    self.active_track_id()
                        .and_then(|id| self.project.track(id))
                        .map_or_else(String::new, |t| t.name.clone())
                };
                let heading = theme::editor_heading(ui, &format!("Devices · {name}"), focused);
                if heading.clicked() {
                    self.focus.editor = EditorFocus::Devices;
                }
                if std::mem::take(&mut self.device_chain.strip_focus_request) {
                    // Tab continues from here into the device cards.
                    heading.request_focus();
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    hide = ui
                        .add(
                            theme::Button::icon(theme::Icon::Close)
                                .small()
                                .kind(theme::Kind::Ghost)
                                .tooltip(
                                    "Hide the Devices strip (View ▸ Devices Under Clip Editor)",
                                ),
                        )
                        .clicked();
                    ui.label(
                        egui::RichText::new(CommandId::ToggleDevices.hint(ui.ctx(), "Switch keys"))
                            .small()
                            .color(theme::palette::text_faint()),
                    );
                });
            });
            let (gesture, discrete) = self.draw_device_chain(ui, ui_time);
            edits.gesture |= gesture;
            edits.discrete |= discrete;
        });
        self.device_chain.strip_rect = Some(strip_rect);
        if hide {
            self.set_devices_under(false);
            return;
        }

        // A press in the strip gives it the keys; a press in the clip editor
        // takes them back (the piano roll also claims them itself).
        if let Some(origin) = ui.input(|i| {
            i.pointer
                .any_pressed()
                .then(|| i.pointer.press_origin())
                .flatten()
        }) {
            if strip_rect.contains(origin) {
                self.focus.editor = EditorFocus::Devices;
            } else if editor_rect.contains(origin) && self.focus.editor == EditorFocus::Devices {
                self.focus.editor = EditorFocus::PianoRoll;
            }
        }
        if std::mem::take(&mut self.device_chain.strip_clear_focus) {
            ui.ctx().memory_mut(|m| m.stop_text_input());
            self.device_chain.strip_last_focused = None;
            return;
        }
        // Tab traversal: follow egui's widget focus across the two panes.
        let widget = ui.ctx().memory(|m| m.focused());
        if widget != self.device_chain.strip_last_focused {
            self.device_chain.strip_last_focused = widget;
            if let Some(rect) = widget
                .and_then(|id| ui.ctx().read_response(id))
                .map(|r| r.rect)
            {
                if strip_rect.contains(rect.center()) {
                    self.focus.editor = EditorFocus::Devices;
                } else if editor_rect.contains(rect.center())
                    && self.focus.editor == EditorFocus::Devices
                {
                    self.focus.editor = EditorFocus::PianoRoll;
                }
            }
        }
    }
}
