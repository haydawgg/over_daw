//! MIDI Learn: bind hardware CCs/notes to mixer, transport, macro and CLAP
//! parameters, then apply incoming values to the project and engine.

use std::sync::atomic::{AtomicU32, Ordering};

use daw_core::{
    MAX_MIDI_MAPPINGS, MidiControlAction, MidiControlEntry, MidiControlFeedback, MidiControlResult,
    MidiControlScope, MidiControlSource, MidiControlStep, MidiControlTable, MidiControlTarget,
    MidiLearnSourceKind, MidiLearnTarget, MidiMapping, ParamBounds, TaggedMidiEvent,
};
use daw_engine::clap_host::ClapPluginRole;
use daw_engine::clap_host::ClapTrackCommand;

use crate::DawApp;

/// Tables are numbered across the whole run so a report from an old table
/// is never mistaken for one from the current table, even after a project
/// replacement resets the learn state.
fn next_table_generation() -> u32 {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

const fn slot_role(slot: u8) -> ClapPluginRole {
    if slot == 0 {
        ClapPluginRole::Instrument
    } else {
        ClapPluginRole::Effect(slot - 1)
    }
}

const LEARN_FULL: &str = "Not learned: this song already has 256 MIDI mappings. \
     Remove one in Audio & MIDI Settings first";
const _: () = assert!(MAX_MIDI_MAPPINGS == 256, "LEARN_FULL names the limit");

/// What a compiled mapping took from the project besides the mapping.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum TargetSignature {
    Send(bool),
    Param(Option<(u64, u64, bool)>, Option<u64>),
}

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
        crate::theme::alpha(crate::theme::role::accent(), 28)
    };
    let stroke_color = if armed {
        crate::theme::role::LEARN_LINE
    } else if mapped_badge.is_some() {
        crate::theme::role::PLAYHEAD
    } else {
        crate::theme::role::accent().gamma_multiply(0.75)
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
            egui::FontId::monospace(10.5),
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
            .corner_radius(crate::theme::radius::MD)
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

    /// Compiles the project's mappings into the table the audio engine
    /// applies, and sends it. The engine then moves mixer and plug-in
    /// controls on the next audio callback, whatever this thread is doing;
    /// mapped CCs also stop reaching instruments.
    pub(crate) fn sync_midi_mappings(&mut self) {
        let generation = next_table_generation();
        let mut table = MidiControlTable::new(generation);
        table.document_generation = self.doc.generation;
        self.midi_learn.param_names.clear();
        for mapping in self.project.midi_mappings.clone() {
            let target = self.compile_midi_target(&mapping.target);
            table.push(MidiControlEntry {
                source: mapping.source,
                target,
                min: mapping.min,
                max: mapping.max,
                invert: mapping.invert,
                baseline: f32::NAN,
            });
        }
        self.midi_learn.local.install(&table);
        self.midi_learn.synced = Some(self.project.midi_mappings.clone());
        self.midi_learn.synced_signature = self.midi_target_signature();
        self.send_command(daw_core::Command::SetMidiControlTable(table));
    }

    /// What the engine needs to apply `target` on its own: whether a send
    /// can be raised directly, and a plug-in parameter's range.
    fn compile_midi_target(&mut self, target: &MidiLearnTarget) -> MidiControlTarget {
        match *target {
            MidiLearnTarget::TransportPlay => MidiControlTarget::TransportPlay,
            MidiLearnTarget::TransportStop => MidiControlTarget::TransportStop,
            MidiLearnTarget::TransportRecord => MidiControlTarget::TransportRecord,
            MidiLearnTarget::MasterVolume => MidiControlTarget::MasterVolume,
            MidiLearnTarget::TrackVolume { track_id } => {
                MidiControlTarget::TrackVolume { track_id }
            }
            MidiLearnTarget::TrackPan { track_id } => MidiControlTarget::TrackPan { track_id },
            MidiLearnTarget::TrackMute { track_id } => MidiControlTarget::TrackMute { track_id },
            MidiLearnTarget::TrackSolo { track_id } => MidiControlTarget::TrackSolo { track_id },
            MidiLearnTarget::TrackSend {
                track_id,
                return_id,
            } => MidiControlTarget::TrackSend {
                track_id,
                return_id,
                ready: self.send_ready(track_id, return_id),
            },
            MidiLearnTarget::TrackMacro {
                track_id,
                mod_index,
            } => MidiControlTarget::TrackMacro {
                track_id,
                mod_index,
            },
            MidiLearnTarget::ClapParam {
                track_id,
                slot,
                param_id,
                ..
            } => {
                let info = self.clap_param_info(track_id, slot, param_id);
                let bounds = info.map(|(min, max, stepped, name)| {
                    self.midi_learn
                        .param_names
                        .insert((track_id, slot, param_id), name);
                    ParamBounds { min, max, stepped }
                });
                MidiControlTarget::ClapParam {
                    track_id,
                    slot,
                    param_id,
                    bounds,
                }
            }
        }
    }

    /// A send the engine may set directly: it exists, so raising it cannot
    /// close a routing loop. Creating one goes through the project's checks.
    fn send_ready(&self, track_id: u64, return_id: u64) -> bool {
        // A silent pre-fader send can remain in the project after the
        // destination has been routed back to its source. Raising it creates
        // a new audible edge: defer to the project's routing check first.
        self.project.track(track_id).is_some_and(|track| {
            track
                .sends
                .iter()
                .any(|send| send.return_id == return_id && send.level > 0.0)
        })
    }

    /// Range and name of a plug-in parameter: from its automation lane when
    /// one exists, otherwise straight off the mounted plug-in, so a learn
    /// created from the editor window works before any lane is shown.
    fn clap_param_info(
        &mut self,
        track_id: u64,
        slot: u8,
        param_id: u32,
    ) -> Option<(f64, f64, bool, String)> {
        let lane = if track_id == daw_core::MASTER_BUS_ID {
            self.project
                .master_param_automation
                .iter()
                .find(|lane| lane.slot == slot && lane.param_id == param_id)
        } else {
            self.project.track(track_id).and_then(|track| {
                track
                    .param_automation
                    .iter()
                    .find(|lane| lane.slot == slot && lane.param_id == param_id)
            })
        };
        if let Some(lane) = lane {
            return Some((lane.min, lane.max, lane.stepped, lane.name.clone()));
        }
        let rec = self.clap.mounted.get(&(track_id, slot_role(slot)))?;
        let loaded = self.clap.instances.get_mut(&rec.instance_id)?;
        loaded
            .list_params()
            .into_iter()
            .find(|p| p.id == param_id)
            .map(|p| (p.min_value, p.max_value, p.is_stepped, p.name))
    }

    /// The parts of the project a compiled table depends on besides the
    /// mappings themselves. A change means the engine's copy is stale.
    fn midi_target_signature(&self) -> Vec<TargetSignature> {
        let mut signature = Vec::new();
        if let Some(mappings) = &self.midi_learn.synced {
            for mapping in mappings {
                match mapping.target {
                    MidiLearnTarget::TrackSend {
                        track_id,
                        return_id,
                    } => {
                        signature.push(TargetSignature::Send(self.send_ready(track_id, return_id)))
                    }
                    MidiLearnTarget::ClapParam {
                        track_id,
                        slot,
                        param_id,
                        ..
                    } => {
                        let lanes = if track_id == daw_core::MASTER_BUS_ID {
                            Some(&self.project.master_param_automation)
                        } else {
                            self.project.track(track_id).map(|t| &t.param_automation)
                        };
                        let lane = lanes
                            .and_then(|lanes| {
                                lanes
                                    .iter()
                                    .find(|l| l.slot == slot && l.param_id == param_id)
                            })
                            .map(|l| (l.min.to_bits(), l.max.to_bits(), l.stepped));
                        let instance = self
                            .clap
                            .mounted
                            .get(&(track_id, slot_role(slot)))
                            .map(|rec| rec.instance_id);
                        signature.push(TargetSignature::Param(lane, instance));
                    }
                    _ => {}
                }
            }
        }
        signature
    }

    /// Per frame: keeps the engine's learn state and mapping table current
    /// with the project, whatever changed it (an edit, undo, a load, a
    /// plug-in appearing).
    pub(crate) fn sync_midi_control(&mut self) {
        self.sync_midi_learn_armed();
        let stale = self.midi_learn.synced.as_ref() != Some(&self.project.midi_mappings)
            || self.midi_target_signature() != self.midi_learn.synced_signature;
        if stale {
            self.sync_midi_mappings();
        }
    }

    /// Arms learning in the engine and the UI's copy together, so the event
    /// that creates a mapping reaches neither instruments nor old mappings.
    fn sync_midi_learn_armed(&mut self) {
        let armed = self.midi_learn.mode && self.midi_learn.target.is_some();
        if self.midi_learn.armed_sent != Some(armed) {
            self.midi_learn.armed_sent = Some(armed);
            self.midi_learn.local.set_learn_armed(armed);
            self.send_command(daw_core::Command::SetMidiLearnArmed(armed));
        }
    }

    /// Arms `target`; the next incoming CC or note creates a mapping.
    /// In Learn mode a plug-in parameter widget selects a target, never edits a value.
    /// Consume the whole press/drag/release, not just the final click.
    pub(crate) fn learn_plugin_control(
        &mut self,
        ui: &egui::Ui,
        response: &egui::Response,
        track_id: u64,
        slot: u8,
        param_id: u32,
    ) -> bool {
        if !self.midi_learn.mode || !response.enabled() {
            return false;
        }
        let target = MidiLearnTarget::ClapParam {
            track_id,
            slot,
            param_id,
            plugin_uid: 0,
        };
        paint_learn_overlay(
            ui,
            response.rect,
            self.midi_learn.target.as_ref() == Some(&target),
            mapping_badge_for(&self.project, &target).as_deref(),
        );
        if response.clicked() {
            self.arm_midi_learn(target, ui.input(|i| i.time));
        }
        true
    }

    pub(crate) fn arm_midi_learn(&mut self, target: MidiLearnTarget, ui_time: f64) {
        self.midi_learn.target = Some(target);
        self.sync_midi_learn_armed();
        self.set_status(
            "MIDI Learn: move a hardware knob or play a note",
            false,
            ui_time,
        );
    }

    /// Handles one hardware event from the time-ordered input batch: learns
    /// a mapping, or applies the mappings this thread owns. With an audio
    /// engine running that is only transport (it must stay in order with
    /// recorded notes); the engine applies the rest itself, and
    /// [`Self::drain_midi_control_feedback`] catches the project up. Without
    /// an engine every mapping is applied here. Returns true when a learned
    /// controller owns the event instead of the musical input.
    pub(crate) fn handle_hardware_midi_control(
        &mut self,
        event: &TaggedMidiEvent,
        ui_time: f64,
    ) -> bool {
        self.poll_midi_learn_gesture(ui_time);
        self.sync_midi_control();
        let learning = self.midi_learn.local.learn_armed();
        match self
            .midi_learn
            .local
            .begin(event.port_index, event.channel, event.event, learning)
        {
            MidiControlStep::Ignored => false,
            MidiControlStep::Held => true,
            MidiControlStep::Learned(source) => {
                self.learn_midi_mapping(source, ui_time);
                matches!(source.kind, MidiLearnSourceKind::Cc(_))
            }
            MidiControlStep::Input(input) => {
                let scope = if self.audio.engine.is_some() {
                    MidiControlScope::Transport
                } else {
                    MidiControlScope::All
                };
                let actions: Vec<MidiControlAction> = (0..self.midi_learn.local.len())
                    .filter_map(|index| self.midi_learn.local.action(index, &input, scope))
                    .collect();
                self.apply_midi_actions(&actions, ui_time);
                input.consumed
            }
        }
    }

    /// Creates the mapping for the target waiting in learn mode.
    fn learn_midi_mapping(&mut self, source: MidiControlSource, ui_time: f64) {
        let Some(target) = self.midi_learn.target.take() else {
            return;
        };
        let replaces = self
            .project
            .midi_mappings
            .iter()
            .any(|mapping| mapping.source == source);
        if !replaces && self.project.midi_mappings.len() >= MAX_MIDI_MAPPINGS {
            self.sync_midi_learn_armed();
            self.set_status(LEARN_FULL, true, ui_time);
            return;
        }
        self.withdraw_error(LEARN_FULL);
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
        self.commit_edit(&before, crate::edit::Sync::NONE);
        self.sync_midi_mappings();
        self.sync_midi_learn_armed();
        self.set_status("MIDI mapping learned", false, ui_time);
    }

    /// Applies controller actions on this thread, one undo step per sweep.
    fn apply_midi_actions(&mut self, actions: &[MidiControlAction], ui_time: f64) {
        if actions.is_empty() {
            return;
        }
        // One undo step per knob sweep, not per CC message: opening the
        // param gesture records the pre-sweep snapshot through the edit
        // funnel; later CCs fold into it until flushed (idle timeout, or
        // explicitly before Undo/Redo/Save/Export/replace). Transport-only
        // mappings mutate no project state and open no gesture.
        let mutates_project = actions.iter().any(|action| !action.target.is_transport());
        if mutates_project {
            self.open_midi_learn_gesture();
        }
        let mut changed = false;
        for action in actions {
            changed |= self.apply_midi_target(&action.target, action.value, action.rising, ui_time);
        }
        if changed && mutates_project {
            self.midi_learn.gesture_last = Some(ui_time);
        }
    }

    fn open_midi_learn_gesture(&mut self) {
        if !self
            .edits
            .param_gesture_active(crate::edit::ParamGestureKey::MidiLearn.key())
        {
            self.begin_param_gesture(crate::edit::ParamGestureKey::MidiLearn);
        }
    }

    /// Catches the project up with what the engine already applied: values,
    /// undo and automation recording. Controls the engine handed back (a
    /// plug-in whose range was unknown, a send that does not exist yet) are
    /// applied here instead, while the table that handed them back is current.
    pub(crate) fn drain_midi_control_feedback(&mut self, ui_time: f64) {
        let mut reports = Vec::new();
        if let Some(engine) = &mut self.audio.engine {
            while let Ok(report) = engine.midi_control_rx.pop() {
                reports.push(report);
            }
        }
        let mut rejected = 0_u64;
        for report in reports {
            if let MidiControlFeedback::Rejected {
                document_generation,
                count,
            } = report
            {
                if document_generation == self.doc.generation {
                    rejected = rejected.saturating_add(count);
                }
                continue;
            }
            // Learning happens in the UI's copy, from the same events.
            let MidiControlFeedback::Applied {
                generation,
                document_generation,
                target,
                value,
                rising,
                result,
            } = report
            else {
                continue;
            };
            // A report already applied to the engine still belongs to the old song.
            if document_generation != self.doc.generation {
                continue;
            }
            match result {
                Some(result) => self.mirror_midi_result(&target, value, result, ui_time),
                None if generation == self.midi_learn.local.generation() => {
                    self.apply_midi_actions(
                        &[MidiControlAction {
                            index: 0,
                            target,
                            value,
                            rising,
                        }],
                        ui_time,
                    );
                }
                // A newer table may route this control differently; the
                // next value from the hardware lands correctly.
                None => {}
            }
        }
        if rejected != 0 {
            let noun = if rejected == 1 { "change" } else { "changes" };
            self.set_status(
                format!("MIDI Learn skipped {rejected} control {noun} while the app was busy. Move the affected controls again."),
                true, ui_time,
            );
        }
    }

    /// Records a value the engine already set, without sending it back.
    fn mirror_midi_result(
        &mut self,
        target: &MidiControlTarget,
        value: f32,
        result: MidiControlResult,
        ui_time: f64,
    ) {
        self.open_midi_learn_gesture();
        let changed = match (*target, result) {
            (MidiControlTarget::MasterVolume, MidiControlResult::Value(volume)) => {
                self.project.master_volume = volume;
                self.note_auto_write_from_controller(
                    daw_core::MASTER_BUS_ID,
                    crate::auto_write::AutoLaneKind::Volume,
                    volume,
                    ui_time,
                );
                true
            }
            (MidiControlTarget::TrackVolume { track_id }, MidiControlResult::Value(volume)) => {
                let Some(track) = self.project.track_mut(track_id) else {
                    return;
                };
                track.volume = volume;
                self.note_auto_write_from_controller(
                    track_id,
                    crate::auto_write::AutoLaneKind::Volume,
                    volume,
                    ui_time,
                );
                true
            }
            (MidiControlTarget::TrackPan { track_id }, MidiControlResult::Value(pan)) => {
                let Some(track) = self.project.track_mut(track_id) else {
                    return;
                };
                track.pan = pan;
                self.note_auto_write_from_controller(
                    track_id,
                    crate::auto_write::AutoLaneKind::Pan,
                    pan,
                    ui_time,
                );
                true
            }
            (MidiControlTarget::TrackMute { track_id }, MidiControlResult::Switch(muted)) => self
                .project
                .track_mut(track_id)
                .map(|track| track.muted = muted)
                .is_some(),
            (MidiControlTarget::TrackSolo { track_id }, MidiControlResult::Switch(solo)) => self
                .project
                .track_mut(track_id)
                .map(|track| track.solo = solo)
                .is_some(),
            (
                MidiControlTarget::TrackSend {
                    track_id,
                    return_id,
                    ..
                },
                MidiControlResult::Value(level),
            ) => {
                if !self.project.set_send_level(track_id, return_id, level) {
                    return;
                }
                self.note_auto_write_from_controller(
                    track_id,
                    crate::auto_write::AutoLaneKind::Send { return_id },
                    level,
                    ui_time,
                );
                true
            }
            (
                MidiControlTarget::TrackMacro {
                    track_id,
                    mod_index,
                },
                MidiControlResult::Value(macro_value),
            ) => self
                .project
                .track_mut(track_id)
                .and_then(|track| track.modulators.get_mut(usize::from(mod_index)))
                .map(|modulator| {
                    if let daw_core::ModSource::Macro { value } = &mut modulator.source {
                        *value = macro_value;
                    }
                })
                .is_some(),
            (
                MidiControlTarget::ClapParam {
                    track_id,
                    slot,
                    param_id,
                    bounds: Some(bounds),
                },
                MidiControlResult::Param { previous },
            ) => {
                let name = self
                    .midi_learn
                    .param_names
                    .get(&(track_id, slot, param_id))
                    .cloned()
                    .unwrap_or_default();
                let kind = crate::auto_write::AutoLaneKind::Param {
                    slot,
                    param_id,
                    min: bounds.min,
                    max: bounds.max,
                    stepped: bounds.stepped,
                    name,
                };
                if self.controller_touch_starts(track_id, &kind) {
                    // Where the parameter sat before this sweep, so Touch
                    // returns there on release instead of latching.
                    let origin = if previous.is_finite() {
                        Some(previous)
                    } else {
                        self.clap_param_current(track_id, slot, param_id)
                            .map(|current| bounds.normalize(current))
                    };
                    if let Some(origin) = origin {
                        self.auto_write
                            .pending_origins
                            .push((track_id, kind.clone(), origin));
                    }
                }
                self.note_auto_write_from_controller(track_id, kind, value, ui_time);
                true
            }
            _ => false,
        };
        if changed {
            self.midi_learn.gesture_last = Some(ui_time);
        }
    }

    /// Whether a controller value starts a Touch automation pass on `kind`.
    fn controller_touch_starts(
        &self,
        track_id: u64,
        kind: &crate::auto_write::AutoLaneKind,
    ) -> bool {
        self.effective_auto_mode(track_id) == crate::timeline::AutoWriteMode::Touch
            && self.project.transport.playing
            && !self.auto_write.writing_lane(track_id, kind)
    }

    /// The mounted plug-in's current plain value of `param_id`.
    fn clap_param_current(&mut self, track_id: u64, slot: u8, param_id: u32) -> Option<f64> {
        let rec = self.clap.mounted.get(&(track_id, slot_role(slot)))?;
        let loaded = self.clap.instances.get_mut(&rec.instance_id)?;
        loaded
            .list_params()
            .into_iter()
            .find(|p| p.id == param_id)
            .map(|p| p.value)
    }

    /// Closes an open MIDI Learn CC gesture, keeping its single undo step.
    /// Called before Undo/Redo, Save, Export, and project replacement so a
    /// sweep in flight can never be recorded against the wrong project.
    pub(crate) fn flush_midi_learn_gesture(&mut self) {
        if self
            .edits
            .param_gesture_active(crate::edit::ParamGestureKey::MidiLearn.key())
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
        target: &MidiControlTarget,
        value: f32,
        rising: bool,
        ui_time: f64,
    ) -> bool {
        let value = value.clamp(0.0, 1.0);
        match target {
            MidiControlTarget::TransportPlay => {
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
            MidiControlTarget::TransportStop => {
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
            MidiControlTarget::TransportRecord => {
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
            MidiControlTarget::MasterVolume => {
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
            MidiControlTarget::TrackVolume { track_id } => {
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
            MidiControlTarget::TrackPan { track_id } => {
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
            MidiControlTarget::TrackMute { track_id } => {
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
            MidiControlTarget::TrackSolo { track_id } => {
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
            MidiControlTarget::TrackSend {
                track_id,
                return_id,
                ..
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
            MidiControlTarget::TrackMacro {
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
            MidiControlTarget::ClapParam {
                track_id,
                slot,
                param_id,
                ..
            } => {
                let Some((min, max, stepped, name)) =
                    self.clap_param_info(*track_id, *slot, *param_id)
                else {
                    return false;
                };
                let bounds = ParamBounds { min, max, stepped };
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
                if self.controller_touch_starts(*track_id, &kind)
                    && let Some(current) = self.clap_param_current(*track_id, *slot, *param_id)
                {
                    self.auto_write.pending_origins.push((
                        *track_id,
                        kind.clone(),
                        bounds.normalize(current),
                    ));
                }
                if let Some(channels) = &mut self.audio.engine {
                    channels.clap_cmd_tx.send(ClapTrackCommand::SetParam {
                        track_id: *track_id,
                        role: slot_role(*slot),
                        param_id: *param_id,
                        value: bounds.plain(value),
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
        assert!(app.handle_hardware_midi_control(&event, 0.0));
        assert_eq!(app.project.midi_mappings.len(), 1);
        app.handle_hardware_midi_control(&event, 0.1);
        assert!((app.project.track(track).unwrap().volume - 1.5).abs() < 1e-4);

        let undone = app.edits.undo_project(&app.project).unwrap();
        assert_eq!(undone.midi_mappings.len(), 1, "volume edit undone first");
        assert!((undone.track(track).unwrap().volume - 0.8).abs() < 1e-4);
        let undone = app.edits.undo_project(&undone).unwrap();
        assert!(undone.midi_mappings.is_empty(), "mapping removed too");
    }

    #[test]
    fn a_full_mapping_table_says_so_instead_of_dropping_the_new_mapping() {
        let mut app = DawApp::new();
        app.midi_learn.mode = true;
        let track_id = app.project.tracks[0].id;
        let target = MidiLearnTarget::TrackPan { track_id };
        app.project.midi_mappings = (0..=127)
            .flat_map(|cc| [(0, cc), (1, cc)])
            .map(|(channel, cc)| MidiMapping {
                source: MidiControlSource {
                    channel,
                    kind: MidiLearnSourceKind::Cc(cc),
                },
                target: target.clone(),
                min: 0.0,
                max: 1.0,
                invert: false,
            })
            .collect();
        assert_eq!(app.project.midi_mappings.len(), MAX_MIDI_MAPPINGS);
        let full = app.project.clone();
        let turn = |app: &mut DawApp, channel, cc| {
            app.arm_midi_learn(MidiLearnTarget::TrackVolume { track_id }, 0.0);
            app.handle_hardware_midi_control(
                &TaggedMidiEvent {
                    port_index: 0,
                    channel,
                    event: daw_core::LiveMidiEvent::ControlChange { cc, value: 1 },
                },
                0.0,
            );
        };
        turn(&mut app, 2, 7);
        assert_eq!(app.project, full);
        assert_eq!(app.toast_state().0.as_deref(), Some(LEARN_FULL));
        assert!(!app.edits.can_undo(), "nothing to undo");
        // A knob that is mapped already can still be pointed elsewhere.
        turn(&mut app, 1, 7);
        assert_eq!(app.project.midi_mappings.len(), MAX_MIDI_MAPPINGS);
        assert_eq!(
            app.toast_state().0.as_deref(),
            Some("MIDI mapping learned"),
            "and the old complaint is gone"
        );
        let last = app.project.midi_mappings.last().unwrap();
        assert_eq!(
            (last.source.channel, last.source.kind),
            (1, MidiLearnSourceKind::Cc(7))
        );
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
        assert!(app.handle_hardware_midi_control(&cc(127), 0.));
        assert!(app.handle_hardware_midi_control(&cc(0), 0.1));
        assert!(app.handle_hardware_midi_control(&cc(127), 0.2));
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
            assert!(app.handle_hardware_midi_control(&cc(0, value), 0.1));
            let track = app.project.track(id).unwrap();
            assert_eq!((track.muted, track.solo), (on, on));
            assert!((track.pan - (f32::from(value) / 127. * 2. - 1.)).abs() < 1e-5);
        }
        assert!(app.handle_hardware_midi_control(&cc(1, 127), 0.1));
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
        assert!(app.handle_hardware_midi_control(&learn, 0.0));
        let steps_after_learn = app.edits.undo_len();
        for (index, value) in [0_u8, 32, 64, 96, 127].into_iter().enumerate() {
            app.handle_hardware_midi_control(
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
            app.edits.undo_len(),
            steps_after_learn + 1,
            "one sweep, one undo step"
        );
        let undone = app.edits.undo_project(&app.project).unwrap();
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
        app.handle_hardware_midi_control(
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
        let steps = app.edits.undo_len();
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
        assert!(app.edits.undo_len() > steps);
    }

    /// A device feeding the engine and the recorder the same events.
    struct Rig {
        engine: daw_engine::AudioEngine,
        midi_in: [rtrb::Producer<TaggedMidiEvent>; daw_core::MAX_MIDI_IN_PORTS],
    }

    impl Rig {
        fn new(app: &mut DawApp) -> Self {
            let (engine, midi_in) = crate::edit::tests::attach_engine_with_midi(app);
            Self { engine, midi_in }
        }

        fn render(&mut self) {
            let mut out = vec![0.0_f32; 256 * 2];
            self.engine.render_interleaved_f32(&mut out, 2);
        }

        /// The audio thread gets the CCs and renders; the UI does nothing.
        fn turn(&mut self, cc: u8, values: &[u8]) -> Vec<(TaggedMidiEvent, u64)> {
            values
                .iter()
                .enumerate()
                .map(|(index, &value)| {
                    let event = TaggedMidiEvent {
                        port_index: 0,
                        channel: 0,
                        event: daw_core::LiveMidiEvent::ControlChange { cc, value },
                    };
                    self.midi_in[0].push(event).unwrap();
                    self.render();
                    (event, index as u64 * 1_000_000)
                })
                .collect()
        }
    }

    fn map_cc(app: &mut DawApp, cc: u8, target: MidiLearnTarget) {
        app.project.midi_mappings.push(MidiMapping {
            source: MidiControlSource {
                channel: 0,
                kind: MidiLearnSourceKind::Cc(cc),
            },
            target,
            min: 0.0,
            max: 1.0,
            invert: false,
        });
    }

    #[test]
    fn the_engine_applies_a_sweep_and_the_busy_ui_catches_up_in_one_undo_step() {
        let mut app = DawApp::new();
        let track = app.project.tracks[0].id;
        let original = app.project.track(track).unwrap().volume;
        let mut rig = Rig::new(&mut app);
        map_cc(
            &mut app,
            7,
            MidiLearnTarget::TrackVolume { track_id: track },
        );
        app.sync_midi_control();
        rig.render();
        let steps = app.edits.undo_len();

        // The whole sweep plays out on the audio thread first.
        let mut batch = rig.turn(7, &[0, 32, 64, 127]);
        // The UI frame finally runs. Its copy of the input leaves the fader
        // alone; the engine already moved it.
        app.process_recording_batch(&mut batch, 1.0);
        assert!((app.project.track(track).unwrap().volume - original).abs() < 1e-6);
        app.drain_midi_control_feedback(1.0);
        assert!((app.project.track(track).unwrap().volume - 1.5).abs() < 1e-5);

        app.flush_midi_learn_gesture();
        assert_eq!(app.edits.undo_len(), steps + 1, "one sweep, one undo step");
        let undone = app.edits.undo_project(&app.project).unwrap();
        assert!((undone.track(track).unwrap().volume - original).abs() < 1e-6);
    }

    #[test]
    fn queued_controller_feedback_cannot_edit_a_replacement_song() {
        let mut app = DawApp::new();
        let mut rig = Rig::new(&mut app);
        map_cc(&mut app, 7, MidiLearnTarget::MasterVolume);
        app.sync_midi_control();
        rig.render();
        let old_generation = app.doc.generation;
        // The hardware turn has already moved the old song's master,
        // but its report has not yet been drained by the UI.
        let _ = rig.turn(7, &[0]);
        app.request_project_action(crate::project_files::ProjectAction::New, 0.0);
        assert_ne!(app.doc.generation, old_generation);
        let new_master = app.project.master_volume;
        assert!(new_master > 0.0);
        app.drain_midi_control_feedback(0.1);
        assert_eq!(app.project.master_volume, new_master);
        assert!(app.midi_learn.gesture_last.is_none());
    }

    #[test]
    fn hard_full_feedback_does_not_reapply_raw_ui_input_or_create_extra_undo() {
        let mut app = DawApp::new();
        let mut rig = Rig::new(&mut app);
        let track = app.project.tracks[0].id;
        map_cc(&mut app, 7, MidiLearnTarget::MasterVolume);
        map_cc(&mut app, 8, MidiLearnTarget::TrackMute { track_id: track });
        app.sync_midi_control();
        rig.render();
        let original = app.project.master_volume;
        let undo = app.edits.undo_len();
        let capacity = app
            .audio
            .engine
            .as_ref()
            .unwrap()
            .midi_control_rx
            .buffer()
            .capacity();
        let event = TaggedMidiEvent {
            port_index: 0,
            channel: 0,
            event: daw_core::LiveMidiEvent::ControlChange { cc: 7, value: 127 },
        };
        let mut n = 0;
        while n < capacity {
            let count = (capacity - n).min(48);
            for _ in 0..count {
                rig.midi_in[0].push(event).unwrap();
            }
            rig.render();
            n += count;
        }
        let mut raw = rig.turn(7, &[0]);
        raw.extend(rig.turn(8, &[127, 0]));
        app.process_recording_batch(&mut raw, 0.1);
        // The UI has its own raw copy; an engine is running, so it does not
        // replay refused mixer moves or create a new Undo entry for them.
        assert_eq!(app.project.master_volume, original);
        assert!(!app.project.track(track).unwrap().muted);
        assert_eq!(app.edits.undo_len(), undo);
        app.drain_midi_control_feedback(0.2);
        assert_eq!(app.project.master_volume, 1.5);
        rig.render();
        app.drain_midi_control_feedback(0.3);
        assert!(
            app.status_messages_for_test()
                .iter()
                .any(|s| s.contains("skipped 2 control change"))
        );
        app.poll_midi_learn_gesture(1.5);
        assert_eq!(app.edits.undo_len(), undo + 1);
        assert!(!app.project.track(track).unwrap().muted);
    }

    #[test]
    fn a_new_mapping_table_in_the_same_song_preserves_an_already_applied_turn() {
        let mut app = DawApp::new();
        let mut rig = Rig::new(&mut app);
        map_cc(&mut app, 7, MidiLearnTarget::MasterVolume);
        app.sync_midi_control();
        rig.render();
        let _ = rig.turn(7, &[0]);
        app.sync_midi_mappings();
        rig.render();
        app.drain_midi_control_feedback(0.1);
        assert_eq!(app.project.master_volume, 0.0);
    }

    #[test]
    fn a_silent_pre_fader_send_cannot_reopen_a_feedback_route_on_the_audio_thread() {
        let mut app = DawApp::new();
        let group = app.project.add_group_track("Bus").unwrap();
        let ret = app.project.add_return_track("Return").unwrap();
        assert!(app.project.set_send_level(group, ret, 0.5));
        assert!(app.project.set_send_pre_fader(group, ret, true));
        assert!(app.project.set_send_level(group, ret, 0.0));
        assert!(app.project.set_output_bus(ret, Some(group)));
        let mut rig = Rig::new(&mut app);
        app.sync_project_to_engine(false, None);
        map_cc(
            &mut app,
            20,
            MidiLearnTarget::TrackSend {
                track_id: group,
                return_id: ret,
            },
        );
        app.sync_midi_control();
        rig.render();
        let _ = rig.turn(20, &[127]);
        let report = app
            .audio
            .engine
            .as_mut()
            .unwrap()
            .midi_control_rx
            .pop()
            .unwrap();
        assert!(
            matches!(report, MidiControlFeedback::Applied { result: None, .. }),
            "an inaudible send that would feed back must be left to the project's route check: {report:?}"
        );
        // The next turn follows the full UI fallback path and still cannot open the loop.
        let mut events = rig.turn(20, &[126]);
        app.process_recording_batch(&mut events, 0.2);
        app.drain_midi_control_feedback(0.2);
        assert_eq!(app.project.track(group).unwrap().send_level(ret), 0.0);
    }

    #[test]
    fn a_send_that_does_not_exist_yet_goes_through_the_ui_then_the_engine() {
        let mut app = DawApp::new();
        let source = app.project.tracks[0].id;
        let cue = app.project.add_return_track("Headphones").unwrap();
        let mut rig = Rig::new(&mut app);
        app.sync_project_to_engine(false, None);
        map_cc(
            &mut app,
            20,
            MidiLearnTarget::TrackSend {
                track_id: source,
                return_id: cue,
            },
        );
        app.sync_midi_control();
        rig.render();
        let level = |app: &DawApp| {
            app.project
                .track(source)
                .unwrap()
                .sends
                .iter()
                .find(|send| send.return_id == cue)
                .map(|send| send.level)
        };
        assert_eq!(level(&app), None);

        // The engine hands the first value back: creating a send needs the
        // project's routing checks.
        let mut batch = rig.turn(20, &[127]);
        app.process_recording_batch(&mut batch, 0.1);
        app.drain_midi_control_feedback(0.1);
        assert_eq!(level(&app), Some(1.0));

        // The next frame sends a table where the send is ready, and the
        // engine takes over.
        app.sync_midi_control();
        assert!(app.midi_learn.local.entries().iter().any(|entry| matches!(
            entry.target,
            MidiControlTarget::TrackSend { ready: true, .. }
        )));
        rig.render();
        let mut batch = rig.turn(20, &[0]);
        app.process_recording_batch(&mut batch, 0.2);
        let mut reports = Vec::new();
        while let Ok(report) = app.audio.engine.as_mut().unwrap().midi_control_rx.pop() {
            reports.push(report);
        }
        assert!(matches!(
            reports.as_slice(),
            [MidiControlFeedback::Applied {
                result: Some(MidiControlResult::Value(v)),
                ..
            }] if *v == 0.0
        ));
    }

    #[test]
    fn learning_with_an_engine_maps_the_knob_and_keeps_its_first_turn() {
        let mut app = DawApp::new();
        let track = app.project.tracks[0].id;
        let mut rig = Rig::new(&mut app);
        app.midi_learn.mode = true;
        app.arm_midi_learn(MidiLearnTarget::TrackPan { track_id: track }, 0.0);
        rig.render();
        let pan = app.project.track(track).unwrap().pan;

        let mut batch = rig.turn(21, &[100]);
        app.process_recording_batch(&mut batch, 0.1);
        app.drain_midi_control_feedback(0.1);
        assert_eq!(app.project.midi_mappings.len(), 1);
        assert!(app.midi_learn.target.is_none());
        assert_eq!(
            app.project.track(track).unwrap().pan,
            pan,
            "the learning turn moves nothing"
        );

        rig.render();
        let mut batch = rig.turn(21, &[127]);
        app.process_recording_batch(&mut batch, 0.2);
        app.drain_midi_control_feedback(0.2);
        assert!((app.project.track(track).unwrap().pan - 1.0).abs() < 1e-5);
    }

    #[test]
    fn engine_driven_plugin_sweep_writes_touch_and_returns_to_where_it_started() {
        let param_id = 1;
        let (mut app, track, _) = app_with_learned_eq_param(param_id);
        app.sync_midi_control();
        let target = app.midi_learn.local.entries()[0].target;
        let MidiControlTarget::ClapParam {
            bounds: Some(_), ..
        } = target
        else {
            panic!("the table carries the parameter's range: {target:?}");
        };
        // What the engine reports: each value, and where the knob found
        // the parameter (0.4 before the sweep).
        let mut previous = 0.4;
        for (step, value) in [0.5_f32, 0.8, 1.0].into_iter().enumerate() {
            let time = 0.1 + step as f64 * 0.05;
            app.transport.playhead_tick = 960 + step as u64 * 240;
            app.mirror_midi_result(&target, value, MidiControlResult::Param { previous }, time);
            app.poll_auto_write(time, false);
            previous = value;
        }
        app.poll_midi_learn_gesture(1.0);
        app.poll_auto_write(1.0, false);
        let lane = &app.project.track(track).unwrap().param_automation[0].lane;
        let after = daw_core::automation_value(&lane.points, 20_000).unwrap();
        assert!((after - 0.4).abs() < 1e-3, "Touch returns to 0.4: {after}");
        let during = daw_core::automation_value(&lane.points, 960 + 2 * 240).unwrap();
        assert!((during - 1.0).abs() < 1e-3);
    }
}
