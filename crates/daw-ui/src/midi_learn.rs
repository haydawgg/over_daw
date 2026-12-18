//! MIDI Learn: bind hardware CCs/notes to mixer, transport, macro and CLAP
//! parameters, then apply incoming values to the project and engine.

use daw_core::{
    MAX_MIDI_MAPPINGS, MidiControlSource, MidiLearnSourceKind, MidiLearnTarget, MidiMapping,
    TaggedMidiEvent,
};
use daw_engine::clap_host::ClapTrackCommand;

use crate::DawApp;

pub(crate) fn midi_target_label(target: &MidiLearnTarget) -> String {
    match target {
        MidiLearnTarget::TransportPlay => "Transport Play".to_owned(),
        MidiLearnTarget::TransportStop => "Transport Stop".to_owned(),
        MidiLearnTarget::TransportRecord => "Transport Record".to_owned(),
        MidiLearnTarget::MasterVolume => "Master Volume".to_owned(),
        MidiLearnTarget::TrackVolume { track_id } => format!("Track {track_id} Volume"),
        MidiLearnTarget::TrackPan { track_id } => format!("Track {track_id} Pan"),
        MidiLearnTarget::TrackMute { track_id } => format!("Track {track_id} Mute"),
        MidiLearnTarget::TrackSolo { track_id } => format!("Track {track_id} Solo"),
        MidiLearnTarget::TrackSend {
            track_id,
            return_id,
        } => format!("Track {track_id} Send {return_id}"),
        MidiLearnTarget::TrackMacro {
            track_id,
            mod_index,
        } => {
            format!("Track {track_id} Macro {}", mod_index + 1)
        }
        MidiLearnTarget::ClapParam {
            track_id,
            slot,
            param_id,
            ..
        } => format!("Track {track_id} Plug-in Slot {slot} Param {param_id}"),
    }
}

/// [`midi_target_label`] with real track names resolved from the project
/// (UX Batch 1.5): `"Drums Volume"`, `"Master · Compressor Threshold"`, ….
pub(crate) fn midi_target_label_in_project(
    project: &daw_core::Project,
    target: &MidiLearnTarget,
) -> String {
    let track_name = |id: u64| {
        if id == daw_core::MASTER_BUS_ID {
            "Master".to_owned()
        } else {
            project
                .track(id)
                .map_or_else(|| format!("Track {id}"), |t| t.name.clone())
        }
    };
    match target {
        MidiLearnTarget::TrackVolume { track_id } => format!("{} Volume", track_name(*track_id)),
        MidiLearnTarget::TrackPan { track_id } => format!("{} Pan", track_name(*track_id)),
        MidiLearnTarget::TrackMute { track_id } => format!("{} Mute", track_name(*track_id)),
        MidiLearnTarget::TrackSolo { track_id } => format!("{} Solo", track_name(*track_id)),
        MidiLearnTarget::TrackSend {
            track_id,
            return_id,
        } => format!("{} → {}", track_name(*track_id), track_name(*return_id)),
        MidiLearnTarget::TrackMacro {
            track_id,
            mod_index,
        } => format!("{} Macro {}", track_name(*track_id), mod_index + 1),
        MidiLearnTarget::ClapParam {
            track_id,
            slot,
            param_id,
            ..
        } => {
            let param_name = if *track_id == daw_core::MASTER_BUS_ID {
                project
                    .master_param_automation
                    .iter()
                    .find(|l| l.slot == *slot && l.param_id == *param_id)
                    .map(|l| l.name.clone())
            } else {
                project.track(*track_id).and_then(|t| {
                    t.param_automation
                        .iter()
                        .find(|l| l.slot == *slot && l.param_id == *param_id)
                        .map(|l| l.name.clone())
                })
            };
            match param_name {
                Some(name) if !name.is_empty() => format!("{} · {name}", track_name(*track_id)),
                _ => format!("{} · Slot {slot} Param {param_id}", track_name(*track_id)),
            }
        }
        _ => midi_target_label(target),
    }
}

/// Live (playhead-evaluated, denormalized) value of an active plug-in
/// parameter lane, for automation ghost indicators on sliders. `None` when
/// no lane exists, the lane is Off/empty, or evaluating yields no value.
pub(crate) fn param_live_value(
    project: &daw_core::Project,
    track_id: u64,
    slot: u8,
    param_id: u32,
    tick: u64,
) -> Option<f32> {
    let lane = if track_id == daw_core::MASTER_BUS_ID {
        project
            .master_param_automation
            .iter()
            .find(|l| l.slot == slot && l.param_id == param_id)?
    } else {
        project
            .track(track_id)?
            .param_automation
            .iter()
            .find(|l| l.slot == slot && l.param_id == param_id)?
    };
    lane.lane
        .is_active()
        .then(|| lane.lane.value_at(tick))
        .flatten()
        .map(|n| lane.denormalize(n) as f32)
}

/// Short badge (`CC7` / `N60`) for the mapping bound to `target`, if any
/// (Feature 4 Ableton-style overlay).
#[must_use]
pub(crate) fn mapping_badge_for(
    project: &daw_core::Project,
    target: &MidiLearnTarget,
) -> Option<String> {
    let mapping = project.midi_mappings.iter().find(|m| m.target == *target)?;
    Some(match mapping.source.kind {
        MidiLearnSourceKind::Cc(cc) => format!("CC{cc}"),
        MidiLearnSourceKind::Note(note) => format!("N{note}"),
    })
}

/// Paints the MIDI Learn overlay over a learnable control's rect: pulsing
/// purple while armed (waiting for hardware input), steady blue when a
/// mapping exists, faint accent otherwise. `armed` shows a `WAIT…` tag;
/// a mapped control shows its `CCnn`/`Nnn` badge.
pub(crate) fn paint_learn_overlay(
    ui: &egui::Ui,
    rect: egui::Rect,
    armed: bool,
    mapped_badge: Option<&str>,
) {
    let painter = ui.painter();
    let pulse = crate::theme::pulse(ui.ctx(), 2.0);
    let fill = if armed {
        crate::theme::alpha(crate::theme::role::LEARN, (55.0 + 45.0 * pulse) as u8)
    } else if mapped_badge.is_some() {
        crate::theme::alpha(crate::theme::role::MAPPED, 42)
    } else {
        crate::theme::alpha(crate::theme::role::ACCENT, 28)
    };
    let stroke_color = if armed {
        crate::theme::role::LEARN_LINE
    } else if mapped_badge.is_some() {
        crate::theme::role::PLAYHEAD
    } else {
        crate::theme::role::ACCENT.gamma_multiply(0.75)
    };
    painter.rect_filled(rect, 4.0, fill);
    painter.rect_stroke(
        rect,
        4.0,
        egui::Stroke::new(if armed { 1.8 } else { 1.0 }, stroke_color),
        egui::StrokeKind::Inside,
    );
    let tag = if armed { Some("WAIT…") } else { mapped_badge };
    if let Some(tag) = tag {
        let galley = painter.layout_no_wrap(
            tag.to_owned(),
            egui::FontId::monospace(10.0),
            crate::theme::palette::HIGHLIGHT,
        );
        let badge_rect = egui::Rect::from_min_size(
            rect.min + egui::vec2(2.0, 2.0),
            galley.size() + egui::vec2(6.0, 2.0),
        );
        painter.rect_filled(
            badge_rect,
            3.0,
            if armed {
                crate::theme::role::LEARN_BADGE
            } else {
                crate::theme::role::MAPPED_BADGE
            },
        );
        painter.galley(
            badge_rect.min + egui::vec2(3.0, 1.0),
            galley,
            crate::theme::palette::HIGHLIGHT,
        );
    }
}

impl DawApp {
    /// Slim purple banner shown while MIDI Learn mode is on (Feature 4),
    /// drawn at the top of the central panel next to the take banner.
    pub(crate) fn draw_midi_learn_banner(&mut self, ui: &mut egui::Ui, ui_time: f64) {
        if !self.midi_learn.mode {
            return;
        }
        egui::Frame::new()
            .fill(crate::theme::alpha(crate::theme::role::LEARN_PANEL, 110))
            .corner_radius(8.0)
            .inner_margin(egui::Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        egui::RichText::new(format!(
                            "{} — Click any highlighted control, then turn a hardware knob or key",
                            crate::CommandId::MidiLearn.hint(ui.ctx(), "MIDI Learn Mode")
                        ))
                        .color(crate::theme::palette::HIGHLIGHT),
                    );
                    if let Some(target) = &self.midi_learn.target {
                        ui.label(
                            egui::RichText::new(format!(
                                "Waiting for hardware input → {}",
                                midi_target_label_in_project(&self.project, target)
                            ))
                            .color(crate::theme::role::AUTO_PARAM),
                        );
                    }
                    ui.label(
                        egui::RichText::new(format!("{} mapped", self.project.midi_mappings.len()))
                            .color(crate::theme::palette::HIGHLIGHT),
                    );
                    if ui
                        .add(crate::theme::Button::primary("Done").small())
                        .clicked()
                    {
                        self.midi_learn.mode = false;
                        self.midi_learn.target = None;
                        self.set_status("MIDI Learn off", false, ui_time);
                    }
                });
            });
        ui.add_space(4.0);
    }

    /// Sends the current learned-CC bitmap so instruments do not also react
    /// to knobs that MIDI Learn owns.
    pub(crate) fn sync_consumed_midi_ccs(&mut self) {
        let mut mask_by_channel = [[0_u64; 2]; 16];
        for mapping in &self.project.midi_mappings {
            if let MidiLearnSourceKind::Cc(cc) = mapping.source.kind {
                let channel = usize::from(mapping.source.channel.min(15));
                mask_by_channel[channel][usize::from(cc) / 64] |= 1_u64 << (cc % 64);
            }
        }
        self.send_command(daw_core::Command::SetConsumedMidiCcs {
            mask_by_channel: Box::new(mask_by_channel),
        });
    }

    /// Arms `target`; the next incoming CC or note creates a mapping.
    pub(crate) fn arm_midi_learn(&mut self, target: MidiLearnTarget, ui_time: f64) {
        self.midi_learn.target = Some(target);
        self.set_status(
            "MIDI Learn: move a hardware knob or play a note",
            false,
            ui_time,
        );
    }

    /// Handles one incoming event while learning. Returns true when the
    /// event created a mapping (and should not also drive a mapping).
    pub(crate) fn handle_midi_learn(&mut self, event: &TaggedMidiEvent, ui_time: f64) -> bool {
        if !self.midi_learn.mode {
            return false;
        }
        let Some(target) = self.midi_learn.target.clone() else {
            return false;
        };
        let kind = match event.event {
            daw_core::LiveMidiEvent::ControlChange { cc, .. } => MidiLearnSourceKind::Cc(cc),
            daw_core::LiveMidiEvent::NoteOn { pitch, velocity } if velocity > 0 => {
                MidiLearnSourceKind::Note(pitch)
            }
            _ => return false,
        };
        let source = MidiControlSource {
            channel: event.channel.min(15),
            kind,
        };
        let before = self.project.clone();
        self.project
            .midi_mappings
            .retain(|mapping| mapping.source != source);
        self.project.midi_mappings.push(MidiMapping {
            source,
            target,
            min: 0.0,
            max: 1.0,
            invert: false,
        });
        self.project.midi_mappings.truncate(MAX_MIDI_MAPPINGS);
        self.commit_edit(&before, crate::edit::Sync::NONE);
        self.sync_consumed_midi_ccs();
        // Learning is not a press. Rearm the new mapping independently
        // of the previous owner's button state.
        if let daw_core::LiveMidiEvent::ControlChange { cc, .. } = event.event {
            self.midi_learn
                .high_ccs
                .retain(|&(_, channel, id)| (channel, id) != (event.channel, cc));
        }
        self.midi_learn.target = None;
        self.set_status("MIDI mapping learned", false, ui_time);
        true
    }

    /// Applies every matching mapping for one hardware event. Returns true
    /// when a learned controller owns the CC instead of the musical input.
    pub(crate) fn apply_midi_mappings(&mut self, event: &TaggedMidiEvent, ui_time: f64) -> bool {
        self.poll_midi_learn_gesture(ui_time);
        if self.project.midi_mappings.is_empty() {
            return false;
        }
        let (value, rising) = match event.event {
            daw_core::LiveMidiEvent::ControlChange { cc, value } => {
                let key = (event.port_index, event.channel, cc);
                let rising = if value >= 64 {
                    self.midi_learn.high_ccs.insert(key)
                } else {
                    self.midi_learn.high_ccs.remove(&key);
                    false
                };
                (f32::from(value) / 127.0, rising)
            }
            daw_core::LiveMidiEvent::NoteOn { velocity, .. } => {
                (f32::from(velocity) / 127.0, velocity > 0)
            }
            _ => return false,
        };
        let mut mappings: Vec<MidiMapping> = self
            .project
            .midi_mappings
            .iter()
            .filter(|mapping| {
                mapping.source.channel == event.channel.min(15)
                    && match (mapping.source.kind, event.event) {
                        (
                            MidiLearnSourceKind::Cc(cc),
                            daw_core::LiveMidiEvent::ControlChange { cc: event_cc, .. },
                        ) => cc == event_cc,
                        (
                            MidiLearnSourceKind::Note(note),
                            daw_core::LiveMidiEvent::NoteOn { pitch, .. },
                        ) => note == pitch,
                        _ => false,
                    }
            })
            .cloned()
            .collect();
        if mappings.is_empty() {
            return false;
        }
        let consumed = matches!(event.event, daw_core::LiveMidiEvent::ControlChange { .. });
        // Do not open a project gesture for the release or repeat of a
        // switch. Continuous mappings sharing this CC still get every value.
        if !rising {
            mappings.retain(|m| {
                !matches!(
                    m.target,
                    MidiLearnTarget::TransportPlay
                        | MidiLearnTarget::TransportStop
                        | MidiLearnTarget::TransportRecord
                        | MidiLearnTarget::TrackMute { .. }
                        | MidiLearnTarget::TrackSolo { .. }
                )
            });
        }
        // One undo step per knob sweep, not per CC message: opening the
        // param gesture records the pre-sweep snapshot through the edit
        // funnel; later CCs fold into it until flushed (idle timeout, or
        // explicitly before Undo/Redo/Save/Export/replace). Transport-only
        // mappings mutate no project state and open no gesture.
        let mutates_project = mappings.iter().any(|mapping| {
            !matches!(
                mapping.target,
                MidiLearnTarget::TransportPlay
                    | MidiLearnTarget::TransportStop
                    | MidiLearnTarget::TransportRecord
            )
        });
        if mutates_project
            && !self
                .undo
                .param_gesture_active(crate::edit::ParamGestureKey::MidiLearn)
        {
            self.begin_param_gesture(crate::edit::ParamGestureKey::MidiLearn);
        }
        let mut changed = false;
        for mapping in mappings {
            let mut norm = mapping.min + (mapping.max - mapping.min) * value;
            if mapping.invert {
                norm = mapping.min + mapping.max - norm;
            }
            changed |= self.apply_midi_target(&mapping.target, norm, rising, ui_time);
        }
        if changed && mutates_project {
            self.midi_learn.gesture_last = Some(ui_time);
        }
        consumed
    }

    /// Closes an open MIDI Learn CC gesture, keeping its single undo step.
    /// Called before Undo/Redo, Save, Export, and project replacement so a
    /// sweep in flight can never be recorded against the wrong project.
    pub(crate) fn flush_midi_learn_gesture(&mut self) {
        if self
            .undo
            .param_gesture_active(crate::edit::ParamGestureKey::MidiLearn)
        {
            self.end_param_gesture(crate::edit::ParamGestureKey::MidiLearn);
        }
        self.midi_learn.gesture_last = None;
    }

    /// Closes the MIDI Learn gesture after about 300 ms without a CC.
    pub(crate) fn poll_midi_learn_gesture(&mut self, ui_time: f64) {
        if let Some(last) = self.midi_learn.gesture_last
            && ui_time - last > 0.3
        {
            self.flush_midi_learn_gesture();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_midi_target(
        &mut self,
        target: &MidiLearnTarget,
        value: f32,
        rising: bool,
        ui_time: f64,
    ) -> bool {
        let value = value.clamp(0.0, 1.0);
        match target {
            MidiLearnTarget::TransportPlay => {
                if rising {
                    // Same path as the transport Play button; transport
                    // state is runtime state, so no undo step is recorded.
                    if self.recording.session.is_some() {
                        self.finish_recording_as_edit(ui_time);
                    } else {
                        let cmd_tx = self.audio.engine.as_mut().map(|c| &mut c.cmd_tx);
                        self.transport
                            .set_playing(&mut self.project.transport, true, cmd_tx);
                    }
                }
                false
            }
            MidiLearnTarget::TransportStop => {
                if rising {
                    // Same path as the transport Stop button: finishing a
                    // recording first keeps the take instead of stranding
                    // the UI in an active recording session.
                    if self.recording.session.is_some() {
                        self.finish_recording_as_edit(ui_time);
                    }
                    let cmd_tx = self.audio.engine.as_mut().map(|c| &mut c.cmd_tx);
                    self.transport
                        .stop_and_rewind(&mut self.project.transport, cmd_tx);
                }
                false
            }
            MidiLearnTarget::TransportRecord => {
                if rising {
                    if self.recording.session.is_some() {
                        self.finish_recording_as_edit(ui_time);
                    } else {
                        self.start_recording(ui_time);
                    }
                    return true;
                }
                false
            }
            MidiLearnTarget::MasterVolume => {
                self.project.master_volume = value * 1.5;
                self.send_command(daw_core::Command::SetMasterVolume(
                    self.project.master_volume,
                ));
                self.note_auto_write_from_controller(
                    daw_core::MASTER_BUS_ID,
                    crate::auto_write::AutoLaneKind::Volume,
                    self.project.master_volume,
                    ui_time,
                );
                true
            }
            MidiLearnTarget::TrackVolume { track_id } => {
                let Some(track) = self.project.track_mut(*track_id) else {
                    return false;
                };
                track.volume = value * 1.5;
                let volume = track.volume;
                self.send_command(daw_core::Command::SetTrackVolume {
                    track_id: *track_id,
                    volume,
                });
                self.note_auto_write_from_controller(
                    *track_id,
                    crate::auto_write::AutoLaneKind::Volume,
                    volume,
                    ui_time,
                );
                true
            }
            MidiLearnTarget::TrackPan { track_id } => {
                let Some(track) = self.project.track_mut(*track_id) else {
                    return false;
                };
                let pan = value * 2.0 - 1.0;
                track.pan = pan;
                self.send_command(daw_core::Command::SetTrackPan {
                    track_id: *track_id,
                    pan,
                });
                self.note_auto_write_from_controller(
                    *track_id,
                    crate::auto_write::AutoLaneKind::Pan,
                    pan,
                    ui_time,
                );
                true
            }
            MidiLearnTarget::TrackMute { track_id } => {
                if !rising {
                    return false;
                }
                let Some(track) = self.project.track_mut(*track_id) else {
                    return false;
                };
                track.muted = !track.muted;
                let muted = track.muted;
                self.send_command(daw_core::Command::SetTrackMute {
                    track_id: *track_id,
                    muted,
                });
                true
            }
            MidiLearnTarget::TrackSolo { track_id } => {
                if !rising {
                    return false;
                }
                let Some(track) = self.project.track_mut(*track_id) else {
                    return false;
                };
                track.solo = !track.solo;
                let solo = track.solo;
                self.send_command(daw_core::Command::SetTrackSolo {
                    track_id: *track_id,
                    solo,
                });
                true
            }
            MidiLearnTarget::TrackSend {
                track_id,
                return_id,
            } => {
                if !self.project.set_send_level(*track_id, *return_id, value) {
                    return false;
                }
                if let Some(track) = self.project.track(*track_id) {
                    let (kind, output_bus, hardware_output, sends) = track.routing();
                    self.send_command(daw_core::Command::SetTrackRouting {
                        track_id: *track_id,
                        kind,
                        output_bus,
                        hardware_output,
                        sends: Box::new(sends),
                    });
                }
                self.note_auto_write_from_controller(
                    *track_id,
                    crate::auto_write::AutoLaneKind::Send {
                        return_id: *return_id,
                    },
                    value,
                    ui_time,
                );
                true
            }
            MidiLearnTarget::TrackMacro {
                track_id,
                mod_index,
            } => {
                let Some(track) = self.project.track_mut(*track_id) else {
                    return false;
                };
                let Some(modulator) = track.modulators.get_mut(usize::from(*mod_index)) else {
                    return false;
                };
                if let daw_core::ModSource::Macro { value: macro_value } = &mut modulator.source {
                    *macro_value = value;
                    let modulators = track.fixed_modulators();
                    self.send_command(daw_core::Command::SetTrackModulators {
                        track_id: *track_id,
                        modulators: Box::new(modulators),
                    });
                    return true;
                }
                false
            }
            MidiLearnTarget::ClapParam {
                track_id,
                slot,
                param_id,
                ..
            } => {
                let role = if *slot == 0 {
                    daw_engine::clap_host::ClapPluginRole::Instrument
                } else {
                    daw_engine::clap_host::ClapPluginRole::Effect(slot - 1)
                };
                // Resolve bounds from the automation lane when one exists;
                // otherwise read them (and the param name) straight off the
                // mounted plug-in, so a learn created from the editor window
                // works before any lane is shown. Covers the master bus too.
                let info = if *track_id == daw_core::MASTER_BUS_ID {
                    self.project
                        .master_param_automation
                        .iter()
                        .find(|lane| lane.slot == *slot && lane.param_id == *param_id)
                        .map(|lane| (lane.min, lane.max, lane.stepped, lane.name.clone()))
                } else {
                    self.project
                        .track(*track_id)
                        .and_then(|track| {
                            track
                                .param_automation
                                .iter()
                                .find(|lane| lane.slot == *slot && lane.param_id == *param_id)
                        })
                        .map(|lane| (lane.min, lane.max, lane.stepped, lane.name.clone()))
                }
                .or_else(|| {
                    let rec = self.clap.mounted.get(&(*track_id, role))?;
                    let loaded = self.clap.instances.get_mut(&rec.instance_id)?;
                    loaded
                        .list_params()
                        .into_iter()
                        .find(|p| p.id == *param_id)
                        .map(|p| (p.min_value, p.max_value, p.is_stepped, p.name))
                });
                let Some((min, max, stepped, name)) = info else {
                    return false;
                };
                let mut param_value = min + f64::from(value) * (max - min);
                if stepped {
                    param_value = param_value.round();
                }
                let kind = crate::auto_write::AutoLaneKind::Param {
                    slot: *slot,
                    param_id: *param_id,
                    min,
                    max,
                    stepped,
                    name,
                };
                // First CC of a hardware Touch gesture: remember where the
                // parameter sat *before* this message moves it, so release
                // returns there instead of holding the last value (Latch).
                // Read once per gesture only (`list_params` crosses into the
                // plug-in), never on later CCs of the same session.
                let starting = self.effective_auto_mode(*track_id)
                    == crate::timeline::AutoWriteMode::Touch
                    && self.project.transport.playing
                    && !self.auto_write.writing_lane(*track_id, &kind);
                if starting {
                    let current = self
                        .clap
                        .mounted
                        .get(&(*track_id, role))
                        .and_then(|rec| self.clap.instances.get_mut(&rec.instance_id))
                        .and_then(|loaded| {
                            loaded.list_params().into_iter().find(|p| p.id == *param_id)
                        })
                        .map(|p| p.value);
                    if let Some(current) = current {
                        let norm = if max > min {
                            ((current - min) / (max - min)).clamp(0.0, 1.0) as f32
                        } else {
                            0.0
                        };
                        self.auto_write
                            .pending_origins
                            .push((*track_id, kind.clone(), norm));
                    }
                }
                if let Some(channels) = &mut self.audio.engine {
                    channels.clap_cmd_tx.send(ClapTrackCommand::SetParam {
                        track_id: *track_id,
                        role,
                        param_id: *param_id,
                        value: param_value,
                    });
                }
                self.note_auto_write_from_controller(*track_id, kind, value, ui_time);
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn learned_cc_drives_track_volume_and_undo_removes_the_mapping() {
        let mut app = DawApp::new();
        app.midi_learn.mode = true;
        let track = app.project.tracks[0].id;
        app.arm_midi_learn(MidiLearnTarget::TrackVolume { track_id: track }, 0.0);
        let event = TaggedMidiEvent {
            port_index: 0,
            channel: 0,
            event: daw_core::LiveMidiEvent::ControlChange { cc: 7, value: 127 },
        };
        assert!(app.handle_midi_learn(&event, 0.0));
        assert_eq!(app.project.midi_mappings.len(), 1);
        app.apply_midi_mappings(&event, 0.1);
        assert!((app.project.track(track).unwrap().volume - 1.5).abs() < 1e-4);

        let undone = app.undo.history.undo(&app.project).unwrap();
        assert_eq!(undone.midi_mappings.len(), 1, "volume edit undone first");
        assert!((undone.track(track).unwrap().volume - 0.8).abs() < 1e-4);
        let undone = app.undo.history.undo(&undone).unwrap();
        assert!(undone.midi_mappings.is_empty(), "mapping removed too");
    }

    #[test]
    fn cue_send_midi_fader_sweep_preserves_headphone_audio() {
        let mut app = DawApp::new();
        let source = app.project.tracks[0].id;
        let cue = app.project.add_return_track("Headphones").unwrap();
        app.project.track_mut(source).unwrap().volume = 0.0;
        let dir = tempfile::tempdir().unwrap();
        let media = dir.path().join("source.wav");
        let tone: Vec<f32> = (0..8_000)
            .map(|n| 0.2 * (n as f32 * std::f32::consts::TAU * 220.0 / 8_000.0).sin())
            .collect();
        daw_engine::audio_input::write_recording_wav(&media, 8_000, &tone).unwrap();
        app.project
            .add_audio_clip(source, "Tone", media.to_string_lossy(), 0, 960)
            .unwrap();
        assert!(app.project.set_send_level(source, cue, 1.0));
        assert!(app.project.set_send_pre_fader(source, cue, true));
        let render = |project: &daw_core::Project, name: &str| {
            let path = dir.path().join(name);
            let summary = daw_engine::export_tracks_to_wav(
                project,
                &path,
                daw_engine::ExportConfig {
                    sample_rate: 8000,
                    format: daw_engine::WavFormat::Float32,
                    tail_secs: 0.0,
                    ..Default::default()
                },
                Default::default(),
                &[cue],
            )
            .unwrap();
            let samples: Vec<_> = hound::WavReader::open(path)
                .unwrap()
                .samples::<f32>()
                .map(|x| x.unwrap().to_bits())
                .collect();
            (summary.peak_amplitude, samples)
        };
        let (before_peak, before) = render(&app.project, "before.wav");
        assert!(before_peak > 0.005);

        app.midi_learn.mode = true;
        app.arm_midi_learn(
            MidiLearnTarget::TrackSend {
                track_id: source,
                return_id: cue,
            },
            0.,
        );
        let cc = |value| TaggedMidiEvent {
            port_index: 0,
            channel: 0,
            event: daw_core::LiveMidiEvent::ControlChange { cc: 20, value },
        };
        assert!(app.handle_midi_learn(&cc(127), 0.));
        assert!(app.apply_midi_mappings(&cc(0), 0.1));
        assert!(app.apply_midi_mappings(&cc(127), 0.2));
        let (after_peak, after) = render(&app.project, "after.wav");
        assert_eq!(
            after_peak, before_peak,
            "the headphone mix changed after the round trip"
        );
        assert!(before == after, "all headphone samples must match");
    }

    #[test]
    fn learned_buttons_trigger_once_per_press_while_pan_keeps_moving() {
        let mut app = DawApp::new();
        let id = app.project.tracks[0].id;
        for target in [
            MidiLearnTarget::TrackMute { track_id: id },
            MidiLearnTarget::TrackSolo { track_id: id },
            MidiLearnTarget::TrackPan { track_id: id },
        ] {
            app.project.midi_mappings.push(MidiMapping {
                source: MidiControlSource {
                    channel: 0,
                    kind: MidiLearnSourceKind::Cc(20),
                },
                target,
                min: 0.,
                max: 1.,
                invert: false,
            });
        }
        let cc = |port_index, value| TaggedMidiEvent {
            port_index,
            channel: 0,
            event: daw_core::LiveMidiEvent::ControlChange { cc: 20, value },
        };
        for (value, on) in [
            (63, false),
            (64, true),
            (65, true),
            (90, true),
            (127, true),
            (0, true),
            (64, false),
        ] {
            assert!(app.apply_midi_mappings(&cc(0, value), 0.1));
            let track = app.project.track(id).unwrap();
            assert_eq!((track.muted, track.solo), (on, on));
            assert!((track.pan - (f32::from(value) / 127. * 2. - 1.)).abs() < 1e-5);
        }
        assert!(app.apply_midi_mappings(&cc(1, 127), 0.1));
        assert!(app.project.track(id).unwrap().muted);
    }

    #[test]
    fn cc_sweep_is_one_undo_step() {
        let mut app = DawApp::new();
        app.midi_learn.mode = true;
        let track = app.project.tracks[0].id;
        let original = app.project.track(track).unwrap().volume;
        app.arm_midi_learn(MidiLearnTarget::TrackVolume { track_id: track }, 0.0);
        let learn = TaggedMidiEvent {
            port_index: 0,
            channel: 0,
            event: daw_core::LiveMidiEvent::ControlChange { cc: 7, value: 0 },
        };
        assert!(app.handle_midi_learn(&learn, 0.0));
        let steps_after_learn = app.undo.history.undo_len();
        for (index, value) in [0_u8, 32, 64, 96, 127].into_iter().enumerate() {
            app.apply_midi_mappings(
                &TaggedMidiEvent {
                    port_index: 0,
                    channel: 0,
                    event: daw_core::LiveMidiEvent::ControlChange { cc: 7, value },
                },
                0.1 + index as f64 * 0.05,
            );
        }
        app.flush_midi_learn_gesture();
        assert_eq!(
            app.undo.history.undo_len(),
            steps_after_learn + 1,
            "one sweep, one undo step"
        );
        let undone = app.undo.history.undo(&app.project).unwrap();
        assert!(
            (undone.track(track).unwrap().volume - original).abs() < 1e-4,
            "undo returns to the pre-sweep volume"
        );
    }

    /// Mounts the built-in EQ as insert 1 of `track` (UI-side instance only,
    /// as the device chain would) and maps CC 20 to its parameter `param_id`.
    fn app_with_learned_eq_param(param_id: u32) -> (DawApp, u64, f64) {
        use daw_engine::clap_host::{ClapPluginRole, LoadedClapPlugin};
        let mut app = DawApp::new();
        let track = app.project.tracks[0].id;
        let cfg = daw_core::ClapPluginConfig {
            bundle_path: daw_engine::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
            plugin_id: "org.overdaw.eq".to_owned(),
            plugin_name: "OverDAW EQ".to_owned(),
            ..Default::default()
        };
        app.project.track_mut(track).unwrap().clap_effects = vec![cfg.clone()];
        app.project.normalize_plugin_refs();
        let (mut loaded, node) = LoadedClapPlugin::load_from_path(
            std::path::Path::new(daw_engine::clap_host::BUILTIN_BUNDLE_PATH),
            "org.overdaw.eq",
            "OverDAW EQ",
            ClapPluginRole::Effect(0),
            48_000,
            256,
            None,
        )
        .unwrap();
        loaded.deactivate_node(node);
        let info = loaded
            .list_params()
            .into_iter()
            .find(|p| p.id == param_id)
            .unwrap();
        let origin = (info.value - info.min_value) / (info.max_value - info.min_value);
        let instance_id = loaded.instance_id();
        app.clap.instances.insert(instance_id, loaded);
        app.clap.mounted.insert(
            (track, ClapPluginRole::Effect(0)),
            crate::MountedClapRecord {
                instance_id,
                config: cfg,
                initial_state: None,
            },
        );
        app.project.midi_mappings.push(MidiMapping {
            source: daw_core::MidiControlSource {
                channel: 0,
                kind: daw_core::MidiLearnSourceKind::Cc(20),
            },
            target: MidiLearnTarget::ClapParam {
                track_id: track,
                slot: 1,
                param_id,
                plugin_uid: 0,
            },
            min: 0.0,
            max: 1.0,
            invert: false,
        });
        app.project.normalize_plugin_refs();
        app.timeline.auto_write_mode = crate::timeline::AutoWriteMode::Touch;
        app.project.transport.playing = true;
        (app, track, origin)
    }

    fn cc(app: &mut DawApp, value: u8, tick: u64, time: f64) {
        app.transport.playhead_tick = tick;
        app.apply_midi_mappings(
            &TaggedMidiEvent {
                port_index: 0,
                channel: 0,
                event: daw_core::LiveMidiEvent::ControlChange { cc: 20, value },
            },
            time,
        );
        // The frame's auto-write heartbeat (mouse up; controller decides).
        app.poll_auto_write(time, false);
    }

    #[test]
    fn controller_touch_returns_to_the_static_value_when_the_sweep_ends() {
        let param_id = 1; // first band's gain-type parameter on the EQ
        let (mut app, track, origin) = app_with_learned_eq_param(param_id);
        for (step, value) in [10_u8, 60, 120, 127].into_iter().enumerate() {
            cc(
                &mut app,
                value,
                960 + step as u64 * 240,
                0.1 + step as f64 * 0.05,
            );
            assert!(app.auto_write.writing(), "one session for the whole sweep");
        }
        // Controller idle past the gesture window: Touch releases.
        app.poll_midi_learn_gesture(1.0);
        app.poll_auto_write(1.0, false);
        assert!(!app.auto_write.writing());
        let lane = &app.project.track(track).unwrap().param_automation[0].lane;
        let before = daw_core::automation_value(&lane.points, 0).unwrap();
        let during = daw_core::automation_value(&lane.points, 960 + 3 * 240).unwrap();
        let after = daw_core::automation_value(&lane.points, 20_000).unwrap();
        assert!(
            (f64::from(before) - origin).abs() < 1e-3,
            "{before} vs {origin}"
        );
        assert!((during - 1.0).abs() < 1e-3);
        assert!(
            (f64::from(after) - origin).abs() < 1e-3,
            "returns to the pre-sweep value, not Latch: {after}"
        );
    }

    #[test]
    fn controller_touch_over_an_existing_lane_returns_to_the_lane() {
        let param_id = 1;
        let (mut app, track, _) = app_with_learned_eq_param(param_id);
        // An existing lane holding 0.25 everywhere.
        cc(&mut app, 32, 0, 0.0);
        app.poll_midi_learn_gesture(1.0);
        app.poll_auto_write(1.0, false);
        let steps = app.undo.history.undo_len();
        {
            let lane = &mut app.project.track_mut(track).unwrap().param_automation[0].lane;
            lane.points.clear();
            lane.insert_point(0, 0.25);
        }
        for (step, value) in [100_u8, 127].into_iter().enumerate() {
            cc(
                &mut app,
                value,
                4_000 + step as u64 * 240,
                2.0 + step as f64 * 0.05,
            );
        }
        app.poll_midi_learn_gesture(3.0);
        app.poll_auto_write(3.0, false);
        let lane = &app.project.track(track).unwrap().param_automation[0].lane;
        assert_eq!(daw_core::automation_value(&lane.points, 30_000), Some(0.25));
        assert!(app.undo.history.undo_len() > steps);
    }
}
