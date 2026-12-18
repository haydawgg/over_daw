//! Multi-track Mixer view with vertical channel strips, volume faders with 0 dB unity mark,
//! pan sliders, click-free Mute/Solo toggles, per-track low-pass filter, master delay,
//! and stereo peak meters with peak hold and persistent clipping indicators.

use std::collections::HashMap;

use daw_core::{Command, MAX_TRACKS, Project, TelemetrySnapshot};
use eframe::egui;

use crate::theme::{self, Button, Icon, OnStyle, palette, role};

mod send_faders;
mod vca;

pub(crate) use vca::MixerRequest;

const CLIP_THRESHOLD: f32 = 0.999;

/// User-facing label for a direct stereo hardware output pair.
pub(crate) fn hardware_output_label(pair: u8) -> String {
    format!(
        "Out {}/{}",
        u16::from(pair) * 2 + 1,
        u16::from(pair) * 2 + 2
    )
}

/// Pairs offered in a track's Output menu: every pair the active device
/// exposes, plus an already-assigned pair that is unavailable on this device
/// so the current route remains visible and editable.
pub(crate) fn hardware_output_choices(available_pairs: usize, current: Option<u8>) -> Vec<u8> {
    let available = available_pairs.clamp(1, daw_core::MAX_OUTPUT_PAIRS);
    let mut choices: Vec<u8> = (0..available as u8).collect();
    if let Some(pair) = current
        && usize::from(pair) < daw_core::MAX_OUTPUT_PAIRS
        && !choices.contains(&pair)
    {
        choices.push(pair);
    }
    choices
}

#[derive(Clone, Copy)]
enum OutputChoice {
    Master,
    Bus(u64),
    Hardware(u8),
}

/// Commands and undo-tracking signals returned by [`MixerView::ui`].
#[derive(Debug, Default)]
pub struct MixerOutput {
    pub commands: Vec<Command>,
    pub gesture_active: bool,
    pub discrete_edited: bool,
    /// A plug-in slot was clicked: show the inspector, where plug-ins are chosen.
    pub show_inspector: bool,
    pub(crate) inspector_tab: crate::track_inspector::InspectorTab,
    pub(crate) focus_add_insert: bool,
    /// Track to copy below itself.
    pub duplicate_track_id: Option<u64>,
    pub track_render_action: Option<crate::track_render::TrackRenderAction>,
    /// Add a return track: `Some(true)` for a delay, `Some(false)` for a reverb.
    pub add_return: Option<bool>,
    /// Add a group (submix) bus track.
    pub add_group: bool,
    /// Show the multi-channel submix chooser.
    pub open_submix: bool,
    /// The master-bus insert chain changed (add/remove/bypass): resync CLAP.
    pub master_effects_changed: bool,
    /// Deferred master-bus structural edits, applied by the app shell after
    /// snapshotting live CLAP state (same ordering as track FX).
    pub master_fx_remove_request: Option<usize>,
    pub master_fx_bypass_request: Option<usize>,
    pub master_fx_add_request: Option<daw_core::ClapPluginConfig>,
    /// Open the floating editor for this master-bus effect role.
    pub open_master_editor: Option<daw_engine::clap_host::ClapPluginRole>,
    /// Toggle the native editor window of a master-bus plug-in by instance id.
    pub toggle_master_window: Option<(u64, String)>,
    /// A track insert changed (bypass/remove/move/copy): resync CLAP.
    pub effects_changed: bool,
    /// Remove insert `index` from a track. Deferred to the app shell so it
    /// can snapshot live CLAP state before the mutation (see `main.rs`).
    pub fx_remove_request: Option<(u64, usize)>,
    /// Move/copy an insert: `(src_track, src_idx, dst_track, dst_idx, clone)`.
    /// Deferred like `fx_remove_request` for snapshot-first ordering.
    pub fx_drop_request: Option<(u64, usize, u64, usize, bool)>,
    /// Open the Device Chain for this track.
    pub open_device_chain: Option<u64>,
    /// Live Touch/Latch write: `(track id or MASTER_BUS_ID, lane, value)`.
    pub auto_write: Option<(u64, crate::auto_write::AutoLaneKind, f32)>,
    /// Right-click "Automate … (Show Lane)": `(track or MASTER_BUS_ID, param)`.
    pub open_auto_lane: Option<(u64, crate::timeline::AutoParam)>,
    /// Right-click "MIDI Learn …" on a strip/master control.
    pub learn_target: Option<daw_core::MidiLearnTarget>,
    /// Right-click "Open Master in Device Chain" on the master strip.
    pub select_master_devices: bool,
}

#[derive(Debug, Clone, Copy, Default)]
struct StereoMeterState {
    peak_l: f32,
    peak_r: f32,
    hold_l: f32,
    hold_r: f32,
    holds: [crate::ballistics::PeakHold; 2],
    clipped: bool,
}

impl StereoMeterState {
    /// Lets the bars and hold ticks fall for `dt_secs` (shared ballistics).
    fn decay(&mut self, dt_secs: f32) {
        use crate::ballistics::fall;
        self.peak_l = fall(self.peak_l, 0.0, dt_secs);
        self.peak_r = fall(self.peak_r, 0.0, dt_secs);
        self.holds[0].update(0.0, dt_secs);
        self.holds[1].update(0.0, dt_secs);
        self.sync_holds();
    }

    /// Takes this frame's peaks: bars jump up, hold ticks latch new peaks.
    fn push(&mut self, left: f32, right: f32) {
        self.peak_l = self.peak_l.max(left);
        self.peak_r = self.peak_r.max(right);
        self.holds[0].latch(left);
        self.holds[1].latch(right);
        self.sync_holds();
        if left >= CLIP_THRESHOLD || right >= CLIP_THRESHOLD {
            self.clipped = true;
        }
    }

    fn sync_holds(&mut self) {
        self.hold_l = self.holds[0].level;
        self.hold_r = self.holds[1].level;
    }

    /// A bar or hold tick is still moving.
    fn moving(&self) -> bool {
        self.peak_l > 0.0 || self.peak_r > 0.0 || self.holds.iter().any(|h| h.active())
    }
}

/// Interactive multi-track Mixer + Master bus UI state.
#[derive(Default)]
pub struct MixerView {
    /// Playhead tick mirrored from the transport each frame, for live
    /// automation ghost values (defaults to 0 in tests).
    pub playhead_tick: u64,
    /// MIDI Learn overlay state mirrored from the app shell (Feature 4).
    pub midi_learn_mode: bool,
    pub midi_learn_target: Option<daw_core::MidiLearnTarget>,
    track_meters: HashMap<u64, StereoMeterState>,
    master_meter: StereoMeterState,
    /// Latest BS.1770 loudness readings from engine telemetry.
    loudness_integrated: Option<f32>,
    loudness_short_term: Option<f32>,
    loudness_momentary: Option<f32>,
    show_fx_in_compact: bool,
    /// View-only: faders edit sends to this return instead of the main mix.
    send_return: Option<u64>,
    reveal_track: Option<u64>,
    /// Measured height of everything in a track strip except the fader, indexed by
    /// `show_fx`. A guess drifts whenever a control or font changes and clips the
    /// strip's bottom controls, so it is measured from the last frame instead.
    strip_overhead: [Option<f32>; 2],
    /// Same measurement for the master strip, whose effects section is taller.
    master_overhead: [Option<f32>; 2],
    /// Inline strip rename: `(track_id, draft, focus already requested)`.
    renaming: Option<(u64, String, bool)>,
    /// Stereo hardware output pairs exposed by the active device (clamped
    /// to `MAX_OUTPUT_PAIRS`; 0 is treated as the main stereo pair).
    pub available_output_pairs: usize,
    /// Global toolbar automation write mode, mirrored for the master
    /// strip's mode picker label.
    pub global_auto_mode: crate::timeline::AutoWriteMode,
    /// Snapshot, VCA and delete requests for the app shell, applied after
    /// the frame's edits (see [`crate::DawApp::apply_mixer_requests`]).
    pub(crate) requests: Vec<MixerRequest>,
    /// The snapshot last recalled or stored here, for A/B compare.
    last_mix: Option<usize>,
    /// Integrated loudness target in LUFS (`None` = the -14 LUFS default).
    loudness_target: Option<f32>,
    /// Visible strips drawn this frame, `(track id or MASTER_BUS_ID, rect)`:
    /// drop targets for browser plug-ins. The app clears it each frame.
    pub(crate) strip_drop_rects: Vec<(u64, egui::Rect)>,
    /// Field mode: the Sound Field stands in for the strips. The app draws
    /// it below this header (see `live_views`).
    pub(crate) field_mode: bool,
}

impl MixerView {
    /// Faders | Field: the precise strips, or the Sound Field beside them.
    fn view_toggle(&mut self, ui: &mut egui::Ui) {
        for (field, label, tip) in [
            (
                false,
                "Faders",
                "Channel strips: precise level, pan, sends and inserts",
            ),
            (
                true,
                "Field",
                "Sound Field: place each track by ear. Left and right set pan, height sets level",
            ),
        ] {
            if ui
                .add(
                    Button::new(label)
                        .small()
                        .toggled(self.field_mode == field, role::ACCENT, OnStyle::Tint)
                        .tooltip(tip),
                )
                .clicked()
            {
                self.field_mode = field;
            }
        }
        ui.add_space(6.0);
    }
}

fn track_continuous_undo(
    resp: &egui::Response,
    gesture_active: &mut bool,
    discrete_edited: &mut bool,
) {
    if resp.drag_started() || resp.dragged() || resp.dragged_by(egui::PointerButton::Primary) {
        *gesture_active = true;
    } else if resp.double_clicked() || resp.changed() {
        *discrete_edited = true;
    }
}

impl MixerView {
    /// Reveal a newly created group without moving the existing channels.
    pub(crate) fn reveal_track(&mut self, track_id: u64) {
        self.send_return = None;
        self.reveal_track = Some(track_id);
    }

    /// Whether a strip's name is being edited inline.
    pub fn is_renaming(&self) -> bool {
        self.renaming.is_some()
    }

    /// Updates decayed per-track and master stereo peak meters, peak hold, and clip latches.
    /// A track or master meter bar or hold tick is still moving, so the UI
    /// must keep repainting until it settles.
    pub(crate) fn meters_moving(&self) -> bool {
        self.master_meter.moving() || self.track_meters.values().any(StereoMeterState::moving)
    }

    /// The track's current meter level (linear peak of both channels).
    pub fn track_level(&self, track_id: u64) -> f32 {
        self.track_meters
            .get(&track_id)
            .map_or(0.0, |m| m.peak_l.max(m.peak_r))
    }

    pub fn update_track_meters(&mut self, telemetry: &TelemetrySnapshot, dt_secs: f32) {
        for meter in self.track_meters.values_mut() {
            meter.decay(dt_secs);
        }
        for slot in &telemetry.track_peaks {
            if slot.track_id == 0 {
                continue;
            }
            self.track_meters
                .entry(slot.track_id)
                .or_default()
                .push(slot.peak_left, slot.peak_right);
        }
        self.master_meter.decay(dt_secs);
        self.master_meter
            .push(telemetry.peak_left, telemetry.peak_right);
        self.loudness_integrated = Some(telemetry.integrated_lufs);
        self.loudness_short_term = Some(telemetry.short_term_lufs);
        self.loudness_momentary = Some(telemetry.momentary_lufs);
    }

    /// Master short-term (3 s) loudness from the last telemetry snapshot.
    pub(crate) fn loudness_short_term(&self) -> Option<f32> {
        self.loudness_short_term
    }

    /// Master integrated loudness from the last telemetry snapshot.
    pub(crate) fn loudness_integrated(&self) -> Option<f32> {
        self.loudness_integrated
    }

    /// Renders scrollable track strips on the left and a pinned Master strip on the right.
    ///
    /// Returns engine commands and undo signals emitted by fader, pan, mute/solo, filter, and master delay edits.
    #[allow(clippy::too_many_arguments)]
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        project: &mut Project,
        selected_track_id: &mut Option<u64>,
        compact: bool,
        discovered: &[daw_engine::DiscoveredClapPlugin],
        gr_levels: &[(u64, f32)],
        master_windows: &[(u64, bool, bool)],
    ) -> MixerOutput {
        let mut out = MixerOutput::default();
        self.track_meters
            .retain(|id, _| project.track(*id).is_some());

        let learn_badges: Vec<(daw_core::MidiLearnTarget, String)> = project
            .midi_mappings
            .iter()
            .map(|m| {
                (
                    m.target.clone(),
                    match m.source.kind {
                        daw_core::MidiLearnSourceKind::Cc(cc) => {
                            format!("CC{cc}")
                        }
                        daw_core::MidiLearnSourceKind::Note(note) => {
                            format!("N{note}")
                        }
                    },
                )
            })
            .collect();
        let badge_for = |target: &daw_core::MidiLearnTarget| {
            learn_badges
                .iter()
                .find(|(t, _)| t == target)
                .map(|(_, b)| b.as_str())
        };
        let show_fx = !compact || self.show_fx_in_compact;
        let any_clipped =
            self.master_meter.clipped || self.track_meters.values().any(|m| m.clipped);

        self.send_return = self
            .send_return
            .filter(|&id| project.track(id).is_some_and(daw_core::Track::is_return));
        let has_returns = project.return_count() != 0;
        ui.horizontal_wrapped(|ui| {
            self.view_toggle(ui);
            if has_returns && !self.field_mode {
                self.send_picker(ui, project);
            }
            if compact
                && !self.field_mode
                && self.send_return.is_none()
                && ui
                    .add(
                        Button::new("Effects")
                            .small()
                            .toggled(self.show_fx_in_compact, role::ACCENT, OnStyle::Tint)
                            .tooltip("Show filter and delay controls on each strip"),
                    )
                    .clicked()
            {
                self.show_fx_in_compact = !self.show_fx_in_compact;
            }
            if any_clipped
                && ui
                    .add(
                        Button::new("Clear Clip Lights")
                            .small()
                            .tooltip("Reset the red CLIP indicators"),
                    )
                    .clicked()
            {
                self.master_meter.clipped = false;
                for meter in self.track_meters.values_mut() {
                    meter.clipped = false;
                }
            }
            ui.add_space(8.0);
            self.snapshot_controls(ui, project);
            self.loudness_target_menu(ui);
        });
        ui.add_space(4.0);
        if self.field_mode {
            return out;
        }

        if let Some(return_id) = self.send_return {
            self.send_bank(
                ui,
                project,
                return_id,
                selected_track_id,
                &mut out,
                &learn_badges,
            );
            return out;
        }

        let reveal_track = self.reveal_track.take();
        let master_strip_w = if compact { 156.0_f32 } else { 184.0_f32 };
        let strip_h = ui.available_height().max(210.0);
        // Strip content (measured) plus the frame's margins and the outer gap.
        let fader_overhead = self.strip_overhead[usize::from(show_fx)].unwrap_or(if show_fx {
            205.0
        } else {
            142.0
        }) + 44.0;
        let fader_h = (strip_h - fader_overhead).clamp(64.0, 560.0);
        // The master strip sits in a frame with 6 px margins and a scroll area 10 px
        // shorter than the strip; size its fader so all of its controls fit unscrolled.
        let master_fader_h = (strip_h
            - 24.0
            - self.master_overhead[usize::from(show_fx)].unwrap_or(if show_fx {
                330.0
            } else {
                120.0
            }))
        .clamp(64.0, 560.0);
        // Until the strips have been measured once, fader heights are estimates;
        // draw that first frame invisibly so the console never jumps on arrival.
        let unmeasured = self.strip_overhead[usize::from(show_fx)].is_none();
        let mut measured_overhead: Option<f32> = None;
        let head_id = egui::Id::unique(if show_fx {
            "mixer_strip_head_fx"
        } else {
            "mixer_strip_head"
        });
        let head_h = ui.ctx().data(|d| d.get_temp::<f32>(head_id)).unwrap_or(0.0);
        let mut measured_head = 0.0_f32;
        // Arming touches every track, so it is applied after the strip loop.
        let mut arm_request: Option<(u64, bool)> = None;
        let any_solo = project.tracks.iter().any(|t| t.solo && !t.is_return());
        let solo_audible_ids: std::collections::HashSet<u64> = project
            .tracks
            .iter()
            .filter(|t| daw_core::Track::solo_audible(t, &project.tracks))
            .map(|t| t.id)
            .collect();
        let returns: Vec<(u64, String)> = project
            .tracks
            .iter()
            .filter(|t| t.is_return())
            .map(|t| (t.id, t.name.clone()))
            .collect();
        let groups: Vec<(u64, String)> = project
            .tracks
            .iter()
            .filter(|t| t.is_group())
            .map(|t| (t.id, t.name.clone()))
            .collect();
        let vcas: Vec<(u64, String)> = project
            .tracks
            .iter()
            .filter(|t| t.is_vca())
            .map(|t| (t.id, t.name.clone()))
            .collect();
        let vca_members: Vec<(u64, Vec<String>)> = vcas
            .iter()
            .map(|(id, _)| {
                let names = project
                    .tracks
                    .iter()
                    .filter(|t| t.vca == Some(*id))
                    .map(|t| t.name.clone())
                    .collect();
                (*id, names)
            })
            .collect();
        let output_choices: Vec<(u64, Vec<(u64, String)>)> = project
            .tracks
            .iter()
            .map(|track| {
                let allowed = project.output_bus_targets(track.id);
                let choices = groups
                    .iter()
                    .chain(returns.iter())
                    .filter(|(id, _)| allowed.contains(id))
                    .cloned()
                    .collect();
                (track.id, choices)
            })
            .collect();
        // Sends that would close a Return -> Group -> Return loop are hidden.
        let send_choices: Vec<(u64, Vec<u64>)> = project
            .tracks
            .iter()
            .map(|track| (track.id, project.send_targets(track.id)))
            .collect();
        let can_add_return =
            returns.len() < daw_core::MAX_RETURNS && project.tracks.len() < MAX_TRACKS;
        let track_count = project.tracks.len();
        let output_pairs = self
            .available_output_pairs
            .clamp(1, daw_core::MAX_OUTPUT_PAIRS);
        // Like arming, these touch other tracks and run after the strip loop.
        let mut fx_remove_request: Option<(u64, usize)> = None;
        let mut fx_drop_request: Option<(u64, usize, u64, usize, bool)> = None;
        let mut mute_request: Option<(u64, bool)> = None;
        let mut solo_request: Option<(u64, bool)> = None;
        let mut move_request: Option<(u64, usize)> = None;

        // Arriving in the Mixer (it wasn't drawn last pass) starts the selected
        // strip's identity glow, and hides a not-yet-measured first frame.
        let pass = ui.ctx().cumulative_pass_nr();
        let now = ui.input(|i| i.time);
        let (last_pass, arrived_at) = ui
            .ctx()
            .data(|d| d.get_temp::<(u64, f64)>(egui::Id::unique("mixer_arrival")))
            .unwrap_or((0, f64::NEG_INFINITY));
        let arriving = last_pass + 1 < pass;
        let arrived_at = if arriving { now } else { arrived_at };
        ui.ctx()
            .data_mut(|d| d.insert_temp(egui::Id::unique("mixer_arrival"), (pass, arrived_at)));
        let arrival_glow =
            1.0 - crate::motion::ease_out_cubic(crate::motion::progress(ui.ctx(), arrived_at, 0.7));
        // The console fades in where it will stay (nothing slides). Its first frame
        // is fully transparent, which also hides estimated fader heights on a first
        // visit, before the strips have been measured.
        let fade_in =
            crate::motion::ease_out_cubic(crate::motion::progress(ui.ctx(), arrived_at, 0.12));
        if arriving && unmeasured {
            ui.multiply_opacity(0.0);
            ui.ctx().request_repaint();
        } else if fade_in < 1.0 {
            ui.multiply_opacity(fade_in);
        }

        // Faders: no trailing fill (a filled rail reads like a level meter).
        ui.visuals_mut().slider_trailing_fill = false;
        ui.horizontal_top(|ui| {
            let tracks_avail_w = (ui.available_width() - master_strip_w - 16.0).max(150.0);

            ui.allocate_ui_with_layout(
                egui::vec2(tracks_avail_w, strip_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.horizontal(|ui| {
                        ui.label(theme::micro_heading("Tracks"));
                        ui.add_space(8.);
                        out.open_submix = ui.add(
                            Button::new("Create Submix…")
                                .small()
                                .tooltip("Route several channels into one new fader"),
                        ).clicked();
                        if ui
                            .add_enabled(
                                vcas.len() < daw_core::MAX_VCAS && track_count < MAX_TRACKS,
                                Button::new("Add VCA")
                                    .small()
                                    .tooltip("Add a fader that scales the level of every track assigned to it"),
                            )
                            .clicked()
                        {
                            self.requests.push(MixerRequest::AddVca);
                        }
                    });
                    ui.add_space(2.0);
                    egui::ScrollArea::both()
                        .id_salt("mixer_tracks_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.horizontal_top(|ui| {
                                let mut prev_kind: Option<daw_core::TrackKind> = None;
                                for (strip_index, track) in project.tracks.iter_mut().enumerate() {
                                    // Visual divider where the strip kind changes
                                    // (Instrument → Group → Return).
                                    if prev_kind.is_some_and(|prev| prev != track.kind) {
                                        ui.add_space(4.0);
                                        theme::divider_v(ui, (strip_h - 28.0).max(160.0));
                                        ui.add_space(4.0);
                                    }
                                    prev_kind = Some(track.kind);
                                    if track.is_vca() {
                                        let members = vca_members
                                            .iter()
                                            .find(|(id, _)| *id == track.id)
                                            .map_or(&[][..], |(_, names)| names.as_slice());
                                        self.vca_strip(
                                            ui,
                                            track,
                                            members,
                                            selected_track_id,
                                            if compact { 126.0 } else { 138.0 },
                                            strip_h,
                                            fader_h,
                                            &mut mute_request,
                                            &mut out,
                                        );
                                        continue;
                                    }
                                    let selected = *selected_track_id == Some(track.id);
                                    let accent = crate::track_accent_color(track);
                                    let meter = self.track_meters.entry(track.id).or_default();

                                    let strip = egui::Frame::new()
                                        .fill(if selected { palette::BG3 } else { palette::BG2 })
                                        .stroke(egui::Stroke::new(
                                            1.0,
                                            if selected {
                                                accent
                                            } else {
                                                theme::palette::STRIP_BORDER
                                            },
                                        ))
                                        .corner_radius(4.0)
                                        .inner_margin(egui::Margin::symmetric(8, 6))
                                        .show(ui, |ui| {
                                            ui.vertical(|ui| {
                                                let strip_w = if compact { 126.0 } else { 138.0 };
                                                ui.set_width(strip_w);
                                                ui.set_max_width(strip_w);
                                                ui.spacing_mut().slider_width = 62.0;
                                                ui.set_min_height((strip_h - 18.0).max(190.0));
                                                let content_top = ui.cursor().top();

                                                // Track identity accent strip.
                                                let (bar_rect, _) = ui.allocate_exact_size(
                                                    egui::vec2(strip_w - 4.0, 4.0),
                                                    egui::Sense::hover(),
                                                );
                                                // Dim the identity bar when the track can't be heard.
                                                // Groups stay bright when a member is soloed and
                                                // members stay bright when their group is soloed
                                                // (matches the engine's solo_audible).
                                                let audible = !track.muted
                                                    && (track.solo
                                                        || !any_solo
                                                        || solo_audible_ids.contains(&track.id));
                                                // Bars fade rather than blink as solo and
                                                // mute change what is heard.
                                                let level = ui.ctx().animate_value_with_time(
                                                    egui::Id::unique("mixer_bar_level").with(track.id),
                                                    if audible { 1.0 } else { 0.3 },
                                                    crate::motion::duration(ui.ctx(), 0.18),
                                                );
                                                let glow = if selected { arrival_glow } else { 0.0 };
                                                if glow > 0.0 {
                                                    ui.painter().rect_filled(
                                                        bar_rect.expand2(egui::vec2(2.0, 2.0 * glow)),
                                                        3.0,
                                                        accent.gamma_multiply(0.35 * glow * level),
                                                    );
                                                }
                                                ui.painter().rect_filled(
                                                    bar_rect,
                                                    2.0,
                                                    theme::lighten(accent, 0.4 * glow)
                                                        .gamma_multiply(level),
                                                );
                                                ui.add_space(3.0);

                                                // Track name: a title that selects the track when clicked, with a RET
                                                // badge reserved at the right edge on return strips.
                                                let mut title_rect = egui::Rect::NOTHING;
                                                ui.horizontal(|ui| {
                                                    ui.with_layout(
                                                        egui::Layout::right_to_left(egui::Align::Center),
                                                        |ui| {
                                                            if track.is_return() {
                                                                theme::badge(ui, "RET", role::MONITOR);
                                                            } else if track.is_group() {
                                                                theme::badge(ui, "GRP", role::ACCENT);
                                                            }
                                                            let title = ui
                                                                .add(
                                                                    egui::Label::new(
                                                                        theme::heading(&track.name).color(if selected {
                                                                            palette::TEXT
                                                                        } else {
                                                                            palette::TEXT_MUTED
                                                                        }),
                                                                    )
                                                                    .truncate()
                                                                    .sense(egui::Sense::click()),
                                                                )
                                                                .on_hover_text(format!("{} · Click to select · double-click to rename", track.name));
                                                            title_rect = title.rect;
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
                                                                if ui
                                                                    .add_enabled(
                                                                        track_count < MAX_TRACKS,
                                                                        crate::CommandId::DuplicateTrack.button(ui.ctx()),
                                                                    )
                                                                    .clicked()
                                                                {
                                                                    out.duplicate_track_id = Some(track.id);
                                                                    ui.close();
                                                                }
                                                                if ui.add_enabled(strip_index > 0, egui::Button::new("Move Left")).clicked() {
                                                                    move_request = Some((track.id, strip_index - 1));
                                                                    ui.close();
                                                                }
                                                                if ui
                                                                    .add_enabled(strip_index + 1 < track_count, egui::Button::new("Move Right"))
                                                                    .clicked()
                                                                {
                                                                    move_request = Some((track.id, strip_index + 1));
                                                                    ui.close();
                                                                }
                                                                ui.separator();
                                                                if let Some(action) = crate::track_render::track_render_menu(ui, track, track_count) {
                                                                    out.track_render_action = Some(action);
                                                                    ui.close();
                                                                }
                                                                if let Some(color) = crate::color_swatches(ui, track.color) {
                                                                    track.color = Some(color);
                                                                    out.discrete_edited = true;
                                                                    ui.close();
                                                                }
                                                            });
                                                        },
                                                    );
                                                });
                                                if let Some((id, draft, focused)) = self.renaming.as_mut()
                                                    && *id == track.id
                                                {
                                                    let rect = egui::Rect::from_min_size(
                                                        title_rect.min,
                                                        egui::vec2(strip_w - 4.0, title_rect.height()),
                                                    );
                                                    let edit = ui.put(
                                                        rect,
                                                        egui::TextEdit::singleline(draft).hint_text("Track name"),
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
                                                }

                                                // Plug-in slots: what plays this track and what processes it.
                                                // Plug-ins are chosen in the inspector, so a click opens it.
                                                let instrument = if track.is_return() {
                                                    "Sends"
                                                } else if track.is_group() {
                                                    "Submix (Bus)"
                                                } else {
                                                    track
                                                        .clap_instrument
                                                        .as_ref()
                                                        .map_or("Built-in Synth", crate::clap_ui::plugin_label)
                                                };
                                                let effect = match track.clap_effects.as_slice() {
                                                    [] => None,
                                                    [only] => Some(crate::clap_ui::plugin_label(only).to_owned()),
                                                    [first, rest @ ..] => {
                                                        Some(format!("{} +{}", crate::clap_ui::plugin_label(first), rest.len()))
                                                    }
                                                };
                                                ui.add_space(2.0);
                                                for (caption, name, empty) in [
                                                    (
                                                        if track.is_return() {
                                                            "IN"
                                                        } else if track.is_group() {
                                                            "GRP"
                                                        } else {
                                                            "INST"
                                                        },
                                                        instrument,
                                                        false,
                                                    ),
                                                    ("FX", effect.as_deref().unwrap_or("Empty"), effect.is_none()),
                                                ] {
                                                    if plugin_slot(ui, strip_w - 4.0, caption, name, empty)
                                                        .on_hover_text(format!(
                                                            "{name}. Choose plug-ins in the Inspector."
                                                        ))
                                                        .clicked()
                                                    {
                                                        *selected_track_id = Some(track.id);
                                                        out.show_inspector = true;
                                                        use crate::track_inspector::InspectorTab;
                                                        out.inspector_tab = match caption {
                                                            "FX" => InspectorTab::Fx,
                                                            "INST" => InspectorTab::Instrument,
                                                            "IN" => InspectorTab::Sends,
                                                            _ => InspectorTab::Track,
                                                        };
                                                    }
                                                }

                                                // Insert rack: every mounted effect with bypass dot,
                                                // click opens the Device Chain, drag reorders/copies.
                                                // Frozen tracks render their rack read-only.
                                                let frozen_rack = track.is_frozen();
                                                if show_fx {
                                                    for fx_idx in 0..track.clap_effects.len() {
                                                        let (pname, bypassed) = {
                                                            let cfg =
                                                                &track.clap_effects[fx_idx];
                                                            (
                                                                crate::clap_ui::plugin_label(cfg)
                                                                    .to_owned(),
                                                                cfg.bypassed,
                                                            )
                                                        };
                                                        ui.horizontal(|ui| {
                                                            if ui
                                                                .add_enabled(
                                                                    !frozen_rack,
                                                                    Button::new(
                                                                        if bypassed {
                                                                            "○"
                                                                        } else {
                                                                            "●"
                                                                        },
                                                                    )
                                                                    .small()
                                                                    .tooltip("Bypass this insert"),
                                                                )
                                                                .clicked()
                                                            {
                                                                track.clap_effects[fx_idx]
                                                                    .bypassed = !bypassed;
                                                                out.effects_changed = true;
                                                                out.discrete_edited = true;
                                                            }
                                                            let label_resp = ui.add(
                                                                egui::Label::new(
                                                                    egui::RichText::new(
                                                                        strip_plugin_name(&pname),
                                                                    )
                                                                    .small(),
                                                                )
                                                                .sense(if frozen_rack {
                                                                    egui::Sense::hover()
                                                                } else {
                                                                    egui::Sense::click_and_drag()
                                                                })
                                                                .truncate(),
                                                            );
                                                            if !frozen_rack && label_resp.drag_started() {
                                                                label_resp.dnd_set_drag_payload((
                                                                    track.id,
                                                                    fx_idx,
                                                                ));
                                                            }
                                                            if label_resp.clicked() {
                                                                *selected_track_id =
                                                                    Some(track.id);
                                                                out.open_device_chain =
                                                                    Some(track.id);
                                                            }
                                                            label_resp.context_menu(|ui| {
                                                                if frozen_rack {
                                                                    ui.weak(
                                                                        "Frozen track — unfreeze to edit inserts",
                                                                    );
                                                                    return;
                                                                }
                                                                if ui
                                                                    .button("Open Device Chain")
                                                                    .clicked()
                                                                {
                                                                    out.open_device_chain =
                                                                        Some(track.id);
                                                                    ui.close();
                                                                }
                                                                if ui
                                                                    .button("Remove Insert")
                                                                    .clicked()
                                                                {
                                                                    fx_remove_request = Some((track.id, fx_idx));
                                                                    ui.close();
                                                                }
                                                            });
                                                            if let Some(payload) =
                                                                label_resp.dnd_release_payload::<
                                                                    (u64, usize),
                                                                >()
                                                            {
                                                                if frozen_rack {
                                                                    return;
                                                                }
                                                                fx_drop_request = Some((
                                                                    payload.0,
                                                                    payload.1,
                                                                    track.id,
                                                                    fx_idx,
                                                                    ui.input(|i| {
                                                                        i.modifiers.alt
                                                                    }),
                                                                ));
                                                            }
                                                        });
                                                    }
                                                    if !frozen_rack
                                                        && track.clap_effects.len()
                                                            < daw_core::MAX_TRACK_EFFECTS
                                                        && ui
                                                            .add(
                                                                Button::new("+ FX")
                                                                    .small()
                                                                    .tooltip(
                                                                        "Add an insert in the inspector",
                                                                    ),
                                                            )
                                                            .clicked()
                                                    {
                                                        *selected_track_id = Some(track.id);
                                                        out.show_inspector = true;
                                                        out.inspector_tab = crate::track_inspector::InspectorTab::Fx;
                                                        out.focus_add_insert = true;
                                                    }
                                                }

                                                // Sends sit with the inserts, above the fader, the
                                                // way signal flows; returns have none.
                                                let mut sends_changed = false;
                                                    if !track.is_return() {
                                                        for (return_id, return_name) in &returns {
                                                            let send_allowed = send_choices
                                                                .iter()
                                                                .find(|(id, _)| *id == track.id)
                                                                .is_none_or(|(_, allowed)| {
                                                                    allowed.contains(return_id)
                                                                });
                                                            if !send_allowed {
                                                                continue;
                                                            }
                                                            let mut level = track.send_level(*return_id);
                                                            // Compact single-row send bar with
                                                            // an inline Pre/Post toggle (only
                                                            // when a send entry already exists).
                                                            let live_send = track
                                                                .send_automation
                                                                .iter()
                                                                .find(|s| {
                                                                    s.return_id == *return_id
                                                                        && s.lane.is_active()
                                                                })
                                                                .and_then(|s| {
                                                                    s.lane.value_at(
                                                                        self.playhead_tick,
                                                                    )
                                                                });
                                                            let pre_fader: Option<&mut bool> = track
                                                                .sends
                                                                .iter_mut()
                                                                .find(|s| {
                                                                    s.return_id == *return_id
                                                                })
                                                                .map(|s| &mut s.pre_fader);
                                                            let (resp, pre_toggled) =
                                                                compact_send_row(
                                                                    ui,
                                                                    return_name,
                                                                    &mut level,
                                                                    pre_fader,
                                                                    (strip_w - 6.0).max(60.0),
                                                                    live_send,
                                                                );
                                                            let resp = resp.on_hover_text(format!(
                                                                "Send to “{return_name}”. Double-click to reset."
                                                            ));
                                                            if self.midi_learn_mode {
                                                                let target = daw_core::MidiLearnTarget::TrackSend {
                                                                    track_id: track.id,
                                                                    return_id: *return_id,
                                                                };
                                                                crate::midi_learn::paint_learn_overlay(
                                                                    ui,
                                                                    resp.rect,
                                                                    self.midi_learn_target.as_ref() == Some(&target),
                                                                    badge_for(&target),
                                                                );
                                                                if resp.clicked() {
                                                                    out.learn_target = Some(target);
                                                                }
                                                            }
                                                            if resp.changed()
                                                                || resp.dragged()
                                                                || resp.double_clicked()
                                                                || pre_toggled
                                                            {
                                                                track.set_send(*return_id, level);
                                                                sends_changed = true;
                                                            }
                                                            if resp.double_clicked() || pre_toggled {
                                                                out.discrete_edited = true;
                                                            }
                                                            if resp.dragged()
                                                                || (resp.is_pointer_button_down_on()
                                                                    && ui.input(|i| {
                                                                        i.pointer.primary_down()
                                                                    }))
                                                            {
                                                                out.auto_write = Some((
                                                                    track.id,
                                                                    crate::auto_write::AutoLaneKind::Send {
                                                                        return_id: *return_id,
                                                                    },
                                                                    level,
                                                                ));
                                                            }
                                                            track_continuous_undo(
                                                                &resp,
                                                                &mut out.gesture_active,
                                                                &mut out.discrete_edited,
                                                            );
                                                        }
                                                    }
                                                if sends_changed {
                                                    let (kind, output_bus, hardware_output, sends) =
                                                        track.routing();
                                                    out.commands.push(Command::SetTrackRouting {
                                                        track_id: track.id,
                                                        kind,
                                                        output_bus,
                                                        hardware_output,
                                                        sends: Box::new(sends),
                                                    });
                                                }

                                                // Pad every strip's plug-in and send area to the
                                                // tallest one, so pans, buttons and faders line up
                                                // across instrument, group and return strips.
                                                let head_used = ui.cursor().top() - content_top;
                                                measured_head = measured_head.max(head_used);
                                                if head_h > head_used {
                                                    ui.add_space(head_h - head_used);
                                                }
                                                ui.add_space(3.0);

                                                // Pan slider (double-click resets to Center).
                                                let frozen = track.is_frozen();
                                                let pan_auto = track.pan_automation.is_active();
                                                let live_pan = pan_auto
                                                    .then(|| {
                                                        track.pan_automation.value_at(
                                                            self.playhead_tick,
                                                        )
                                                    })
                                                    .flatten();
                                                let pan_tip = if pan_auto {
                                                    "Pan is automated (Read) — switch the track's Pan lane to Off to control it here"
                                                } else {
                                                    "Track pan · double-click to center"
                                                };
                                                let pan_val_tip = if pan_auto {
                                                    "Pan is automated (Read) — drag or type L40, C, R25 for the fallback value"
                                                } else {
                                                    "Drag or type: L40, C, R25"
                                                };
                                                ui.horizontal(|ui| {
                                                    // Edit a copy so drawing never unshares the track from undo snapshots.
                                                    let mut pan = track.pan;
                                                    let pan_resp = ui.add_enabled_ui(!frozen, |ui| pan_slider_live(ui, &mut pan, live_pan))
                                                        .inner.on_hover_text(pan_tip)
                                                        .on_disabled_hover_text("Unfreeze the track to edit pan");
                                                    if pan != track.pan {
                                                        track.pan = pan;
                                                    }
                                                    if pan_resp.double_clicked() {
                                                        track.pan = 0.0;
                                                        out.commands.push(Command::SetTrackPan {
                                                            track_id: track.id,
                                                            pan: 0.0,
                                                        });
                                                    } else if pan_resp.changed()
                                                        || pan_resp.dragged()
                                                        || (pan_resp.is_pointer_button_down_on()
                                                            && ui.input(|i| i.pointer.primary_down()))
                                                    {
                                                        out.commands.push(Command::SetTrackPan {
                                                            track_id: track.id,
                                                            pan: track.pan,
                                                        });
                                                    }
                                                    track_continuous_undo(
                                                        &pan_resp,
                                                        &mut out.gesture_active,
                                                        &mut out.discrete_edited,
                                                    );
                                                    let mut percent = track.pan * 100.0;
                                                    let pan_value = ui
                                                        .add_enabled_ui(!frozen, |ui| {
                                                            if frozen {
                                                                ui.visuals_mut()
                                                                    .widgets
                                                                    .inactive
                                                                    .fg_stroke
                                                                    .color =
                                                                    palette::TEXT_FAINT;
                                                            }
                                                            theme::value_box_sized(
                                                                ui,
                                                                egui::vec2(
                                                                    theme::VALUE_WIDTH,
                                                                    ui.spacing().interact_size.y,
                                                                ),
                                                                pan_drag_value(&mut percent),
                                                            )
                                                        })
                                                        .inner
                                                        .on_hover_text(pan_val_tip);
                                                    if pan_auto {
                                                        ui.painter().rect_stroke(
                                                            pan_value.rect,
                                                            2.0,
                                                            egui::Stroke::new(1.0, theme::role::AUTO_PAN),
                                                            egui::StrokeKind::Outside,
                                                        );
                                                    }
                                                    if pan_value.changed() {
                                                        track.pan = (percent / 100.0).clamp(-1.0, 1.0);
                                                        out.commands.push(Command::SetTrackPan {
                                                            track_id: track.id,
                                                            pan: track.pan,
                                                        });
                                                    } else if pan_value.dragged()
                                                        || (pan_value.is_pointer_button_down_on()
                                                            && ui.input(|i| i.pointer.primary_down()))
                                                    {
                                                        out.commands.push(Command::SetTrackPan {
                                                            track_id: track.id,
                                                            pan: track.pan,
                                                        });
                                                    }
                                                    track_continuous_undo(
                                                        &pan_value,
                                                        &mut out.gesture_active,
                                                        &mut out.discrete_edited,
                                                    );
                                                    // Touch/Latch: a held pan writes even
                                                    // when the value stops changing.
                                                    let pan_held = pan_resp.dragged()
                                                        || pan_value.dragged()
                                                        || ((pan_resp.is_pointer_button_down_on()
                                                            || pan_value
                                                                .is_pointer_button_down_on())
                                                            && ui.input(|i| {
                                                                i.pointer.primary_down()
                                                            }));
                                                    if pan_held && !frozen {
                                                        out.auto_write = Some((
                                                            track.id,
                                                            crate::auto_write::AutoLaneKind::Pan,
                                                            track.pan,
                                                        ));
                                                    }
                                                    for resp in [&pan_resp, &pan_value] {
                                                        resp.context_menu(|ui| {
                                                            if ui
                                                                .button("Automate Pan (Show Lane)")
                                                                .clicked()
                                                            {
                                                                out.open_auto_lane = Some((
                                                                    track.id,
                                                                    crate::timeline::AutoParam::Pan,
                                                                ));
                                                                ui.close();
                                                            }
                                                            if ui.button("MIDI Learn Pan").clicked()
                                                            {
                                                                out.learn_target = Some(
                                                                    daw_core::MidiLearnTarget::TrackPan {
                                                                        track_id: track.id,
                                                                    },
                                                                );
                                                                ui.close();
                                                            }
                                                            if !frozen
                                                                && ui.button("Reset to Center").clicked()
                                                            {
                                                                track.pan = 0.0;
                                                                out.commands.push(Command::SetTrackPan {
                                                                    track_id: track.id,
                                                                    pan: 0.0,
                                                                });
                                                                out.discrete_edited = true;
                                                                ui.close();
                                                            }
                                                        });
                                                    }
                                                    if self.midi_learn_mode {
                                                        let target = daw_core::MidiLearnTarget::TrackPan {
                                                            track_id: track.id,
                                                        };
                                                        let armed = self.midi_learn_target.as_ref() == Some(&target);
                                                        let badge = badge_for(&target);
                                                        crate::midi_learn::paint_learn_overlay(ui, pan_resp.rect, armed, badge);
                                                        crate::midi_learn::paint_learn_overlay(ui, pan_value.rect, armed, badge);
                                                        if pan_resp.clicked() || pan_value.clicked() {
                                                            out.learn_target = Some(target);
                                                        }
                                                    }
                                                });

                                                // Record arm / Monitor / Mute / Solo row, matching the
                                                // arrangement's track headers.
                                                let btn_w = ((strip_w - 18.0) * 0.25).max(26.0);
                                                ui.horizontal(|ui| {
                                                    ui.spacing_mut().item_spacing.x = 6.0;
                                                    // Returns have no input: keep M / S where they sit on other strips.
                                                    if !track.accepts_clips() {
                                                        ui.add_space(2.0 * btn_w + 6.0);
                                                    } else {
                                                    if ui
                                                        .add(
                                                            Button::icon(Icon::Record)
                                                                .min_width(btn_w)
                                                                .toggled(track.armed, role::RECORD, OnStyle::Solid)
                                                                .tooltip("Arm this track to record its selected MIDI or audio input"),
                                                        )
                                                        .clicked()
                                                    {
                                                        arm_request = Some((track.id, !track.armed));
                                                        out.discrete_edited = true;
                                                    }
                                                    if ui
                                                        .add(
                                                            Button::icon(Icon::Monitor)
                                                                .min_width(btn_w)
                                                                .toggled(track.monitor_input, role::MONITOR, OnStyle::Tint)
                                                                .tooltip("Hear this armed track. For audio, enable Monitor input in Recording options."),
                                                        )
                                                        .clicked()
                                                    {
                                                        track.monitor_input = !track.monitor_input;
                                                        out.discrete_edited = true;
                                                    }
                                                    }
                                                    let mute_resp = ui.add(
                                                        Button::new("M")
                                                            .min_width(btn_w)
                                                            .toggled(track.muted, role::MUTE, OnStyle::Solid)
                                                            .tooltip("Mute · Alt-click: unmute all"),
                                                    );
                                                    if self.midi_learn_mode {
                                                        let target = daw_core::MidiLearnTarget::TrackMute {
                                                            track_id: track.id,
                                                        };
                                                        crate::midi_learn::paint_learn_overlay(
                                                            ui,
                                                            mute_resp.rect,
                                                            self.midi_learn_target.as_ref()
                                                                == Some(&target),
                                                            badge_for(&target),
                                                        );
                                                        if mute_resp.clicked() {
                                                            out.learn_target = Some(target);
                                                        }
                                                    } else if mute_resp.clicked() {
                                                        mute_request = Some((track.id, ui.input(|i| i.modifiers.alt)));
                                                    }
                                                    let solo_resp = (!track.is_return()).then(|| {
                                                        ui.add(
                                                            Button::new("S")
                                                                .min_width(btn_w)
                                                                .toggled(track.solo, role::SOLO, OnStyle::Solid)
                                                                .tooltip("Solo · Alt-click: solo only this track"),
                                                        )
                                                    });
                                                    if let Some(solo_resp) = solo_resp {
                                                        if self.midi_learn_mode {
                                                            let target = daw_core::MidiLearnTarget::TrackSolo {
                                                                track_id: track.id,
                                                            };
                                                            crate::midi_learn::paint_learn_overlay(
                                                                ui,
                                                                solo_resp.rect,
                                                                self.midi_learn_target.as_ref()
                                                                    == Some(&target),
                                                                badge_for(&target),
                                                            );
                                                            if solo_resp.clicked() {
                                                                out.learn_target = Some(target);
                                                            }
                                                        } else if solo_resp.clicked() {
                                                            solo_request = Some((track.id, ui.input(|i| i.modifiers.alt)));
                                                        }
                                                    }
                                                });

                                                ui.add_space(4.0);

                                                // Volume fader with 0 dB unity mark + Vertical stereo meter with peak hold & clip latch.
                                                let vol_auto = track.volume_automation.is_active();
                                                let live_vol_pos = vol_auto
                                                    .then(|| {
                                                        track.volume_automation.value_at(
                                                            self.playhead_tick,
                                                        )
                                                    })
                                                    .flatten()
                                                    .map(gain_to_fader);
                                                ui.horizontal(|ui| {
                                                    ui.add_space(6.0);
                                                    ui.style_mut().spacing.slider_width = fader_h;
                                                    let mut position = gain_to_fader(track.volume);
                                                    let mut vol_resp = ui.add_enabled_ui(!frozen, |ui| volume_slider_live(ui, &mut position, true, live_vol_pos))
                                                        .inner.on_disabled_hover_text("Unfreeze the track to edit volume");
                                                    if vol_auto {
                                                        vol_resp = vol_resp.on_hover_text(
                                                            "Volume is automated (Read) — switch the track's Volume lane to Off to control it here",
                                                        );
                                                    }
                                                    if vol_resp.changed() {
                                                        track.volume = fader_to_gain(position);
                                                    }
                                                    paint_fader(ui, vol_resp.rect, position, vol_auto, live_vol_pos, vol_resp.hovered() || vol_resp.dragged());
                                                    if vol_resp.double_clicked() {
                                                        track.volume = 1.0;
                                                        out.commands.push(
                                                            Command::SetTrackVolume {
                                                                track_id: track.id,
                                                                volume: 1.0,
                                                            },
                                                        );
                                                    } else if vol_resp.changed()
                                                        || vol_resp.dragged()
                                                        || (vol_resp.is_pointer_button_down_on()
                                                            && ui.input(|i| i.pointer.primary_down()))
                                                    {
                                                        out.commands.push(
                                                            Command::SetTrackVolume {
                                                                track_id: track.id,
                                                                volume: track.volume,
                                                            },
                                                        );
                                                    }
                                                    track_continuous_undo(
                                                        &vol_resp,
                                                        &mut out.gesture_active,
                                                        &mut out.discrete_edited,
                                                    );
                                                    // Touch/Latch held writes (the dB box
                                                    // below does the same for its own drags).
                                                    let vol_held = vol_resp.dragged()
                                                        || (vol_resp.is_pointer_button_down_on()
                                                            && ui.input(|i| {
                                                                i.pointer.primary_down()
                                                            }));
                                                    if vol_held && !frozen {
                                                        out.auto_write = Some((
                                                            track.id,
                                                            crate::auto_write::AutoLaneKind::Volume,
                                                            track.volume,
                                                        ));
                                                    }
                                                    if self.midi_learn_mode {
                                                        let target = daw_core::MidiLearnTarget::TrackVolume {
                                                            track_id: track.id,
                                                        };
                                                        crate::midi_learn::paint_learn_overlay(
                                                            ui,
                                                            vol_resp.rect,
                                                            self.midi_learn_target.as_ref() == Some(&target),
                                                            badge_for(&target),
                                                        );
                                                        if vol_resp.clicked() {
                                                            out.learn_target = Some(target);
                                                        }
                                                    }
                                                    vol_resp.context_menu(|ui| {
                                                        if ui
                                                            .button("Automate Volume (Show Lane)")
                                                            .clicked()
                                                        {
                                                            out.open_auto_lane = Some((
                                                                track.id,
                                                                crate::timeline::AutoParam::Volume,
                                                            ));
                                                            ui.close();
                                                        }
                                                        if ui.button("MIDI Learn Volume").clicked()
                                                        {
                                                            out.learn_target = Some(
                                                                daw_core::MidiLearnTarget::TrackVolume {
                                                                    track_id: track.id,
                                                                },
                                                            );
                                                            ui.close();
                                                        }
                                                        if !frozen
                                                            && ui.button("Reset to 0.0 dB").clicked()
                                                        {
                                                            track.volume = 1.0;
                                                            out.commands.push(Command::SetTrackVolume {
                                                                track_id: track.id,
                                                                volume: 1.0,
                                                            });
                                                            out.discrete_edited = true;
                                                            ui.close();
                                                        }
                                                    });

                                                    ui.add_space(34.0);
                                                    draw_vertical_stereo_meter(
                                                        ui,
                                                        meter,
                                                        egui::vec2(26.0, fader_h),
                                                    );
                                                    // Gain-reduction bar for built-in dynamics.
                                                    if let Some(&(_, gr_db)) = gr_levels
                                                        .iter()
                                                        .find(|(id, _)| *id == track.id)
                                                    {
                                                        let (bar_rect, _) =
                                                            ui.allocate_exact_size(
                                                                egui::vec2(5.0, fader_h),
                                                                egui::Sense::hover(),
                                                            );
                                                        let painter = ui.painter_at(bar_rect);
                                                        painter.rect_filled(
                                                            bar_rect,
                                                            1.0,
                                                            palette::BG0,
                                                        );
                                                        let frac =
                                                            (gr_db / 24.0).clamp(0.0, 1.0);
                                                        if frac > 0.0 {
                                                            let h = bar_rect.height() * frac;
                                                            painter.rect_filled(
                                                                egui::Rect::from_min_max(
                                                                    egui::pos2(
                                                                        bar_rect.left(),
                                                                        bar_rect.bottom() - h,
                                                                    ),
                                                                    bar_rect.max,
                                                                ),
                                                                1.0,
                                                                role::RECORD,
                                                            );
                                                        }
                                                    }
                                                });

                                                let mut db = gain_to_db(track.volume);
                                                let db_tip = if vol_auto {
                                                    "Volume is automated (Read) — drag or type a fallback dB level"
                                                } else {
                                                    "Drag or type a level in dB (\"-inf\" for silence)"
                                                };
                                                let db_value = ui
                                                    .add_enabled_ui(!frozen, |ui| {
                                                        if frozen {
                                                            // Frozen strips mute their
                                                            // typed values themselves
                                                            // (no blanket dim).
                                                            ui.visuals_mut()
                                                                .widgets
                                                                .inactive
                                                                .fg_stroke
                                                                .color = palette::TEXT_FAINT;
                                                        }
                                                        theme::value_box_sized(
                                                            ui,
                                                            egui::vec2(
                                                                theme::VALUE_WIDTH,
                                                                ui.spacing().interact_size.y,
                                                            ),
                                                            db_drag_value(&mut db),
                                                        )
                                                    })
                                                    .inner
                                                    .on_hover_text(db_tip);
                                                if vol_auto {
                                                    ui.painter().rect_stroke(
                                                        db_value.rect,
                                                        2.0,
                                                        egui::Stroke::new(1.0, theme::role::AUTO_VOLUME),
                                                        egui::StrokeKind::Outside,
                                                    );
                                                }
                                                if db_value.changed() {
                                                    track.volume = db_to_gain(db);
                                                    out.commands.push(Command::SetTrackVolume {
                                                        track_id: track.id,
                                                        volume: track.volume,
                                                    });
                                                } else if db_value.dragged()
                                                    || (db_value.is_pointer_button_down_on()
                                                        && ui.input(|i| i.pointer.primary_down()))
                                                {
                                                    out.commands.push(Command::SetTrackVolume {
                                                        track_id: track.id,
                                                        volume: track.volume,
                                                    });
                                                }
                                                track_continuous_undo(
                                                    &db_value,
                                                    &mut out.gesture_active,
                                                    &mut out.discrete_edited,
                                                );
                                                let db_held = db_value.dragged()
                                                    || (db_value.is_pointer_button_down_on()
                                                        && ui.input(|i| i.pointer.primary_down()));
                                                if db_held && !frozen {
                                                    out.auto_write = Some((
                                                        track.id,
                                                        crate::auto_write::AutoLaneKind::Volume,
                                                        track.volume,
                                                    ));
                                                }
                                                if self.midi_learn_mode {
                                                    let target = daw_core::MidiLearnTarget::TrackVolume {
                                                        track_id: track.id,
                                                    };
                                                    crate::midi_learn::paint_learn_overlay(
                                                        ui,
                                                        db_value.rect,
                                                        self.midi_learn_target.as_ref() == Some(&target),
                                                        badge_for(&target),
                                                    );
                                                    if db_value.clicked() {
                                                        out.learn_target = Some(target);
                                                    }
                                                }
                                                db_value.context_menu(|ui| {
                                                    if ui
                                                        .button("Automate Volume (Show Lane)")
                                                        .clicked()
                                                    {
                                                        out.open_auto_lane = Some((
                                                            track.id,
                                                            crate::timeline::AutoParam::Volume,
                                                        ));
                                                        ui.close();
                                                    }
                                                    if ui.button("MIDI Learn Volume").clicked() {
                                                        out.learn_target = Some(
                                                            daw_core::MidiLearnTarget::TrackVolume {
                                                                track_id: track.id,
                                                            },
                                                        );
                                                        ui.close();
                                                    }
                                                    if !frozen
                                                        && ui.button("Reset to 0.0 dB").clicked()
                                                    {
                                                        track.volume = 1.0;
                                                        out.commands.push(Command::SetTrackVolume {
                                                            track_id: track.id,
                                                            volume: 1.0,
                                                        });
                                                        out.discrete_edited = true;
                                                        ui.close();
                                                    }
                                                });

                                                if show_fx {
                                                    ui.separator();
                                                    // A frozen track plays rendered audio; the
                                                    // engine bypasses its filter and utility.
                                                    // Scope the disabling to this section only:
                                                    // `ui.disable()` here would also grey out
                                                    // the output-bus picker and return sends
                                                    // drawn below in the same `ui`.
                                                    ui.add_enabled_ui(!frozen, |ui| {
                                                    let mut filter_changed = false;
                                                    if ui
                                                        .add(
                                                            Button::new("Low-pass")
                                                                .small()
                                                                .min_width(strip_w - 6.0)
                                                                .toggled(track.filter.enabled, role::ACCENT, OnStyle::Tint)
                                                                .tooltip("Low-pass filter on this track"),
                                                        )
                                                        .clicked()
                                                    {
                                                        track.filter.enabled = !track.filter.enabled;
                                                        filter_changed = true;
                                                        out.discrete_edited = true;
                                                    }
                                                    // Compact pre-fader utility: phase + trim.
                                                    {
                                                        let mut utility_changed = false;
                                                        ui.horizontal(|ui| {
                                                            if ui
                                                                .add(
                                                                    Button::new("Ø")
                                                                        .small()
                                                                        .toggled(
                                                                            track.phase_invert,
                                                                            role::MONITOR,
                                                                            OnStyle::Tint,
                                                                        )
                                                                        .tooltip("Invert polarity (pre-fader)"),
                                                                )
                                                                .clicked()
                                                            {
                                                                track.phase_invert = !track.phase_invert;
                                                                utility_changed = true;
                                                                out.discrete_edited = true;
                                                            }
                                                            let mut trim = track.input_trim_db;
                                                            ui.label(
                                                                egui::RichText::new("Trim")
                                                                    .size(10.0)
                                                                    .color(theme::palette::TEXT_MUTED),
                                                            );
                                                            ui.spacing_mut().slider_width = 44.0;
                                                            let resp = ui
                                                                .add(
                                                                    theme::Slider::bipolar(
                                                                        &mut trim,
                                                                        -24.0..=24.0,
                                                                    )
                                                                    .reset(0.0)
                                                                    .label("Trim"),
                                                                )
                                                                .on_hover_text(format!(
                                                                    "Input trim: {:.1} dB",
                                                                    track.input_trim_db
                                                                ));
                                                            if resp.changed() {
                                                                track.input_trim_db = trim;
                                                                utility_changed = true;
                                                            }
                                                            track_continuous_undo(
                                                                &resp,
                                                                &mut out.gesture_active,
                                                                &mut out.discrete_edited,
                                                            );
                                                        });
                                                        if utility_changed {
                                                            out.commands.push(
                                                                Command::SetTrackUtility {
                                                                    track_id: track.id,
                                                                    trim_db: track.input_trim_db,
                                                                    phase_invert: track.phase_invert,
                                                                    stereo_width: track.stereo_width,
                                                                },
                                                            );
                                                        }
                                                    }
                                                    // Collapsed to the toggle pill when bypassed.
                                                    if track.filter.enabled {
                                                        let mut cutoff_hz = track.filter.cutoff_hz;
                                                        let mut resonance = track.filter.resonance;
                                                        let cutoff_resp = slider_2row(
                                                            ui,
                                                            "Cutoff",
                                                            &mut cutoff_hz,
                                                            40.0..=18_000.0,
                                                            true,
                                                            Some(8_000.0),
                                                            |v, _| theme::format_unit(v, theme::Unit::Hertz),
                                                            |t| theme::parse_unit(t, theme::Unit::Hertz),
                                                        )
                                                        .on_hover_text("Low-pass cutoff");
                                                        filter_changed |= cutoff_resp.changed();
                                                        track_continuous_undo(
                                                            &cutoff_resp,
                                                            &mut out.gesture_active,
                                                            &mut out.discrete_edited,
                                                        );
                                                        let res_resp = percent_slider_2row(
                                                            ui,
                                                            "Resonance",
                                                            &mut resonance,
                                                            0.9,
                                                            Some(0.15),
                                                        )
                                                        .on_hover_text("Filter resonance");
                                                        filter_changed |= res_resp.changed();
                                                        if cutoff_hz != track.filter.cutoff_hz || resonance != track.filter.resonance {
                                                            track.filter.cutoff_hz = cutoff_hz;
                                                            track.filter.resonance = resonance;
                                                        }
                                                        track_continuous_undo(
                                                            &res_resp,
                                                            &mut out.gesture_active,
                                                            &mut out.discrete_edited,
                                                        );
                                                    }
                                                    if filter_changed {
                                                        out.commands.push(
                                                            Command::SetTrackFilter {
                                                                track_id: track.id,
                                                                filter: track.filter,
                                                            },
                                                        );
                                                    }
                                                    });
                                                }
                                                if !returns.is_empty()
                                                    || !groups.is_empty()
                                                    || !vcas.is_empty()
                                                    || track.hardware_output.is_some()
                                                    || output_pairs > 1
                                                {
                                                    let mut routing_changed = false;
                                                    let track_outputs = output_choices
                                                        .iter()
                                                        .find(|(id, _)| *id == track.id)
                                                        .map(|(_, choices)| choices.as_slice())
                                                        .unwrap_or(&[]);
                                                    // Only draw the separator when the
                                                    // routing section shows an output picker
                                                    // (bus/hardware choices or an assigned route).
                                                    let show_output = !track_outputs.is_empty()
                                                        || !vcas.is_empty()
                                                        || track.output_bus.is_some()
                                                        || track.hardware_output.is_some()
                                                        || output_pairs > 1;
                                                    if show_output {
                                                        ui.separator();
                                                    }
                                                    if show_output {
                                                        let current_hw = track.hardware_output;
                                                        let current = if let Some(pair) =
                                                            current_hw
                                                        {
                                                            let mut label =
                                                                hardware_output_label(pair);
                                                            if usize::from(pair) >= output_pairs {
                                                                label.push_str(" (unavailable)");
                                                            }
                                                            label
                                                        } else {
                                                            track
                                                                .output_bus
                                                                .and_then(|gid| {
                                                                    track_outputs
                                                                        .iter()
                                                                        .find(|(id, _)| {
                                                                            *id == gid
                                                                        })
                                                                        .map(|(_, name)| {
                                                                            name.clone()
                                                                        })
                                                                })
                                                                .unwrap_or_else(|| {
                                                                    "Master".to_owned()
                                                                })
                                                        };
                                                        let hardware_choices =
                                                            hardware_output_choices(
                                                                output_pairs,
                                                                current_hw,
                                                            );
                                                        let mut chosen: Option<OutputChoice> =
                                                            None;
                                                        let mut chosen_vca: Option<Option<u64>> =
                                                            None;
                                                        theme::Dropdown::new(
                                                            format!("mixer_output_{}", track.id),
                                                            format!("Output: {current}"),
                                                        )
                                                        .small()
                                                        .width(118.0)
                                                        .tooltip(
                                                            "Route to Master, a group/return bus, or a direct hardware output pair (bypasses Master), and choose the VCA that scales this track",
                                                        )
                                                        .show(ui, |ui| {
                                                            let master_selected = current_hw
                                                                .is_none()
                                                                && track.output_bus.is_none();
                                                            if ui
                                                                .selectable_label(
                                                                    master_selected,
                                                                    "Master",
                                                                )
                                                                .clicked()
                                                            {
                                                                chosen =
                                                                    Some(OutputChoice::Master);
                                                                ui.close();
                                                            }
                                                            for (gid, gname) in track_outputs {
                                                                let selected = current_hw
                                                                    .is_none()
                                                                    && track.output_bus
                                                                        == Some(*gid);
                                                                if ui
                                                                    .selectable_label(
                                                                        selected, gname,
                                                                    )
                                                                    .clicked()
                                                                {
                                                                    chosen = Some(
                                                                        OutputChoice::Bus(*gid),
                                                                    );
                                                                    ui.close();
                                                                }
                                                            }
                                                            if !vcas.is_empty() {
                                                                ui.separator();
                                                                ui.label(theme::micro_heading("VCA"));
                                                                if ui
                                                                    .selectable_label(track.vca.is_none(), "No VCA")
                                                                    .clicked()
                                                                {
                                                                    chosen_vca = Some(None);
                                                                    ui.close();
                                                                }
                                                                for (vid, vname) in &vcas {
                                                                    if ui
                                                                        .selectable_label(track.vca == Some(*vid), vname)
                                                                        .clicked()
                                                                    {
                                                                        chosen_vca = Some(Some(*vid));
                                                                        ui.close();
                                                                    }
                                                                }
                                                            }
                                                            ui.separator();
                                                            ui.label(
                                                                theme::micro_heading(
                                                                    "Hardware outputs",
                                                                ),
                                                            );
                                                            for pair in hardware_choices {
                                                                let mut label =
                                                                    hardware_output_label(pair);
                                                                if usize::from(pair)
                                                                    >= output_pairs
                                                                {
                                                                    label.push_str(
                                                                        " (unavailable)",
                                                                    );
                                                                }
                                                                if ui
                                                                    .selectable_label(
                                                                        current_hw
                                                                            == Some(pair),
                                                                        label,
                                                                    )
                                                                    .clicked()
                                                                {
                                                                    chosen = Some(
                                                                        OutputChoice::Hardware(
                                                                            pair,
                                                                        ),
                                                                    );
                                                                    ui.close();
                                                                }
                                                            }
                                                        });
                                                        if let Some(vca) = chosen_vca
                                                            && track.vca != vca
                                                        {
                                                            track.vca = vca;
                                                            out.commands.push(Command::SetTrackVca {
                                                                track_id: track.id,
                                                                vca,
                                                            });
                                                            out.discrete_edited = true;
                                                        }
                                                        if let Some(vca_name) = track.vca.and_then(|id| {
                                                            vcas.iter().find(|(v, _)| *v == id)
                                                        }) {
                                                            theme::caption(ui, &format!("VCA: {}", vca_name.1));
                                                        }
                                                        if let Some(choice) = chosen {
                                                            let changed = match choice {
                                                                OutputChoice::Master => {
                                                                    let changed = track
                                                                        .output_bus
                                                                        .is_some()
                                                                        || track
                                                                            .hardware_output
                                                                            .is_some();
                                                                    track.output_bus = None;
                                                                    track.hardware_output =
                                                                        None;
                                                                    changed
                                                                }
                                                                OutputChoice::Bus(id) => {
                                                                    let changed = track
                                                                        .output_bus
                                                                        != Some(id)
                                                                        || track
                                                                            .hardware_output
                                                                            .is_some();
                                                                    track.output_bus = Some(id);
                                                                    track.hardware_output =
                                                                        None;
                                                                    changed
                                                                }
                                                                OutputChoice::Hardware(pair) => {
                                                                    let changed = track
                                                                        .hardware_output
                                                                        != Some(pair)
                                                                        || track
                                                                            .output_bus
                                                                            .is_some();
                                                                    track.output_bus = None;
                                                                    track.hardware_output =
                                                                        Some(pair);
                                                                    changed
                                                                }
                                                            };
                                                            if changed {
                                                                routing_changed = true;
                                                                out.discrete_edited = true;
                                                            }
                                                        }
                                                    }
                                                    if routing_changed {
                                                        let (
                                                            kind,
                                                            output_bus,
                                                            hardware_output,
                                                            sends,
                                                        ) = track.routing();
                                                        out.commands.push(Command::SetTrackRouting {
                                                            track_id: track.id,
                                                            kind,
                                                            output_bus,
                                                            hardware_output,
                                                            sends: Box::new(sends),
                                                        });
                                                    }
                                                }
                                                let used = ui.cursor().top() - content_top;
                                                let overhead = used - fader_h;
                                                measured_overhead = Some(
                                                    measured_overhead.map_or(overhead, |m| m.max(overhead)),
                                                );
                                            });
                                        });
                                    // Any press inside a strip (fader, pan, buttons) selects
                                    // its track, so the inspector follows what you touch.
                                    let strip_rect = strip.response.rect;
                                    self.strip_drop_rects
                                        .push((track.id, strip_rect.intersect(ui.clip_rect())));
                                    if reveal_track == Some(track.id) {
                                        // Reveal the new fader without moving the page underneath
                                        // the pointer when Reduce Motion is enabled.
                                        let animation = if crate::motion::reduced(ui.ctx()) {
                                            egui::style::ScrollAnimation::none()
                                        } else {
                                            ui.style().scroll_animation
                                        };
                                        ui.scroll_to_rect_animation(strip_rect, Some(egui::Align::Min), animation);
                                    }
                                    if ui.input(|i| {
                                        i.pointer.any_pressed()
                                            && i.pointer
                                                .press_origin()
                                                .is_some_and(|p| strip_rect.contains(p))
                                    }) && ui.rect_contains_pointer(strip_rect)
                                    {
                                        *selected_track_id = Some(track.id);
                                    }
                                }

                                if project.tracks.len() < MAX_TRACKS || can_add_return {
                                    // One slim full-height `+` rail replaces the floating
                                    // add buttons; its menu offers every creation action.
                                    let rail_h = (strip_h - 18.0).max(190.0);
                                    let (rect, resp) =
                                        ui.allocate_exact_size(egui::vec2(36.0, rail_h), egui::Sense::click());
                                    resp.widget_info(|| {
                                        egui::WidgetInfo::labeled(egui::Role::Button, true, "Add")
                                    });
                                    let resp = resp.on_hover_text(crate::CommandId::AddTrack.hint(ui.ctx(),"Add a track, reverb return, or delay return"));
                                    let hovered = resp.hovered();
                                    let painter = ui.painter();
                                    painter.rect_filled(
                                        rect,
                                        8.0,
                                        if hovered { palette::BG3 } else { palette::BG2 },
                                    );
                                    painter.rect_stroke(
                                        rect,
                                        8.0,
                                        egui::Stroke::new(
                                            1.0,
                                            if hovered {
                                                role::ACCENT.gamma_multiply(0.7)
                                            } else {
                                                // Solid slate outline so the rail stays
                                                // discoverable against the dark strips.
                                                theme::palette::STRIP_BORDER
                                            },
                                        ),
                                        egui::StrokeKind::Inside,
                                    );
                                    let ink = if hovered { palette::TEXT } else { palette::TEXT_MUTED };
                                    theme::paint_icon(
                                        painter,
                                        Icon::Plus,
                                        rect.center(),
                                        18.0,
                                        ink,
                                    );
                                    egui::Popup::menu(&resp).show(|ui| {
                                        ui.set_min_width(190.0);
                                        let can_track = project.tracks.len() < MAX_TRACKS;
                                        if ui
                                            .add_enabled(
                                                can_track,
                                                egui::Button::new(
                                                    egui::RichText::new("New Track").color(
                                                        if can_track {
                                                            palette::TEXT
                                                        } else {
                                                            palette::TEXT_FAINT
                                                        },
                                                    ),
                                                ),
                                            )
                                            .on_hover_text(crate::CommandId::AddTrack.hint(ui.ctx(),"Add a track"))
                                            .clicked()
                                        {
                                            let (id, cmd) = crate::append_track(project);
                                            out.commands.push(cmd);
                                            *selected_track_id = Some(id);
                                            out.discrete_edited = true;
                                            ui.close();
                                        }
                                        if ui
                                            .add_enabled(
                                                can_add_return,
                                                egui::Button::new(
                                                    egui::RichText::new("Reverb Return").color(
                                                        if can_add_return {
                                                            palette::TEXT
                                                        } else {
                                                            palette::TEXT_FAINT
                                                        },
                                                    ),
                                                ),
                                            )
                                            .on_hover_text("Add a return track with a 100 % wet reverb; feed it with each track's send")
                                            .clicked()
                                        {
                                            out.add_return = Some(false);
                                            ui.close();
                                        }
                                        if ui
                                            .add_enabled(
                                                can_add_return,
                                                egui::Button::new(
                                                    egui::RichText::new("Delay Return").color(
                                                        if can_add_return {
                                                            palette::TEXT
                                                        } else {
                                                            palette::TEXT_FAINT
                                                        },
                                                    ),
                                                ),
                                            )
                                            .on_hover_text("Add a return track with a 100 % wet delay; feed it with each track's send")
                                            .clicked()
                                        {
                                            out.add_return = Some(true);
                                            ui.close();
                                        }
                                        let can_group = groups.len() < daw_core::MAX_GROUPS
                                            && project.tracks.len() < MAX_TRACKS;
                                        if ui
                                            .add_enabled(
                                                can_group,
                                                egui::Button::new(
                                                    egui::RichText::new("Group Bus").color(
                                                        if can_group {
                                                            palette::TEXT
                                                        } else {
                                                            palette::TEXT_FAINT
                                                        },
                                                    ),
                                                ),
                                            )
                                            .on_hover_text(
                                                "Add a submix bus; route tracks into it with their Output menu",
                                            )
                                            .clicked()
                                        {
                                            out.add_group = true;
                                            ui.close();
                                        }
                                    });
                                }
                            });
                        });
                },
            );

            if let Some((track_id, armed)) = arm_request {
                crate::recording::set_track_armed(project, track_id, armed);
            }
            if let Some((track_id, alt)) = mute_request {
                out.commands.extend(crate::click_mute(project, track_id, alt));
                out.discrete_edited = true;
            }
            if let Some((track_id, alt)) = solo_request {
                out.commands.extend(crate::click_solo(project, track_id, alt));
                out.discrete_edited = true;
            }
            if let Some((track_id, to)) = move_request
                && project.move_track(track_id, to)
            {
                out.discrete_edited = true;
            }
            // FX remove/move/copy are deferred to the app shell, which
            // snapshots live CLAP state before mutating (see main.rs).
            out.fx_remove_request = fx_remove_request;
            out.fx_drop_request = fx_drop_request;
            if (measured_head - head_h).abs() > 0.5 {
                ui.ctx()
                    .data_mut(|d| d.insert_temp(head_id, measured_head));
                ui.ctx().request_repaint();
            }
            if let Some(overhead) = measured_overhead {
                let slot = &mut self.strip_overhead[usize::from(show_fx)];
                if slot.is_none_or(|old| (old - overhead).abs() > 0.5) {
                    *slot = Some(overhead);
                    ui.ctx().request_repaint();
                }
            }

            ui.separator();

            // Pinned Master Bus Strip (right). The MASTER micro-heading sits on the
            // same row as TRACKS so the sections line up.
            ui.vertical(|ui| {
            ui.label(theme::micro_heading("Master"));
            ui.add_space(2.0);
            let master_frame = egui::Frame::new()
                .fill(palette::BG2)
                .stroke(egui::Stroke::new(
                    1.0,
                    theme::palette::MASTER_EDGE,
                ))
                .corner_radius(4.0)
                .inner_margin(egui::Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.vertical(|ui| {
                        ui.set_width(master_strip_w - 22.0);
                        ui.set_max_width(master_strip_w - 22.0);
                        ui.spacing_mut().slider_width = 66.0;
                        ui.set_min_height((strip_h - 14.0).max(190.0));
                        egui::ScrollArea::vertical()
                            .id_salt("mixer_master_scroll")
                            .max_height((strip_h - 24.0).max(170.0))
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                let content_top = ui.cursor().top();
                                let pk = self.master_meter.peak_l.max(self.master_meter.peak_r);
                                let peak_text = format!("{} dBFS", format_peak_db(pk));
                                let lufs_text = format_lufs(self.loudness_integrated);
                                let lufs_tip = format!(
                                    "Integrated loudness (BS.1770 gated, resets on play)\nShort-term (3 s): {}\nMomentary (400 ms): {}",
                                    format_lufs(self.loudness_short_term),
                                    format_lufs(self.loudness_momentary)
                                );
                                ui.horizontal(|ui| {
                                    ui.label(theme::heading("Master"));
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        ui.label(
                                            egui::RichText::new(peak_text)
                                                .small()
                                                .monospace()
                                                .color(if self.master_meter.clipped {
                                                    theme::meter::HIGH
                                                } else {
                                                    theme::role::DISPLAY
                                                }),
                                        );
                                    });
                                });

                                // Integrated loudness readout (hover for M/S readings).
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new(&lufs_text)
                                            .small()
                                            .monospace()
                                            .color(theme::role::DISPLAY),
                                    )
                                    .on_hover_text(&lufs_tip);
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            ui.label(
                                                egui::RichText::new("LOUDNESS")
                                                    .small()
                                                    .color(theme::palette::TEXT_MUTED),
                                            );
                                        },
                                    );
                                });

                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    ui.add_space(12.0);
                                    ui.style_mut().spacing.slider_width = master_fader_h;
                                    let mut position = gain_to_fader(project.master_volume);
                                    let master_vol_auto =
                                        project.master_volume_automation.is_active();
                                    let master_live_pos = master_vol_auto
                                        .then(|| {
                                            project
                                                .master_volume_automation
                                                .value_at(self.playhead_tick)
                                        })
                                        .flatten()
                                        .map(gain_to_fader);
                                    let mv_resp =
                                        volume_slider_live(ui, &mut position, true, master_live_pos);
                                    if mv_resp.changed() {
                                        project.master_volume = fader_to_gain(position);
                                    }
                                    paint_fader(
                                        ui,
                                        mv_resp.rect,
                                        position,
                                        master_vol_auto,
                                        master_live_pos,
                                        mv_resp.hovered() || mv_resp.dragged(),
                                    );
                                    if mv_resp.double_clicked() {
                                        project.master_volume = 1.0;
                                        out.commands.push(Command::SetMasterVolume(1.0));
                                    } else if mv_resp.changed() {
                                        out.commands
                                            .push(Command::SetMasterVolume(project.master_volume));
                                    }
                                    track_continuous_undo(
                                        &mv_resp,
                                        &mut out.gesture_active,
                                        &mut out.discrete_edited,
                                    );
                                    let master_held = mv_resp.dragged()
                                        || (mv_resp.is_pointer_button_down_on()
                                            && ui.input(|i| i.pointer.primary_down()));
                                    if master_held {
                                        out.auto_write = Some((
                                            daw_core::MASTER_BUS_ID,
                                            crate::auto_write::AutoLaneKind::Volume,
                                            project.master_volume,
                                        ));
                                    }
                                    if self.midi_learn_mode {
                                        let target = daw_core::MidiLearnTarget::MasterVolume;
                                        crate::midi_learn::paint_learn_overlay(
                                            ui,
                                            mv_resp.rect,
                                            self.midi_learn_target.as_ref() == Some(&target),
                                            badge_for(&target),
                                        );
                                        if mv_resp.clicked() {
                                            out.learn_target = Some(target);
                                        }
                                    }
                                    mv_resp.context_menu(|ui| {
                                        if ui.button("Automate Master Volume").clicked() {
                                            out.open_auto_lane = Some((
                                                daw_core::MASTER_BUS_ID,
                                                crate::timeline::AutoParam::Volume,
                                            ));
                                            ui.close();
                                        }
                                        if ui.button("MIDI Learn Master Volume").clicked() {
                                            out.learn_target =
                                                Some(daw_core::MidiLearnTarget::MasterVolume);
                                            ui.close();
                                        }
                                        if ui.button("Open Master in Device Chain").clicked() {
                                            out.select_master_devices = true;
                                            ui.close();
                                        }
                                        if ui.button("Reset to 0.0 dB").clicked() {
                                            project.master_volume = 1.0;
                                            out.commands.push(Command::SetMasterVolume(1.0));
                                            out.discrete_edited = true;
                                            ui.close();
                                        }
                                    });

                                    ui.add_space(34.0);
                                    draw_vertical_stereo_meter(
                                        ui,
                                        &mut self.master_meter,
                                        egui::vec2(28.0, master_fader_h),
                                    );
                                });

                                let mut db = gain_to_db(project.master_volume);
                                let db_value = theme::value_box_sized(
                                    ui,
                                    egui::vec2(
                                        theme::VALUE_WIDTH,
                                        ui.spacing().interact_size.y,
                                    ),
                                    db_drag_value(&mut db),
                                )
                                    .on_hover_text("Drag or type a level in dB (\"-inf\" for silence)");
                                let master_vol_auto =
                                    project.master_volume_automation.is_active();
                                if master_vol_auto {
                                    ui.painter().rect_stroke(
                                        db_value.rect,
                                        2.0,
                                        egui::Stroke::new(
                                            1.0,
                                            theme::role::AUTO_VOLUME,
                                        ),
                                        egui::StrokeKind::Outside,
                                    );
                                }
                                if db_value.changed() {
                                    project.master_volume = db_to_gain(db);
                                    out.commands.push(Command::SetMasterVolume(project.master_volume));
                                }
                                track_continuous_undo(
                                    &db_value,
                                    &mut out.gesture_active,
                                    &mut out.discrete_edited,
                                );
                                let master_db_held = db_value.dragged()
                                    || (db_value.is_pointer_button_down_on()
                                        && ui.input(|i| i.pointer.primary_down()));
                                if master_db_held {
                                    out.auto_write = Some((
                                        daw_core::MASTER_BUS_ID,
                                        crate::auto_write::AutoLaneKind::Volume,
                                        project.master_volume,
                                    ));
                                }
                                if self.midi_learn_mode {
                                    let target = daw_core::MidiLearnTarget::MasterVolume;
                                    crate::midi_learn::paint_learn_overlay(
                                        ui,
                                        db_value.rect,
                                        self.midi_learn_target.as_ref() == Some(&target),
                                        badge_for(&target),
                                    );
                                    if db_value.clicked() {
                                        out.learn_target = Some(target);
                                    }
                                }
                                db_value.context_menu(|ui| {
                                    if ui.button("Automate Master Volume").clicked() {
                                        out.open_auto_lane = Some((
                                            daw_core::MASTER_BUS_ID,
                                            crate::timeline::AutoParam::Volume,
                                        ));
                                        ui.close();
                                    }
                                    if ui.button("MIDI Learn Master Volume").clicked() {
                                        out.learn_target =
                                            Some(daw_core::MidiLearnTarget::MasterVolume);
                                        ui.close();
                                    }
                                    if ui.button("Open Master in Device Chain").clicked() {
                                        out.select_master_devices = true;
                                        ui.close();
                                    }
                                    if ui.button("Reset to 0.0 dB").clicked() {
                                        project.master_volume = 1.0;
                                        out.commands.push(Command::SetMasterVolume(1.0));
                                        out.discrete_edited = true;
                                        ui.close();
                                    }
                                    ui.separator();
                                    ui.horizontal(|ui| {
                                        ui.label("Automation");
                                        if crate::auto_write::automation_mode_picker(
                                            ui,
                                            "master_auto_mode",
                                            &mut project.master_automation_mode,
                                            self.global_auto_mode,
                                        ) {
                                            out.discrete_edited = true;
                                        }
                                    });
                                });
                                if let Some(mode) = project.master_automation_mode {
                                    ui.label(
                                        egui::RichText::new(format!(
                                            "Auto {}",
                                            crate::auto_write::automation_mode_label(mode)
                                        ))
                                        .size(10.0)
                                        .color(theme::palette::TEXT_FAINT),
                                    )
                                    .on_hover_text(
                                        "Master automation mode overrides the toolbar \
                                         (right-click the master level to change)",
                                    );
                                }

                                // Master mono compatibility check.
                                if ui
                                    .add(
                                        Button::new("Mono")
                                            .small()
                                            .min_width(master_strip_w - 30.0)
                                            .toggled(project.master_mono, role::MONITOR, OnStyle::Tint)
                                            .tooltip("Mono check: collapse the master bus to mono (L = R)"),
                                    )
                                    .clicked()
                                {
                                    project.master_mono = !project.master_mono;
                                    out.commands
                                        .push(Command::SetMasterMono(project.master_mono));
                                    out.discrete_edited = true;
                                }

                                if show_fx {
                                    ui.separator();

                                    // One-click master Delay / Reverb: adds the
                                    // built-in plug-in to the master rack (they
                                    // replaced the old fixed switches).
                                    let rack_has_room =
                                        project.master_effects.len() < daw_core::MAX_TRACK_EFFECTS;
                                    ui.horizontal(|ui| {
                                        for (label, plugin_id, name, tip) in [
                                            (
                                                "Delay",
                                                daw_core::BUILTIN_DELAY_ID,
                                                "OverDAW Delay",
                                                "Add a stereo delay to the master bus",
                                            ),
                                            (
                                                "Reverb",
                                                daw_core::BUILTIN_REVERB_ID,
                                                "OverDAW Reverb",
                                                "Add a room reverb to the master bus",
                                            ),
                                        ] {
                                            if ui
                                                .add_enabled(
                                                    rack_has_room,
                                                    Button::new(label)
                                                        .with_icon(theme::Icon::Plus)
                                                        .small()
                                                        .tooltip(tip),
                                                )
                                                .clicked()
                                            {
                                                out.master_fx_add_request =
                                                    Some(daw_core::ClapPluginConfig {
                                                        bundle_path: daw_core::BUILTIN_CLAP_BUNDLE
                                                            .to_owned(),
                                                        plugin_id: plugin_id.to_owned(),
                                                        plugin_name: name.to_owned(),
                                                        ..Default::default()
                                                    });
                                            }
                                        }
                                    });

                                    // Master-bus CLAP inserts: same add/bypass/
                                    // parameters/remove pattern as track inserts.
                                    ui.add_space(4.0);
                                    ui.label(theme::micro_heading("Master Plug-ins"));
                                    let mut remove_index: Option<usize> = None;
                                    for (index, cfg) in project.master_effects.iter_mut().enumerate() {
                                        let fx_role =
                                            daw_engine::clap_host::ClapPluginRole::Effect(index as u8);
                                        let name = if cfg.plugin_name.is_empty() {
                                            cfg.plugin_id.clone()
                                        } else {
                                            cfg.plugin_name.clone()
                                        };
                                        ui.horizontal(|ui| {
                                            if ui
                                                .add(
                                                    Button::new(if cfg.bypassed { "Bypassed" } else { "Active" })
                                                        .small()
                                                        .toggled(
                                                            !cfg.bypassed,
                                                            role::ACCENT,
                                                            OnStyle::Tint,
                                                        )
                                                        .tooltip("Pass audio through without this plug-in"),
                                                )
                                                .clicked()
                                            {
                                                out.master_fx_bypass_request = Some(index);
                                            }
                                            ui.label(
                                                egui::RichText::new(name)
                                                    .size(12.0)
                                                    .color(palette::TEXT_MUTED),
                                            );
                                        });
                                        ui.horizontal(|ui| {
                                            let (win_instance, has_window, window_open) =
                                                master_windows.get(index).copied().unwrap_or((0, false, false));
                                            if ui
                                                .add_enabled(
                                                    has_window,
                                                    Button::new("Window")
                                                        .with_icon(Icon::Window)
                                                        .small()
                                                        .toggled(window_open, role::ACCENT, OnStyle::Tint),
                                                )
                                                .on_hover_text("Show or hide the plug-in's own editor window")
                                                .on_disabled_hover_text("Native window unavailable. Use Parameters…")
                                                .clicked()
                                                && win_instance != 0
                                            {
                                                out.toggle_master_window = Some((
                                                    win_instance,
                                                    format!(
                                                        "{} — Master (Insert {})",
                                                        if cfg.plugin_name.is_empty() {
                                                            &cfg.plugin_id
                                                        } else {
                                                            &cfg.plugin_name
                                                        },
                                                        index + 1
                                                    ),
                                                ));
                                            }
                                            if ui
                                                .add(Button::new("Parameters…").small())
                                                .on_hover_text("Edit this plug-in's parameters as sliders")
                                                .clicked()
                                            {
                                                out.open_master_editor = Some(fx_role);
                                            }
                                            if ui
                                                .add(
                                                    Button::icon(Icon::Close)
                                                        .small()
                                                        .kind(theme::Kind::Ghost)
                                                        .tooltip("Remove this master effect"),
                                                )
                                                .clicked()
                                            {
                                                remove_index = Some(index);
                                            }
                                        });
                                    }
                                    if let Some(index) = remove_index {
                                        out.master_fx_remove_request = Some(index);
                                    }
                                    if project.master_effects.len() < daw_core::MAX_TRACK_EFFECTS {
                                        let add_resp = theme::dashed_button(ui, "Add Master Effect…");
                                        let mut picked: Option<daw_core::ClapPluginConfig> = None;
                                        egui::Popup::menu(&add_resp).show(|ui| {
                                            ui.set_min_width(220.0);
                                            let mut any = false;
                                            for plugin in discovered.iter().filter(|p| p.is_effect) {
                                                any = true;
                                                if ui
                                                    .selectable_label(false, &plugin.name)
                                                    .on_hover_text(
                                                        if daw_engine::clap_host::is_builtin_bundle(
                                                            &plugin.path,
                                                        ) {
                                                            format!(
                                                                "Built into OverDAW. {}",
                                                                plugin
                                                                    .description
                                                                    .as_deref()
                                                                    .unwrap_or_default()
                                                            )
                                                        } else {
                                                            plugin.path.display().to_string()
                                                        },
                                                    )
                                                    .clicked()
                                                {
                                                    picked = Some(daw_core::ClapPluginConfig {
                                                        isolated: plugin.default_isolation(),
                                                        bundle_path: plugin
                                                            .path
                                                            .to_string_lossy()
                                                            .into_owned(),
                                                        plugin_id: plugin.id.clone(),
                                                        plugin_name: plugin.name.clone(),
                                                        ..Default::default()
                                                    });
                                                    ui.close();
                                                }
                                            }
                                            if !any {
                                                ui.weak(
                                                    "No effects listed. Scan in the Inspector to search the plug-in folders.",
                                                );
                                            }
                                        });
                                        if let Some(config) = picked {
                                            out.master_fx_add_request = Some(config);
                                        }
                                    }
                                }
                                let overhead = ui.cursor().top() - content_top - master_fader_h;
                                let slot = &mut self.master_overhead[usize::from(show_fx)];
                                if slot.is_none_or(|old| (old - overhead).abs() > 0.5) {
                                    *slot = Some(overhead);
                                    ui.ctx().request_repaint();
                                }
                            });
                    });
                });
            self.strip_drop_rects.push((
                daw_core::MASTER_BUS_ID,
                master_frame.response.rect.intersect(ui.clip_rect()),
            ));
            });
        });

        out
    }
}

/// Pan slider with a live automation ghost when `live_pan` is active.
pub(crate) fn pan_slider_live(
    ui: &mut egui::Ui,
    pan: &mut f32,
    live_pan: Option<f32>,
) -> egui::Response {
    let mut slider = theme::Slider::bipolar(pan, -1.0..=1.0)
        .reset(0.0)
        .label("Pan");
    if let Some(live) = live_pan {
        slider = slider
            .automation(Some(theme::role::AUTO_PAN))
            .live_value(Some(live));
    }
    ui.add(slider)
}

/// Volume slider with a live automation ghost when `live_position` is active.
pub(crate) fn volume_slider_live(
    ui: &mut egui::Ui,
    position: &mut f32,
    vertical: bool,
    live_position: Option<f32>,
) -> egui::Response {
    let mut slider = theme::Slider::new(position, 0.0..=1.0)
        .reset(gain_to_fader(1.0))
        .label("Volume");
    // Vertical strip faders carry their own dB scale (see `paint_fader`); the
    // slider's two-sided unity tick would collide with its "0" label.
    if !vertical {
        slider = slider.tick(gain_to_fader(1.0));
    }
    if let Some(live) = live_position {
        slider = slider
            .automation(Some(theme::role::AUTO_VOLUME))
            .live_value(Some(live));
    }
    if vertical {
        slider = slider.vertical();
    }
    ui.add(slider)
        .on_hover_text("Double-click to reset to 0 dB")
}

/// Volume controls accept both dragging and a double click to reset to unity.
pub(crate) fn volume_slider(
    ui: &mut egui::Ui,
    position: &mut f32,
    vertical: bool,
) -> egui::Response {
    let mut slider = theme::Slider::new(position, 0.0..=1.0)
        .reset(gain_to_fader(1.0))
        .label("Volume");
    if vertical {
        slider = slider.vertical();
    } else {
        slider = slider.tick(gain_to_fader(1.0));
    }
    ui.add(slider)
        .on_hover_text("Double-click to reset to 0 dB")
}

/// Two-row strip parameter: label + recessed value box on row 1, a full-width
/// themed slider on row 2. Keeps long names and values from colliding.
#[allow(clippy::too_many_arguments)]
pub(crate) fn slider_2row<F, P>(
    ui: &mut egui::Ui,
    label: &str,
    value: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    logarithmic: bool,
    reset: Option<f32>,
    format: F,
    parser: P,
) -> egui::Response
where
    F: Fn(f64, std::ops::RangeInclusive<usize>) -> String + Send + Sync + 'static,
    P: Fn(&str) -> Option<f64> + Send + Sync + 'static,
{
    let speed = f64::from((*range.end() - *range.start()).abs()) / 300.0;
    ui.vertical(|ui| {
        let value_resp = ui
            .horizontal(|ui| {
                theme::caption(ui, label);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    theme::value_box_sized(
                        ui,
                        egui::vec2(theme::VALUE_WIDTH, ui.spacing().interact_size.y),
                        egui::DragValue::new(value)
                            .range(range.clone())
                            .speed(speed)
                            .custom_formatter(format)
                            .custom_parser(parser),
                    )
                })
            })
            .inner
            .inner;
        let mut slider = theme::Slider::new(value, range)
            .logarithmic(logarithmic)
            .width(ui.available_width())
            .label(label);
        if let Some(reset) = reset {
            slider = slider.reset(reset);
        }
        let slider_resp = ui.add(slider);
        // Live-value readout: the value box (cutoff Hz, send %, …) is lit
        // while its slider is hovered or being dragged.
        if slider_resp.hovered() || slider_resp.dragged() {
            ui.painter().rect_stroke(
                value_resp.rect,
                2.0,
                egui::Stroke::new(1.0, role::ACCENT),
                egui::StrokeKind::Outside,
            );
        }
        value_resp.union(slider_resp)
    })
    .inner
}

/// Percentage strip parameter (see [`slider_2row`]).
pub(crate) fn percent_slider_2row(
    ui: &mut egui::Ui,
    label: &str,
    value: &mut f32,
    max: f32,
    reset: Option<f32>,
) -> egui::Response {
    slider_2row(
        ui,
        label,
        value,
        0.0..=max,
        false,
        reset,
        |v, _| theme::format_unit(v, theme::Unit::Percent),
        |t| theme::parse_unit(t, theme::Unit::Percent),
    )
}

fn compact_send_row(
    ui: &mut egui::Ui,
    name: &str,
    level: &mut f32,
    pre_fader: Option<&mut bool>,
    width: f32,
    live_level: Option<f32>,
) -> (egui::Response, bool) {
    let mut pre_toggled = false;
    let bar_w = if pre_fader.is_some() {
        (width - 42.0).max(52.0)
    } else {
        width
    };
    let resp = ui
        .horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 3.0;
            let (rect, resp) =
                ui.allocate_exact_size(egui::vec2(bar_w, 18.0), egui::Sense::click_and_drag());
            if resp.double_clicked() {
                *level = 0.0;
            } else if resp.dragged()
                && let Some(pos) = resp.interact_pointer_pos()
            {
                *level = ((pos.x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0);
            }
            let painter = ui.painter_at(rect);
            painter.rect_filled(rect, 3.0, palette::BG0);
            if *level > 0.001 {
                let fill = egui::Rect::from_min_size(
                    rect.min,
                    egui::vec2(rect.width() * level.clamp(0.0, 1.0), rect.height()),
                );
                let color = if pre_fader.as_deref().copied().unwrap_or(false) {
                    role::MONITOR.gamma_multiply(0.55)
                } else {
                    role::ACCENT.gamma_multiply(0.55)
                };
                painter.rect_filled(fill, 3.0, color);
            }
            painter.rect_stroke(
                rect,
                3.0,
                egui::Stroke::new(
                    1.0,
                    if resp.hovered() || resp.dragged() {
                        role::ACCENT
                    } else {
                        palette::BORDER
                    },
                ),
                egui::StrokeKind::Inside,
            );
            // Live automation ghost tick on the send bar.
            if let Some(live) = live_level {
                let lx = rect.left() + rect.width() * live.clamp(0.0, 1.0);
                painter.line_segment(
                    [egui::pos2(lx, rect.top()), egui::pos2(lx, rect.bottom())],
                    egui::Stroke::new(2.0, theme::role::AUTO_VOLUME),
                );
            }
            let label = format!("{name} {:.0}%", *level * 100.0);
            painter.text(
                egui::pos2(rect.left() + 5.0, rect.center().y),
                egui::Align2::LEFT_CENTER,
                label,
                egui::FontId::proportional(10.0),
                if *level > 0.001 {
                    palette::TEXT
                } else {
                    palette::TEXT_FAINT
                },
            );
            if let Some(pre) = pre_fader {
                let lbl = if *pre { "Pre" } else { "Post" };
                if ui
                    .add(
                        Button::new(lbl)
                            .small()
                            .min_width(36.0)
                            .toggled(*pre, role::MONITOR, OnStyle::Tint)
                            .tooltip(if *pre {
                                "Pre-fader send (click for post-fader)"
                            } else {
                                "Post-fader send (click for pre-fader)"
                            }),
                    )
                    .clicked()
                {
                    *pre = !*pre;
                    pre_toggled = true;
                }
            }
            resp
        })
        .inner;
    (resp, pre_toggled)
}

/// Decorate the themed fader: lit fill below the thumb, a matte cap, and dB
/// scale ticks in the gap between the trough and the stereo meter.
fn paint_fader(
    ui: &egui::Ui,
    rect: egui::Rect,
    position: f32,
    automated: bool,
    live_position: Option<f32>,
    hovered: bool,
) {
    // The themed vertical slider's thumb travels with a 7 px inset (half its
    // 14 px along-throw size); mirror that here.
    let travel = rect.y_range().shrink(7.0).flipped();
    let x = rect.center().x;
    let y = egui::lerp(travel, position.clamp(0.0, 1.0));
    let painter = ui.painter();
    // Calm lit fill from the bottom of the trough up to the thumb.
    if travel.max - y > 1.0 {
        let fill =
            egui::Rect::from_min_max(egui::pos2(x - 2.0, y), egui::pos2(x + 2.0, travel.max));
        painter.rect_filled(fill, 2.0, role::ACCENT.gamma_multiply(0.75));
    }
    // Scale: notches across the trough, labels clear of them on the right.
    // A free-standing stub beside a label read as a second minus ("- -6").
    let tick_x0 = x - 5.0;
    let tick_x1 = x + 5.0;
    let mut last_label_y = f32::NEG_INFINITY;
    for db in [0.0_f32, -6.0, -12.0, -24.0, -48.0] {
        let ty = egui::lerp(travel, level_position(db));
        painter.line_segment(
            [egui::pos2(tick_x0, ty), egui::pos2(tick_x1, ty)],
            egui::Stroke::new(1.0, palette::TEXT_FAINT),
        );
        if ty - last_label_y >= 13.0 {
            last_label_y = ty;
            painter.text(
                egui::pos2(x + 12.0, ty),
                egui::Align2::LEFT_CENTER,
                format!("{}", db as i32),
                egui::FontId::monospace(10.0),
                palette::TEXT_MUTED,
            );
        }
    }
    // Matte dark-slate cap (22x12) with a centered grip line.
    let cap = egui::Rect::from_center_size(egui::pos2(x, y), egui::vec2(22.0, 12.0));
    let cap_fill = if hovered {
        theme::mix(palette::BG3, palette::BG4, 0.65)
    } else {
        palette::BG3
    };
    painter.rect_filled(cap, 3.0, cap_fill);
    painter.rect_stroke(
        cap,
        3.0,
        egui::Stroke::new(1.0, palette::BORDER_STRONG),
        egui::StrokeKind::Inside,
    );
    if automated {
        painter.rect_stroke(
            cap,
            3.0,
            egui::Stroke::new(1.5, theme::role::AUTO_VOLUME),
            egui::StrokeKind::Outside,
        );
    }
    painter.line_segment(
        [
            egui::pos2(cap.left() + 3.0, y),
            egui::pos2(cap.right() - 3.0, y),
        ],
        egui::Stroke::new(1.5, palette::BG0),
    );
    // Live automation ghost: where the lane is driving the fader right now.
    if let Some(live) = live_position {
        let ly = egui::lerp(travel, live.clamp(0.0, 1.0));
        painter.line_segment(
            [egui::pos2(x - 12.0, ly), egui::pos2(x + 12.0, ly)],
            egui::Stroke::new(2.0, theme::role::AUTO_VOLUME),
        );
        painter.circle_filled(egui::pos2(x, ly), 3.2, theme::role::AUTO_VOLUME);
    }
}

fn draw_vertical_stereo_meter(ui: &mut egui::Ui, meter: &mut StereoMeterState, size: egui::Vec2) {
    let (full, resp) =
        ui.allocate_exact_size(size + egui::vec2(METER_SCALE_W, 0.0), egui::Sense::click());
    resp.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::Role::Meter,
            true,
            "Level meter (click to clear the clip light)",
        )
    });
    let rect = egui::Rect::from_min_size(full.min, size);
    if resp.clicked() && meter.clipped {
        meter.clipped = false;
    }
    if meter.clipped {
        resp.on_hover_text("Clipping detected — click meter to reset");
    }

    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 3.0, theme::palette::WELL);

    // The columns share the fader's travel (7 px insets, same dB taper), so a
    // meter reading lines up with the fader position and scale beside it. The
    // clip light covers the last couple of dB above 0.
    let meter_top = rect.top() + 7.0;
    let col_w = ((rect.width() - 6.0) * 0.5).max(4.0);
    for (idx, (amp, hold)) in [(meter.peak_l, meter.hold_l), (meter.peak_r, meter.hold_r)]
        .into_iter()
        .enumerate()
    {
        let x0 = rect.left() + 2.0 + (idx as f32) * (col_w + 2.0);
        let col_rect = egui::Rect::from_min_max(
            egui::pos2(x0, meter_top),
            egui::pos2(x0 + col_w, rect.bottom() - 7.0),
        );
        if !col_rect.is_positive() {
            continue;
        }
        painter.rect_filled(col_rect, 1.5, theme::palette::WELL_RAISED);

        paint_zoned_level(&painter, col_rect, amp, true);

        if idx == 1 {
            paint_meter_scale(ui, col_rect, rect.left(), rect.right());
        }

        // Peak-hold horizontal tick.
        let hold_norm = gain_to_fader(hold);
        if hold_norm > 0.01 {
            let hold_y = (col_rect.bottom() - col_rect.height() * hold_norm)
                .clamp(col_rect.top() + 1.0, col_rect.bottom() - 1.0);
            let hold_color = if hold >= 0.97 {
                theme::meter::HOLD_HOT
            } else {
                theme::meter::HOLD
            };
            painter.line_segment(
                [
                    egui::pos2(col_rect.left(), hold_y),
                    egui::pos2(col_rect.right(), hold_y),
                ],
                egui::Stroke::new(2.0, hold_color),
            );
        }
    }
    // Top persistent clipping indicator bar.
    let clip_h = 15.0_f32;
    let clip_rect = egui::Rect::from_min_max(
        egui::pos2(rect.left() + 2.0, rect.top() + 2.0),
        egui::pos2(rect.right() - 2.0, rect.top() + 2.0 + clip_h),
    );
    painter.rect_filled(
        clip_rect,
        1.5,
        if meter.clipped {
            theme::meter::CLIP
        } else {
            theme::palette::WELL_RAISED
        },
    );
    if meter.clipped {
        painter.text(
            clip_rect.center(),
            egui::Align2::CENTER_CENTER,
            "CLIP",
            egui::FontId::monospace(11.0),
            theme::palette::HIGHLIGHT,
        );
    }
}

/// Highest fader / typed level. Kept under the engine's 1.5x (~+3.5 dB) volume clamp.
const MAX_DB: f32 = 3.5;
/// Lowest finite level; anything at or below it is silence ("-inf").
const MIN_DB: f32 = -60.0;
/// Width reserved to the right of a meter for its dB scale.
const METER_SCALE_W: f32 = 28.0;

pub(crate) fn gain_to_db(gain: f32) -> f32 {
    if gain <= db_to_gain(MIN_DB + 0.05) {
        MIN_DB
    } else if gain >= db_to_gain(MAX_DB) {
        // A log/pow round trip can undershoot by an ulp, magnified by
        // the square-root taper at the top of the fader.
        MAX_DB
    } else {
        (20.0 * gain.log10()).clamp(MIN_DB, MAX_DB)
    }
}

pub(crate) fn db_to_gain(db: f32) -> f32 {
    if db <= MIN_DB {
        0.0
    } else {
        10_f32.powf(db.min(MAX_DB) / 20.0)
    }
}

/// Fader taper: position `0..=1` to dB on a square curve, so the top of the throw (where
/// mixing happens) gets most of the travel. 0 dB sits at ~77%, -6 dB at ~61%, -20 dB at ~39%.
pub(crate) fn fader_to_gain(position: f32) -> f32 {
    let from_top = 1.0 - position.clamp(0.0, 1.0);
    db_to_gain(MAX_DB - (MAX_DB - MIN_DB) * from_top * from_top)
}

pub(crate) fn gain_to_fader(gain: f32) -> f32 {
    let db = gain_to_db(gain);
    1.0 - ((MAX_DB - db) / (MAX_DB - MIN_DB)).max(0.0).sqrt()
}

/// "-3.2 dB" / "-inf dB".
pub(crate) fn format_db(gain: f32) -> String {
    let db = gain_to_db(gain);
    if db <= MIN_DB {
        "-inf dB".to_owned()
    } else {
        format!("{db:+.1} dB")
    }
}

pub(crate) fn db_drag_value(db: &mut f32) -> egui::DragValue<'_> {
    egui::DragValue::new(db)
        .range(MIN_DB..=MAX_DB)
        .speed(0.1)
        .custom_formatter(|value, _| {
            if value <= f64::from(MIN_DB) {
                "-inf dB".to_owned()
            } else {
                format!("{value:+.1} dB")
            }
        })
        .custom_parser(parse_db)
}

pub(crate) fn parse_db(text: &str) -> Option<f64> {
    let text = text
        .trim()
        .trim_end_matches("dB")
        .trim_end_matches("db")
        .trim();
    if text.eq_ignore_ascii_case("-inf") || text.eq_ignore_ascii_case("inf") {
        return Some(f64::from(MIN_DB));
    }
    text.parse::<f64>().ok()
}

/// Pan as a percentage (`-100..=100`) shown as L / C / R.
pub(crate) fn pan_drag_value(percent: &mut f32) -> egui::DragValue<'_> {
    egui::DragValue::new(percent)
        .range(-100.0..=100.0)
        .speed(0.5)
        .custom_formatter(|value, _| format_pan(value as f32 / 100.0))
        .custom_parser(parse_pan)
}

fn parse_pan(text: &str) -> Option<f64> {
    let text = text.trim().to_ascii_uppercase();
    if text == "C" || text.is_empty() {
        return Some(0.0);
    }
    let (sign, digits) = match text.chars().next()? {
        'L' => (-1.0, &text[1..]),
        'R' => (1.0, &text[1..]),
        _ => (1.0, text.as_str()),
    };
    digits.trim().parse::<f64>().ok().map(|v| sign * v)
}

/// dB labels beside a meter column, on the fader's dB taper (see [`level_position`]).
fn paint_meter_scale(ui: &egui::Ui, column: egui::Rect, meter_left: f32, x: f32) {
    let painter = ui.painter();
    let mut last_label_y = f32::NEG_INFINITY;
    for db in [0.0_f32, -6.0, -12.0, -24.0, -48.0] {
        let y = column.bottom() - column.height() * level_position(db);
        // Faint line across both meter columns rather than a stub beside the label,
        // which read as an extra minus sign ("--6").
        painter.line_segment(
            [egui::pos2(meter_left, y), egui::pos2(x, y)],
            egui::Stroke::new(1.0, theme::alpha(theme::palette::SCRIM, 150)),
        );
        if y - last_label_y < 13.0 {
            continue;
        }
        last_label_y = y;
        painter.text(
            egui::pos2(x + 4.0, y),
            egui::Align2::LEFT_CENTER,
            format!("{}", db as i32),
            egui::FontId::monospace(10.0),
            palette::TEXT_MUTED,
        );
    }
}

pub(crate) fn format_pan(pan: f32) -> String {
    let pct = (pan.clamp(-1.0, 1.0) * 100.0).round() as i32;
    if pct.abs() <= 1 {
        "C".to_owned()
    } else if pct < 0 {
        format!("L{}", -pct)
    } else {
        format!("R{pct}")
    }
}

fn format_peak_db(amp: f32) -> String {
    // Silence reads as "-inf", matching the faders, instead of a made-up floor.
    if amp <= 1e-5 {
        " -inf".to_owned()
    } else {
        format!("{:>5.1}", 20.0 * amp.log10())
    }
}

/// Formats a BS.1770 loudness reading; silence (below the −70 gate) reads `-∞`.
fn format_lufs(value: Option<f32>) -> String {
    match value {
        Some(v) if v.is_finite() && v > -70.0 => format!("{v:.1} LUFS"),
        _ => "-∞ LUFS".to_owned(),
    }
}

/// Meter zones on the fader's dB scale: (top of zone in dB, lit color).
const METER_ZONES: [(f32, egui::Color32); 3] = [
    (-12.0, theme::meter::LOW),
    (-3.0, theme::meter::MID),
    (MAX_DB, theme::meter::HIGH),
];

/// Where a level sits on every fader, meter and scale, from 0 (silence) to 1
/// (`MAX_DB`). One taper for all of them, so a meter at -12 dB lines up with a
/// fader set to -12 dB and with the -12 mark of either scale.
pub(crate) fn level_position(db: f32) -> f32 {
    gain_to_fader(db_to_gain(db))
}

/// Paints a level meter whose fill keeps fixed green / amber / red zones (below -12 dB,
/// -12 to -3 dB, above -3 dB), so headroom reads at a glance. Unlit zones show faintly.
/// `vertical` meters fill bottom-up, horizontal ones left to right.
/// A compact plug-in slot on a strip: a small caption and the plug-in's name.
fn plugin_slot(
    ui: &mut egui::Ui,
    width: f32,
    caption: &str,
    name: &str,
    empty: bool,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, 18.0), egui::Sense::click());
    resp.widget_info(|| {
        egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{caption}: {name}"))
    });
    let painter = ui.painter();
    painter.rect(
        rect,
        3.0,
        if resp.hovered() {
            palette::BG3
        } else {
            palette::BG0
        },
        egui::Stroke::new(1.0, theme::palette::STRIP_BORDER),
        egui::StrokeKind::Inside,
    );
    painter.text(
        egui::pos2(rect.left() + 5.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        caption,
        egui::FontId::proportional(10.0),
        palette::TEXT_FAINT,
    );
    // Ellipsize before the status dot at the right edge instead of cutting a
    // letter in half.
    let color = if empty {
        palette::TEXT_FAINT
    } else {
        palette::TEXT_MUTED
    };
    let mut job = egui::text::LayoutJob::simple_singleline(
        strip_plugin_name(name).to_owned(),
        egui::FontId::proportional(11.0),
        color,
    );
    job.wrap = egui::text::TextWrapping::truncate_at_width((rect.width() - 48.0).max(12.0));
    let galley = ui.painter().layout_job(job);
    painter.galley(
        egui::pos2(rect.left() + 34.0, rect.center().y - galley.size().y / 2.0),
        galley,
        color,
    );
    painter.circle_filled(
        egui::pos2(rect.right() - 8.0, rect.center().y),
        2.5,
        if empty { palette::BG4 } else { role::ONLINE },
    );
    resp
}

/// Plug-in name for a narrow mixer strip: built-ins drop the "OverDAW " vendor
/// prefix every one of them shares ("OverDAW Reverb" -> "Reverb").
fn strip_plugin_name(name: &str) -> &str {
    name.strip_prefix("OverDAW ")
        .filter(|rest| !rest.is_empty())
        .unwrap_or(name)
}

pub(crate) fn paint_zoned_level(
    painter: &egui::Painter,
    rect: egui::Rect,
    amp: f32,
    vertical: bool,
) {
    let level = gain_to_fader(amp);
    let span = |from: f32, to: f32| {
        if vertical {
            egui::Rect::from_min_max(
                egui::pos2(rect.left(), rect.bottom() - rect.height() * to),
                egui::pos2(rect.right(), rect.bottom() - rect.height() * from),
            )
        } else {
            egui::Rect::from_min_max(
                egui::pos2(rect.left() + rect.width() * from, rect.top()),
                egui::pos2(rect.left() + rect.width() * to, rect.bottom()),
            )
        }
    };
    let mut from = 0.0_f32;
    for (top_db, color) in METER_ZONES {
        let to = level_position(top_db);
        painter.rect_filled(span(from, to), 0.0, color.gamma_multiply(0.12));
        if level > from {
            painter.rect_filled(span(from, level.min(to)), 0.0, color);
        }
        from = to;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meters_and_faders_share_one_db_scale() {
        for db in [-48.0_f32, -24.0, -12.0, -6.0, 0.0, 3.0] {
            assert!((level_position(db) - gain_to_fader(db_to_gain(db))).abs() < 1e-6);
        }
        assert_eq!(level_position(MIN_DB), 0.0);
        assert_eq!(level_position(MAX_DB), 1.0);
        assert_eq!(gain_to_fader(fader_to_gain(1.0)), 1.0);
        assert_eq!(level_position(MAX_DB + 6.0), 1.0);
        // Zones climb in order and the last one reaches the top of the scale.
        let tops: Vec<f32> = METER_ZONES
            .iter()
            .map(|(db, _)| level_position(*db))
            .collect();
        assert!(tops.windows(2).all(|w| w[0] < w[1]));
        assert!((tops[2] - 1.0).abs() < 1e-6);
    }

    #[test]
    fn strip_names_drop_only_the_shared_builtin_prefix() {
        assert_eq!(strip_plugin_name("OverDAW Reverb"), "Reverb");
        assert_eq!(strip_plugin_name("OverDAW EQ +2"), "EQ +2");
        assert_eq!(strip_plugin_name("Surge XT"), "Surge XT");
        // Never strip a name down to nothing.
        assert_eq!(strip_plugin_name("OverDAW "), "OverDAW ");
    }

    #[test]
    fn hardware_output_choices_cover_device_pairs_and_keep_missing_routes_visible() {
        assert_eq!(hardware_output_choices(1, None), vec![0]);
        assert_eq!(hardware_output_choices(4, None), vec![0, 1, 2, 3]);
        assert_eq!(
            hardware_output_choices(2, Some(5)),
            vec![0, 1, 5],
            "a saved route beyond the active device stays selectable/visible"
        );
        assert_eq!(
            hardware_output_choices(99, None).len(),
            daw_core::MAX_OUTPUT_PAIRS
        );
        assert_eq!(hardware_output_label(0), "Out 1/2");
        assert_eq!(hardware_output_label(7), "Out 15/16");
    }

    #[test]
    fn mixer_output_menu_routes_a_track_to_a_hardware_pair() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        ctx.enable_accesskit();
        let mut project = crate::empty_project();
        let track_id = project.tracks[0].id;
        let mut selected = Some(track_id);
        let mut mixer = MixerView {
            available_output_pairs: 4,
            ..Default::default()
        };
        let mut frame = |events| {
            let mut changes = MixerOutput::default();
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1200.0, 1400.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| {
                    changes = mixer.ui(ui, &mut project, &mut selected, false, &[], &[], &[]);
                },
            );
            output.textures_delta.clear();
            (output, changes)
        };
        let center_of = |output: &egui::FullOutput, label: &str| {
            output
                .platform_output
                .accesskit_update
                .as_ref()?
                .nodes
                .iter()
                .find(|(_, node)| node.label() == Some(label) && node.bounds().is_some())
                .and_then(|(_, node)| node.bounds())
                .map(|rect| {
                    egui::pos2(
                        ((rect.x0 + rect.x1) / 2.0) as f32,
                        ((rect.y0 + rect.y1) / 2.0) as f32,
                    )
                })
        };
        let click = |pos: egui::Pos2, pressed: bool| {
            vec![egui::Event::PointerButton {
                pos,
                pressed,
                button: egui::PointerButton::Primary,
                modifiers: egui::Modifiers::NONE,
            }]
        };
        let (output, _) = frame(vec![]);
        let button = center_of(&output, "Output: Master").expect("output dropdown");
        frame(vec![egui::Event::PointerMoved(button)]);
        frame(click(button, true));
        frame(vec![egui::Event::PointerMoved(button)]);
        frame(click(button, false));
        let (output, _) = frame(vec![]);
        let choice = center_of(&output, "Out 3/4").expect("hardware output pair in the open menu");
        frame(vec![egui::Event::PointerMoved(choice)]);
        frame(click(choice, true));
        frame(vec![egui::Event::PointerMoved(choice)]);
        let (output, result) = frame(click(choice, false));
        let (_, result) = if result.commands.is_empty() {
            let (_, after) = frame(vec![]);
            (output, after)
        } else {
            (output, result)
        };
        let track = project.track(track_id).unwrap();
        assert_eq!(track.hardware_output, Some(1));
        assert_eq!(track.output_bus, None);
        assert!(result.commands.iter().any(|cmd| matches!(
            cmd,
            Command::SetTrackRouting {
                track_id: id,
                hardware_output: Some(1),
                ..
            } if *id == track_id
        )));
    }

    #[test]
    fn fader_taper_round_trips_and_puts_unity_high_on_the_throw() {
        for gain in [0.05_f32, 0.25, 0.5, 1.0, 1.4] {
            let back = fader_to_gain(gain_to_fader(gain));
            assert!((back - gain).abs() < 1e-3, "{gain} -> {back}");
        }
        let unity = gain_to_fader(1.0);
        assert!((0.74..0.8).contains(&unity), "{unity}");
        assert_eq!(fader_to_gain(0.0), 0.0);
        assert!((gain_to_db(fader_to_gain(1.0)) - MAX_DB).abs() < 1e-3);
        // Half the travel is no longer near-silence: the midpoint is about -12 dB.
        let mid = gain_to_db(fader_to_gain(0.5));
        assert!((-14.0..-10.0).contains(&mid), "{mid}");
    }

    #[test]
    fn double_click_track_fader_sets_unity_and_sends_volume() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        ctx.enable_accesskit();
        let mut project = crate::empty_project();
        let track_id = project.tracks[0].id;
        let mut selected = Some(track_id);
        let mut mixer = MixerView::default();
        let mut frame = |events| {
            let mut changes = MixerOutput::default();
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(960.0, 680.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| {
                    changes = mixer.ui(ui, &mut project, &mut selected, false, &[], &[], &[]);
                },
            );
            output.textures_delta.clear();
            (output, changes)
        };
        let nodes = frame(vec![])
            .0
            .platform_output
            .accesskit_update
            .unwrap()
            .nodes;
        let bounds = nodes
            .iter()
            .filter(|(_, node)| node.role() == egui::Role::Slider)
            .filter_map(|(_, node)| node.bounds())
            .filter(|r| r.height() > r.width())
            .min_by(|a, b| a.x0.total_cmp(&b.x0))
            .unwrap();
        let pos = egui::pos2(
            ((bounds.x0 + bounds.x1) / 2.0) as f32,
            ((bounds.y0 + bounds.y1) / 2.0) as f32,
        );
        frame(vec![egui::Event::PointerMoved(pos)]);
        let click = |pressed| {
            vec![egui::Event::PointerButton {
                pos,
                pressed,
                button: egui::PointerButton::Primary,
                modifiers: egui::Modifiers::NONE,
            }]
        };
        frame(click(true));
        frame(click(false));
        frame(click(true));
        let (_, result) = frame(click(false));
        assert!(
            result.commands.iter().any(|cmd| matches!(cmd,
            Command::SetTrackVolume { track_id: id, volume } if *id == track_id && *volume == 1.0))
        );
        assert_eq!(project.tracks[0].volume, 1.0);
    }

    #[test]
    fn typed_levels_and_pan_parse() {
        assert_eq!(parse_db("-6 dB"), Some(-6.0));
        assert_eq!(parse_db("+1.5"), Some(1.5));
        assert_eq!(parse_db("-inf"), Some(f64::from(MIN_DB)));
        assert_eq!(db_to_gain(MIN_DB), 0.0);
        assert_eq!(gain_to_db(0.0), MIN_DB);
        assert_eq!(parse_pan("L40"), Some(-40.0));
        assert_eq!(parse_pan("r 25"), Some(25.0));
        assert_eq!(parse_pan("C"), Some(0.0));
        assert_eq!(parse_pan("-10"), Some(-10.0));
        assert_eq!(parse_pan("x"), None);
    }

    #[test]
    fn cross_track_fx_move_refuses_full_destination_without_losing_source() {
        // Regression test (audit #11 / test #4): capacity is verified
        // before the source insert is removed.
        let mut app = crate::DawApp::new();
        let src = app.project.tracks[0].id;
        let dst = app.project.add_track("Dest").unwrap();
        app.project
            .track_mut(src)
            .unwrap()
            .clap_effects
            .push(daw_core::ClapPluginConfig::default());
        for _ in 0..daw_core::MAX_TRACK_EFFECTS {
            app.project
                .track_mut(dst)
                .unwrap()
                .clap_effects
                .push(daw_core::ClapPluginConfig::default());
        }
        assert!(!app.apply_fx_drop(src, 0, dst, 0, false));
        assert_eq!(
            app.project.track(src).unwrap().clap_effects.len(),
            1,
            "source insert must survive a refused move"
        );
        assert_eq!(
            app.project.track(dst).unwrap().clap_effects.len(),
            daw_core::MAX_TRACK_EFFECTS
        );
        // And a move with room still works.
        app.project.track_mut(dst).unwrap().clap_effects.pop();
        assert!(app.apply_fx_drop(src, 0, dst, 0, false));
        assert_eq!(app.project.track(src).unwrap().clap_effects.len(), 0);
        assert_eq!(
            app.project.track(dst).unwrap().clap_effects.len(),
            daw_core::MAX_TRACK_EFFECTS
        );
    }

    #[test]
    fn frozen_track_insert_bypass_clicks_do_nothing() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        ctx.enable_accesskit();
        let mut project = crate::empty_project();
        let track_id = project.tracks[0].id;
        let clip = project
            .add_audio_clip(track_id, "Src", "s.wav", 0, 1_920)
            .unwrap();
        let frozen_src = project.audio_clip(track_id, clip).unwrap().clone();
        let track = project.track_mut(track_id).unwrap();
        track.frozen = Some(frozen_src);
        track.clap_effects = vec![daw_core::ClapPluginConfig {
            plugin_id: "test.fx".to_owned(),
            ..Default::default()
        }];
        let mut selected = Some(track_id);
        let mut mixer = MixerView::default();
        let mut frame = |events| {
            let mut changes = MixerOutput::default();
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(960.0, 680.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| {
                    changes = mixer.ui(ui, &mut project, &mut selected, false, &[], &[], &[]);
                },
            );
            output.textures_delta.clear();
            (output, changes)
        };
        let nodes = frame(vec![])
            .0
            .platform_output
            .accesskit_update
            .unwrap()
            .nodes;
        let buttons: Vec<egui::Pos2> = nodes
            .iter()
            .filter(|(_, node)| node.role() == egui::Role::Button)
            .filter_map(|(_, node)| node.bounds())
            .map(|r| egui::pos2(((r.x0 + r.x1) / 2.0) as f32, ((r.y0 + r.y1) / 2.0) as f32))
            .collect();
        assert!(!buttons.is_empty());
        for pos in buttons {
            frame(vec![egui::Event::PointerMoved(pos)]);
            let click = |pressed| {
                vec![egui::Event::PointerButton {
                    pos,
                    pressed,
                    button: egui::PointerButton::Primary,
                    modifiers: egui::Modifiers::NONE,
                }]
            };
            frame(click(true));
            let (_, out) = frame(click(false));
            assert!(
                !out.effects_changed
                    && out.fx_remove_request.is_none()
                    && out.fx_drop_request.is_none(),
                "frozen rack must not emit insert edits"
            );
        }
        assert!(
            !project.tracks[0].clap_effects[0].bypassed,
            "frozen insert bypass stays unchanged"
        );
    }
}
