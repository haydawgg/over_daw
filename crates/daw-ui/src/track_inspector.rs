//! Track controls, built-in synthesis, and plug-in rack layout.

use crate::theme::PickerExt as _;
use daw_core::{Command, Waveform};
use daw_engine::clap_host::ClapPluginRole;
use eframe::egui;

use crate::{
    DawApp, color_swatches, mixer, recording::set_track_armed, theme, track_accent_color,
    track_slider_undo,
};

/// Width a slider row loses beyond `slider_width` (its thumb and live
/// marker overhang the rail). Leaving it out let the inspector grow a few
/// pixels wider every frame until it hit its maximum width.
const SLIDER_OVERHANG: f32 = 6.0;

/// Panel height that holds the channel header and every section open.
const ROOMY_INSPECTOR: f32 = 800.0;

#[derive(Clone, Copy)]
enum InspectorOutputChoice {
    Master,
    Bus(u64),
    Hardware(u8),
}

/// Output destination dropdown shared by instrument and return inspector
/// cards. Returns whether the track's routing changed.
fn track_output_dropdown(
    ui: &mut egui::Ui,
    id: String,
    track: &mut daw_core::Track,
    outputs: &[(u64, String)],
    available_pairs: usize,
) -> bool {
    let current_hw = track.hardware_output;
    let current_bus = track.output_bus;
    let current = if let Some(pair) = current_hw {
        let mut label = mixer::hardware_output_label(pair);
        if usize::from(pair) >= available_pairs {
            label.push_str(" (unavailable)");
        }
        label
    } else {
        current_bus
            .and_then(|gid| {
                outputs
                    .iter()
                    .find(|(id, _)| *id == gid)
                    .map(|(_, name)| name.clone())
            })
            .unwrap_or_else(|| "Master".to_owned())
    };
    let hardware_choices = mixer::hardware_output_choices(available_pairs, current_hw);
    let mut chosen: Option<InspectorOutputChoice> = None;
    theme::Dropdown::new(id, format!("Output: {current}"))
        .small()
        .width(160.0)
        .tooltip("Route to Master, a group/return bus, or a direct hardware output pair (bypasses Master)")
        .show(ui, |ui| {
            if ui
                .selectable_label(current_hw.is_none() && current_bus.is_none(), "Master")
                .clicked()
            {
                chosen = Some(InspectorOutputChoice::Master);
                ui.close();
            }
            for (gid, gname) in outputs {
                if ui
                    .selectable_label(current_hw.is_none() && current_bus == Some(*gid), gname)
                    .clicked()
                {
                    chosen = Some(InspectorOutputChoice::Bus(*gid));
                    ui.close();
                }
            }
            ui.separator();
            ui.label(theme::micro_heading("Hardware outputs"));
            for pair in hardware_choices {
                let mut label = mixer::hardware_output_label(pair);
                if usize::from(pair) >= available_pairs {
                    label.push_str(" (unavailable)");
                }
                if ui
                    .selectable_label(current_hw == Some(pair), label)
                    .clicked()
                {
                    chosen = Some(InspectorOutputChoice::Hardware(pair));
                    ui.close();
                }
            }
        });
    let Some(choice) = chosen else {
        return false;
    };
    match choice {
        InspectorOutputChoice::Master => {
            let changed = current_bus.is_some() || current_hw.is_some();
            track.output_bus = None;
            track.hardware_output = None;
            changed
        }
        InspectorOutputChoice::Bus(id) => {
            let changed = current_bus != Some(id) || current_hw.is_some();
            track.output_bus = Some(id);
            track.hardware_output = None;
            changed
        }
        InspectorOutputChoice::Hardware(pair) => {
            let changed = current_hw != Some(pair) || current_bus.is_some();
            track.output_bus = None;
            track.hardware_output = Some(pair);
            changed
        }
    }
}

/// Whether the track is an audio track to the person looking at it: it holds
/// or records audio and has no notes. The badge and the routing summary both
/// go by this, so they never disagree.
fn plays_audio(track: &daw_core::Track) -> bool {
    track.clips.is_empty()
        && (!track.audio_clips.is_empty() || track.input_source != daw_core::TrackInputSource::Midi)
}

/// What the folded routing section says: where MIDI comes from, then what the
/// track records. `audio_only` leaves out the MIDI port, which is hidden too.
fn io_summary(track: &daw_core::Track, audio_only: bool) -> String {
    let records = match track.input_source {
        daw_core::TrackInputSource::Midi => "MIDI",
        daw_core::TrackInputSource::AudioMono(_) => "Audio Mono",
        daw_core::TrackInputSource::AudioStereo(_) => "Audio Stereo",
    };
    match track.midi_input_port.as_deref() {
        // Imported audio on a track that was never set to record audio.
        None if plays_audio(track) && records == "MIDI" => "Audio clips".to_owned(),
        _ if audio_only => records.to_owned(),
        port => format!("{} · {records}", port.unwrap_or("All MIDI")),
    }
}

impl DawApp {
    /// The inspector visibility flag for the current window size and view.
    pub(crate) fn inspector_open_mut(&mut self, compact: bool) -> &mut bool {
        if compact {
            &mut self.layout.show_compact_inspector
        } else if self.bottom_tab == crate::BottomTab::Mixer {
            &mut self.layout.show_mixer_inspector
        } else if self.performing() {
            &mut self.layout.show_perform_inspector
        } else {
            &mut self.layout.show_synth_panel
        }
    }

    pub(super) fn show_track_inspector(
        &mut self,
        ui: &mut egui::Ui,
        ui_time: f64,
        compact: bool,
        gesture_active: &mut bool,
        discrete_edited: &mut bool,
    ) {
        if self.layout.show_compact_inspector && compact {
            let ctx = ui.ctx();
            let mut open = true;
            egui::Window::new(crate::theme::window_title("Track Inspector"))
                .id(crate::modal_focus::Window::Inspector.id())
                .open(&mut open)
                .collapsible(false)
                .default_width(245.0)
                .max_height((ctx.input(|i| i.content_rect().height()) - 110.0).max(180.0))
                .show(ctx, |ui| {
                    self.draw_track_inspector(ui, ui_time, gesture_active, discrete_edited);
                });
            self.layout.show_compact_inspector = open;
        } else if !compact {
            let mut open = *self.inspector_open_mut(false);
            // Arrange, Mixer and Perform remember their own inspector state. Switching views
            // shows the destination's state at once; only an explicit toggle slides.
            let view = (
                self.bottom_tab == crate::BottomTab::Mixer,
                self.performing(),
            );
            let view_id = egui::Id::unique("inspector_view");
            let ctx = ui.ctx().clone();
            if ctx
                .data(|d| d.get_temp::<(bool, bool)>(view_id))
                .is_some_and(|was| was != view)
            {
                // The panel's own expansion animation (egui keys it by the panel id).
                ctx.animate_bool_with_time(
                    ui.scope_id().with("synth_panel").with("animation"),
                    open,
                    0.0,
                );
            }
            ctx.data_mut(|d| d.insert_temp(view_id, view));
            let shown = egui::Panel::left("synth_panel")
                .default_size(self.layout.inspector_width)
                .min_size(240.0)
                .max_size(420.0)
                .frame(
                    egui::Frame::side_top_panel(ui.style())
                        .inner_margin(egui::Margin::symmetric(10, 8)),
                )
                .show_collapsible(ui, &mut open, |ui| {
                    self.draw_track_inspector(ui, ui_time, gesture_active, discrete_edited);
                });
            // Remember the width the user drags to: not the open/close animation,
            // and not a width that contents (a tuner, a long name) pushed out on
            // their own. Only a press held on the panel's right edge counts.
            if open
                && *self.inspector_open_mut(false)
                && let Some(shown) = shown
            {
                let rect = shown.response.rect;
                let width = rect.width().round();
                let dragging_edge = ctx.input(|i| {
                    i.pointer.primary_down()
                        && i.pointer
                            .press_origin()
                            .is_some_and(|p| (p.x - rect.right()).abs() <= 8.0)
                });
                if dragging_edge && (240.0..=420.0).contains(&width) {
                    self.layout.inspector_width = width;
                }
            }
            *self.inspector_open_mut(false) = open;
        }
    }

    /// The virtual bus has inserts and automation, but no instrument,
    /// arm switch or clips. Keep its controls independent of track order.
    fn draw_master_inspector(&mut self, ui: &mut egui::Ui, time: f64) {
        use crate::CommandId;
        use theme::{Button, Icon, OnStyle, role};
        egui::ScrollArea::vertical()
            .id_salt("master_inspector")
            .auto_shrink([false, true])
            .show(ui, |ui| {
                theme::card(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(theme::heading("Master"));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            theme::badge(ui, "OUTPUT", role::accent());
                        });
                    });
                    ui.horizontal(|ui| {
                        ui.label("Base level");
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            theme::readout(ui, &mixer::format_db(self.project.master_volume), 74.);
                        });
                    });
                    let enabled = self.project.master_volume_automation.enabled;
                    let state = if enabled { "On" } else { "Off" };
                    if ui
                        .add(
                            Button::new(format!("Volume automation: {state}"))
                                .with_icon(Icon::Automation)
                                .toggled(enabled, role::accent(), OnStyle::Tint)
                                .fixed_width(ui.available_width())
                                .accessible_label(format!("Master volume automation: {state}"))
                                .tooltip("Toggle Master volume automation without erasing points"),
                        )
                        .clicked()
                    {
                        self.run_command(CommandId::VolumeAutomation, ui.ctx(), time);
                    }
                });
                ui.add_space(4.);
                theme::card(ui, |ui| {
                    let count = self.project.master_effects.len();
                    ui.horizontal(|ui| {
                        ui.label(theme::micro_heading("Master inserts"));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            theme::badge(
                                ui,
                                &format!("{count} / {}", daw_core::MAX_TRACK_EFFECTS),
                                role::accent(),
                            );
                        });
                    });
                    for (index, cfg) in self.project.master_effects.iter().enumerate() {
                        let name = crate::clap_ui::plugin_label(cfg);
                        let state = if cfg.bypassed { " · Bypassed" } else { "" };
                        let label = format!("{:02}   {name}{state}", index + 1);
                        ui.add(egui::Label::new(&label).truncate())
                            .on_hover_text(label);
                    }
                    if count == 0 {
                        ui.weak("Use + Add FX in Devices or add a built-in effect here.");
                    }
                    ui.horizontal_wrapped(|ui| {
                        for (id, name) in [
                            (CommandId::MasterReverb, "Reverb"),
                            (CommandId::MasterDelay, "Delay"),
                        ] {
                            if ui
                                .add_enabled(
                                    self.command_enabled(id, ui.ctx()),
                                    Button::new(name)
                                        .small()
                                        .with_icon(Icon::Plus)
                                        .accessible_label(id.spec().label),
                                )
                                .clicked()
                            {
                                self.run_command(id, ui.ctx(), time);
                            }
                        }
                    });
                });
                ui.add_space(4.);
                if ui
                    .add(
                        Button::new("Choose a track")
                            .with_icon(Icon::Search)
                            .fixed_width(ui.available_width())
                            .accessible_label("Choose a track")
                            .tooltip("Search tracks to edit clips, freeze or bounce"),
                    )
                    .clicked()
                {
                    self.palette.open_tracks();
                }
                ui.weak("Select a track to edit clips, freeze or bounce.");
            });
    }

    fn draw_track_inspector(
        &mut self,
        ui: &mut egui::Ui,
        ui_time: f64,
        gesture_active: &mut bool,
        discrete_edited: &mut bool,
    ) {
        if self.master_selected() {
            self.draw_master_inspector(ui, ui_time);
            return;
        }
        let output_pairs = self.available_output_pairs();
        let global_auto_mode = self.timeline.auto_write_mode;
        if let Some(track) = self.active_track_id().and_then(|id| self.project.track(id))
            && track.is_frozen()
        {
            ui.label(theme::heading(&track.name));
            ui.label("Unfreeze this track to edit its clips, mix, and plug-ins.");
            let id = track.id;
            if ui.add(theme::Button::new("Unfreeze Track")).clicked() {
                *discrete_edited |= self.request_track_render(
                    crate::track_render::TrackRenderAction::Unfreeze(id),
                    ui_time,
                );
            }
            return;
        }
        // A tall panel opens its folded sections instead of leaving the space
        // under them empty. Each size remembers what was folded in it.
        let roomy = ui.available_height() >= ROOMY_INSPECTOR;
        egui::ScrollArea::vertical()
            .id_salt("synth_panel_scroll")
            // Fill the panel's width exactly; a shrink-to-content scroll area let
            // the panel creep wider every frame until it hit its maximum.
            .auto_shrink([false, true])
            .show(ui, |ui| {
                let mut pending_cmds = Vec::new();
                let mut auto_write_local: Option<(u64, crate::auto_write::AutoLaneKind, f32)> =
                    None;
                let mut synth_gesture = false;
                let mut synth_discrete = false;
                let mut arm_request: Option<(u64, bool)> = None;
                let mut midi_routing_changed = false;
                let input_locked = self.recording.session.is_some();

                let midi_input_ports = self.midi.available_ports.clone();
                let midi_output_ports = self.midi_out.enabled_ports.clone();
                let device_channels = self
                    .recording
                    .live_input
                    .as_ref()
                    .map_or(daw_engine::MAX_CAPTURE_CHANNELS, |input| input.capture_channels());
                let inspector_returns: Vec<(u64, String)> =
                    self.project.tracks.iter().filter(|t| t.is_return()).map(|t| (t.id, t.name.clone())).collect();
                // Sends that would close a Return -> Group -> Return loop are hidden.
                let inspector_send_returns: Vec<(u64, String)> = self
                    .active_track_id()
                    .map(|id| {
                        let allowed = self.project.send_targets(id);
                        inspector_returns
                            .iter()
                            .filter(|(return_id, _)| allowed.contains(return_id))
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default();
                let inspector_outputs: Vec<(u64, String)> = self
                    .active_track_id()
                    .map(|id| self.project.output_bus_targets(id))
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|id| {
                        self.project
                            .track(id)
                            .map(|track| (id, track.name.clone()))
                    })
                    .collect();
                // CLAP instrument state is snapshotted before borrowing the track
                // mutably, and applied after that borrow ends.
                let mut clap_sync_needed = false;
                let mut instrument_swapped = false;
                let mut clap_scan_request = false;
                let mut clap_open_instrument = false;
                let mut clap_toggle_window: Option<(u64, String)> = None;
                let mut inspector_tid: Option<u64> = None;
                let instrument_plugins: Vec<daw_engine::DiscoveredClapPlugin> = self
                    .clap
                    .discovered
                    .iter()
                    .filter(|plugin| plugin.is_instrument)
                    .cloned()
                    .collect();
                let (instrument_instance, instrument_window) =
                    match self.active_track_id() {
                        Some(pre_tid) => {
                            let instance = self
                                .clap
                                .mounted
                                .get(&(pre_tid, ClapPluginRole::Instrument))
                                .map(|record| record.instance_id);
                            let window = instance
                                .and_then(|id| self.clap.instances.get_mut(&id))
                                .map(|loaded| (loaded.has_editor(), loaded.editor_open()))
                                .unwrap_or((false, false));
                            (instance, window)
                        }
                        None => (None, (false, false)),
                    };
                let instrument_mounted = instrument_instance.is_some();
                // Tuner: detect on the selected track's signal (the same
                // engine ring as the EQ spectrum) before borrowing the track.
                if let Some(channels) = &self.audio.engine {
                    let sample_rate = self
                        .audio.host
                        .as_ref()
                        .map_or(48_000, |host| host.sample_rate);
                    self.tuner
                        .update(&channels.telemetry, sample_rate, ui.input(|i| i.time));
                }
                let tuner_enabled = self.tuner.enabled;
                let tuner_reading = self
                    .active_track_id()
                    .and_then(|id| self.tuner.reading_for(id));
                if tuner_enabled {
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_millis(66));
                }
                let mut toggle_tuner = false;
                let mut learn_arm_request: Option<daw_core::MidiLearnTarget> = None;
                let playhead_tick = self.transport.playhead_tick;
                // Learn overlay state is hoisted like the tuner state: the
                // track borrow below holds `self` mutably for the whole card.
                let learn_mode = self.midi_learn.mode;
                let learn_target = self.midi_learn.target.clone();
                let learn_badge_vol = self.active_track_id().and_then(|id| {
                    crate::midi_learn::mapping_badge_for(
                        &self.project,
                        &daw_core::MidiLearnTarget::TrackVolume { track_id: id },
                    )
                });
                let learn_badge_pan = self.active_track_id().and_then(|id| {
                    crate::midi_learn::mapping_badge_for(
                        &self.project,
                        &daw_core::MidiLearnTarget::TrackPan { track_id: id },
                    )
                });
                let mut inspector_tab = self.layout.inspector_tab;
                let mut show_in_devices = false;
                let devices_showing = self.devices_strip_visible()
                    || (self.bottom_tab == crate::BottomTab::Devices
                        && self.layout.panes != crate::app_state::Panes::Timeline);
                let generation = self.doc.generation;
                if let Some(track) = self.active_track_mut() {
                    let tid = track.id;
                    inspector_tid = Some(tid);
                    theme::card(ui, |ui| {
                    ui.horizontal(|ui| {
                        let (dot, dot_resp) = ui.allocate_exact_size(egui::vec2(14.0, 24.0), egui::Sense::click());
                        let dot_resp = dot_resp.on_hover_text("Track color: click to change");
                        dot_resp.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::Role::Button, true, "Track color")
                        });
                        ui.painter().circle_filled(
                            dot.center(),
                            if dot_resp.hovered() { 6.0 } else { 5.0 },
                            track_accent_color(track),
                        );
                        egui::Popup::menu(&dot_resp).show(|ui| {
                            if let Some(color) = color_swatches(ui, track.color) {
                                track.color = Some(color);
                                synth_discrete = true;
                                ui.close();
                            }
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if track.is_return() {
                                theme::badge(ui, "RET", theme::role::MONITOR);
                            } else if track.is_group() {
                                theme::badge(ui, "GRP", theme::role::accent());
                            } else if plays_audio(track) {
                                // A recorded vocal or guitar take: say what it holds.
                                theme::badge(ui, "AUDIO", theme::role::accent());
                            } else {
                                theme::badge(ui, "INST", theme::role::accent());
                            }
                            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                let id = egui::Id::unique(("inspector_track_name", tid));
                                let font = egui::FontId::new(15.0, theme::semibold());
                                let editing = ui.memory(|m| m.has_focus(id));
                                // A name too long for the row ends in "…" until it is edited.
                                let mut shown = if editing {
                                    String::new()
                                } else {
                                    theme::fit_label(ui, &track.name, font.clone(), ui.available_width())
                                };
                                let cut = !editing && shown != track.name;
                                let text = if editing { &mut track.name } else { &mut shown };
                                let rename_resp = ui.add(
                                    egui::TextEdit::singleline(text)
                                        .id(id)
                                        .font(font)
                                        .align(egui::Align2::LEFT_CENTER)
                                        .frame(egui::Frame::NONE)
                                        .desired_width(ui.available_width()),
                                );
                                let rename_resp = rename_resp.on_hover_text(if cut {
                                    format!("{} · Click to rename", track.name)
                                } else {
                                    "Click the track name to rename it".to_owned()
                                });
                                if rename_resp.has_focus() {
                                    synth_gesture = true;
                                }
                                if rename_resp.lost_focus() {
                                    let trimmed = track.name.trim().to_owned();
                                    track.name = if trimmed.is_empty() {
                                        format!("Track {tid}")
                                    } else {
                                        trimmed
                                    };
                                }
                            });
                        });
                    });
                    if !track.is_return() && !track.is_group() {
                    ui.horizontal_wrapped(|ui| {
                        use theme::{Button, Icon, OnStyle, role};
                        if ui
                            .add(
                                Button::new("Arm")
                                    .with_icon(Icon::Record)
                                    .small()
                                    .toggled(track.armed, role::RECORD, OnStyle::Solid)
                                    .tooltip("Record the selected input onto this track (R in the track header)"),
                            )
                            .clicked()
                        {
                            arm_request = Some((tid, !track.armed));
                            synth_discrete = true;
                        }
                        if ui
                            .add(
                                Button::new("Monitor")
                                    .small()
                                    .toggled(
 track.monitor_input, role::MONITOR, theme::monitor_look(track.monitor_input, track.armed).1)
                                    .tooltip("Hear this armed track. For audio, enable Monitor input in Recording options."),
                            )
                            .clicked()
                        {
                            track.monitor_input = !track.monitor_input;
                            midi_routing_changed = true;
                            synth_discrete = true;
                        }
                        if ui
                            .add(
                                Button::new("Tuner")
                                    .small()
                                    .toggled(tuner_enabled, role::accent(), OnStyle::Tint)
                                    .tooltip("Chromatic tuner for this track's signal (play a note, or monitor an input)"),
                            )
                            .clicked()
                        {
                            toggle_tuner = true;
                        }
                    });
                    if tuner_enabled {
                        crate::tuner::readout(ui, tuner_reading);
                    }
                    }
                    ui.add_space(4.0);
                    // Volume and pan, the same as the mixer strip, without leaving Arrange.
                    let vol_auto = track.volume_automation.is_active();
                    let live_vol_pos = vol_auto
                        .then(|| track.volume_automation.value_at(playhead_tick))
                        .flatten()
                        .map(mixer::gain_to_fader);
                    ui.horizontal(|ui| {
                        theme::caption_fixed(ui, if vol_auto { "Vol (Auto)" } else { "Volume" });
                        let value_w = theme::VALUE_WIDTH;
                        ui.spacing_mut().slider_width =
                            (ui.available_width() - value_w - 2.0 * ui.spacing().item_spacing.x - SLIDER_OVERHANG).max(48.0);
                        let mut position = mixer::gain_to_fader(track.volume);
                        let slider = mixer::volume_slider_live(ui, &mut position, false, live_vol_pos)
                            .on_hover_text(if vol_auto {
                                "Volume is automated (Read) — switch the track's Volume lane to Off to control it here"
                            } else {
                                "Track volume · double-click for 0 dB"
                            });
                        if learn_mode {
                            let target = daw_core::MidiLearnTarget::TrackVolume { track_id: tid };
                            crate::midi_learn::paint_learn_overlay(
                                ui,
                                slider.rect,
                                learn_target.as_ref() == Some(&target),
                                learn_badge_vol.as_deref(),
                            );
                            if slider.clicked() {
                                learn_arm_request = Some(target);
                            }
                        }
                        let mut changed = false;
                        if slider.double_clicked() {
                            track.volume = 1.0;
                            changed = true;
                        } else if slider.changed() {
                            track.volume = mixer::fader_to_gain(position);
                            changed = true;
                        }
                        track_slider_undo(&slider, &mut synth_gesture, &mut synth_discrete);
                        let mut db = mixer::gain_to_db(track.volume);
                        let value = theme::value_box_sized(
                            ui,
                            egui::vec2(value_w, ui.spacing().interact_size.y),
                            mixer::db_drag_value(&mut db),
                        )
                            .on_hover_text(if vol_auto {
                                "Volume is automated (Read) — drag or type a fallback dB level"
                            } else {
                                "Drag or type a level in dB (\"-inf\" for silence)"
                            });
                        if vol_auto {
                            ui.painter().rect_stroke(
                                value.rect,
                                2.0,
                                egui::Stroke::new(1.0, crate::theme::role::AUTO_VOLUME),
                                egui::StrokeKind::Outside,
                            );
                        }
                        if value.changed() {
                            track.volume = mixer::db_to_gain(db);
                            changed = true;
                        }
                        track_slider_undo(&value, &mut synth_gesture, &mut synth_discrete);
                        if slider.double_clicked() || slider.dragged_by(egui::PointerButton::Primary)
                            || value.dragged()
                            || ((slider.is_pointer_button_down_on()
                                || value.is_pointer_button_down_on())
                                && ui.input(|i| i.pointer.primary_down()))
                        {
                            auto_write_local = Some((
                                tid,
                                crate::auto_write::AutoLaneKind::Volume,
                                track.volume,
                            ));
                        }
                        if changed {
                            pending_cmds.push(Command::SetTrackVolume {
                                track_id: tid,
                                volume: track.volume,
                            });
                        }
                    });
                    let pan_auto = track.pan_automation.is_active();
                    let live_pan = pan_auto
                        .then(|| track.pan_automation.value_at(playhead_tick))
                        .flatten();
                    ui.horizontal(|ui| {
                        theme::caption_fixed(ui, if pan_auto { "Pan (Auto)" } else { "Pan" });
                        let value_w = theme::VALUE_WIDTH;
                        ui.spacing_mut().slider_width =
                            (ui.available_width() - value_w - 2.0 * ui.spacing().item_spacing.x - SLIDER_OVERHANG).max(48.0);
                        let slider = mixer::pan_slider_live(ui, &mut track.pan, live_pan)
                            .on_hover_text(if pan_auto {
                                "Pan is automated (Read) — switch the track's Pan lane to Off to control it here"
                            } else {
                                "Track pan · double-click to center"
                            });
                        if learn_mode {
                            let target = daw_core::MidiLearnTarget::TrackPan { track_id: tid };
                            crate::midi_learn::paint_learn_overlay(
                                ui,
                                slider.rect,
                                learn_target.as_ref() == Some(&target),
                                learn_badge_pan.as_deref(),
                            );
                            if slider.clicked() {
                                learn_arm_request = Some(target);
                            }
                        }
                        let mut changed = slider.changed();
                        if slider.double_clicked() {
                            track.pan = 0.0;
                            changed = true;
                        }
                        track_slider_undo(&slider, &mut synth_gesture, &mut synth_discrete);
                        let mut percent = track.pan * 100.0;
                        let value = theme::value_box_sized(
                            ui,
                            egui::vec2(value_w, ui.spacing().interact_size.y),
                            mixer::pan_drag_value(&mut percent),
                        )
                            .on_hover_text(if pan_auto {
                                "Pan is automated (Read) — drag or type L40, C, R25 for the fallback value"
                            } else {
                                "Drag or type: L40, C, R25"
                            });
                        if pan_auto {
                            ui.painter().rect_stroke(
                                value.rect,
                                2.0,
                                egui::Stroke::new(1.0, crate::theme::role::AUTO_PAN),
                                egui::StrokeKind::Outside,
                            );
                        }
                        if value.changed() {
                            track.pan = (percent / 100.0).clamp(-1.0, 1.0);
                            changed = true;
                        }
                        track_slider_undo(&value, &mut synth_gesture, &mut synth_discrete);
                        if slider.double_clicked() || slider.dragged_by(egui::PointerButton::Primary)
                            || value.dragged()
                            || ((slider.is_pointer_button_down_on()
                                || value.is_pointer_button_down_on())
                                && ui.input(|i| i.pointer.primary_down()))
                        {
                            auto_write_local = Some((
                                tid,
                                crate::auto_write::AutoLaneKind::Pan,
                                track.pan,
                            ));
                        }
                        if changed {
                            pending_cmds.push(Command::SetTrackPan {
                                track_id: tid,
                                pan: track.pan,
                            });
                        }
                    });
                    });
                    ui.add_space(2.0);
                    // Tabs keep the inspector one screen tall: the channel header above
                    // stays put while Track, Instrument, FX and Sends take turns below.
                    // A track that records audio and holds no notes has no use for the
                    // MIDI ports or the instrument, unless something is set there.
                    let audio_only = track.input_source != daw_core::TrackInputSource::Midi
                        && track.clips.is_empty()
                        && track.clap_instrument.is_none()
                        && track.midi_input_port.is_none()
                        && track.midi_input_channel.is_none()
                        && track.midi_output_port.is_none();
                    let mut tabs = vec![(InspectorTab::Track, "Track")];
                    if track.is_return() || track.is_group() || audio_only {
                        if inspector_tab == InspectorTab::Instrument {
                            inspector_tab = InspectorTab::Track;
                        }
                    } else {
                        tabs.push((InspectorTab::Instrument, "Instrument"));
                    }
                    tabs.extend([(InspectorTab::Fx, "FX"), (InspectorTab::Sends, "Sends")]);
                    ui.horizontal(|ui| {
                        theme::tabs(ui, "inspector_tab", &mut inspector_tab, &tabs, &[], theme::Size::Small);
                    });
                    // The full chain (cards, modulators, note FX) lives in
                    // Devices; link there from the two tabs that summarize it.
                    if matches!(inspector_tab, InspectorTab::Instrument | InspectorTab::Fx) {
                        ui.horizontal(|ui| {
                            show_in_devices = ui
                                .add(
                                    theme::Button::new("Show in Devices")
                                        .small()
                                        .kind(theme::Kind::Ghost)
                                        .tooltip("Open this track's full device chain under the clip editor or in the Devices tab"),
                                )
                                .clicked();
                        });
                    }
                    ui.add_space(2.0);
                    if inspector_tab == InspectorTab::Track {
                    theme::card(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    if track.is_return() {
                        ui.weak("Return track: other tracks feed it through their sends, and its insert effects process the mix.");
                    } else if track.is_group() {
                        ui.weak("Group bus: sums the tracks routed into it. Member tracks choose this bus as their output.");
                    } else {
                    // Hardware routing lives behind a collapsing header so
                    // the inspector stays uncluttered (UX Batch 2.3); it
                    // opens by default only for non-default routing.
                    let io_summary = format!("I/O & Routing ({})", io_summary(track, audio_only));
                    let non_default_io = track.midi_input_port.is_some()
                        || track.midi_input_channel.is_some()
                        || track.midi_output_port.is_some()
                        || track.input_source != daw_core::TrackInputSource::Midi;
                    egui::CollapsingHeader::new(io_summary)
                        .id_salt(("inspector_io_routing", generation, tid, roomy))
                        .default_open(roomy || non_default_io)
                        .show(ui, |ui| {
                    if input_locked { ui.weak("Input routing is locked during recording."); ui.disable(); }
                    ui.horizontal_wrapped(|ui| {
                        if !audio_only {
                        theme::caption_fixed(ui, "MIDI In");
                        let port = track
                            .midi_input_port
                            .clone()
                            .unwrap_or_else(|| "All ports".to_owned());
                        let mut chosen_port: Option<Option<String>> = None;
                        theme::Dropdown::new(format!("midi_in_port_{tid}"), &port)
                            .small()
                            .width(150.0)
                            .tooltip("Hardware MIDI input port this track listens to")
                            .show(ui, |ui| {
                                if ui
                                    .selectable_label(port == "All ports", "All ports")
                                    .clicked()
                                {
                                    chosen_port = Some(None);
                                    ui.close();
                                }
                                for name in &midi_input_ports {
                                    if ui.selectable_label(&port == name, name).clicked() {
                                        chosen_port = Some(Some(name.clone()));
                                        ui.close();
                                    }
                                }
                            });
                        if let Some(choice) = chosen_port {
                            track.midi_input_port = choice;
                            midi_routing_changed = true;
                            synth_discrete = true;
                        }
                        ui.end_row();
                        theme::caption_fixed(ui, "Channel");
                        let channel = track
                            .midi_input_channel
                            .map_or_else(|| "Omni".to_owned(), |c| format!("Ch {}", c + 1));
                        let mut chosen_channel: Option<Option<u8>> = None;
                        theme::Dropdown::new(format!("midi_in_ch_{tid}"), channel)
                            .small()
                            .width(70.0)
                            .tooltip("MIDI channel filter (Omni receives every channel)")
                            .show(ui, |ui| {
                                if ui
                                    .selectable_label(track.midi_input_channel.is_none(), "Omni")
                                    .clicked()
                                {
                                    chosen_channel = Some(None);
                                    ui.close();
                                }
                                for ch in 0..16_u8 {
                                    if ui
                                        .selectable_label(
                                            track.midi_input_channel == Some(ch),
                                            format!("Ch {}", ch + 1),
                                        )
                                        .clicked()
                                    {
                                        chosen_channel = Some(Some(ch));
                                        ui.close();
                                    }
                                }
                            });
                        if let Some(choice) = chosen_channel {
                            track.midi_input_channel = choice;
                            midi_routing_changed = true;
                            synth_discrete = true;
                        }
                        ui.end_row();
                        theme::caption_fixed(ui, "MIDI Out");
                        let port = track
                            .midi_output_port
                            .clone()
                            .unwrap_or_else(|| "Off".to_owned());
                        let mut chosen_output: Option<Option<String>> = None;
                        theme::Dropdown::new(format!("midi_out_port_{tid}"), &port)
                            .small()
                            .width(104.0)
                            .tooltip("Send this track's notes and CCs to hardware MIDI")
                            .show(ui, |ui| {
                                if ui.selectable_label(port == "Off", "Off").clicked() {
                                    chosen_output = Some(None);
                                    ui.close();
                                }
                                for name in &midi_output_ports {
                                    if ui.selectable_label(&port == name, name).clicked() {
                                        chosen_output = Some(Some(name.clone()));
                                        ui.close();
                                    }
                                }
                            });
                        if let Some(choice) = chosen_output {
                            track.midi_output_port = choice;
                            midi_routing_changed = true;
                            synth_discrete = true;
                        }
                        let mut out_channel = track.midi_output_channel + 1;
                        routing_number(ui, &mut out_channel, 16, "Ch ", "");
                        if out_channel - 1 != track.midi_output_channel {
                            track.midi_output_channel = out_channel - 1;
                            midi_routing_changed = true;
                            synth_discrete = true;
                        }
                        ui.end_row();
                        }
                        theme::caption_fixed(ui, "Rec Input");
                        let label = match track.input_source {
                            daw_core::TrackInputSource::Midi => "MIDI".to_owned(),
                            daw_core::TrackInputSource::AudioMono(channel) => {
                                format!("Audio {} (Mono)", channel + 1)
                            }
                            daw_core::TrackInputSource::AudioStereo(channel) => {
                                format!("Audio {}–{} (Stereo)", channel + 1, channel + 2)
                            }
                        };
                        let mut chosen_input: Option<daw_core::TrackInputSource> = None;
                        theme::Dropdown::new(format!("track_input_{tid}"), label)
                            .small()
                            .width(140.0)
                            .tooltip("Live input recorded when this track is armed")
                            .show(ui, |ui| {
                                if ui
                                    .selectable_label(
                                        track.input_source == daw_core::TrackInputSource::Midi,
                                        "MIDI",
                                    )
                                    .clicked()
                                {
                                    chosen_input = Some(daw_core::TrackInputSource::Midi);
                                    ui.close();
                                }
                                for channel in 0..device_channels as u16 {
                                    if ui
                                        .selectable_label(
                                            track.input_source
                                                == daw_core::TrackInputSource::AudioMono(channel),
                                            format!("Audio {} (Mono)", channel + 1),
                                        )
                                        .clicked()
                                    {
                                        chosen_input =
                                            Some(daw_core::TrackInputSource::AudioMono(channel));
                                        ui.close();
                                    }
                                    if channel + 1 < device_channels as u16
                                        && ui
                                            .selectable_label(
                                                track.input_source
                                                    == daw_core::TrackInputSource::AudioStereo(
                                                        channel,
                                                    ),
                                                format!(
                                                    "Audio {}–{} (Stereo)",
                                                    channel + 1,
                                                    channel + 2
                                                ),
                                            )
                                            .clicked()
                                    {
                                        chosen_input =
                                            Some(daw_core::TrackInputSource::AudioStereo(channel));
                                        ui.close();
                                    }
                                }
                            });
                        if let Some(source) = chosen_input
                            && track.input_source != source
                        {
                            track.input_source = source;
                            midi_routing_changed = true;
                            synth_discrete = true;
                        }
                    });
                        });
                    }
                    // Pre-fader utility: input trim, phase invert, stereo width.
                    // Rarely touched, so it stays folded unless a value differs
                    // from the default (then it opens to show why the track sounds
                    // different).
                    let mut utility_changed = false;
                    let utility_set = track.input_trim_db != 0.0
                        || track.stereo_width != 1.0
                        || track.phase_invert;
                    egui::CollapsingHeader::new("Trim, Width & Polarity")
                        .id_salt(("inspector_utility", generation, tid, roomy))
                        .default_open(roomy || utility_set)
                        .show(ui, |ui| {
                    // Same shape as Volume and Pan: caption, slider, editable value box.
                    ui.horizontal(|ui| {
                        theme::caption_fixed(ui, "Trim");
                        let value_w = theme::VALUE_WIDTH;
                        ui.spacing_mut().slider_width =
                            (ui.available_width() - value_w - 2.0 * ui.spacing().item_spacing.x - SLIDER_OVERHANG).max(48.0);
                        let mut trim = track.input_trim_db;
                        // `theme::Slider` (not plain egui) so a focused
                        // slider consumes Arrow keys instead of also moving
                        // piano-roll/timeline selection, and double-click
                        // resets to 0 dB.
                        let slider = ui
                            .add(
                                theme::Slider::bipolar(&mut trim, -24.0..=24.0)
                                    .reset(0.0)
                                    .label("Trim"),
                            )
                            .on_hover_text("Input trim in dB (pre-fader) · double-click for 0 dB");
                        track_slider_undo(&slider, &mut synth_gesture, &mut synth_discrete);
                        let box_trim = trim;
                        let value = theme::value_box_sized(
                            ui,
                            egui::vec2(value_w, ui.spacing().interact_size.y),
                            egui::DragValue::new(&mut trim)
                                .range(-24.0..=24.0)
                                .speed(0.1)
                                // Formatted like Volume's box ("+0.0 dB").
                                .custom_formatter(|value, _| format!("{value:+.1} dB"))
                                .custom_parser(theme::keep_unedited(
                                    f64::from(box_trim),
                                    format!("{box_trim:+.1} dB"),
                                    mixer::parse_db,
                                )),
                        )
                        .on_hover_text("Drag or type a trim in dB (−24 to +24)");
                        track_slider_undo(&value, &mut synth_gesture, &mut synth_discrete);
                        if slider.changed() || value.changed() {
                            track.input_trim_db = trim;
                            utility_changed = true;
                        }
                    });
                    ui.horizontal(|ui| {
                        theme::caption_fixed(ui, "Width");
                        let value_w = theme::VALUE_WIDTH;
                        ui.spacing_mut().slider_width =
                            (ui.available_width() - value_w - 2.0 * ui.spacing().item_spacing.x - SLIDER_OVERHANG).max(48.0);
                        let mut width = track.stereo_width;
                        let slider = ui
                            .add(
                                theme::Slider::new(&mut width, 0.0..=2.0)
                                    .tick(1.0)
                                    .reset(1.0)
                                    .label("Width"),
                            )
                            .on_hover_text(
                                "Stereo width: 0% = mono · 100% = natural · 200% = wide · \
                                 double-click for 100%",
                            );
                        track_slider_undo(&slider, &mut synth_gesture, &mut synth_discrete);
                        let mut percent = width * 100.0;
                        let value = theme::value_box_sized(
                            ui,
                            egui::vec2(value_w, ui.spacing().interact_size.y),
                            egui::DragValue::new(&mut percent)
                                .range(0.0..=200.0)
                                .speed(1.0)
                                .custom_formatter(|value, _| format!("{value:.0} %"))
                                .custom_parser(theme::keep_unedited(
                                    f64::from(width * 100.0),
                                    format!("{:.0} %", width * 100.0),
                                    |text| text.trim().trim_end_matches('%').trim().parse().ok(),
                                )),
                        )
                        .on_hover_text("Drag or type a width from 0% (mono) to 200%");
                        track_slider_undo(&value, &mut synth_gesture, &mut synth_discrete);
                        if value.changed() {
                            width = percent / 100.0;
                        }
                        if slider.changed() || value.changed() {
                            track.stereo_width = width;
                            utility_changed = true;
                        }
                    });
                    ui.horizontal(|ui| {
                        theme::caption_fixed(ui, "Polarity");
                        if ui
                            .add(
                                theme::Button::new("Ø Invert")
                                    .small()
                                    .toggled(
                                        track.phase_invert,
                                        theme::role::MONITOR,
                                        theme::OnStyle::Tint,
                                    )
                                    .tooltip("Invert polarity (pre-fader)"),
                            )
                            .clicked()
                        {
                            track.phase_invert = !track.phase_invert;
                            utility_changed = true;
                            synth_discrete = true;
                        }
                    });
                        });
                    if utility_changed {
                        pending_cmds.push(Command::SetTrackUtility {
                            track_id: tid,
                            trim_db: track.input_trim_db,
                            phase_invert: track.phase_invert,
                            stereo_width: track.stereo_width,
                        });
                    }
                    // Folded like the utility above; open when something is set.
                    let organised = !track.folder.is_empty()
                        || track.edit_group > 0
                        || track.patch.mpe.members > 0;
                    egui::CollapsingHeader::new(if !track.accepts_clips() {
                        "Folder"
                    } else if track.input_source == daw_core::TrackInputSource::Midi {
                        "Folder, Edit Group & MPE"
                    } else {
                        "Folder & Edit Group"
                    })
                    .id_salt(("track_options", generation, tid, roomy))
                    .default_open(roomy || organised)
                    .show(ui, |ui| {
                        track_edit_options(ui,track,input_locked,&mut synth_gesture,&mut synth_discrete,&mut midi_routing_changed,&mut pending_cmds);
                    });
                    });
                    }
                    ui.add_space(2.0);

                    let clap_instrument = track
                        .clap_instrument
                        .as_ref()
                        .map(|cfg| if cfg.plugin_name.is_empty() { cfg.plugin_id.clone() } else { cfg.plugin_name.clone() });
                    if inspector_tab == InspectorTab::Instrument {
                    theme::card(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(theme::micro_heading("Instrument"));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            // Unified instrument picker: Built-in Synth, CLAP
                            // instruments, or rescan — never duplicated in Insert FX.
                            let mut instrument_slot = track.clap_instrument.clone();
                            let before = instrument_slot.clone();
                            let picker_label = clap_instrument
                                .clone()
                                .unwrap_or_else(|| "Built-in Synth".to_owned());
                            theme::Dropdown::new(("inspector_instrument", tid), picker_label)
                                .small()
                                .width(150.0)
                                .tooltip("Instrument for this track")
                                .show(ui, |ui| {
                                    if ui
                                        .selectable_label(instrument_slot.is_none(), "Built-in Synth")
                                        .clicked()
                                    {
                                        instrument_slot = None;
                                        ui.close();
                                    }
                                    ui.separator();
                                    if instrument_plugins.is_empty() {
                                        ui.weak("No instruments listed. Scan to search the plug-in folders.");
                                    }
                                    for plugin in &instrument_plugins {
                                        let selected = instrument_slot.as_ref().is_some_and(|cfg| {
                                            cfg.plugin_id == plugin.id
                                                && cfg.bundle_path == plugin.path.to_string_lossy()
                                        });
                                        if ui
                                            .selectable_label(selected, &plugin.name)
                                            .on_hover_text(
                                                if daw_engine::clap_host::is_builtin_bundle(&plugin.path) {
                                                    format!(
                                                        "Built into OverDAW. {}",
                                                        plugin.description.as_deref().unwrap_or_default()
                                                    )
                                                } else {
                                                    plugin.path.display().to_string()
                                                },
                                            )
                                            .clicked()
                                            && !selected
                                        {
                                            instrument_slot = Some(daw_core::ClapPluginConfig {
                                                isolated: plugin.default_isolation(),
                                                bundle_path: plugin.path.to_string_lossy().into_owned(),
                                                plugin_id: plugin.id.clone(),
                                                plugin_name: plugin.name.clone(),
                                                ..daw_core::ClapPluginConfig::default()
                                            });
                                            ui.close();
                                        }
                                    }
                                    ui.separator();
                                    if ui
                                        .selectable_label(false, "Scan for Plug-ins…")
                                        .clicked()
                                    {
                                        clap_scan_request = true;
                                        ui.close();
                                    }
                                });
                            if instrument_slot != before {
                                let before_id = before.as_ref().map(|cfg| cfg.plugin_id.clone());
                                let after_id =
                                    instrument_slot.as_ref().map(|cfg| cfg.plugin_id.clone());
                                let before_bundle =
                                    before.as_ref().map(|cfg| cfg.bundle_path.clone());
                                let after_bundle =
                                    instrument_slot.as_ref().map(|cfg| cfg.bundle_path.clone());
                                let mut instrument_slot = instrument_slot;
                                if before_id != after_id || before_bundle != after_bundle {
                                    // A swapped instrument is a new instance: the
                                    // frame commit's uid normalization drops the old
                                    // one's lanes, modulator targets and mappings.
                                    if let Some(cfg) = instrument_slot.as_mut() {
                                        cfg.uid = 0;
                                    }
                                    instrument_swapped = true;
                                }
                                track.clap_instrument = instrument_slot;
                                clap_sync_needed = true;
                                synth_discrete = true;
                            }
                        });
                    });
                    if clap_instrument.is_some() {
                        // CLAP instrument controls replace the built-in synth in
                        // this same card.
                        let mut active = track
                            .clap_instrument
                            .as_ref()
                            .is_none_or(|cfg| !cfg.bypassed);
                        ui.horizontal_wrapped(|ui| {
                            use theme::{Button, Icon, OnStyle};
                            let active_label = if active { "Active" } else { "Bypassed" };
                            if ui
                                .add(
                                    theme::Switch::new(&mut active)
                                        .text(active_label)
                                        .tooltip("Instrument plug-in on this track"),
                                )
                                .changed()
                            {
                                if let Some(cfg) = track.clap_instrument.as_mut() {
                                    cfg.bypassed = !active;
                                }
                                clap_sync_needed = true;
                                synth_discrete = true;
                            }
                            let (has_window, window_open) = instrument_window;
                            if ui
                                .add_enabled(
                                    has_window,
                                    Button::new("Window")
                                        .with_icon(Icon::Window)
                                        .small()
                                        .toggled(window_open, theme::role::accent(), OnStyle::Tint),
                                )
                                .on_hover_text("Show or hide the plug-in's own editor window")
                                .on_disabled_hover_text(
                                    if instrument_mounted {
                                        "Native window unavailable. Use Parameters…"
                                    } else {
                                        "Audio output must be active to open the plug-in"
                                    },
                                )
                                .clicked()
                                && let Some(instance_id) = instrument_instance
                            {
                                let plugin_name = clap_instrument.clone().unwrap_or_default();
                                clap_toggle_window = Some((
                                    instance_id,
                                    format!("{plugin_name} — {} (Instrument)", track.name),
                                ));
                            }
                            if ui
                                .add_enabled(instrument_mounted, Button::new("Parameters…").small())
                                .on_hover_text("Edit this plug-in's parameters as sliders")
                                .on_disabled_hover_text("Audio output must be active to edit plugin")
                                .clicked()
                            {
                                clap_open_instrument = true;
                            }

                        });
                    } else if devices_showing {
                        // The Devices strip already shows this synth's full card;
                        // a second set of the same sliders only competes for room.
                        ui.weak("Its controls are in Devices, below the clip editor.");
                    } else {
                    ui.horizontal(|ui| {
                        theme::caption_fixed(ui, "Wave");
                        let mut wave = track.patch.waveform;
                        if theme::segmented(
                            ui,
                            "waveform",
                            &mut wave,
                            &[
                                (Waveform::Sine, Waveform::Sine.label()),
                                (Waveform::Saw, Waveform::Saw.label()),
                                (Waveform::Square, Waveform::Square.label()),
                            ],
                            theme::Size::Small,
                        ) {
                            track.patch.waveform = wave;
                            pending_cmds.push(Command::SetTrackWaveform {
                                track_id: tid,
                                waveform: wave,
                            });
                            synth_discrete = true;
                        }
                    });

                    let gain_resp = theme::param_with_reset(ui, "Level", &mut track.patch.gain, 0.0..=1.0, theme::Unit::Percent, false, Some(0.25));
                    if gain_resp.changed() {
                        pending_cmds.push(Command::SetTrackGain {
                            track_id: tid,
                            gain: track.patch.gain,
                        });
                    }
                    track_slider_undo(&gain_resp, &mut synth_gesture, &mut synth_discrete);

                    ui.add_space(4.0);
                    let mut adsr_dirty = false;
                    let atk_resp = theme::param_with_reset(ui, "Attack", &mut track.patch.adsr.attack_secs, 0.002..=1.0, theme::Unit::Seconds, true, Some(0.008));
                    adsr_dirty |= atk_resp.changed();
                    track_slider_undo(&atk_resp, &mut synth_gesture, &mut synth_discrete);

                    let dec_resp = theme::param_with_reset(ui, "Decay", &mut track.patch.adsr.decay_secs, 0.005..=2.0, theme::Unit::Seconds, true, Some(0.16));
                    adsr_dirty |= dec_resp.changed();
                    track_slider_undo(&dec_resp, &mut synth_gesture, &mut synth_discrete);
                    let sus_resp = theme::param_with_reset(ui, "Sustain", &mut track.patch.adsr.sustain_level, 0.0..=1.0, theme::Unit::Percent, false, Some(0.65));
                    adsr_dirty |= sus_resp.changed();
                    track_slider_undo(&sus_resp, &mut synth_gesture, &mut synth_discrete);

                    let rel_resp = theme::param_with_reset(ui, "Release", &mut track.patch.adsr.release_secs, 0.005..=2.5, theme::Unit::Seconds, true, Some(0.18));
                    adsr_dirty |= rel_resp.changed();
                    track_slider_undo(&rel_resp, &mut synth_gesture, &mut synth_discrete);

                    if adsr_dirty {
                        pending_cmds.push(Command::SetTrackAdsr {
                            track_id: tid,
                            adsr: track.patch.adsr,
                        });
                    }
                    }
                    });
                    ui.add_space(2.0);
                    }

                    if inspector_tab == InspectorTab::Fx {
                    ui.separator();
                    let mut filter_dirty = false;
                    theme::card(ui, |ui| {
                    ui.label(theme::micro_heading("Track Filter"));
                    ui.horizontal(|ui| {
                        theme::caption(ui, "Low-pass");
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let mut enabled = track.filter.enabled;
                            let label = if enabled { "On" } else { "Off" };
                            let tip = if enabled {
                                "Low-pass filter on this track"
                            } else {
                                "Filter off — cutoff and resonance settings are kept and apply when you turn it on"
                            };
                            if ui
                                .add(
                                    theme::Switch::new(&mut enabled)
                                        .text(label)
                                        .tooltip(tip),
                                )
                                .changed()
                            {
                                track.filter.enabled = enabled;
                                filter_dirty = true;
                                synth_discrete = true;
                            }
                        });
                    });
                    // Collapsed to the header row when off; settings are preserved.
                    if track.filter.enabled {
                        let cutoff_resp = theme::param_with_reset(ui, "Cutoff", &mut track.filter.cutoff_hz, 40.0..=18_000.0, theme::Unit::Hertz, true, Some(8_000.0));
                        filter_dirty |= cutoff_resp.changed();
                        track_slider_undo(&cutoff_resp, &mut synth_gesture, &mut synth_discrete);
                        let res_resp = theme::param_with_reset(ui, "Resonance", &mut track.filter.resonance, 0.0..=0.9, theme::Unit::Percent, false, Some(0.15));
                        filter_dirty |= res_resp.changed();
                        track_slider_undo(&res_resp, &mut synth_gesture, &mut synth_discrete);
                    }

                    ui.horizontal(|ui| {
                        theme::caption(ui, "High-pass");
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let label = if track.filter.high_pass { "On" } else { "Off" };
                            if ui
                                .add(
                                    theme::Switch::new(&mut track.filter.high_pass)
                                        .text(label)
                                        .tooltip("High-pass filter: removes rumble and low mud"),
                                )
                                .changed()
                            {
                                filter_dirty = true;
                                synth_discrete = true;
                            }
                        });
                    });
                    if track.filter.high_pass {
                        let resp = theme::param_with_reset(ui, "Below", &mut track.filter.high_pass_hz, 20.0..=1_000.0, theme::Unit::Hertz, true, Some(80.0));
                        filter_dirty |= resp.changed();
                        track_slider_undo(&resp, &mut synth_gesture, &mut synth_discrete);
                    }

                    if filter_dirty {
                        pending_cmds.push(Command::SetTrackFilter {
                            track_id: tid,
                            filter: track.filter,
                        });
                    }
                    });
                    }
                    if inspector_tab == InspectorTab::Sends
                        && !track.is_return()
                        && (!inspector_send_returns.is_empty()
                            || !inspector_outputs.is_empty()
                            || track.hardware_output.is_some()
                            || output_pairs > 1)
                    {
                        theme::card(ui, |ui| {
                        ui.label(theme::micro_heading("Sends"));
                        let mut routing_changed = false;
                        if track_output_dropdown(
                            ui,
                            format!("inspector_output_{tid}"),
                            track,
                            &inspector_outputs,
                            output_pairs,
                        ) {
                            routing_changed = true;
                            synth_discrete = true;
                        }
                        for (return_id, return_name) in &inspector_send_returns {
                            let mut level = track.send_level(*return_id);
                            let resp = theme::param_with_reset(
                                ui,
                                return_name,
                                &mut level,
                                0.0..=1.0,
                                theme::Unit::Percent,
                                false,
                                Some(0.0),
                            )
                            .on_hover_text(format!(
                                "Send to “{return_name}” · double-click for none"
                            ));
                            if resp.double_clicked() {
                                level = 0.0;
                            }
                            if resp.changed() || resp.double_clicked() {
                                track.set_send(*return_id, level);
                                routing_changed = true;
                            }
                            track_slider_undo(&resp, &mut synth_gesture, &mut synth_discrete);
                            if resp.dragged()
                                || (resp.is_pointer_button_down_on()
                                    && ui.input(|i| i.pointer.primary_down()))
                            {
                                auto_write_local = Some((
                                    tid,
                                    crate::auto_write::AutoLaneKind::Send {
                                        return_id: *return_id,
                                    },
                                    level,
                                ));
                            }
                            if let Some(send) = track
                                .sends
                                .iter()
                                .find(|s| s.return_id == *return_id)
                                .copied()
                            {
                                let pre = send.pre_fader;
                                if ui
                                    .add(
                                        theme::Button::new(if pre { "Pre" } else { "Post" })
                                            .small()
                                            .toggled(
                                                pre,
                                                theme::role::accent(),
                                                theme::OnStyle::Tint,
                                            )
                                            .tooltip(
                                                "Tap this send before (Pre) or after (Post) the track fader",
                                            ),
                                    )
                                    .clicked()
                                {
                                    track.set_send_with_tap(daw_core::TrackSend { pre_fader: !pre, ..send });
                                    routing_changed = true;
                                    synth_discrete = true;
                                }
                            }
                        }
                        if routing_changed {
                            let (kind, output_bus, hardware_output, sends) = track.routing();
                            pending_cmds.push(Command::SetTrackRouting {
                                track_id: tid,
                                kind,
                                output_bus,
                                hardware_output,
                                sends: Box::new(sends),
                            });
                        }
                        });
                        ui.add_space(2.0);
                    }
                    if inspector_tab == InspectorTab::Sends {
                    theme::card(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(theme::micro_heading("Automation"));
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if crate::auto_write::automation_mode_picker(
                                        ui,
                                        format!("inspector_auto_mode_{tid}"),
                                        &mut track.automation_mode,
                                        global_auto_mode,
                                    ) {
                                        synth_discrete = true;
                                    }
                                },
                            );
                        });
                    });
                    ui.add_space(2.0);
                    }
                    if inspector_tab == InspectorTab::Sends
                        && track.is_return()
                        && (!inspector_outputs.is_empty()
                            || track.hardware_output.is_some()
                            || output_pairs > 1)
                    {
                        theme::card(ui, |ui| {
                            ui.label(theme::micro_heading("Output"));
                            if track_output_dropdown(
                                ui,
                                format!("inspector_output_{tid}"),
                                track,
                                &inspector_outputs,
                                output_pairs,
                            ) {
                                let (kind, output_bus, hardware_output, sends) =
                                    track.routing();
                                pending_cmds.push(Command::SetTrackRouting {
                                    track_id: tid,
                                    kind,
                                    output_bus,
                                    hardware_output,
                                    sends: Box::new(sends),
                                });
                                synth_discrete = true;
                            }
                        });
                        ui.add_space(2.0);
                    }

                } else {
                    ui.label("No tracks available.");
                }
                self.layout.inspector_tab = inspector_tab;
                if show_in_devices {
                    self.show_selected_track_devices();
                }
                if let Some((track_id, armed)) = arm_request {
                    set_track_armed(&mut self.project, track_id, armed);
                    midi_routing_changed = true;
                }
                if midi_routing_changed {
                    self.sync_armed_track();
                }

                // Master volume and output live in the transport bar (every view) and
                // the mixer; the inspector stays scoped to the selected track.

                for cmd in pending_cmds {
                    self.send_command(cmd);
                }
                if let Some(request) = auto_write_local {
                    self.auto_write.requests.push(request);
                }

                if toggle_tuner {
                    self.tuner.enabled = !self.tuner.enabled;
                }
                if let Some(target) = learn_arm_request {
                    self.arm_midi_learn(target, ui_time);
                }
                if clap_scan_request && self.clap.scan_rx.is_none() {
                    let (tx, rx) = std::sync::mpsc::channel();
                    self.clap.scan_rx = Some(rx);
                    std::thread::spawn(move || {
                        let _ = tx.send(crate::plugin_worker::scan());
                    });
                }
                if clap_open_instrument && let Some(tid) = inspector_tid {
                    self.clap.editor_slot = Some((tid, ClapPluginRole::Instrument));
                }
                if let Some((id, title)) = clap_toggle_window
                    && let Some(loaded) = self.clap.instances.get_mut(&id)
                {
                    if loaded.editor_open() {
                        loaded.close_editor();
                    } else if let Err(err) = loaded.open_editor(&title) {
                        let message = format!("{}: {err}", loaded.plugin_name);
                        self.clap.error = Some(message.clone());
                        self.set_status(message, true, ui_time);
                    }
                }
                if instrument_swapped {
                    // Resync after the end-of-frame normalization, so the
                    // engine drops the old instrument's lanes/modulators.
                    self.edits.queue_sync(crate::edit::Sync::TRACKS);
                } else if clap_sync_needed {
                    self.edits.queue_sync(crate::edit::Sync::PLUGINS);
                }

                if inspector_tab == InspectorTab::Fx || inspector_tid.is_none() {
                theme::card(ui, |ui| {
                    if self.draw_clap_rack_section(ui, ui_time) {
                        synth_discrete = true;
                    }
                });
                }

                *gesture_active |= synth_gesture;
                *discrete_edited |= synth_discrete;
            });
    }
}

/// Which part of the track inspector shows below its channel header.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum InspectorTab {
    /// Routing, input trim, width, polarity and organising.
    #[default]
    Track,
    /// The instrument and its sound (instrument tracks only).
    Instrument,
    /// The channel filter and the plug-in effects rack.
    Fx,
    /// Sends, output and automation.
    Sends,
}

/// A routing edit can reconnect the MIDI path or replace the engine patch.
/// Show a local draft while dragging, then publish just the release value.
/// The enclosing widget IDs are scoped to the document and track.
fn routing_number(
    ui: &mut egui::Ui,
    value: &mut u8,
    max: u8,
    prefix: &str,
    suffix: &str,
) -> egui::Response {
    let id = ui.next_auto_id().with("routing_draft");
    let draft = ui.data_mut(|data| data.remove_temp::<u8>(id));
    let mut shown = draft.unwrap_or(*value);
    let response = ui.add(crate::theme::boxed(
        egui::DragValue::new(&mut shown)
            .range(1..=max)
            .prefix(prefix)
            .suffix(suffix)
            .update_while_editing(false),
    ));
    if response.dragged() {
        ui.data_mut(|data| data.insert_temp(id, shown));
    } else if response.enabled() && (response.changed() || response.drag_stopped()) {
        *value = shown;
    }
    response
}

fn track_edit_options(
    ui: &mut egui::Ui,
    track: &mut daw_core::Track,
    locked: bool,
    synth_gesture: &mut bool,
    synth_discrete: &mut bool,
    midi_routing_changed: &mut bool,
    pending_cmds: &mut Vec<Command>,
) {
    let tid = track.id;
    ui.horizontal(|ui| {
        ui.label("Folder");
        let path = ui
            .add(
                egui::TextEdit::singleline(&mut track.folder)
                    .hint_text("Optional, e.g. Drums / Room")
                    .char_limit(96)
                    .desired_width(ui.available_width()),
            )
            .on_hover_text(
                "Separate nested folders with /. Or right-click a track: Move to Folder.",
            );
        *synth_gesture |= path.has_focus();
        if path.lost_focus() {
            track.folder = crate::timeline::normalize_folder(&track.folder);
        }
    });
    if track.accepts_clips() {
        ui.horizontal(|ui| {
            ui.label("Edit group");
            let label = |n: u8| {
                if n == 0 {
                    String::from("Off")
                } else {
                    n.to_string()
                }
            };
            egui::ComboBox::from_id_salt(("edits", tid))
                .selected_text(label(track.edit_group))
                .show_picker(ui, |ui| {
                    for i in 0..=16 {
                        *synth_discrete |= ui
                            .selectable_value(&mut track.edit_group, i, label(i))
                            .changed();
                    }
                })
                .response
                .on_hover_text(
                    "Link aligned microphone clips for moves, cuts, trims, fades and comping.",
                );
        });
    }
    if track.input_source == daw_core::TrackInputSource::Midi && track.accepts_clips() {
        let old = track.patch.mpe;
        let zone = &mut track.patch.mpe;
        ui.add_enabled_ui(!locked, |ui| {
            ui.horizontal_wrapped(|ui| {
                let mut enabled = zone.members > 0;
                if crate::theme::checkbox(ui, &mut enabled, "MPE")
                    .on_hover_text(
                        "Match the zone and pitch range on your controller and instrument.",
                    )
                    .changed()
                {
                    zone.members = if enabled { 15 } else { 0 };
                }
                if enabled {
                    ui.selectable_value(&mut zone.upper, false, "Lower");
                    ui.selectable_value(&mut zone.upper, true, "Upper");
                    routing_number(ui, &mut zone.members, 15, "", " members");
                    routing_number(ui, &mut zone.bend_semitones, 96, "", " st")
                        .on_hover_text("Pitch bend range per member channel, in semitones");
                }
            });
        });
        if old != *zone {
            if zone.members > 0 {
                track.midi_input_channel = None;
                *midi_routing_changed = true;
            }
            pending_cmds.push(Command::UpsertTrack {
                track_id: tid,
                patch: track.patch,
                frozen: track.is_frozen(),
                volume: track.volume,
                pan: track.pan,
                muted: track.muted,
                solo: track.solo,
                filter: track.filter,
            });
            *synth_discrete = true;
        }
    }
}
#[cfg(test)]
mod width_tests {
    use crate::DawApp;
    use eframe::egui;

    #[test]
    fn inspector_keeps_its_width_from_frame_to_frame() {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        ctx.enable_accesskit();
        let mut app = DawApp::new();
        let mut widths = Vec::new();
        for _ in 0..4 {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1440.0, 900.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    let (mut gesture, mut discrete) = (false, false);
                    app.show_track_inspector(ui, 0.0, false, &mut gesture, &mut discrete);
                },
            );
            out.textures_delta.clear();
            let right = out
                .platform_output
                .accesskit_update
                .unwrap()
                .nodes
                .into_iter()
                .filter_map(|(_, node)| node.bounds().map(|b| b.x1))
                .fold(0.0_f64, f64::max);
            widths.push(right);
        }
        assert!(
            widths.windows(2).all(|w| (w[0] - w[1]).abs() < 0.5),
            "{widths:?}"
        );
        assert!(widths[0] < 330.0, "{widths:?}");
    }
}

#[cfg(test)]
mod tab_tests {
    use super::InspectorTab;
    use crate::DawApp;
    use eframe::egui;

    /// Draws the inspector twice (layout settles on the second pass) and
    /// returns every text it painted.
    fn inspector_texts(app: &mut DawApp) -> Vec<String> {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut texts = Vec::new();
        for _ in 0..2 {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1440.0, 1600.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    let (mut gesture, mut discrete) = (false, false);
                    app.show_track_inspector(ui, 0.0, false, &mut gesture, &mut discrete);
                },
            );
            out.textures_delta.clear();
            texts = out
                .shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                    _ => None,
                })
                .collect();
        }
        texts
    }

    fn has(texts: &[String], label: &str) -> bool {
        texts.iter().any(|t| t == label)
    }

    #[test]
    fn each_tab_shows_its_own_sections_under_one_channel_header() {
        let mut app = DawApp::new();
        app.project = crate::demo::starter_demo();
        app.selected_track_id = app.project.tracks.first().map(|t| t.id);
        let expect = [
            (InspectorTab::Track, "Folder, Edit Group & MPE", "Attack"),
            (
                InspectorTab::Instrument,
                "Attack",
                "Folder, Edit Group & MPE",
            ),
            (InspectorTab::Fx, "TRACK FILTER", "Attack"),
            (InspectorTab::Sends, "AUTOMATION", "TRACK FILTER"),
        ];
        for (tab, shown, hidden) in expect {
            app.layout.inspector_tab = tab;
            let texts = inspector_texts(&mut app);
            assert!(
                has(&texts, "Volume") && has(&texts, "Pan"),
                "{tab:?}: header"
            );
            assert!(has(&texts, shown), "{tab:?} should show {shown}: {texts:?}");
            assert!(!has(&texts, hidden), "{tab:?} should hide {hidden}");
        }
    }

    #[test]
    fn return_tracks_have_no_instrument_tab() {
        let mut app = DawApp::new();
        app.project = crate::demo::starter_demo();
        let reverb = app
            .project
            .tracks
            .iter()
            .find(|t| t.is_return())
            .map(|t| t.id);
        app.selected_track_id = reverb;
        app.layout.inspector_tab = InspectorTab::Instrument;
        let texts = inspector_texts(&mut app);
        assert!(!has(&texts, "Instrument"), "{texts:?}");
        assert_eq!(app.layout.inspector_tab, InspectorTab::Track);
    }

    #[test]
    fn audio_tracks_hide_the_midi_ports_and_the_instrument_until_they_hold_notes() {
        let mut app = DawApp::new();
        app.project = crate::demo::starter_demo();
        let track = &mut app.project.tracks[0];
        let id = track.id;
        track.input_source = daw_core::TrackInputSource::AudioMono(0);
        app.selected_track_id = Some(id);
        assert!(!app.project.tracks[0].clips.is_empty());
        let texts = inspector_texts(&mut app);
        assert!(
            has(&texts, "Instrument") && has(&texts, "MIDI In"),
            "{texts:?}"
        );

        app.project.tracks[0].clips.clear();
        app.layout.inspector_tab = InspectorTab::Instrument;
        let texts = inspector_texts(&mut app);
        assert!(
            !has(&texts, "Instrument") && !has(&texts, "MIDI In"),
            "{texts:?}"
        );
        assert!(has(&texts, "Rec Input"), "{texts:?}");
        assert_eq!(app.layout.inspector_tab, InspectorTab::Track);
    }

    #[test]
    fn a_track_of_imported_audio_is_never_called_midi() {
        let mut app = DawApp::new();
        app.apply_capture_scenario(crate::capture::Scenario::BandAudio);
        let texts = inspector_texts(&mut app);
        assert!(
            has(&texts, "AUDIO") && has(&texts, "I/O & Routing (Audio clips)"),
            "{texts:?}"
        );
        // It can still be set up to record MIDI, and then says from where.
        assert!(has(&texts, "Instrument"), "{texts:?}");
        let id = app.active_track_id().unwrap();
        app.project.track_mut(id).unwrap().midi_input_port = Some("Keys".to_owned());
        let texts = inspector_texts(&mut app);
        assert!(has(&texts, "I/O & Routing (Keys · MIDI)"), "{texts:?}");

        app.apply_capture_scenario(crate::capture::Scenario::Band);
        let texts = inspector_texts(&mut app);
        assert!(
            has(&texts, "INST") && has(&texts, "I/O & Routing (All MIDI · MIDI)"),
            "{texts:?}"
        );
    }
}
