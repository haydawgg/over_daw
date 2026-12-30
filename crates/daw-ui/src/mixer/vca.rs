//! VCA fader strips and the A/B mix snapshot controls in the Mixer header.
//!
//! A VCA is a fader with no audio of its own: the engine multiplies each
//! member's gain by the VCA's level (and its volume lane). Requests that
//! need the app shell (undoable snapshot edits, adding a VCA, deleting a
//! track) are queued on the view and applied after the frame's edits.
use super::{
    MixerOutput, MixerView, db_drag_value, db_to_gain, fader_to_gain, format_db, gain_to_db,
    gain_to_fader, paint_fader, track_continuous_undo, volume_slider_live,
};
use crate::theme::{self, Button, OnStyle, palette, role};
use crate::{DawApp, edit::Sync};
use daw_core::{Command, Project, Track};
use eframe::egui;

/// Mixer actions the app shell applies after the frame's edits commit, each
/// as its own undo step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MixerRequest {
    /// Capture the current mix into snapshot slot `0` (A) or `1` (B).
    StoreMix(usize),
    /// Recall snapshot slot `0` (A) or `1` (B).
    RecallMix(usize),
    AddVca,
    /// A command from the Mixer's Add menu.
    Run(crate::CommandId),
    /// Delete a track (a VCA strip's Delete): its members' links go with it.
    DeleteTrack(u64),
}

const SLOT_NAMES: [&str; 2] = ["A", "B"];

impl MixerView {
    /// "Snapshot" controls: recall A or B, flip between them, or store the
    /// current mix into either. Recall leaves automation and plug-ins alone.
    pub(super) fn snapshot_controls(&mut self, ui: &mut egui::Ui, project: &Project) {
        ui.label(theme::micro_heading("Snapshot"));
        let saved = [project.mixes[0].is_some(), project.mixes[1].is_some()];
        for (slot, name) in SLOT_NAMES.iter().enumerate() {
            let current = self.last_mix == Some(slot) && saved[slot];
            let tip = if saved[slot] {
                format!(
                    "Recall mix {name}: levels, pan, mute, solo, sends, trim, polarity and width"
                )
            } else {
                format!("Mix {name} is empty: store the current mix with Store")
            };
            if ui
                .add_enabled(
                    saved[slot],
                    Button::new(*name)
                        .small()
                        .min_width(24.0)
                        .toggled(current, role::accent(), OnStyle::Tint)
                        .accessible_label(format!("Recall mix {name}"))
                        .tooltip(tip),
                )
                .clicked()
            {
                self.requests.push(MixerRequest::RecallMix(slot));
                self.last_mix = Some(slot);
            }
        }
        if ui
            .add_enabled(
                saved[0] && saved[1],
                Button::new("A/B")
                    .small()
                    .tooltip("Compare: recall the other snapshot"),
            )
            .clicked()
        {
            let other = if self.last_mix == Some(0) { 1 } else { 0 };
            self.requests.push(MixerRequest::RecallMix(other));
            self.last_mix = Some(other);
        }
        theme::Dropdown::new("mixer_snapshot_store", "Store")
            .small()
            .tooltip("Store the current mix as snapshot A or B")
            .show(ui, |ui| {
                for (slot, name) in SLOT_NAMES.iter().enumerate() {
                    let label = if saved[slot] {
                        format!("Replace {name} with Current Mix")
                    } else {
                        format!("Store Current Mix as {name}")
                    };
                    if ui.button(label).clicked() {
                        self.requests.push(MixerRequest::StoreMix(slot));
                        self.last_mix = Some(slot);
                        ui.close();
                    }
                }
            });
    }

    /// "Loudness" menu: the gain that would bring the master's integrated
    /// loudness to a target, and whether recent peaks would clip with it.
    pub(super) fn loudness_target_menu(&mut self, ui: &mut egui::Ui) {
        theme::Dropdown::new("mixer_loudness_target", "Loudness")
            .small()
            .tooltip("Compare the master's integrated loudness with a target")
            .show(ui, |ui| {
                ui.set_min_width(260.0);
                let mut target = self.loudness_target.unwrap_or(-14.0);
                if ui.add(crate::theme::ValueSlider::new(&mut target, -30.0..=-6.0)
                        .step_by(0.5)
                        .text("Target LUFS"),
                )
                .changed()
                {
                    self.loudness_target = Some(target);
                }
                let Some(integrated) = self
                    .loudness_integrated
                    .filter(|v| v.is_finite() && *v > -90.0)
                else {
                    ui.weak("Play the mix to measure loudness.");
                    return;
                };
                let gain = target - integrated;
                ui.label(format!(
                    "Integrated {integrated:.1} LUFS   ·   Short-term {}   ·   Momentary {}",
                    super::format_lufs(self.loudness_short_term),
                    super::format_lufs(self.loudness_momentary)
                ));
                ui.label(format!("Gain to target   {gain:+.1} dB"));
                let meter = &self.master_meter;
                let peak = meter.hold_l.max(meter.hold_r).max(1e-6).log10() * 20.0;
                ui.label(format!(
                    "Recent sample peak   {peak:.1} dBFS   ·   With gain   {:.1} dBFS",
                    peak + gain
                ));
                if peak + gain > 0.0 {
                    ui.colored_label(
                        ui.visuals().warn_fg_color,
                        "This gain would clip recent peaks. Lower the target or limit the master.",
                    );
                }
                ui.weak("Estimates use recent sample peaks. Check the full render for intersample peaks.");
            });
    }

    /// One VCA strip: name, mute, fader with its dB box, and its members.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn vca_strip(
        &mut self,
        ui: &mut egui::Ui,
        track: &mut Track,
        members: &[String],
        selected_track_id: &mut Option<u64>,
        strip_w: f32,
        strip_h: f32,
        fader_h: f32,
        mute_request: &mut Option<(u64, bool)>,
        out: &mut MixerOutput,
    ) -> egui::Response {
        let selected = *selected_track_id == Some(track.id);
        let accent = crate::track_accent_color(track);
        let strip = egui::Frame::new()
            .fill(if selected {
                palette::bg3()
            } else {
                palette::bg2()
            })
            .stroke(egui::Stroke::new(
                1.0,
                if selected {
                    accent
                } else {
                    theme::palette::strip_border()
                },
            ))
            .corner_radius(crate::theme::radius::XS)
            .inner_margin(egui::Margin::symmetric(8, 6))
            .show(ui, |ui| {
                ui.vertical(|ui| {
                    ui.set_width(strip_w);
                    ui.set_max_width(strip_w);
                    ui.set_min_height((strip_h - 18.0).max(190.0));
                    let (bar, _) = ui
                        .allocate_exact_size(egui::vec2(strip_w - 4.0, 4.0), egui::Sense::hover());
                    ui.painter().rect_filled(
                        bar,
                        2.0,
                        accent.gamma_multiply(if track.muted { 0.3 } else { 1.0 }),
                    );
                    ui.add_space(3.0);
                    self.vca_title(ui, track, selected_track_id, strip_w, out);
                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        let mute = ui.add(
                            Button::new("M")
                                .min_width(24.0)
                                .toggled(track.muted, role::MUTE, OnStyle::Solid)
                                .tooltip("Mute every track on this VCA"),
                        );
                        if mute.clicked() {
                            *mute_request = Some((track.id, false));
                        }
                        let count = match members.len() {
                            0 => "No tracks".to_owned(),
                            1 => "1 track".to_owned(),
                            n => format!("{n} tracks"),
                        };
                        theme::caption(ui, &count);
                    });
                    ui.add_space(4.0);
                    let automated = track.volume_automation.is_active();
                    let live = automated
                        .then(|| track.volume_automation.value_at(self.playhead_tick))
                        .flatten()
                        .map(gain_to_fader);
                    ui.horizontal(|ui| {
                        ui.add_space(6.0);
                        ui.style_mut().spacing.slider_width = fader_h;
                        let mut position = gain_to_fader(track.volume);
                        let fader = volume_slider_live(ui, &mut position, true, live)
                            .on_hover_text("Scales every member's level. Double-click for 0 dB");
                        if fader.changed() {
                            track.volume = fader_to_gain(position);
                        }
                        paint_fader(
                            ui,
                            fader.rect,
                            position,
                            automated,
                            live,
                            fader.hovered() || fader.dragged(),
                        );
                        let held = fader.dragged()
                            || (fader.is_pointer_button_down_on()
                                && ui.input(|i| i.pointer.primary_down()));
                        if fader.double_clicked() {
                            track.volume = 1.0;
                            out.discrete_edited = true;
                        }
                        if fader.changed() || held || fader.double_clicked() {
                            out.commands.push(Command::SetTrackVolume {
                                track_id: track.id,
                                volume: track.volume,
                            });
                        }
                        track_continuous_undo(
                            &fader,
                            &mut out.gesture_active,
                            &mut out.discrete_edited,
                        );
                        fader.context_menu(|ui| {
                            if ui.button("Automate Volume (Show Lane)").clicked() {
                                out.open_auto_lane =
                                    Some((track.id, crate::timeline::AutoParam::Volume));
                                ui.close();
                            }
                        });
                    });
                    let mut db = gain_to_db(track.volume);
                    let db_box = theme::value_box_sized(
                        ui,
                        egui::vec2(theme::VALUE_WIDTH, ui.spacing().interact_size.y),
                        db_drag_value(&mut db),
                    )
                    .on_hover_text(format!("VCA level {}", format_db(track.volume)));
                    if db_box.changed() {
                        track.volume = db_to_gain(db).clamp(0.0, 1.5);
                        out.commands.push(Command::SetTrackVolume {
                            track_id: track.id,
                            volume: track.volume,
                        });
                    }
                    track_continuous_undo(
                        &db_box,
                        &mut out.gesture_active,
                        &mut out.discrete_edited,
                    );
                    ui.add_space(4.0);
                    ui.separator();
                    egui::ScrollArea::vertical()
                        .id_salt(("vca_members", track.id))
                        .max_height(72.0)
                        .show(ui, |ui| {
                            if members.is_empty() {
                                ui.label(
                                    egui::RichText::new("Assign tracks from their Output menu")
                                        .size(12.0)
                                        .color(palette::text_faint()),
                                );
                            }
                            for name in members {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(name)
                                            .size(12.0)
                                            .color(palette::text_muted()),
                                    )
                                    .truncate(),
                                );
                            }
                        });
                });
            });
        if strip.response.contains_pointer() && ui.input(|i| i.pointer.primary_pressed()) {
            *selected_track_id = Some(track.id);
        }
        strip.response
    }

    fn vca_title(
        &mut self,
        ui: &mut egui::Ui,
        track: &mut Track,
        selected_track_id: &mut Option<u64>,
        strip_w: f32,
        out: &mut MixerOutput,
    ) {
        if let Some((id, draft, focused)) = self.renaming.as_mut()
            && *id == track.id
        {
            let edit = ui.add(
                egui::TextEdit::singleline(draft)
                    .desired_width(strip_w - 4.0)
                    .hint_text("VCA name"),
            );
            let cancel = ui.input(|i| i.key_pressed(egui::Key::Escape));
            if !*focused {
                edit.request_focus();
                *focused = true;
            } else if edit.lost_focus() || !edit.has_focus() || cancel {
                let name = draft.trim().to_owned();
                if !cancel && !name.is_empty() && name != track.name {
                    track.name = name;
                    out.discrete_edited = true;
                }
                self.renaming = None;
            }
            return;
        }
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                theme::badge(ui, "VCA", role::AUTO_VOLUME);
                let title = ui
                    .add(
                        egui::Label::new(theme::heading(&track.name).color(
                            if *selected_track_id == Some(track.id) {
                                palette::text()
                            } else {
                                palette::text_muted()
                            },
                        ))
                        .truncate()
                        .sense(egui::Sense::click()),
                    )
                    .on_hover_text(format!(
                        "{} · Click to select · double-click to rename",
                        track.name
                    ));
                if title.clicked() {
                    *selected_track_id = Some(track.id);
                }
                if title.double_clicked() {
                    self.renaming = Some((track.id, track.name.clone(), false));
                }
                title.context_menu(|ui| {
                    if ui.button("Rename").clicked() {
                        self.renaming = Some((track.id, track.name.clone(), false));
                        ui.close();
                    }
                    if ui.button("Delete VCA").clicked() {
                        self.requests.push(MixerRequest::DeleteTrack(track.id));
                        ui.close();
                    }
                    if let Some(color) = crate::color_swatches(ui, track.color) {
                        track.color = Some(color);
                        out.discrete_edited = true;
                        ui.close();
                    }
                });
            });
        });
    }
}

impl DawApp {
    /// Adds a VCA fader and selects it.
    pub(crate) fn add_vca(&mut self, ui_time: f64) {
        let name = self.project.unique_track_name("VCA");
        match self.project.add_vca_track(name.clone()) {
            Some(id) => {
                self.sync_project_to_engine(false, Some(ui_time));
                self.selected_track_id = Some(id);
                self.selected_clip = None;
                self.set_status(
                    format!("Added “{name}”: assign tracks to it from their Output menu"),
                    false,
                    ui_time,
                );
            }
            None => self.set_status(
                format!(
                    "Can't add a VCA: the limit is {} VCAs and {} tracks",
                    daw_core::MAX_VCAS,
                    daw_core::MAX_TRACKS
                ),
                true,
                ui_time,
            ),
        }
    }

    /// Applies the Mixer's queued requests, each as one undo step.
    pub(crate) fn apply_mixer_requests(&mut self, ctx: &egui::Context, ui_time: f64) {
        for request in std::mem::take(&mut self.mixer.requests) {
            let locked = self.recording.session.is_some()
                || self.recording.is_finalizing()
                || self.edits.dragging();
            if locked {
                self.set_status("Finish recording or editing first", true, ui_time);
                continue;
            }
            match request {
                MixerRequest::StoreMix(slot) => {
                    self.edit(Sync::NONE, |app| app.project.capture_mix(slot));
                }
                MixerRequest::RecallMix(slot) => {
                    self.edit(Sync::TRACKS, |app| app.project.recall_mix(slot));
                }
                MixerRequest::Run(id) => self.run_command(id, ctx, ui_time),
                MixerRequest::AddVca => self.edit(Sync::NONE, |app| app.add_vca(ui_time)),
                MixerRequest::DeleteTrack(id) => {
                    if self.recording.protects_track(id) || !self.project.can_delete_track(id) {
                        self.set_status("This track can't be deleted now", true, ui_time);
                        continue;
                    }
                    // One step: the track and every member's link to it.
                    self.edit(Sync::TRACKS, |app| {
                        if app.project.delete_track(id) {
                            app.send_command(Command::RemoveTrack { track_id: id });
                            app.timeline.clear_track_ui_state(id);
                            app.sync_selection_bounds();
                        }
                    });
                    self.set_undoable_status("Deleted track", ui_time);
                }
            }
        }
    }
}
