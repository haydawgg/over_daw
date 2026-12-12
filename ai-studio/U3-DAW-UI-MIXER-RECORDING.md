# OverDAW AI Studio context - daw-ui: mixer, device chain, inspector, recording and settings

Generated: 2026-12-11 21:56
Repository: https://github.com/haydawgg/over_daw.git
Commit: 1fd465d (main)
Working tree: modified tracked files (packs contain the working tree)

Contents (11 files):
- `crates/daw-ui/src/mixer.rs` (3029 lines, 170.7 KB)
- `crates/daw-ui/src/device_chain.rs` (3241 lines, 135.7 KB)
- `crates/daw-ui/src/track_inspector.rs` (1227 lines, 63.4 KB)
- `crates/daw-ui/src/recording.rs` (5139 lines, 193.7 KB)
- `crates/daw-ui/src/recording_journal.rs` (1585 lines, 65.3 KB)
- `crates/daw-ui/src/audio_settings.rs` (606 lines, 30.0 KB)
- `crates/daw-ui/src/sample_browser.rs` (847 lines, 33.6 KB)
- `crates/daw-ui/src/spectrum.rs` (391 lines, 13.8 KB)
- `crates/daw-ui/src/tuner.rs` (327 lines, 10.8 KB)
- `crates/daw-ui/src/engine_commands.rs` (373 lines, 11.7 KB)
- `crates/daw-ui/src/midi_input.rs` (153 lines, 5.6 KB)

Every file is verbatim. It starts after a `### FILE` heading and a four-backtick fence, and ends at the matching fence.

---

### FILE `crates/daw-ui/src/mixer.rs` (3029 lines, 170.7 KB)

````rust
//! Multi-track Mixer view with vertical channel strips, volume faders with 0 dB unity mark,
//! pan sliders, click-free Mute/Solo toggles, per-track low-pass filter, master delay,
//! and stereo peak meters with peak hold and persistent clipping indicators.

use std::collections::HashMap;

use daw_core::{Command, MAX_TRACKS, Project, TelemetrySnapshot};
use eframe::egui;

use crate::theme::{self, Button, Icon, OnStyle, palette, role};

const PEAK_HOLD_SECS: f32 = 1.2;
const CLIP_THRESHOLD: f32 = 0.999;

/// Commands and undo-tracking signals returned by [`MixerView::ui`].
#[derive(Debug, Default)]
pub struct MixerOutput {
    pub commands: Vec<Command>,
    pub gesture_active: bool,
    pub discrete_edited: bool,
    /// A plug-in slot was clicked: show the inspector, where plug-ins are chosen.
    pub show_inspector: bool,
    /// Track to copy below itself.
    pub duplicate_track_id: Option<u64>,
    pub track_render_action: Option<crate::track_render::TrackRenderAction>,
    /// Add a return track: `Some(true)` for a delay, `Some(false)` for a reverb.
    pub add_return: Option<bool>,
    /// Add a group (submix) bus track.
    pub add_group: bool,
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
    hold_timer_l: f32,
    hold_timer_r: f32,
    clipped: bool,
}

impl StereoMeterState {
    fn decay(&mut self, dt_secs: f32) {
        let peak_decay = (-dt_secs / 0.12).exp();
        self.peak_l *= peak_decay;
        self.peak_r *= peak_decay;

        let hold_decay = (-dt_secs / 0.45).exp();
        if self.hold_timer_l > 0.0 {
            self.hold_timer_l = (self.hold_timer_l - dt_secs).max(0.0);
        } else {
            self.hold_l = (self.hold_l * hold_decay).max(self.peak_l);
        }
        if self.hold_timer_r > 0.0 {
            self.hold_timer_r = (self.hold_timer_r - dt_secs).max(0.0);
        } else {
            self.hold_r = (self.hold_r * hold_decay).max(self.peak_r);
        }
    }

    fn push(&mut self, left: f32, right: f32) {
        if left >= self.peak_l {
            self.peak_l = left;
        }
        if right >= self.peak_r {
            self.peak_r = right;
        }
        if left >= self.hold_l {
            self.hold_l = left;
            self.hold_timer_l = PEAK_HOLD_SECS;
        }
        if right >= self.hold_r {
            self.hold_r = right;
            self.hold_timer_r = PEAK_HOLD_SECS;
        }
        if left >= CLIP_THRESHOLD || right >= CLIP_THRESHOLD {
            self.clipped = true;
        }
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
    /// Measured height of everything in a track strip except the fader, indexed by
    /// `show_fx`. A guess drifts whenever a control or font changes and clips the
    /// strip's bottom controls, so it is measured from the last frame instead.
    strip_overhead: [Option<f32>; 2],
    /// Same measurement for the master strip, whose effects section is taller.
    master_overhead: [Option<f32>; 2],
    /// Inline strip rename: `(track_id, draft, focus already requested)`.
    renaming: Option<(u64, String, bool)>,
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
    /// Whether a strip's name is being edited inline.
    pub fn is_renaming(&self) -> bool {
        self.renaming.is_some()
    }

    /// Updates decayed per-track and master stereo peak meters, peak hold, and clip latches.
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

        if compact || any_clipped {
            ui.horizontal(|ui| {
                if compact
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
            });
            ui.add_space(4.0);
        }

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
        let mut measured_overhead: Option<f32> = None;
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
        // Like arming, these touch other tracks and run after the strip loop.
        let mut fx_remove_request: Option<(u64, usize)> = None;
        let mut fx_drop_request: Option<(u64, usize, u64, usize, bool)> = None;
        let mut mute_request: Option<(u64, bool)> = None;
        let mut solo_request: Option<(u64, bool)> = None;
        let mut move_request: Option<(u64, usize)> = None;

        // Faders: no trailing fill (a filled rail reads like a level meter).
        ui.visuals_mut().slider_trailing_fill = false;
        ui.horizontal_top(|ui| {
            let tracks_avail_w = (ui.available_width() - master_strip_w - 16.0).max(150.0);

            ui.allocate_ui_with_layout(
                egui::vec2(tracks_avail_w, strip_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.label(theme::micro_heading("Tracks"));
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
                                                egui::Color32::from_rgb(44, 50, 62)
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
                                                ui.painter().rect_filled(
                                                    bar_rect,
                                                    2.0,
                                                    if audible { accent } else { accent.gamma_multiply(0.3) },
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
                                                                .on_hover_text("Click to select · double-click to rename");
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
                                                                        egui::Button::new("Duplicate Track")
                                                                            .shortcut_text(crate::duplicate_track_shortcut(ui.ctx())),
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
                                                                        pname.chars()
                                                                            .take(14)
                                                                            .collect::<String>(),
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
                                                    }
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
                                                            egui::Stroke::new(1.0, egui::Color32::from_rgb(120, 214, 255)),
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
                                                                .tooltip("Record arm: MIDI recording and live input go to this track"),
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
                                                                .tooltip("Input monitoring: hear live MIDI through this track"),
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
                                                        egui::Stroke::new(1.0, egui::Color32::from_rgb(255, 196, 96)),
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
                                                            ui.spacing_mut().slider_width = 52.0;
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
                                                if !returns.is_empty() || !groups.is_empty() {
                                                    let mut routing_changed = false;
                                                    let track_outputs = output_choices
                                                        .iter()
                                                        .find(|(id, _)| *id == track.id)
                                                        .map(|(_, choices)| choices.as_slice())
                                                        .unwrap_or(&[]);
                                                    // Only draw the separator when the
                                                    // routing section renders something:
                                                    // an output picker (choices exist or
                                                    // a bus is already assigned) or at
                                                    // least one allowed send. A lone
                                                    // Return/Group strip has neither.
                                                    let has_sends = !track.is_return()
                                                        && returns.iter().any(|(return_id, _)| {
                                                            send_choices
                                                                .iter()
                                                                .find(|(id, _)| *id == track.id)
                                                                .is_none_or(|(_, allowed)| {
                                                                    allowed.contains(return_id)
                                                                })
                                                        });
                                                    if !track_outputs.is_empty()
                                                        || track.output_bus.is_some()
                                                        || has_sends
                                                    {
                                                        ui.separator();
                                                    }
                                                    if !track_outputs.is_empty()
                                                        || track.output_bus.is_some()
                                                    {
                                                        let current = track
                                                            .output_bus
                                                            .and_then(|gid| {
                                                                track_outputs
                                                                    .iter()
                                                                    .find(|(id, _)| *id == gid)
                                                                    .map(|(_, name)| name.clone())
                                                            })
                                                            .unwrap_or_else(|| "Master".to_owned());
                                                        let mut chosen: Option<Option<u64>> =
                                                            None;
                                                        theme::Dropdown::new(
                                                            format!("mixer_output_{}", track.id),
                                                            format!("Output: {current}"),
                                                        )
                                                        .small()
                                                        .width(118.0)
                                                        .tooltip(
                                                            "Send this track's output to the Master bus, a group bus, or a return bus",
                                                        )
                                                        .show(ui, |ui| {
                                                            if ui
                                                                .selectable_label(
                                                                    track.output_bus.is_none(),
                                                                    "Master",
                                                                )
                                                                .clicked()
                                                            {
                                                                chosen = Some(None);
                                                                ui.close();
                                                            }
                                                            for (gid, gname) in track_outputs {
                                                                if ui
                                                                    .selectable_label(
                                                                        track.output_bus
                                                                            == Some(*gid),
                                                                        gname,
                                                                    )
                                                                    .clicked()
                                                                {
                                                                    chosen = Some(Some(*gid));
                                                                    ui.close();
                                                                }
                                                            }
                                                        });
                                                        if let Some(new_bus) = chosen
                                                            && track.output_bus != new_bus
                                                        {
                                                            track.output_bus = new_bus;
                                                            routing_changed = true;
                                                            out.discrete_edited = true;
                                                        }
                                                    }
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
                                                                routing_changed = true;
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
                                                    if routing_changed {
                                                        let (kind, output_bus, sends) =
                                                            track.routing();
                                                        out.commands.push(Command::SetTrackRouting {
                                                            track_id: track.id,
                                                            kind,
                                                            output_bus,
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
                                    let resp = resp.on_hover_text(format!(
                                        "Add a track, reverb return, or delay return ({})",
                                        crate::clipboard::shortcut_text(ui.ctx(), egui::Key::T)
                                    ));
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
                                                egui::Color32::from_rgb(44, 50, 62)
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
                                            .on_hover_text(format!(
                                                "Add a track ({})",
                                                crate::clipboard::shortcut_text(ui.ctx(), egui::Key::T)
                                            ))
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
            egui::Frame::new()
                .fill(palette::BG2)
                .stroke(egui::Stroke::new(
                    1.0,
                    egui::Color32::from_rgb(76, 118, 162),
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
                                                    egui::Color32::from_rgb(245, 96, 96)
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
                                            egui::Color32::from_rgb(255, 196, 96),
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
                                });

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
                                                .on_disabled_hover_text("This plug-in has no editor window; use Parameters… instead")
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
                                                    "No effects listed. Scan in the Inspector to search the CLAP folders.",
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
        .tick(gain_to_fader(1.0))
        .reset(gain_to_fader(1.0))
        .label("Volume");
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
        .tick(gain_to_fader(1.0))
        .reset(gain_to_fader(1.0))
        .label("Volume");
    if vertical {
        slider = slider.vertical();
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
        (width - 28.0).max(52.0)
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
                let lbl = if *pre { "P" } else { "F" };
                if ui
                    .add(
                        Button::new(lbl)
                            .small()
                            .min_width(22.0)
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
    // Scale ticks between fader and meter (not over the trough).
    let tick_x0 = x + 7.0;
    let tick_x1 = x + 10.0;
    let mut last_label_y = f32::NEG_INFINITY;
    for db in [0.0_f32, -6.0, -12.0, -24.0, -48.0] {
        let ty = egui::lerp(travel, gain_to_fader(db_to_gain(db)));
        painter.line_segment(
            [egui::pos2(tick_x0, ty), egui::pos2(tick_x1, ty)],
            egui::Stroke::new(1.0, palette::TEXT_FAINT),
        );
        if ty - last_label_y >= 13.0 {
            last_label_y = ty;
            painter.text(
                egui::pos2(tick_x1 + 6.0, ty),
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
            egui::Stroke::new(1.5, egui::Color32::from_rgb(255, 196, 96)),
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
    painter.rect_filled(rect, 3.0, egui::Color32::from_rgb(16, 20, 26));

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
            egui::Color32::from_rgb(238, 62, 62)
        } else {
            egui::Color32::from_rgb(32, 37, 46)
        },
    );
    if meter.clipped {
        painter.text(
            clip_rect.center(),
            egui::Align2::CENTER_CENTER,
            "CLIP",
            egui::FontId::monospace(11.0),
            egui::Color32::WHITE,
        );
    }

    let meter_top = clip_rect.bottom() + 2.0;
    let col_w = ((rect.width() - 6.0) * 0.5).max(4.0);
    for (idx, (amp, hold)) in [(meter.peak_l, meter.hold_l), (meter.peak_r, meter.hold_r)]
        .into_iter()
        .enumerate()
    {
        let x0 = rect.left() + 2.0 + (idx as f32) * (col_w + 2.0);
        let col_rect = egui::Rect::from_min_max(
            egui::pos2(x0, meter_top),
            egui::pos2(x0 + col_w, rect.bottom() - 2.0),
        );
        if !col_rect.is_positive() {
            continue;
        }
        painter.rect_filled(col_rect, 1.5, egui::Color32::from_rgb(28, 33, 42));

        let amp_to_norm = |a: f32| {
            let db = if a > 1e-5 { 20.0 * a.log10() } else { -60.0 };
            ((db + 60.0) / 60.0).clamp(0.0, 1.0)
        };
        paint_zoned_level(&painter, col_rect, amp, true);

        if idx == 1 {
            paint_meter_scale(ui, col_rect, rect.left(), rect.right());
        }

        // Peak-hold horizontal tick.
        let hold_norm = amp_to_norm(hold);
        if hold_norm > 0.01 {
            let hold_y = (col_rect.bottom() - col_rect.height() * hold_norm)
                .clamp(col_rect.top() + 1.0, col_rect.bottom() - 1.0);
            let hold_color = if hold >= 0.97 {
                egui::Color32::from_rgb(255, 110, 110)
            } else {
                egui::Color32::from_rgb(220, 238, 255)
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

fn parse_db(text: &str) -> Option<f64> {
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

/// dB labels beside a meter column using the meter's `-60..0 dB` mapping.
fn paint_meter_scale(ui: &egui::Ui, column: egui::Rect, meter_left: f32, x: f32) {
    let painter = ui.painter();
    let mut last_label_y = f32::NEG_INFINITY;
    for db in [0.0_f32, -6.0, -12.0, -24.0, -48.0] {
        let y = column.bottom() - column.height() * ((db + 60.0) / 60.0);
        // Faint line across both meter columns rather than a stub beside the label,
        // which read as an extra minus sign ("--6").
        painter.line_segment(
            [egui::pos2(meter_left, y), egui::pos2(x, y)],
            egui::Stroke::new(1.0, egui::Color32::from_rgba_unmultiplied(8, 10, 14, 150)),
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

/// Meter zones on the `-60..0 dB` scale: (top of zone in dB, lit color).
const METER_ZONES: [(f32, egui::Color32); 3] = [
    (-12.0, egui::Color32::from_rgb(88, 212, 130)),
    (-3.0, egui::Color32::from_rgb(245, 188, 66)),
    (0.0, egui::Color32::from_rgb(235, 78, 78)),
];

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
        egui::Stroke::new(1.0, egui::Color32::from_rgb(44, 50, 62)),
        egui::StrokeKind::Inside,
    );
    painter.text(
        egui::pos2(rect.left() + 5.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        caption,
        egui::FontId::proportional(9.0),
        palette::TEXT_FAINT,
    );
    // Leave clean clearance for the status dot at the right edge.
    let name_clip = egui::Rect::from_min_max(
        egui::pos2(rect.left() + 30.0, rect.top()),
        egui::pos2(rect.right() - 12.0, rect.bottom()),
    );
    painter.with_clip_rect(name_clip).text(
        egui::pos2(rect.left() + 34.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        name,
        egui::FontId::proportional(11.0),
        if empty {
            palette::TEXT_FAINT
        } else {
            palette::TEXT_MUTED
        },
    );
    painter.circle_filled(
        egui::pos2(rect.right() - 8.0, rect.center().y),
        2.5,
        if empty { palette::BG4 } else { role::ONLINE },
    );
    resp
}

pub(crate) fn paint_zoned_level(
    painter: &egui::Painter,
    rect: egui::Rect,
    amp: f32,
    vertical: bool,
) {
    let db = if amp > 1e-5 {
        20.0 * amp.log10()
    } else {
        -60.0
    };
    let level = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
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
        let to = (top_db + 60.0) / 60.0;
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
````

### FILE `crates/daw-ui/src/device_chain.rs` (3241 lines, 135.7 KB)

````rust
//! Bottom horizontal device chain: the selected track's signal flow as a
//! row of cards ([Instrument] → [Track Filter] → [Insert 1] → … → [+ Add FX]),
//! with bespoke egui faces for the built-in plug-ins and compact parameter
//! sliders for everything else.

use std::collections::HashMap;

use daw_core::{ClapPluginConfig, Command, MAX_TRACK_EFFECTS};
use daw_engine::ClapParamInfo;
use daw_engine::clap_host::{ClapPluginRole, ClapTrackCommand, DrumPadMeta};
use eframe::egui;

use crate::DawApp;
use crate::clap_ui::plugin_label;
use crate::theme::{self, Button, Icon, Kind, OnStyle, role};

#[derive(Default)]
pub(crate) struct DeviceChainState {
    /// `(instance_id, fetched_at, params)` throttled parameter listings.
    pub(crate) param_cache: HashMap<u64, (f64, Vec<ClapParamInfo>)>,
    /// Latest meter reading per instance (gain-reduction dB or drum bitmask).
    meters: HashMap<u64, f32>,
    /// Sampler waveform peaks cache: `(instance_id, blob_len, hash) -> peaks`.
    sampler_peaks: HashMap<u64, SamplerPeakCache>,
    /// Drum-rack pad headers cache, keyed by the state blob allocation.
    drum_rack_metas: HashMap<u64, DrumRackMetaCache>,
    /// Drum-rack pad waveform peaks cache: `(instance_id) -> (weak, blob_len, pad, peaks)`.
    drum_pad_peaks: HashMap<u64, DrumPadPeakCache>,
    /// Currently inspected drum-rack pad (0..16).
    pub(crate) selected_drum_pad: usize,
    /// Pad under a sample-browser drag: `(track_id, pad_index)`.
    pub(crate) drum_rack_pad_drop: Option<(u64, usize)>,
    /// Uncommitted pad edits while a control is dragged.
    drum_pad_draft: Option<(u64, usize, daw_engine::clap_host::DrumPadMeta)>,
    /// EQ handle being dragged: `(track_id, effect role, handle_index)`,
    /// locked at grab time so the band cannot switch mid-drag and two EQs
    /// on one track cannot cross-drag.
    eq_drag: Option<(u64, ClapPluginRole, usize)>,
    /// Selected-track spectrum drawn behind EQ curves.
    pub(crate) spectrum: crate::spectrum::SpectrumAnalyzer,
    /// Rolling gain-reduction history per compressor/limiter instance.
    gr_history: HashMap<u64, std::collections::VecDeque<f32>>,
    /// Last GR sample time (UI seconds) per instance, throttling to ~30 Hz.
    gr_last_sample: HashMap<u64, f64>,
}

/// `(blob identity, blob_len, peaks)`. Identity is the `Arc` allocation
/// itself, so a cache hit is O(1) (no byte-wise hash of multi-MB sample
/// blobs on every repaint) and never pins an old sample buffer alive.
type SamplerPeakCache = (std::sync::Weak<[u8]>, usize, Vec<(f32, f32)>);
/// `(blob identity, blob_len, pad_index, peaks)`.
type DrumPadPeakCache = (std::sync::Weak<[u8]>, usize, usize, Vec<(f32, f32)>);
type DrumRackMetaCache = (
    std::sync::Weak<[u8]>,
    usize,
    Box<[daw_engine::clap_host::DrumPadMeta; daw_plugins::PAD_COUNT]>,
);

/// One-click built-in synth patch preset (waveform + ADSR + gain + filter).
struct SynthCardPreset {
    name: &'static str,
    waveform: daw_core::Waveform,
    attack_secs: f32,
    decay_secs: f32,
    sustain_level: f32,
    release_secs: f32,
    gain: f32,
    filter: daw_core::FilterParams,
}

const SYNTH_CARD_PRESETS: [SynthCardPreset; 6] = [
    SynthCardPreset {
        name: "Lead Saw",
        waveform: daw_core::Waveform::Saw,
        attack_secs: 0.002,
        decay_secs: 0.08,
        sustain_level: 0.8,
        release_secs: 0.12,
        gain: 0.3,
        filter: daw_core::FilterParams {
            enabled: true,
            cutoff_hz: 9_000.0,
            resonance: 0.2,
        },
    },
    SynthCardPreset {
        name: "Funk Bass",
        waveform: daw_core::Waveform::Square,
        attack_secs: 0.002,
        decay_secs: 0.12,
        sustain_level: 0.35,
        release_secs: 0.08,
        gain: 0.35,
        filter: daw_core::FilterParams {
            enabled: true,
            cutoff_hz: 900.0,
            resonance: 0.45,
        },
    },
    SynthCardPreset {
        name: "Warm Sub",
        waveform: daw_core::Waveform::Sine,
        attack_secs: 0.005,
        decay_secs: 0.2,
        sustain_level: 0.9,
        release_secs: 0.25,
        gain: 0.4,
        filter: daw_core::FilterParams {
            enabled: true,
            cutoff_hz: 400.0,
            resonance: 0.1,
        },
    },
    SynthCardPreset {
        name: "Soft Keys",
        waveform: daw_core::Waveform::Sine,
        attack_secs: 0.01,
        decay_secs: 0.3,
        sustain_level: 0.5,
        release_secs: 0.4,
        gain: 0.3,
        filter: daw_core::FilterParams {
            enabled: true,
            cutoff_hz: 3_000.0,
            resonance: 0.15,
        },
    },
    SynthCardPreset {
        name: "Pluck",
        waveform: daw_core::Waveform::Saw,
        attack_secs: 0.002,
        decay_secs: 0.18,
        sustain_level: 0.05,
        release_secs: 0.09,
        gain: 0.32,
        filter: daw_core::FilterParams {
            enabled: true,
            cutoff_hz: 2_500.0,
            resonance: 0.3,
        },
    },
    SynthCardPreset {
        name: "Warm Pad",
        waveform: daw_core::Waveform::Saw,
        attack_secs: 0.25,
        decay_secs: 0.5,
        sustain_level: 0.75,
        release_secs: 1.2,
        gain: 0.22,
        filter: daw_core::FilterParams {
            enabled: true,
            cutoff_hz: 1_800.0,
            resonance: 0.1,
        },
    },
];

enum ChainRequest {
    /// Built-in synth card preset pill (index into `SYNTH_CARD_PRESETS`).
    SynthPreset(usize),
    /// Built-in CLAP preset pill: curated params from
    /// `daw_plugins::host_api::builtin_presets_for`.
    BuiltinPreset {
        role: ClapPluginRole,
        params: &'static [(u32, f64)],
    },
    RemoveEffect(usize),
    MoveEffect(usize, i32),
    ToggleBypass(Option<usize>),
    ToggleIsolated(Option<usize>),
    AddEffect(usize),
    OpenEditor(ClapPluginRole),
    ToggleWindow(u64, String),
    DrumTap(u8),
    DrumPadCommit {
        pad: usize,
        meta: daw_engine::clap_host::DrumPadMeta,
    },
    DrumPadClear(usize),
    DrumPadLoad(usize),
}

impl DawApp {
    fn chain_params(&mut self, instance_id: u64, ui_time: f64) -> Vec<ClapParamInfo> {
        // Pause refresh mid-drag: a stale engine listing would snap the
        // dragged slider back to its pre-drag value.
        let stale = !self.param_gesture_active(crate::edit::ParamGestureKey::DeviceChain)
            && self
                .device_chain
                .param_cache
                .get(&instance_id)
                .is_none_or(|(fetched, _)| ui_time - fetched >= 0.25);
        if stale {
            let fresh = self
                .clap
                .instances
                .get_mut(&instance_id)
                .map(|loaded| loaded.list_params())
                .unwrap_or_default();
            self.device_chain
                .param_cache
                .insert(instance_id, (ui_time, fresh));
        }
        self.device_chain
            .param_cache
            .get(&instance_id)
            .map(|(_, params)| params.clone())
            .unwrap_or_default()
    }

    fn chain_meter(&mut self, instance_id: u64) -> f32 {
        if let Some(loaded) = self.clap.instances.get_mut(&instance_id)
            && let Some(value) = loaded.read_builtin_meter()
        {
            self.device_chain.meters.insert(instance_id, value);
        }
        self.device_chain
            .meters
            .get(&instance_id)
            .copied()
            .unwrap_or(0.0)
    }

    /// Queues a Touch/Latch live-write for a plug-in parameter drag, mirroring
    /// the floating editor window (`clap_ui.rs`). `note_auto_write` ignores
    /// the request unless a write mode is active and the transport plays.
    fn queue_param_auto_write(
        &mut self,
        track_id: u64,
        role_slot: ClapPluginRole,
        info: &ClapParamInfo,
        value: f64,
    ) {
        let slot = match role_slot {
            ClapPluginRole::Instrument => 0,
            ClapPluginRole::Effect(i) => i + 1,
        };
        let normalize = |value: f64| {
            if info.max_value > info.min_value {
                ((value - info.min_value) / (info.max_value - info.min_value)).clamp(0.0, 1.0)
                    as f32
            } else {
                0.0
            }
        };
        let kind = crate::auto_write::AutoLaneKind::Param {
            slot,
            param_id: info.id,
            min: info.min_value,
            max: info.max_value,
            stepped: info.is_stepped,
            name: info.name.clone(),
        };
        // `info` is this frame's pre-edit snapshot: the value Touch
        // returns to when the parameter had no automation.
        self.pending_auto_origin = Some((track_id, kind.clone(), normalize(info.value)));
        self.auto_write_request = Some((track_id, kind, normalize(value)));
    }

    /// Undo bookkeeping for device-chain parameter edits, mirroring the
    /// floating editor window: snapshot the pre-edit project once per
    /// gesture (drag *or* arrow-key edit), switch edited parameters' lanes
    /// Off in the same step (unless Touch/Latch is writing), and push the
    /// recompiled sequence so the engine stops overriding the hand edit.
    fn apply_device_param_edits(
        &mut self,
        track_id: u64,
        edited_params: &[(ClapPluginRole, u32, f64)],
        param_held: bool,
    ) {
        // Frame-1 Touch/Latch must count as writing before any session
        // exists, or the lane is switched Off under the first drag.
        let writing = self.project.transport.playing
            && self.timeline.auto_write_mode != crate::timeline::AutoWriteMode::Read;
        if (param_held || !edited_params.is_empty())
            && self.begin_param_gesture(crate::edit::ParamGestureKey::DeviceChain)
        {
            let mut switched_off = false;
            if !writing {
                for (role_slot, param_id, _) in edited_params {
                    let slot = match role_slot {
                        ClapPluginRole::Instrument => 0,
                        ClapPluginRole::Effect(i) => i + 1,
                    };
                    switched_off |= crate::clap_ui::switch_param_lane_off(
                        &mut self.project,
                        track_id,
                        slot,
                        *param_id,
                    );
                }
            }
            if switched_off {
                // The lane switch mutated the project after the gesture's
                // snapshot and rebased frame transaction; re-anchor it so
                // frame end does not record a second undo step.
                self.rebase_frame_undo();
                self.sync_sequence_to_engine();
            }
        }
    }

    /// Returns `(gesture_active, discrete_edited)` for the frame undo
    /// framework, like the other editors: slider drags report gesture
    /// (one undo step on release), clicks/toggles report discrete.
    pub(super) fn draw_device_chain(&mut self, ui: &mut egui::Ui, ui_time: f64) -> (bool, bool) {
        // UX 3.4: the master bus viewed as a device chain (reached from the
        // mixer master's "Open Master in Device Chain" menu item). The
        // generic device_card faces already work on MASTER_BUS_ID.
        if self.selected_track_id == Some(daw_core::MASTER_BUS_ID) {
            return self.draw_master_device_chain(ui, ui_time);
        }
        let Some(track_id) = self.active_track_id() else {
            ui.label("Select a track to view its device chain.");
            return (false, false);
        };
        let track_name = self
            .project
            .track(track_id)
            .map(|t| t.name.clone())
            .unwrap_or_default();
        ui.horizontal(|ui| {
            ui.label(theme::heading(format!("Devices — {track_name}")));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(Button::new("Clip Editor").small().tooltip("Shift+Tab"))
                    .clicked()
                {
                    self.bottom_tab = crate::BottomTab::PianoRoll;
                }
            });
        });
        ui.add_space(4.0);

        let mut request: Option<ChainRequest> = None;
        let mut edited_params: Vec<(ClapPluginRole, u32, f64)> = Vec::new();
        let mut param_held = false;

        let mut gesture_active = false;
        let mut discrete_edited = false;
        egui::ScrollArea::horizontal()
            .id_salt("device_chain_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.horizontal_top(|ui| {
                    // Return/Group tracks have no instrument, modulators, or
                    // note FX; frozen tracks are read-only renders.
                    let (hide_creative, frozen) =
                        self.project.track(track_id).map_or((true, false), |t| {
                            (t.is_return() || t.is_group(), t.is_frozen())
                        });
                    if frozen {
                        ui.weak("Frozen track — unfreeze to edit its devices.");
                    }
                    if !hide_creative && !frozen {
                        let (mg, md) = self.modulators_card(ui, track_id, ui_time);
                        gesture_active |= mg;
                        discrete_edited |= md;
                        let (fg, fd) = self.note_fx_card(ui, track_id);
                        gesture_active |= fg;
                        discrete_edited |= fd;
                    }
                    // Instrument card.
                    let instrument = self
                        .project
                        .track(track_id)
                        .and_then(|t| t.clap_instrument.clone());
                    if !hide_creative && !frozen {
                        match &instrument {
                            None => {
                                self.builtin_synth_card(
                                    ui,
                                    track_id,
                                    &mut request,
                                    &mut gesture_active,
                                    &mut discrete_edited,
                                );
                            }
                            Some(cfg) => {
                                self.device_card(
                                    ui,
                                    ui_time,
                                    track_id,
                                    ClapPluginRole::Instrument,
                                    cfg,
                                    None,
                                    &mut request,
                                    &mut edited_params,
                                    &mut param_held,
                                );
                                if self.draw_gm_soundfont_controls(
                                    ui,
                                    track_id,
                                    ClapPluginRole::Instrument,
                                    cfg,
                                    ui_time,
                                ) {
                                    discrete_edited = true;
                                }
                            }
                        }
                    }

                    // Track filter card (frozen renders carry it baked in).
                    if !frozen {
                        let track = self.project.track(track_id).unwrap();
                        let mut filter = track.filter;
                        let mut changed = false;
                        theme::card(ui, |ui| {
                            ui.set_width(190.0);
                            ui.label(theme::micro_heading("Track Filter"));
                            if ui
                                .add(Button::new("Low-pass").small().toggled(
                                    filter.enabled,
                                    role::ACCENT,
                                    OnStyle::Tint,
                                ))
                                .clicked()
                            {
                                filter.enabled = !filter.enabled;
                                changed = true;
                                discrete_edited = true;
                            }
                            if filter.enabled {
                                let resp = ui.add(
                                    egui::Slider::new(&mut filter.cutoff_hz, 40.0..=18_000.0)
                                        .text("Cutoff"),
                                );
                                changed |= resp.changed();
                                crate::track_slider_undo(
                                    &resp,
                                    &mut gesture_active,
                                    &mut discrete_edited,
                                );
                                let resp2 = ui.add(
                                    theme::Slider::new(&mut filter.resonance, 0.0..=0.9)
                                        .label("Resonance"),
                                );
                                changed |= resp2.changed();
                                crate::track_slider_undo(
                                    &resp2,
                                    &mut gesture_active,
                                    &mut discrete_edited,
                                );
                            }
                        });
                        if changed && let Some(track) = self.project.track_mut(track_id) {
                            track.filter = filter;
                            self.send_command(Command::SetTrackFilter { track_id, filter });
                        }
                    }

                    // Insert effect cards.
                    let effects: Vec<ClapPluginConfig> = self
                        .project
                        .track(track_id)
                        .map_or_else(Vec::new, |t| t.clap_effects.clone());
                    let effect_count = effects.len();
                    if !frozen {
                        for (index, cfg) in effects.iter().enumerate() {
                            self.device_card(
                                ui,
                                ui_time,
                                track_id,
                                ClapPluginRole::Effect(index as u8),
                                cfg,
                                Some((index, effect_count)),
                                &mut request,
                                &mut edited_params,
                                &mut param_held,
                            );
                        }
                    }

                    // Add FX slot.
                    if !frozen && effect_count < MAX_TRACK_EFFECTS {
                        theme::card(ui, |ui| {
                            ui.set_width(150.0);
                            ui.label(theme::micro_heading("Insert"));
                            let mut chosen: Option<usize> = None;
                            theme::Dropdown::new("device_chain_add_fx", "+ Add FX")
                                .small()
                                .width(130.0)
                                .show(ui, |ui| {
                                    for (idx, plugin) in self.clap.discovered.iter().enumerate() {
                                        if plugin.is_effect
                                            && ui
                                                .selectable_label(
                                                    false,
                                                    format!("{} ({})", plugin.name, plugin.id),
                                                )
                                                .clicked()
                                        {
                                            chosen = Some(idx);
                                            ui.close();
                                        }
                                    }
                                });
                            if let Some(idx) = chosen {
                                request = Some(ChainRequest::AddEffect(idx));
                            }
                        });
                    } else if !frozen {
                        ui.label(format!("Max {MAX_TRACK_EFFECTS} inserts"));
                    }
                });
            });

        // Depth/Probability/Filter drags report gesture/discrete to the
        // frame undo framework instead of snapshotting per frame here.

        // Parameter edits: one undo step per drag gesture, like the editor
        // window; keyboard (arrow-key) edits snapshot too, not just drags.
        self.apply_device_param_edits(track_id, &edited_params, param_held);
        // Gesture finished: fold the final plug-in state into the project
        // WITHOUT a second undo step, so a later unrelated Undo cannot
        // revert this parameter edit.
        if !param_held {
            self.end_param_gesture(crate::edit::ParamGestureKey::DeviceChain);
        }
        // Reflect edits in the cached listings immediately so the next
        // frame's sliders show the dragged value, not the engine's stale one.
        for (role_slot, param_id, value) in &edited_params {
            if let Some(rec) = self.clap.mounted.get(&(track_id, *role_slot))
                && let Some((_, params)) = self.device_chain.param_cache.get_mut(&rec.instance_id)
                && let Some(param) = params.iter_mut().find(|p| p.id == *param_id)
            {
                param.value = *value;
            }
        }
        if !edited_params.is_empty() {
            if let Some(ch) = &mut self.channels {
                for (role_slot, param_id, value) in edited_params {
                    ch.clap_cmd_tx.send(ClapTrackCommand::SetParam {
                        track_id,
                        role: role_slot,
                        param_id,
                        value,
                    });
                }
            }
            self.is_dirty = true;
        }

        if let Some(req) = request {
            self.apply_chain_request(track_id, req, ui_time);
        }
        (gesture_active, discrete_edited)
    }

    /// Master-bus device chain: the insert effects on `MASTER_BUS_ID`,
    /// edited through the same cards/requests as a track chain but applied
    /// to `project.master_effects` (see [`Self::apply_master_chain_request`]).
    fn draw_master_device_chain(&mut self, ui: &mut egui::Ui, ui_time: f64) -> (bool, bool) {
        let track_id = daw_core::MASTER_BUS_ID;
        ui.horizontal(|ui| {
            ui.label(theme::heading("Devices — Master"));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(Button::new("Clip Editor").small().tooltip("Shift+Tab"))
                    .clicked()
                {
                    self.bottom_tab = crate::BottomTab::PianoRoll;
                }
            });
        });
        ui.add_space(4.0);

        let mut request: Option<ChainRequest> = None;
        let mut edited_params: Vec<(ClapPluginRole, u32, f64)> = Vec::new();
        let mut param_held = false;

        egui::ScrollArea::horizontal()
            .id_salt("master_device_chain_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.horizontal_top(|ui| {
                    let effects: Vec<ClapPluginConfig> = self.project.master_effects.clone();
                    let effect_count = effects.len();
                    if effects.is_empty() {
                        ui.weak(
                            "No master inserts yet — add one on the right, or with \
                             Delay/Reverb in the mixer master strip.",
                        );
                    }
                    for (index, cfg) in effects.iter().enumerate() {
                        self.device_card(
                            ui,
                            ui_time,
                            track_id,
                            ClapPluginRole::Effect(index as u8),
                            cfg,
                            Some((index, effect_count)),
                            &mut request,
                            &mut edited_params,
                            &mut param_held,
                        );
                    }
                    if effect_count < MAX_TRACK_EFFECTS {
                        theme::card(ui, |ui| {
                            ui.set_width(150.0);
                            ui.label(theme::micro_heading("Insert"));
                            let mut chosen: Option<usize> = None;
                            theme::Dropdown::new("master_device_chain_add_fx", "+ Add FX")
                                .small()
                                .width(130.0)
                                .show(ui, |ui| {
                                    for (idx, plugin) in self.clap.discovered.iter().enumerate() {
                                        if plugin.is_effect
                                            && ui
                                                .selectable_label(
                                                    false,
                                                    format!("{} ({})", plugin.name, plugin.id),
                                                )
                                                .clicked()
                                        {
                                            chosen = Some(idx);
                                            ui.close();
                                        }
                                    }
                                });
                            if let Some(idx) = chosen {
                                request = Some(ChainRequest::AddEffect(idx));
                            }
                        });
                    } else {
                        ui.label(format!("Max {MAX_TRACK_EFFECTS} inserts"));
                    }
                });
            });

        // Same parameter-edit tail as the track chain (gesture snapshot,
        // cache reflection, SetParam sends), keyed on the master bus.
        self.apply_device_param_edits(track_id, &edited_params, param_held);
        if !param_held {
            self.end_param_gesture(crate::edit::ParamGestureKey::DeviceChain);
        }
        for (role_slot, param_id, value) in &edited_params {
            if let Some(rec) = self.clap.mounted.get(&(track_id, *role_slot))
                && let Some((_, params)) = self.device_chain.param_cache.get_mut(&rec.instance_id)
                && let Some(param) = params.iter_mut().find(|p| p.id == *param_id)
            {
                param.value = *value;
            }
        }
        if !edited_params.is_empty() {
            if let Some(ch) = &mut self.channels {
                for (role_slot, param_id, value) in edited_params {
                    ch.clap_cmd_tx.send(ClapTrackCommand::SetParam {
                        track_id,
                        role: role_slot,
                        param_id,
                        value,
                    });
                }
            }
            self.is_dirty = true;
        }
        if let Some(req) = request {
            self.apply_master_chain_request(req, ui_time);
        }
        (false, false)
    }

    /// Applies a [`ChainRequest`] raised by a master-bus device card:
    /// structural edits go through the same snapshot → mutate → commit
    /// funnel as track chains, but against `project.master_effects`.
    fn apply_master_chain_request(&mut self, request: ChainRequest, ui_time: f64) {
        const MASTER: u64 = daw_core::MASTER_BUS_ID;
        match request {
            ChainRequest::BuiltinPreset { role, params } => {
                self.snapshot_clap_states_into_project();
                let before = self.project.clone();
                let plugin_id =
                    crate::clap_ui::project_plugin_slot_mut(&mut self.project, MASTER, role)
                        .map(|cfg| cfg.plugin_id.clone());
                let Some(blob) = plugin_id
                    .as_deref()
                    .and_then(|id| daw_plugins::preset_state(id, params))
                else {
                    return;
                };
                if let Some(cfg) =
                    crate::clap_ui::project_plugin_slot_mut(&mut self.project, MASTER, role)
                {
                    let merged = daw_plugins::merge_preset_state(&cfg.state_blob, &blob);
                    cfg.state_blob = merged.into();
                }
                self.commit_edit(&before, crate::edit::Sync::CLAP);
                if let Some(instance_id) = self
                    .clap
                    .mounted
                    .get(&(MASTER, role))
                    .map(|rec| rec.instance_id)
                {
                    self.device_chain.param_cache.remove(&instance_id);
                }
            }
            ChainRequest::ToggleBypass(slot) => {
                // Master slots are effects only; an instrument-slot toggle
                // (None) has no master equivalent.
                let Some(idx) = slot else { return };
                self.snapshot_clap_states_into_project();
                let before = self.project.clone();
                if let Some(cfg) = self.project.master_effects.get_mut(idx) {
                    cfg.bypassed = !cfg.bypassed;
                }
                self.commit_edit(
                    &before,
                    crate::edit::Sync::CLAP | crate::edit::Sync::SEQUENCE,
                );
            }
            ChainRequest::ToggleIsolated(slot) => {
                let Some(idx) = slot else { return };
                self.snapshot_clap_states_into_project();
                let before = self.project.clone();
                if let Some(cfg) = self.project.master_effects.get_mut(idx) {
                    cfg.isolated = !cfg.isolated;
                }
                self.commit_edit(
                    &before,
                    crate::edit::Sync::CLAP | crate::edit::Sync::SEQUENCE,
                );
            }
            ChainRequest::RemoveEffect(index) => {
                self.snapshot_clap_states_into_project();
                let before = self.project.clone();
                if index < self.project.master_effects.len() {
                    self.project.master_effects.remove(index);
                }
                match self.clap.editor_slot {
                    Some((owner, ClapPluginRole::Effect(i)))
                        if owner == MASTER && usize::from(i) == index =>
                    {
                        self.clap.editor_slot = None;
                    }
                    Some((owner, ClapPluginRole::Effect(i)))
                        if owner == MASTER && usize::from(i) > index =>
                    {
                        self.clap.editor_slot = Some((MASTER, ClapPluginRole::Effect(i - 1)));
                    }
                    _ => {}
                }
                self.commit_edit(
                    &before,
                    crate::edit::Sync::CLAP
                        | crate::edit::Sync::SEQUENCE
                        | crate::edit::Sync::MODULATION,
                );
            }
            ChainRequest::MoveEffect(index, dir) => {
                self.snapshot_clap_states_into_project();
                let before = self.project.clone();
                let len = self.project.master_effects.len();
                let can_move = (dir < 0 && index > 0) || (dir > 0 && index + 1 < len);
                if dir < 0 && index > 0 {
                    self.project.master_effects.swap(index, index - 1);
                } else if dir > 0 && index + 1 < len {
                    self.project.master_effects.swap(index, index + 1);
                }
                if can_move {
                    let other = (index as i32 + dir) as u8;
                    match self.clap.editor_slot {
                        Some((owner, ClapPluginRole::Effect(i)))
                            if owner == MASTER && usize::from(i) == index =>
                        {
                            self.clap.editor_slot = Some((MASTER, ClapPluginRole::Effect(other)));
                        }
                        Some((owner, ClapPluginRole::Effect(i)))
                            if owner == MASTER && i == other =>
                        {
                            self.clap.editor_slot =
                                Some((MASTER, ClapPluginRole::Effect(index as u8)));
                        }
                        _ => {}
                    }
                }
                self.commit_edit(
                    &before,
                    crate::edit::Sync::CLAP
                        | crate::edit::Sync::SEQUENCE
                        | crate::edit::Sync::MODULATION,
                );
            }
            ChainRequest::AddEffect(discovered_idx) => {
                let Some(plugin) = self.clap.discovered.get(discovered_idx).cloned() else {
                    return;
                };
                self.snapshot_clap_states_into_project();
                let before = self.project.clone();
                if self.project.master_effects.len() < MAX_TRACK_EFFECTS {
                    self.project.master_effects.push(ClapPluginConfig {
                        bundle_path: plugin.path.to_string_lossy().into_owned(),
                        plugin_id: plugin.id,
                        plugin_name: plugin.name,
                        ..Default::default()
                    });
                }
                self.commit_edit(
                    &before,
                    crate::edit::Sync::CLAP | crate::edit::Sync::SEQUENCE,
                );
            }
            ChainRequest::OpenEditor(role_slot) => {
                self.clap.editor_slot = Some((MASTER, role_slot));
            }
            ChainRequest::ToggleWindow(instance_id, title) => {
                if let Some(loaded) = self.clap.instances.get_mut(&instance_id) {
                    if loaded.editor_open() {
                        loaded.close_editor();
                    } else if let Err(err) = loaded.open_editor(&title) {
                        self.set_status(format!("Could not open editor: {err}"), true, ui_time);
                    }
                }
            }
            // Synth presets and drum-pad actions only exist on track chains.
            ChainRequest::SynthPreset(_)
            | ChainRequest::DrumTap(_)
            | ChainRequest::DrumPadCommit { .. }
            | ChainRequest::DrumPadClear(_)
            | ChainRequest::DrumPadLoad(_) => {}
        }
    }

    fn modulators_card(&mut self, ui: &mut egui::Ui, track_id: u64, ui_time: f64) -> (bool, bool) {
        let modulators = self
            .project
            .track(track_id)
            .map_or_else(Vec::new, |t| t.modulators.clone());
        // Instrument params for the target picker.
        let inst_params = self
            .clap
            .mounted
            .get(&(track_id, ClapPluginRole::Instrument))
            .map(|rec| rec.instance_id)
            .map(|id| self.chain_params(id, ui_time))
            .unwrap_or_default();
        // Insert-effect params (slot = effect index + 1) so targets can
        // address inserts as well as the instrument (slot 0).
        let effect_count = self
            .project
            .track(track_id)
            .map_or(0, |t| t.clap_effects.len());
        let mut effect_params: Vec<Vec<ClapParamInfo>> = Vec::new();
        for fx_index in 0..effect_count {
            let role = ClapPluginRole::Effect(fx_index as u8);
            let params = self
                .clap
                .mounted
                .get(&(track_id, role))
                .map(|rec| rec.instance_id)
                .map(|id| self.chain_params(id, ui_time))
                .unwrap_or_default();
            effect_params.push(params);
        }
        let mut changed = false;
        let mut gesture = false;
        let mut discrete = false;
        theme::card(ui, |ui| {
            ui.set_width(220.0);
            ui.label(theme::micro_heading("Modulators"));
            let mut remove_idx: Option<usize> = None;
            for (idx, modulator) in modulators.iter().enumerate() {
                ui.horizontal(|ui| {
                    let label = match modulator.source {
                        daw_core::ModSource::Lfo { rate_hz, .. } => {
                            format!("LFO {:.2} Hz", rate_hz)
                        }
                        daw_core::ModSource::EnvFollower { .. } => "Env Follow".to_owned(),
                        daw_core::ModSource::Macro { value } => format!("Macro {value:.2}"),
                    };
                    ui.label(label);
                    if ui
                        .add(Button::icon(Icon::Close).small().kind(Kind::Ghost))
                        .clicked()
                    {
                        remove_idx = Some(idx);
                        discrete = true;
                    }
                });
                match modulator.source {
                    daw_core::ModSource::Lfo {
                        shape,
                        rate_hz,
                        sync_beats,
                        phase,
                    } => {
                        let mut chosen_shape: Option<daw_core::LfoShape> = None;
                        let mut synced = sync_beats.is_some();
                        let mut beats = sync_beats.unwrap_or(1.0);
                        let mut rate = rate_hz;
                        ui.horizontal(|ui| {
                            let shape_label = match shape {
                                daw_core::LfoShape::Sine => "Sine",
                                daw_core::LfoShape::Triangle => "Triangle",
                                daw_core::LfoShape::Square => "Square",
                                daw_core::LfoShape::Saw => "Saw",
                            };
                            theme::Dropdown::new(format!("lfo_shape_{idx}"), shape_label)
                                .small()
                                .width(90.0)
                                .show(ui, |ui| {
                                    for (candidate, label) in [
                                        (daw_core::LfoShape::Sine, "Sine"),
                                        (daw_core::LfoShape::Triangle, "Triangle"),
                                        (daw_core::LfoShape::Square, "Square"),
                                        (daw_core::LfoShape::Saw, "Saw"),
                                    ] {
                                        if ui.selectable_label(candidate == shape, label).clicked()
                                        {
                                            chosen_shape = Some(candidate);
                                            ui.close();
                                        }
                                    }
                                });
                            if ui.checkbox(&mut synced, "Sync").changed() {
                                discrete = true;
                            }
                        });
                        let slider_resp = if synced {
                            ui.add(theme::Slider::new(&mut beats, 0.25..=8.0).label("Beats"))
                        } else {
                            ui.add(theme::Slider::new(&mut rate, 0.05..=20.0).label("Rate Hz"))
                        };
                        crate::track_slider_undo(&slider_resp, &mut gesture, &mut discrete);
                        let slider_changed = slider_resp.changed();
                        if (slider_changed
                            || chosen_shape.is_some()
                            || synced != sync_beats.is_some())
                            && let Some(track) = self.project.track_mut(track_id)
                            && let Some(m) = track.modulators.get_mut(idx)
                        {
                            m.source = daw_core::ModSource::Lfo {
                                shape: chosen_shape.unwrap_or(shape),
                                rate_hz: rate,
                                sync_beats: synced.then_some(beats),
                                phase,
                            };
                            changed = true;
                            discrete |= chosen_shape.is_some();
                        }
                    }
                    daw_core::ModSource::EnvFollower {
                        attack_ms,
                        release_ms,
                        ..
                    } => {
                        let mut attack = attack_ms;
                        let mut release = release_ms;
                        let ra =
                            ui.add(theme::Slider::new(&mut attack, 0.1..=200.0).label("Attack ms"));
                        crate::track_slider_undo(&ra, &mut gesture, &mut discrete);
                        let rr = ui.add(
                            theme::Slider::new(&mut release, 1.0..=2000.0).label("Release ms"),
                        );
                        crate::track_slider_undo(&rr, &mut gesture, &mut discrete);
                        if (ra.changed() || rr.changed())
                            && let Some(track) = self.project.track_mut(track_id)
                            && let Some(m) = track.modulators.get_mut(idx)
                        {
                            let source_track_id = match &m.source {
                                daw_core::ModSource::EnvFollower {
                                    source_track_id, ..
                                } => *source_track_id,
                                _ => None,
                            };
                            m.source = daw_core::ModSource::EnvFollower {
                                source_track_id,
                                attack_ms: attack,
                                release_ms: release,
                            };
                            changed = true;
                        }
                    }
                    daw_core::ModSource::Macro { value } => {
                        let mut v = value;
                        let resp = ui.add(theme::Slider::new(&mut v, 0.0..=1.0).label("Value"));
                        crate::track_slider_undo(&resp, &mut gesture, &mut discrete);
                        if resp.changed()
                            && let Some(track) = self.project.track_mut(track_id)
                            && let Some(m) = track.modulators.get_mut(idx)
                        {
                            m.source = daw_core::ModSource::Macro { value: v };
                            changed = true;
                        }
                    }
                }
                if let Some(target) = modulator.targets.first() {
                    // Target picker over the instrument's and inserts'
                    // parameters (slot 0 = instrument, slot n+1 = insert n).
                    let all_params: Vec<(u8, &ClapParamInfo)> =
                        inst_params
                            .iter()
                            .map(|p| (0_u8, p))
                            .chain(effect_params.iter().enumerate().flat_map(
                                |(fx_index, params)| {
                                    params.iter().map(move |p| ((fx_index + 1) as u8, p))
                                },
                            ))
                            .collect();
                    let param_name = all_params
                        .iter()
                        .find(|(slot, p)| *slot == target.slot && p.id == target.param_id)
                        .map_or_else(
                            || format!("Param {}", target.param_id),
                            |(_, p)| p.name.clone(),
                        );
                    let mut chosen: Option<(u8, u32)> = None;
                    theme::Dropdown::new(format!("mod_target_{idx}"), param_name)
                        .small()
                        .width(140.0)
                        .show(ui, |ui| {
                            for (slot, param) in &all_params {
                                let label = if *slot == 0 {
                                    param.name.clone()
                                } else {
                                    format!("FX{}: {}", slot, param.name)
                                };
                                if ui
                                    .selectable_label(
                                        *slot == target.slot && param.id == target.param_id,
                                        label,
                                    )
                                    .clicked()
                                {
                                    chosen = Some((*slot, param.id));
                                    ui.close();
                                }
                            }
                        });
                    let mut depth = target.depth;
                    let resp = ui.add(egui::Slider::new(&mut depth, -1.0..=1.0).text("Depth"));
                    crate::track_slider_undo(&resp, &mut gesture, &mut discrete);
                    if (resp.changed() || chosen.is_some())
                        && let Some(track) = self.project.track_mut(track_id)
                        && let Some(m) = track.modulators.get_mut(idx)
                        && let Some(t) = m.targets.first_mut()
                    {
                        t.depth = depth;
                        if let Some((slot, id)) = chosen {
                            t.slot = slot;
                            t.param_id = id;
                        }
                        changed = true;
                        discrete |= chosen.is_some();
                    }
                } else if ui.add(Button::new("+ Add Target").small()).clicked()
                    && let Some(track) = self.project.track_mut(track_id)
                    && let Some(m) = track.modulators.get_mut(idx)
                    && m.targets.len() < daw_core::MAX_MOD_TARGETS
                {
                    let (slot, param_id) = match inst_params.first() {
                        Some(p) => (0_u8, p.id),
                        None => effect_params
                            .iter()
                            .enumerate()
                            .find_map(|(fx_index, params)| {
                                params.first().map(|p| ((fx_index + 1) as u8, p.id))
                            })
                            .unwrap_or((0, 0)),
                    };
                    m.targets.push(daw_core::ModTarget {
                        plugin_uid: 0,
                        slot,
                        param_id,
                        depth: 0.5,
                    });
                    changed = true;
                    discrete = true;
                }
            }
            if let Some(idx) = remove_idx
                && let Some(track) = self.project.track_mut(track_id)
                && idx < track.modulators.len()
            {
                track.modulators.remove(idx);
                changed = true;
            }
            ui.horizontal(|ui| {
                for (label, source) in [
                    (
                        "+ LFO",
                        daw_core::ModSource::Lfo {
                            shape: daw_core::LfoShape::Sine,
                            rate_hz: 2.0,
                            sync_beats: None,
                            phase: 0.0,
                        },
                    ),
                    (
                        "+ Env",
                        daw_core::ModSource::EnvFollower {
                            source_track_id: None,
                            attack_ms: 10.0,
                            release_ms: 100.0,
                        },
                    ),
                    ("+ Macro", daw_core::ModSource::Macro { value: 0.5 }),
                ] {
                    if ui.add(Button::new(label).small()).clicked()
                        && let Some(track) = self.project.track_mut(track_id)
                        && track.modulators.len() < daw_core::MAX_MODULATORS
                    {
                        track.modulators.push(daw_core::TrackModulator {
                            source,
                            targets: vec![daw_core::ModTarget {
                                plugin_uid: 0,
                                slot: 0,
                                param_id: inst_params.first().map_or(0, |p| p.id),
                                depth: 0.5,
                            }],
                        });
                        changed = true;
                        discrete = true;
                    }
                }
            });
        });
        if changed && let Some(track) = self.project.track(track_id) {
            let mods = track.fixed_modulators();
            self.send_command(daw_core::Command::SetTrackModulators {
                track_id,
                modulators: Box::new(mods),
            });
        }
        (gesture, discrete)
    }

    fn note_fx_card(&mut self, ui: &mut egui::Ui, track_id: u64) -> (bool, bool) {
        let fx: Vec<daw_core::NoteFxConfig> = self
            .project
            .track(track_id)
            .map_or_else(Vec::new, |t| t.note_fx.clone());
        let find = |pred: fn(&daw_core::NoteFxConfig) -> bool| fx.iter().find(|c| pred(c));
        let arp_on =
            find(|c| matches!(c, daw_core::NoteFxConfig::Arpeggiator { enabled: true, .. }))
                .is_some();
        let chord_on =
            find(|c| matches!(c, daw_core::NoteFxConfig::Chord { enabled: true, .. })).is_some();
        let scale_on = find(|c| {
            matches!(
                c,
                daw_core::NoteFxConfig::ScaleEnforcer { enabled: true, .. }
            )
        })
        .is_some();
        let chance_on =
            find(|c| matches!(c, daw_core::NoteFxConfig::NoteChance { enabled: true, .. }))
                .is_some();
        let probability = fx
            .iter()
            .find_map(|c| match c {
                daw_core::NoteFxConfig::NoteChance { probability, .. } => Some(*probability),
                _ => None,
            })
            .unwrap_or(0.8);
        let arp_mode = fx
            .iter()
            .find_map(|c| match c {
                daw_core::NoteFxConfig::Arpeggiator { mode, .. } => Some(*mode),
                _ => None,
            })
            .unwrap_or_default();
        let mut changed = false;
        let mut gesture = false;
        let mut discrete = false;
        theme::card(ui, |ui| {
            ui.set_width(190.0);
            ui.label(theme::micro_heading("Note FX"));
            // Chips flow on their own wrapped rows: inside the horizontal
            // device-chain strip the card's layout is left-to-right, so
            // unwrapped chips (Arp / Mode: Up / Chord / Scale / Chance)
            // overflow the 190px card and clip into each other.
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let toggle =
                    |selff: &mut Self,
                     ui: &mut egui::Ui,
                     label: &str,
                     on: bool,
                     make: &dyn Fn(bool) -> daw_core::NoteFxConfig|
                     -> bool {
                        if ui
                            .add(Button::new(label).small().toggled(
                                on,
                                role::ACCENT,
                                OnStyle::Tint,
                            ))
                            .clicked()
                            && let Some(track) = selff.project.track_mut(track_id)
                        {
                            let probe = make(true);
                            let fx_len = track.note_fx.len();
                            match track.note_fx.iter_mut().find(|c| {
                                std::mem::discriminant(*c) == std::mem::discriminant(&probe)
                            }) {
                                Some(existing) => *existing = make(!on),
                                None if fx_len < daw_core::MAX_NOTE_FX => {
                                    track.note_fx.push(make(true));
                                }
                                None => {}
                            }
                            return true;
                        }
                        false
                    };
                changed |= toggle(self, ui, "Arp", arp_on, &|enabled| {
                    daw_core::NoteFxConfig::Arpeggiator {
                        enabled,
                        rate: daw_core::GridDivision::Sixteenth,
                        mode: arp_mode,
                        octaves: 2,
                        gate: 0.9,
                    }
                });
                if ui
                    .add(
                        Button::new(format!(
                            "Mode: {}",
                            match arp_mode {
                                daw_core::ArpMode::Up => "Up",
                                daw_core::ArpMode::Down => "Down",
                                daw_core::ArpMode::UpDown => "UpDown",
                                daw_core::ArpMode::Random => "Random",
                            }
                        ))
                        .small(),
                    )
                    .clicked()
                    && let Some(track) = self.project.track_mut(track_id)
                {
                    let next = match arp_mode {
                        daw_core::ArpMode::Up => daw_core::ArpMode::Down,
                        daw_core::ArpMode::Down => daw_core::ArpMode::UpDown,
                        daw_core::ArpMode::UpDown => daw_core::ArpMode::Random,
                        daw_core::ArpMode::Random => daw_core::ArpMode::Up,
                    };
                    for cfg in &mut track.note_fx {
                        if let daw_core::NoteFxConfig::Arpeggiator { mode, .. } = cfg {
                            *mode = next;
                        }
                    }
                    changed = true;
                    discrete = true;
                }
                changed |= toggle(self, ui, "Chord", chord_on, &|enabled| {
                    daw_core::NoteFxConfig::Chord {
                        enabled,
                        intervals: [4, 7, 12, 0],
                    }
                });
                changed |= toggle(self, ui, "Scale", scale_on, &|enabled| {
                    daw_core::NoteFxConfig::ScaleEnforcer {
                        enabled,
                        root: 0,
                        kind: 0,
                    }
                });
                changed |= toggle(self, ui, "Chance", chance_on, &|enabled| {
                    daw_core::NoteFxConfig::NoteChance {
                        enabled,
                        probability,
                    }
                });
            });
            // Toggles/mode above are discrete edits; the probability slider
            // below tracks gesture vs discrete separately.
            discrete |= changed;
            if chance_on {
                let mut p = probability;
                let resp = ui.add(egui::Slider::new(&mut p, 0.0..=1.0).text("Probability"));
                crate::track_slider_undo(&resp, &mut gesture, &mut discrete);
                if resp.changed()
                    && let Some(track) = self.project.track_mut(track_id)
                {
                    for cfg in &mut track.note_fx {
                        if let daw_core::NoteFxConfig::NoteChance { probability, .. } = cfg {
                            *probability = p;
                        }
                    }
                    changed = true;
                }
            }
        });
        if changed && let Some(track) = self.project.track(track_id) {
            let fx = track.fixed_note_fx();
            self.send_command(daw_core::Command::SetTrackNoteFx {
                track_id,
                note_fx: fx,
            });
        }
        (gesture, discrete)
    }

    /// Mini live oscilloscope from selected-track telemetry (flat when the
    /// engine is absent or the last publish was torn).
    fn paint_telemetry_scope(&self, ui: &mut egui::Ui) {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(190.0, 36.0), egui::Sense::hover());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 3.0, egui::Color32::from_rgb(18, 22, 28));
        painter.rect_stroke(
            rect,
            3.0,
            egui::Stroke::new(1.0, egui::Color32::from_rgb(42, 48, 60)),
            egui::StrokeKind::Inside,
        );
        painter.hline(
            rect.x_range(),
            rect.center().y,
            egui::Stroke::new(0.75, egui::Color32::from_rgb(64, 72, 86)),
        );
        let mut samples = [0.0_f32; daw_core::SCOPE_SAMPLES];
        let read = self
            .channels
            .as_ref()
            .is_some_and(|ch| ch.telemetry.read_scope(&mut samples));
        if !read {
            return;
        }
        let mut points: Vec<egui::Pos2> = Vec::with_capacity(samples.len());
        for (index, value) in samples.iter().enumerate() {
            let x = rect.left() + rect.width() * (index as f32 / (samples.len() - 1) as f32);
            let y = rect.center().y - value.clamp(-1.0, 1.0) * rect.height() * 0.45;
            points.push(egui::pos2(x, y));
        }
        painter.add(egui::Shape::line(
            points,
            egui::Stroke::new(1.5, role::ACCENT),
        ));
    }

    /// Built-in synth (track patch) device card: waveform + ADSR mirrored
    /// through the frame undo funnel, live ADSR/filter graphs, mini scope,
    /// and one-click presets (one undo step each via `ChainRequest`).
    fn builtin_synth_card(
        &mut self,
        ui: &mut egui::Ui,
        track_id: u64,
        request: &mut Option<ChainRequest>,
        gesture: &mut bool,
        discrete: &mut bool,
    ) {
        let Some(track) = self.project.track(track_id) else {
            return;
        };
        let mut patch = track.patch;
        let adsr = patch.adsr;
        let filter = track.filter;
        let mut changed = false;
        theme::card(ui, |ui| {
            ui.set_width(214.0);
            ui.label(theme::micro_heading("Built-in Synth"));
            ui.horizontal(|ui| {
                theme::caption(ui, "Wave");
                let mut wave = patch.waveform;
                if theme::segmented(
                    ui,
                    "device_waveform",
                    &mut wave,
                    &[
                        (daw_core::Waveform::Sine, daw_core::Waveform::Sine.label()),
                        (daw_core::Waveform::Saw, daw_core::Waveform::Saw.label()),
                        (
                            daw_core::Waveform::Square,
                            daw_core::Waveform::Square.label(),
                        ),
                    ],
                    theme::Size::Small,
                ) {
                    patch.waveform = wave;
                    changed = true;
                    *discrete = true;
                }
            });
            // Live ADSR graph.
            {
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(190.0, 52.0), egui::Sense::hover());
                let painter = ui.painter_at(rect);
                painter.rect_filled(rect, 3.0, egui::Color32::from_rgb(18, 22, 28));
                let points = daw_plugins::host_api::envelope::adsr_curve_points(
                    adsr.attack_secs,
                    adsr.decay_secs,
                    adsr.sustain_level,
                    adsr.release_secs,
                );
                let line: Vec<egui::Pos2> = points
                    .iter()
                    .map(|&(x, y)| {
                        egui::pos2(
                            rect.left() + x * rect.width(),
                            rect.bottom() - y * rect.height(),
                        )
                    })
                    .collect();
                painter.add(egui::Shape::line(
                    line,
                    egui::Stroke::new(1.5, role::ACCENT),
                ));
                for &(x, y) in &points {
                    painter.circle_filled(
                        egui::pos2(
                            rect.left() + x * rect.width(),
                            rect.bottom() - y * rect.height(),
                        ),
                        2.0,
                        role::ACCENT,
                    );
                }
            }
            let mut adsr = patch.adsr;
            for (label, value, range) in [
                ("Attack", &mut adsr.attack_secs, 0.002..=1.0_f32),
                ("Decay", &mut adsr.decay_secs, 0.005..=2.0_f32),
                ("Sustain", &mut adsr.sustain_level, 0.0..=1.0_f32),
                ("Release", &mut adsr.release_secs, 0.005..=2.5_f32),
            ] {
                let resp = ui.add(egui::Slider::new(value, range).text(label));
                changed |= resp.changed();
                crate::track_slider_undo(&resp, &mut *gesture, &mut *discrete);
            }
            patch.adsr = adsr;
            let mut gain = patch.gain;
            let resp = ui.add(egui::Slider::new(&mut gain, 0.0..=1.0).text("Level"));
            changed |= resp.changed();
            crate::track_slider_undo(&resp, &mut *gesture, &mut *discrete);
            patch.gain = gain;
            // Live track-filter response (flat when bypassed).
            {
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(190.0, 40.0), egui::Sense::hover());
                let painter = ui.painter_at(rect);
                painter.rect_filled(rect, 3.0, egui::Color32::from_rgb(18, 22, 28));
                painter.hline(
                    rect.x_range(),
                    rect.center().y,
                    egui::Stroke::new(0.75, egui::Color32::from_rgb(64, 72, 86)),
                );
                let mut line: Vec<egui::Pos2> = Vec::with_capacity(49);
                for i in 0..=48 {
                    let frac = i as f32 / 48.0;
                    let freq = 20.0_f32 * 1000.0_f32.powf(frac);
                    let db = if filter.enabled {
                        daw_plugins::host_api::filter::response_db(
                            daw_plugins::host_api::filter::FilterMode::LowPass,
                            filter.cutoff_hz,
                            filter.resonance,
                            freq,
                            48_000.0,
                        ) as f32
                    } else {
                        0.0
                    };
                    line.push(egui::pos2(
                        rect.left() + frac * rect.width(),
                        rect.center().y - (db / 24.0).clamp(-1.0, 1.0) * rect.height() * 0.45,
                    ));
                }
                painter.add(egui::Shape::line(
                    line,
                    egui::Stroke::new(
                        1.5,
                        if filter.enabled {
                            role::ACCENT
                        } else {
                            theme::palette::TEXT_FAINT
                        },
                    ),
                ));
            }
            self.paint_telemetry_scope(ui);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for (index, preset) in SYNTH_CARD_PRESETS.iter().enumerate() {
                    if ui.add(Button::new(preset.name).small()).clicked() {
                        *request = Some(ChainRequest::SynthPreset(index));
                    }
                }
            });
        });
        if changed && let Some(track) = self.project.track_mut(track_id) {
            let waveform_changed = track.patch.waveform != patch.waveform;
            track.patch = patch;
            if waveform_changed {
                self.send_command(Command::SetTrackWaveform {
                    track_id,
                    waveform: patch.waveform,
                });
            }
            self.send_command(Command::SetTrackAdsr {
                track_id,
                adsr: patch.adsr,
            });
            self.send_command(Command::SetTrackGain {
                track_id,
                gain: patch.gain,
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn device_card(
        &mut self,
        ui: &mut egui::Ui,
        ui_time: f64,
        track_id: u64,
        role_slot: ClapPluginRole,
        cfg: &ClapPluginConfig,
        slot: Option<(usize, usize)>,
        request: &mut Option<ChainRequest>,
        edited: &mut Vec<(ClapPluginRole, u32, f64)>,
        param_held: &mut bool,
    ) {
        let instance_id = self
            .clap
            .mounted
            .get(&(track_id, role_slot))
            .map(|rec| rec.instance_id);
        theme::card(ui, |ui| {
            // The drum rack needs the pad grid plus the pad inspector.
            ui.set_width(match crate::clap_ui::builtin_kind(&cfg.plugin_id) {
                crate::clap_ui::BuiltinKind::DrumRack => 520.0,
                _ => 230.0,
            });
            ui.horizontal(|ui| {
                ui.label(theme::micro_heading(match role_slot {
                    ClapPluginRole::Instrument => "Instrument",
                    ClapPluginRole::Effect(_) => "Insert",
                }));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if let Some((fx_idx, _)) = slot
                        && ui
                            .add(Button::icon(Icon::Close).small().kind(Kind::Ghost))
                            .clicked()
                    {
                        *request = Some(ChainRequest::RemoveEffect(fx_idx));
                    }
                    if ui
                        .add(
                            Button::new("Bypass")
                                .small()
                                .toggled(cfg.bypassed, role::RECORD, OnStyle::Solid)
                                .tooltip("Bypass this plug-in"),
                        )
                        .clicked()
                    {
                        *request = Some(ChainRequest::ToggleBypass(slot.map(|(i, _)| i)));
                    }
                    if crate::clap_ui::builtin_kind(&cfg.plugin_id)
                        == crate::clap_ui::BuiltinKind::Other
                        && ui
                            .add(
                                Button::new("Isolated")
                                    .small()
                                    .toggled(cfg.isolated, role::ACCENT, OnStyle::Solid)
                                    .tooltip(
                                        "Run this plug-in's audio in a separate process, so a \
                                         crash or hang cannot take down the DAW (experimental; \
                                         adds a little latency)",
                                    ),
                            )
                            .clicked()
                    {
                        *request = Some(ChainRequest::ToggleIsolated(slot.map(|(i, _)| i)));
                    }
                });
            });
            ui.label(plugin_label(cfg).to_owned());
            ui.horizontal(|ui| {
                if let Some((index, count)) = slot {
                    if ui
                        .add_enabled(index > 0, Button::new("←").small())
                        .clicked()
                    {
                        *request = Some(ChainRequest::MoveEffect(index, -1));
                    }
                    if ui
                        .add_enabled(index + 1 < count, Button::new("→").small())
                        .clicked()
                    {
                        *request = Some(ChainRequest::MoveEffect(index, 1));
                    }
                }
                if ui.add(Button::new("Params").small()).clicked() {
                    *request = Some(ChainRequest::OpenEditor(role_slot));
                }
                if let Some(instance_id) = instance_id
                    && let Some(loaded) = self.clap.instances.get_mut(&instance_id)
                    && loaded.has_editor()
                {
                    let open = loaded.editor_open();
                    if ui
                        .add(
                            Button::new(if open { "Close GUI" } else { "GUI" })
                                .small()
                                .toggled(open, role::ACCENT, OnStyle::Tint),
                        )
                        .clicked()
                    {
                        *request = Some(ChainRequest::ToggleWindow(
                            instance_id,
                            plugin_label(cfg).to_owned(),
                        ));
                    }
                }
            });

            // The engine reports a mounted plug-in that refused to start
            // processing: it passes audio through (and reports no latency).
            let role_bit = match role_slot {
                ClapPluginRole::Instrument => 0,
                ClapPluginRole::Effect(index) => {
                    u32::from(index) + u32::from(track_id != daw_core::MASTER_BUS_ID)
                }
            };
            if instance_id.is_some()
                && self
                    .channels
                    .as_ref()
                    .is_some_and(|ch| ch.telemetry.plugin_failed(track_id, role_bit))
            {
                ui.label(
                    egui::RichText::new(
                        "This plug-in failed to start processing and is bypassed. \
                         Remove and re-add it, or restart the audio device.",
                    )
                    .color(theme::role::DANGER),
                );
            }
            let Some(instance_id) = instance_id else {
                match self.clap.probe_held.get(&(track_id, role_slot)).cloned() {
                    Some((_, None)) => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.weak("Safety check…");
                        });
                    }
                    Some((probe_key, Some(message))) => {
                        ui.label(
                            egui::RichText::new(format!("This plug-in {message}."))
                                .color(theme::palette::TEXT_MUTED),
                        );
                        ui.horizontal(|ui| {
                            if ui
                                .add(Button::new("Mount anyway").small().tooltip(
                                    "Load it despite the failed check (it could crash OverDAW)",
                                ))
                                .clicked()
                            {
                                self.clap.probes.allow(&probe_key);
                                self.clap.sync_pending = true;
                            }
                            if ui.add(Button::new("Retry check").small()).clicked() {
                                self.clap.probes.forget(&probe_key);
                                self.clap.sync_pending = true;
                            }
                        });
                    }
                    None => {
                        let failed = self.clap.failed_mounts.contains_key(&(track_id, role_slot));
                        if self.clap.mount_backlog && !failed {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.weak("Loading…");
                            });
                        } else if failed {
                            ui.weak("Couldn't load this plug-in (see the status bar)");
                        } else {
                            ui.weak("Not mounted (frozen track?)");
                        }
                    }
                }
                return;
            };
            let params = self.chain_params(instance_id, ui_time);
            // Curated built-in preset pills (one undo step each).
            let presets = daw_plugins::host_api::builtin_presets_for(&cfg.plugin_id);
            if !presets.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    for preset in &presets {
                        if ui.add(Button::new(preset.name).small()).clicked() {
                            *request = Some(ChainRequest::BuiltinPreset {
                                role: role_slot,
                                params: preset.params,
                            });
                        }
                    }
                });
            }
            let by_id = |id: u32, fallback: f64| {
                params
                    .iter()
                    .find(|p| p.id == id)
                    .map_or(fallback, |p| p.value)
            };
            match crate::clap_ui::builtin_kind(&cfg.plugin_id) {
                crate::clap_ui::BuiltinKind::Eq => {
                    self.eq_face(ui, track_id, &params, edited, param_held, role_slot);
                }
                crate::clap_ui::BuiltinKind::Compressor => {
                    self.dynamics_face(ui, &params, instance_id, false);
                }
                crate::clap_ui::BuiltinKind::Limiter => {
                    self.dynamics_face(ui, &params, instance_id, true);
                }
                crate::clap_ui::BuiltinKind::Drums => {
                    let meter = self.chain_meter(instance_id);
                    self.drums_face(ui, meter, request);
                    self.compact_sliders(ui, track_id, &params, edited, param_held, role_slot);
                }
                crate::clap_ui::BuiltinKind::DrumRack => {
                    let meter = self.chain_meter(instance_id);
                    self.drum_rack_face(
                        ui,
                        track_id,
                        instance_id,
                        cfg,
                        &params,
                        meter,
                        request,
                        edited,
                        param_held,
                        role_slot,
                    );
                }
                crate::clap_ui::BuiltinKind::Sampler => {
                    self.sampler_face(ui, instance_id, cfg, &params);
                    self.paint_telemetry_scope(ui);
                    self.compact_sliders(ui, track_id, &params, edited, param_held, role_slot);
                }
                crate::clap_ui::BuiltinKind::Other => {
                    let _ = by_id;
                    self.compact_sliders(ui, track_id, &params, edited, param_held, role_slot);
                }
            }
        });
    }

    fn compact_sliders(
        &mut self,
        ui: &mut egui::Ui,
        track_id: u64,
        params: &[ClapParamInfo],
        edited: &mut Vec<(ClapPluginRole, u32, f64)>,
        param_held: &mut bool,
        role_slot: ClapPluginRole,
    ) {
        for param in params.iter().take(6) {
            let slot = match role_slot {
                ClapPluginRole::Instrument => 0,
                ClapPluginRole::Effect(i) => i + 1,
            };
            let live = crate::midi_learn::param_live_value(
                &self.project,
                track_id,
                slot,
                param.id,
                self.transport.playhead_tick,
            );
            let mut value = param.value as f32;
            let mut slider =
                theme::Slider::new(&mut value, param.min_value as f32..=param.max_value as f32)
                    .label(param.name.clone());
            if let Some(live) = live {
                slider = slider
                    .automation(Some(theme::role::AUTO_PARAM))
                    .live_value(Some(live));
            }
            let resp = ui.add(slider);
            if self.midi_learn_mode {
                let target = daw_core::MidiLearnTarget::ClapParam {
                    track_id,
                    slot,
                    param_id: param.id,
                    plugin_uid: 0,
                };
                crate::midi_learn::paint_learn_overlay(
                    ui,
                    resp.rect,
                    self.midi_learn_target.as_ref() == Some(&target),
                    crate::midi_learn::mapping_badge_for(&self.project, &target).as_deref(),
                );
                if resp.clicked() {
                    let now = ui.input(|i| i.time);
                    self.arm_midi_learn(target, now);
                }
            }
            let primary_held =
                resp.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_down());
            *param_held |= resp.dragged() || primary_held;
            if resp.dragged() || primary_held {
                self.queue_param_auto_write(track_id, role_slot, param, f64::from(value));
            }
            if resp.changed() {
                edited.push((role_slot, param.id, f64::from(value)));
            }
        }
    }

    fn eq_face(
        &mut self,
        ui: &mut egui::Ui,
        track_id: u64,
        params: &[ClapParamInfo],
        edited: &mut Vec<(ClapPluginRole, u32, f64)>,
        held: &mut bool,
        role_slot: ClapPluginRole,
    ) {
        let by_id = |id: u32, fallback: f64| {
            params
                .iter()
                .find(|p| p.id == id)
                .map_or(fallback, |p| p.value)
        };
        let sr = 48_000.0_f32;
        let (rect, resp) =
            ui.allocate_exact_size(egui::vec2(210.0, 92.0), egui::Sense::click_and_drag());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 3.0, egui::Color32::from_rgb(18, 22, 28));
        // Live spectrum of this track (the engine analyzes the selected
        // track; the inspector shows the selected track's chain).
        if let Some(channels) = &self.channels {
            let sample_rate = self
                .audio_host
                .as_ref()
                .map_or(48_000, |host| host.sample_rate);
            let now = ui.input(|i| i.time);
            self.device_chain
                .spectrum
                .update(&channels.telemetry, sample_rate, now);
        }
        if let Some(levels) = self.device_chain.spectrum.levels_for(track_id) {
            crate::spectrum::paint(&painter, rect, levels);
            ui.ctx().request_repaint();
        }
        if let Some(peaks) = self.device_chain.spectrum.peak_hold_for(track_id) {
            crate::spectrum::paint_peak_hold(&painter, rect, peaks);
        }
        const POINTS: usize = crate::spectrum::POINTS;
        let mut points: Vec<egui::Pos2> = Vec::with_capacity(POINTS + 1);
        for i in 0..=POINTS {
            let frac = i as f32 / POINTS as f32;
            let freq = 20.0 * (1000.0_f32).powf(frac);
            let db = eq_response_db(params, freq, sr) as f32;
            let x = rect.left() + frac * rect.width();
            let y = rect.center().y - (db / 18.0).clamp(-1.0, 1.0) * rect.height() * 0.45;
            points.push(egui::pos2(x, y));
        }
        painter.add(egui::Shape::line(
            points,
            egui::Stroke::new(1.5, role::ACCENT),
        ));
        painter.hline(
            rect.x_range(),
            rect.center().y,
            egui::Stroke::new(0.75, egui::Color32::from_rgb(64, 72, 86)),
        );
        // Draggable peaking handles (low-mid ids 4/5/6, high-mid ids 7/8/9);
        // mouse wheel over a handle adjusts its Q.
        let handles: [(u32, u32, u32, f64, f64); 2] =
            [(4, 5, 6, 400.0, 1.0), (7, 8, 9, 2500.0, 1.0)];
        let handle_pos = |freq: f32, gain: f32| {
            let x = rect.left()
                + ((freq.max(20.0).ln() - 20.0_f32.ln()) / (20_000.0_f32.ln() - 20.0_f32.ln()))
                    * rect.width();
            let y = rect.center().y - (gain / 18.0).clamp(-1.0, 1.0) * rect.height() * 0.45;
            egui::pos2(x, y)
        };
        for (freq_id, gain_id, q_id, freq_fb, q_fb) in handles {
            let center = handle_pos(by_id(freq_id, freq_fb) as f32, by_id(gain_id, 0.0) as f32);
            painter.circle_filled(center, 4.5, role::ACCENT);
            if resp.hovered()
                && let Some(pos) = resp.hover_pos()
                && pos.distance(center) < 9.0
            {
                let scroll = ui.input(|i| i.smooth_scroll_delta.y);
                if scroll != 0.0 {
                    let q = by_id(q_id, q_fb).clamp(0.3, 8.0);
                    let new_q = (q * (1.0 + f64::from(scroll) * 0.02)).clamp(0.3, 8.0);
                    edited.push((role_slot, q_id, new_q));
                    if let Some(info) = params.iter().find(|p| p.id == q_id) {
                        self.queue_param_auto_write(track_id, role_slot, info, new_q);
                    }
                    *held = true;
                }
            }
        }
        // Lock onto the grabbed handle for the whole drag: re-picking the
        // nearest handle per frame lets the band switch (and edits stop)
        // when the pointer outruns the handle's current position.
        if resp.drag_started()
            && let Some(pos) = resp.interact_pointer_pos()
        {
            let mut best: Option<(usize, f32)> = None;
            for (index, (freq_id, gain_id, _, freq_fb, _)) in handles.iter().enumerate() {
                let center = handle_pos(
                    by_id(*freq_id, *freq_fb) as f32,
                    by_id(*gain_id, 0.0) as f32,
                );
                let dist = pos.distance(center);
                if best.is_none_or(|(_, d)| dist < d) {
                    best = Some((index, dist));
                }
            }
            self.device_chain.eq_drag = match best {
                Some((index, dist)) if dist < 26.0 => Some((track_id, role_slot, index)),
                _ => None,
            };
        }
        if !ui.input(|i| i.pointer.primary_down())
            || self
                .device_chain
                .eq_drag
                .is_some_and(|(drag_track, _, _)| drag_track != track_id)
        {
            self.device_chain.eq_drag = None;
        }
        if resp.dragged()
            && let Some(pos) = resp.interact_pointer_pos()
        {
            *held = true;
            let active = eq_drag_active_handle(self.device_chain.eq_drag, track_id, role_slot);
            if let Some(index) = active {
                let (freq_id, gain_id, _, _, _) = handles[index];
                let frac_x = ((pos.x - rect.left()) / rect.width()).clamp(0.0, 1.0);
                let freq = 20.0 * (1000.0_f32).powf(frac_x);
                let gain =
                    ((rect.center().y - pos.y) / (rect.height() * 0.45)).clamp(-1.0, 1.0) * 18.0;
                edited.push((role_slot, freq_id, f64::from(freq)));
                edited.push((role_slot, gain_id, f64::from(gain)));
                // One live-write session at a time: the drag writes the gain
                // lane; the freq edit still lands via SetParam and its lane
                // switch-off is handled with the other edited params.
                if let Some(info) = params.iter().find(|p| p.id == gain_id) {
                    self.queue_param_auto_write(track_id, role_slot, info, f64::from(gain));
                }
            }
        }
        if resp.drag_stopped() {
            self.device_chain.eq_drag = None;
        }
        // Musical-note hover crosshair (Feature 3).
        if let Some(pos) = resp.hover_pos()
            && rect.contains(pos)
        {
            let frac = ((pos.x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0);
            let freq_hz = 20.0 * 1000.0_f32.powf(frac);
            let gain_db = eq_response_db(params, freq_hz, sr) as f32;
            crate::spectrum::paint_eq_crosshair(&painter, rect, pos, freq_hz, gain_db);
        }
        ui.weak("Drag a band handle: freq/gain · wheel on a handle: Q");
    }

    /// Rolling gain-reduction ribbon: filled area + line over the last
    /// [`Self::GR_HISTORY_LEN`] samples (Feature 3).
    const GR_HISTORY_LEN: usize = 96;

    fn paint_gr_ribbon(
        painter: &egui::Painter,
        rect: egui::Rect,
        history: &std::collections::VecDeque<f32>,
        max_db: f32,
    ) {
        painter.rect_filled(rect, 4.0, crate::theme::palette::BG0);
        painter.rect_stroke(
            rect,
            4.0,
            egui::Stroke::new(1.0, crate::theme::palette::BORDER),
            egui::StrokeKind::Inside,
        );
        if history.len() < 2 {
            return;
        }
        let fill = egui::Color32::from_rgba_unmultiplied(232, 92, 92, 55);
        let line = egui::Color32::from_rgb(245, 118, 102);
        let n = (Self::GR_HISTORY_LEN - 1).max(1) as f32;
        let offset = Self::GR_HISTORY_LEN.saturating_sub(history.len());
        let mut outline = Vec::with_capacity(history.len());
        for (i, &gr) in history.iter().enumerate() {
            let x = rect.left() + rect.width() * ((offset + i) as f32 / n);
            let frac = (gr / max_db.max(1.0)).clamp(0.0, 1.0);
            let y = rect.top() + rect.height() * frac;
            let pt = egui::pos2(x, y);
            outline.push(pt);
            if i > 0 {
                let prev = outline[i - 1];
                painter.add(egui::Shape::convex_polygon(
                    vec![
                        egui::pos2(prev.x, rect.top()),
                        egui::pos2(pt.x, rect.top()),
                        pt,
                        prev,
                    ],
                    fill,
                    egui::Stroke::NONE,
                ));
            }
        }
        painter.add(egui::Shape::line(outline, egui::Stroke::new(1.5, line)));
    }

    fn dynamics_face(
        &mut self,
        ui: &mut egui::Ui,
        params: &[ClapParamInfo],
        instance_id: u64,
        limiter: bool,
    ) {
        let by_id = |id: u32, fallback: f64| {
            params
                .iter()
                .find(|p| p.id == id)
                .map_or(fallback, |p| p.value)
        };
        let (rect, _) = ui.allocate_exact_size(egui::vec2(210.0, 80.0), egui::Sense::hover());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 3.0, egui::Color32::from_rgb(18, 22, 28));
        let mut line_points: Vec<egui::Pos2> = Vec::with_capacity(33);
        for i in 0..=32 {
            let in_db = -60.0 + (i as f32) * (60.0 / 32.0);
            let out_db = if limiter {
                let drive = by_id(daw_plugins::host_api::dynamics::LIMITER_DRIVE, 0.0) as f32;
                let ceiling = by_id(daw_plugins::host_api::dynamics::LIMITER_CEILING, -0.3) as f32;
                (in_db + drive).min(ceiling) - drive
            } else {
                let threshold =
                    by_id(daw_plugins::host_api::dynamics::COMPRESSOR_THRESHOLD, -18.0) as f32;
                let ratio = by_id(daw_plugins::host_api::dynamics::COMPRESSOR_RATIO, 4.0) as f32;
                let knee = by_id(daw_plugins::host_api::dynamics::COMPRESSOR_KNEE, 6.0) as f32;
                let makeup = by_id(daw_plugins::host_api::dynamics::COMPRESSOR_MAKEUP, 0.0) as f32;
                in_db - daw_plugins::gain_reduction(in_db, threshold, ratio, knee) + makeup
            };
            let x = rect.left() + ((in_db + 60.0) / 60.0) * rect.width();
            let y = rect.bottom() - ((out_db + 60.0) / 60.0).clamp(0.0, 1.0) * rect.height();
            line_points.push(egui::pos2(x, y));
        }
        painter.add(egui::Shape::line(
            line_points,
            egui::Stroke::new(1.5, role::ACCENT),
        ));
        // Live gain-reduction bar from the meter parameter.
        let gr = self.chain_meter(instance_id);
        let frac = (gr / 24.0).clamp(0.0, 1.0);
        let bar = egui::Rect::from_min_size(
            egui::pos2(rect.left() + 4.0, rect.bottom() - 10.0),
            egui::vec2(rect.width() - 8.0, 5.0),
        );
        painter.rect_filled(bar, 2.0, egui::Color32::from_rgb(42, 48, 60));
        if frac > 0.0 {
            painter.rect_filled(
                egui::Rect::from_min_size(bar.min, egui::vec2(bar.width() * frac, bar.height())),
                2.0,
                role::RECORD,
            );
        }
        // Rolling GR ribbon, sampled at ~30 Hz (Feature 3).
        let now = ui.input(|i| i.time);
        let sampled = {
            let last = self
                .device_chain
                .gr_last_sample
                .entry(instance_id)
                .or_insert(0.0);
            if now - *last >= 1.0 / 30.0 {
                *last = now;
                true
            } else {
                false
            }
        };
        if sampled {
            let history = self.device_chain.gr_history.entry(instance_id).or_default();
            history.push_back(gr.max(0.0));
            while history.len() > Self::GR_HISTORY_LEN {
                history.pop_front();
            }
        }
        let (ribbon_rect, _) =
            ui.allocate_exact_size(egui::vec2(rect.width(), 26.0), egui::Sense::hover());
        let ribbon_painter = ui.painter_at(ribbon_rect);
        if let Some(history) = self.device_chain.gr_history.get(&instance_id) {
            Self::paint_gr_ribbon(&ribbon_painter, ribbon_rect, history, 24.0);
            let still_active = gr > 0.05 || history.back().is_some_and(|&last| last > 0.05);
            if still_active {
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(33));
            }
        }
        ui.label(format!("GR {gr:.1} dB"));
    }

    fn drums_face(&mut self, ui: &mut egui::Ui, meter: f32, request: &mut Option<ChainRequest>) {
        const PADS: [(u8, &str); 12] = [
            (36, "Kick"),
            (38, "Snare"),
            (39, "Clap"),
            (37, "Rim"),
            (42, "Closed"),
            (46, "Open"),
            (41, "Tom Lo"),
            (45, "Tom Mid"),
            (48, "Tom Hi"),
            (49, "Crash"),
            (51, "Ride"),
            (56, "Cowbell"),
        ];
        let mask = meter as u32;
        for row in PADS.chunks(4) {
            ui.horizontal(|ui| {
                for &(key, name) in row {
                    let piece_idx = drum_piece_index(key);
                    let flashing = mask & (1 << piece_idx) != 0;
                    if ui
                        .add(Button::new(name).small().toggled(
                            flashing,
                            role::RECORD,
                            OnStyle::Solid,
                        ))
                        .clicked()
                    {
                        *request = Some(ChainRequest::DrumTap(key));
                    }
                }
            });
        }
    }

    fn sampler_face(
        &mut self,
        ui: &mut egui::Ui,
        instance_id: u64,
        cfg: &ClapPluginConfig,
        params: &[ClapParamInfo],
    ) {
        let peaks = self.sampler_peaks_for(instance_id, cfg);
        let (rect, _) = ui.allocate_exact_size(egui::vec2(210.0, 64.0), egui::Sense::hover());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 3.0, egui::Color32::from_rgb(18, 22, 28));
        if peaks.is_empty() {
            ui.weak("No sample loaded");
            return;
        }
        let start = params.iter().find(|p| p.id == 2).map_or(0.0, |p| p.value) as f32;
        let end = params.iter().find(|p| p.id == 3).map_or(1.0, |p| p.value) as f32;
        let mid = rect.center().y;
        for (i, (lo, hi)) in peaks.iter().enumerate() {
            let x = rect.left() + (i as f32 / peaks.len().max(1) as f32) * rect.width();
            painter.vline(
                x,
                (mid - hi * rect.height() * 0.45)..=(mid - lo * rect.height() * 0.45),
                egui::Stroke::new(1.0, role::ACCENT),
            );
        }
        for frac in [start, end] {
            let x = rect.left() + frac.clamp(0.0, 1.0) * rect.width();
            painter.vline(x, rect.y_range(), egui::Stroke::new(1.5, role::RECORD));
        }
    }

    fn sampler_peaks_for(&mut self, instance_id: u64, cfg: &ClapPluginConfig) -> Vec<(f32, f32)> {
        let blob = &cfg.state_blob;
        if let Some((weak, len, peaks)) = self.device_chain.sampler_peaks.get(&instance_id)
            && *len == blob.len()
            && weak.strong_count() > 0
            && std::sync::Weak::ptr_eq(weak, &std::sync::Arc::downgrade(blob))
        {
            return peaks.clone();
        }
        let peaks = match daw_engine::sample_refs::sampler_sample_ref(blob) {
            // Reference form: draw from the decoded file (cached at load).
            Some(sample) => {
                // Not decoded yet (e.g. a bypassed mount): do not cache an
                // empty waveform under this blob, or unbypassing would show
                // a blank peak display forever.
                let Some(audio) = self
                    .audio_cache
                    .get_cached(std::path::Path::new(&sample.path))
                else {
                    return Vec::new();
                };
                let peaks = daw_engine::sample_refs::window_peaks(audio, &sample, 128);
                if peaks.is_empty() {
                    return peaks;
                }
                peaks
            }
            None => decode_sampler_peaks(blob, 128),
        };
        self.device_chain.sampler_peaks.insert(
            instance_id,
            (std::sync::Arc::downgrade(blob), blob.len(), peaks.clone()),
        );
        peaks
    }

    fn drum_rack_metas_for(
        &mut self,
        instance_id: u64,
        cfg: &ClapPluginConfig,
    ) -> [DrumPadMeta; daw_plugins::PAD_COUNT] {
        let blob = &cfg.state_blob;
        if let Some((weak, len, metas)) = self.device_chain.drum_rack_metas.get(&instance_id)
            && *len == blob.len()
            && weak.strong_count() > 0
            && std::sync::Weak::ptr_eq(weak, &std::sync::Arc::downgrade(blob))
        {
            return (**metas).clone();
        }
        let metas = daw_engine::sample_refs::pad_metas(blob);
        self.device_chain.drum_rack_metas.insert(
            instance_id,
            (
                std::sync::Arc::downgrade(blob),
                blob.len(),
                Box::new(metas.clone()),
            ),
        );
        metas
    }

    fn drum_pad_peaks_for(
        &mut self,
        instance_id: u64,
        cfg: &ClapPluginConfig,
        pad: usize,
    ) -> Vec<(f32, f32)> {
        let blob = &cfg.state_blob;
        if let Some((weak, len, cached_pad, peaks)) =
            self.device_chain.drum_pad_peaks.get(&instance_id)
            && *len == blob.len()
            && *cached_pad == pad
            && weak.strong_count() > 0
            && std::sync::Weak::ptr_eq(weak, &std::sync::Arc::downgrade(blob))
        {
            return peaks.clone();
        }
        let peaks = match daw_engine::sample_refs::pad_sample_ref(blob, pad) {
            Some(sample) => {
                let Some(audio) = self
                    .audio_cache
                    .get_cached(std::path::Path::new(&sample.path))
                else {
                    return Vec::new();
                };
                let peaks = daw_engine::sample_refs::window_peaks(audio, &sample, 96);
                if peaks.is_empty() {
                    return peaks;
                }
                peaks
            }
            None => daw_engine::clap_host::decode_pad_peaks(blob.as_ref(), pad, 96),
        };
        self.device_chain.drum_pad_peaks.insert(
            instance_id,
            (
                std::sync::Arc::downgrade(blob),
                blob.len(),
                pad,
                peaks.clone(),
            ),
        );
        peaks
    }

    #[allow(clippy::too_many_arguments)]
    fn drum_rack_face(
        &mut self,
        ui: &mut egui::Ui,
        track_id: u64,
        instance_id: u64,
        cfg: &ClapPluginConfig,
        params: &[ClapParamInfo],
        meter: f32,
        request: &mut Option<ChainRequest>,
        edited: &mut Vec<(ClapPluginRole, u32, f64)>,
        param_held: &mut bool,
        role_slot: ClapPluginRole,
    ) {
        let metas = self.drum_rack_metas_for(instance_id, cfg);
        if self.samples.dragging {
            self.device_chain.drum_rack_pad_drop = None;
        }
        let mask = meter as u32;
        let selected = self
            .device_chain
            .selected_drum_pad
            .min(daw_plugins::PAD_COUNT - 1);
        let mut selected_now = selected;
        let mut commit: Option<(usize, DrumPadMeta)> = None;
        let mut discrete = false;
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                for row in [
                    [12_usize, 13, 14, 15],
                    [8, 9, 10, 11],
                    [4, 5, 6, 7],
                    [0, 1, 2, 3],
                ] {
                    ui.horizontal(|ui| {
                        for pad in row {
                            let meta = &metas[pad];
                            let (rect, resp) = ui
                                .allocate_exact_size(egui::vec2(58.0, 44.0), egui::Sense::click());
                            let active = mask & (1 << pad) != 0;
                            let pad_flash = self
                                .pitch_flash
                                .get(usize::from(daw_plugins::RACK_BASE_KEY) + pad)
                                .copied()
                                .unwrap_or(0.0)
                                .clamp(0.0, 1.0);
                            let painter = ui.painter_at(rect);
                            painter.rect_filled(
                                rect,
                                3.0,
                                if active {
                                    theme::role::RECORD.gamma_multiply(0.55)
                                } else if pad_flash > 0.0 {
                                    theme::mix(
                                        egui::Color32::from_rgb(30, 35, 44),
                                        theme::role::ACCENT,
                                        pad_flash * 0.8,
                                    )
                                } else if pad == selected {
                                    theme::role::ACCENT.gamma_multiply(0.28)
                                } else {
                                    egui::Color32::from_rgb(30, 35, 44)
                                },
                            );
                            let hovering_drop = self.samples.dragging
                                && ui
                                    .ctx()
                                    .pointer_latest_pos()
                                    .is_some_and(|pos| rect.contains(pos));
                            if hovering_drop {
                                self.device_chain.drum_rack_pad_drop = Some((track_id, pad));
                                painter.rect_stroke(
                                    rect,
                                    3.0,
                                    egui::Stroke::new(2.0, theme::role::DROP_TARGET),
                                    egui::StrokeKind::Inside,
                                );
                            }
                            let name = if meta.name.is_empty() {
                                format!("Pad {}", pad + 1)
                            } else {
                                meta.name.clone()
                            };
                            let name: String = name.chars().take(8).collect();
                            painter.text(
                                rect.left_top() + egui::vec2(4.0, 3.0),
                                egui::Align2::LEFT_TOP,
                                name,
                                egui::FontId::proportional(10.0),
                                theme::palette::TEXT,
                            );
                            painter.text(
                                rect.left_bottom() + egui::vec2(4.0, -3.0),
                                egui::Align2::LEFT_BOTTOM,
                                drum_pad_key_label(pad),
                                egui::FontId::monospace(9.0),
                                theme::palette::TEXT_FAINT,
                            );
                            if meta.muted || meta.solo {
                                painter.text(
                                    rect.right_top() + egui::vec2(-4.0, 3.0),
                                    egui::Align2::RIGHT_TOP,
                                    if meta.muted { "M" } else { "S" },
                                    egui::FontId::proportional(9.0),
                                    if meta.muted {
                                        theme::role::MUTE
                                    } else {
                                        theme::role::SOLO
                                    },
                                );
                            }
                            if resp.clicked() {
                                selected_now = pad;
                                *request = Some(ChainRequest::DrumTap(
                                    daw_plugins::RACK_BASE_KEY + pad as u8,
                                ));
                            }
                            resp.context_menu(|ui| {
                                if ui.button("Load Sample…").clicked() {
                                    *request = Some(ChainRequest::DrumPadLoad(pad));
                                    ui.close();
                                }
                                if ui.button("Clear Pad").clicked() {
                                    *request = Some(ChainRequest::DrumPadClear(pad));
                                    ui.close();
                                }
                                let mut changed_meta = meta.clone();
                                if ui.checkbox(&mut changed_meta.muted, "Mute").changed() {
                                    *request = Some(ChainRequest::DrumPadCommit {
                                        pad,
                                        meta: changed_meta.clone(),
                                    });
                                    ui.close();
                                }
                                if ui.checkbox(&mut changed_meta.solo, "Solo").changed() {
                                    *request = Some(ChainRequest::DrumPadCommit {
                                        pad,
                                        meta: changed_meta,
                                    });
                                    ui.close();
                                }
                            });
                        }
                    });
                }
            });
            ui.separator();
            ui.vertical(|ui| {
                ui.set_width(230.0);
                // Flush an uncommitted draft when switching pads or when
                // the pointer is released with no text field focused, so
                // edits are never stranded or silently orphaned.
                if let Some((draft_instance, draft_pad, draft_meta)) =
                    self.device_chain.drum_pad_draft.clone()
                    && draft_instance == instance_id
                    && (selected_now != draft_pad
                        || (!ui.input(|i| i.pointer.primary_down())
                            && !ui.ctx().text_edit_focused()))
                {
                    commit = Some((draft_pad, draft_meta));
                    self.device_chain.drum_pad_draft = None;
                }
                let mut meta = match &self.device_chain.drum_pad_draft {
                    Some((draft_instance, draft_pad, meta))
                        if *draft_instance == instance_id && *draft_pad == selected =>
                    {
                        meta.clone()
                    }
                    _ => metas[selected].clone(),
                };
                ui.strong(format!(
                    "Pad {} · {}",
                    selected + 1,
                    drum_pad_key_label(selected)
                ));
                let peaks = self.drum_pad_peaks_for(instance_id, cfg, selected);
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(220.0, 48.0), egui::Sense::hover());
                let painter = ui.painter_at(rect);
                painter.rect_filled(rect, 3.0, egui::Color32::from_rgb(18, 22, 28));
                if peaks.is_empty() {
                    ui.weak("Drop a sample on a pad, or Load Sample…");
                } else {
                    let mid = rect.center().y;
                    for (index, (lo, hi)) in peaks.iter().enumerate() {
                        let x =
                            rect.left() + (index as f32 / peaks.len().max(1) as f32) * rect.width();
                        painter.vline(
                            x,
                            (mid - hi * rect.height() * 0.45)..=(mid - lo * rect.height() * 0.45),
                            egui::Stroke::new(1.0, theme::role::ACCENT),
                        );
                    }
                    for frac in [meta.start_frac, meta.end_frac] {
                        let x = rect.left() + frac.clamp(0.0, 1.0) * rect.width();
                        painter.vline(
                            x,
                            rect.y_range(),
                            egui::Stroke::new(1.5, theme::role::RECORD),
                        );
                    }
                }
                let mut changed = false;
                let mut row = |ui: &mut egui::Ui,
                               label: &str,
                               value: &mut f32,
                               range: std::ops::RangeInclusive<f32>,
                               suffix: &'static str| {
                    ui.horizontal(|ui| {
                        theme::caption_fixed(ui, label);
                        let resp = ui.add(
                            egui::DragValue::new(value)
                                .range(range)
                                .speed(0.05)
                                .custom_formatter(move |v, _| format!("{v:.2}{suffix}")),
                        );
                        changed |= resp.changed();
                        discrete |= resp.drag_stopped();
                    });
                };
                row(ui, "Gain", &mut meta.gain_db, -24.0..=6.0, " dB");
                row(ui, "Pan", &mut meta.pan, -1.0..=1.0, "");
                row(ui, "Pitch", &mut meta.pitch_semitones, -24.0..=24.0, " st");
                row(ui, "Start", &mut meta.start_frac, 0.0..=1.0, "");
                row(ui, "End", &mut meta.end_frac, 0.0..=1.0, "");
                row(ui, "Decay", &mut meta.decay_secs, 0.0..=10.0, " s");
                discrete |= ui.checkbox(&mut meta.one_shot, "One-Shot").changed();
                discrete |= ui.checkbox(&mut meta.reverse, "Reverse").changed();
                let mut choke = i32::from(meta.choke_group);
                let choke_resp = ui.add(
                    egui::DragValue::new(&mut choke)
                        .range(0..=4)
                        .prefix("Choke "),
                );
                discrete |= choke_resp.drag_stopped();
                if choke_resp.changed() {
                    meta.choke_group = u8::try_from(choke).unwrap_or(0);
                    changed = true;
                }
                if meta.end_frac <= meta.start_frac {
                    meta.end_frac = (meta.start_frac + 0.01).min(1.0);
                }
                if changed {
                    self.device_chain.drum_pad_draft = Some((instance_id, selected, meta.clone()));
                }
                if discrete || (changed && !ui.input(|i| i.pointer.primary_down())) {
                    commit = Some((selected, meta.clone()));
                    self.device_chain.drum_pad_draft = None;
                }
                ui.horizontal(|ui| {
                    if ui.add(Button::new("Load Sample…").small()).clicked() {
                        *request = Some(ChainRequest::DrumPadLoad(selected));
                    }
                    if ui.add(Button::danger("Clear Pad").small()).clicked() {
                        *request = Some(ChainRequest::DrumPadClear(selected));
                    }
                });
            });
        });
        ui.horizontal_wrapped(|ui| {
            for id in [16_u32, 17, 18, 19] {
                let Some(param) = params.iter().find(|p| p.id == id) else {
                    continue;
                };
                let mut value = param.value;
                let resp = ui.add(
                    egui::Slider::new(&mut value, param.min_value..=param.max_value)
                        .text(&param.name),
                );
                let primary_held =
                    resp.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_down());
                *param_held |= resp.dragged() || primary_held;
                if resp.dragged() || primary_held {
                    self.queue_param_auto_write(track_id, role_slot, param, value);
                }
                if resp.changed() {
                    edited.push((role_slot, id, value));
                }
            }
        });
        if let Some((pad, meta)) = commit {
            *request = Some(ChainRequest::DrumPadCommit { pad, meta });
        }
        self.device_chain.selected_drum_pad = selected_now;
    }

    fn commit_drum_pad_meta(&mut self, track_id: u64, pad: usize, meta: DrumPadMeta) {
        self.snapshot_clap_states_into_project();
        let before = self.project.clone();
        let Some(cfg) = self
            .project
            .track_mut(track_id)
            .and_then(|track| track.clap_instrument.as_mut())
        else {
            return;
        };
        cfg.state_blob =
            daw_engine::sample_refs::update_pad_meta(&cfg.state_blob, pad, &meta).into();
        self.commit_edit(
            &before,
            crate::edit::Sync::CLAP | crate::edit::Sync::SEQUENCE,
        );
    }

    fn commit_drum_pad_clear(&mut self, track_id: u64, pad: usize) {
        self.snapshot_clap_states_into_project();
        let before = self.project.clone();
        let Some(cfg) = self
            .project
            .track_mut(track_id)
            .and_then(|track| track.clap_instrument.as_mut())
        else {
            return;
        };
        cfg.state_blob = daw_engine::sample_refs::clear_pad(&cfg.state_blob, pad).into();
        self.commit_edit(
            &before,
            crate::edit::Sync::CLAP | crate::edit::Sync::SEQUENCE,
        );
    }

    /// Decodes `path` and loads it onto one drum-rack pad as one undo step.
    /// Loads `path` onto drum rack `pad`: applied at once when the file is
    /// already decoded, otherwise decoded on the media thread and applied by
    /// `poll_media` when it lands (no UI freeze on long files).
    pub(crate) fn load_drum_pad_sample(
        &mut self,
        track_id: u64,
        pad: usize,
        path: std::path::PathBuf,
        ui_time: f64,
    ) {
        if let Some(decoded) = self.audio_cache.get_cached(&path).cloned() {
            self.apply_drum_pad_sample(track_id, pad, &path, &decoded, ui_time);
        } else if self.media_loader.request(
            path.clone(),
            crate::media::MediaUse::DrumPadSample { track_id, pad },
        ) {
            self.set_status(
                format!("Loading {}…", crate::project_files::media_name(&path)),
                false,
                ui_time,
            );
        }
    }

    /// Points drum rack `pad` at a decoded sample file (one undo step).
    pub(crate) fn apply_drum_pad_sample(
        &mut self,
        track_id: u64,
        pad: usize,
        path: &std::path::Path,
        decoded: &daw_core::DecodedAudio,
        ui_time: f64,
    ) {
        let is_drum_rack = self
            .project
            .track(track_id)
            .and_then(|track| track.clap_instrument.as_ref())
            .is_some_and(|cfg| cfg.plugin_id == daw_plugins::DRUM_RACK_ID);
        if !is_drum_rack {
            self.set_status("Drum Rack slot no longer exists", true, ui_time);
            return;
        }
        let frames = decoded.left_slice().len().min(decoded.right_slice().len());
        if frames > daw_plugins::MAX_PAD_FRAMES {
            self.set_status(
                format!(
                    "Sample is too long for a drum pad ({} frames, max {})",
                    frames,
                    daw_plugins::MAX_PAD_FRAMES
                ),
                true,
                ui_time,
            );
            return;
        }
        // Reject up front (instead of a silent no-op in replace_pad
        // plus a false "Loaded" status) when the rack would exceed
        // its total-frame memory cap.
        let other_frames = {
            let Some(cfg) = self
                .project
                .track_mut(track_id)
                .and_then(|track| track.clap_instrument.as_mut())
            else {
                return;
            };
            daw_engine::sample_refs::pad_sample_frames(&cfg.state_blob)
                .iter()
                .enumerate()
                .filter(|(index, _)| *index != pad)
                .map(|(_, frames)| *frames)
                .sum::<usize>()
        };
        if other_frames.saturating_add(frames) > daw_plugins::MAX_RACK_TOTAL_FRAMES {
            self.set_status(
                "Drum rack sample memory limit reached; clear another pad first",
                true,
                ui_time,
            );
            return;
        }
        let name = crate::project_files::media_name(path);
        self.snapshot_clap_states_into_project();
        let before = self.project.clone();
        let Some(cfg) = self
            .project
            .track_mut(track_id)
            .and_then(|track| track.clap_instrument.as_mut())
        else {
            return;
        };
        let metas = daw_engine::sample_refs::pad_metas(&cfg.state_blob);
        let mut meta = metas[pad].clone();
        meta.name = name;
        // The project references the file; the host expands it to
        // PCM when loading the rack.
        cfg.state_blob = daw_engine::sample_refs::set_pad_sample_ref(
            &cfg.state_blob,
            pad,
            &meta,
            daw_engine::sample_refs::SampleRef {
                path: path.to_string_lossy().into_owned(),
                start_frame: 0,
                frames: u32::try_from(frames).unwrap_or(u32::MAX),
            },
        )
        .into();
        self.commit_edit(
            &before,
            crate::edit::Sync::CLAP | crate::edit::Sync::SEQUENCE,
        );
        self.set_status(
            format!("Loaded sample onto drum pad {}", pad + 1),
            false,
            ui_time,
        );
    }

    fn apply_chain_request(&mut self, track_id: u64, request: ChainRequest, ui_time: f64) {
        match request {
            ChainRequest::BuiltinPreset { role, params } => {
                // Same semantics as the floating editor's preset bar:
                // blob = defaults + curated overrides, one undo step.
                self.snapshot_clap_states_into_project();
                let before = self.project.clone();
                let plugin_id =
                    crate::clap_ui::project_plugin_slot_mut(&mut self.project, track_id, role)
                        .map(|cfg| cfg.plugin_id.clone());
                let Some(blob) = plugin_id
                    .as_deref()
                    .and_then(|id| daw_plugins::preset_state(id, params))
                else {
                    return;
                };
                if let Some(cfg) =
                    crate::clap_ui::project_plugin_slot_mut(&mut self.project, track_id, role)
                {
                    // Same merge as the floating editor: a factory preset
                    // changes parameters, never the loaded sample.
                    let merged = daw_plugins::merge_preset_state(&cfg.state_blob, &blob);
                    cfg.state_blob = merged.into();
                }
                self.commit_edit(&before, crate::edit::Sync::CLAP);
                // Refresh the cached parameter listing for this instance.
                if let Some(instance_id) = self
                    .clap
                    .mounted
                    .get(&(track_id, role))
                    .map(|rec| rec.instance_id)
                {
                    self.device_chain.param_cache.remove(&instance_id);
                }
            }
            ChainRequest::SynthPreset(index) => {
                // One preset pill = exactly one undo step (single commit).
                let Some(preset) = SYNTH_CARD_PRESETS.get(index) else {
                    return;
                };
                let before = self.project.clone();
                let Some(track) = self.project.track_mut(track_id) else {
                    return;
                };
                track.patch.waveform = preset.waveform;
                track.patch.adsr = daw_core::AdsrParams {
                    attack_secs: preset.attack_secs,
                    decay_secs: preset.decay_secs,
                    sustain_level: preset.sustain_level,
                    release_secs: preset.release_secs,
                }
                .sanitized();
                track.patch.gain = preset.gain.clamp(0.0, 1.0);
                track.filter = preset.filter.sanitized();
                let (waveform, adsr, gain, filter) = (
                    track.patch.waveform,
                    track.patch.adsr,
                    track.patch.gain,
                    track.filter,
                );
                self.send_command(Command::SetTrackWaveform { track_id, waveform });
                self.send_command(Command::SetTrackAdsr { track_id, adsr });
                self.send_command(Command::SetTrackGain { track_id, gain });
                self.send_command(Command::SetTrackFilter { track_id, filter });
                self.commit_edit(&before, crate::edit::Sync::TRACKS);
            }
            ChainRequest::ToggleBypass(slot) => {
                self.snapshot_clap_states_into_project();
                let before = self.project.clone();
                if let Some(track) = self.project.track_mut(track_id) {
                    match slot {
                        Some(idx) => {
                            if let Some(cfg) = track.clap_effects.get_mut(idx) {
                                cfg.bypassed = !cfg.bypassed;
                            }
                        }
                        None => {
                            if let Some(cfg) = track.clap_instrument.as_mut() {
                                cfg.bypassed = !cfg.bypassed;
                            }
                        }
                    }
                }
                self.commit_edit(
                    &before,
                    crate::edit::Sync::CLAP | crate::edit::Sync::SEQUENCE,
                );
            }
            ChainRequest::ToggleIsolated(slot) => {
                self.snapshot_clap_states_into_project();
                let before = self.project.clone();
                if let Some(track) = self.project.track_mut(track_id) {
                    match slot {
                        Some(idx) => {
                            if let Some(cfg) = track.clap_effects.get_mut(idx) {
                                cfg.isolated = !cfg.isolated;
                            }
                        }
                        None => {
                            if let Some(cfg) = track.clap_instrument.as_mut() {
                                cfg.isolated = !cfg.isolated;
                            }
                        }
                    }
                }
                self.commit_edit(
                    &before,
                    crate::edit::Sync::CLAP | crate::edit::Sync::SEQUENCE,
                );
            }
            ChainRequest::RemoveEffect(index) => {
                // Capture live plug-in state before the chain mutates, so
                // undo restores the removed effect's settings too.
                self.snapshot_clap_states_into_project();
                let before = self.project.clone();
                if let Some(track) = self.project.track_mut(track_id)
                    && index < track.clap_effects.len()
                {
                    track.clap_effects.remove(index);
                }
                // Keep the floating editor attached to its plug-in (or
                // close it when that plug-in was removed).
                match self.clap.editor_slot {
                    Some((owner, ClapPluginRole::Effect(i)))
                        if owner == track_id && usize::from(i) == index =>
                    {
                        self.clap.editor_slot = None;
                    }
                    Some((owner, ClapPluginRole::Effect(i)))
                        if owner == track_id && usize::from(i) > index =>
                    {
                        self.clap.editor_slot = Some((track_id, ClapPluginRole::Effect(i - 1)));
                    }
                    _ => {}
                }
                self.commit_edit(
                    &before,
                    crate::edit::Sync::CLAP
                        | crate::edit::Sync::SEQUENCE
                        | crate::edit::Sync::MODULATION,
                );
            }
            ChainRequest::MoveEffect(index, dir) => {
                self.snapshot_clap_states_into_project();
                let before = self.project.clone();
                if let Some(track) = self.project.track_mut(track_id) {
                    let len = track.clap_effects.len();
                    let can_move = (dir < 0 && index > 0) || (dir > 0 && index + 1 < len);
                    if dir < 0 && index > 0 {
                        track.clap_effects.swap(index, index - 1);
                    } else if dir > 0 && index + 1 < len {
                        track.clap_effects.swap(index, index + 1);
                    }
                    if can_move {
                        // Follow the moved plug-in in the floating editor.
                        let other = (index as i32 + dir) as u8;
                        match self.clap.editor_slot {
                            Some((owner, ClapPluginRole::Effect(i)))
                                if owner == track_id && usize::from(i) == index =>
                            {
                                self.clap.editor_slot =
                                    Some((track_id, ClapPluginRole::Effect(other)));
                            }
                            Some((owner, ClapPluginRole::Effect(i)))
                                if owner == track_id && i == other =>
                            {
                                self.clap.editor_slot =
                                    Some((track_id, ClapPluginRole::Effect(index as u8)));
                            }
                            _ => {}
                        }
                    }
                }
                self.commit_edit(
                    &before,
                    crate::edit::Sync::CLAP
                        | crate::edit::Sync::SEQUENCE
                        | crate::edit::Sync::MODULATION,
                );
            }
            ChainRequest::AddEffect(discovered_idx) => {
                let Some(plugin) = self.clap.discovered.get(discovered_idx).cloned() else {
                    return;
                };
                self.snapshot_clap_states_into_project();
                let before = self.project.clone();
                if let Some(track) = self.project.track_mut(track_id)
                    && track.clap_effects.len() < MAX_TRACK_EFFECTS
                {
                    track.clap_effects.push(ClapPluginConfig {
                        bundle_path: plugin.path.to_string_lossy().into_owned(),
                        plugin_id: plugin.id,
                        plugin_name: plugin.name,
                        ..Default::default()
                    });
                }
                self.commit_edit(
                    &before,
                    crate::edit::Sync::CLAP | crate::edit::Sync::SEQUENCE,
                );
            }
            ChainRequest::OpenEditor(role_slot) => {
                self.clap.editor_slot = Some((track_id, role_slot));
            }
            ChainRequest::ToggleWindow(instance_id, title) => {
                if let Some(loaded) = self.clap.instances.get_mut(&instance_id) {
                    if loaded.editor_open() {
                        loaded.close_editor();
                    } else if let Err(err) = loaded.open_editor(&title) {
                        self.set_status(format!("Could not open editor: {err}"), true, ui_time);
                    }
                }
            }
            ChainRequest::DrumTap(key) => {
                self.send_command(Command::NoteOn {
                    track_id,
                    pitch: key,
                    velocity: 100,
                });
                self.send_command(Command::NoteOff {
                    track_id,
                    pitch: key,
                });
            }
            ChainRequest::DrumPadCommit { pad, meta } => {
                self.commit_drum_pad_meta(track_id, pad, meta);
            }
            ChainRequest::DrumPadClear(pad) => {
                self.commit_drum_pad_clear(track_id, pad);
            }
            ChainRequest::DrumPadLoad(pad) => {
                self.files.picker = Some(crate::project_files::FilePicker::LoadDrumPadSample(
                    track_id, pad,
                ));
            }
        }
    }
}

/// Pad label matching the rack's `C1..D#2` range (pad 0 = C1).
fn drum_pad_key_label(pad: usize) -> String {
    const NOTES: [&str; 12] = [
        "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
    ];
    let octave = 1 + pad / 12;
    format!("{}{octave}", NOTES[pad % 12])
}

/// GM drum key → PIECES index (mirrors `daw_plugins::drums::Piece::index`).
fn drum_piece_index(key: u8) -> usize {
    match key {
        36 => 0,      // Kick
        38 => 1,      // Snare
        39 => 2,      // Clap
        37 => 3,      // Rim
        42 => 4,      // ClosedHat
        46 => 5,      // OpenHat
        41 | 43 => 6, // TomLow
        45 => 7,      // TomMid (key 45 is low-mid tom in the map; pads use sequential slots)
        48 | 50 => 8, // TomHigh
        49 => 9,      // Crash
        51 => 10,     // Ride
        56 => 11,     // Cowbell
        _ => 0,
    }
}

/// Cascaded biquad magnitude response (dB) of the OverDAW EQ at `freq_hz`.
/// The handle actively dragged for `(track_id, role)`, if any. Keyed by
/// role as well as track so two EQs on one track never cross-drag, while
/// rendering the non-dragged EQ leaves the other EQ's drag intact.
pub(crate) fn eq_drag_active_handle(
    drag: Option<(u64, ClapPluginRole, usize)>,
    track_id: u64,
    role: ClapPluginRole,
) -> Option<usize> {
    drag.filter(|(drag_track, drag_role, _)| *drag_track == track_id && *drag_role == role)
        .map(|(_, _, index)| index)
}

pub(crate) fn eq_response_db(params: &[ClapParamInfo], freq_hz: f32, sample_rate: f32) -> f64 {
    let values: Vec<(u32, f64)> = params.iter().map(|param| (param.id, param.value)).collect();
    daw_plugins::host_api::eq::response_db(&values, freq_hz, sample_rate)
}

/// Min/max peaks per bucket from a sampler state blob.
fn decode_sampler_peaks(blob: &[u8], buckets: usize) -> Vec<(f32, f32)> {
    daw_plugins::host_api::sampler::peaks(blob, buckets)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synth_preset_applies_in_exactly_one_undo_step() {
        let mut app = DawApp::new();
        app.project = daw_core::Project::demo_4bar();
        let track_id = app.project.tracks[0].id;
        let before_wave = app.project.track(track_id).unwrap().patch.waveform;
        let before_len = app.history.undo_len();

        app.apply_chain_request(track_id, ChainRequest::SynthPreset(1), 0.0);

        assert_eq!(
            app.history.undo_len(),
            before_len + 1,
            "one preset pill is exactly one undo step"
        );
        let track = app.project.track(track_id).unwrap();
        assert_eq!(track.patch.waveform, daw_core::Waveform::Square);
        assert_eq!(track.patch.adsr.sustain_level, 0.35);
        assert!(track.filter.enabled);
        assert_eq!(track.filter.cutoff_hz, 900.0);
        let restored = app.history.undo(&app.project).unwrap();
        assert_eq!(
            restored.track(track_id).unwrap().patch.waveform,
            before_wave,
            "one Undo restores the pre-preset patch"
        );
    }

    #[test]
    fn builtin_clap_preset_applies_in_exactly_one_undo_step() {
        let mut app = DawApp::new();
        app.project = daw_core::Project::demo_4bar();
        let track_id = app.project.tracks[0].id;
        let plugin_id = daw_plugins::COMPRESSOR_ID;
        app.project
            .track_mut(track_id)
            .unwrap()
            .clap_effects
            .push(daw_core::ClapPluginConfig {
                plugin_id: plugin_id.to_owned(),
                ..Default::default()
            });
        let presets = daw_plugins::host_api::builtin_presets_for(plugin_id);
        let preset = &presets[0];
        let expected_blob = daw_plugins::preset_state(plugin_id, preset.params).unwrap();
        let before_len = app.history.undo_len();

        app.apply_chain_request(
            track_id,
            ChainRequest::BuiltinPreset {
                role: ClapPluginRole::Effect(0),
                params: preset.params,
            },
            0.0,
        );

        assert_eq!(app.history.undo_len(), before_len + 1);
        let cfg = &app.project.track(track_id).unwrap().clap_effects[0];
        assert_eq!(&cfg.state_blob[..], &expected_blob[..]);
        let restored = app.history.undo(&app.project).unwrap();
        assert!(
            restored.track(track_id).unwrap().clap_effects[0]
                .state_blob
                .is_empty(),
            "one Undo restores the pre-preset state"
        );
    }

    #[test]
    fn eq_response_matches_gain_at_band_centers() {
        // Flat EQ is transparent (0 dB everywhere).
        let flat: Vec<ClapParamInfo> = Vec::new();
        for freq in [50.0_f32, 1_000.0, 8_000.0] {
            let db = eq_response_db(&flat, freq, 48_000.0);
            assert!(db.abs() < 0.5, "flat EQ at {freq} Hz: {db} dB");
        }
        // A +6 dB low-mid peak at 400 Hz reads ~+6 dB at its center and
        // ~0 dB far away.
        let param = |id: u32, value: f64| ClapParamInfo {
            id,
            name: String::new(),
            module: String::new(),
            min_value: 0.0,
            max_value: 1.0,
            default_value: 0.0,
            value,
            display: String::new(),
            is_stepped: false,
            is_readonly: false,
        };
        let boosted = vec![param(5, 6.0)];
        let at_center = eq_response_db(&boosted, 400.0, 48_000.0);
        assert!(
            (at_center - 6.0).abs() < 0.5,
            "peak center reads {at_center} dB, want ~6"
        );
        let far = eq_response_db(&boosted, 12_000.0, 48_000.0);
        assert!(far.abs() < 1.5, "far from band reads {far} dB, want ~0");
    }

    fn app_with_read_param_lane() -> (DawApp, u64) {
        let mut app = DawApp::new();
        app.project = daw_core::Project::demo_4bar();
        let track_id = app.project.tracks[0].id;
        let mut lane = daw_core::AutomationLane {
            enabled: true,
            points: Vec::new(),
        };
        lane.insert_point(0, 0.25);
        app.project
            .track_mut(track_id)
            .unwrap()
            .param_automation
            .push(daw_core::ParamLane {
                plugin_uid: 0,
                slot: 1,
                param_id: 5,
                name: "Makeup".to_owned(),
                min: 0.0,
                max: 24.0,
                stepped: false,
                lane,
            });
        (app, track_id)
    }

    #[test]
    fn device_param_edit_switches_lane_off_and_snapshots_even_without_drag() {
        // Arrow-key edits never set `param_held`; they must still snapshot
        // (undoable) and switch the lane Off in the same step.
        let (mut app, track_id) = app_with_read_param_lane();

        app.apply_device_param_edits(track_id, &[(ClapPluginRole::Effect(0), 5, 12.0)], false);

        let track = app.project.track(track_id).unwrap();
        assert!(
            !track.param_automation[0].lane.enabled,
            "hand edit switches the lane Off"
        );
        assert_eq!(app.history.undo_len(), 1, "keyboard edit is undoable");
        let restored = app.history.undo(&app.project).unwrap();
        assert!(
            restored.track(track_id).unwrap().param_automation[0]
                .lane
                .enabled,
            "one Undo restores Read"
        );
    }

    #[test]
    fn device_param_edit_keeps_lane_read_while_touch_writing() {
        let (mut app, track_id) = app_with_read_param_lane();
        app.project.transport.playing = true;
        app.timeline.auto_write_mode = crate::timeline::AutoWriteMode::Touch;
        app.auto_session = Some(crate::auto_write::AutoWriteSession {
            track_id,
            kind: crate::auto_write::AutoLaneKind::Param {
                slot: 1,
                param_id: 5,
                min: 0.0,
                max: 24.0,
                stepped: false,
                name: "Makeup".to_owned(),
            },
            start_tick: 0,
            last_write_tick: 0,
            last_value: 0.0,
            last_call: 0.0,
            before: app.project.clone(),
            origin: None,
        });

        app.apply_device_param_edits(track_id, &[(ClapPluginRole::Effect(0), 5, 12.0)], true);

        assert!(
            app.project.track(track_id).unwrap().param_automation[0]
                .lane
                .enabled,
            "lane stays Read while Touch writes it"
        );

        // Frame-1 Touch: no session exists yet, but mode + playing must
        // still count as writing (the lane must not switch Off under the
        // first drag).
        app.auto_session = None;
        app.apply_device_param_edits(track_id, &[(ClapPluginRole::Effect(0), 5, 12.0)], true);
        assert!(
            app.project.track(track_id).unwrap().param_automation[0]
                .lane
                .enabled,
            "frame-1 Touch keeps the lane Read before any session exists"
        );
    }
    #[test]
    fn editor_slot_follows_chain_remove_and_move() {
        let mut app = DawApp::new();
        let track_id = app.project.tracks[0].id;
        app.project.track_mut(track_id).unwrap().clap_effects = vec![
            ClapPluginConfig::default(),
            ClapPluginConfig::default(),
            ClapPluginConfig::default(),
        ];
        // Removing effect 0 shifts the editor from effect 2 to effect 1.
        app.clap.editor_slot = Some((track_id, ClapPluginRole::Effect(2)));
        app.apply_chain_request(track_id, ChainRequest::RemoveEffect(0), 0.0);
        assert_eq!(
            app.clap.editor_slot,
            Some((track_id, ClapPluginRole::Effect(1)))
        );
        // Removing the edited effect itself closes the editor.
        app.apply_chain_request(track_id, ChainRequest::RemoveEffect(1), 0.0);
        assert_eq!(app.clap.editor_slot, None);
        // Moving an effect carries the editor with it.
        app.project.track_mut(track_id).unwrap().clap_effects =
            vec![ClapPluginConfig::default(), ClapPluginConfig::default()];
        app.clap.editor_slot = Some((track_id, ClapPluginRole::Effect(0)));
        app.apply_chain_request(track_id, ChainRequest::MoveEffect(0, 1), 0.0);
        assert_eq!(
            app.clap.editor_slot,
            Some((track_id, ClapPluginRole::Effect(1)))
        );
    }
    #[test]
    fn eq_drag_survives_rendering_second_eq_on_same_track() {
        let drag = Some((7, ClapPluginRole::Effect(0), 1));
        assert_eq!(
            eq_drag_active_handle(drag, 7, ClapPluginRole::Effect(0)),
            Some(1),
            "dragged EQ keeps its handle"
        );
        assert_eq!(
            eq_drag_active_handle(drag, 7, ClapPluginRole::Effect(1)),
            None,
            "second EQ on the same track does not steal the drag"
        );
        assert_eq!(
            eq_drag_active_handle(drag, 8, ClapPluginRole::Effect(0)),
            None,
            "another track never inherits the drag"
        );
    }
}
````

### FILE `crates/daw-ui/src/track_inspector.rs` (1227 lines, 63.4 KB)

````rust
//! Track controls, built-in synthesis, and plug-in rack layout.

use daw_core::{Command, Waveform};
use daw_engine::clap_host::ClapPluginRole;
use eframe::egui;

use crate::{
    DawApp, color_swatches, mixer, recording::set_track_armed, theme, track_accent_color,
    track_slider_undo,
};

impl DawApp {
    pub(super) fn show_track_inspector(
        &mut self,
        ui: &mut egui::Ui,
        ui_time: f64,
        compact: bool,
        gesture_active: &mut bool,
        discrete_edited: &mut bool,
    ) {
        if self.show_compact_inspector && compact {
            let ctx = ui.ctx();
            let mut open = true;
            egui::Window::new("Track Inspector")
                .open(&mut open)
                .collapsible(false)
                .default_width(245.0)
                .max_height((ctx.input(|i| i.content_rect().height()) - 110.0).max(180.0))
                .show(ctx, |ui| {
                    self.draw_track_inspector(ui, ui_time, gesture_active, discrete_edited);
                });
            self.show_compact_inspector = open;
        } else if !compact {
            let mut open = self.show_synth_panel;
            let shown = egui::Panel::left("synth_panel")
                .default_size(self.inspector_width)
                .min_size(240.0)
                .max_size(420.0)
                .frame(
                    egui::Frame::side_top_panel(ui.style())
                        .inner_margin(egui::Margin::symmetric(10, 8)),
                )
                .show_collapsible(ui, &mut open, |ui| {
                    self.draw_track_inspector(ui, ui_time, gesture_active, discrete_edited);
                });
            // Remember the width the user drags to (not the open/close animation).
            if open
                && self.show_synth_panel
                && let Some(shown) = shown
            {
                let width = shown.response.rect.width().round();
                if (240.0..=420.0).contains(&width) {
                    self.inspector_width = width;
                }
            }
            self.show_synth_panel = open;
        }
    }

    fn draw_track_inspector(
        &mut self,
        ui: &mut egui::Ui,
        ui_time: f64,
        gesture_active: &mut bool,
        discrete_edited: &mut bool,
    ) {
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
        egui::ScrollArea::vertical()
            .id_salt("synth_panel_scroll")
            .show(ui, |ui| {
                let mut pending_cmds = Vec::new();
                let mut auto_write_local: Option<(u64, crate::auto_write::AutoLaneKind, f32)> =
                    None;
                let mut synth_gesture = false;
                let mut synth_discrete = false;
                let mut arm_request: Option<(u64, bool)> = None;
                let mut midi_routing_changed = false;

                let midi_input_ports = self.midi.available_ports.clone();
                let midi_output_ports = self.enabled_midi_output_ports.clone();
                let device_channels = self
                    .recording
                    .live_input
                    .as_ref()
                    .map_or(8, |input| usize::from(input.channels).min(16));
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
                let inspector_groups: Vec<(u64, String)> =
                    self.project.tracks.iter().filter(|t| t.is_group()).map(|t| (t.id, t.name.clone())).collect();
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
                if let Some(channels) = &self.channels {
                    let sample_rate = self
                        .audio_host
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
                let learn_mode = self.midi_learn_mode;
                let learn_target = self.midi_learn_target.clone();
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
                if let Some(track) = self.active_track_mut() {
                    let tid = track.id;
                    inspector_tid = Some(tid);
                    theme::card(ui, |ui| {
                    ui.horizontal(|ui| {
                        let (dot, dot_resp) = ui.allocate_exact_size(egui::vec2(14.0, 18.0), egui::Sense::click());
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
                                theme::badge(ui, "GRP", theme::role::ACCENT);
                            } else {
                                theme::badge(ui, "INST", theme::role::ACCENT);
                            }
                            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                let rename_resp = ui.add(
                                    egui::TextEdit::singleline(&mut track.name)
                                        .id_salt(("inspector_track_name", tid))
                                        .font(egui::FontId::new(15.0, theme::semibold()))
                                        .frame(egui::Frame::NONE)
                                        .desired_width(ui.available_width()),
                                ).on_hover_text("Click the track name to rename it");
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
                    if track.is_return() {
                        ui.weak("Return track: other tracks feed it through their sends, and its insert effects process the mix.");
                    } else if track.is_group() {
                        ui.weak("Group bus: sums the tracks routed into it. Member tracks choose this bus as their output.");
                    } else {
                    ui.horizontal_wrapped(|ui| {
                        use theme::{Button, Icon, OnStyle, role};
                        if ui
                            .add(
                                Button::new("Arm")
                                    .with_icon(Icon::Record)
                                    .small()
                                    .pill()
                                    .toggled(track.armed, role::RECORD, OnStyle::Solid)
                                    .tooltip("Record MIDI onto this track (R in the track header)"),
                            )
                            .clicked()
                        {
                            arm_request = Some((tid, !track.armed));
                            synth_discrete = true;
                        }
                        if ui
                            .add(
                                Button::new("MIDI Monitor")
                                    .small()
                                    .pill()
                                    .toggled(track.monitor_input, role::MONITOR, OnStyle::Tint)
                                    .tooltip("MIDI Monitor: hear live MIDI input through this track (In in the track header)"),
                            )
                            .clicked()
                        {
                            track.monitor_input = !track.monitor_input;
                            synth_discrete = true;
                        }
                        if ui
                            .add(
                                Button::new("Tuner")
                                    .small()
                                    .pill()
                                    .toggled(tuner_enabled, role::ACCENT, OnStyle::Tint)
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
                    // Hardware routing lives behind a collapsing header so
                    // the inspector stays uncluttered (UX Batch 2.3); it
                    // opens by default only for non-default routing.
                    let io_summary = format!(
                        "I/O & Routing ({} · {})",
                        track.midi_input_port.as_deref().unwrap_or("All MIDI"),
                        match track.input_source {
                            daw_core::TrackInputSource::Midi => "MIDI",
                            daw_core::TrackInputSource::AudioMono(_) => "Audio Mono",
                            daw_core::TrackInputSource::AudioStereo(_) => "Audio Stereo",
                        }
                    );
                    let non_default_io = track.midi_input_port.is_some()
                        || track.midi_input_channel.is_some()
                        || track.midi_output_port.is_some()
                        || track.input_source != daw_core::TrackInputSource::Midi;
                    egui::CollapsingHeader::new(io_summary)
                        .id_salt(("inspector_io_routing", tid))
                        .default_open(non_default_io)
                        .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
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
                        ui.add_space(6.0);
                        theme::caption_fixed(ui, "Out");
                        let port = track
                            .midi_output_port
                            .clone()
                            .unwrap_or_else(|| "Off".to_owned());
                        let mut chosen_output: Option<Option<String>> = None;
                        theme::Dropdown::new(format!("midi_out_port_{tid}"), &port)
                            .small()
                            .width(130.0)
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
                        let mut out_channel = i32::from(track.midi_output_channel) + 1;
                        if ui
                            .add(
                                egui::DragValue::new(&mut out_channel)
                                    .range(1..=16)
                                    .prefix("Ch "),
                            )
                            .changed()
                        {
                            track.midi_output_channel =
                                u8::try_from(out_channel - 1).unwrap_or(0).min(15);
                            midi_routing_changed = true;
                            synth_discrete = true;
                        }
                        ui.add_space(6.0);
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
                            synth_discrete = true;
                        }
                    });
                        });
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
                            (ui.available_width() - value_w - 2.0 * ui.spacing().item_spacing.x).max(48.0);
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
                                egui::Stroke::new(1.0, egui::Color32::from_rgb(255, 196, 96)),
                                egui::StrokeKind::Outside,
                            );
                        }
                        if value.changed() {
                            track.volume = mixer::db_to_gain(db);
                            changed = true;
                        }
                        track_slider_undo(&value, &mut synth_gesture, &mut synth_discrete);
                        if slider.dragged()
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
                            (ui.available_width() - value_w - 2.0 * ui.spacing().item_spacing.x).max(48.0);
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
                                egui::Stroke::new(1.0, egui::Color32::from_rgb(120, 214, 255)),
                                egui::StrokeKind::Outside,
                            );
                        }
                        if value.changed() {
                            track.pan = (percent / 100.0).clamp(-1.0, 1.0);
                            changed = true;
                        }
                        track_slider_undo(&value, &mut synth_gesture, &mut synth_discrete);
                        if slider.dragged()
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
                    // Pre-fader utility: input trim, phase invert, stereo width.
                    let mut utility_changed = false;
                    ui.horizontal(|ui| {
                        theme::caption_fixed(ui, "Trim");
                        ui.spacing_mut().slider_width =
                            (ui.available_width() - 90.0).max(48.0);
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
                            .on_hover_text("Input trim in dB (pre-fader)");
                        track_slider_undo(&slider, &mut synth_gesture, &mut synth_discrete);
                        if slider.changed() {
                            track.input_trim_db = trim;
                            utility_changed = true;
                        }
                        ui.label(format!("{:.1} dB", track.input_trim_db));
                    });
                    ui.horizontal(|ui| {
                        theme::caption_fixed(ui, "Width");
                        ui.spacing_mut().slider_width =
                            (ui.available_width() - 150.0).max(48.0);
                        let mut width = track.stereo_width;
                        let slider = ui
                            .add(theme::Slider::new(&mut width, 0.0..=2.0).reset(1.0))
                            .on_hover_text("Stereo width: 0 = mono · 1 = natural · 2 = wide");
                        track_slider_undo(&slider, &mut synth_gesture, &mut synth_discrete);
                        if slider.changed() {
                            track.stereo_width = width;
                            utility_changed = true;
                        }
                        if ui
                            .add(
                                theme::Button::new("Ø Phase")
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
                    if utility_changed {
                        pending_cmds.push(Command::SetTrackUtility {
                            track_id: tid,
                            trim_db: track.input_trim_db,
                            phase_invert: track.phase_invert,
                            stereo_width: track.stereo_width,
                        });
                    }
                    ui.add_space(6.0);
                    });
                    ui.add_space(2.0);

                    let clap_instrument = track
                        .clap_instrument
                        .as_ref()
                        .map(|cfg| if cfg.plugin_name.is_empty() { cfg.plugin_id.clone() } else { cfg.plugin_name.clone() });
                    if !track.is_return() && !track.is_group() {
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
                                        ui.weak("No instruments listed. Scan to search the CLAP folders.");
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
                                        .toggled(window_open, theme::role::ACCENT, OnStyle::Tint),
                                )
                                .on_hover_text("Show or hide the plug-in's own editor window")
                                .on_disabled_hover_text(
                                    if instrument_mounted {
                                        "This plug-in has no editor window; use Parameters… instead"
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

                    ui.separator();
                    let mut filter_dirty = false;
                    theme::card(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(theme::micro_heading("Filter"));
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

                    if filter_dirty {
                        pending_cmds.push(Command::SetTrackFilter {
                            track_id: tid,
                            filter: track.filter,
                        });
                    }
                    });
                    if !track.is_return()
                        && (!inspector_send_returns.is_empty() || !inspector_groups.is_empty())
                    {
                        theme::card(ui, |ui| {
                        ui.label(theme::micro_heading("Sends"));
                        let mut routing_changed = false;
                        {
                            let current = track
                                .output_bus
                                .and_then(|gid| {
                                    inspector_outputs
                                        .iter()
                                        .find(|(id, _)| *id == gid)
                                        .map(|(_, name)| name.clone())
                                })
                                .unwrap_or_else(|| "Master".to_owned());
                            let mut chosen: Option<Option<u64>> = None;
                            theme::Dropdown::new(
                                format!("inspector_output_{tid}"),
                                format!("Output: {current}"),
                            )
                            .small()
                            .width(160.0)
                            .tooltip(
                                "Send this track's output to the Master bus, a group bus, or a return bus",
                            )
                            .show(ui, |ui| {
                                if ui
                                    .selectable_label(track.output_bus.is_none(), "Master")
                                    .clicked()
                                {
                                    chosen = Some(None);
                                    ui.close();
                                }
                                for (gid, gname) in &inspector_outputs {
                                    if ui
                                        .selectable_label(track.output_bus == Some(*gid), gname)
                                        .clicked()
                                    {
                                        chosen = Some(Some(*gid));
                                        ui.close();
                                    }
                                }
                            });
                            if let Some(new_bus) = chosen
                                && track.output_bus != new_bus
                            {
                                track.output_bus = new_bus;
                                routing_changed = true;
                                synth_discrete = true;
                            }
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
                                .iter_mut()
                                .find(|s| s.return_id == *return_id)
                            {
                                let pre = send.pre_fader;
                                if ui
                                    .add(
                                        theme::Button::new(if pre { "Pre" } else { "Post" })
                                            .small()
                                            .toggled(
                                                pre,
                                                theme::role::ACCENT,
                                                theme::OnStyle::Tint,
                                            )
                                            .tooltip(
                                                "Tap this send before (Pre) or after (Post) the track fader",
                                            ),
                                    )
                                    .clicked()
                                {
                                    send.pre_fader = !pre;
                                    routing_changed = true;
                                    synth_discrete = true;
                                }
                            }
                        }
                        if routing_changed {
                            let (kind, output_bus, sends) = track.routing();
                            pending_cmds.push(Command::SetTrackRouting {
                                track_id: tid,
                                kind,
                                output_bus,
                                sends: Box::new(sends),
                            });
                        }
                        });
                        ui.add_space(2.0);
                    }
                    if track.is_return() && !inspector_outputs.is_empty() {
                        theme::card(ui, |ui| {
                            ui.label(theme::micro_heading("Output"));
                            let current = track
                                .output_bus
                                .and_then(|gid| {
                                    inspector_outputs
                                        .iter()
                                        .find(|(id, _)| *id == gid)
                                        .map(|(_, name)| name.clone())
                                })
                                .unwrap_or_else(|| "Master".to_owned());
                            let mut chosen: Option<Option<u64>> = None;
                            theme::Dropdown::new(
                                format!("inspector_output_{tid}"),
                                format!("Output: {current}"),
                            )
                            .small()
                            .width(160.0)
                            .tooltip("Send this return's output to Master or another bus")
                            .show(ui, |ui| {
                                if ui
                                    .selectable_label(track.output_bus.is_none(), "Master")
                                    .clicked()
                                {
                                    chosen = Some(None);
                                    ui.close();
                                }
                                for (gid, gname) in &inspector_outputs {
                                    if ui
                                        .selectable_label(track.output_bus == Some(*gid), gname)
                                        .clicked()
                                    {
                                        chosen = Some(Some(*gid));
                                        ui.close();
                                    }
                                }
                            });
                            if let Some(new_bus) = chosen
                                && track.output_bus != new_bus
                            {
                                track.output_bus = new_bus;
                                let (kind, output_bus, sends) = track.routing();
                                pending_cmds.push(Command::SetTrackRouting {
                                    track_id: tid,
                                    kind,
                                    output_bus,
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
                if auto_write_local.is_some() {
                    self.auto_write_request = auto_write_local;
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
                    self.queue_sync(crate::edit::Sync::TRACKS);
                } else if clap_sync_needed {
                    self.queue_sync(crate::edit::Sync::PLUGINS);
                }

                theme::card(ui, |ui| {
                    if self.draw_clap_rack_section(ui, ui_time) {
                        synth_discrete = true;
                    }
                });

                *gesture_active |= synth_gesture;
                *discrete_edited |= synth_discrete;
            });
    }
}
````

### FILE `crates/daw-ui/src/recording.rs` (5139 lines, 193.7 KB)

````rust
//! Recording, count-in, and live input for the desktop app.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::time::Duration;

use daw_core::{
    Command, LiveMidiEvent, MidiControlKind, MidiControlPoint, MidiNote, MidiTake, Project,
    TelemetrySnapshot, TempoMap, monotonic_ns,
};
use daw_engine::clap_host::ClapTrackCommand;
use eframe::egui;

use crate::recording_journal::{
    FinishedJournal, RecordingManifest, TakeJournal, journal_parts_for, manifest_path_for,
    write_manifest,
};
use crate::{DawApp, SelectedClip, app_settings};

/// One recently played MIDI event kept for retrospective capture.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RetroEvent {
    pub(crate) event: LiveMidiEvent,
    pub(crate) at_ns: u64,
    /// Song tick when played during playback (`None` when stopped).
    pub(crate) song_tick: Option<u64>,
}

/// Rolling 60-second buffer of live MIDI played while not recording, so the
/// last phrase can be captured into a clip after the fact.
#[derive(Debug, Default)]
pub(crate) struct RetrospectiveMidiBuffer {
    events: VecDeque<RetroEvent>,
}

const RETRO_MAX_EVENTS: usize = 4_096;
const RETRO_MAX_AGE_NS: u64 = 60_000_000_000;
const RETRO_PHRASE_GAP_NS: u64 = 4_000_000_000;

impl RetrospectiveMidiBuffer {
    pub(crate) fn push(&mut self, event: LiveMidiEvent, at_ns: u64, song_tick: Option<u64>) {
        while self
            .events
            .front()
            .is_some_and(|front| at_ns.saturating_sub(front.at_ns) > RETRO_MAX_AGE_NS)
        {
            self.events.pop_front();
        }
        self.events.push_back(RetroEvent {
            event,
            at_ns,
            song_tick,
        });
        while self.events.len() > RETRO_MAX_EVENTS {
            self.events.pop_front();
        }
    }

    pub(crate) fn has_notes(&self) -> bool {
        self.events
            .iter()
            .any(|e| matches!(e.event, LiveMidiEvent::NoteOn { .. }))
    }

    pub(crate) fn clear(&mut self) {
        self.events.clear();
    }

    /// The most recent continuous phrase: walk back from the newest event
    /// until a gap over 4 s; while playing, keep only the last 8 bars.
    pub(crate) fn phrase(&self, ticks_per_bar: u64) -> Vec<RetroEvent> {
        let Some(last) = self.events.back() else {
            return Vec::new();
        };
        let playing_floor = last
            .song_tick
            .map(|tick| tick.saturating_sub(8 * ticks_per_bar.max(1)));
        let mut phrase: Vec<RetroEvent> = Vec::new();
        let mut prev_ns = last.at_ns;
        for event in self.events.iter().rev() {
            if prev_ns.saturating_sub(event.at_ns) > RETRO_PHRASE_GAP_NS && !phrase.is_empty() {
                break;
            }
            if let (Some(floor), Some(tick)) = (playing_floor, event.song_tick)
                && tick < floor
            {
                break;
            }
            prev_ns = event.at_ns;
            phrase.push(*event);
        }
        phrase.reverse();
        phrase
    }
}

enum RecordPhase {
    /// Context playback before a punch-in; captured input is discarded.
    PreRoll {
        punch_in_tick: u64,
        punch_out_tick: Option<u64>,
    },
    /// The engine plays the count-in clicks and starts playback on the exact frame it ends.
    CountIn {
        started_at: f64,
        total_beats: u32,
        /// Playhead while the engine is stopped for the count-in; recording starts here.
        start_tick: u64,
        /// Guards against stale "playing" telemetry from before the count-in was queued.
        seen_stopped: bool,
    },
    Recording {
        start_tick: u64,
        active_notes: HashMap<u8, (u64, u8)>,
        notes: Vec<MidiNote>,
        control_events: Vec<MidiControlPoint>,
        /// Loop length in ticks when loop recording is armed (0 = off).
        loop_len_ticks: u64,
        /// Completed loop wraps seen via timestamps (cumulative tick base).
        wrap_count: u64,
        last_raw_tick: u64,
        /// Playhead tick at the previous poll (audio wrap detection).
        prev_playhead_tick: u64,
        /// Audio pass start frames within `AudioTake.samples` (loop wraps).
        audio_pass_frames: Vec<usize>,
    },
}

pub(super) struct RecordSession {
    pub(super) track_id: u64,
    phase: RecordPhase,
    /// Set when recording the audio input instead of MIDI.
    audio: Option<AudioTake>,
}

/// Audio captured from the input while recording.
#[derive(Default)]
struct AudioTake {
    /// Interleaved stereo tail not yet accepted by the journal writer.
    /// Under normal journalling this stays bounded (the writer queue);
    /// without a journal it retains the whole take (tests/fallback).
    samples: Vec<f32>,
    /// Running peak of the current incomplete waveform bucket.
    peak_cur: f32,
    /// Frames in the current incomplete waveform bucket.
    peak_fill: usize,
    /// Completed waveform buckets awaiting the live display.
    peaks_done: Vec<f32>,
    /// The first drain after the count-in has been trimmed to the recording start.
    started: bool,
    sample_rate: u32,
    /// The input's dropped-frame count when the take began.
    dropped_at_start: u64,
    /// Dropped-frame count already accounted for by silence padding.
    dropped_seen: u64,
    /// The input stream's backend error count when the take began.
    errors_at_start: u64,
    /// Loop-pass start frames within `samples`, stamped per take so extra
    /// tracks keep the same pass structure as the primary take.
    pass_frames: Vec<usize>,
    /// Crash-safe on-disk mirror of `samples` (Plan 7.1); `None` when the
    /// journal could not be created. Dropping it deletes the file.
    journal: Option<TakeJournal>,
    /// Why the journal is missing or stopped, surfaced to the status
    /// line on the next sync instead of failing silent.
    journal_error: Option<String>,
}

/// Longest gap (in seconds) one drain pads with silence; anything longer
/// means the counter is not a real-time stall and is ignored.
const MAX_DROP_PAD_SECS: u64 = 600;

impl AudioTake {
    /// Total captured frames: journaled prefix + pending tail.
    fn captured_frames(&self) -> u64 {
        let journaled = self
            .journal
            .as_ref()
            .map_or(0, |journal| journal.accepted_samples());
        ((journaled + self.samples.len()) / 2) as u64
    }

    /// Appends interleaved stereo audio, advancing the live waveform
    /// buckets. The journal drains `samples` asynchronously; only the
    /// not-yet-accepted tail is retained here.
    fn append_interleaved(&mut self, fresh: &[f32]) {
        self.samples.extend_from_slice(fresh);
        for pair in fresh.as_chunks::<2>().0 {
            self.peak_cur = self.peak_cur.max(pair[0].abs()).max(pair[1].abs());
            self.peak_fill += 1;
            if self.peak_fill >= RECORDING_PEAK_FRAMES {
                self.peaks_done.push(std::mem::take(&mut self.peak_cur));
                self.peak_fill = 0;
            }
        }
    }

    /// Drains completed live-waveform buckets.
    fn take_peaks(&mut self) -> Vec<f32> {
        std::mem::take(&mut self.peaks_done)
    }

    /// Appends silence for frames dropped since the last drain.
    fn pad_dropped(&mut self, dropped: u64) {
        let gap = dropped.saturating_sub(self.dropped_seen);
        self.dropped_seen = self.dropped_seen.max(dropped);
        if gap > 0 && gap <= u64::from(self.sample_rate) * MAX_DROP_PAD_SECS {
            // Chunked: a long stall must not allocate one huge silence run.
            let mut remaining = gap as usize;
            while remaining > 0 {
                let n = remaining.min(48_000);
                self.append_interleaved(&vec![0.0; n * 2]);
                remaining -= n;
            }
        }
    }

    /// Mirrors the pending tail to the take's journal. Returns a
    /// pending journal failure (start or writer) exactly once so the
    /// caller can surface it.
    fn sync_journal(&mut self) -> Option<String> {
        if let Some(error) = self.journal_error.take() {
            return Some(error);
        }
        match &mut self.journal {
            Some(journal) => journal
                .append_pending(&mut self.samples)
                .or_else(|| journal.poll_error()),
            None => None,
        }
    }
}

/// Starts a journal for a take on `track_name`. Returns the journal (or
/// `None`) plus the failure to surface when creation was attempted and
/// failed; unit tests never touch the real data dir.
fn start_journal(track_name: &str, sample_rate: u32) -> (Option<TakeJournal>, Option<String>) {
    if cfg!(test) {
        return (None, None);
    }
    let Some(dir) = crate::recording_journal::journal_dir() else {
        return (
            None,
            Some("recording journal unavailable: no data directory".to_owned()),
        );
    };
    match TakeJournal::start(&dir, track_name, sample_rate) {
        Ok(journal) => (Some(journal), None),
        Err(err) => (None, Some(format!("recording journal: {err}"))),
    }
}

/// Applies one raw input drain to a take at finish time: demuxes by the
/// take's channel map, appending + silence-padding a started take, or
/// keeping only the elapsed tail of a not-yet-started one (mirrors the
/// capture poll's apply step). Used to distribute the residual ring
/// buffer (frames since the last poll) into the primary and every extra
/// take before any of them is finished.
fn apply_drained_raw(
    take: &mut AudioTake,
    raw: &[f32],
    raw_channels: usize,
    map: daw_engine::InputChannelMap,
    dropped: u64,
    elapsed_frames: usize,
) {
    let mut fresh = Vec::new();
    daw_engine::demux_interleaved(raw, raw_channels, map, &mut fresh);
    if take.started {
        take.append_interleaved(&fresh);
        take.pad_dropped(dropped);
    } else {
        let keep = (elapsed_frames * 2).min(fresh.len());
        take.append_interleaved(&fresh[fresh.len() - keep..]);
        take.dropped_seen = dropped;
        take.started = true;
    }
    // Residual-drain path has no status surface; re-queue any failure
    // so the next live sync surfaces it.
    if let Some(error) = take.sync_journal() {
        take.journal_error = Some(error);
    }
}

/// Where a parked take's audio lives. A take that reached the journal is
/// parked as its finished WAV (the journal is the only copy then, so it is
/// never freed from RAM only to be lost); the in-memory variant remains for
/// tests and for the rare case where the journal could not be started.
pub(super) enum ParkedSamples {
    Memory(Vec<f32>),
    /// On-disk take plus the record offset still to apply when it is read
    /// back (`0.0` when the parked file already has the offset applied).
    File {
        path: std::path::PathBuf,
        offset_ms: f32,
    },
}

impl UnsavedTake {
    /// Removes any parked WAV. Only call after the user chose Discard or the
    /// take was successfully adopted; a normal drop leaves the file for
    /// manual recovery after a crash.
    fn discard(mut self) {
        // Explicit discard (or successful adoption): the transaction
        // manifest goes too. `remove_recovery` alone (orphan/park paths)
        // deliberately keeps it for startup reconciliation.
        let manifest = self
            .recovery
            .as_ref()
            .map(|journal| manifest_path_for(&journal.path));
        self.remove_recovery();
        if let Some(manifest) = manifest {
            let _ = std::fs::remove_file(manifest);
        }
    }

    fn remove_recovery(&mut self) {
        if let ParkedSamples::File { path, .. } = &self.source {
            let _ = std::fs::remove_file(path);
        }
        if let Some(journal) = self.recovery.take() {
            journal.remove();
        }
    }
}

/// Why a take did not become a clip. `Orphan` carries a WAV that was
/// produced but could not be placed; the caller parks it so it is never
/// silently deleted with the in-memory buffer.
enum TakeCommitError {
    Nothing,
    Orphan(std::path::PathBuf),
}

impl ParkedSamples {
    /// Bytes this parked take keeps resident in RAM.
    #[cfg(test)]
    pub(super) fn resident_bytes(&self) -> usize {
        match self {
            Self::Memory(samples) => samples.len() * size_of::<f32>(),
            Self::File { .. } => 0,
        }
    }
}

/// A finished audio take that could not be saved yet. The record session is
/// already gone (transport is unlocked); the take waits here until it is
/// retried, saved to a chosen path, or discarded.
pub(super) struct UnsavedTake {
    track_id: u64,
    start_tick: u64,
    /// Interleaved stereo audio and its location (memory or finished WAV).
    source: ParkedSamples,
    /// Keeps the journal locked whenever the take is still referenced by
    /// this session. May cover only a prefix of an in-memory take.
    recovery: Option<FinishedJournal>,
    sample_rate: u32,
    dropped: u64,
    /// Loop-pass source offsets (seconds) captured before the save failed.
    take_offsets: Vec<f64>,
    loop_span: Option<(u64, u64)>,
}

struct StoppedTake {
    track_id: u64,
    audio: AudioTake,
    pass_frames: Vec<usize>,
    destination: Option<RecordingDestination>,
}

struct RecordingDestination {
    dir: PathBuf,
    name: String,
}

#[derive(Clone)]
struct FinalizeSettings {
    start_tick: u64,
    offset_ms: f32,
    loop_span: Option<(u64, u64)>,
    input_counters: Option<(u64, u64)>,
    /// Project file the take belongs to (for the transaction manifest).
    project_path: Option<PathBuf>,
}

struct PublishedTake {
    path: PathBuf,
    decoded: std::sync::Arc<daw_core::DecodedAudio>,
    frames: usize,
}

struct FinalizedTake {
    take: UnsavedTake,
    media: Option<PublishedTake>,
    warning: Option<String>,
}

struct RecordingFinalization {
    generation: u64,
    finished: mpsc::Receiver<Vec<FinalizedTake>>,
}

/// Loop and tempo captured when a take starts. The take's loop passes and
/// tick positions are measured against them, so they stay fixed until the
/// take ends (see [`DawApp::enforce_timing_lock`]).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TimingLock {
    pub(crate) loop_region: daw_core::LoopRegion,
    pub(crate) bpm: f64,
    pub(crate) tempo_points: Vec<daw_core::TempoPoint>,
}

impl TimingLock {
    fn of(project: &daw_core::Project) -> Self {
        Self {
            loop_region: project.transport.loop_region,
            bpm: project.transport.bpm,
            tempo_points: project.tempo_points.clone(),
        }
    }

    /// The engine command carrying the locked value instead of `cmd`'s, for
    /// loop/tempo commands; every other command passes through unchanged.
    pub(crate) fn pin(&self, cmd: Command) -> Command {
        match cmd {
            Command::SetLoopEnabled(_) => Command::SetLoopEnabled(self.loop_region.enabled),
            Command::SetLoopRange { .. } => Command::SetLoopRange {
                start_tick: self.loop_region.start_tick,
                end_tick: self.loop_region.end_tick,
            },
            Command::SetBpm(_) => Command::SetBpm(self.bpm),
            Command::SwapTempoMap(_) => {
                Command::SwapTempoMap(TempoMap::new(self.bpm, &self.tempo_points))
            }
            other => other,
        }
    }
}

/// Audio input and recording state: the shared input stream, monitoring, the
/// record settings, and the take in progress.
pub(crate) struct RecordingState {
    pub(crate) count_in_bars: u8,
    /// Bars of context played before punch-in (0..=4).
    pub(crate) pre_roll_bars: u8,
    /// `(punch_in_tick, punch_out_tick)` after the count-in.
    pending_punch: Option<(u64, Option<u64>)>,
    /// Tick where an in-progress punch recording stops automatically.
    punch_out_tick: Option<u64>,
    /// Additional armed audio tracks captured alongside the primary take.
    extra_audio: Vec<(u64, AudioTake)>,
    pub(crate) record_audio: bool,
    /// MIDI takes merge into an existing overlapping clip (overdub) instead of a new clip.
    pub(crate) midi_overdub: bool,
    pub(crate) input_device: Option<String>,
    /// Which device channels feed the stereo take.
    pub(crate) input_channel_map: daw_engine::InputChannelMap,
    pub(crate) offset_ms: f32,
    /// The one open audio input, shared by recording, monitoring, and the settings test;
    /// opened while any of them needs it (see `update_live_input`).
    pub(crate) live_input: Option<daw_engine::AudioInput>,
    /// Audio Settings' "Test Input" is on.
    pub(crate) input_testing: bool,
    /// Hear the input through the armed track (not saved: it can feed back on speakers).
    pub(crate) monitor_audio: bool,
    /// Track the engine was last told to monitor on (`u64::MAX` = resend).
    pub(crate) monitor_sent_track: u64,
    /// Smoothed input peak for the status-bar meter.
    pub(crate) input_level: f32,
    pub(crate) available_inputs: Vec<daw_engine::OutputDeviceInfo>,
    /// Input devices were listed once (the list is fetched lazily; it can be slow).
    pub(crate) inputs_listed: bool,
    pub(crate) session: Option<RecordSession>,
    finalization: Option<RecordingFinalization>,
    pub(crate) save_after_finalization: Option<bool>,
    /// Finished takes that failed to save (one per track of a multi-track
    /// recording); parked until retried or discarded. Every failed take
    /// gets its own slot so a disk-full stop never drops sibling tracks.
    pub(crate) unsaved_takes: Vec<UnsavedTake>,
    /// `(device, host, output rate)` of the last failed input open. While the
    /// key still matches, `update_live_input` does not retry every frame;
    /// toggling monitoring/testing or changing device/backend clears it.
    pub(crate) input_failure: Option<(Option<String>, Option<daw_engine::HostId>, Option<u32>)>,
    /// Loop/tempo frozen for the take in progress (`None` without a session).
    pub(crate) timing_lock: Option<TimingLock>,
}

impl RecordingState {
    pub(crate) fn is_finalizing(&self) -> bool {
        self.finalization.is_some()
    }

    /// Starts with the record settings saved in `settings`.
    pub(crate) fn new(settings: &app_settings::AppSettings) -> Self {
        Self {
            count_in_bars: settings.count_in_bars,
            pre_roll_bars: settings.pre_roll_bars,
            pending_punch: None,
            punch_out_tick: None,
            extra_audio: Vec::new(),
            record_audio: settings.record_audio,
            midi_overdub: settings.midi_overdub,
            input_device: settings.input_device.clone(),
            input_channel_map: settings.input_channels,
            offset_ms: settings.record_offset_ms,
            live_input: None,
            input_testing: false,
            monitor_audio: false,
            monitor_sent_track: 0,
            input_level: 0.0,
            available_inputs: Vec::new(),
            inputs_listed: false,
            session: None,
            finalization: None,
            save_after_finalization: None,
            unsaved_takes: Vec::new(),
            input_failure: None,
            timing_lock: None,
        }
    }
}

impl DawApp {
    #[allow(clippy::type_complexity)]
    pub(super) fn sync_armed_track(&mut self) {
        if let Some(ch) = &self.channels {
            let monitored = self
                .project
                .tracks
                .iter()
                .find(|t| t.armed && t.monitor_input && t.accepts_clips())
                .map_or(0, |t| t.id);
            ch.armed_track_id.store(monitored, Ordering::Relaxed);
        }
        // Resolve ports by backend slot, not enabled-list position: after
        // a disconnect/reconnect the backend keeps holes that the enabled
        // lists compact away. Without a live host, enabled order matches
        // fresh-connect slot order, so enumerate it as the fallback.
        let connected_inputs: Vec<(u8, String)> = self.midi.host.as_ref().map_or_else(
            || {
                self.midi
                    .enabled_ports
                    .iter()
                    .enumerate()
                    .map(|(index, name)| (index as u8, name.clone()))
                    .collect()
            },
            |host| host.connected_ports(),
        );
        let connected_outputs: Vec<(u8, String)> = self.midi_output.as_ref().map_or_else(
            || {
                self.enabled_midi_output_ports
                    .iter()
                    .enumerate()
                    .map(|(index, name)| (index as u8, name.clone()))
                    .collect()
            },
            |host| host.connected_ports(),
        );
        let routing: Vec<(u64, bool, u8, Option<u8>, Option<u8>, u8)> = self
            .project
            .tracks
            .iter()
            .map(|track| {
                let mask = crate::midi_input::in_port_mask(
                    &connected_inputs,
                    track.midi_input_port.as_deref(),
                );
                let output = crate::midi_input::out_port_index(
                    &connected_outputs,
                    track.midi_output_port.as_deref(),
                );
                (
                    track.id,
                    track.armed && track.accepts_clips(),
                    mask,
                    track.midi_input_channel,
                    output,
                    track.midi_output_channel,
                )
            })
            .collect();
        for (track_id, armed, mask, channel, output, output_channel) in routing {
            self.send_command(Command::SetTrackMidiArmed { track_id, armed });
            self.send_command(Command::SetTrackMidiInput {
                track_id,
                port_mask: mask,
                channel,
            });
            self.send_command(Command::SetTrackMidiOutput {
                track_id,
                port_index: output,
                channel: output_channel,
            });
        }
    }

    /// Returns `(track_id, monitor_input)` for live computer/on-screen keyboard input.
    pub(super) fn live_input_target(&self) -> Option<(u64, bool)> {
        if let Some(track) = self
            .project
            .tracks
            .iter()
            .find(|t| t.armed && !t.is_frozen())
        {
            return Some((track.id, track.monitor_input));
        }
        let id = self.active_track_id()?;
        let monitor = self
            .project
            .track(id)
            .filter(|t| !t.is_frozen())?
            .monitor_input;
        Some((id, monitor))
    }

    pub(super) fn is_recording(&self) -> bool {
        matches!(
            self.recording.session.as_ref().map(|s| &s.phase),
            Some(RecordPhase::Recording { .. })
        )
    }

    pub(super) fn is_recording_audio(&self) -> bool {
        self.recording
            .session
            .as_ref()
            .is_some_and(|session| session.audio.is_some())
    }

    pub(super) fn count_in_beats_left(&self, ui_time: f64) -> Option<u32> {
        let RecordPhase::CountIn {
            started_at,
            total_beats,
            start_tick,
            ..
        } = &self.recording.session.as_ref()?.phase
        else {
            return None;
        };
        // Prefer the engine's count (it plays the clicks); fall back to the UI clock until
        // the engine has picked up the count-in command.
        let engine_left = self
            .latest_telemetry
            .map_or(0, |telemetry| telemetry.count_in_beats_left);
        let remaining = if engine_left > 0 {
            engine_left
        } else {
            let beat_secs = self.project.transport.time_signature.ticks_per_beat() as f64
                / f64::from(daw_core::PPQ)
                * 60.0
                / self.project.tempo_map().bpm_at_tick(*start_tick);
            let elapsed = ((ui_time - *started_at).max(0.0) / beat_secs).floor() as u32;
            total_beats.saturating_sub(elapsed).max(1)
        };
        Some(remaining)
    }

    /// 1.0 right on each count-in beat, fading to 0 before the next one.
    pub(super) fn count_in_flash(&self, ui_time: f64) -> f32 {
        let Some(RecordPhase::CountIn {
            started_at,
            start_tick,
            ..
        }) = self
            .recording
            .session
            .as_ref()
            .map(|session| &session.phase)
        else {
            return 0.0;
        };
        let beat_secs = self.project.transport.time_signature.ticks_per_beat() as f64
            / f64::from(daw_core::PPQ)
            * 60.0
            / self.project.tempo_map().bpm_at_tick(*start_tick);
        let phase = ((ui_time - started_at).max(0.0) / beat_secs).fract() as f32;
        (1.0 - phase).powi(3)
    }

    /// Song tick that was audible at `at_ns` on the [`monotonic_ns`] clock.
    ///
    /// Extrapolates from the engine's last published playhead and steps back one audio
    /// block, since the published position is the block being rendered, not the one heard.
    fn tick_at_ns(&self, at_ns: u64) -> u64 {
        self.latest_telemetry
            .and_then(|t| heard_tick(&t, at_ns, &self.project.tempo_map()))
            .unwrap_or(self.transport.playhead_tick)
    }

    /// Commits or cancels any recording before the engine is replaced, so a count-in
    /// can't wait forever on an engine that no longer exists.
    pub(super) fn end_recording_for_engine_restart(&mut self) {
        let ui_time = self.last_ui_time;
        match self
            .recording
            .session
            .as_ref()
            .map(|session| &session.phase)
        {
            Some(RecordPhase::CountIn { .. } | RecordPhase::PreRoll { .. }) => {
                self.recording.session = None;
                self.set_status(
                    "Recording cancelled: the audio output changed",
                    true,
                    ui_time,
                );
            }
            Some(RecordPhase::Recording { .. }) => {
                self.finish_recording_as_edit(ui_time);
            }
            None => {}
        }
    }

    pub(super) fn recording_preview(&self) -> Option<(u64, u64, u64)> {
        let session = self.recording.session.as_ref()?;
        let RecordPhase::Recording { start_tick, .. } = session.phase else {
            return None;
        };
        Some((
            session.track_id,
            start_tick,
            self.transport.playhead_tick.max(start_tick),
        ))
    }

    /// Cumulative tick relative to the recording start: loop wraps observed
    /// by per-frame polling advance the base by the loop length so each pass
    /// keeps increasing ticks (pass N = `[N*loop_len, (N+1)*loop_len)`).
    pub(super) fn record_rel_tick(&mut self, at_ns: u64) -> u64 {
        let raw = self.tick_at_ns(at_ns);
        let Some(session) = &mut self.recording.session else {
            return 0;
        };
        let RecordPhase::Recording {
            start_tick,
            loop_len_ticks,
            wrap_count,
            last_raw_tick,
            ..
        } = &mut session.phase
        else {
            return 0;
        };
        // Wrap counting lives in `poll_loop_wraps` (per-frame playhead
        // polling); event timestamps only sample the current pass here.
        *last_raw_tick = raw;
        (raw + *wrap_count * *loop_len_ticks).saturating_sub(*start_tick)
    }

    /// Counts loop wraps from the playhead every frame while recording, so
    /// silent passes between MIDI events are not undercounted. Audio loop
    /// passes are stamped at the same moment.
    fn poll_loop_wraps(&mut self) {
        let playhead = self.transport.playhead_tick;
        let Some(session) = &mut self.recording.session else {
            return;
        };
        let RecordSession {
            phase,
            audio,
            track_id: _,
        } = session;
        let RecordPhase::Recording {
            loop_len_ticks,
            wrap_count,
            last_raw_tick,
            prev_playhead_tick,
            audio_pass_frames,
            ..
        } = phase
        else {
            return;
        };
        if *loop_len_ticks > 0
            && playhead < *last_raw_tick
            && *last_raw_tick - playhead >= (*loop_len_ticks / 8).max(1)
        {
            *wrap_count += 1;
            if audio.is_some() {
                let frames = audio.as_ref().map_or(0, |take| take.captured_frames());
                audio_pass_frames.push(frames as usize);
            }
            // Extra takes stamp their own pass frames so loop-pass takes
            // stay aligned across every recorded track, not just the primary.
            for (_, extra) in &mut self.recording.extra_audio {
                extra.pass_frames.push(extra.captured_frames() as usize);
            }
        }
        *last_raw_tick = playhead;
        *prev_playhead_tick = playhead;
    }

    /// Song tick for retrospective events played right now (playing only).
    fn retro_song_tick(&self) -> Option<u64> {
        self.project
            .transport
            .playing
            .then_some(self.transport.playhead_tick)
    }

    pub(super) fn record_note_on(&mut self, pitch: u8, velocity: u8, at_ns: u64) {
        if self.recording.session.is_none() {
            self.retro.push(
                LiveMidiEvent::NoteOn { pitch, velocity },
                at_ns,
                self.retro_song_tick(),
            );
        }
        let rel = self.record_rel_tick(at_ns);
        if let Some(session) = &mut self.recording.session
            && let RecordPhase::Recording {
                active_notes,
                notes,
                ..
            } = &mut session.phase
            && let Some((prev_start, prev_vel)) = active_notes.insert(pitch, (rel, velocity))
        {
            notes.push(MidiNote {
                id: 0,
                pitch,
                velocity: prev_vel.clamp(1, 127),
                start_tick: prev_start,
                duration_ticks: rel.saturating_sub(prev_start).max(60),
            });
        }
    }

    pub(super) fn record_note_off(&mut self, pitch: u8, at_ns: u64) {
        if self.recording.session.is_none() {
            self.retro.push(
                LiveMidiEvent::NoteOff { pitch },
                at_ns,
                self.retro_song_tick(),
            );
        }
        let rel = self.record_rel_tick(at_ns);
        if let Some(session) = &mut self.recording.session
            && let RecordPhase::Recording {
                active_notes,
                notes,
                ..
            } = &mut session.phase
            && let Some((note_start, velocity)) = active_notes.remove(&pitch)
        {
            notes.push(MidiNote {
                id: 0,
                pitch,
                velocity: velocity.clamp(1, 127),
                start_tick: note_start,
                duration_ticks: rel.saturating_sub(note_start).max(60),
            });
        }
    }

    /// Timestamps a live CC/bend exactly like notes so recorded expression
    /// lands on the same tick grid. Channel-mode CCs (120+) are not persisted.
    pub(super) fn record_control(&mut self, kind: MidiControlKind, value: i16, at_ns: u64) {
        if !kind.is_persistable() {
            return;
        }
        if self.recording.session.is_none() {
            let event = match kind {
                MidiControlKind::PitchBend => LiveMidiEvent::PitchBend(value),
                MidiControlKind::ControlChange(cc) => LiveMidiEvent::ControlChange {
                    cc,
                    value: value.clamp(0, 127) as u8,
                },
            };
            self.retro.push(event, at_ns, self.retro_song_tick());
        }
        let rel = self.record_rel_tick(at_ns);
        if let Some(session) = &mut self.recording.session
            && let RecordPhase::Recording { control_events, .. } = &mut session.phase
        {
            control_events.push(MidiControlPoint {
                id: 0,
                tick: rel,
                kind,
                value: kind.clamp_value(value),
            });
        }
    }

    pub(super) fn start_recording(&mut self, ui_time: f64) {
        if self.recording.is_finalizing() {
            self.set_status("Finalizing recordingÃƒÂ¢Ã¢â€šÂ¬Ã‚Â¦", false, ui_time);
            return;
        }
        // A parked take must be retried/saved/discarded first: recording over
        // it would silently overwrite it when the new take fails to land.
        if !self.recording.unsaved_takes.is_empty() {
            self.set_status("Save or discard the unsaved take first", true, ui_time);
            return;
        }
        if self.recording.session.is_some() {
            self.set_status("Finish the current recording first", true, ui_time);
            return;
        }
        if self.channels.is_none() {
            return;
        }
        let target_track = match recording_target(&self.project, self.active_track_id()) {
            Ok(id) => id,
            Err(message) => {
                self.set_status(message, true, ui_time);
                return;
            }
        };
        if let Some(track) = self.project.track_mut(target_track)
            && !track.armed
        {
            track.armed = true;
        }
        let track_id = target_track;
        if self
            .project
            .track(track_id)
            .is_some_and(daw_core::Track::is_return)
        {
            if let Some(track) = self.project.track_mut(track_id) {
                track.armed = false;
            }
            self.set_status(
                "Return tracks can't record: select or arm an instrument track",
                true,
                ui_time,
            );
            return;
        }
        if self
            .project
            .track(track_id)
            .is_some_and(daw_core::Track::is_frozen)
        {
            if let Some(track) = self.project.track_mut(track_id) {
                track.armed = false;
            }
            self.set_status("Unfreeze the track before recording", true, ui_time);
            return;
        }
        let audio = if self.recording.record_audio {
            if !self.open_live_input(ui_time) {
                return;
            }
            let Some(input) = self.recording.live_input.as_mut() else {
                return;
            };
            if let Some(track) = self.project.track(track_id) {
                let map = match track.input_source {
                    daw_core::TrackInputSource::AudioMono(channel) => {
                        daw_engine::InputChannelMap::Mono(channel)
                    }
                    daw_core::TrackInputSource::AudioStereo(channel) => {
                        daw_engine::InputChannelMap::StereoPair(channel)
                    }
                    daw_core::TrackInputSource::Midi => self.recording.input_channel_map,
                };
                input.set_channel_map(map);
            }
            input.discard();
            let sample_rate = input.sample_rate;
            let track_name = self
                .project
                .track(track_id)
                .map_or("Take", |track| track.name.as_str());
            let (journal, journal_error) = start_journal(track_name, sample_rate);
            Some(AudioTake {
                samples: Vec::new(),
                started: false,
                sample_rate,
                dropped_at_start: input.dropped_frames(),
                dropped_seen: input.dropped_frames(),
                errors_at_start: input.error_count(),
                pass_frames: Vec::new(),
                journal,
                journal_error,
                ..Default::default()
            })
        } else {
            None
        };
        self.recording.extra_audio.clear();
        if let Some(input) = &self.recording.live_input {
            let sample_rate = input.sample_rate;
            let dropped_at_start = input.dropped_frames();
            let errors_at_start = input.error_count();
            self.recording.extra_audio = self
                .project
                .tracks
                .iter()
                .filter(|track| {
                    track.id != track_id
                        && track.armed
                        && track.accepts_clips()
                        && track.input_source != daw_core::TrackInputSource::Midi
                })
                .map(|track| {
                    let (journal, journal_error) = start_journal(&track.name, sample_rate);
                    (
                        track.id,
                        AudioTake {
                            samples: Vec::new(),
                            started: false,
                            sample_rate,
                            dropped_at_start,
                            dropped_seen: dropped_at_start,
                            errors_at_start,
                            pass_frames: Vec::new(),
                            journal,
                            journal_error,
                            ..Default::default()
                        },
                    )
                })
                .collect();
        }
        let source = if audio.is_some() { "audio" } else { "MIDI" };
        self.sync_armed_track();
        // Loop stays enabled in the engine so loop recordings capture one
        // take per pass (finish_recording re-syncs the flag either way).
        let loop_len_ticks = {
            let region = self.project.transport.loop_region;
            if region.enabled && region.is_valid() {
                region.length_ticks()
            } else {
                0
            }
        };

        let sig = self.project.transport.time_signature;
        let ticks_per_bar = sig.ticks_per_bar().max(1);
        let punch = self.project.transport.punch_region;
        let punch_in_tick = if punch.punch_in {
            punch.start_tick
        } else {
            self.transport.playhead_tick
        };
        let punch_out_tick =
            (punch.punch_out && punch.end_tick > punch_in_tick).then_some(punch.end_tick);
        let pre_roll_start =
            punch_in_tick.saturating_sub(u64::from(self.recording.pre_roll_bars) * ticks_per_bar);
        let needs_pre_roll = punch.punch_in
            && (pre_roll_start < punch_in_tick || self.transport.playhead_tick < punch_in_tick);
        self.recording.punch_out_tick = punch_out_tick;
        self.recording.pending_punch = Some((punch_in_tick, punch_out_tick));
        let total_beats = u32::from(self.recording.count_in_bars) * u32::from(sig.numerator.max(1));
        if total_beats > 0 {
            let cmd_tx = self.channels.as_mut().map(|c| &mut c.cmd_tx);
            if needs_pre_roll {
                self.transport
                    .issue_seek_tick(pre_roll_start, &mut self.project.transport, cmd_tx);
            }
            let cmd_tx = self.channels.as_mut().map(|c| &mut c.cmd_tx);
            self.transport
                .set_playing(&mut self.project.transport, false, cmd_tx);
            self.send_command(Command::StartCountIn { beats: total_beats });
            self.recording.timing_lock = Some(TimingLock::of(&self.project));
            self.recording.session = Some(RecordSession {
                track_id,
                audio,
                phase: RecordPhase::CountIn {
                    started_at: ui_time,
                    total_beats,
                    start_tick: if needs_pre_roll {
                        pre_roll_start
                    } else {
                        self.transport.playhead_tick
                    },
                    seen_stopped: false,
                },
            });
            self.set_status(
                format!(
                    "Count-in ({} bar)ÃƒÂ¢Ã¢â€šÂ¬Ã‚Â¦",
                    self.recording.count_in_bars
                ),
                false,
                ui_time,
            );
        } else if needs_pre_roll {
            let cmd_tx = self.channels.as_mut().map(|c| &mut c.cmd_tx);
            self.transport
                .issue_seek_tick(pre_roll_start, &mut self.project.transport, cmd_tx);
            let cmd_tx = self.channels.as_mut().map(|c| &mut c.cmd_tx);
            self.transport
                .set_playing(&mut self.project.transport, true, cmd_tx);
            self.recording.session = Some(RecordSession {
                track_id,
                audio,
                phase: RecordPhase::PreRoll {
                    punch_in_tick,
                    punch_out_tick,
                },
            });
            self.set_status("Pre-rollÃƒÂ¢Ã¢â€šÂ¬Ã‚Â¦", false, ui_time);
        } else {
            let start_tick = self.transport.playhead_tick;
            let cmd_tx = self.channels.as_mut().map(|c| &mut c.cmd_tx);
            self.transport
                .set_playing(&mut self.project.transport, true, cmd_tx);
            self.recording.timing_lock = Some(TimingLock::of(&self.project));
            self.recording.session = Some(RecordSession {
                track_id,
                audio,
                phase: RecordPhase::Recording {
                    start_tick,
                    active_notes: HashMap::new(),
                    notes: Vec::new(),
                    control_events: Vec::new(),
                    loop_len_ticks,
                    wrap_count: 0,
                    last_raw_tick: start_tick,
                    prev_playhead_tick: start_tick,
                    audio_pass_frames: Vec::new(),
                },
            });
            self.set_status(format!("Recording {source}ÃƒÂ¢Ã¢â€šÂ¬Ã‚Â¦"), false, ui_time);
        }
    }

    pub(super) fn finish_recording(&mut self, ui_time: f64, commit: bool) -> bool {
        let cum_rel_end = self.record_rel_tick(monotonic_ns());
        let Some(session) = self.recording.session.take() else {
            return false;
        };
        self.recording.punch_out_tick = None;
        self.recording.pending_punch = None;
        let cmd_tx = self.channels.as_mut().map(|c| &mut c.cmd_tx);
        self.transport
            .set_playing(&mut self.project.transport, false, cmd_tx);
        self.send_command(Command::SetLoopEnabled(
            self.project.transport.loop_region.enabled,
        ));
        let RecordSession {
            track_id,
            phase,
            audio,
        } = session;
        let RecordPhase::Recording {
            start_tick,
            active_notes,
            mut notes,
            mut control_events,
            loop_len_ticks,
            audio_pass_frames,
            ..
        } = phase
        else {
            self.recording.timing_lock = None;
            self.send_command(Command::CancelCountIn);
            self.set_status("Cancelled count-in", false, ui_time);
            return false;
        };
        if !commit {
            self.recording.timing_lock = None;
            self.recording.extra_audio.clear();
            self.set_status("Recording cancelled", false, ui_time);
            return false;
        }
        if let Some(mut take) = audio {
            let mut extras = std::mem::take(&mut self.recording.extra_audio);
            // Drain the residual ring (captured since the last poll) once,
            // demuxing it into the primary and every extra take by their
            // own channel maps, so extra tracks keep the final tail.
            let input_counters =
                self.drain_finish_residual(&mut take, &mut extras, track_id, start_tick);
            let stopped = std::iter::once((track_id, take, audio_pass_frames))
                .chain(extras.into_iter().map(|(track, mut take)| {
                    let frames = std::mem::take(&mut take.pass_frames);
                    (track, take, frames)
                }))
                .map(|(track_id, audio, pass_frames)| StoppedTake {
                    track_id,
                    audio,
                    pass_frames,
                    destination: self.recording_destination(track_id),
                })
                .collect();
            let region = self.project.transport.loop_region;
            let settings = FinalizeSettings {
                start_tick,
                offset_ms: self.recording.offset_ms,
                loop_span: (loop_len_ticks > 0
                    && region.enabled
                    && region.is_valid()
                    && region.start_tick == start_tick
                    && region.length_ticks() == loop_len_ticks)
                    .then_some((region.start_tick, loop_len_ticks)),
                input_counters,
                project_path: self.current_project_path.clone(),
            };
            self.start_recording_finalization(stopped, settings, ui_time);
            if !self.recording.is_finalizing() {
                // The worker could not start and the take was parked; no
                // later completion will release a timing lock.
                self.recording.timing_lock = None;
            }
            // Audio lands asynchronously with its own undo entry.
            return false;
        }
        self.recording.timing_lock = None;
        self.recording.extra_audio.clear();

        let rel_end = cum_rel_end;
        for (pitch, (note_start, velocity)) in active_notes {
            notes.push(MidiNote {
                id: 0,
                pitch,
                velocity: velocity.clamp(1, 127),
                start_tick: note_start,
                duration_ticks: rel_end.saturating_sub(note_start).max(60),
            });
        }
        if notes.is_empty() && control_events.is_empty() {
            self.set_status("Recording stopped (no MIDI notes captured)", false, ui_time);
            return false;
        }

        // Loop recording: partition cumulative ticks into passes and keep
        // each as a take on a clip spanning exactly the loop region.
        let region = self.project.transport.loop_region;
        if loop_len_ticks > 0
            && region.enabled
            && region.is_valid()
            && region.start_tick == start_tick
            && region.length_ticks() == loop_len_ticks
        {
            let loop_len = loop_len_ticks;
            let max_cum_end = notes.iter().map(|n| n.end_tick()).max().unwrap_or(0).max(
                control_events
                    .iter()
                    .map(|p| p.tick.saturating_add(1))
                    .max()
                    .unwrap_or(0),
            );
            // The active take is the last pass with content; stopping just
            // after a wrap must not select the new empty pass.
            let pass_count = (max_cum_end.div_ceil(loop_len)).max(1) as usize;
            let active_pass = pass_count - 1;
            let note_total = notes.len();
            let Some(clip_id) =
                self.project
                    .add_clip(track_id, "Recorded MIDI", region.start_tick, loop_len)
            else {
                self.set_status(
                    "Recording target can no longer accept clips ÃƒÂ¢Ã¢â€šÂ¬Ã¢â‚¬Â the take could not be placed",
                    true,
                    ui_time,
                );
                return false;
            };
            let mut takes = Vec::new();
            for pass in 0..pass_count {
                let base = pass as u64 * loop_len;
                let mut take_notes = Vec::new();
                for note in &notes {
                    if note.start_tick < base || note.start_tick >= base + loop_len {
                        continue;
                    }
                    let local_start = note.start_tick - base;
                    let local_end =
                        (note.end_tick().min(base + loop_len) - base).max(local_start + 1);
                    let id = if pass == active_pass {
                        match self.project.add_note(
                            track_id,
                            clip_id,
                            note.pitch,
                            note.velocity,
                            local_start,
                            local_end - local_start,
                        ) {
                            Some(id) => id,
                            None => continue,
                        }
                    } else {
                        self.project.allocate_id()
                    };
                    take_notes.push(MidiNote {
                        id,
                        pitch: note.pitch,
                        velocity: note.velocity,
                        start_tick: local_start,
                        duration_ticks: local_end - local_start,
                    });
                }
                let mut take_controls = Vec::new();
                for point in &control_events {
                    if point.tick < base || point.tick >= base + loop_len {
                        continue;
                    }
                    let local = point.tick - base;
                    let id = if pass == active_pass {
                        match self.project.add_control_point(
                            track_id,
                            clip_id,
                            point.kind,
                            local,
                            point.value,
                        ) {
                            Some(id) => id,
                            None => continue,
                        }
                    } else {
                        self.project.allocate_id()
                    };
                    take_controls.push(MidiControlPoint {
                        id,
                        tick: local,
                        kind: point.kind,
                        value: point.value,
                    });
                }
                takes.push(MidiTake {
                    name: format!("Take {}", pass + 1),
                    notes: take_notes,
                    control_events: take_controls,
                });
            }
            if let Some(clip) = self.project.clip_mut(track_id, clip_id) {
                clip.takes = takes;
                clip.active_take = active_pass;
            }
            self.selected_track_id = Some(track_id);
            self.selected_clip = Some(SelectedClip::Midi(clip_id));
            self.sync_sequence_to_engine();
            self.set_status(
                format!("Recorded {note_total} MIDI note(s) into clip"),
                false,
                ui_time,
            );
            return true;
        }

        let sig = self.project.transport.time_signature;
        let bar_ticks = sig.ticks_per_bar().max(1);
        let clip_start = (start_tick / bar_ticks) * bar_ticks;
        let offset = start_tick - clip_start;
        let mut max_note_end = rel_end.saturating_add(offset);
        for note in &mut notes {
            note.start_tick = note.start_tick.saturating_add(offset);
            max_note_end = max_note_end.max(note.end_tick());
        }
        for point in &mut control_events {
            point.tick = point.tick.saturating_add(offset);
            max_note_end = max_note_end.max(point.tick.saturating_add(1));
        }
        let bars = max_note_end.div_ceil(bar_ticks).max(1);
        let clip_len = bars * bar_ticks;
        let note_count = notes.len();
        // Overdub: merge into the existing clip overlapping the take window
        // (committed at take end) instead of creating an overlapping duplicate.
        if self.recording.midi_overdub {
            let take_end = clip_start.saturating_add(clip_len);
            let existing = self.project.track(track_id).and_then(|track| {
                track
                    .clips
                    .iter()
                    .filter(|clip| {
                        clip.start_tick < take_end
                            && clip.start_tick.saturating_add(clip.length_ticks) > clip_start
                    })
                    .min_by_key(|clip| clip.start_tick)
                    .map(|clip| {
                        (
                            clip.id,
                            clip.start_tick,
                            clip.start_tick.saturating_add(clip.length_ticks),
                        )
                    })
            });
            if let Some((existing_id, existing_start, existing_end)) = existing {
                let delta = i64::try_from(clip_start).unwrap_or(0)
                    - i64::try_from(existing_start).unwrap_or(0);
                let mut merged = 0_usize;
                for note in &notes {
                    let local = i64::try_from(note.start_tick).unwrap_or(0) + delta;
                    if local >= 0
                        && self
                            .project
                            .add_note(
                                track_id,
                                existing_id,
                                note.pitch,
                                note.velocity,
                                local as u64,
                                note.duration_ticks,
                            )
                            .is_some()
                    {
                        merged += 1;
                    }
                }
                for point in &control_events {
                    let local = i64::try_from(point.tick).unwrap_or(0) + delta;
                    if local >= 0 {
                        let _ = self.project.add_control_point(
                            track_id,
                            existing_id,
                            point.kind,
                            local as u64,
                            point.value,
                        );
                    }
                }
                let needed_end = existing_end.max(take_end);
                if needed_end > existing_end {
                    let _ = self.project.resize_clip(
                        track_id,
                        existing_id,
                        needed_end - existing_start,
                    );
                }
                if let Some(clip) = self.project.clip_mut(track_id, existing_id) {
                    clip.notes.sort_by_key(|n| (n.start_tick, n.pitch));
                }
                self.selected_track_id = Some(track_id);
                self.selected_clip = Some(SelectedClip::Midi(existing_id));
                self.sync_sequence_to_engine();
                self.set_status(
                    format!("Overdubbed {merged} MIDI note(s) into clip"),
                    false,
                    ui_time,
                );
                return true;
            }
        }
        if let Some(clip_id) =
            self.project
                .add_clip(track_id, "Recorded MIDI", clip_start, clip_len)
        {
            for note in notes {
                let _ = self.project.add_note(
                    track_id,
                    clip_id,
                    note.pitch,
                    note.velocity,
                    note.start_tick,
                    note.duration_ticks,
                );
            }
            for point in control_events {
                let _ = self.project.add_control_point(
                    track_id,
                    clip_id,
                    point.kind,
                    point.tick,
                    point.value,
                );
            }
            self.selected_track_id = Some(track_id);
            self.selected_clip = Some(SelectedClip::Midi(clip_id));
            self.sync_sequence_to_engine();
            self.set_status(
                format!("Recorded {note_count} MIDI note(s) into clip"),
                false,
                ui_time,
            );
            return true;
        }
        self.set_status(
            "Recording target can no longer accept clips ÃƒÂ¢Ã¢â€šÂ¬Ã¢â‚¬Â the take could not be placed",
            true,
            ui_time,
        );
        false
    }

    /// Opens the shared audio input if it isn't open, and hands its monitor feed to the
    /// engine when the input and output run at the same rate. `false` (with a status
    /// message) when the device can't be opened.
    fn open_live_input(&mut self, ui_time: f64) -> bool {
        if self.recording.live_input.is_some() {
            return true;
        }
        let host_id = self
            .audio_host
            .as_ref()
            .map(|host| host.host_id)
            .or(self.selected_host_id);
        match daw_engine::AudioInput::start(
            host_id,
            self.recording.input_device.as_deref(),
            self.recording.input_channel_map,
        ) {
            Ok(mut input) => {
                let output_rate = self.audio_host.as_ref().map(|host| host.sample_rate);
                if let Some(mut feed) = input.take_monitor_feed()
                    && let Some(output_rate) = output_rate
                {
                    // The feed resamples, so the input may run at a different rate.
                    feed.set_output_rate(output_rate);
                    if let Some(ch) = &mut self.channels {
                        ch.clap_cmd_tx.send(ClapTrackCommand::SetMonitor {
                            feed: Some(Box::new(feed)),
                        });
                    }
                }
                self.recording.monitor_sent_track = u64::MAX;
                self.recording.live_input = Some(input);
                self.recording.input_failure = None;
                true
            }
            Err(err) => {
                // Remember what failed so `update_live_input` does not hammer
                // the device (and the status bar) every frame; the cache key
                // clears itself when device, backend, or rate changes.
                self.recording.input_failure = Some((
                    self.recording.input_device.clone(),
                    self.selected_host_id,
                    self.audio_host.as_ref().map(|host| host.sample_rate),
                ));
                self.set_status(format!("Can't open the audio input: {err}"), true, ui_time);
                false
            }
        }
    }

    /// Stops the shared input and detaches its monitor feed from the engine.
    pub(crate) fn close_live_input(&mut self) {
        if self.recording.live_input.take().is_some()
            && let Some(ch) = &mut self.channels
        {
            ch.clap_cmd_tx
                .send(ClapTrackCommand::SetMonitor { feed: None });
            ch.clap_cmd_tx
                .send(ClapTrackCommand::SetMonitorTrack { track_id: 0 });
        }
        self.recording.monitor_sent_track = 0;
    }

    /// Opens the input while recording audio, monitoring, or testing needs it, closes it
    /// otherwise, and keeps the engine monitoring the armed track.
    fn update_live_input(&mut self, ui_time: f64) {
        let recording_audio = self.is_recording_audio();
        let monitor_track = if self.recording.record_audio
            && self.recording.monitor_audio
            && self.audio_host.is_some()
        {
            self.project
                .tracks
                .iter()
                .find(|t| t.armed && t.accepts_clips())
                .map_or(0, |t| t.id)
        } else {
            0
        };
        if !(self.recording.input_testing || recording_audio || monitor_track != 0) {
            self.close_live_input();
            return;
        }
        // The same device/host/rate already failed to open: don't retry (and
        // re-report) every frame. Re-toggling monitoring/testing, changing
        // the input device, or switching backend clears the cached failure.
        let failure_key = (
            self.recording.input_device.clone(),
            self.selected_host_id,
            self.audio_host.as_ref().map(|host| host.sample_rate),
        );
        if self.recording.input_failure.as_ref() == Some(&failure_key) {
            return;
        }
        if !self.open_live_input(ui_time) {
            // Don't retry every frame; the user can turn these back on.
            self.recording.input_testing = false;
            self.recording.monitor_audio = false;
            return;
        }
        if monitor_track != self.recording.monitor_sent_track
            && let Some(ch) = &mut self.channels
        {
            ch.clap_cmd_tx.send(ClapTrackCommand::SetMonitorTrack {
                track_id: monitor_track,
            });
            self.recording.monitor_sent_track = monitor_track;
        }
    }

    /// Moves captured input into the take (dropped during a count-in or when not
    /// recording). The first drain after recording starts keeps only the audio since the
    /// start tick.
    fn capture_audio_input(&mut self) {
        let now_tick = self.tick_at_ns(monotonic_ns());
        let tempo = self.project.tempo_map();
        let engine_playing = self.latest_telemetry.as_ref().is_some_and(|t| t.playing);
        let primary_map = self
            .recording
            .session
            .as_ref()
            .map(|session| self.input_map_for_track(session.track_id))
            .unwrap_or_default();
        let extra_maps: Vec<(usize, daw_engine::InputChannelMap)> = self
            .recording
            .extra_audio
            .iter()
            .enumerate()
            .map(|(index, (track_id, _))| (index, self.input_map_for_track(*track_id)))
            .collect();
        let RecordingState {
            live_input,
            session,
            extra_audio,
            input_level,
            ..
        } = &mut self.recording;
        let Some(input) = live_input else {
            *input_level = 0.0;
            self.timeline.recording_peaks.clear();
            return;
        };
        *input_level = input.take_peak().max(*input_level * 0.85);
        let Some(RecordSession {
            audio: Some(take),
            phase,
            ..
        }) = session
        else {
            input.discard();
            self.timeline.recording_peaks.clear();
            return;
        };
        let mut journal_errors: Vec<String> = Vec::new();
        match phase {
            RecordPhase::CountIn { .. } | RecordPhase::PreRoll { .. } => input.discard(),
            // Playback was requested but the engine has not started yet: nothing is being
            // recorded against the timeline, so don't start the take.
            RecordPhase::Recording { .. } if !engine_playing => input.discard(),
            RecordPhase::Recording { start_tick, .. } => {
                let start_tick = *start_tick;
                let dropped = input.dropped_frames();
                let mut raw = Vec::new();
                let raw_channels = input.drain_raw_into(&mut raw);
                let mut apply = |take: &mut AudioTake, map: daw_engine::InputChannelMap| {
                    let mut fresh = Vec::new();
                    daw_engine::demux_interleaved(&raw, raw_channels, map, &mut fresh);
                    if take.started {
                        take.append_interleaved(&fresh);
                        // Silence-pad frames dropped since the last drain so
                        // the take stays timeline-aligned (drained audio
                        // first, gap after it).
                        take.pad_dropped(dropped);
                    } else {
                        let elapsed = tempo
                            .tick_to_sample(now_tick, take.sample_rate)
                            .saturating_sub(tempo.tick_to_sample(start_tick, take.sample_rate));
                        let keep = (elapsed as usize * 2).min(fresh.len());
                        take.append_interleaved(&fresh[fresh.len() - keep..]);
                        // Drops before the trimmed start are irrelevant.
                        take.dropped_seen = dropped;
                        take.started = true;
                    }
                    // Every take mirrors every drain; each failure is
                    // reported (once) rather than only the first.
                    journal_errors.extend(take.sync_journal());
                };
                apply(take, primary_map);
                for (index, map) in &extra_maps {
                    if let Some((_, extra)) = extra_audio.get_mut(*index) {
                        apply(extra, *map);
                    }
                }
            }
        }
        // Live waveform buckets completed by this drain (computed
        // incrementally in `append_interleaved`).
        let done_peaks = take.take_peaks();
        self.timeline.recording_peaks.extend(done_peaks);
        self.timeline.recording_sample_rate = take.sample_rate;
        for error in journal_errors {
            self.set_status(
                format!("{error} ÃƒÂ¢Ã¢â€šÂ¬Ã¢â‚¬Â this take is no longer crash-protected"),
                true,
                self.last_ui_time,
            );
        }
    }

    /// Moves take journals left by a crashed session to `Recovered Takes`
    /// and says where they went (runs once at startup).
    pub(super) fn recover_journaled_takes(&mut self) {
        let (Some(journal), Some(recovered)) = (
            crate::recording_journal::journal_dir(),
            crate::recording_journal::recovered_dir(),
        ) else {
            return;
        };
        let moved = crate::recording_journal::recover_orphans(&journal, &recovered);
        if !moved.is_empty() {
            self.set_status(
                format!(
                    "Recovered {} unsaved recording take(s) from a crash to {}",
                    moved.len(),
                    recovered.display()
                ),
                true,
                0.0,
            );
        }
    }

    fn input_map_for_track(&self, track_id: u64) -> daw_engine::InputChannelMap {
        self.project
            .track(track_id)
            .map_or(self.recording.input_channel_map, |track| {
                match track.input_source {
                    daw_core::TrackInputSource::AudioMono(channel) => {
                        daw_engine::InputChannelMap::Mono(channel)
                    }
                    daw_core::TrackInputSource::AudioStereo(channel) => {
                        daw_engine::InputChannelMap::StereoPair(channel)
                    }
                    daw_core::TrackInputSource::Midi => self.recording.input_channel_map,
                }
            })
    }

    /// Drains the residual input ring buffer (frames arrived since the
    /// last capture poll) exactly once, demuxing it into the primary take
    /// and every extra take by their own channel maps. Runs before any
    /// take is finished, and returns the input's dropped/error counters
    /// at drain time. The finalization worker must not drain the live ring
    /// again, because the still-running stream keeps capturing post-stop
    /// audio while earlier takes are written, and a second drain would
    /// demux that tail through the single live channel map (the
    /// primary's) instead of each take's own.
    fn drain_finish_residual(
        &mut self,
        primary: &mut AudioTake,
        extras: &mut [(u64, AudioTake)],
        primary_track_id: u64,
        start_tick: u64,
    ) -> Option<(u64, u64)> {
        let primary_map = self.input_map_for_track(primary_track_id);
        let extra_maps: Vec<(usize, daw_engine::InputChannelMap)> = extras
            .iter()
            .enumerate()
            .map(|(index, (track_id, _))| (index, self.input_map_for_track(*track_id)))
            .collect();
        let now_tick = self.tick_at_ns(monotonic_ns());
        let tempo = self.project.tempo_map();
        let elapsed_frames = |sample_rate: u32| {
            tempo
                .tick_to_sample(now_tick, sample_rate)
                .saturating_sub(tempo.tick_to_sample(start_tick, sample_rate)) as usize
        };
        let Some(input) = &mut self.recording.live_input else {
            return None;
        };
        let dropped = input.dropped_frames();
        let errors = input.error_count();
        let mut raw = Vec::new();
        let raw_channels = input.drain_raw_into(&mut raw);
        let primary_elapsed = elapsed_frames(primary.sample_rate);
        apply_drained_raw(
            primary,
            &raw,
            raw_channels,
            primary_map,
            dropped,
            primary_elapsed,
        );
        for (index, map) in extra_maps {
            let extra = &mut extras[index].1;
            let elapsed = elapsed_frames(extra.sample_rate);
            apply_drained_raw(extra, &raw, raw_channels, map, dropped, elapsed);
        }
        Some((dropped, errors))
    }

    #[allow(clippy::too_many_arguments)]
    fn start_recording_finalization(
        &mut self,
        stopped: Vec<StoppedTake>,
        settings: FinalizeSettings,
        ui_time: f64,
    ) {
        let (start, batches) = mpsc::sync_channel::<Vec<StoppedTake>>(1);
        let (complete, finished) = mpsc::channel();
        let worker_settings = settings.clone();
        let worker = std::thread::Builder::new()
            .name("recording-finalization".to_owned())
            .spawn(move || {
                if let Ok(stopped) = batches.recv() {
                    let results = stopped
                        .into_iter()
                        .filter_map(|take| finalize_take(take, &worker_settings, true))
                        .collect();
                    let _ = complete.send(results);
                }
            });
        if let Err(err) = worker {
            // Leave the in-memory take and its queued recovery audio intact.
            for take in stopped {
                if let Some(result) = finalize_take(take, &settings, false) {
                    self.recording.unsaved_takes.push(result.take);
                }
            }
            self.set_status(
                format!("Could not start recording finalization: {err}"),
                true,
                ui_time,
            );
            return;
        }
        // The worker's first action is to receive this batch. Capacity one
        // lets the UI hand it off whether the worker has been scheduled or not.
        if let Err(err) = start.try_send(stopped) {
            // A worker that exited before receiving (or an impossible full
            // queue) must not turn into a panic on the UI thread. Keep the
            // take sources intact and let the user retry from the banner.
            let stopped = match err {
                mpsc::TrySendError::Full(stopped) | mpsc::TrySendError::Disconnected(stopped) => {
                    stopped
                }
            };
            for take in stopped {
                if let Some(result) = finalize_take(take, &settings, false) {
                    self.recording.unsaved_takes.push(result.take);
                }
            }
            self.set_status(
                "Recording finalization stopped unexpectedly; the take was parked",
                true,
                ui_time,
            );
            return;
        }
        self.recording.finalization = Some(RecordingFinalization {
            generation: self.project_generation,
            finished,
        });
        self.set_status("Finalizing recording...", false, ui_time);
    }

    pub(crate) fn poll_recording_finalization(&mut self, ui_time: f64) {
        let Some(job) = &self.recording.finalization else {
            return;
        };
        let result = match job.finished.try_recv() {
            Err(mpsc::TryRecvError::Empty) => return,
            result => result,
        };
        let generation = job.generation;
        self.complete_recording_finalization(generation, result.ok(), ui_time);
    }

    fn complete_recording_finalization(
        &mut self,
        generation: u64,
        result: Option<Vec<FinalizedTake>>,
        ui_time: f64,
    ) {
        self.recording.finalization = None;
        let save = self.recording.save_after_finalization.take();
        match result {
            Some(results) if generation == self.project_generation => {
                self.land_finalized_recordings(results, ui_time);
                if let Some(before_action) = save {
                    if self.recording.unsaved_takes.is_empty() {
                        self.finish_auto_write(ui_time);
                        self.save_project_or_pick(before_action, ui_time);
                    } else {
                        self.files.pending_action = None;
                    }
                }
            }
            Some(results) => {
                // The project was replaced while the worker was publishing.
                // The clips belong to the old project, but the audio is still
                // the only copy of the performance: park every take in the
                // banner instead of dropping the in-memory buffer or leaving
                // an unreferenced file behind.
                self.park_finalized_recordings(results, ui_time);
            }
            None => {
                self.files.pending_action = None;
                self.set_status("Recording finalization exited unexpectedly; check Recovered Takes after restarting", true, ui_time);
            }
        }
        // The take's start tick and loop span were measured against the
        // record-start tempo/loop; only now may editors move them again.
        self.recording.timing_lock = None;
    }

    /// Keeps every finished take recoverable when the project it was recorded
    /// into is no longer current. Published media becomes a parked file; a
    /// take that only exists in the journal or in memory keeps that source.
    fn park_finalized_recordings(&mut self, results: Vec<FinalizedTake>, ui_time: f64) {
        let count = results.len();
        for FinalizedTake {
            mut take,
            media,
            warning: _,
        } in results
        {
            if let Some(PublishedTake { path, .. }) = media {
                take.remove_recovery();
                take.source = ParkedSamples::File {
                    path,
                    offset_ms: 0.0,
                };
            }
            self.recording.unsaved_takes.push(take);
        }
        if count > 0 {
            self.set_status(
                "The project changed while finalizing; recorded audio is parked in the banner above",
                true,
                ui_time,
            );
        }
    }

    fn land_finalized_recordings(&mut self, results: Vec<FinalizedTake>, ui_time: f64) {
        if results.is_empty() {
            self.set_status("Recording stopped (no audio captured)", false, ui_time);
            return;
        }
        let before = self.project.clone();
        let mut warning = None;
        let mut landed = false;
        // Landed takes keep their journal + manifest until the project
        // edit is persisted in a recovery snapshot (see below).
        let mut landed_takes: Vec<UnsavedTake> = Vec::new();
        for FinalizedTake {
            mut take,
            media,
            warning: take_warning,
        } in results
        {
            if let Some(message) = take_warning {
                warning = Some(message);
            }
            if let Some(media) = media {
                match self.place_audio_take(
                    take.track_id,
                    take.start_tick,
                    take.sample_rate,
                    take.dropped,
                    &take.take_offsets,
                    take.loop_span,
                    media,
                    ui_time,
                ) {
                    Ok(()) => {
                        landed = true;
                        landed_takes.push(take);
                        continue;
                    }
                    Err(TakeCommitError::Orphan(path)) => {
                        take.remove_recovery();
                        take.source = ParkedSamples::File {
                            path,
                            offset_ms: 0.0,
                        };
                    }
                    Err(TakeCommitError::Nothing) => unreachable!("placement has published media"),
                }
            }
            self.recording.unsaved_takes.push(take);
        }
        if landed {
            self.sync_audio_clips_to_engine();
            self.commit_recorded_edit(&before, crate::edit::Sync::NONE);
            // Persist before releasing the journal/manifests: a crash from
            // here on recovers placement from the snapshot instead of
            // stranding the published WAV. If the snapshot could not be
            // written, dropping the takes without discarding leaves both
            // journal and manifest for startup reconciliation.
            self.write_recovery_now(ui_time);
            let persisted = self.recovery_snapshot_exists();
            for take in landed_takes {
                if persisted {
                    take.discard();
                }
            }
        }
        if !self.recording.unsaved_takes.is_empty() {
            warning.get_or_insert_with(|| {
                "Recording could not be placed or saved. Use Retry, Save Take As, or Discard."
                    .to_owned()
            });
        }
        if let Some(message) = warning {
            self.set_status(message, true, ui_time);
        }
    }

    fn recording_destination(&self, track_id: u64) -> Option<RecordingDestination> {
        let track = self
            .project
            .track(track_id)
            .filter(|track| track.accepts_clips())?;
        let name: String = track
            .name
            .chars()
            .take(80)
            .map(|c| {
                if c.is_alphanumeric() || c == ' ' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_secs());
        Some(RecordingDestination {
            dir: recordings_dir(self.current_project_path.as_deref()),
            name: format!("{} {stamp}.wav", name.trim()),
        })
    }

    /// Writes `samples` to a WAV file and places them as an audio clip at
    /// `start_tick`. With `forced_path` the picker already confirmed the
    /// destination; `forced_overwrite` carries that consent into the atomic
    /// write (project-media destinations are refused by the caller).
    /// Otherwise a fresh take filename is picked and existing takes are
    /// never clobbered. When `journal_path` is given (and its offset is
    /// already applied, i.e. `offset_ms == 0`), the finished journal WAV is
    /// adopted by moving it instead of re-encoding the take.
    #[allow(clippy::too_many_arguments)]
    fn commit_audio_take(
        &mut self,
        track_id: u64,
        start_tick: u64,
        samples: &[f32],
        sample_rate: u32,
        dropped: u64,
        forced_path: Option<&std::path::Path>,
        forced_overwrite: bool,
        take_offsets: &[f64],
        loop_span: Option<(u64, u64)>,
        journal_path: Option<&std::path::Path>,
        ui_time: f64,
    ) -> Result<(), TakeCommitError> {
        // Validate placement before writing any WAV: the target track may
        // have been deleted/frozen while recording (the delete/freeze
        // guards only cover the primary session track). Callers park the
        // samples in memory on failure, so nothing is lost ÃƒÂ¢Ã¢â€šÂ¬Ã¢â‚¬Â but a WAV
        // written here first would be orphaned by every failed retry.
        if !self
            .project
            .track(track_id)
            .is_some_and(|track| track.accepts_clips())
        {
            self.set_status(
                "Recording couldn't be saved ÃƒÂ¢Ã¢â€šÂ¬Ã¢â‚¬Â its track no longer accepts clips",
                true,
                ui_time,
            );
            return Err(TakeCommitError::Nothing);
        }
        let destination = self
            .recording_destination(track_id)
            .expect("validated track");
        let (media, warning) = publish_take(
            &destination,
            forced_path,
            forced_overwrite,
            journal_path,
            sample_rate,
            samples,
        )
        .map_err(|message| {
            self.set_status(message, true, ui_time);
            TakeCommitError::Nothing
        })?;
        self.place_audio_take(
            track_id,
            start_tick,
            sample_rate,
            dropped,
            take_offsets,
            loop_span,
            media,
            ui_time,
        )?;
        self.sync_audio_clips_to_engine();
        if let Some(message) = warning {
            self.set_status(message, true, ui_time);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn place_audio_take(
        &mut self,
        track_id: u64,
        start_tick: u64,
        sample_rate: u32,
        dropped: u64,
        take_offsets: &[f64],
        loop_span: Option<(u64, u64)>,
        media: PublishedTake,
        ui_time: f64,
    ) -> Result<(), TakeCommitError> {
        let PublishedTake {
            path,
            decoded,
            frames,
        } = media;
        let Some(track) = self
            .project
            .track(track_id)
            .filter(|track| track.accepts_clips())
        else {
            return Err(TakeCommitError::Orphan(path));
        };
        let track_name = track.name.clone();
        let tempo = self.project.tempo_map();
        let (clip_start_tick, length_ticks, window_secs) = match loop_span {
            Some((span_start, span_len)) => (
                span_start,
                span_len.max(1),
                tempo.tick_to_seconds(span_start.saturating_add(span_len))
                    - tempo.tick_to_seconds(span_start),
            ),
            None => {
                let end_sample = tempo
                    .tick_to_sample(start_tick, sample_rate)
                    .saturating_add(frames as u64);
                (
                    start_tick,
                    tempo
                        .sample_to_tick(end_sample, sample_rate)
                        .saturating_sub(start_tick)
                        .max(1),
                    frames as f64 / f64::from(sample_rate),
                )
            }
        };
        let Some(clip_id) = self.project.add_audio_clip(
            track_id,
            format!("{track_name} Take"),
            path.to_string_lossy(),
            clip_start_tick,
            length_ticks,
        ) else {
            // The take file exists but the clip could not be placed: hand it
            // back so the caller can park the file instead of leaking it.
            self.set_status(
                "Recording couldn't be placed ÃƒÂ¢Ã¢â€šÂ¬Ã¢â‚¬Â the take is parked in the banner above",
                true,
                ui_time,
            );
            return Err(TakeCommitError::Orphan(path));
        };
        if let Some(clip) = self.project.audio_clip_mut(track_id, clip_id) {
            clip.source_window_secs = Some(window_secs);
            if !take_offsets.is_empty() {
                clip.takes = take_offsets
                    .iter()
                    .enumerate()
                    .map(|(index, offset_secs)| daw_core::AudioTake {
                        name: format!("Take {}", index + 1),
                        file_path: path.to_string_lossy().into_owned(),
                        offset_secs: *offset_secs,
                    })
                    .collect();
                clip.active_take = clip.takes.len() - 1;
                clip.offset_secs = *take_offsets.last().unwrap_or(&0.0);
            }
        }
        self.audio_cache.insert(path, decoded);
        self.selected_track_id = Some(track_id);
        self.selected_clip = Some(SelectedClip::Audio(clip_id));
        let secs = frames as f64 / f64::from(sample_rate);
        if dropped > 0 {
            self.set_status(
                format!("Recorded {secs:.1} s of audio; {dropped} frames were lost while the app was busy and replaced with silence"),
                true,
                ui_time,
            );
        } else {
            self.set_status(
                format!(
                    "Recorded {secs:.1} s of audio onto ÃƒÂ¢Ã¢â€šÂ¬Ã…â€œ{track_name}ÃƒÂ¢Ã¢â€šÂ¬Ã‚Â"
                ),
                false,
                ui_time,
            );
        }
        Ok(())
    }

    /// Discards every parked take, deleting its WAV. Only for an explicit
    /// user Discard (the file is otherwise left for recovery).
    pub(super) fn discard_unsaved_takes(&mut self) {
        for take in self.recording.unsaved_takes.drain(..) {
            take.discard();
        }
    }

    /// Retries committing the parked failed take to a fresh take filename.
    pub(super) fn retry_unsaved_take(&mut self, ui_time: f64) -> bool {
        self.commit_unsaved_take(None, false, ui_time)
    }

    /// Commits the parked failed take to a picker-chosen path. The
    /// destination is refused when it is project media (active or inactive
    /// takes, the project file, or a mounted plug-in bundle); the take
    /// stays parked so it can be retried elsewhere.
    pub(super) fn commit_unsaved_take_to(
        &mut self,
        path: &std::path::Path,
        overwrite: bool,
        ui_time: f64,
    ) -> bool {
        if let Err(err) = crate::project_files::check_destination(
            &self.project,
            path,
            self.current_project_path.as_deref(),
        ) {
            self.set_status(
                format!("Can't save the recording there: {err}"),
                true,
                ui_time,
            );
            return false;
        }
        self.commit_unsaved_take(Some(path), overwrite, ui_time)
    }

    fn commit_unsaved_take(
        &mut self,
        forced_path: Option<&std::path::Path>,
        forced_overwrite: bool,
        ui_time: f64,
    ) -> bool {
        if forced_path.is_some() {
            // Save Take As lands the first parked take at the chosen path;
            // any others stay parked for Retry/Discard.
            if self.recording.unsaved_takes.is_empty() {
                return false;
            }
            let take = self.recording.unsaved_takes.remove(0);
            return match self.try_commit_parked_take(take, forced_path, forced_overwrite, ui_time) {
                Ok(()) => true,
                Err(take) => {
                    self.recording.unsaved_takes.insert(0, *take);
                    self.set_status(
                        "Still couldn't save the recording ÃƒÂ¢Ã¢â€šÂ¬Ã¢â‚¬Â Retry, Save Take AsÃƒÂ¢Ã¢â€šÂ¬Ã‚Â¦, or Discard",
                        true,
                        ui_time,
                    );
                    false
                }
            };
        }
        // Retry lands every parked take; failures stay parked (in order)
        // for another Retry / Save Take As / Discard.
        let parked = std::mem::take(&mut self.recording.unsaved_takes);
        let mut remaining = Vec::new();
        let mut all_ok = true;
        for take in parked {
            match self.try_commit_parked_take(take, None, false, ui_time) {
                Ok(()) => {}
                Err(take) => {
                    remaining.push(*take);
                    all_ok = false;
                }
            }
        }
        self.recording.unsaved_takes = remaining;
        if !all_ok {
            self.set_status(
                "Still couldn't save the recording ÃƒÂ¢Ã¢â€šÂ¬Ã¢â‚¬Â Retry, Save Take AsÃƒÂ¢Ã¢â€šÂ¬Ã‚Â¦, or Discard",
                true,
                ui_time,
            );
        }
        all_ok && self.recording.unsaved_takes.is_empty()
    }

    /// Commits one parked take (one undo step on success), returning it
    /// for re-parking on failure. A take parked as a finished WAV is read
    /// back here (never kept in RAM while it waits) and its record offset
    /// is applied before placing it.
    fn try_commit_parked_take(
        &mut self,
        mut take: UnsavedTake,
        forced_path: Option<&std::path::Path>,
        forced_overwrite: bool,
        ui_time: f64,
    ) -> Result<(), Box<UnsavedTake>> {
        let before = self.project.clone();
        let (samples, journal_path) = match &take.source {
            ParkedSamples::Memory(samples) => {
                (std::borrow::Cow::Borrowed(samples.as_slice()), None)
            }
            ParkedSamples::File { path, offset_ms } => match read_parked_take(path) {
                Ok(mut samples) => {
                    if *offset_ms != 0.0 {
                        apply_record_offset(&mut samples, *offset_ms, take.sample_rate);
                    }
                    // Only an unadjusted journal can be adopted by move.
                    let journal = (*offset_ms == 0.0).then_some(path.as_path());
                    (std::borrow::Cow::Owned(samples), journal)
                }
                Err(err) => {
                    self.set_status(
                        format!(
                            "Couldn't read the parked recording at {}: {err}",
                            path.display()
                        ),
                        true,
                        ui_time,
                    );
                    return Err(Box::new(take));
                }
            },
        };
        let result = self.commit_audio_take(
            take.track_id,
            take.start_tick,
            &samples,
            take.sample_rate,
            take.dropped,
            forced_path,
            forced_overwrite,
            &take.take_offsets,
            take.loop_span,
            journal_path,
            ui_time,
        );
        match result {
            Ok(()) => {
                self.commit_recorded_edit(&before, crate::edit::Sync::NONE);
                self.write_recovery_now(ui_time);
                take.discard();
                Ok(())
            }
            Err(TakeCommitError::Orphan(path)) => {
                // The take is now a file; park that file (not a duplicate
                // in-memory copy) so a second placement failure loses
                // nothing and pins no audio in RAM.
                take.remove_recovery();
                take.source = ParkedSamples::File {
                    path,
                    offset_ms: 0.0,
                };
                Err(Box::new(take))
            }
            Err(TakeCommitError::Nothing) => Err(Box::new(take)),
        }
    }

    /// Banner for parked failed takes: retry the saves, pick a destination
    /// for the first take, or discard them all. Shown at the top of the
    /// central panel.
    pub(super) fn draw_unsaved_take_banner(&mut self, ui: &mut egui::Ui, ui_time: f64) {
        if self.recording.unsaved_takes.is_empty() {
            return;
        }
        let parked_count = self.recording.unsaved_takes.len();
        egui::Frame::new()
            .fill(crate::theme::role::DANGER_CONTAINER)
            .corner_radius(8.0)
            .inner_margin(egui::Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    use crate::theme::Button;
                    ui.label(
                        egui::RichText::new(if parked_count == 1 {
                            "A recording couldn't be saved.".to_owned()
                        } else {
                            format!("{parked_count} recordings couldn't be saved.")
                        })
                        .color(crate::theme::role::ON_DANGER_CONTAINER),
                    );
                    if ui.add(Button::primary("Retry").small()).clicked() {
                        self.retry_unsaved_take(ui_time);
                    }
                    if ui
                        .add(Button::new("Save Take AsÃƒÂ¢Ã¢â€šÂ¬Ã‚Â¦").small())
                        .clicked()
                    {
                        self.files.picker = Some(crate::project_files::FilePicker::SaveTakeAs);
                    }
                    if ui.add(Button::danger("Discard").small()).clicked() {
                        self.discard_unsaved_takes();
                        self.set_status(
                            if parked_count == 1 {
                                "Discarded the unsaved recording".to_owned()
                            } else {
                                format!("Discarded {parked_count} unsaved recordings")
                            },
                            false,
                            ui_time,
                        );
                    }
                });
            });
        ui.add_space(4.0);
    }

    /// Keeps loop and tempo at their record-start values while a take is in
    /// progress or its asynchronous finalization is still placing the file.
    /// Engine commands are already pinned in `send_command`; this restores
    /// the model if any editor (ruler drag, Ctrl+L, tempo lane, ÃƒÂ¢Ã¢â€šÂ¬Ã‚Â¦) changed
    /// it, so the take is never measured against a moved loop or a different
    /// tempo, and the UI shows what the engine plays.
    pub(super) fn enforce_timing_lock(&mut self, ui_time: f64) {
        if self.recording.session.is_none() && !self.recording.is_finalizing() {
            self.recording.timing_lock = None;
            return;
        }
        let current = TimingLock::of(&self.project);
        let Some(lock) = &self.recording.timing_lock else {
            self.recording.timing_lock = Some(current);
            return;
        };
        if *lock == current {
            return;
        }
        let lock = lock.clone();
        let edited_tempo = self.project.tempo_map();
        self.project.transport.loop_region = lock.loop_region;
        self.project.transport.bpm = lock.bpm;
        self.project.tempo_points = lock.tempo_points;
        // A tempo edit retimed audio clips; undo that against the restored map.
        self.project.retime_audio_for_tempo(&edited_tempo);
        self.sync_project_to_engine(false, Some(ui_time));
        self.update_dirty_state();
        self.set_status("Loop and tempo are locked while recording", true, ui_time);
    }

    pub(super) fn poll_recording(&mut self, ctx: &egui::Context, ui_time: f64) {
        self.poll_midi_learn_gesture(ui_time);
        self.update_live_input(ui_time);
        self.enforce_timing_lock(ui_time);
        if self.recording.live_input.is_some() {
            // Keep the input drained and its meter moving.
            ctx.request_repaint_after(Duration::from_millis(33));
        }
        if let Some(output) = &mut self.midi_output {
            output.poll();
        }
        let mut hw_events: Vec<(daw_core::TaggedMidiEvent, u64)> = Vec::new();
        if let Some(midi_host) = &mut self.midi.host {
            midi_host.drain_recorded_events(&mut hw_events);
        }

        let engine_playing = self.latest_telemetry.is_some_and(|t| t.playing);
        let playhead = self.transport.playhead_tick;
        let mut finish_count_in = None;
        if let Some(session) = &mut self.recording.session {
            ctx.request_repaint_after(Duration::from_millis(16));
            if let RecordPhase::CountIn {
                start_tick,
                seen_stopped,
                ..
            } = &mut session.phase
            {
                if !engine_playing {
                    *seen_stopped = true;
                    *start_tick = playhead;
                } else if *seen_stopped {
                    finish_count_in = Some(*start_tick);
                }
            }
        }

        if let Some(start_tick) = finish_count_in
            && let Some(session) = &mut self.recording.session
        {
            let loop_len_ticks = {
                let region = self.project.transport.loop_region;
                if region.enabled && region.is_valid() {
                    region.length_ticks()
                } else {
                    0
                }
            };
            let (punch_in_tick, punch_out_tick) = self
                .recording
                .pending_punch
                .take()
                .unwrap_or((start_tick, None));
            if punch_in_tick > start_tick {
                session.phase = RecordPhase::PreRoll {
                    punch_in_tick,
                    punch_out_tick,
                };
                self.set_status("Pre-rollÃƒÂ¢Ã¢â€šÂ¬Ã‚Â¦", false, ui_time);
            } else {
                session.phase = RecordPhase::Recording {
                    start_tick: punch_in_tick,
                    active_notes: HashMap::new(),
                    notes: Vec::new(),
                    control_events: Vec::new(),
                    loop_len_ticks,
                    wrap_count: 0,
                    last_raw_tick: punch_in_tick,
                    prev_playhead_tick: punch_in_tick,
                    audio_pass_frames: Vec::new(),
                };
                self.recording.punch_out_tick = punch_out_tick;
                let source = if session.audio.is_some() {
                    "audio"
                } else {
                    "MIDI"
                };
                self.set_status(format!("Recording {source}ÃƒÂ¢Ã¢â€šÂ¬Ã‚Â¦"), false, ui_time);
            }
        }
        // Pre-roll ends exactly at the punch-in tick; punch-out stops the take.
        let playhead = self.transport.playhead_tick;
        let mut punch_stop = false;
        if let Some(session) = &mut self.recording.session {
            match session.phase {
                RecordPhase::PreRoll {
                    punch_in_tick,
                    punch_out_tick,
                } if playhead >= punch_in_tick => {
                    let loop_len_ticks = {
                        let region = self.project.transport.loop_region;
                        if region.enabled && region.is_valid() {
                            region.length_ticks()
                        } else {
                            0
                        }
                    };
                    session.phase = RecordPhase::Recording {
                        start_tick: punch_in_tick,
                        active_notes: HashMap::new(),
                        notes: Vec::new(),
                        control_events: Vec::new(),
                        loop_len_ticks,
                        wrap_count: 0,
                        last_raw_tick: punch_in_tick,
                        prev_playhead_tick: punch_in_tick,
                        audio_pass_frames: Vec::new(),
                    };
                    self.recording.punch_out_tick = punch_out_tick;
                    let source = if session.audio.is_some() {
                        "audio"
                    } else {
                        "MIDI"
                    };
                    self.set_status(format!("Recording {source}ÃƒÂ¢Ã¢â€šÂ¬Ã‚Â¦"), false, ui_time);
                }
                RecordPhase::Recording {
                    start_tick: rec_start,
                    loop_len_ticks,
                    wrap_count,
                    ..
                } if self.recording.punch_out_tick.is_some_and(|end| {
                    // Raw playhead never reaches a punch-out at the loop
                    // end (the engine wraps first), so also compare the
                    // cumulative recorded ticks across loop wraps.
                    playhead >= end
                        || (loop_len_ticks > 0
                            && end > rec_start
                            && wrap_count * loop_len_ticks + playhead.saturating_sub(rec_start)
                                >= end - rec_start)
                }) =>
                {
                    punch_stop = true;
                }
                _ => {}
            }
        }
        if punch_stop {
            // Auto-stop is still a recording finish: commit it as one
            // undoable edit like a manual stop, not a bare dirty flag.
            self.finish_recording_as_edit(ui_time);
            let cmd_tx = self.channels.as_mut().map(|c| &mut c.cmd_tx);
            self.transport
                .set_playing(&mut self.project.transport, false, cmd_tx);
            return;
        }
        self.capture_audio_input();

        // Loop wraps are counted from per-frame playhead polling (MIDI and
        // audio passes alike); this also stamps audio pass frames.
        self.poll_loop_wraps();

        for (tagged, _) in &hw_events {
            if !self.handle_midi_learn(tagged, ui_time) {
                self.apply_midi_mappings(tagged, ui_time);
            }
        }
        if self.is_recording() {
            for (tagged, at_ns) in hw_events {
                let ev = tagged.event;
                match ev {
                    LiveMidiEvent::NoteOn { pitch, velocity } => {
                        self.record_note_on(pitch, velocity, at_ns);
                    }
                    LiveMidiEvent::NoteOff { pitch } => {
                        self.record_note_off(pitch, at_ns);
                    }
                    LiveMidiEvent::ControlChange { cc, value } => {
                        self.record_control(
                            MidiControlKind::ControlChange(cc),
                            i16::from(value),
                            at_ns,
                        );
                    }
                    LiveMidiEvent::PitchBend(bend) => {
                        self.record_control(MidiControlKind::PitchBend, bend, at_ns);
                    }
                    LiveMidiEvent::AllNotesOff => {
                        let rel = self.record_rel_tick(at_ns);
                        if let Some(session) = &mut self.recording.session
                            && let RecordPhase::Recording {
                                active_notes,
                                notes,
                                ..
                            } = &mut session.phase
                        {
                            for (pitch, (note_start, velocity)) in active_notes.drain() {
                                notes.push(MidiNote {
                                    id: 0,
                                    pitch,
                                    velocity: velocity.clamp(1, 127),
                                    start_tick: note_start,
                                    duration_ticks: rel.saturating_sub(note_start).max(60),
                                });
                            }
                        }
                    }
                }
            }
        } else {
            // Not recording: keep the phrase for retrospective capture.
            for (tagged, at_ns) in hw_events {
                let song_tick = self.retro_song_tick();
                self.retro.push(tagged.event, at_ns, song_tick);
            }
        }
    }

    /// Turns the most recent played-but-not-recorded phrase into a MIDI clip
    /// on the armed (or selected) track.
    pub(crate) fn capture_retrospective_midi(&mut self, ui_time: f64) {
        let sig = self.project.transport.time_signature;
        let ticks_per_bar = sig.ticks_per_bar();
        let phrase = self.retro.phrase(ticks_per_bar);
        if !phrase
            .iter()
            .any(|e| matches!(e.event, LiveMidiEvent::NoteOn { .. }))
        {
            self.set_status("Play a phrase first, then Capture it", true, ui_time);
            return;
        }
        let Some(track_id) = self
            .project
            .tracks
            .iter()
            .find(|t| t.armed && t.accepts_clips())
            .map(|t| t.id)
            .or_else(|| {
                self.active_track_id().filter(|id| {
                    self.project
                        .track(*id)
                        .is_some_and(daw_core::Track::accepts_clips)
                })
            })
            .or_else(|| {
                self.project
                    .tracks
                    .iter()
                    .find(|t| t.accepts_clips())
                    .map(|t| t.id)
            })
        else {
            self.set_status("No track available for the captured phrase", true, ui_time);
            return;
        };

        let tempo = self.project.tempo_map();
        let playhead = self.transport.playhead_tick;
        let anchor_tick = daw_core::snap_tick_floor(playhead, self.timeline.snap.ticks(sig));
        let first_ns = phrase.first().map_or(0, |e| e.at_ns);
        let tick_of = |event: &RetroEvent| -> u64 {
            if let Some(tick) = event.song_tick {
                tick
            } else {
                let delta_secs = event.at_ns.saturating_sub(first_ns) as f64 / 1e9;
                tempo.seconds_to_tick(tempo.tick_to_seconds(anchor_tick) + delta_secs)
            }
        };

        // Pair note on/off per pitch (FIFO), collecting controls along the way.
        let mut open: HashMap<u8, Vec<(u64, u8)>> = HashMap::new();
        let mut notes: Vec<MidiNote> = Vec::new();
        let mut controls: Vec<MidiControlPoint> = Vec::new();
        let mut last_tick = anchor_tick;
        for event in &phrase {
            let tick = tick_of(event);
            last_tick = last_tick.max(tick);
            match event.event {
                LiveMidiEvent::NoteOn { pitch, velocity } => {
                    open.entry(pitch).or_default().push((tick, velocity));
                }
                LiveMidiEvent::NoteOff { pitch } => {
                    if let Some(stack) = open.get_mut(&pitch)
                        && let Some((start, velocity)) = stack.first().copied()
                    {
                        stack.remove(0);
                        notes.push(MidiNote {
                            id: 0,
                            pitch,
                            velocity: velocity.clamp(1, 127),
                            start_tick: start,
                            duration_ticks: tick.saturating_sub(start).max(60),
                        });
                    }
                }
                LiveMidiEvent::ControlChange { cc, value } => {
                    let kind = MidiControlKind::ControlChange(cc);
                    if kind.is_persistable() {
                        controls.push(MidiControlPoint {
                            id: 0,
                            tick,
                            kind,
                            value: kind.clamp_value(i16::from(value)),
                        });
                    }
                }
                LiveMidiEvent::PitchBend(bend) => {
                    controls.push(MidiControlPoint {
                        id: 0,
                        tick,
                        kind: MidiControlKind::PitchBend,
                        value: MidiControlKind::PitchBend.clamp_value(bend),
                    });
                }
                LiveMidiEvent::AllNotesOff => {
                    for (pitch, stack) in open.iter_mut() {
                        for (start, velocity) in stack.drain(..) {
                            notes.push(MidiNote {
                                id: 0,
                                pitch: *pitch,
                                velocity: velocity.clamp(1, 127),
                                start_tick: start,
                                duration_ticks: tick.saturating_sub(start).max(60),
                            });
                        }
                    }
                }
            }
        }
        // Close still-open notes at the phrase end.
        for (pitch, stack) in open {
            for (start, velocity) in stack {
                notes.push(MidiNote {
                    id: 0,
                    pitch,
                    velocity: velocity.clamp(1, 127),
                    start_tick: start,
                    duration_ticks: last_tick.saturating_sub(start).max(60),
                });
            }
        }
        if notes.is_empty() {
            self.set_status("No complete notes in the captured phrase", true, ui_time);
            return;
        }
        let first_tick = notes
            .iter()
            .map(|n| n.start_tick)
            .min()
            .unwrap_or(anchor_tick);
        let end_tick = notes
            .iter()
            .map(|n| n.start_tick.saturating_add(n.duration_ticks))
            .max()
            .unwrap_or(first_tick + 1)
            .max(last_tick + 1);

        let before = self.project.clone();
        let Some(clip_id) = self.project.add_clip(
            track_id,
            "Captured Phrase",
            first_tick,
            (end_tick - first_tick).max(1),
        ) else {
            self.set_status(
                "Could not create a clip for the captured phrase",
                true,
                ui_time,
            );
            return;
        };
        for note in &mut notes {
            note.id = self.project.allocate_id();
            note.start_tick -= first_tick;
        }
        for point in &mut controls {
            point.id = self.project.allocate_id();
            point.tick = point.tick.saturating_sub(first_tick);
        }
        if let Some(clip) = self.project.clip_mut(track_id, clip_id) {
            clip.notes = notes;
            clip.control_events = controls;
            clip.control_events
                .sort_by_key(|p| (p.tick, p.kind.order_key()));
        }
        self.commit_recorded_edit(&before, crate::edit::Sync::NONE);
        self.selected_track_id = Some(track_id);
        self.selected_clip = Some(SelectedClip::Midi(clip_id));
        self.sync_sequence_to_engine();
        self.retro.clear();
        self.set_status("Captured the played phrase as a MIDI clip", false, ui_time);
    }

    pub(super) fn release_all_live_inputs(&mut self) {
        let mut cmds = Vec::new();
        for (_, (track_id, pitch)) in self.qwerty_held.drain() {
            cmds.push(Command::NoteOff { track_id, pitch });
        }
        if let Some((track_id, pitch)) = self.mouse_held_note.take() {
            cmds.push(Command::NoteOff { track_id, pitch });
        }
        if let Some((track_id, pitch)) = self.piano_roll.cancel_active_drag() {
            cmds.push(Command::NoteOff { track_id, pitch });
        }
        for cmd in cmds {
            self.send_command(cmd);
        }
    }

    pub(super) fn panic_all_notes(&mut self) {
        self.qwerty_held.clear();
        self.mouse_held_note = None;
        let _ = self.piano_roll.cancel_active_drag();
        self.send_command(Command::AllNotesOff);
    }
}

/// Recording target: the armed clip-accepting track, else the selected
/// track when it can accept clips. Group/return/frozen selections are
/// refused by name instead of silently capturing into a track that cannot
/// hold the take.
fn recording_target(project: &Project, selected: Option<u64>) -> Result<u64, &'static str> {
    if let Some(track) = project.tracks.iter().find(|t| t.armed && t.accepts_clips()) {
        return Ok(track.id);
    }
    let Some(id) = selected else {
        return Err("Arm an instrument track to record");
    };
    match project.track(id) {
        Some(track) if track.is_frozen() => Err("Unfreeze the track before recording"),
        Some(track) if track.accepts_clips() => Ok(id),
        Some(_) => Err("Group and return tracks can't record: select an instrument track"),
        None => Err("Arm an instrument track to record"),
    }
}

/// Arms or disarms one track, leaving other armed tracks alone.
pub(crate) fn set_track_armed(project: &mut Project, track_id: u64, armed: bool) {
    // Return/frozen/group tracks have no input to record.
    let armed = armed
        && project
            .track(track_id)
            .is_some_and(daw_core::Track::accepts_clips);
    if let Some(track) = project.track_mut(track_id) {
        track.armed = armed;
    }
}

/// Arms only `track_id` (Alt-click on the record button).
pub(crate) fn set_track_armed_exclusive(project: &mut Project, track_id: u64, armed: bool) {
    if armed {
        for track in &mut project.tracks {
            track.armed = false;
        }
    }
    set_track_armed(project, track_id, armed);
}

/// Clears stale arm flags on tracks that can no longer record; multiple armed
/// tracks are allowed (simultaneous multi-track recording).
pub(crate) fn normalize_armed_tracks(project: &mut Project) {
    for track in &mut project.tracks {
        if track.armed && !track.accepts_clips() {
            track.armed = false;
        }
    }
}

fn finalize_take(
    stopped: StoppedTake,
    settings: &FinalizeSettings,
    publish: bool,
) -> Option<FinalizedTake> {
    let StoppedTake {
        track_id,
        audio,
        pass_frames,
        destination,
    } = stopped;
    let (dropped, stream_errors) = settings.input_counters.map_or((0, 0), |(dropped, errors)| {
        (
            dropped.saturating_sub(audio.dropped_at_start),
            errors.saturating_sub(audio.errors_at_start),
        )
    });
    let total_frames_before = audio.captured_frames() as usize;
    let AudioTake {
        mut samples,
        sample_rate,
        journal,
        journal_error,
        ..
    } = audio;
    if total_frames_before == 0 {
        return None;
    }
    // `samples` is now only the not-yet-journaled tail; the journal file
    // holds the captured prefix. Finishing flushes the tail, then
    // publication splices from disk (bounded memory) instead of
    // re-encoding a whole-take RAM buffer.
    let recovery = journal.map(|journal| {
        if publish {
            // Bounded: a stalled storage device parks the take instead of
            // wedging finalization (and every guard waiting on it) forever.
            journal.finish_keep_timeout(&mut samples, std::time::Duration::from_secs(30))
        } else {
            journal.keep_queued()
        }
    });
    let complete = recovery.as_ref().filter(|journal| journal.complete);
    let mut warning = recovery
        .as_ref()
        .and_then(|journal| journal.error.clone())
        .or(journal_error)
        .or_else(|| {
            (recovery.is_some() && complete.is_none())
                .then(|| "Recording journal is incomplete".to_owned())
        });
    let mut offset_ms = settings.offset_ms;
    let mut offset_frames = (f64::from(offset_ms) * f64::from(sample_rate) / 1000.0).round() as i64;
    if offset_frames >= total_frames_before as i64 {
        offset_ms = 0.0;
        offset_frames = 0;
        warning.get_or_insert_with(|| {
            "The record offset exceeded the take length. The original audio was kept.".to_owned()
        });
    }
    let frames =
        (total_frames_before as i64 - offset_frames.max(0) + (-offset_frames).max(0)) as usize;
    let mut take_offsets = Vec::new();
    if settings.loop_span.is_some() {
        let rate = f64::from(sample_rate.max(1));
        take_offsets.push(0.0);
        for frame in pass_frames {
            let frame = (frame as i64 - offset_frames).max(0) as usize;
            let seconds = frame as f64 / rate;
            if frame < frames
                && take_offsets
                    .last()
                    .is_some_and(|previous| seconds > *previous)
            {
                take_offsets.push(seconds);
            }
        }
    }
    let mut media = None;
    if let Some(destination) = destination.filter(|_| publish) {
        let published = match &recovery {
            // Journaled takes publish from disk (move or splice), never
            // from a whole-take RAM buffer. An incomplete journal parks
            // as its durable prefix file below instead of publishing.
            Some(journal) if complete.is_some() => {
                publish_journal_take(&destination, journal, sample_rate, offset_frames)
            }
            Some(_) => Err("Recording journal is incomplete; the take was parked \
                 (see Recovered Takes after restarting)"
                .to_owned()),
            // No journal (tests / no data dir): the pending tail is the
            // whole take, published the original in-memory way.
            None => {
                apply_record_offset(&mut samples, offset_ms, sample_rate);
                publish_take(&destination, None, false, None, sample_rate, &samples)
            }
        };
        match published {
            Ok((published, cleanup_warning)) => {
                media = Some(published);
                warning = warning.or(cleanup_warning);
            }
            Err(err) => {
                warning = Some(match warning {
                    Some(warning) => format!("{err}. {warning}"),
                    None => err,
                })
            }
        }
    }
    // Transaction manifest: durable placement metadata for the published
    // WAV, written before completion reaches the UI and removed only
    // after the referencing project/snapshot is persisted (see
    // `land_finalized_recordings`). Skipped without a journal (tests).
    if let (Some(published), Some(journal)) = (&media, &recovery) {
        let manifest = RecordingManifest {
            published_path: published.path.clone(),
            track_id,
            start_tick: settings.start_tick,
            sample_rate,
            loop_span: settings.loop_span,
            take_offsets: take_offsets.clone(),
            project_path: settings.project_path.clone(),
            parts: journal.parts.clone(),
        };
        if let Err(err) = write_manifest(&journal.path, &manifest) {
            warning.get_or_insert_with(|| {
                format!("Recording saved, but its recovery manifest could not be written: {err}")
            });
        }
    }
    if stream_errors > 0 {
        warning.get_or_insert_with(|| format!("The audio input reported {stream_errors} error(s) during the take. The recording may be incomplete."));
    }
    let source = if media.is_some() {
        ParkedSamples::Memory(Vec::new())
    } else if let Some(journal) = &recovery {
        // Parked as the journal file (durable prefix; on a stalled-disk
        // timeout the unsent tail beyond the writer queue is the part
        // that cannot be recovered Ã¢â‚¬â€ the warning above says so).
        ParkedSamples::File {
            path: journal
                .parts
                .first()
                .cloned()
                .unwrap_or_else(|| journal.path.clone()),
            offset_ms,
        }
    } else {
        ParkedSamples::Memory(samples)
    };
    Some(FinalizedTake {
        take: UnsavedTake {
            track_id,
            start_tick: settings.start_tick,
            source,
            recovery,
            sample_rate,
            dropped,
            take_offsets,
            loop_span: settings.loop_span,
        },
        media,
        warning,
    })
}

/// Publishes a completed journal into the project media folder: adopts
/// the single-part journal by moving it when no offset applies, else
/// stream-splices the parts (skipping/prepending record-offset frames)
/// into a fresh WAV with bounded memory. The decoded buffer is read back
/// from the published file ( finalization-time spike; streamed playback
/// in a later phase removes it).
fn publish_journal_take(
    destination: &RecordingDestination,
    journal: &FinishedJournal,
    sample_rate: u32,
    offset_frames: i64,
) -> Result<(PublishedTake, Option<String>), String> {
    let make_media = |path: PathBuf| -> Result<PublishedTake, String> {
        let samples = read_parked_take(&path)?;
        Ok(PublishedTake {
            frames: samples.len() / 2,
            decoded: daw_engine::recording_to_decoded(sample_rate, &samples),
            path,
        })
    };
    if offset_frames == 0
        && journal.parts.len() == 1
        && let Ok(published) = daw_core::file_io::move_file_unique(
            &journal.parts[0],
            &destination.dir,
            &destination.name,
        )
    {
        let warning = published.source_cleanup_error.map(|err| {
            format!(
                "Recording saved. Its recovery copy at {} could not be removed: {err}",
                journal.parts[0].display()
            )
        });
        return Ok((make_media(published.path)?, warning));
    }
    // Move failed (e.g. cross-device): fall through to the splice.
    let skip = offset_frames.max(0) as usize;
    let prepend = (-offset_frames).max(0) as usize;
    let (path, _) = splice_journal_parts(&journal.parts, destination, sample_rate, skip, prepend)?;
    Ok((make_media(path)?, None))
}

/// Stream-copies journal parts into one staged WAV (bounded buffers),
/// dropping `skip_frames` from the front and/or prepending silence.
fn splice_journal_parts(
    parts: &[PathBuf],
    destination: &RecordingDestination,
    sample_rate: u32,
    skip_frames: usize,
    prepend_frames: usize,
) -> Result<(PathBuf, usize), String> {
    std::fs::create_dir_all(&destination.dir)
        .map_err(|err| format!("Could not create {}: {err}", destination.dir.display()))?;
    for _attempt in 0..16 {
        let path = daw_core::file_io::unique_destination(&destination.dir, &destination.name);
        let mut staged = daw_core::file_io::AtomicFile::create(&path)
            .map_err(|err| format!("Could not save the recording to {}: {err}", path.display()))?;
        let written = {
            let out_file = staged
                .file_mut()
                .try_clone()
                .map_err(|err| err.to_string())?;
            let spec = hound::WavSpec {
                channels: 2,
                sample_rate: sample_rate.max(1),
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            };
            let mut writer = hound::WavWriter::new(std::io::BufWriter::new(out_file), spec)
                .map_err(|err| err.to_string())?;
            let mut frames = 0_usize;
            let mut silence_left = prepend_frames;
            while silence_left > 0 {
                let n = silence_left.min(8192);
                for _ in 0..n * 2 {
                    writer
                        .write_sample(0.0_f32)
                        .map_err(|err| err.to_string())?;
                }
                frames += n;
                silence_left -= n;
            }
            let mut to_skip = skip_frames;
            for part in parts {
                let mut reader = hound::WavReader::open(part).map_err(|err| err.to_string())?;
                let part_spec = reader.spec();
                if part_spec.channels != 2
                    || part_spec.sample_format != hound::SampleFormat::Float
                    || part_spec.bits_per_sample != 32
                {
                    return Err(format!(
                        "journal part {} has an unexpected WAV layout",
                        part.display()
                    ));
                }
                let mut samples = reader.samples::<f32>();
                loop {
                    let want = if to_skip > 0 {
                        (to_skip * 2).min(16384)
                    } else {
                        16384
                    };
                    let chunk: Vec<f32> = samples
                        .by_ref()
                        .take(want)
                        .collect::<Result<Vec<f32>, _>>()
                        .map_err(|err| err.to_string())?;
                    if chunk.is_empty() {
                        break;
                    }
                    if to_skip > 0 {
                        to_skip = to_skip.saturating_sub(chunk.len() / 2);
                    } else {
                        for sample in &chunk {
                            writer
                                .write_sample(*sample)
                                .map_err(|err| err.to_string())?;
                        }
                        frames += chunk.len() / 2;
                    }
                    if chunk.len() < want {
                        break;
                    }
                }
            }
            writer.finalize().map_err(|err| err.to_string())?;
            frames
        };
        match staged.commit(false) {
            Ok(()) => return Ok((path, written)),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(format!(
                    "Could not save the recording to {}: {err}",
                    path.display()
                ));
            }
        }
    }
    Err(format!(
        "Could not reserve a recording filename in {}",
        destination.dir.display()
    ))
}

fn publish_take(
    destination: &RecordingDestination,
    forced_path: Option<&Path>,
    forced_overwrite: bool,
    journal: Option<&Path>,
    sample_rate: u32,
    samples: &[f32],
) -> Result<(PublishedTake, Option<String>), String> {
    let make_media = |path| PublishedTake {
        path,
        decoded: daw_engine::recording_to_decoded(sample_rate, samples),
        frames: samples.len() / 2,
    };
    if let Some(journal) = journal
        && forced_path.is_none()
        && let Ok(published) =
            daw_core::file_io::move_file_unique(journal, &destination.dir, &destination.name)
    {
        let warning = published.source_cleanup_error.map(|err| {
            format!(
                "Recording saved. Its recovery copy at {} could not be removed: {err}",
                journal.display()
            )
        });
        return Ok((make_media(published.path), warning));
    }
    for _ in 0..16 {
        let path = forced_path.map_or_else(
            || daw_core::file_io::unique_destination(&destination.dir, &destination.name),
            Path::to_owned,
        );
        match daw_engine::write_recording_wav_with_overwrite(
            &path,
            sample_rate,
            samples,
            forced_overwrite,
        ) {
            Ok(()) => return Ok((make_media(path), None)),
            Err(hound::Error::IoError(ref err))
                if forced_path.is_none() && err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => {
                return Err(format!(
                    "Could not save the recording to {}: {err}",
                    path.display()
                ));
            }
        }
    }
    Err(format!(
        "Could not reserve a recording filename in {}",
        destination.dir.display()
    ))
}

/// Reads a take parked as a 32-bit float stereo WAV back into interleaved
/// samples. Parked journals are written by [`TakeJournal`] with exactly that
/// layout; anything else is reported instead of guessed at. Multi-part
/// journals are concatenated in part order.
fn read_parked_take(path: &std::path::Path) -> Result<Vec<f32>, String> {
    let mut all = Vec::new();
    for part in journal_parts_for(path) {
        let mut reader = hound::WavReader::open(&part).map_err(|err| err.to_string())?;
        let spec = reader.spec();
        if spec.channels != 2
            || spec.sample_format != hound::SampleFormat::Float
            || spec.bits_per_sample != 32
        {
            return Err(format!(
                "expected stereo 32-bit float WAV, found {} channel(s), {} bits {:?}",
                spec.channels, spec.bits_per_sample, spec.sample_format
            ));
        }
        all.extend(
            reader
                .samples::<f32>()
                .collect::<Result<Vec<f32>, _>>()
                .map_err(|err| err.to_string())?,
        );
    }
    Ok(all)
}

/// Cancels interface latency in an interleaved stereo take: a positive offset drops the
/// late start, a negative one pads silence in front.
fn apply_record_offset(samples: &mut Vec<f32>, offset_ms: f32, sample_rate: u32) {
    let offset = (f64::from(offset_ms) * f64::from(sample_rate) / 1000.0).round() as i64;
    if offset > 0 {
        samples.drain(..(offset as usize * 2).min(samples.len()));
    } else if offset < 0 {
        samples.splice(
            0..0,
            std::iter::repeat_n(0.0, offset.unsigned_abs() as usize * 2),
        );
    }
}

/// Frames per peak in the live recording waveform.
pub(crate) const RECORDING_PEAK_FRAMES: usize = 512;

/// Where new takes are written: beside the saved project, else in the data directory.
pub(super) fn recordings_dir(project_path: Option<&std::path::Path>) -> std::path::PathBuf {
    if let Some(path) = project_path
        && let Some(parent) = path.parent()
    {
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Project");
        return parent.join(format!("{stem} Recordings"));
    }
    app_settings::data_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("Recordings")
}

/// Reserves a unique path for generated audio. Dropping it discards an unused render.
pub(super) fn reserve_render_path(
    project_path: Option<&std::path::Path>,
    name: &str,
    kind: &str,
) -> std::io::Result<tempfile::TempPath> {
    let dir = std::path::absolute(recordings_dir(project_path))?;
    std::fs::create_dir_all(&dir)?;
    let safe: String = name
        .chars()
        .take(40)
        .map(|c| {
            if c.is_alphanumeric() || c == ' ' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    Ok(tempfile::Builder::new()
        .prefix(&format!("{} {kind} ", safe.trim()))
        .suffix(".wav")
        .tempfile_in(dir)?
        .into_temp_path())
}

/// Maps a [`monotonic_ns`] timestamp to the song tick heard at that moment, or `None`
/// when the transport isn't playing.
fn heard_tick(t: &TelemetrySnapshot, at_ns: u64, tempo: &TempoMap) -> Option<u64> {
    if !t.playing || t.published_at_ns == 0 {
        return None;
    }
    let rate = f64::from(t.sample_rate.max(1));
    let elapsed_secs = (at_ns as f64 - t.published_at_ns as f64) / 1e9;
    // The block being rendered and the plug-in delay compensation both sit between the
    // playhead and what reaches the speakers.
    let heard = t.playhead_sample as f64 + elapsed_secs * rate
        - f64::from(t.block_frames)
        - f64::from(t.output_latency_frames);
    Some(tempo.sample_to_tick(heard.max(0.0) as u64, t.sample_rate))
}

#[cfg(test)]
mod tests {
    use super::*;
    use daw_core::SharedTelemetry;

    fn wait_for_recording(app: &mut DawApp) {
        let job = app
            .recording
            .finalization
            .take()
            .expect("async recording job");
        let results = job
            .finished
            .recv_timeout(Duration::from_secs(15))
            .expect("recording job finished");
        app.complete_recording_finalization(job.generation, Some(results), 0.0);
    }

    #[test]
    fn retro_phrase_extracts_latest_continuous_phrase() {
        use daw_core::LiveMidiEvent;
        let mut retro = RetrospectiveMidiBuffer::default();
        // An old phrase, a >4 s gap, then the recent phrase (stopped clock).
        retro.push(
            LiveMidiEvent::NoteOn {
                pitch: 50,
                velocity: 90,
            },
            0,
            None,
        );
        retro.push(LiveMidiEvent::NoteOff { pitch: 50 }, 200_000_000, None);
        retro.push(
            LiveMidiEvent::NoteOn {
                pitch: 60,
                velocity: 100,
            },
            10_000_000_000,
            None,
        );
        retro.push(LiveMidiEvent::NoteOff { pitch: 60 }, 10_300_000_000, None);
        assert!(retro.has_notes());
        let phrase = retro.phrase(1_920);
        assert_eq!(phrase.len(), 2, "only the latest phrase survives the gap");
        assert!(matches!(
            phrase[0].event,
            LiveMidiEvent::NoteOn { pitch: 60, .. }
        ));

        // While playing, only the last 8 bars are kept.
        let mut playing = RetrospectiveMidiBuffer::default();
        playing.push(
            LiveMidiEvent::NoteOn {
                pitch: 60,
                velocity: 100,
            },
            0,
            Some(0),
        );
        playing.push(
            LiveMidiEvent::NoteOn {
                pitch: 62,
                velocity: 100,
            },
            500_000_000,
            Some(20_000),
        );
        let phrase = playing.phrase(1_920);
        assert_eq!(phrase.len(), 1, "events older than 8 bars are dropped");
        assert!(matches!(
            phrase[0].event,
            LiveMidiEvent::NoteOn { pitch: 62, .. }
        ));
    }

    #[test]
    fn record_offset_trims_or_pads_whole_stereo_frames() {
        let take: Vec<f32> = (0..20).map(|i| i as f32).collect();
        let mut late = take.clone();
        apply_record_offset(&mut late, 3.0, 1000);
        assert_eq!(late[..2], [6.0, 7.0], "3 ms at 1 kHz drops 3 frames");
        let mut early = take.clone();
        apply_record_offset(&mut early, -2.0, 1000);
        assert_eq!(early.len(), 24);
        assert_eq!(early[..5], [0.0, 0.0, 0.0, 0.0, 0.0]);
        let mut short = take;
        apply_record_offset(&mut short, 500.0, 1000);
        assert!(short.is_empty());
        assert_eq!(
            recordings_dir(Some(std::path::Path::new("/music/Song.overdaw"))),
            std::path::PathBuf::from("/music/Song Recordings")
        );
    }

    #[test]
    fn failed_take_is_parked_and_retry_commits_it() {
        let mut app = DawApp::new();
        let track_id = app.project.tracks[0].id;
        let dir = std::env::temp_dir().join(format!("overdaw-parked-take-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Block the recordings directory: its parent is a regular file, so the
        // take write fails and the finished take must be parked, not dropped.
        let blocker = dir.join("blocker");
        std::fs::write(&blocker, b"x").unwrap();
        app.current_project_path = Some(blocker.join("Song.overdaw.json"));
        app.recording.session = Some(RecordSession {
            track_id,
            phase: RecordPhase::Recording {
                start_tick: 0,
                active_notes: HashMap::new(),
                notes: Vec::new(),
                control_events: Vec::new(),
                loop_len_ticks: 0,
                wrap_count: 0,
                last_raw_tick: 0,
                prev_playhead_tick: 0,
                audio_pass_frames: Vec::new(),
            },
            audio: Some(AudioTake {
                journal: None,
                journal_error: None,
                samples: vec![0.25; 48_000 * 2],
                started: true,
                sample_rate: 48_000,
                dropped_at_start: 0,
                dropped_seen: 0,
                errors_at_start: 0,
                pass_frames: Vec::new(),
                ..Default::default()
            }),
        });

        assert!(!app.finish_recording(0.0, true), "stop queues finalization");
        assert!(app.recording.is_finalizing());
        app.start_recording(0.0);
        assert!(
            app.recording.session.is_none(),
            "start is held until finalization"
        );
        wait_for_recording(&mut app);
        assert!(app.recording.session.is_none(), "transport is unlocked");
        assert!(
            !app.recording.unsaved_takes.is_empty(),
            "the take is parked"
        );
        assert!(app.project.track(track_id).unwrap().audio_clips.is_empty());

        // Point the project at a writable folder and retry: the same parked
        // samples land as a clip, with one undo step.
        app.current_project_path = Some(dir.join("Song.overdaw.json"));
        let undo_before = app.history.undo_len();
        assert!(app.retry_unsaved_take(0.0));
        assert!(app.recording.unsaved_takes.is_empty());
        assert_eq!(app.project.track(track_id).unwrap().audio_clips.len(), 1);
        assert_eq!(app.history.undo_len(), undo_before + 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn project_switch_during_finalization_parks_the_finished_take() {
        let mut app = DawApp::new();
        let track_id = app.project.tracks[0].id;
        let dir = tempfile::tempdir().unwrap();
        app.current_project_path = Some(dir.path().join("Old.overdaw.json"));
        app.recording.session = Some(RecordSession {
            track_id,
            phase: RecordPhase::Recording {
                start_tick: 0,
                active_notes: HashMap::new(),
                notes: Vec::new(),
                control_events: Vec::new(),
                loop_len_ticks: 0,
                wrap_count: 0,
                last_raw_tick: 0,
                prev_playhead_tick: 0,
                audio_pass_frames: Vec::new(),
            },
            audio: Some(AudioTake {
                journal: None,
                journal_error: None,
                samples: vec![0.25; 48_000 * 2],
                started: true,
                sample_rate: 48_000,
                dropped_at_start: 0,
                dropped_seen: 0,
                errors_at_start: 0,
                pass_frames: Vec::new(),
                ..Default::default()
            }),
        });

        assert!(!app.finish_recording(0.0, true));
        // Simulate loading another project while the worker is publishing.
        app.project_generation = app.project_generation.wrapping_add(1);
        wait_for_recording(&mut app);

        assert!(app.project.track(track_id).unwrap().audio_clips.is_empty());
        assert_eq!(app.recording.unsaved_takes.len(), 1);
        let parked = &app.recording.unsaved_takes[0];
        let ParkedSamples::File { path, .. } = &parked.source else {
            panic!("published media must be parked as a file");
        };
        let path = path.clone();
        assert!(path.exists(), "the finished take stays recoverable");
        assert!(!read_parked_take(&path).unwrap().is_empty());
        app.discard_unsaved_takes();
        assert!(!path.exists());
    }

    #[test]
    fn tempo_stays_locked_until_async_finalization_completes() {
        let mut app = DawApp::new();
        let track_id = app.project.tracks[0].id;
        let dir = tempfile::tempdir().unwrap();
        app.current_project_path = Some(dir.path().join("Song.overdaw.json"));
        app.recording.timing_lock = Some(TimingLock::of(&app.project));
        let locked_bpm = app.project.transport.bpm;
        app.recording.session = Some(RecordSession {
            track_id,
            phase: RecordPhase::Recording {
                start_tick: 0,
                active_notes: HashMap::new(),
                notes: Vec::new(),
                control_events: Vec::new(),
                loop_len_ticks: 0,
                wrap_count: 0,
                last_raw_tick: 0,
                prev_playhead_tick: 0,
                audio_pass_frames: Vec::new(),
            },
            audio: Some(AudioTake {
                journal: None,
                journal_error: None,
                samples: vec![0.1; 4_800 * 2],
                started: true,
                sample_rate: 48_000,
                dropped_at_start: 0,
                dropped_seen: 0,
                errors_at_start: 0,
                pass_frames: Vec::new(),
                ..Default::default()
            }),
        });

        assert!(!app.finish_recording(0.0, true));
        assert!(app.recording.is_finalizing());
        app.project.transport.bpm = locked_bpm * 2.0;
        app.enforce_timing_lock(0.0);
        assert_eq!(
            app.project.transport.bpm, locked_bpm,
            "the finalizing take still defines the timeline"
        );

        wait_for_recording(&mut app);
        assert!(app.recording.timing_lock.is_none());
        app.project.transport.bpm = locked_bpm / 2.0;
        app.enforce_timing_lock(1.0);
        assert_eq!(
            app.project.transport.bpm,
            locked_bpm / 2.0,
            "the lock is released after finalization"
        );
    }

    #[test]
    fn multi_track_failed_takes_are_all_parked_and_recoverable() {
        let mut app = DawApp::new();
        let track_id = app.project.tracks[0].id;
        let extra_id = app.project.add_track("Extra").unwrap();
        let dir =
            std::env::temp_dir().join(format!("overdaw-multi-parked-take-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Blocked recordings dir (parent is a regular file): every take
        // write fails, as in failed_take_is_parked_and_retry_commits_it.
        let blocker = dir.join("blocker");
        std::fs::write(&blocker, b"x").unwrap();
        app.current_project_path = Some(blocker.join("Song.overdaw.json"));
        let take = |v: f32| AudioTake {
            journal: None,
            journal_error: None,
            samples: vec![v; 48_000 * 2],
            started: true,
            sample_rate: 48_000,
            dropped_at_start: 0,
            dropped_seen: 0,
            errors_at_start: 0,
            pass_frames: Vec::new(),
            ..Default::default()
        };
        app.recording.session = Some(RecordSession {
            track_id,
            phase: RecordPhase::Recording {
                start_tick: 0,
                active_notes: HashMap::new(),
                notes: Vec::new(),
                control_events: Vec::new(),
                loop_len_ticks: 0,
                wrap_count: 0,
                last_raw_tick: 0,
                prev_playhead_tick: 0,
                audio_pass_frames: Vec::new(),
            },
            audio: Some(take(0.25)),
        });
        app.recording.extra_audio = vec![(extra_id, take(0.5))];

        assert!(!app.finish_recording(0.0, true), "stop queues both tracks");
        wait_for_recording(&mut app);
        assert_eq!(
            app.recording.unsaved_takes.len(),
            2,
            "primary and extra failed takes are both parked, not dropped"
        );
        assert_eq!(app.recording.unsaved_takes[0].track_id, track_id);
        assert_eq!(app.recording.unsaved_takes[1].track_id, extra_id);

        // Retry into a writable folder: both parked takes land as clips.
        app.current_project_path = Some(dir.join("Song.overdaw.json"));
        assert!(app.retry_unsaved_take(0.0), "both parked takes recover");
        assert!(app.recording.unsaved_takes.is_empty());
        assert_eq!(app.project.track(track_id).unwrap().audio_clips.len(), 1);
        assert_eq!(app.project.track(extra_id).unwrap().audio_clips.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn commit_adopts_the_finished_journal_by_moving_it() {
        let mut app = DawApp::new();
        let dir = tempfile::tempdir().unwrap();
        app.current_project_path = Some(dir.path().join("Song.overdaw.json"));
        let track_id = app.project.tracks[0].id;
        let samples: Vec<f32> = (0..48_000 * 2)
            .map(|i| (i as f32 * 0.001).sin() * 0.25)
            .collect();
        let journal = dir.path().join("journal.wav");
        daw_engine::write_recording_wav(&journal, 48_000, &samples).unwrap();

        let result = app.commit_audio_take(
            track_id,
            0,
            &samples,
            48_000,
            0,
            None,
            false,
            &[],
            None,
            Some(&journal),
            0.0,
        );
        assert!(result.is_ok());
        assert!(!journal.exists(), "the journal was moved, not copied");
        let clip = &app.project.track(track_id).unwrap().audio_clips[0];
        let adopted = std::path::Path::new(&clip.file_path);
        assert!(adopted.exists());
        assert_ne!(
            adopted,
            journal.as_path(),
            "the take now lives in project recordings"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn commit_falls_back_to_encoding_when_the_journal_is_missing() {
        let mut app = DawApp::new();
        let dir = tempfile::tempdir().unwrap();
        app.current_project_path = Some(dir.path().join("Song.overdaw.json"));
        let track_id = app.project.tracks[0].id;
        let samples = vec![0.25_f32; 4_800 * 2];
        let missing = dir.path().join("vanished-journal.wav");
        let result = app.commit_audio_take(
            track_id,
            0,
            &samples,
            48_000,
            0,
            None,
            false,
            &[],
            None,
            Some(&missing),
            0.0,
        );
        assert!(result.is_ok());
        let clip = &app.project.track(track_id).unwrap().audio_clips[0];
        assert!(
            std::path::Path::new(&clip.file_path).exists(),
            "the fallback wrote a real file"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn parked_take_on_disk_pins_no_ram_and_lands_on_retry() {
        let mut app = DawApp::new();
        let dir = tempfile::tempdir().unwrap();
        app.current_project_path = Some(dir.path().join("Song.overdaw.json"));
        let track_id = app.project.tracks[0].id;
        let samples = vec![0.2_f32; 9_600 * 2];
        let path = dir.path().join("parked.wav");
        daw_engine::write_recording_wav(&path, 48_000, &samples).unwrap();
        let take = UnsavedTake {
            track_id,
            start_tick: 0,
            source: ParkedSamples::File {
                path: path.clone(),
                offset_ms: 0.0,
            },
            recovery: None,
            sample_rate: 48_000,
            dropped: 0,
            take_offsets: Vec::new(),
            loop_span: None,
        };
        assert_eq!(take.source.resident_bytes(), 0);
        assert!(app.try_commit_parked_take(take, None, false, 0.0).is_ok());
        assert!(!path.exists(), "retry adopted the file");
        let clips = &app.project.track(track_id).unwrap().audio_clips;
        assert_eq!(clips.len(), 1);
        let cached = app
            .audio_cache
            .get_cached(std::path::Path::new(&clips[0].file_path))
            .expect("the adopted take is playable");
        assert_eq!(cached.left_slice().len(), 9_600);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn parked_file_applies_the_record_offset_when_read_back() {
        let mut app = DawApp::new();
        let dir = tempfile::tempdir().unwrap();
        app.current_project_path = Some(dir.path().join("Song.overdaw.json"));
        let track_id = app.project.tracks[0].id;
        // 0.5 s at 48 kHz; a 10 ms record offset drops 480 frames.
        let samples: Vec<f32> = (0..24_000 * 2).map(|i| i as f32).collect();
        let path = dir.path().join("parked-offset.wav");
        daw_engine::write_recording_wav(&path, 48_000, &samples).unwrap();
        let take = UnsavedTake {
            track_id,
            start_tick: 0,
            source: ParkedSamples::File {
                path,
                offset_ms: 10.0,
            },
            recovery: None,
            sample_rate: 48_000,
            dropped: 0,
            take_offsets: Vec::new(),
            loop_span: None,
        };
        assert!(app.try_commit_parked_take(take, None, false, 0.0).is_ok());
        let clip = &app.project.track(track_id).unwrap().audio_clips[0];
        let cached = app
            .audio_cache
            .get_cached(std::path::Path::new(&clip.file_path))
            .expect("the adopted take is playable");
        assert_eq!(cached.left_slice().len(), 24_000 - 480);
        assert_eq!(
            cached.left_slice()[0],
            960.0,
            "the first 480 stereo frames are gone"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn failed_commit_parks_the_journal_file_not_the_take_buffer() {
        let mut app = DawApp::new();
        let dir = tempfile::tempdir().unwrap();
        let samples = vec![0.3_f32; 4_800 * 2];
        let journal = TakeJournal::start(dir.path(), "Take", 48_000).unwrap();
        let mut take = AudioTake {
            samples: samples.clone(),
            started: true,
            sample_rate: 48_000,
            dropped_at_start: 0,
            dropped_seen: 0,
            errors_at_start: 0,
            pass_frames: Vec::new(),
            journal: Some(journal),
            journal_error: None,
            ..Default::default()
        };
        // Simulate capture: the pending tail drains into the journal.
        take.sync_journal();
        // A track id that no longer exists makes placement fail before any
        // new WAV is written.
        app.start_recording_finalization(
            vec![StoppedTake {
                track_id: 999_999,
                audio: take,
                pass_frames: Vec::new(),
                destination: None,
            }],
            FinalizeSettings {
                start_tick: 0,
                offset_ms: 0.0,
                loop_span: None,
                input_counters: None,
                project_path: None,
            },
            0.0,
        );
        wait_for_recording(&mut app);
        assert_eq!(app.recording.unsaved_takes.len(), 1);
        let parked = &app.recording.unsaved_takes[0];
        assert_eq!(
            parked.source.resident_bytes(),
            0,
            "the take waits on disk, not in RAM"
        );
        let ParkedSamples::File { path, .. } = &parked.source else {
            panic!("a finished journal is parked as its file");
        };
        assert!(path.exists());
        assert_eq!(read_parked_take(path).unwrap(), samples);
        let path = path.clone();
        app.discard_unsaved_takes();
        assert!(!path.exists(), "explicit discard removes the parked file");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn journaled_take_with_offset_publishes_via_splice() {
        // Streaming finalize: the journal holds the capture, a positive
        // record offset forces the splice path (not move-adoption), and
        // the landed clip starts after the dropped frames.
        let mut app = DawApp::new();
        let dir = tempfile::tempdir().unwrap();
        app.current_project_path = Some(dir.path().join("Song.overdaw.json"));
        let track_id = app.project.tracks[0].id;
        let samples: Vec<f32> = (0..24_000 * 2).map(|i| i as f32).collect();
        let journal = TakeJournal::start(dir.path(), "Take", 48_000).unwrap();
        let mut take = AudioTake {
            samples: samples.clone(),
            started: true,
            sample_rate: 48_000,
            dropped_at_start: 0,
            dropped_seen: 0,
            errors_at_start: 0,
            pass_frames: Vec::new(),
            journal: Some(journal),
            journal_error: None,
            ..Default::default()
        };
        take.sync_journal(); // pending tail drains into the journal
        let destination = app.recording_destination(track_id).unwrap();
        app.start_recording_finalization(
            vec![StoppedTake {
                track_id,
                audio: take,
                pass_frames: Vec::new(),
                destination: Some(destination),
            }],
            FinalizeSettings {
                start_tick: 0,
                offset_ms: 10.0,
                loop_span: None,
                input_counters: None,
                project_path: app.current_project_path.clone(),
            },
            0.0,
        );
        wait_for_recording(&mut app);
        assert!(
            app.recording.unsaved_takes.is_empty(),
            "take landed, not parked: {:?}; statuses: {:?}",
            app.recording
                .unsaved_takes
                .iter()
                .map(|t| t.track_id)
                .collect::<Vec<_>>(),
            app.status_messages_for_test()
        );
        let clip = &app.project.track(track_id).unwrap().audio_clips[0];
        let cached = app
            .audio_cache
            .get_cached(std::path::Path::new(&clip.file_path))
            .expect("the spliced take is playable");
        assert_eq!(cached.left_slice().len(), 24_000 - 480);
        assert_eq!(
            cached.left_slice()[0],
            960.0,
            "10 ms offset spliced off the front"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn commit_take_to_missing_track_writes_no_orphan_wav() {
        // The recording guards only check the primary session track, so
        // an extra_audio track can be deleted/frozen mid-take. The commit
        // must then fail before writing any WAV (the caller parks the
        // samples in memory for Retry), never orphaning files that each
        // retry would rewrite.
        let mut app = DawApp::new();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("take.wav");
        let result = app.commit_audio_take(
            999_999,
            0,
            &[0.25; 200],
            48_000,
            0,
            Some(&path),
            false,
            &[],
            None,
            None,
            0.0,
        );
        assert!(result.is_err(), "missing target track rejects the commit");
        assert!(
            !path.exists(),
            "no WAV may be written when the take cannot be placed"
        );
    }

    #[test]
    fn punch_out_stop_lands_take_as_one_undoable_edit() {
        let mut app = DawApp::new();
        let track_id = app.project.tracks[0].id;
        let dir = std::env::temp_dir().join(format!("overdaw-punch-out-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        app.current_project_path = Some(dir.join("Song.overdaw.json"));
        // No live input device in tests: pre-seed the open-failure cache so
        // poll_recording's update_live_input does not try to open one.
        app.recording.input_failure = Some((
            app.recording.input_device.clone(),
            app.selected_host_id,
            None,
        ));
        app.recording.session = Some(RecordSession {
            track_id,
            phase: RecordPhase::Recording {
                start_tick: 0,
                active_notes: HashMap::new(),
                notes: Vec::new(),
                control_events: Vec::new(),
                loop_len_ticks: 0,
                wrap_count: 0,
                last_raw_tick: 0,
                prev_playhead_tick: 0,
                audio_pass_frames: Vec::new(),
            },
            audio: Some(AudioTake {
                journal: None,
                journal_error: None,
                samples: vec![0.25; 48_000 * 2],
                started: true,
                sample_rate: 48_000,
                dropped_at_start: 0,
                dropped_seen: 0,
                errors_at_start: 0,
                pass_frames: Vec::new(),
                ..Default::default()
            }),
        });
        app.recording.punch_out_tick = Some(960);
        app.transport.playhead_tick = 960;
        let undo_before = app.history.undo_len();

        let ctx = egui::Context::default();
        app.poll_recording(&ctx, 0.0);
        wait_for_recording(&mut app);

        assert!(
            app.recording.session.is_none(),
            "punch-out stopped the take"
        );
        assert_eq!(
            app.project.track(track_id).unwrap().audio_clips.len(),
            1,
            "take landed"
        );
        assert_eq!(
            app.history.undo_len(),
            undo_before + 1,
            "auto-stopped take is its own undo step"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn midi_overdub_merges_into_existing_clip_as_one_undo_step() {
        let mut app = DawApp::new();
        let track_id = app.project.tracks[0].id;
        let existing = app.project.add_clip(track_id, "Verse", 0, 3_840).unwrap();
        app.project
            .add_note(track_id, existing, 60, 100, 0, 480)
            .unwrap();
        app.recording.midi_overdub = true;
        app.recording.session = Some(RecordSession {
            track_id,
            phase: RecordPhase::Recording {
                start_tick: 0,
                active_notes: HashMap::new(),
                notes: vec![MidiNote {
                    id: 0,
                    pitch: 38,
                    velocity: 100,
                    start_tick: 960,
                    duration_ticks: 240,
                }],
                control_events: vec![MidiControlPoint {
                    id: 0,
                    tick: 480,
                    kind: MidiControlKind::ControlChange(64),
                    value: 127,
                }],
                loop_len_ticks: 0,
                wrap_count: 0,
                last_raw_tick: 0,
                prev_playhead_tick: 0,
                audio_pass_frames: Vec::new(),
            },
            audio: None,
        });
        app.transport.playhead_tick = 4_800;

        let before = app.project.clone();
        let undo_before = app.history.undo_len();
        assert!(app.finish_recording(0.0, true));
        app.history.record_snapshot(&before);

        assert_eq!(app.history.undo_len(), undo_before + 1, "one undo step");
        let clips = &app.project.track(track_id).unwrap().clips;
        assert_eq!(clips.len(), 1, "no duplicate overlapping clip");
        let clip = &clips[0];
        assert_eq!(clip.id, existing);
        assert_eq!(clip.length_ticks, 7_680, "clip extends past the take end");
        let starts: Vec<_> = clip.notes.iter().map(|n| (n.start_tick, n.pitch)).collect();
        assert_eq!(starts, vec![(0, 60), (960, 38)], "existing note survives");
        assert_eq!(clip.control_events.len(), 1);
        assert_eq!(clip.control_events[0].tick, 480);
        assert_eq!(
            app.selected_clip,
            Some(SelectedClip::Midi(existing)),
            "merged clip stays selected"
        );
    }

    #[test]
    fn loop_recording_captures_one_take_per_pass() {
        let mut app = DawApp::new();
        let track_id = app.project.tracks[0].id;
        let sig = app.project.transport.time_signature;
        app.project.transport.loop_region = daw_core::LoopRegion::bars(0, 1, sig, true);
        app.recording.session = Some(RecordSession {
            track_id,
            phase: RecordPhase::Recording {
                start_tick: 0,
                active_notes: HashMap::new(),
                notes: Vec::new(),
                control_events: Vec::new(),
                loop_len_ticks: 3_840,
                wrap_count: 0,
                last_raw_tick: 0,
                prev_playhead_tick: 0,
                audio_pass_frames: Vec::new(),
            },
            audio: None,
        });
        // Pass 1 at pitch 60, then the playhead wraps back to the loop start.
        app.transport.playhead_tick = 0;
        app.record_note_on(60, 100, 0);
        app.transport.playhead_tick = 480;
        app.record_note_off(60, 0);
        app.transport.playhead_tick = 0;
        app.poll_loop_wraps();
        app.record_note_on(62, 100, 0);
        app.transport.playhead_tick = 480;
        app.record_note_off(62, 0);
        app.transport.playhead_tick = 960;

        let before = app.project.clone();
        let undo_before = app.history.undo_len();
        assert!(app.finish_recording(0.0, true));
        app.history.record_snapshot(&before);
        assert_eq!(app.history.undo_len(), undo_before + 1, "one undo step");

        let recorded = app
            .project
            .track(track_id)
            .unwrap()
            .clips
            .iter()
            .find(|clip| clip.takes.len() == 2)
            .expect("loop recording produced a two-take clip");
        assert_eq!(recorded.start_tick, 0);
        assert_eq!(recorded.length_ticks, 3_840);
        assert_eq!(recorded.takes[0].notes.len(), 1);
        assert_eq!(
            (
                recorded.takes[0].notes[0].start_tick,
                recorded.takes[0].notes[0].pitch
            ),
            (0, 60)
        );
        assert_eq!(recorded.takes[1].notes.len(), 1);
        assert_eq!(
            (
                recorded.takes[1].notes[0].start_tick,
                recorded.takes[1].notes[0].pitch
            ),
            (0, 62)
        );
        assert_eq!(recorded.active_take, 1, "latest completed pass is active");
        // The clip mirrors the active take.
        assert_eq!(recorded.notes.len(), 1);
        assert_eq!(recorded.notes[0].pitch, 62);
    }

    #[test]
    fn escape_cancels_count_in_unless_a_dialog_owns_escape() {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let escape = |app: &mut DawApp, ctx: &egui::Context| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(800.0, 480.0),
                    )),
                    events: vec![egui::Event::Key {
                        key: egui::Key::Escape,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: egui::Modifiers::NONE,
                    }],
                    ..Default::default()
                },
                |ui| app.handle_keyboard_input(ui.ctx(), 0.0),
            );
            output.textures_delta.clear();
        };
        let mut app = DawApp::new();
        let track_id = app.project.tracks[0].id;
        let count_in = || RecordSession {
            track_id,
            phase: RecordPhase::CountIn {
                started_at: 0.0,
                total_beats: 4,
                start_tick: 0,
                seen_stopped: false,
            },
            audio: None,
        };

        app.recording.session = Some(count_in());
        escape(&mut app, &ctx);
        assert!(
            app.recording.session.is_none(),
            "Escape cancelled the count-in"
        );

        // With the shortcuts window open, Escape belongs to the dialog: the
        // count-in is left alone (the window closes on the same keypress).
        app.recording.session = Some(count_in());
        app.show_shortcuts = true;
        escape(&mut app, &ctx);
        assert!(
            app.recording.session.is_some(),
            "dialog-owned Escape leaves the count-in alone"
        );
    }

    #[test]
    fn midi_timestamps_map_to_the_heard_tick_between_frames() {
        let telemetry = SharedTelemetry::new(48_000, 120.0, false);
        let mut t = telemetry.read_and_reset_peaks();
        t.playing = true;
        t.bpm = 120.0;
        t.sample_rate = 48_000;
        t.playhead_sample = 96_000; // bar 2 at 120 BPM (one beat = 24_000 frames)
        t.published_at_ns = 1_000_000_000;
        t.block_frames = 480;
        // 0.25 s after publishing = +12_000 frames; minus the 480-frame block being rendered.
        let tempo = TempoMap::constant(t.bpm);
        let tick = heard_tick(&t, 1_250_000_000, &tempo).unwrap();
        let expected = daw_core::sample_to_tick(96_000 + 12_000 - 480, 120.0, 48_000);
        assert_eq!(tick, expected);
        // Events stamped before the publish (common: MIDI arrives mid-frame) still map backwards.
        assert!(heard_tick(&t, 990_000_000, &tempo).unwrap() < tick);
        // Plug-in latency delays what is heard by the same amount.
        t.output_latency_frames = 1_000;
        assert_eq!(
            heard_tick(&t, 1_250_000_000, &tempo).unwrap(),
            daw_core::sample_to_tick(96_000 + 12_000 - 480 - 1_000, 120.0, 48_000)
        );
        t.playing = false;
        assert_eq!(heard_tick(&t, 1_250_000_000, &tempo), None);
    }

    #[test]
    fn clean_project_action_is_guarded_by_a_parked_take() {
        // Regression test (audit test #7 / still-open #1): even on a clean
        // (non-dirty) project, a parked take must route New/Close through
        // the pending-action guard instead of being silently discarded.
        let mut app = DawApp::new();
        assert!(!app.is_dirty);
        app.project.name = "Keep Me".to_owned();
        let track_id = app.project.tracks[0].id;
        app.recording.unsaved_takes = vec![UnsavedTake {
            track_id,
            start_tick: 0,
            source: ParkedSamples::Memory(vec![0.0, 0.0]),
            recovery: None,
            sample_rate: 48_000,
            dropped: 0,
            take_offsets: Vec::new(),
            loop_span: None,
        }];

        app.request_project_action(crate::project_files::ProjectAction::New, 0.0);
        assert_eq!(app.project.name, "Keep Me", "project must not be replaced");
        assert!(matches!(
            app.files.pending_action,
            Some(crate::project_files::ProjectAction::New)
        ));
        assert!(!app.recording.unsaved_takes.is_empty(), "take must survive");

        app.files.pending_action = None;
        app.request_project_action(crate::project_files::ProjectAction::Close, 0.1);
        assert!(!app.files.closing, "close must wait for the guard");
        assert!(matches!(
            app.files.pending_action,
            Some(crate::project_files::ProjectAction::Close)
        ));
    }

    fn midi_recording_session(track_id: u64) -> RecordSession {
        RecordSession {
            track_id,
            phase: RecordPhase::Recording {
                start_tick: 0,
                active_notes: HashMap::new(),
                notes: vec![MidiNote {
                    id: 0,
                    pitch: 60,
                    velocity: 100,
                    start_tick: 0,
                    duration_ticks: 480,
                }],
                control_events: Vec::new(),
                loop_len_ticks: 0,
                wrap_count: 0,
                last_raw_tick: 0,
                prev_playhead_tick: 0,
                audio_pass_frames: Vec::new(),
            },
            audio: None,
        }
    }

    #[test]
    fn guard_save_commits_the_active_take_before_replacing_the_project() {
        let path = std::env::temp_dir().join(format!(
            "overdaw-guard-save-{}-{}.json",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut app = DawApp::new();
        app.current_project_path = Some(path.clone());
        let track_id = app.project.tracks[0].id;
        app.recording.session = Some(midi_recording_session(track_id));
        app.files.pending_action = Some(crate::project_files::ProjectAction::New);

        app.apply_project_guard_choice("Save", 0.0);

        assert!(app.recording.session.is_none(), "session resolved");
        let saved = daw_core::Project::load_from_file(&path).unwrap();
        let track = saved
            .tracks
            .iter()
            .find(|t| t.id == track_id)
            .expect("recorded track in saved project");
        assert!(
            track
                .clips
                .iter()
                .any(|c| c.notes.iter().any(|n| n.pitch == 60)),
            "saved project contains the committed take"
        );
        assert_eq!(app.project.name, "Untitled", "New applied after the save");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn guard_discard_changes_ends_the_active_recording_without_a_clip() {
        let mut app = DawApp::new();
        let track_id = app.project.tracks[0].id;
        app.recording.session = Some(midi_recording_session(track_id));
        app.files.pending_action = Some(crate::project_files::ProjectAction::New);

        app.apply_project_guard_choice("Discard Changes", 0.0);

        assert!(app.recording.session.is_none(), "session ended cleanly");
        assert_eq!(app.project.name, "Untitled", "New applied");
        assert!(
            app.project.tracks.iter().all(|t| t.clips.is_empty()),
            "discarded take left no clip behind"
        );
    }

    #[test]
    fn guard_discard_take_only_does_not_apply_the_action_during_recording() {
        let mut app = DawApp::new();
        app.project.name = "Keep Me".to_owned();
        let track_id = app.project.tracks[0].id;
        app.recording.unsaved_takes = vec![UnsavedTake {
            track_id,
            start_tick: 0,
            source: ParkedSamples::Memory(vec![0.0, 0.0]),
            recovery: None,
            sample_rate: 48_000,
            dropped: 0,
            take_offsets: Vec::new(),
            loop_span: None,
        }];
        app.recording.session = Some(midi_recording_session(track_id));
        app.files.pending_action = Some(crate::project_files::ProjectAction::New);

        app.apply_project_guard_choice("Discard Take Only", 0.0);

        assert!(
            app.recording.unsaved_takes.is_empty(),
            "parked take discarded"
        );
        assert!(
            app.recording.session.is_some(),
            "active recording untouched"
        );
        assert_eq!(app.project.name, "Keep Me", "action must not apply yet");
        assert!(matches!(
            app.files.pending_action,
            Some(crate::project_files::ProjectAction::New)
        ));
    }

    #[test]
    fn start_recording_refuses_while_a_take_is_parked() {
        let mut app = DawApp::new();
        let track_id = app.project.tracks[0].id;
        app.recording.unsaved_takes = vec![UnsavedTake {
            track_id,
            start_tick: 0,
            source: ParkedSamples::Memory(vec![0.0, 0.0]),
            recovery: None,
            sample_rate: 48_000,
            dropped: 0,
            take_offsets: Vec::new(),
            loop_span: None,
        }];

        app.start_recording(0.0);

        assert!(app.recording.session.is_none(), "recording must not start");
        assert!(
            !app.recording.unsaved_takes.is_empty(),
            "parked take survives the refused start"
        );
    }

    #[test]
    fn undo_redo_and_history_jump_are_guarded_during_recording() {
        let mut app = DawApp::new();
        let before = app.project.clone();
        app.project.name = "Edited".to_owned();
        app.history.record_snapshot(&before);
        let track_id = app.project.tracks[0].id;
        app.recording.session = Some(midi_recording_session(track_id));

        app.perform_undo(0.0);
        assert_eq!(app.project.name, "Edited", "undo must not fire mid-take");
        app.jump_history(-1, 0.0);
        assert_eq!(app.project.name, "Edited", "history jump must not fire");
        app.perform_redo(0.0);
        assert_eq!(app.project.name, "Edited", "redo must not fire mid-take");
        assert!(
            app.recording.session.is_some(),
            "session survives the refused history operations"
        );
    }

    #[test]
    fn guard_save_with_parked_take_routes_to_save_take_as() {
        let mut app = DawApp::new();
        app.project.name = "Keep Me".to_owned();
        app.current_project_path = Some(std::path::PathBuf::from("song.json"));
        let track_id = app.project.tracks[0].id;
        app.recording.unsaved_takes = vec![UnsavedTake {
            track_id,
            start_tick: 0,
            source: ParkedSamples::Memory(vec![0.0, 0.0]),
            recovery: None,
            sample_rate: 48_000,
            dropped: 0,
            take_offsets: Vec::new(),
            loop_span: None,
        }];
        app.files.pending_action = Some(crate::project_files::ProjectAction::New);

        app.apply_project_guard_choice("Save", 0.0);

        assert!(
            matches!(
                app.files.picker,
                Some(crate::project_files::FilePicker::SaveTakeAs)
            ),
            "parked take must be saved explicitly before replacing"
        );
        assert_eq!(app.project.name, "Keep Me", "project not replaced yet");
        assert!(!app.recording.unsaved_takes.is_empty(), "take not dropped");
        assert!(matches!(
            app.files.pending_action,
            Some(crate::project_files::ProjectAction::New)
        ));
    }

    #[test]
    fn save_take_as_refuses_project_media_and_keeps_take_parked() {
        let dir = std::env::temp_dir().join(format!(
            "overdaw-save-take-as-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let sentinel = dir.join("referenced.wav");
        let other = dir.join("other.wav");
        std::fs::write(&sentinel, b"keep me").unwrap();
        std::fs::write(&other, b"other").unwrap();

        let mut app = DawApp::new();
        let track_id = app.project.tracks[0].id;
        let clip_id = app
            .project
            .add_audio_clip(track_id, "Take", other.to_string_lossy(), 0, 960)
            .unwrap();
        {
            let clip = app.project.audio_clip_mut(track_id, clip_id).unwrap();
            clip.takes = vec![
                daw_core::AudioTake {
                    name: "Take 1".to_owned(),
                    file_path: other.to_string_lossy().into_owned(),
                    offset_secs: 0.0,
                },
                daw_core::AudioTake {
                    name: "Take 2".to_owned(),
                    file_path: sentinel.to_string_lossy().into_owned(),
                    offset_secs: 0.0,
                },
            ];
            clip.active_take = 0;
        }
        app.recording.unsaved_takes = vec![UnsavedTake {
            track_id,
            start_tick: 0,
            source: ParkedSamples::Memory(vec![0.25; 4_800 * 2]),
            recovery: None,
            sample_rate: 48_000,
            dropped: 0,
            take_offsets: Vec::new(),
            loop_span: None,
        }];

        assert!(!app.commit_unsaved_take_to(&sentinel, true, 0.0));
        assert_eq!(
            std::fs::read(&sentinel).unwrap(),
            b"keep me",
            "referenced media must survive"
        );
        assert!(
            !app.recording.unsaved_takes.is_empty(),
            "take stays parked and retryable"
        );

        let safe = dir.join("parked.wav");
        assert!(app.commit_unsaved_take_to(&safe, false, 0.0));
        assert!(app.recording.unsaved_takes.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recording_target_rejects_group_and_return_tracks() {
        let mut app = DawApp::new();
        let group = app.project.add_group_track("Bus").unwrap();
        let instrument = app.project.tracks[0].id;
        for track in &mut app.project.tracks {
            track.armed = false;
        }
        assert_eq!(
            recording_target(&app.project, Some(group)),
            Err("Group and return tracks can't record: select an instrument track")
        );
        assert_eq!(
            recording_target(&app.project, Some(instrument)),
            Ok(instrument)
        );
        app.project.track_mut(instrument).unwrap().armed = true;
        assert_eq!(recording_target(&app.project, Some(group)), Ok(instrument));
    }

    #[test]
    fn guard_save_without_path_keeps_take_dirty_and_undoable() {
        let mut app = DawApp::new();
        let name_before = app.project.name.clone();
        let track_id = app.project.tracks[0].id;
        app.recording.session = Some(midi_recording_session(track_id));
        app.files.pending_action = Some(crate::project_files::ProjectAction::New);

        app.apply_project_guard_choice("Save", 0.0);

        assert!(app.recording.session.is_none(), "session resolved");
        assert!(app.is_dirty, "committed take must mark the project dirty");
        assert_eq!(app.history.undo_len(), 1, "take commit is one undo step");
        assert_eq!(app.project.name, name_before, "project not replaced yet");
        assert!(
            matches!(
                app.files.picker,
                Some(crate::project_files::FilePicker::SaveProject { .. })
            ),
            "save picker opens for the unsaved project"
        );
        assert!(
            app.project
                .track(track_id)
                .unwrap()
                .clips
                .iter()
                .any(|c| c.notes.iter().any(|n| n.pitch == 60)),
            "take clip is in the project awaiting save"
        );
    }

    #[test]
    fn loop_stop_after_wrap_selects_last_nonempty_pass() {
        let mut app = DawApp::new();
        let track_id = app.project.tracks[0].id;
        let sig = app.project.transport.time_signature;
        app.project.transport.loop_region = daw_core::LoopRegion::bars(0, 1, sig, true);
        app.recording.session = Some(RecordSession {
            track_id,
            phase: RecordPhase::Recording {
                start_tick: 0,
                active_notes: HashMap::new(),
                notes: Vec::new(),
                control_events: Vec::new(),
                loop_len_ticks: 3_840,
                wrap_count: 0,
                last_raw_tick: 0,
                prev_playhead_tick: 0,
                audio_pass_frames: Vec::new(),
            },
            audio: None,
        });
        app.transport.playhead_tick = 0;
        app.record_note_on(60, 100, 0);
        app.transport.playhead_tick = 480;
        app.record_note_off(60, 0);
        app.transport.playhead_tick = 3_000;
        app.poll_loop_wraps();
        app.transport.playhead_tick = 100;
        app.poll_loop_wraps();

        assert!(app.finish_recording(0.0, true));
        let recorded = app
            .project
            .track(track_id)
            .unwrap()
            .clips
            .iter()
            .find(|clip| !clip.takes.is_empty())
            .expect("recorded loop clip");
        assert_eq!(recorded.takes.len(), 1, "no empty trailing take");
        assert_eq!(recorded.active_take, 0, "last non-empty pass is active");
        assert_eq!(recorded.notes.len(), 1);
        assert_eq!(recorded.notes[0].pitch, 60);
    }

    #[test]
    fn audio_loop_take_offsets_follow_record_latency() {
        let dir = std::env::temp_dir().join(format!("overdaw-loop-offset-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = DawApp::new();
        app.current_project_path = Some(dir.join("Song.overdaw.json"));
        app.recording.offset_ms = 500.0;
        let track_id = app.project.tracks[0].id;
        let sig = app.project.transport.time_signature;
        app.project.transport.loop_region = daw_core::LoopRegion::bars(0, 1, sig, true);
        app.recording.session = Some(RecordSession {
            track_id,
            phase: RecordPhase::Recording {
                start_tick: 0,
                active_notes: HashMap::new(),
                notes: Vec::new(),
                control_events: Vec::new(),
                loop_len_ticks: 3_840,
                wrap_count: 1,
                last_raw_tick: 0,
                prev_playhead_tick: 0,
                audio_pass_frames: vec![48_000],
            },
            audio: Some(AudioTake {
                journal: None,
                journal_error: None,
                samples: vec![0.1; 96_000 * 2],
                started: true,
                sample_rate: 48_000,
                dropped_at_start: 0,
                dropped_seen: 0,
                errors_at_start: 0,
                pass_frames: Vec::new(),
                ..Default::default()
            }),
        });

        assert!(!app.finish_recording(0.0, true));
        wait_for_recording(&mut app);
        let clip = &app.project.track(track_id).unwrap().audio_clips[0];
        let offsets: Vec<f64> = clip.takes.iter().map(|take| take.offset_secs).collect();
        assert_eq!(offsets.len(), 2);
        assert!(
            (offsets[1] - 0.5).abs() < 1e-9,
            "500 ms trim shifts pass 2, got {offsets:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn escape_with_popup_open_leaves_recording_alone() {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut app = DawApp::new();
        let track_id = app.project.tracks[0].id;
        app.recording.session = Some(midi_recording_session(track_id));
        // One frame: open a popup (context-menu stand-in), then run the
        // keyboard handler with Escape pressed.
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 480.0),
                )),
                events: vec![egui::Event::Key {
                    key: egui::Key::Escape,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            },
            |ui| {
                let resp = ui.button("menu");
                egui::Popup::menu(&resp).open(true).show(|ui| {
                    ui.label("menu");
                });
                assert!(ui.ctx().any_popup_open(), "popup registered open");
                app.handle_keyboard_input(ui.ctx(), 0.0);
            },
        );
        output.textures_delta.clear();
        assert!(
            app.recording.session.is_some(),
            "first Escape only dismisses the menu"
        );

        // Previous-frame tracking: the real handler runs before menus draw,
        // so a popup tracked from last frame also owns Escape.
        app.popup_open_last_frame = true;
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 480.0),
                )),
                events: vec![egui::Event::Key {
                    key: egui::Key::Escape,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            },
            |ui| app.handle_keyboard_input(ui.ctx(), 0.0),
        );
        output.textures_delta.clear();
        assert!(
            app.recording.session.is_some(),
            "tracked popup state also owns Escape"
        );
    }
    #[test]
    fn sparse_loop_recording_keeps_pass_indices_across_silent_wrap() {
        let mut app = DawApp::new();
        let track_id = app.project.tracks[0].id;
        let sig = app.project.transport.time_signature;
        app.project.transport.loop_region = daw_core::LoopRegion::bars(0, 1, sig, true);
        app.recording.session = Some(RecordSession {
            track_id,
            phase: RecordPhase::Recording {
                start_tick: 0,
                active_notes: HashMap::new(),
                notes: Vec::new(),
                control_events: Vec::new(),
                loop_len_ticks: 3_840,
                wrap_count: 0,
                last_raw_tick: 0,
                prev_playhead_tick: 0,
                audio_pass_frames: Vec::new(),
            },
            audio: None,
        });
        // Pass 1: one note.
        app.transport.playhead_tick = 0;
        app.record_note_on(60, 100, 0);
        app.transport.playhead_tick = 480;
        app.record_note_off(60, 0);
        // Wrap into pass 2, which stays silent, then wrap into pass 3.
        app.transport.playhead_tick = 3_000;
        app.poll_loop_wraps();
        app.transport.playhead_tick = 100;
        app.poll_loop_wraps();
        app.transport.playhead_tick = 3_000;
        app.poll_loop_wraps();
        app.transport.playhead_tick = 100;
        app.poll_loop_wraps();
        app.record_note_on(62, 100, 0);
        app.transport.playhead_tick = 480;
        app.record_note_off(62, 0);

        assert!(app.finish_recording(0.0, true));
        let recorded = app
            .project
            .track(track_id)
            .unwrap()
            .clips
            .iter()
            .find(|clip| !clip.takes.is_empty())
            .expect("recorded loop clip");
        assert_eq!(
            recorded.takes.len(),
            3,
            "silent middle pass kept as empty take"
        );
        assert_eq!(recorded.takes[0].notes[0].pitch, 60);
        assert!(recorded.takes[1].notes.is_empty());
        assert_eq!(recorded.active_take, 2, "last non-empty pass is active");
        assert_eq!(recorded.notes[0].pitch, 62);
        assert_eq!(recorded.notes[0].start_tick, 100);
    }

    #[test]
    fn recording_target_refuses_frozen_return_and_group_arming() {
        let mut app = DawApp::new();
        let group = app.project.add_group_track("Bus").unwrap();
        let ret = app.project.add_return_track("Return").unwrap();
        let frozen_track = app.project.add_track("Frozen").unwrap();
        let clip_id = app
            .project
            .add_audio_clip(frozen_track, "Take", "take.wav", 0, 960)
            .unwrap();
        let rendered = app
            .project
            .audio_clip(frozen_track, clip_id)
            .unwrap()
            .clone();
        app.project.track_mut(frozen_track).unwrap().frozen = Some(rendered);
        for track in &mut app.project.tracks {
            track.armed = false;
        }
        assert_eq!(
            recording_target(&app.project, Some(ret)),
            Err("Group and return tracks can't record: select an instrument track")
        );
        assert_eq!(
            recording_target(&app.project, Some(frozen_track)),
            Err("Unfreeze the track before recording")
        );
        for track_id in [group, ret, frozen_track] {
            set_track_armed(&mut app.project, track_id, true);
            assert!(
                !app.project.track(track_id).unwrap().armed,
                "non-clip-accepting track must never arm"
            );
        }
    }

    #[test]
    fn multiple_tracks_can_stay_armed_and_exclusive_arming_clears_others() {
        let mut app = DawApp::new();
        let first = app.project.tracks[0].id;
        let second = app.project.add_track("Second").unwrap();
        set_track_armed(&mut app.project, first, true);
        set_track_armed(&mut app.project, second, true);
        assert!(app.project.track(first).unwrap().armed);
        assert!(app.project.track(second).unwrap().armed);
        set_track_armed_exclusive(&mut app.project, second, true);
        assert!(!app.project.track(first).unwrap().armed);
        assert!(app.project.track(second).unwrap().armed);
        normalize_armed_tracks(&mut app.project);
        assert!(app.project.track(second).unwrap().armed);
    }

    #[test]
    fn audio_loop_take_offsets_follow_negative_record_latency() {
        let dir =
            std::env::temp_dir().join(format!("overdaw-loop-neg-offset-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = DawApp::new();
        app.current_project_path = Some(dir.join("Song.overdaw.json"));
        app.recording.offset_ms = -500.0;
        let track_id = app.project.tracks[0].id;
        let sig = app.project.transport.time_signature;
        app.project.transport.loop_region = daw_core::LoopRegion::bars(0, 1, sig, true);
        app.recording.session = Some(RecordSession {
            track_id,
            phase: RecordPhase::Recording {
                start_tick: 0,
                active_notes: HashMap::new(),
                notes: Vec::new(),
                control_events: Vec::new(),
                loop_len_ticks: 3_840,
                wrap_count: 1,
                last_raw_tick: 0,
                prev_playhead_tick: 0,
                audio_pass_frames: vec![48_000],
            },
            audio: Some(AudioTake {
                journal: None,
                journal_error: None,
                samples: vec![0.1; 96_000 * 2],
                started: true,
                sample_rate: 48_000,
                dropped_at_start: 0,
                dropped_seen: 0,
                errors_at_start: 0,
                pass_frames: Vec::new(),
                ..Default::default()
            }),
        });

        assert!(!app.finish_recording(0.0, true));
        wait_for_recording(&mut app);
        let clip = &app.project.track(track_id).unwrap().audio_clips[0];
        let offsets: Vec<f64> = clip.takes.iter().map(|take| take.offset_secs).collect();
        assert_eq!(offsets.len(), 2);
        assert!(
            (offsets[1] - 1.5).abs() < 1e-9,
            "500 ms pad shifts pass 2 later, got {offsets:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn escape_with_clap_editor_open_leaves_recording_alone() {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut app = DawApp::new();
        let track_id = app.project.tracks[0].id;
        app.recording.session = Some(midi_recording_session(track_id));
        app.clap.editor_slot = Some((track_id, daw_engine::clap_host::ClapPluginRole::Instrument));
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 480.0),
                )),
                events: vec![egui::Event::Key {
                    key: egui::Key::Escape,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            },
            |ui| app.handle_keyboard_input(ui.ctx(), 0.0),
        );
        output.textures_delta.clear();
        assert!(
            app.recording.session.is_some(),
            "Escape closes the editor window first; the take survives"
        );
    }

    #[test]
    fn input_overflow_is_padded_with_silence_to_keep_the_take_aligned() {
        let mut take = AudioTake {
            journal: None,
            journal_error: None,
            samples: vec![0.5; 8],
            started: true,
            sample_rate: 48_000,
            dropped_at_start: 10,
            dropped_seen: 10,
            errors_at_start: 0,
            pass_frames: Vec::new(),
            ..Default::default()
        };
        take.pad_dropped(10);
        assert_eq!(take.samples.len(), 8, "no drop, no padding");
        take.pad_dropped(13);
        assert_eq!(
            take.samples.len(),
            14,
            "3 dropped frames -> 3 silent frames"
        );
        assert!(take.samples[8..].iter().all(|s| *s == 0.0));
        take.pad_dropped(13);
        assert_eq!(take.samples.len(), 14, "a gap is padded once");
        // A counter jump far beyond any real stall is not padded.
        take.pad_dropped(u64::MAX);
        assert_eq!(take.samples.len(), 14);
    }

    #[test]
    fn loop_and_tempo_stay_locked_while_a_take_records() {
        let mut app = DawApp::new();
        app.project = Project::demo_4bar();
        let track_id = app.project.tracks[0].id;
        app.recording.session = Some(midi_recording_session(track_id));
        app.enforce_timing_lock(0.0);
        let locked = app.recording.timing_lock.clone().expect("lock captured");

        // Engine commands carry the locked values whatever an editor sends.
        let lock = app.recording.timing_lock.as_ref().unwrap();
        assert!(matches!(
            lock.pin(Command::SetLoopEnabled(!locked.loop_region.enabled)),
            Command::SetLoopEnabled(enabled) if enabled == locked.loop_region.enabled
        ));
        assert!(matches!(
            lock.pin(Command::SetLoopRange { start_tick: 1, end_tick: 2 }),
            Command::SetLoopRange { start_tick, end_tick }
                if (start_tick, end_tick)
                    == (locked.loop_region.start_tick, locked.loop_region.end_tick)
        ));
        assert!(
            matches!(lock.pin(Command::SetBpm(61.0)), Command::SetBpm(bpm) if bpm == locked.bpm)
        );

        // An editor moves the loop and changes the tempo mid-take: restored.
        app.project.transport.loop_region.end_tick += 960;
        app.project.transport.loop_region.enabled = !locked.loop_region.enabled;
        app.project.transport.bpm = locked.bpm / 2.0;
        app.enforce_timing_lock(1.0);
        assert_eq!(TimingLock::of(&app.project), locked);

        // Ending the take releases the lock.
        app.recording.session = None;
        app.enforce_timing_lock(2.0);
        assert!(app.recording.timing_lock.is_none());
        app.project.transport.bpm = 90.0;
        app.enforce_timing_lock(3.0);
        assert_eq!(app.project.transport.bpm, 90.0);
    }

    #[test]
    fn finish_drain_demuxes_residual_into_primary_and_extras() {
        // 3 frames of 4-channel input; primary takes pair (0,1), the
        // extra takes pair (2,3). Both must receive the residual tail.
        let raw: Vec<f32> = vec![
            0.0, 10.0, 20.0, 30.0, //
            1.0, 11.0, 21.0, 31.0, //
            2.0, 12.0, 22.0, 32.0,
        ];
        let take = |v: f32| AudioTake {
            journal: None,
            journal_error: None,
            samples: vec![v, v],
            started: true,
            sample_rate: 48_000,
            dropped_at_start: 0,
            dropped_seen: 0,
            errors_at_start: 0,
            pass_frames: Vec::new(),
            ..Default::default()
        };
        let mut primary = take(99.0);
        let mut extra = take(88.0);
        apply_drained_raw(
            &mut primary,
            &raw,
            4,
            daw_engine::InputChannelMap::StereoPair(0),
            0,
            0,
        );
        apply_drained_raw(
            &mut extra,
            &raw,
            4,
            daw_engine::InputChannelMap::StereoPair(2),
            0,
            0,
        );
        assert_eq!(
            primary.samples,
            vec![99.0, 99.0, 0.0, 10.0, 1.0, 11.0, 2.0, 12.0],
            "primary receives its channel pair of the residual"
        );
        assert_eq!(
            extra.samples,
            vec![88.0, 88.0, 20.0, 30.0, 21.0, 31.0, 22.0, 32.0],
            "extra receives its channel pair of the residual (no lost tail)"
        );
    }

    #[test]
    fn poll_loop_wraps_stamps_extra_pass_frames() {
        let mut app = DawApp::new();
        let track_id = app.project.tracks[0].id;
        let extra_id = app.project.add_track("Extra").unwrap();
        app.transport.playhead_tick = 0;
        let take = |frames: usize| AudioTake {
            journal: None,
            journal_error: None,
            samples: vec![0.0; frames * 2],
            started: true,
            sample_rate: 48_000,
            dropped_at_start: 0,
            dropped_seen: 0,
            errors_at_start: 0,
            pass_frames: Vec::new(),
            ..Default::default()
        };
        app.recording.session = Some(RecordSession {
            track_id,
            phase: RecordPhase::Recording {
                start_tick: 0,
                active_notes: HashMap::new(),
                notes: Vec::new(),
                control_events: Vec::new(),
                loop_len_ticks: 1_920,
                wrap_count: 0,
                last_raw_tick: 3_840,
                prev_playhead_tick: 3_840,
                audio_pass_frames: Vec::new(),
            },
            audio: Some(take(4_800)),
        });
        app.recording.extra_audio = vec![(extra_id, take(2_400))];

        app.poll_loop_wraps();

        assert_eq!(
            app.recording.extra_audio[0].1.pass_frames,
            vec![2_400],
            "extra take stamps its own loop-pass frame"
        );
        match &app.recording.session {
            Some(RecordSession {
                phase:
                    RecordPhase::Recording {
                        audio_pass_frames,
                        wrap_count,
                        ..
                    },
                ..
            }) => {
                assert_eq!(*wrap_count, 1);
                assert_eq!(*audio_pass_frames, vec![4_800], "primary pass stamped");
            }
            _ => panic!("recording session with phase list expected"),
        }
    }
}
````

### FILE `crates/daw-ui/src/recording_journal.rs` (1585 lines, 65.3 KB)

````rust
//! Crash-safe recording journal (Plan 7.1, first step).
//!
//! While an audio take records, its samples are mirrored to a WAV file in
//! `<data dir>/Recording Journal` by a writer thread that patches the WAV
//! header on every append and synchronizes it periodically on the writer.
//! The journal holds an OS file lock
//! on a `<name>.lock` sidecar (the same pattern as project recovery
//! snapshots in `project_files.rs`): a locked journal belongs to a live
//! OverDAW, an unlocked one is crash debris. A take that is committed or
//! cancelled deletes its journal; after a crash the next launch repairs
//! any torn header and moves leftover journals to `Recovered Takes` (see
//! [`recover_orphans`]). The in-memory take and its commit path are
//! unchanged.

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant, SystemTime};

/// `<data dir>/Recording Journal`.
pub(crate) fn journal_dir() -> Option<PathBuf> {
    Some(crate::app_settings::data_dir()?.join("Recording Journal"))
}

/// `<data dir>/Recovered Takes`.
pub(crate) fn recovered_dir() -> Option<PathBuf> {
    Some(crate::app_settings::data_dir()?.join("Recovered Takes"))
}

enum Message {
    Append(Vec<f32>),
}

/// Interleaved samples per append message (128 KiB of f32). Together with
/// [`QUEUE_DEPTH`] this bounds the bytes waiting for the writer to 4 MiB
/// per take, however slow the disk is: a backlog beyond that stays in the
/// take's own buffer and is sent (one chunk at a time) as the writer
/// catches up — never copied wholesale, never dropped.
const CHUNK_SAMPLES: usize = 32 * 1024;

/// Append messages that may wait for the writer at once.
const QUEUE_DEPTH: usize = 32;
const SYNC_INTERVAL: Duration = Duration::from_secs(1);
static JOURNAL_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// How the journal should end (set by the owner, read by the writer;
/// 0 = still open).
const CLOSE_KEEP: u8 = 1;
const CLOSE_DELETE: u8 = 2;

fn sync_journal_file(file: &std::fs::File, path: &Path, shared: &Shared) -> std::io::Result<()> {
    let patched = shared.patched.load(Ordering::Relaxed);
    let durable = shared.durable.load(Ordering::Relaxed);
    if patched != durable {
        file.sync_all()?;
        if durable == 0 {
            daw_core::file_io::sync_parent_dir(path);
        }
        shared.durable.store(patched, Ordering::Release);
    }
    Ok(())
}

/// Per-part frame cap before the writer rolls to a new WAV part
/// (500M stereo float frames ≈ 4.0 GB, safely under the RIFF limit).
pub(crate) const JOURNAL_PART_MAX_FRAMES: u64 = 500_000_000;

/// `first` for part 1, `<stem>.part<N>.wav` afterwards.
pub(crate) fn journal_part_path(first: &Path, index: usize) -> PathBuf {
    if index <= 1 {
        return first.to_path_buf();
    }
    let stem = first
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("take");
    match first.parent() {
        Some(dir) => dir.join(format!("{stem}.part{index}.wav")),
        None => PathBuf::from(format!("{stem}.part{index}.wav")),
    }
}

/// All parts of a journal starting at `first`, in order (discovered by
/// scanning for `<stem>.part<N>.wav` siblings).
pub(crate) fn journal_parts_for(first: &Path) -> Vec<PathBuf> {
    let mut parts = vec![first.to_path_buf()];
    let stem = first
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or_default()
        .to_owned();
    if let Some(dir) = first.parent()
        && let Ok(entries) = std::fs::read_dir(dir)
    {
        let mut numbered: Vec<(usize, PathBuf)> = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Some(rest) = name
                .strip_prefix(&stem)
                .and_then(|rest| rest.strip_prefix(".part"))
            else {
                continue;
            };
            let Some((num, _)) = rest.split_once(".wav") else {
                continue;
            };
            if let Ok(index) = num.parse::<usize>() {
                numbered.push((index, path));
            }
        }
        numbered.sort_by_key(|(index, _)| *index);
        parts.extend(numbered.into_iter().map(|(_, path)| path));
    }
    parts
}

/// State shared between a journal and its writer thread.
#[derive(Default)]
struct Shared {
    /// Append messages queued but not yet written.
    in_flight: std::sync::atomic::AtomicUsize,
    /// Interleaved samples written to the file.
    written: std::sync::atomic::AtomicU64,
    /// Interleaved samples covered by a flushed (patched) WAV header.
    patched: AtomicU64,
    /// Interleaved samples covered by a successful file sync.
    durable: AtomicU64,
    /// 0 (open), `CLOSE_KEEP` or `CLOSE_DELETE`.
    close: std::sync::atomic::AtomicU8,
    /// Journal WAV parts in order (part 1 first), as rolled by the writer.
    parts: std::sync::Mutex<Vec<PathBuf>>,
}

/// The on-disk WAV left by [`TakeJournal::finish_keep`]. `error` is set when
/// the writer stopped before every queued sample was written; the file then
/// holds whatever was made durable and is still the caller's to keep.
pub(crate) struct FinishedJournal {
    pub(crate) path: PathBuf,
    /// Every part of the journal in order (`path` is part 1).
    pub(crate) parts: Vec<PathBuf>,
    /// Interleaved samples covered by a successful file sync.
    #[allow(dead_code)] // consumed by streamed playback (later phase)
    pub(crate) durable_samples: u64,
    /// Every captured sample is covered by a flushed header and file sync.
    pub(crate) complete: bool,
    pub(crate) error: Option<String>,
    _lease: Option<Arc<JournalLease>>,
}

impl FinishedJournal {
    /// Only after permanent publication or explicit discard. If removal
    /// fails, the journal stays available to recovery.
    pub(crate) fn remove(self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Durable transaction record for one finalized take, written next to its
/// journal *before* the completion reaches the UI and deleted only after
/// the project (or a recovery snapshot) referencing the published WAV is
/// persisted. A crash in between leaves the manifest behind so startup
/// recovery can move the published file — with its placement metadata —
/// to Recovered Takes instead of stranding it unreferenced.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct RecordingManifest {
    /// The published take WAV in the project Recordings folder.
    pub published_path: PathBuf,
    pub track_id: u64,
    pub start_tick: u64,
    pub sample_rate: u32,
    pub loop_span: Option<(u64, u64)>,
    pub take_offsets: Vec<f64>,
    /// Project file the take was recorded into, when it has one.
    pub project_path: Option<PathBuf>,
    /// Journal parts the published file came from, in order.
    #[serde(default)]
    pub parts: Vec<PathBuf>,
}

/// `<journal>.manifest.json` next to the journal it belongs to.
pub(crate) fn manifest_path_for(journal_path: &Path) -> PathBuf {
    journal_path.with_extension("manifest.json")
}

/// The journal WAV a manifest path belongs to (`*.manifest.json` → `*.wav`).
fn journal_path_for_manifest(manifest_path: &Path) -> PathBuf {
    manifest_path.with_extension("wav")
}

/// Whether `path` is named like a manifest written by [`write_manifest`].
fn is_manifest_path(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with(".manifest.json"))
}

/// Atomically writes `manifest` beside `journal_path`.
pub(crate) fn write_manifest(
    journal_path: &Path,
    manifest: &RecordingManifest,
) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(manifest).map_err(std::io::Error::other)?;
    daw_core::file_io::write_atomically(&manifest_path_for(journal_path), &bytes, true)
}

/// Reads a manifest file written by [`write_manifest`].
pub(crate) fn read_manifest(manifest_path: &Path) -> Option<RecordingManifest> {
    let bytes = std::fs::read(manifest_path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// One take's journal. Dropping it deletes the file, except while
/// unwinding from a panic (a crash keeps the journal for recovery).
/// Dropping never blocks: the writer thread finishes (and deletes) on its
/// own, so a stalled disk cannot freeze finalization or shutdown.
pub(crate) struct TakeJournal {
    /// `None` once closed (the writer drains what was queued, then ends).
    tx: Option<mpsc::SyncSender<Message>>,
    err_rx: mpsc::Receiver<String>,
    writer: Option<std::thread::JoinHandle<()>>,
    shared: std::sync::Arc<Shared>,
    path: PathBuf,
    lease: Option<Arc<JournalLease>>,
    /// Interleaved samples accepted by the queue (only advanced by a
    /// successful send, so backpressure never skips audio).
    sent: usize,
    captured: usize,
    /// The writer thread is gone (I/O failure or panic): stop sending.
    dead: bool,
    /// Test-shim state for the whole-take `sync` API (see its docs).
    #[cfg(test)]
    test_pending: Vec<f32>,
    #[cfg(test)]
    test_cursor: usize,
}

struct JournalLease {
    file: Option<std::fs::File>,
    path: PathBuf,
}

impl Drop for JournalLease {
    fn drop(&mut self) {
        // The same pathname is never reused for another recording. A
        // sidecar protecting existing audio must stay linked: removing a
        // locked inode would let another Unix process lock a new inode.
        let removed = matches!(self.path.try_exists(), Ok(false));
        drop(self.file.take());
        if removed {
            let _ = std::fs::remove_file(self.path.with_extension("lock"));
        }
    }
}

/// Takes the OS lock on `path`'s `.lock` sidecar, mirroring
/// `recovery_lock` in `project_files.rs`. `None` when another live
/// process (or this process) already holds it.
fn journal_lock(path: &Path) -> Option<JournalLease> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .read(true)
        .open(path.with_extension("lock"))
        .ok()?;
    file.try_lock().ok()?;
    Some(JournalLease {
        file: Some(file),
        path: path.to_owned(),
    })
}

impl std::fmt::Debug for TakeJournal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TakeJournal")
            .field("path", &self.path)
            .field("sent", &self.sent)
            .finish_non_exhaustive()
    }
}

impl TakeJournal {
    /// Starts a stereo float journal in `dir` named after the track.
    pub(crate) fn start(dir: &Path, track_name: &str, sample_rate: u32) -> std::io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let stamp = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let safe: String = track_name
            .chars()
            .take(40)
            .map(|c| {
                if c.is_alphanumeric() || c == ' ' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let path = dir.join(format!(
            "{} {stamp}-{}-{}.wav",
            safe.trim(),
            std::process::id(),
            JOURNAL_SEQUENCE.fetch_add(1, Ordering::Relaxed),
        ));
        // Take the liveness lock *before* the WAV exists: recovery in
        // another OverDAW treats a journal without a held lock as crash
        // debris, so the file must never be visible unlocked.
        let lease = Arc::new(journal_lock(&path).ok_or_else(|| {
            std::io::Error::other(format!(
                "recording journal {} is locked by another session",
                path.display()
            ))
        })?);
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: sample_rate.max(1),
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        let roll_spec = spec;
        let created = file.try_clone().and_then(|output| {
            let mut wav = hound::WavWriter::new(std::io::BufWriter::new(output), spec)
                .map_err(std::io::Error::other)?;
            wav.flush().map_err(std::io::Error::other)?;
            Ok(wav)
        });
        let wav = match created {
            Ok(wav) => wav,
            Err(err) => {
                let _ = std::fs::remove_file(&path);
                return Err(err);
            }
        };
        let (tx, rx) = mpsc::sync_channel::<Message>(QUEUE_DEPTH);
        let (err_tx, err_rx) = mpsc::channel::<String>();
        let shared = std::sync::Arc::new(Shared::default());
        shared
            .parts
            .lock()
            .expect("journal parts lock")
            .push(path.clone());
        let writer_shared = std::sync::Arc::clone(&shared);
        let writer_path = path.clone();
        let writer_lease = Arc::clone(&lease);
        let writer = std::thread::Builder::new()
            .name("take-journal".to_owned())
            .spawn(move || {
                let _lease = writer_lease;
                let shared = writer_shared;
                let mut file = file;
                let initial_path = writer_path.clone();
                let mut writer_path = writer_path;
                let mut part_index = 1_usize;
                let mut part_samples = 0_u64;
                let mut wav = Some(wav);
                let mut next_sync = Instant::now() + SYNC_INTERVAL;
                // Ends when the owner drops the sender (close) after every
                // queued append has been delivered.
                loop {
                    let wait = if wav.is_some()
                        && shared.patched.load(Ordering::Relaxed)
                            != shared.durable.load(Ordering::Relaxed)
                    {
                        next_sync.saturating_duration_since(Instant::now())
                    } else {
                        SYNC_INTERVAL
                    };
                    let samples = match rx.recv_timeout(wait) {
                        Ok(Message::Append(samples)) => samples,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            if wav.is_some()
                                && let Err(err) = sync_journal_file(&file, &writer_path, &shared)
                            {
                                let _ =
                                    err_tx.send(format!("recording journal sync failed: {err}"));
                                wav = None;
                            }
                            next_sync = Instant::now() + SYNC_INTERVAL;
                            continue;
                        }
                    };
                    if shared.close.load(Ordering::Acquire) == CLOSE_DELETE {
                        // Being thrown away: skip the disk work.
                        shared.in_flight.fetch_sub(1, Ordering::AcqRel);
                        continue;
                    }
                    if let Some(writer) = &mut wav {
                        let mut failure: Option<String> = None;
                        let mut written = 0;
                        for sample in &samples {
                            if let Err(err) = writer.write_sample(*sample) {
                                failure = Some(err.to_string());
                                break;
                            }
                            written += 1;
                        }
                        shared.written.fetch_add(written, Ordering::Release);
                        part_samples += written;
                        if failure.is_none() {
                            // Patch the header on every append: it bounds
                            // crash loss to the append in flight.
                            match writer.flush() {
                                Ok(()) => shared.patched.store(
                                    shared.written.load(Ordering::Acquire),
                                    Ordering::Release,
                                ),
                                Err(err) => failure = Some(err.to_string()),
                            }
                        }
                        if failure.is_none() && Instant::now() >= next_sync {
                            if let Err(err) = sync_journal_file(&file, &writer_path, &shared) {
                                failure = Some(err.to_string());
                            }
                            next_sync = Instant::now() + SYNC_INTERVAL;
                        }
                        if let Some(message) = failure {
                            // Disk full / I/O error: stop journaling but
                            // keep what was written; surface it.
                            let _ = err_tx.send(format!("recording journal stopped: {message}"));
                            wav = None;
                        }
                    }
                    // Roll to a new part before this one approaches the
                    // RIFF size limit; the take continues seamlessly.
                    if wav.is_some() && part_samples / 2 >= JOURNAL_PART_MAX_FRAMES {
                        if let Err(err) = sync_journal_file(&file, &writer_path, &shared) {
                            let _ = err_tx.send(format!("recording journal sync failed: {err}"));
                            wav = None;
                        } else if let Some(finished) = wav.take() {
                            if let Err(err) = finished.finalize() {
                                let _ = err_tx
                                    .send(format!("recording journal finalize failed: {err}"));
                            }
                            part_index += 1;
                            let next_path = journal_part_path(&initial_path, part_index);
                            let opened = std::fs::OpenOptions::new()
                                .write(true)
                                .create_new(true)
                                .open(&next_path)
                                .and_then(|new_file| {
                                    let sync_file = new_file.try_clone()?;
                                    let mut new_wav = hound::WavWriter::new(
                                        std::io::BufWriter::new(new_file),
                                        roll_spec,
                                    )
                                    .map_err(std::io::Error::other)?;
                                    new_wav.flush().map_err(std::io::Error::other)?;
                                    Ok((new_wav, sync_file))
                                });
                            match opened {
                                Ok((new_wav, new_file)) => {
                                    wav = Some(new_wav);
                                    file = new_file;
                                    part_samples = 0;
                                    shared
                                        .parts
                                        .lock()
                                        .expect("journal parts lock")
                                        .push(next_path.clone());
                                    writer_path = next_path;
                                }
                                Err(err) => {
                                    let _ =
                                        err_tx.send(format!("recording journal stopped: {err}"));
                                    wav = None;
                                }
                            }
                        }
                    }
                    shared.in_flight.fetch_sub(1, Ordering::AcqRel);
                }
                if let Some(writer) = wav.take() {
                    match writer.finalize() {
                        Ok(()) => {
                            shared
                                .patched
                                .store(shared.written.load(Ordering::Relaxed), Ordering::Release);
                            if shared.close.load(Ordering::Acquire) != CLOSE_DELETE
                                && let Err(err) = sync_journal_file(&file, &writer_path, &shared)
                            {
                                let _ =
                                    err_tx.send(format!("recording journal sync failed: {err}"));
                            }
                        }
                        Err(err) => {
                            let _ =
                                err_tx.send(format!("recording journal finalize failed: {err}"));
                        }
                    }
                }
                drop(file);
                // A panic-unwinding owner leaves `CLOSE_KEEP`: keep
                // the file (and its unlocked sidecar) for recovery.
                if shared.close.load(Ordering::Acquire) == CLOSE_DELETE {
                    let parts = shared
                        .parts
                        .lock()
                        .map(|parts| parts.clone())
                        .unwrap_or_default();
                    for part in parts {
                        let _ = std::fs::remove_file(part);
                    }
                    let _ = std::fs::remove_file(&writer_path);
                }
            })?;
        Ok(Self {
            tx: Some(tx),
            err_rx,
            writer: Some(writer),
            shared,
            path,
            lease: Some(lease),
            sent: 0,
            captured: 0,
            dead: false,
            #[cfg(test)]
            test_pending: Vec::new(),
            #[cfg(test)]
            test_cursor: 0,
        })
    }

    /// Hands the caller's not-yet-journaled tail (`pending`, drained in
    /// place) to the writer in [`CHUNK_SAMPLES`] pieces, while fewer than
    /// [`QUEUE_DEPTH`] are waiting. Never blocks and never copies more
    /// than it can hand over: under backpressure the unsent tail stays in
    /// `pending`. Returns an error once if the writer thread has gone
    /// away, so the caller can stop claiming the take is protected.
    pub(crate) fn append_pending(&mut self, pending: &mut Vec<f32>) -> Option<String> {
        use std::sync::atomic::Ordering;
        if self.dead {
            return None;
        }
        let tx = self.tx.as_ref()?;
        while !pending.is_empty() && self.shared.in_flight.load(Ordering::Acquire) < QUEUE_DEPTH {
            let n = CHUNK_SAMPLES.min(pending.len());
            let chunk: Vec<f32> = pending.drain(..n).collect();
            self.shared.in_flight.fetch_add(1, Ordering::AcqRel);
            match tx.try_send(Message::Append(chunk)) {
                Ok(()) => self.sent += n,
                Err(mpsc::TrySendError::Full(Message::Append(chunk))) => {
                    self.shared.in_flight.fetch_sub(1, Ordering::AcqRel);
                    pending.splice(0..0, chunk);
                    break;
                }
                Err(mpsc::TrySendError::Disconnected(Message::Append(chunk))) => {
                    self.shared.in_flight.fetch_sub(1, Ordering::AcqRel);
                    pending.splice(0..0, chunk);
                    self.dead = true;
                    self.captured = self.sent + pending.len();
                    return Some("recording journal stopped: the journal writer exited".to_owned());
                }
            }
        }
        self.captured = self.sent + pending.len();
        None
    }

    /// Test shim keeping the old whole-take `sync(&samples)` semantics:
    /// feeds the not-yet-seen tail of `samples` through
    /// [`Self::append_pending`], retaining any backpressured remainder.
    #[cfg(test)]
    pub(crate) fn sync(&mut self, samples: &[f32]) -> Option<String> {
        let from = self.test_cursor.min(samples.len());
        self.test_pending.extend_from_slice(&samples[from..]);
        self.test_cursor = samples.len();
        let mut pending = std::mem::take(&mut self.test_pending);
        let result = self.append_pending(&mut pending);
        self.test_pending = pending;
        result
    }

    /// Interleaved samples the queue has accepted so far.
    #[cfg(test)]
    pub(crate) fn sent(&self) -> usize {
        self.sent
    }

    /// Interleaved samples the queue has accepted so far.
    pub(crate) fn accepted_samples(&self) -> usize {
        self.sent
    }

    /// `(captured, sent, written, patched, durable)` sample counters.
    #[cfg(test)]
    pub(crate) fn progress(&self) -> (usize, usize, u64, u64, u64) {
        (
            self.captured,
            self.sent,
            self.shared.written.load(Ordering::Acquire),
            self.shared.patched.load(Ordering::Acquire),
            self.shared.durable.load(Ordering::Acquire),
        )
    }

    /// Drains one writer failure report, if any. Reported once so the
    /// caller can surface it in the status line instead of losing the
    /// journal silently.
    pub(crate) fn poll_error(&mut self) -> Option<String> {
        self.err_rx.try_recv().ok()
    }

    #[cfg(test)]
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Hands every sample the writer has not accepted yet to it (blocking on
    /// a full queue), then closes the journal and waits for the writer to
    /// finalize the header. The returned handle retains the liveness lock
    /// throughout adoption, re-encoding, or in-session parking.
    ///
    /// Blocks, so only call it where a take stops or is parked — never from
    /// the audio callback. If the writer already failed (disk full, thread
    /// gone) the path is still returned with the error: the file may hold a
    /// partial take and must not be deleted by the caller.
    #[cfg(test)]
    pub(crate) fn finish_keep(mut self, samples: &[f32]) -> FinishedJournal {
        let from = self.test_cursor.min(samples.len());
        let mut pending = std::mem::take(&mut self.test_pending);
        pending.extend_from_slice(&samples[from..]);
        self.finish_keep_inner(&mut pending, None)
    }

    /// Like [`Self::finish_keep`], but gives up after `timeout`: the
    /// writer is detached (it still owns the journal file and finishes
    /// the header in the background under `CLOSE_KEEP`), the take is
    /// reported incomplete with an explanatory error, and the caller
    /// keeps its in-memory samples / parks the take. A stalled storage
    /// device therefore cannot wedge finalization forever.
    pub(crate) fn finish_keep_timeout(
        self,
        pending: &mut Vec<f32>,
        timeout: Duration,
    ) -> FinishedJournal {
        self.finish_keep_inner(pending, Some(Instant::now() + timeout))
    }

    fn parts_snapshot(&self) -> Vec<PathBuf> {
        self.shared
            .parts
            .lock()
            .map(|parts| parts.clone())
            .unwrap_or_default()
    }

    fn finish_keep_inner(
        mut self,
        pending: &mut Vec<f32>,
        deadline: Option<Instant>,
    ) -> FinishedJournal {
        use std::sync::atomic::Ordering;
        self.captured = self.captured.max(self.sent + pending.len());
        let mut error = self.err_rx.try_recv().ok();
        if self.dead {
            error.get_or_insert_with(|| {
                "recording journal stopped: the journal writer exited".to_owned()
            });
        }
        let mut timed_out = false;
        while !pending.is_empty() && !self.dead {
            let Some(tx) = self.tx.as_ref() else {
                break;
            };
            if let Some(deadline) = deadline
                && self.shared.in_flight.load(Ordering::Acquire) >= QUEUE_DEPTH
            {
                // Queue full and a deadline applies: poll instead of the
                // (unstable) send_timeout, mirroring `append_pending`.
                if Instant::now() >= deadline {
                    timed_out = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(1));
                continue;
            }
            let n = CHUNK_SAMPLES.min(pending.len());
            let chunk: Vec<f32> = pending.drain(..n).collect();
            self.shared.in_flight.fetch_add(1, Ordering::AcqRel);
            match tx.try_send(Message::Append(chunk)) {
                Ok(()) => self.sent += n,
                Err(mpsc::TrySendError::Full(Message::Append(chunk))) => {
                    self.shared.in_flight.fetch_sub(1, Ordering::AcqRel);
                    match deadline {
                        Some(deadline) => {
                            pending.splice(0..0, chunk);
                            if Instant::now() >= deadline {
                                timed_out = true;
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(1));
                        }
                        None => {
                            // Unbounded finish: block on the queue.
                            match tx.send(Message::Append(chunk)) {
                                Ok(()) => {
                                    self.shared.in_flight.fetch_add(1, Ordering::AcqRel);
                                    self.sent += n;
                                }
                                Err(_) => {
                                    self.dead = true;
                                    error.get_or_insert_with(|| {
                                        "recording journal stopped: the journal writer exited"
                                            .to_owned()
                                    });
                                    break;
                                }
                            }
                        }
                    }
                }
                Err(mpsc::TrySendError::Disconnected(Message::Append(chunk))) => {
                    self.shared.in_flight.fetch_sub(1, Ordering::AcqRel);
                    pending.splice(0..0, chunk);
                    self.dead = true;
                    error.get_or_insert_with(|| {
                        "recording journal stopped: the journal writer exited".to_owned()
                    });
                }
            }
        }
        self.shared.close.store(CLOSE_KEEP, Ordering::Release);
        self.tx = None;
        if timed_out {
            error.get_or_insert_with(|| {
                "recording journal writer stalled: finalization timed out; \
                 the take was parked and the writer was detached"
                    .to_owned()
            });
            // Detach: the writer keeps finishing the journal (CLOSE_KEEP)
            // in the background; dropping the handle never blocks.
            drop(self.writer.take());
            return FinishedJournal {
                path: self.path.clone(),
                parts: self.parts_snapshot(),
                durable_samples: self.shared.durable.load(Ordering::Acquire),
                complete: false,
                error,
                _lease: self.lease.take(),
            };
        }
        if let Some(writer) = self.writer.take() {
            let stalled = match deadline {
                Some(deadline) => {
                    while !writer.is_finished() && Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    !writer.is_finished()
                }
                None => false,
            };
            if stalled {
                error.get_or_insert_with(|| {
                    "recording journal writer stalled: finalization timed out; \
                     the take was parked and the writer was detached"
                        .to_owned()
                });
                drop(writer);
                return FinishedJournal {
                    path: self.path.clone(),
                    parts: self.parts_snapshot(),
                    durable_samples: self.shared.durable.load(Ordering::Acquire),
                    complete: false,
                    error,
                    _lease: self.lease.take(),
                };
            }
            if writer.join().is_err() {
                error.get_or_insert_with(|| "recording journal writer panicked".to_owned());
            }
        }
        // The writer reports the first I/O failure it hit (if any).
        if let Ok(message) = self.err_rx.try_recv() {
            error.get_or_insert(message);
        }
        let complete = self.shared.durable.load(Ordering::Acquire) == self.captured as u64
            && self.sent == self.captured
            && !self.dead
            && error.is_none();
        FinishedJournal {
            path: self.path.clone(),
            parts: self.parts_snapshot(),
            durable_samples: self.shared.durable.load(Ordering::Acquire),
            complete,
            error,
            _lease: self.lease.take(),
        }
    }

    /// Keeps the queue's recoverable prefix without waiting on the writer.
    /// The caller retains the complete in-memory samples and the lease.
    pub(crate) fn keep_queued(mut self) -> FinishedJournal {
        self.shared.close.store(CLOSE_KEEP, Ordering::Release);
        self.tx = None;
        self.writer.take();
        FinishedJournal {
            path: self.path.clone(),
            parts: self.parts_snapshot(),
            durable_samples: self.shared.durable.load(Ordering::Acquire),
            complete: false,
            error: self.err_rx.try_recv().ok(),
            _lease: self.lease.take(),
        }
    }

    /// Finishes the journal, keeping the file (tests and recovery checks).
    #[cfg(test)]
    fn close_keep(mut self) -> PathBuf {
        let mut pending = std::mem::take(&mut self.test_pending);
        self.finish_keep_inner(&mut pending, None).path
    }
}

impl Drop for TakeJournal {
    fn drop(&mut self) {
        // A panic is a crash: keep the journal for the next launch.
        let mode = if self.tx.is_none() {
            return;
        } else if std::thread::panicking() {
            CLOSE_KEEP
        } else {
            CLOSE_DELETE
        };
        self.shared
            .close
            .store(mode, std::sync::atomic::Ordering::Release);
        // Closing the channel ends the writer once it has drained; it then
        // finalizes and (for a delete) removes the file and sidecar itself.
        // Not joined: a stalled disk must not block the UI or shutdown.
        self.tx = None;
        drop(self.writer.take());
    }
}

/// Repairs a journal WAV left by a crash and returns how many whole
/// frames it holds afterwards.
///
/// The writer patches sizes on every append, but a crash can still land
/// between a sample write and the header patch (or before the first patch,
/// when the header says 0 frames although sample bytes are on disk). The
/// RIFF chunks are walked rather than assuming a 44-byte header: `fmt `
/// gives the frame size (`block_align`, so the journal's layout is read,
/// not assumed), optional chunks such as `fact` are skipped, and the
/// `data` size is recomputed from the file length. A trailing partial
/// frame (torn last write) is cut off, both sizes are rewritten and the
/// file is synced. Only the chunk headers are read, never the audio, so
/// hour-long journals repair instantly.
///
/// `Ok(0)` means the file genuinely holds no audio. Any I/O or format
/// problem is an `Err`: the caller must then leave the file alone rather
/// than treat "could not read" as "empty" and delete a recording.
fn repair_wav_header_from_file_len(path: &Path) -> std::io::Result<u64> {
    let invalid =
        |what: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, what.to_owned());
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)?;
    let file_len = file.metadata()?.len();
    let mut riff = [0_u8; 12];
    file.read_exact(&mut riff)?;
    if &riff[..4] != b"RIFF" || &riff[8..12] != b"WAVE" {
        return Err(invalid("not a RIFF/WAVE file"));
    }
    let mut block_align: Option<u64> = None;
    let mut pos = 12_u64;
    while pos + 8 <= file_len {
        let mut header = [0_u8; 8];
        file.seek(SeekFrom::Start(pos))?;
        file.read_exact(&mut header)?;
        let id = &header[..4];
        let size = u64::from(u32::from_le_bytes(
            header[4..8].try_into().expect("4 bytes"),
        ));
        let body = pos + 8;
        if id == b"fmt " {
            if size < 16 || body + 16 > file_len {
                return Err(invalid("truncated fmt chunk"));
            }
            let mut fmt = [0_u8; 16];
            file.read_exact(&mut fmt)?;
            let align = u64::from(u16::from_le_bytes([fmt[12], fmt[13]]));
            if align == 0 {
                return Err(invalid("fmt chunk has zero block_align"));
            }
            block_align = Some(align);
        } else if id == b"data" {
            let align = block_align.ok_or_else(|| invalid("data chunk before fmt chunk"))?;
            // The data chunk is always last in a journal: everything up to
            // the end of the file is audio, whatever the header claims.
            let available = file_len - body;
            let max_bytes = u64::from(u32::MAX) - (body - 8);
            let frames = available.min(max_bytes) / align;
            let data_bytes = frames * align;
            if data_bytes < available && available <= max_bytes {
                // Drop a torn trailing partial frame.
                file.set_len(body + data_bytes)?;
            }
            let riff_size = (body + data_bytes - 8) as u32;
            if size != data_bytes
                || u64::from(u32::from_le_bytes(riff[4..8].try_into().expect("4 bytes")))
                    != u64::from(riff_size)
            {
                file.seek(SeekFrom::Start(pos + 4))?;
                file.write_all(&(data_bytes as u32).to_le_bytes())?;
                file.seek(SeekFrom::Start(4))?;
                file.write_all(&riff_size.to_le_bytes())?;
            }
            file.sync_all()?;
            return Ok(frames);
        }
        pos = body + size + (size % 2);
    }
    // Header written but no data chunk yet: nothing was recorded.
    if block_align.is_some() {
        Ok(0)
    } else {
        Err(invalid("no fmt chunk"))
    }
}

/// Moves journals left by a crashed session from `journal` to `recovered`
/// and returns the recovered files. A journal whose `.lock` sidecar is
/// held by a live process is left alone; an unlocked journal is repaired
/// (torn headers included) and moved, or deleted when it holds no audio.
pub(crate) fn recover_orphans(journal: &Path, recovered: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(journal) else {
        return Vec::new();
    };
    let entries: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    let mut moved = Vec::new();
    // Transaction manifests first: a published take whose placement never
    // reached a persisted project still sits in the project Recordings
    // folder, outside this directory. Move it (with its manifest as a
    // placement sidecar) into Recovered Takes.
    for manifest_path in entries.iter().filter(|path| is_manifest_path(path)) {
        let Some(manifest) = read_manifest(manifest_path) else {
            continue;
        };
        if !manifest.published_path.exists() {
            // Nothing left to recover; the journal (if any) is handled by
            // the loop below.
            let _ = std::fs::remove_file(manifest_path);
            continue;
        }
        let journal_path = journal_path_for_manifest(manifest_path);
        if journal_path.exists() && journal_lock(&journal_path).is_none() {
            continue; // a live session owns this take
        }
        let Some(name) = manifest
            .published_path
            .file_name()
            .and_then(|name| name.to_str())
        else {
            continue;
        };
        if let Ok(target) =
            daw_core::file_io::move_file_unique(&manifest.published_path, recovered, name)
        {
            if let Ok(bytes) = std::fs::read(manifest_path) {
                let _ = daw_core::file_io::write_atomically(
                    &target.path.with_extension("manifest.json"),
                    &bytes,
                    true,
                );
            }
            let _ = std::fs::remove_file(manifest_path);
            if journal_path.exists() {
                let _ = std::fs::remove_file(&journal_path);
                let _ = std::fs::remove_file(journal_path.with_extension("lock"));
            }
            moved.push(target.path);
        }
    }
    for path in &entries {
        if path.extension().is_none_or(|ext| ext != "wav") {
            continue;
        }
        let path = path.as_path();
        // Liveness by OS lock (see `journal_lock`): a sidecar we cannot
        // lock belongs to a running OverDAW — or to another OverDAW that is
        // recovering this very journal right now. The lock is always taken
        // (created if a crash left none), so two recovering instances can
        // never both publish the same take. It is held until this journal
        // is fully handled.
        let Some(_probe_lock) = journal_lock(path) else {
            continue;
        };
        if !path.exists() {
            // Another instance finished it while we waited for the lock.
            continue;
        }
        let frames = match repair_wav_header_from_file_len(path) {
            Ok(frames) => frames,
            // Unreadable or damaged beyond repair: never delete what might
            // be someone's take; leave it for a manual look.
            Err(_) => continue,
        };
        if frames == 0 {
            let _ = std::fs::remove_file(path);
            continue;
        }
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        // Atomic no-clobber publication (never replaces an earlier
        // recovered take, even against a concurrent writer); the journal
        // is removed only once the recovered copy is in place.
        if let Ok(target) = daw_core::file_io::move_file_unique(path, recovered, name) {
            moved.push(target.path);
        }
    }
    moved.sort();
    moved
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(path: &Path) -> Vec<f32> {
        hound::WavReader::open(path)
            .unwrap()
            .into_samples::<f32>()
            .map(Result::unwrap)
            .collect()
    }

    #[test]
    fn finished_journal_excludes_recovery_until_its_owner_releases_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut journal = TakeJournal::start(dir.path(), "Parked", 8_000).unwrap();
        let path = journal.path().to_path_buf();
        let take: Vec<f32> = (0..3 * CHUNK_SAMPLES + 18)
            .map(|i| i as f32 * 0.001)
            .collect();
        // Only part of the take is queued; finish_keep must hand over the
        // rest and wait for the final header before handing back ownership.
        assert!(journal.sync(&take[..CHUNK_SAMPLES]).is_none());
        let finished = journal.finish_keep(&take);
        assert!(finished.error.is_none(), "{:?}", finished.error);
        assert!(finished.complete, "every sample reached the file");
        assert_eq!(read(&finished.path), take);
        let recovered = dir.path().join("recovered");
        std::thread::scope(|scope| {
            assert!(
                scope
                    .spawn(|| recover_orphans(dir.path(), &recovered))
                    .join()
                    .unwrap()
                    .is_empty()
            );
        });
        assert!(path.exists());
        drop(finished);
        let files = recover_orphans(dir.path(), &recovered);
        assert_eq!(files.len(), 1);
        assert_eq!(read(&files[0]), take);
        assert!(!path.with_extension("lock").exists());
    }

    #[test]
    fn finish_keep_keeps_a_partial_journal_when_the_writer_died() {
        let dir = tempfile::tempdir().unwrap();
        let (journal, rx) = stalled_journal(dir.path());
        drop(rx);
        let finished = journal.finish_keep(&[0.5; 64]);
        assert!(!finished.complete);
        assert!(
            finished
                .error
                .as_deref()
                .is_some_and(|e| e.contains("journal")),
            "{:?}",
            finished.error
        );
    }

    #[test]
    fn finish_keep_timeout_detaches_instead_of_blocking_on_a_stalled_writer() {
        let dir = tempfile::tempdir().unwrap();
        let (mut journal, _rx) = stalled_journal(dir.path());
        // Fill the queue so the next send blocks, then finish with a
        // short deadline: must give up, detach, and report incomplete.
        let take: Vec<f32> = (0..(QUEUE_DEPTH + 2) * CHUNK_SAMPLES)
            .map(|i| i as f32)
            .collect();
        assert!(journal.sync(&take).is_none());
        let mut pending = std::mem::take(&mut journal.test_pending);
        let finished = journal.finish_keep_timeout(&mut pending, Duration::from_millis(50));
        assert!(!finished.complete);
        assert!(
            finished
                .error
                .as_deref()
                .is_some_and(|e| e.contains("timed out")),
            "{:?}",
            finished.error
        );
    }

    #[test]
    fn journal_mirrors_the_growing_take_and_deletes_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let mut journal = TakeJournal::start(dir.path(), "Vox: lead", 48_000).unwrap();
        let path = journal.path().to_path_buf();
        assert!(
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("Vox_ lead ")
        );
        let mut take = vec![0.1_f32, -0.1];
        journal.sync(&take);
        take.extend_from_slice(&[0.2, -0.2, 0.3, -0.3]);
        journal.sync(&take);
        journal.sync(&take); // nothing new
        let kept = journal.close_keep();
        assert_eq!(read(&kept), take);

        let journal = TakeJournal::start(dir.path(), "Gtr", 48_000).unwrap();
        let path = journal.path().to_path_buf();
        assert!(path.exists());
        drop(journal);
        // Deletion happens on the writer thread (drop never blocks).
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while path.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!path.exists(), "a finished take's journal is deleted");
    }

    #[test]
    fn header_is_valid_mid_recording_so_a_crash_keeps_audio() {
        let dir = tempfile::tempdir().unwrap();
        let mut journal = TakeJournal::start(dir.path(), "Take", 8_000).unwrap();
        let path = journal.path().to_path_buf();
        // The header is patched on every append, so even a crash inside
        // the first append window leaves a playable file.
        let first: Vec<f32> = (0..1_000).map(|i| (i as f32 / 1_000.0) - 0.5).collect();
        journal.sync(&first);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let frames = hound::WavReader::open(&path)
                .map(|reader| u64::from(reader.duration()))
                .unwrap_or(0);
            if frames as usize * 2 >= first.len() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "header never became valid"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        std::mem::forget(journal);
    }

    #[test]
    fn repair_restores_zeroed_data_size_from_file_length() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("torn.wav");
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 8_000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut writer = hound::WavWriter::create(&path, spec).unwrap();
        for i in 0..4800 {
            writer.write_sample(i as f32 * 0.001).unwrap();
        }
        writer.finalize().unwrap();
        // Simulate a crash before the first flush rewrote the sizes.
        let mut bytes = std::fs::read(&path).unwrap();
        assert!(bytes.len() > 44);
        let data_at = bytes
            .windows(8)
            .position(|window| &window[..4] == b"data")
            .expect("data chunk");
        bytes[data_at + 4..data_at + 8].copy_from_slice(&0_u32.to_le_bytes());
        bytes[4..8].copy_from_slice(&36_u32.to_le_bytes());
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(
            hound::WavReader::open(&path).unwrap().duration(),
            0,
            "torn header reads as empty before repair"
        );
        assert_eq!(repair_wav_header_from_file_len(&path).unwrap(), 2400);
        assert_eq!(hound::WavReader::open(&path).unwrap().duration(), 2400);
    }

    #[test]
    fn manifest_reconciles_a_published_take_into_recovered_takes() {
        // Crash window: the WAV was published into the project Recordings
        // folder but placement never reached a persisted project. The
        // manifest (still in the journal dir) must rescue the published
        // file, with its placement metadata, into Recovered Takes.
        let dir = tempfile::tempdir().unwrap();
        let journal_dir = dir.path().join("journal");
        let recovered = dir.path().join("recovered");
        let recordings = dir.path().join("Recordings");
        std::fs::create_dir_all(&journal_dir).unwrap();
        std::fs::create_dir_all(&recordings).unwrap();
        let published = recordings.join("Vox 123.wav");
        {
            let spec = hound::WavSpec {
                channels: 2,
                sample_rate: 8_000,
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            };
            let mut writer = hound::WavWriter::create(&published, spec).unwrap();
            for sample in [0.5_f32, 0.5, 0.25, 0.25] {
                writer.write_sample(sample).unwrap();
            }
            writer.finalize().unwrap();
        }
        let journal_path = journal_dir.join("Vox 999-1-0.wav");
        let manifest = RecordingManifest {
            published_path: published.clone(),
            track_id: 42,
            start_tick: 1920,
            sample_rate: 8_000,
            loop_span: Some((0, 3840)),
            take_offsets: vec![0.0],
            project_path: None,
            parts: Vec::new(),
        };
        write_manifest(&journal_path, &manifest).unwrap();

        let moved = recover_orphans(&journal_dir, &recovered);
        assert_eq!(moved.len(), 1);
        assert_eq!(read(&moved[0]), vec![0.5, 0.5, 0.25, 0.25]);
        assert!(!published.exists(), "published file moved, not copied");
        assert!(
            !manifest_path_for(&journal_path).exists(),
            "consumed manifest removed from the journal dir"
        );
        let sidecar = moved[0].with_extension("manifest.json");
        let recovered_manifest = read_manifest(&sidecar).expect("placement sidecar survives");
        assert_eq!(recovered_manifest.track_id, 42);
        assert_eq!(recovered_manifest.start_tick, 1920);
    }

    #[test]
    fn recovery_moves_old_journals_and_skips_live_or_empty_ones() {
        let dir = tempfile::tempdir().unwrap();
        let journal_dir = dir.path().join("journal");
        let recovered = dir.path().join("recovered");
        let mut crashed = TakeJournal::start(&journal_dir, "Crashed", 8_000).unwrap();
        crashed.sync(&[0.5, 0.5, 0.25, 0.25]);
        let crashed = crashed.close_keep();
        let empty = TakeJournal::start(&journal_dir, "Empty", 8_000)
            .unwrap()
            .close_keep();
        std::fs::write(journal_dir.join("notes.txt"), b"x").unwrap();
        // A journal still held by a live session (OS lock) is skipped
        // even though it is brand new.
        let mut live = TakeJournal::start(&journal_dir, "Live", 8_000).unwrap();
        live.sync(&[0.75, 0.75]);
        let live_path = live.path().to_path_buf();

        let moved = recover_orphans(&journal_dir, &recovered);
        assert_eq!(moved.len(), 1);
        assert_eq!(moved[0].file_name(), crashed.file_name());
        assert_eq!(read(&moved[0]), vec![0.5, 0.5, 0.25, 0.25]);
        assert!(
            !crashed.exists() && !empty.exists(),
            "empty journal deleted"
        );
        assert!(live_path.exists(), "live (locked) journal left alone");
        assert!(journal_dir.join("notes.txt").exists());
        drop(live);
    }

    /// Writes what a killed process leaves behind: a journal header whose
    /// sizes were never patched (crash before the first header update),
    /// `frames` stereo float frames, then `torn` bytes of a partial frame.
    fn crashed_journal(path: &Path, frames: usize, torn: usize) -> Vec<f32> {
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 8_000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let samples: Vec<f32> = (0..frames * 2).map(|i| i as f32 * 0.001).collect();
        let mut writer = hound::WavWriter::create(path, spec).unwrap();
        for sample in &samples {
            writer.write_sample(*sample).unwrap();
        }
        writer.finalize().unwrap();
        let mut bytes = std::fs::read(path).unwrap();
        let data_at = bytes
            .windows(4)
            .position(|window| window == b"data")
            .unwrap();
        bytes[data_at + 4..data_at + 8].copy_from_slice(&0_u32.to_le_bytes());
        bytes[4..8].copy_from_slice(&((data_at + 8 - 8) as u32).to_le_bytes());
        bytes.extend(std::iter::repeat_n(0xAB_u8, torn));
        std::fs::write(path, &bytes).unwrap();
        samples
    }

    #[test]
    fn crash_right_after_recording_starts_is_recovered_not_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let journal_dir = dir.path().join("journal");
        let recovered = dir.path().join("recovered");
        std::fs::create_dir_all(&journal_dir).unwrap();
        // A few frames, header still at 0, and a torn last write.
        let path = journal_dir.join("Vox 1-999.wav");
        let samples = crashed_journal(&path, 37, 5);
        let torn_len = std::fs::metadata(&path).unwrap().len();
        // The dead process's unlocked sidecar is left behind too.
        std::fs::write(path.with_extension("lock"), b"").unwrap();
        let moved = recover_orphans(&journal_dir, &recovered);
        assert_eq!(moved.len(), 1, "a 0-frame header with audio is kept");
        assert_eq!(read(&moved[0]), samples, "every whole frame survives");
        assert!(!path.with_extension("lock").exists());
        assert_eq!(
            std::fs::metadata(&moved[0]).unwrap().len(),
            torn_len - 5,
            "the torn partial frame is cut off"
        );
        // Re-repairing a repaired file changes nothing.
        assert_eq!(repair_wav_header_from_file_len(&moved[0]).unwrap(), 37);
    }

    #[test]
    fn repair_handles_extra_chunks_and_partial_frames() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fact.wav");
        // Hand-built: RIFF, 16-byte PCM fmt (stereo i16, block_align 4),
        // a `fact` chunk, then data with 3 frames + 2 torn bytes and a
        // stale declared size of 4.
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&0_u32.to_le_bytes());
        bytes.extend_from_slice(b"WAVE");
        bytes.extend_from_slice(b"fmt ");
        bytes.extend_from_slice(&16_u32.to_le_bytes());
        bytes.extend_from_slice(&1_u16.to_le_bytes()); // PCM
        bytes.extend_from_slice(&2_u16.to_le_bytes()); // channels
        bytes.extend_from_slice(&8_000_u32.to_le_bytes());
        bytes.extend_from_slice(&32_000_u32.to_le_bytes());
        bytes.extend_from_slice(&4_u16.to_le_bytes()); // block_align
        bytes.extend_from_slice(&16_u16.to_le_bytes());
        bytes.extend_from_slice(b"fact");
        bytes.extend_from_slice(&4_u32.to_le_bytes());
        bytes.extend_from_slice(&3_u32.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&4_u32.to_le_bytes());
        for v in [1_i16, -1, 2, -2, 3, -3] {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        bytes.extend_from_slice(&[9, 9]);
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(repair_wav_header_from_file_len(&path).unwrap(), 3);
        let reader = hound::WavReader::open(&path).unwrap();
        assert_eq!(reader.duration(), 3);
        let decoded: Vec<i16> = reader.into_samples().map(Result::unwrap).collect();
        assert_eq!(decoded, vec![1, -1, 2, -2, 3, -3]);
        assert_eq!(
            std::fs::metadata(&path).unwrap().len(),
            bytes.len() as u64 - 2
        );
    }

    #[test]
    fn unreadable_journals_are_left_alone_and_empty_ones_removed() {
        let dir = tempfile::tempdir().unwrap();
        let journal_dir = dir.path().join("journal");
        let recovered = dir.path().join("recovered");
        std::fs::create_dir_all(&journal_dir).unwrap();
        // Not a WAV we understand: must never be deleted as "empty".
        let garbage = journal_dir.join("Odd 1-1.wav");
        std::fs::write(&garbage, b"RIFX....not a wave file at all").unwrap();
        // Header only, no audio ever written: safe to drop.
        let empty = journal_dir.join("Empty 1-1.wav");
        crashed_journal(&empty, 0, 0);
        assert!(recover_orphans(&journal_dir, &recovered).is_empty());
        assert!(garbage.exists(), "unknown content kept for a manual look");
        assert!(!empty.exists());
    }

    #[test]
    fn recovered_takes_never_overwrite_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let journal_dir = dir.path().join("journal");
        let recovered = dir.path().join("recovered");
        std::fs::create_dir_all(&journal_dir).unwrap();
        std::fs::create_dir_all(&recovered).unwrap();
        let name = "Gtr 1-7.wav";
        std::fs::write(recovered.join(name), b"earlier recovery").unwrap();
        let samples = crashed_journal(&journal_dir.join(name), 10, 0);
        let moved = recover_orphans(&journal_dir, &recovered);
        assert_eq!(moved, vec![recovered.join("Gtr 1-7 (2).wav")]);
        assert_eq!(read(&moved[0]), samples);
        assert_eq!(
            std::fs::read(recovered.join(name)).unwrap(),
            b"earlier recovery"
        );
    }

    /// A journal whose "writer" is the test: nothing drains the queue
    /// until the test receives from `rx`.
    fn stalled_journal(dir: &Path) -> (TakeJournal, mpsc::Receiver<Message>) {
        let (tx, rx) = mpsc::sync_channel::<Message>(QUEUE_DEPTH);
        let (_err_tx, err_rx) = mpsc::channel::<String>();
        let journal = TakeJournal {
            tx: Some(tx),
            err_rx,
            writer: None,
            shared: std::sync::Arc::new(Shared::default()),
            path: dir.join("q.wav"),
            lease: None,
            sent: 0,
            captured: 0,
            dead: false,
            test_pending: Vec::new(),
            test_cursor: 0,
        };
        (journal, rx)
    }

    #[test]
    fn slow_disk_backpressure_is_byte_bounded_and_loses_nothing() {
        use std::sync::atomic::Ordering;
        let dir = tempfile::tempdir().unwrap();
        let (mut journal, rx) = stalled_journal(dir.path());
        // An hour-long backlog worth 40 chunks arrives at once: only
        // QUEUE_DEPTH chunks are copied and queued (≤ 4 MiB), the rest
        // stays pending in the take.
        let take: Vec<f32> = (0..40 * CHUNK_SAMPLES).map(|i| i as f32).collect();
        assert!(journal.sync(&take).is_none());
        assert_eq!(journal.sent(), QUEUE_DEPTH * CHUNK_SAMPLES);
        assert_eq!(
            journal.shared.in_flight.load(Ordering::Acquire),
            QUEUE_DEPTH
        );
        // A full queue is not an error and copies nothing new.
        assert!(journal.sync(&take).is_none());
        assert_eq!(journal.sent(), QUEUE_DEPTH * CHUNK_SAMPLES);
        // The writer catches up by 3 chunks: exactly 3 more go out.
        for _ in 0..3 {
            let Ok(Message::Append(chunk)) = rx.recv() else {
                panic!("append expected")
            };
            assert_eq!(chunk.len(), CHUNK_SAMPLES);
            journal.shared.in_flight.fetch_sub(1, Ordering::AcqRel);
        }
        assert!(journal.sync(&take).is_none());
        assert_eq!(journal.sent(), (QUEUE_DEPTH + 3) * CHUNK_SAMPLES);
        // Everything eventually arrives, in order.
        let mut received = 3 * CHUNK_SAMPLES;
        while received < take.len() {
            while let Ok(Message::Append(chunk)) = rx.try_recv() {
                assert_eq!(chunk[0], received as f32, "in order, no gap");
                received += chunk.len();
                journal.shared.in_flight.fetch_sub(1, Ordering::AcqRel);
            }
            assert!(journal.sync(&take).is_none());
        }
        assert_eq!(journal.sent(), take.len());
        // Writer gone: reported once, nothing claims to be sent.
        drop(rx);
        let mut more = take.clone();
        more.push(1.0);
        assert!(journal.sync(&more).is_some());
        assert!(journal.sync(&more).is_none(), "reported once");
    }

    #[test]
    fn written_and_durable_counters_track_the_writer() {
        let dir = tempfile::tempdir().unwrap();
        let mut journal = TakeJournal::start(dir.path(), "Take", 8_000).unwrap();
        let take = vec![0.25_f32; 3 * CHUNK_SAMPLES + 10];
        assert!(journal.sync(&take).is_none());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while journal.progress().4 < take.len() as u64 {
            assert!(
                std::time::Instant::now() < deadline,
                "writer never caught up"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let (captured, queued, written, patched, durable) = journal.progress();
        assert_eq!(captured, take.len());
        assert_eq!(queued, captured);
        assert_eq!(written, take.len() as u64);
        assert_eq!(patched, written, "every written sample is header-covered");
        assert_eq!(durable, patched, "the idle writer synchronized the take");
        let path = journal.close_keep();
        assert_eq!(read(&path).len(), take.len());
    }

    #[test]
    fn dropping_a_journal_never_waits_for_a_stalled_writer() {
        let dir = tempfile::tempdir().unwrap();
        let (journal, rx) = stalled_journal(dir.path());
        // The test holds the receiver (a writer stuck on a dead disk);
        // dropping the journal must still return at once.
        let started = std::time::Instant::now();
        drop(journal);
        assert!(started.elapsed() < std::time::Duration::from_millis(100));
        drop(rx);
        // A real journal dropped mid-take removes its file on its own.
        let mut journal = TakeJournal::start(dir.path(), "Gone", 8_000).unwrap();
        journal.sync(&vec![0.5; 4 * CHUNK_SAMPLES]);
        let path = journal.path().to_path_buf();
        drop(journal);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while path.exists() || path.with_extension("lock").exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "journal not cleaned up"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn writer_failure_is_reported_through_the_take() {
        let dir = tempfile::tempdir().unwrap();
        let (mut journal, rx) = stalled_journal(dir.path());
        // The writer thread dies (disk failure / panic): its receiver goes.
        drop(rx);
        let error = journal.sync(&[0.5, 0.5]);
        assert!(
            error.as_deref().is_some_and(|e| e.contains("journal")),
            "{error:?}"
        );
    }

    #[test]
    fn concurrent_recovery_publishes_every_take_exactly_once() {
        let dir = tempfile::tempdir().unwrap();
        let journal_dir = dir.path().join("journal");
        let recovered = dir.path().join("recovered");
        std::fs::create_dir_all(&journal_dir).unwrap();
        let mut expected = Vec::new();
        for i in 0..12 {
            // Four recoverers race over the same journals.
            let path = journal_dir.join(format!("Vox {i}-1.wav"));
            expected.push(crashed_journal(&path, 3 + i, 0));
        }
        let workers: Vec<_> = (0..4)
            .map(|_| {
                let (j, r) = (journal_dir.clone(), recovered.clone());
                std::thread::spawn(move || recover_orphans(&j, &r))
            })
            .collect();
        let mut moved: Vec<PathBuf> = workers
            .into_iter()
            .flat_map(|w| w.join().unwrap())
            .collect();
        moved.sort();
        assert_eq!(moved.len(), 12, "each journal recovered once: {moved:?}");
        let mut lengths: Vec<usize> = moved.iter().map(|p| read(p).len()).collect();
        lengths.sort_unstable();
        let mut want: Vec<usize> = expected.iter().map(Vec::len).collect();
        want.sort_unstable();
        assert_eq!(lengths, want, "no take lost or duplicated");
        let leftovers: Vec<_> = std::fs::read_dir(&journal_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert!(
            leftovers.is_empty(),
            "journals and locks cleaned: {leftovers:?}"
        );
    }
}
````

### FILE `crates/daw-ui/src/audio_settings.rs` (606 lines, 30.0 KB)

````rust
use std::sync::atomic::Ordering;

use daw_engine::{
    list_available_hosts, list_input_devices, list_midi_input_ports, list_output_devices,
};
use eframe::egui;

use crate::DawApp;

impl DawApp {
    pub(crate) fn draw_audio_settings(&mut self, ctx: &egui::Context, ui_time: f64) {
        if !self.show_audio_settings {
            return;
        }
        let mut open = self.show_audio_settings;
        // Escape closes the settings window (it owns Escape while open, so the
        // recording-cancel route in `handle_keyboard_input` yields to it) —
        // unless a popup/dropdown or text field owns Escape this frame.
        if crate::modal_focus::escape_closes_dialog(self, ctx) {
            open = false;
        }
        crate::modal_focus::claim_modal_keyboard(ctx);
        // Opens under its toolbar button (top right), clear of the menu, transport, and
        // inspector; it can still be dragged anywhere.
        let content = ctx.content_rect();
        egui::Window::new("Audio & MIDI Settings")
            .open(&mut open)
            .pivot(egui::Align2::RIGHT_TOP)
            .default_pos(egui::pos2(content.right() - 12.0, content.top() + 40.0))
            .collapsible(false)
            .default_width(390.0)
            .max_height((content.height() - 70.0).max(300.0))
            .show(ctx, |ui| {
            egui::ScrollArea::vertical()
                .max_height((content.height() - 160.0).max(180.0))
                .show(ui, |ui| {
                ui.label(crate::theme::heading("Audio output"));
                if self.available_hosts.len() > 1 {
                    let mut picked = self.selected_host_id;
                    ui.horizontal(|ui| {
                        crate::theme::caption_fixed(ui, "Backend");
                        crate::theme::Dropdown::new(
                            "Backend",
                            picked.map_or("System default", |id| id.name()),
                        )
                        .width(260.0)
                        .show(ui, |ui| {
                            for host in &self.available_hosts {
                                if ui
                                    .selectable_value(&mut picked, Some(host.id), host.name)
                                    .clicked()
                                {
                                    ui.close();
                                }
                            }
                        });
                    });
                    if picked != self.selected_host_id {
                        self.start_audio_device(picked, None);
                    }
                }

                let mut picked_device = self.selected_device.clone();
                ui.horizontal(|ui| {
                    crate::theme::caption_fixed(ui, "Output");
                    crate::theme::Dropdown::new(
                        "Output device",
                        picked_device.as_deref().unwrap_or("System default"),
                    )
                    .width(260.0)
                    .show(ui, |ui| {
                        if ui
                            .selectable_value(&mut picked_device, None, "System default")
                            .clicked()
                        {
                            ui.close();
                        }
                        for device in &self.available_devices {
                            if ui
                                .selectable_value(&mut picked_device, Some(device.name.clone()), &device.name)
                                .clicked()
                            {
                                ui.close();
                            }
                        }
                    });
                });
                if picked_device != self.selected_device {
                    self.start_audio_device(self.selected_host_id, picked_device.as_deref());
                }

                // Cached per (host, device): enumerating CPAL capabilities
                // every frame the window is open is wasteful.
                let caps = match &self.caps_cache {
                    Some((host_id, device, caps))
                        if *host_id == self.selected_host_id
                            && *device == self.selected_device =>
                    {
                        caps.clone()
                    }
                    _ => {
                        let caps = daw_engine::query_output_capabilities(
                            self.selected_host_id,
                            self.selected_device.as_deref(),
                        );
                        self.caps_cache = Some((
                            self.selected_host_id,
                            self.selected_device.clone(),
                            caps.clone(),
                        ));
                        caps
                    }
                };
                let mut picked_rate = self.output_sample_rate;
                ui.horizontal(|ui| {
                    crate::theme::caption_fixed(ui, "Sample rate");
                    crate::theme::Dropdown::new(
                        "Output sample rate",
                        picked_rate
                            .map_or_else(|| "Device default".to_owned(), |rate| format!("{rate} Hz")),
                    )
                    .width(260.0)
                    .show(ui, |ui| {
                        if ui
                            .selectable_value(&mut picked_rate, None, "Device default")
                            .clicked()
                        {
                            ui.close();
                        }
                        for rate in &caps.supported_rates {
                            if ui
                                .selectable_value(&mut picked_rate, Some(*rate), format!("{rate} Hz"))
                                .clicked()
                            {
                                ui.close();
                            }
                        }
                    });
                });
                if picked_rate != self.output_sample_rate {
                    self.output_sample_rate = picked_rate;
                    self.save_settings();
                    let device = self.selected_device.clone();
                    self.start_audio_device(self.selected_host_id, device.as_deref());
                }
                let effective_rate = self
                    .audio_host
                    .as_ref()
                    .map_or(picked_rate.unwrap_or(48_000), |host| host.sample_rate);
                let buffer_label = |frames: u32| {
                    format!(
                        "{frames} samples ({:.1} ms)",
                        frames as f32 * 1000.0 / effective_rate as f32
                    )
                };
                let mut picked_buffer = self.output_buffer_size;
                ui.horizontal(|ui| {
                    crate::theme::caption_fixed(ui, "Buffer size");
                    crate::theme::Dropdown::new(
                        "Output buffer size",
                        picked_buffer.map_or_else(
                            || "Driver default".to_owned(),
                            buffer_label,
                        ),
                    )
                    .width(260.0)
                    .show(ui, |ui| {
                        if ui
                            .selectable_value(&mut picked_buffer, None, "Driver default")
                            .clicked()
                        {
                            ui.close();
                        }
                        for frames in [64_u32, 128, 256, 512, 1024, 2048] {
                            if caps.min_buffer_size.is_some_and(|min| frames < min)
                                || caps.max_buffer_size.is_some_and(|max| frames > max)
                            {
                                continue;
                            }
                            if ui
                                .selectable_value(
                                    &mut picked_buffer,
                                    Some(frames),
                                    buffer_label(frames),
                                )
                                .clicked()
                            {
                                ui.close();
                            }
                        }
                    });
                });
                if picked_buffer != self.output_buffer_size {
                    self.output_buffer_size = picked_buffer;
                    self.save_settings();
                    let device = self.selected_device.clone();
                    self.start_audio_device(self.selected_host_id, device.as_deref());
                }

                ui.horizontal(|ui| {
                    if ui.add(crate::theme::Button::new("Refresh").small().tooltip("Look for new audio and MIDI devices")).clicked() {
                        self.caps_cache = None;
                        self.available_hosts = list_available_hosts();
                        self.available_devices = list_output_devices(self.selected_host_id).unwrap_or_default();
                        self.recording.available_inputs = list_input_devices(self.selected_host_id).unwrap_or_default();
                        match list_midi_input_ports() {
                            Ok(ports) => { self.midi.available_ports = ports; self.midi.error = None; }
                            Err(err) => self.midi.error = Some(err.to_string()),
                        }
                        if let Ok(ports) = daw_engine::list_midi_output_ports() {
                            self.available_midi_output_ports = ports;
                        }
                    }
                    if ui.add(crate::theme::Button::new("Reconnect").small().tooltip("Restart the audio output")).clicked() {
                        let device = self.selected_device.clone();
                        self.start_audio_device(self.selected_host_id, device.as_deref());
                    }
                    if ui.add(crate::theme::Button::new("Release All Notes").small().tooltip("Silence stuck notes (Esc)")).clicked() {
                        self.panic_all_notes();
                    }
                });
                if let Some(err) = &self.audio_error {
                    ui.colored_label(ui.visuals().error_fg_color, err);
                }
                if let Some(host) = &self.audio_host {
                    ui.label(format!("{} Hz · {} channels · {}", host.sample_rate, host.channels, host.host_id.name()));
                }
                if let Some(note) = &self.audio_backend_note {
                    ui.label(
                        egui::RichText::new(note.as_str())
                            .size(12.0)
                            .color(crate::theme::palette::TEXT_MUTED),
                    );
                }

                ui.separator();
                ui.label(crate::theme::heading("Audio input"));
                if !self.recording.inputs_listed {
                    let host_id = self.audio_host.as_ref().map(|host| host.host_id).or(self.selected_host_id);
                    self.recording.available_inputs = list_input_devices(host_id).unwrap_or_default();
                    self.recording.inputs_listed = true;
                }
                let mut picked_input = self.recording.input_device.clone();
                // Switching devices mid-take would splice two streams into one file.
                let recording_audio = self.is_recording_audio();
                ui.horizontal(|ui| {
                    crate::theme::caption_fixed(ui, "Input");
                    ui.add_enabled_ui(!recording_audio, |ui| {
                    crate::theme::Dropdown::new(
                        "Input device",
                        picked_input.as_deref().unwrap_or("System default"),
                    )
                    .width(260.0)
                    .show(ui, |ui| {
                        if ui
                            .selectable_value(&mut picked_input, None, "System default")
                            .clicked()
                        {
                            ui.close();
                        }
                        for device in &self.recording.available_inputs {
                            if ui
                                .selectable_value(&mut picked_input, Some(device.name.clone()), &device.name)
                                .clicked()
                            {
                                ui.close();
                            }
                        }
                    });
                    })
                    .response
                    .on_disabled_hover_text("Stop recording to change the input");
                });
                if picked_input != self.recording.input_device {
                    self.recording.input_device = picked_input;
                    // A cached failure belongs to the previous device.
                    self.recording.input_failure = None;
                    // Reopens on the new device next frame if anything still needs it.
                    self.close_live_input();
                    self.save_settings();
                }
                // Channels of the chosen device (the default device's real
                // count when none is picked explicitly).
                let device_channels = self
                    .recording
                    .available_inputs
                    .iter()
                    .find(|device| match &self.recording.input_device {
                        Some(name) => device.name == *name,
                        None => device.is_default,
                    })
                    .map(|device| device.channels)
                    .unwrap_or_else(|| {
                        self.recording
                            .live_input
                            .as_ref()
                            .map_or(2_u16, |input| input.channels)
                    })
                    .max(1);
                let mut picked_map = self.recording.input_channel_map;
                ui.horizontal(|ui| {
                    crate::theme::caption_fixed(ui, "Channels");
                    ui.add_enabled_ui(!recording_audio, |ui| {
                        crate::theme::Dropdown::new("Input channels", picked_map.label())
                            .width(260.0)
                            .show(ui, |ui| {
                                for channel in (0..device_channels).step_by(2) {
                                    if channel + 1 < device_channels
                                        && ui
                                            .selectable_value(
                                                &mut picked_map,
                                                daw_engine::InputChannelMap::StereoPair(channel),
                                                daw_engine::InputChannelMap::StereoPair(channel)
                                                    .label(),
                                            )
                                            .clicked()
                                    {
                                        ui.close();
                                    }
                                }
                                for channel in 0..device_channels {
                                    if ui
                                        .selectable_value(
                                            &mut picked_map,
                                            daw_engine::InputChannelMap::Mono(channel),
                                            daw_engine::InputChannelMap::Mono(channel).label(),
                                        )
                                        .clicked()
                                    {
                                        ui.close();
                                    }
                                }
                            });
                    })
                    .response
                    .on_disabled_hover_text("Stop recording to change the input channels");
                });
                if picked_map != self.recording.input_channel_map {
                    self.recording.input_channel_map = picked_map;
                    // Live-switchable: the capture callback reads the map atomically.
                    if let Some(input) = &self.recording.live_input {
                        input.set_channel_map(picked_map);
                    }
                    self.save_settings();
                }
                ui.horizontal(|ui| {
                    crate::theme::caption_fixed(ui, "Latency");
                    let tip = "Moves recorded audio earlier by this much to cancel the interface's round-trip delay. \
                         Record the metronome through a mic and raise this until the take lines up with the grid.";
                    let slider_resp = ui
                        .add(
                            crate::theme::Slider::new(&mut self.recording.offset_ms, -100.0..=200.0)
                                .reset(0.0)
                                .width(170.0)
                                .label("Audio latency"),
                        )
                        .on_hover_text(tip);
                    let offset_box = crate::theme::value_box_sized(
                        ui,
                        egui::vec2(crate::theme::VALUE_WIDTH, ui.spacing().interact_size.y),
                        egui::DragValue::new(&mut self.recording.offset_ms)
                            .range(-100.0..=200.0)
                            .speed(0.5)
                            .suffix(" ms")
                            .fixed_decimals(0),
                    )
                    .on_hover_text(tip);
                    if slider_resp.drag_stopped()
                        || offset_box.drag_stopped()
                        || offset_box.lost_focus()
                    {
                        self.save_settings();
                    }
                });
                ui.horizontal(|ui| {
                    let testing = self.recording.input_testing;
                    if ui
                        .add(
                            crate::theme::Button::new(if testing { "Stop Test" } else { "Test Input" })
                                .with_icon(crate::theme::Icon::Mic)
                                .small()
                                .toggled(testing, crate::theme::role::ONLINE, crate::theme::OnStyle::Tint)
                                .tooltip("Open the input and show its level in the status bar"),
                        )
                        .clicked()
                    {
                        self.recording.input_testing = !testing;
                        if self.recording.input_testing {
                            // An explicit re-test retries a cached open failure.
                            self.recording.input_failure = None;
                        }
                    }
                    if let Some(input) = &self.recording.live_input {
                        ui.weak(format!("{} · {} Hz", input.device_name, input.sample_rate));
                    }
                });

                ui.separator();
                ui.label(crate::theme::heading("MIDI input"));
                if self.audio_host.is_none() {
                    ui.weak("MIDI input needs an active audio output — choose one under Audio output above.");
                }
                crate::theme::caption_fixed(ui, "MIDI inputs");
                let input_ports = self.midi.available_ports.clone();
                if input_ports.is_empty() {
                    ui.weak("No MIDI input ports found.");
                }
                for port in input_ports {
                    let mut enabled = self.midi.enabled_ports.iter().any(|name| name == &port);
                    if ui.checkbox(&mut enabled, &port).changed() {
                        self.panic_all_notes();
                        self.midi.set_port_enabled(&port, enabled);
                        self.save_settings();
                        self.sync_armed_track();
                    }
                }
                crate::theme::caption_fixed(ui, "MIDI outputs");
                let output_ports = self.available_midi_output_ports.clone();
                if output_ports.is_empty() {
                    ui.weak("No MIDI output ports found.");
                }
                for port in output_ports {
                    let mut enabled = self.enabled_midi_output_ports.iter().any(|name| name == &port);
                    if ui.checkbox(&mut enabled, &port).changed() {
                        if enabled {
                            self.enabled_midi_output_ports.push(port.clone());
                            if let Some(output) = &mut self.midi_output
                                && let Err(err) = output.connect_port(&port)
                            {
                                self.set_status(err.to_string(), true, ui_time);
                            }
                        } else {
                            self.enabled_midi_output_ports.retain(|name| name != &port);
                            if let Some(output) = &mut self.midi_output {
                                output.disconnect_port(&port);
                            }
                        }
                        self.save_settings();
                    }
                }
                if let Some(err) = &self.midi.error {
                    ui.colored_label(ui.visuals().error_fg_color, err);
                }
                if self.midi.last_activity_time.is_some_and(|t| ui_time - t < 0.5) {
                    ui.label("MIDI activity");
                }
                if self.midi_learn_mode {
                    ui.separator();
                    crate::theme::caption_fixed(ui, "MIDI Learn");
                    match &self.midi_learn_target {
                        Some(target) => {
                            ui.label(format!(
                                "Waiting for hardware input → {}",
                                crate::midi_learn::midi_target_label_in_project(
                                    &self.project, target,
                                )
                            ));
                        }
                        None => {
                            ui.weak("Pick a target below, then move a hardware knob or play a note.");
                        }
                    }
                    let mut targets = vec![
                        daw_core::MidiLearnTarget::MasterVolume,
                        daw_core::MidiLearnTarget::TransportPlay,
                        daw_core::MidiLearnTarget::TransportStop,
                        daw_core::MidiLearnTarget::TransportRecord,
                    ];
                    if let Some(track_id) = self.selected_track_id {
                        targets.extend([
                            daw_core::MidiLearnTarget::TrackVolume { track_id },
                            daw_core::MidiLearnTarget::TrackPan { track_id },
                            daw_core::MidiLearnTarget::TrackMute { track_id },
                            daw_core::MidiLearnTarget::TrackSolo { track_id },
                        ]);
                        if let Some(track) = self.project.track(track_id) {
                            for send in &track.sends {
                                targets.push(daw_core::MidiLearnTarget::TrackSend {
                                    track_id,
                                    return_id: send.return_id,
                                });
                            }
                            for (index, modulator) in track.modulators.iter().enumerate() {
                                if matches!(
                                    modulator.source,
                                    daw_core::ModSource::Macro { .. }
                                ) {
                                    targets.push(daw_core::MidiLearnTarget::TrackMacro {
                                        track_id,
                                        mod_index: u8::try_from(index).unwrap_or(0),
                                    });
                                }
                            }
                        }
                    }
                    ui.horizontal_wrapped(|ui| {
                        for target in targets {
                            if ui
                                .add(crate::theme::Button::new(format!(
                                    "Learn {}",
                                    crate::midi_learn::midi_target_label_in_project(
                                        &self.project, &target,
                                    )
                                ))
                                .small())
                                .clicked()
                            {
                                self.arm_midi_learn(target, ui_time);
                            }
                        }
                    });
                }
                let mappings = self.project.midi_mappings.clone();
                if !mappings.is_empty() {
                    ui.collapsing(
                        format!("MIDI Mappings ({})", mappings.len()),
                        |ui| {
                            let mut delete: Option<usize> = None;
                            for (index, mapping) in mappings.iter().enumerate() {
                                ui.horizontal_wrapped(|ui| {
                                    let source = match mapping.source.kind {
                                        daw_core::MidiLearnSourceKind::Cc(cc) => {
                                            format!("Ch {} CC {cc}", mapping.source.channel + 1)
                                        }
                                        daw_core::MidiLearnSourceKind::Note(note) => {
                                            format!("Ch {} Note {note}", mapping.source.channel + 1)
                                        }
                                    };
                                    ui.monospace(source);
                                    ui.label("→");
                                    ui.label(crate::midi_learn::midi_target_label_in_project(
                                        &self.project,
                                        &mapping.target,
                                    ));
                                    let mut min = mapping.min;
                                    let mut max = mapping.max;
                                    let range_changed = ui
                                        .add(
                                            egui::DragValue::new(&mut min)
                                                .range(0.0..=1.0)
                                                .speed(0.01)
                                                .prefix("Min "),
                                        )
                                        .changed()
                                        || ui
                                            .add(
                                                egui::DragValue::new(&mut max)
                                                    .range(0.0..=1.0)
                                                    .speed(0.01)
                                                    .prefix("Max "),
                                            )
                                            .changed();
                                    if range_changed {
                                        let before = self.project.clone();
                                        if let Some(stored) =
                                            self.project.midi_mappings.get_mut(index)
                                        {
                                            stored.min = min.min(max);
                                            stored.max = max.max(min);
                                        }
                                        self.commit_edit(&before, crate::edit::Sync::NONE);
                                    }
                                    let mut invert = mapping.invert;
                                    if ui.checkbox(&mut invert, "Invert").changed() {
                                        let before = self.project.clone();
                                        if let Some(stored) =
                                            self.project.midi_mappings.get_mut(index)
                                        {
                                            stored.invert = invert;
                                        }
                                        self.commit_edit(&before, crate::edit::Sync::NONE);
                                    }
                                    if ui
                                        .add(crate::theme::Button::new("Delete").small())
                                        .clicked()
                                    {
                                        delete = Some(index);
                                    }
                                });
                            }
                            if let Some(index) = delete {
                                let before = self.project.clone();
                                if index < self.project.midi_mappings.len() {
                                    self.project.midi_mappings.remove(index);
                                    self.commit_edit(&before, crate::edit::Sync::NONE);
                                    self.sync_consumed_midi_ccs();
                                }
                            }
                        },
                    );
                }

                ui.separator();
                ui.collapsing("Engine Diagnostics", |ui| {
                    let errors = self.audio_host.as_ref().map_or(0, |host| host.error_count.load(Ordering::Relaxed));
                    let leaks = self.latest_telemetry.map_or(0, |snapshot| snapshot.leaked_garbage_count);
                    ui.monospace(format!("Output errors     {errors}\nRetired snapshots {}\nDropped snapshots {leaks}", self.retired_garbage_count));
                });
                });
            });
        self.show_audio_settings = open;
        if !open {
            self.recording.input_testing = false;
        }
    }
}
````

### FILE `crates/daw-ui/src/sample_browser.rs` (847 lines, 33.6 KB)

````rust
//! Docked sample browser: browse configured folders, audition files through
//! the engine preview path, insert at the playhead, or drag onto the timeline.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;

use daw_core::Command;
use eframe::egui;

use crate::project_files::FilePicker;
use crate::{DawApp, theme};

const AUDIO_EXTENSIONS: &[&str] = &["wav", "flac", "mp3", "ogg"];
const MAX_WALK_DEPTH: usize = 6;

/// Library browser tab (UX Batch 2.2): samples, CLAP instruments/effects,
/// or on-disk track templates, all behind one shared search field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum BrowserTab {
    #[default]
    Samples,
    Instruments,
    Effects,
    Templates,
}

pub(crate) struct SampleBrowser {
    pub(crate) tab: BrowserTab,
    /// Audition gain for sample previews (0.5 = -6 dB), sent to the engine
    /// as [`Command::SetPreviewGain`].
    pub(crate) preview_gain: f32,
    pub(crate) open: bool,
    pub(crate) folders: Vec<PathBuf>,
    /// Audio files found under `folders` by the last refresh (sorted).
    pub(crate) files: Vec<PathBuf>,
    pub(crate) filter: String,
    pub(crate) selected: Option<PathBuf>,
    /// Path currently auditioning through the engine preview path.
    pub(crate) previewing: Option<PathBuf>,
    /// Preview decode in flight with the media loader.
    pub(crate) preview_pending: Option<PathBuf>,
    /// A browser drag just ended; the app shell drops it on the timeline
    /// target computed this frame.
    pub(crate) drop_candidate: Option<PathBuf>,
    /// Starred files (persisted in `AppSettings::favorite_samples`).
    pub(crate) favorites: Vec<PathBuf>,
    pub(crate) show_favorites_only: bool,
    /// A file row is being dragged right now (drives the timeline's
    /// drop-target highlight while the drag is in flight).
    pub(crate) dragging: bool,
    /// The browser panel last received a pointer press (scoped arrow-key
    /// audition; cleared on outside press or when closed).
    pub(crate) has_focus: bool,
    /// Last frame's panel rect, for next frame's press hit-test.
    pub(crate) panel_rect: egui::Rect,
    /// A background folder scan is in flight.
    pub(crate) is_scanning: bool,
    scan_session: Arc<AtomicU64>,
    scan_rx: Option<mpsc::Receiver<(u64, Vec<PathBuf>)>>,
}

impl Default for SampleBrowser {
    fn default() -> Self {
        Self {
            tab: BrowserTab::default(),
            preview_gain: 0.5,
            open: false,
            folders: Vec::new(),
            files: Vec::new(),
            filter: String::new(),
            selected: None,
            previewing: None,
            preview_pending: None,
            drop_candidate: None,
            favorites: Vec::new(),
            show_favorites_only: false,
            dragging: false,
            has_focus: false,
            panel_rect: egui::Rect::NOTHING,
            is_scanning: false,
            scan_session: Arc::new(AtomicU64::new(0)),
            scan_rx: None,
        }
    }
}

impl SampleBrowser {
    pub(crate) fn from_settings(
        folders: Vec<PathBuf>,
        open: bool,
        favorites: Vec<PathBuf>,
    ) -> Self {
        let mut browser = Self {
            open,
            folders,
            favorites,
            ..Self::default()
        };
        if open {
            browser.refresh();
        }
        browser
    }

    /// Rescans every configured folder for audio files on a background
    /// thread (session-tagged, mirroring `MediaLoader`) so `refresh()` never
    /// stalls the UI thread. Call [`Self::poll_scans`] each frame; replies
    /// from superseded sessions are dropped.
    pub(crate) fn refresh(&mut self) {
        let session = self.scan_session.fetch_add(1, Ordering::Relaxed) + 1;
        let folders = self.folders.clone();
        let (tx, rx) = mpsc::channel::<(u64, Vec<PathBuf>)>();
        self.scan_rx = Some(rx);
        self.is_scanning = true;
        std::thread::spawn(move || {
            let mut files = Vec::new();
            for folder in &folders {
                collect_audio_files(folder, 0, &mut files);
            }
            files.sort();
            files.dedup();
            let _ = tx.send((session, files));
        });
    }

    /// Drains finished scans; stale sessions are discarded.
    pub(crate) fn poll_scans(&mut self) {
        let Some(rx) = &self.scan_rx else {
            return;
        };
        while let Ok((session, files)) = rx.try_recv() {
            if session == self.scan_session.load(Ordering::Relaxed) {
                self.files = files;
                self.is_scanning = false;
            }
        }
    }

    pub(crate) fn toggle_favorite(&mut self, path: &Path) {
        if let Some(pos) = self.favorites.iter().position(|fav| fav == path) {
            self.favorites.remove(pos);
        } else {
            self.favorites.push(path.to_path_buf());
            self.favorites.sort();
            self.favorites.dedup();
        }
    }

    pub(crate) fn add_folder(&mut self, folder: PathBuf) {
        if !folder.as_os_str().is_empty() && !self.folders.contains(&folder) {
            self.folders.push(folder);
            self.refresh();
        }
    }

    pub(crate) fn remove_folder(&mut self, folder: &Path) {
        self.folders.retain(|existing| existing != folder);
        self.refresh();
    }

    fn filtered(&self) -> Vec<PathBuf> {
        let needle = self.filter.trim().to_lowercase();
        self.files
            .iter()
            .filter(|path| {
                if self.show_favorites_only && !self.favorites.contains(path) {
                    return false;
                }
                needle.is_empty()
                    || path
                        .file_name()
                        .is_some_and(|name| name.to_string_lossy().to_lowercase().contains(&needle))
            })
            .cloned()
            .collect()
    }
}

fn collect_audio_files(folder: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > MAX_WALK_DEPTH {
        return;
    }
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_audio_files(&path, depth + 1, out);
        } else if path.extension().is_some_and(|ext| {
            AUDIO_EXTENSIONS
                .iter()
                .any(|expected| ext.eq_ignore_ascii_case(expected))
        }) {
            out.push(path);
        }
    }
}

impl DawApp {
    /// Stops any browser audition (engine preview) and clears preview state.
    pub(crate) fn stop_sample_preview(&mut self) {
        if self.samples.previewing.is_some() || self.samples.preview_pending.is_some() {
            self.send_command(Command::PreviewAudio(None));
        }
        self.samples.previewing = None;
        self.samples.preview_pending = None;
    }

    /// Toggles auditioning `path`: clicking the playing file stops it.
    fn toggle_sample_preview(&mut self, path: &Path) {
        let path = path.to_path_buf();
        if self.samples.previewing.as_deref() == Some(path.as_path())
            || self.samples.preview_pending.as_deref() == Some(path.as_path())
        {
            self.stop_sample_preview();
            return;
        }
        self.stop_sample_preview();
        self.samples.selected = Some(path.clone());
        if self
            .media_loader
            .request(path.clone(), crate::media::MediaUse::Preview)
        {
            self.samples.preview_pending = Some(path);
        }
    }

    /// Inserts `path` as a new audio clip at the playhead on the active track.
    fn insert_sample(&mut self, path: PathBuf, ui_time: f64) {
        self.stop_sample_preview();
        self.import_audio(path, ui_time);
    }

    /// Opens or closes the docked browser, rescanning folders when it opens.
    pub(crate) fn set_sample_browser_open(&mut self, open: bool) {
        self.samples.open = open;
        if open {
            self.samples.refresh();
        } else {
            self.stop_sample_preview();
        }
    }

    pub(super) fn draw_sample_browser(&mut self, ui: &mut egui::Ui, ui_time: f64) {
        if !self.samples.open {
            self.samples.has_focus = false;
            self.timeline.browser_file_dragging = false;
            return;
        }
        // Focus follows pointer presses against last frame's panel rect.
        if let Some(origin) = ui.input(|i| i.pointer.press_origin()) {
            self.samples.has_focus = self.samples.panel_rect.contains(origin);
        }
        self.samples.poll_scans();
        if self.samples.is_scanning {
            // Scan results arrive from a worker thread; poll at 10 Hz rather
            // than repainting every frame flat out.
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
        }
        let mut open = true;
        let panel_resp = egui::Panel::right("sample_browser_panel")
            .resizable(true)
            .default_size(260.0)
            .min_size(180.0)
            .max_size(440.0)
            .show_collapsible(ui, &mut open, |ui| {
                ui.horizontal(|ui| {
                    ui.label(theme::heading("Library"));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if matches!(self.samples.tab, BrowserTab::Instruments | BrowserTab::Effects) {
                            let scanning = self.clap.scan_rx.is_some();
                            if scanning {
                                ui.spinner();
                            } else if ui
                                .add(
                                    theme::Button::new("Scan")
                                        .small()
                                        .kind(theme::Kind::Ghost)
                                        .tooltip("Rescan CLAP plugin folders"),
                                )
                                .clicked()
                            {
                                let (tx, rx) = mpsc::channel();
                                self.clap.scan_rx = Some(rx);
                                std::thread::spawn(move || {
                                    let _ = tx.send(crate::plugin_worker::scan());
                                });
                            }
                        }
                    });
                });
                ui.add_space(2.0);
                theme::segmented(
                    ui,
                    "library_browser_tab",
                    &mut self.samples.tab,
                    &[
                        (BrowserTab::Samples, "Samples"),
                        (BrowserTab::Instruments, "Inst"),
                        (BrowserTab::Effects, "FX"),
                        (BrowserTab::Templates, "Tmpl"),
                    ],
                    theme::Size::Small,
                );
                if matches!(self.samples.tab, BrowserTab::Samples) {
                    ui.add_space(2.0);
                    ui.label(
                        egui::RichText::new("Click to audition · double-click inserts at the playhead · drag onto a track")
                            .small()
                            .color(theme::palette::TEXT_MUTED),
                    );
                }
                ui.add_space(4.0);

                if matches!(self.samples.tab, BrowserTab::Samples) {
                // Configured folders, with per-folder remove and an add picker.
                let mut remove_folder: Option<PathBuf> = None;
                for folder in self.samples.folders.clone() {
                    ui.horizontal(|ui| {
                        let name = folder
                            .file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_else(|| folder.display().to_string());
                        ui.label(egui::RichText::new(name).small())
                            .on_hover_text(folder.display().to_string());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add(
                                    theme::Button::new("×")
                                        .small()
                                        .tooltip("Remove this folder from the browser"),
                                )
                                .clicked()
                            {
                                remove_folder = Some(folder.clone());
                            }
                        });
                    });
                }
                if let Some(folder) = remove_folder {
                    self.samples.remove_folder(&folder);
                }
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            theme::Button::new("Add Folder…")
                                .small()
                                .tooltip("Browse a folder of audio files"),
                        )
                        .clicked()
                    {
                        self.files.picker = Some(FilePicker::SampleBrowserFolder);
                    }
                    if ui
                        .add(theme::Button::new("Refresh").small().tooltip("Rescan folders"))
                        .clicked()
                    {
                        self.samples.refresh();
                    }
                });

                ui.add_space(4.0);
                }
ui.horizontal(|ui| {
    let filter_resp = ui.add(
        egui::TextEdit::singleline(&mut self.samples.filter)
            .hint_text(match self.samples.tab {
                BrowserTab::Samples => "Search samples…",
                BrowserTab::Instruments => "Search instruments…",
                BrowserTab::Effects => "Search effects…",
                BrowserTab::Templates => "Search templates…",
            })
            .desired_width((ui.available_width() - 24.0).max(80.0)),
    );
    if filter_resp.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        self.samples.filter.clear();
    }
    if !self.samples.filter.is_empty()
        && ui
            .add(
                theme::Button::icon(theme::Icon::Close)
                    .small()
                    .kind(theme::Kind::Ghost)
                    .tooltip("Clear search"),
            )
            .clicked()
    {
        self.samples.filter.clear();
    }
});
ui.add_space(4.0);
                if matches!(self.samples.tab, BrowserTab::Samples) {
ui.horizontal(|ui| {
    theme::caption(ui, "Vol");
    let mut gain = self.samples.preview_gain;
    let resp = ui
        .add(
            theme::Slider::new(&mut gain, 0.0..=1.2)
                .reset(0.5)
                .width(100.0)
                .label("Preview volume"),
        )
        .on_hover_text("Audition volume for sample previews (double-click = -6 dB)");
    if resp.changed() {
        self.samples.preview_gain = gain;
        self.send_command(Command::SetPreviewGain(gain));
    }
    ui.label(
        egui::RichText::new(crate::mixer::format_db(self.samples.preview_gain))
            .small()
            .monospace()
            .color(theme::palette::TEXT_FAINT),
    );
});
                }
                if matches!(self.samples.tab, BrowserTab::Samples) {
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            theme::Button::new("★ Favorites")
                                .small()
                                .toggled(
                                    self.samples.show_favorites_only,
                                    theme::role::ACCENT,
                                    theme::OnStyle::Tint,
                                )
                                .tooltip("Show only starred samples"),
                        )
                        .clicked()
                    {
                        self.samples.show_favorites_only = !self.samples.show_favorites_only;
                    }
                    if self.samples.is_scanning {
                        ui.spinner();
                        ui.label(
                            egui::RichText::new("Scanning…")
                                .small()
                                .color(theme::palette::TEXT_MUTED),
                        );
                    }
                });

                }
                match self.samples.tab {
BrowserTab::Instruments | BrowserTab::Effects => {
    let want_inst = self.samples.tab == BrowserTab::Instruments;
    let needle = self.samples.filter.trim().to_ascii_lowercase();
    let plugins: Vec<daw_engine::DiscoveredClapPlugin> = self
        .clap
        .discovered
        .iter()
        .filter(|p| if want_inst { p.is_instrument } else { p.is_effect })
        .filter(|p| {
            needle.is_empty()
                || p.name.to_ascii_lowercase().contains(&needle)
                || p.vendor
                    .as_deref()
                    .is_some_and(|v| v.to_ascii_lowercase().contains(&needle))
                || p.features
                    .iter()
                    .any(|f| f.to_ascii_lowercase().contains(&needle))
        })
        .cloned()
        .collect();

    let mut apply_to_selected: Option<daw_engine::DiscoveredClapPlugin> = None;
    let mut add_on_new_track: Option<daw_engine::DiscoveredClapPlugin> = None;

    egui::ScrollArea::vertical()
        .id_salt(("library_plugins_scroll", want_inst))
        .auto_shrink([false, false])
        .show(ui, |ui| {
            if plugins.is_empty() {
                ui.weak("No matching plug-ins. Click Scan to search CLAP folders.");
                return;
            }
            for (group_title, is_builtin) in [("OverDAW Built-in", true), ("Third-Party CLAP", false)] {
                let items: Vec<&daw_engine::DiscoveredClapPlugin> = plugins
                    .iter()
                    .filter(|p| daw_engine::clap_host::is_builtin_bundle(&p.path) == is_builtin)
                    .collect();
                if items.is_empty() {
                    continue;
                }
                ui.label(theme::micro_heading(group_title));
                ui.add_space(2.0);
                for plugin in items {
                    ui.horizontal(|ui| {
                        let resp = ui
                            .add(
                                egui::Button::new(&plugin.name)
                                    .min_size(egui::vec2((ui.available_width() - 32.0).max(80.0), 22.0)),
                            )
                            .on_hover_text(
                                plugin
                                    .description
                                    .as_deref()
                                    .unwrap_or(if want_inst {
                                        "Click to load on selected track · + creates a new track"
                                    } else {
                                        "Click to insert on selected track"
                                    }),
                            );
                        if resp.clicked() {
                            apply_to_selected = Some(plugin.clone());
                        }
                        if want_inst
                            && ui
                                .add(
                                    theme::Button::icon(theme::Icon::Plus)
                                        .small()
                                        .kind(theme::Kind::Ghost)
                                        .tooltip("Create a new track with this instrument"),
                                )
                                .clicked()
                        {
                            add_on_new_track = Some(plugin.clone());
                        }
                    });
                }
                ui.add_space(6.0);
            }
        });

    if let Some(plugin) = add_on_new_track {
        if self.project.tracks.len() < daw_core::MAX_TRACKS {
            let cfg = daw_core::ClapPluginConfig {
                bundle_path: plugin.path.to_string_lossy().into_owned(),
                plugin_id: plugin.id.clone(),
                plugin_name: plugin.name.clone(),
                ..Default::default()
            };
            self.edit(crate::edit::Sync::TRACKS, |app| {
                if let Some(tid) = app.project.add_track(&plugin.name) {
                    if let Some(t) = app.project.track_mut(tid) {
                        t.clap_instrument = Some(cfg);
                    }
                    app.selected_track_id = Some(tid);
                    app.selected_clip = None;
                }
            });
            self.bottom_tab = crate::BottomTab::Devices;
            self.set_status(format!("Created track with {}", plugin.name), false, ui_time);
        } else {
            self.set_status("Maximum tracks reached", true, ui_time);
        }
    } else if let Some(plugin) = apply_to_selected
        && let Some(tid) = self.active_track_id()
    {
        let cfg = daw_core::ClapPluginConfig {
            bundle_path: plugin.path.to_string_lossy().into_owned(),
            plugin_id: plugin.id.clone(),
            plugin_name: plugin.name.clone(),
            ..Default::default()
        };
        let mut mounted = false;
        self.edit(crate::edit::Sync::PLUGINS, |app| {
            if let Some(track) = app.project.track_mut(tid) {
                if want_inst && track.accepts_clips() {
                    track.clap_instrument = Some(cfg);
                    mounted = true;
                } else if !want_inst
                    && !track.is_frozen()
                    && track.clap_effects.len() < daw_core::MAX_TRACK_EFFECTS
                {
                    track.clap_effects.push(cfg);
                    mounted = true;
                }
            }
        });
        if mounted {
            self.bottom_tab = crate::BottomTab::Devices;
            self.set_status(format!("Loaded {}", plugin.name), false, ui_time);
        } else {
            self.set_status("Selected track cannot accept that plug-in", true, ui_time);
        }
    }
}
BrowserTab::Templates => {
    ui.horizontal(|ui| {
        if let Some(tid) = self.active_track_id()
            && ui
                .add(theme::Button::new("Save Track…").small())
                .on_hover_text("Save the selected track's instrument, FX & settings as a template")
                .clicked()
        {
            self.save_track_template(tid, ui_time);
        }
        if ui.add(theme::Button::new("Refresh").small()).clicked() {
            self.refresh_track_templates();
        }
    });
    ui.add_space(4.0);
    let needle = self.samples.filter.trim().to_ascii_lowercase();
    let entries: Vec<crate::track_templates::TemplateEntry> = self
        .timeline
        .track_templates
        .iter()
        .filter(|e| needle.is_empty() || e.name.to_ascii_lowercase().contains(&needle))
        .cloned()
        .collect();
    let mut load_path: Option<PathBuf> = None;
    egui::ScrollArea::vertical()
        .id_salt("library_templates_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            if entries.is_empty() {
                ui.weak("No track templates yet — save your favorite channel strips above.");
                return;
            }
            for entry in &entries {
                if ui
                    .add(egui::Button::new(&entry.name).min_size(egui::vec2(ui.available_width(), 22.0)))
                    .clicked()
                {
                    load_path = Some(entry.path.clone());
                }
            }
        });
    if let Some(path) = load_path {
        self.add_track_from_template(&path, ui_time);
    }
}
                BrowserTab::Samples => {
                let files = self.samples.filtered();
                self.samples.dragging = false;
                // Up/Down steps the selection and auditions immediately,
                // scoped to when this browser actually owns focus (a press
                // inside the panel) so arrows elsewhere keep their meaning.
                if self.samples.has_focus
                    && crate::editor_shortcuts_allowed(ui.ctx())
                    && !ui.ctx().text_edit_focused()
                    && !files.is_empty()
                {
                    // Ignore key repeats: holding an arrow must not enqueue
                    // a redundant full-file decode on every repeat tick.
                    let down = crate::key_pressed_once(ui, egui::Key::ArrowDown);
                    let up = crate::key_pressed_once(ui, egui::Key::ArrowUp);
                    if down || up {
                        let current = self
                            .samples
                            .selected
                            .as_ref()
                            .and_then(|sel| files.iter().position(|path| path == sel));
                        let next_idx = match current {
                            Some(idx) if down => (idx + 1).min(files.len() - 1),
                            Some(idx) => idx.saturating_sub(1),
                            None if down => 0,
                            None => files.len() - 1,
                        };
                        let next = files[next_idx].clone();
                        self.samples.selected = Some(next.clone());
                        self.toggle_sample_preview(&next);
                    }
                }
                egui::ScrollArea::vertical()
                    .id_salt("sample_browser_files")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if files.is_empty() {
                            ui.label(
                                egui::RichText::new(if self.samples.folders.is_empty() {
                                    "No folders yet — add one above."
                                } else {
                                    "No audio files found."
                                })
                                .small()
                                .color(theme::palette::TEXT_MUTED),
                            );
                            return;
                        }
                        for path in files {
                            let is_previewing = self.samples.previewing.as_deref()
                                == Some(path.as_path())
                                || self.samples.preview_pending.as_deref() == Some(path.as_path());
                            let is_selected = self.samples.selected.as_deref() == Some(path.as_path());
                            let marker = if is_previewing { "■ " } else { "  " };
                            let label = format!(
                                "{marker}{}",
                                path.file_name()
                                    .map(|name| name.to_string_lossy().into_owned())
                                    .unwrap_or_else(|| path.display().to_string())
                            );
                            let is_favorite = self.samples.favorites.contains(&path);
                            let resp = ui.horizontal(|ui| {
                                if ui
                                    .add(
                                        egui::Button::new(if is_favorite { "★" } else { "☆" })
                                    )
                                    .on_hover_text(if is_favorite {
                                        "Remove from favorites"
                                    } else {
                                        "Add to favorites"
                                    })
                                    .clicked()
                                {
                                    self.samples.toggle_favorite(&path);
                                }
                                ui.add(
                                    egui::Button::new(label)
                                        .selected(is_selected)
                                        .sense(egui::Sense::click_and_drag()),
                                )
                                .on_hover_text(path.display().to_string())
                            }).inner;
                            if resp.drag_started() || resp.dragged() {
                                self.samples.selected = Some(path.clone());
                                self.samples.dragging = true;
                            }
                            if resp.drag_stopped() {
                                self.samples.drop_candidate = Some(path.clone());
                            }
                            if resp.double_clicked() {
                                let path = path.clone();
                                self.insert_sample(path, ui_time);
                            } else if resp.clicked() {
                                let path = path.clone();
                                self.toggle_sample_preview(&path);
                            }
                        }
                    });
                }
                }
            });
        if let Some(resp) = panel_resp {
            self.samples.panel_rect = resp.response.rect;
        }
        if !open {
            self.set_sample_browser_open(false);
        }
        // The timeline (drawn later this frame) highlights its drop lane
        // while a browser drag is in flight.
        self.timeline.browser_file_dragging = self.samples.dragging;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_scan_finds_audio_files_recursively_and_ignores_the_rest() {
        let root = std::env::temp_dir().join(format!(
            "overdaw-browser-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let sub = root.join("drums");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(root.join("kick.wav"), b"x").unwrap();
        std::fs::write(sub.join("snare.mp3"), b"x").unwrap();
        std::fs::write(root.join("notes.txt"), b"x").unwrap();

        let mut browser = SampleBrowser::from_settings(vec![root.clone()], true, Vec::new());
        // Async scan: poll until the background worker replies (stale
        // sessions from the re-refresh below must not clobber this result).
        for _ in 0..200 {
            browser.poll_scans();
            if !browser.is_scanning {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!browser.is_scanning, "scan worker never replied");
        assert_eq!(browser.files.len(), 2, "found files: {:?}", browser.files);
        assert!(browser.files.iter().any(|p| p.ends_with("kick.wav")));
        assert!(browser.files.iter().any(|p| p.ends_with("snare.mp3")));

        browser.filter = "待".to_owned(); // non-matching filter hides everything
        assert!(browser.filtered().is_empty());
        browser.filter = "KICK".to_owned(); // case-insensitive name match
        assert_eq!(browser.filtered().len(), 1);
        browser.filter.clear();

        // Favorites toggle + filter pill state.
        let kick = root.join("kick.wav");
        browser.toggle_favorite(&kick);
        assert!(browser.favorites.contains(&kick));
        browser.show_favorites_only = true;
        assert_eq!(browser.filtered(), vec![kick.clone()]);
        browser.toggle_favorite(&kick);
        assert!(browser.filtered().is_empty());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn arrow_down_without_browser_focus_does_not_audition() {
        // Regression test (audit #12 / test #4): with the browser open
        // but unfocused, ArrowDown must not change selection or preview.
        let root = std::env::temp_dir().join(format!(
            "overdaw-browser-arrows-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.wav"), b"x").unwrap();
        std::fs::write(root.join("b.wav"), b"x").unwrap();

        let mut app = DawApp::new();
        app.samples.open = true;
        app.samples.folders = vec![root.clone()];
        app.samples.refresh();
        // Folder scans are async now; seed the file list directly.
        app.samples.files = vec![root.join("a.wav"), root.join("b.wav")];
        let first = app.samples.files[0].clone();
        app.samples.selected = Some(first.clone());
        assert!(!app.samples.has_focus);

        let ctx = egui::Context::default();
        let mut frame = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 500.0),
                )),
                focused: true,
                events: vec![egui::Event::Key {
                    key: egui::Key::ArrowDown,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            },
            |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    app.draw_sample_browser(ui, 0.0);
                });
            },
        );
        frame.textures_delta.clear();
        assert_eq!(app.samples.selected.as_deref(), Some(first.as_path()));
        assert!(app.samples.previewing.is_none());
        assert!(app.samples.preview_pending.is_none());
        let _ = std::fs::remove_dir_all(&root);
    }
}
````

### FILE `crates/daw-ui/src/spectrum.rs` (391 lines, 13.8 KB)

````rust
//! Spectrum analyzer drawn behind the built-in EQ's response curve.
//!
//! The engine streams the selected track's post-fader mono signal into a
//! lock-free ring ([`daw_core::SharedTelemetry::push_analyzer`]); this
//! module FFTs the newest [`FFT_SIZE`] samples on the UI thread and keeps a
//! smoothed level per display point (fast attack, steady release).

use daw_core::SharedTelemetry;
use eframe::egui;

/// Samples analyzed per frame (≈43 ms at 48 kHz, ≈23 Hz bins).
pub(crate) const FFT_SIZE: usize = 2_048;
/// Display points across 20 Hz–20 kHz (log spaced), matching the EQ curve.
pub(crate) const POINTS: usize = 64;
/// Bottom of the display range.
pub(crate) const FLOOR_DB: f32 = -90.0;
/// How fast a level falls back once the signal drops.
const RELEASE_DB_PER_SEC: f32 = 48.0;

/// Frequency of display point `index` (`0..=POINTS`).
pub(crate) fn point_freq(index: usize) -> f32 {
    20.0 * 1000.0_f32.powf(index as f32 / POINTS as f32)
}

pub(crate) struct SpectrumAnalyzer {
    track_id: u64,
    last_written: u64,
    last_time: f64,
    levels_db: [f32; POINTS + 1],
    /// Peak-hold line: level each point peaked at, held then decaying.
    peak_hold_db: [f32; POINTS + 1],
    peak_hold_age: [f32; POINTS + 1],
    window: Vec<f32>,
    window_gain: f32,
    samples: Vec<f32>,
    magnitudes: Vec<f32>,
}

impl Default for SpectrumAnalyzer {
    fn default() -> Self {
        let window: Vec<f32> = (0..FFT_SIZE)
            .map(|i| {
                let phase = 2.0 * std::f32::consts::PI * i as f32 / (FFT_SIZE - 1) as f32;
                0.5 - 0.5 * phase.cos()
            })
            .collect();
        let window_gain = window.iter().sum::<f32>();
        Self {
            track_id: 0,
            last_written: 0,
            last_time: 0.0,
            levels_db: [FLOOR_DB; POINTS + 1],
            peak_hold_db: [FLOOR_DB; POINTS + 1],
            peak_hold_age: [0.0; POINTS + 1],
            window,
            window_gain,
            samples: vec![0.0; FFT_SIZE],
            magnitudes: vec![0.0; FFT_SIZE / 2],
        }
    }
}

impl SpectrumAnalyzer {
    /// Pulls the newest audio for the selected track and updates the
    /// smoothed levels. Cheap when nothing new arrived (levels just decay).
    pub(crate) fn update(&mut self, telemetry: &SharedTelemetry, sample_rate: u32, now: f64) {
        let dt = if self.last_time > 0.0 {
            ((now - self.last_time) as f32).clamp(0.0, 0.5)
        } else {
            0.0
        };
        self.last_time = now;
        let fresh = match telemetry.read_analyzer(&mut self.samples) {
            Some((track, written)) if track != self.track_id || written != self.last_written => {
                if track != self.track_id {
                    self.levels_db = [FLOOR_DB; POINTS + 1];
                    self.peak_hold_db = [FLOOR_DB; POINTS + 1];
                    self.peak_hold_age = [0.0; POINTS + 1];
                }
                self.track_id = track;
                self.last_written = written;
                true
            }
            _ => false,
        };
        if !fresh {
            self.release(dt);
            return;
        }
        for (sample, weight) in self.samples.iter_mut().zip(&self.window) {
            *sample *= weight;
        }
        daw_engine::fft::fft_magnitudes(&self.samples, &mut self.magnitudes);
        let measured = levels_from_magnitudes(&self.magnitudes, self.window_gain, sample_rate);
        for (level, new) in self.levels_db.iter_mut().zip(measured) {
            *level = if new >= *level {
                new
            } else {
                (*level - RELEASE_DB_PER_SEC * dt).max(new)
            };
        }
        self.update_peak_hold(dt);
    }

    fn release(&mut self, dt: f32) {
        for level in &mut self.levels_db {
            *level = (*level - RELEASE_DB_PER_SEC * dt).max(FLOOR_DB);
        }
        self.update_peak_hold(dt);
    }

    /// Advances the peak-hold line: latch new peaks, hold 0.65 s, then
    /// decay toward the current level at 14 dB/s.
    fn update_peak_hold(&mut self, dt: f32) {
        const PEAK_HOLD_SECS: f32 = 0.65;
        const PEAK_DECAY_DB_PER_SEC: f32 = 14.0;
        for i in 0..=POINTS {
            let cur = self.levels_db[i];
            if cur >= self.peak_hold_db[i] {
                self.peak_hold_db[i] = cur;
                self.peak_hold_age[i] = 0.0;
            } else {
                self.peak_hold_age[i] += dt;
                if self.peak_hold_age[i] >= PEAK_HOLD_SECS {
                    self.peak_hold_db[i] =
                        (self.peak_hold_db[i] - PEAK_DECAY_DB_PER_SEC * dt).max(cur);
                }
            }
        }
    }

    /// Smoothed levels (dBFS per display point) when they belong to
    /// `track_id` and anything is above the floor.
    pub(crate) fn levels_for(&self, track_id: u64) -> Option<&[f32; POINTS + 1]> {
        (self.track_id == track_id && self.levels_db.iter().any(|db| *db > FLOOR_DB))
            .then_some(&self.levels_db)
    }

    /// Peak-hold levels for `track_id`, when any peak is above the floor.
    pub(crate) fn peak_hold_for(&self, track_id: u64) -> Option<&[f32; POINTS + 1]> {
        (self.track_id == track_id && self.peak_hold_db.iter().any(|db| *db > FLOOR_DB))
            .then_some(&self.peak_hold_db)
    }
}

/// dBFS per display point from FFT magnitudes. Points narrower than a bin
/// interpolate between bins; wider ones take the loudest bin they cover.
pub(crate) fn levels_from_magnitudes(
    magnitudes: &[f32],
    window_gain: f32,
    sample_rate: u32,
) -> [f32; POINTS + 1] {
    let bins = magnitudes.len();
    let bin_hz = sample_rate.max(1) as f32 / (2 * bins) as f32;
    let amplitude_at = |bin: f32| {
        let index = bin.floor() as usize;
        let frac = bin - bin.floor();
        let a = magnitudes.get(index).copied().unwrap_or(0.0);
        let b = magnitudes.get(index + 1).copied().unwrap_or(a);
        a + (b - a) * frac
    };
    let mut levels = [FLOOR_DB; POINTS + 1];
    for (index, level) in levels.iter_mut().enumerate() {
        let lo = point_freq(index) / bin_hz;
        let hi = point_freq(index + 1) / bin_hz;
        let magnitude = if hi - lo < 1.0 || lo as usize >= bins {
            amplitude_at(lo.min((bins - 1) as f32))
        } else {
            (lo.floor() as usize..=(hi.ceil() as usize).min(bins - 1))
                .map(|bin| magnitudes[bin])
                .fold(0.0, f32::max)
        };
        // A full-scale sine reads 0 dBFS: |X| = A * sum(window) / 2.
        let amplitude = 2.0 * magnitude / window_gain.max(f32::EPSILON);
        *level = (20.0 * amplitude.max(1e-9).log10()).max(FLOOR_DB);
    }
    levels
}

/// Paints `levels` as a soft filled area from the bottom of `rect`
/// (`FLOOR_DB` at the bottom, 0 dBFS at the top).
pub(crate) fn paint(painter: &egui::Painter, rect: egui::Rect, levels: &[f32; POINTS + 1]) {
    let fill = egui::Color32::from_rgba_unmultiplied(120, 170, 255, 34);
    let edge = egui::Color32::from_rgba_unmultiplied(140, 185, 255, 90);
    let y_of = |db: f32| {
        let t = ((db - FLOOR_DB) / -FLOOR_DB).clamp(0.0, 1.0);
        rect.bottom() - t * rect.height()
    };
    let x_of = |index: usize| rect.left() + rect.width() * index as f32 / POINTS as f32;
    let mut outline = Vec::with_capacity(POINTS + 1);
    for (index, db) in levels.iter().enumerate() {
        let top = egui::pos2(x_of(index), y_of(*db));
        outline.push(top);
        if index > 0 {
            let prev = outline[index - 1];
            // One convex quad per segment: egui fills convex polygons only.
            painter.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(prev.x, rect.bottom()),
                    prev,
                    top,
                    egui::pos2(top.x, rect.bottom()),
                ],
                fill,
                egui::Stroke::NONE,
            ));
        }
    }
    painter.add(egui::Shape::line(outline, egui::Stroke::new(1.0, edge)));
}

/// Paints the peak-hold line over spectrum `paint` output.
pub(crate) fn paint_peak_hold(
    painter: &egui::Painter,
    rect: egui::Rect,
    peaks: &[f32; POINTS + 1],
) {
    let y_of = |db: f32| {
        let t = ((db - FLOOR_DB) / -FLOOR_DB).clamp(0.0, 1.0);
        rect.bottom() - t * rect.height()
    };
    let x_of = |index: usize| rect.left() + rect.width() * index as f32 / POINTS as f32;
    let pts: Vec<egui::Pos2> = peaks
        .iter()
        .enumerate()
        .map(|(i, &db)| egui::pos2(x_of(i), y_of(db)))
        .collect();
    painter.add(egui::Shape::line(
        pts,
        egui::Stroke::new(
            1.0,
            egui::Color32::from_rgba_unmultiplied(168, 210, 255, 85),
        ),
    ));
}

/// Nearest musical note label for a frequency (`440` → `A4`), or empty out of range.
#[must_use]
pub(crate) fn freq_to_note_label(freq_hz: f32) -> String {
    const NAMES: [&str; 12] = [
        "C", "C♯", "D", "D♯", "E", "F", "F♯", "G", "G♯", "A", "A♯", "B",
    ];
    if !freq_hz.is_finite() || freq_hz <= 0.0 {
        return String::new();
    }
    let midi = (69.0 + 12.0 * (freq_hz / 440.0).log2()).round();
    if !(0.0..=127.0).contains(&midi) {
        return String::new();
    }
    let m = midi as i32;
    format!("{}{}", NAMES[(m % 12) as usize], m / 12 - 1)
}

/// Musical-note hover crosshair for the EQ graph: full-height/width guides
/// plus a pill readout (`1.00 kHz (C5)  +2.3 dB`) flipping sides near edges.
pub(crate) fn paint_eq_crosshair(
    painter: &egui::Painter,
    rect: egui::Rect,
    pos: egui::Pos2,
    freq_hz: f32,
    gain_db: f32,
) {
    if !rect.contains(pos) {
        return;
    }
    let guide = egui::Stroke::new(1.0, egui::Color32::from_white_alpha(45));
    painter.vline(pos.x, rect.y_range(), guide);
    painter.hline(rect.x_range(), pos.y, guide);
    let freq_text = if freq_hz >= 1_000.0 {
        format!("{:.2} kHz", freq_hz / 1_000.0)
    } else {
        format!("{freq_hz:.0} Hz")
    };
    let note = freq_to_note_label(freq_hz);
    let label = if note.is_empty() {
        format!("{freq_text}  {gain_db:+.1} dB")
    } else {
        format!("{freq_text} ({note})  {gain_db:+.1} dB")
    };
    let anchor_right = pos.x > rect.center().x;
    let text_pos = egui::pos2(
        if anchor_right {
            pos.x - 8.0
        } else {
            pos.x + 8.0
        },
        (pos.y - 10.0).clamp(rect.top() + 10.0, rect.bottom() - 10.0),
    );
    let align = if anchor_right {
        egui::Align2::RIGHT_CENTER
    } else {
        egui::Align2::LEFT_CENTER
    };
    let galley = painter.layout_no_wrap(
        label,
        egui::FontId::monospace(10.0),
        crate::theme::palette::TEXT,
    );
    let pill = align
        .anchor_size(text_pos, galley.size())
        .expand2(egui::vec2(5.0, 2.0));
    painter.rect_filled(
        pill,
        4.0,
        egui::Color32::from_rgba_unmultiplied(14, 17, 23, 215),
    );
    painter.rect_stroke(
        pill,
        4.0,
        egui::Stroke::new(1.0, crate::theme::palette::BORDER_STRONG),
        egui::StrokeKind::Inside,
    );
    painter.galley(
        pill.min + egui::vec2(5.0, 2.0),
        galley,
        crate::theme::palette::TEXT,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine_levels(freq: f32, amplitude: f32, sample_rate: u32) -> [f32; POINTS + 1] {
        let analyzer = SpectrumAnalyzer::default();
        let mut samples: Vec<f32> = (0..FFT_SIZE)
            .map(|i| {
                amplitude
                    * (2.0 * std::f32::consts::PI * freq * i as f32 / sample_rate as f32).sin()
            })
            .collect();
        for (sample, weight) in samples.iter_mut().zip(&analyzer.window) {
            *sample *= weight;
        }
        let mut magnitudes = vec![0.0; FFT_SIZE / 2];
        daw_engine::fft::fft_magnitudes(&samples, &mut magnitudes);
        levels_from_magnitudes(&magnitudes, analyzer.window_gain, sample_rate)
    }

    #[test]
    fn full_scale_sine_peaks_near_zero_dbfs_at_its_frequency() {
        let levels = sine_levels(1_000.0, 1.0, 48_000);
        let (peak_index, peak_db) = levels
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .unwrap();
        let freq = point_freq(peak_index);
        assert!(
            (700.0..=1_400.0).contains(&freq),
            "peak near 1 kHz, got {freq}"
        );
        assert!((-3.0..=0.5).contains(peak_db), "≈0 dBFS, got {peak_db}");
        assert!(levels[0] < peak_db - 40.0, "20 Hz far below the tone");
        // Half amplitude is ~6 dB lower.
        let half = sine_levels(1_000.0, 0.5, 48_000);
        let half_peak = half.iter().copied().fold(FLOOR_DB, f32::max);
        assert!((peak_db - half_peak - 6.02).abs() < 0.5);
    }

    #[test]
    fn analyzer_follows_the_ring_and_releases_when_audio_stops() {
        let telemetry = SharedTelemetry::default();
        let mut analyzer = SpectrumAnalyzer::default();
        analyzer.update(&telemetry, 48_000, 1.0);
        assert!(analyzer.levels_for(5).is_none(), "nothing yet");
        telemetry.push_analyzer(
            5,
            (0..FFT_SIZE).map(|i| (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48_000.0).sin()),
        );
        analyzer.update(&telemetry, 48_000, 1.016);
        let peak = analyzer
            .levels_for(5)
            .expect("levels for the analyzed track")
            .iter()
            .copied()
            .fold(FLOOR_DB, f32::max);
        assert!(peak > -6.0);
        assert!(
            analyzer.levels_for(6).is_none(),
            "other tracks show nothing"
        );
        // No new audio for 3 s: everything decays to the floor.
        analyzer.update(&telemetry, 48_000, 1.5);
        analyzer.update(&telemetry, 48_000, 2.0);
        for t in 0..6 {
            analyzer.update(&telemetry, 48_000, 2.5 + f64::from(t) * 0.5);
        }
        assert!(analyzer.levels_for(5).is_none(), "released to the floor");
    }
}
````

### FILE `crates/daw-ui/src/tuner.rs` (327 lines, 10.8 KB)

````rust
//! Chromatic tuner for the selected track (inspector). Reads the same
//! selected-track ring as the spectrum analyzer and detects the
//! fundamental with YIN (de Cheveigné & Kawahara, 2002).

use daw_core::{ANALYZER_SAMPLES, SharedTelemetry};

/// Lowest / highest detectable fundamental.
const MIN_HZ: f32 = 30.0;
const MAX_HZ: f32 = 1_500.0;
/// YIN absolute threshold on the cumulative-mean-normalized difference.
const YIN_THRESHOLD: f32 = 0.15;
/// Below this RMS the input is treated as silence.
const SILENCE_RMS: f32 = 1e-3;
/// Detections per second (YIN is O(N·τ); the readout needs no more).
const UPDATE_HZ: f64 = 15.0;
/// How long a reading stays after the signal stops.
const HOLD_SECS: f64 = 0.6;

const NOTE_NAMES: [&str; 12] = [
    "C", "C♯", "D", "D♯", "E", "F", "F♯", "G", "G♯", "A", "A♯", "B",
];

/// One tuner reading.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct TunerReading {
    pub freq_hz: f32,
    /// Nearest MIDI note.
    pub midi_note: u8,
    /// Deviation from that note, `-50.0..=50.0`.
    pub cents: f32,
}

impl TunerReading {
    pub(crate) fn from_freq(freq_hz: f32) -> Option<Self> {
        if !freq_hz.is_finite() || freq_hz <= 0.0 {
            return None;
        }
        let midi = 69.0 + 12.0 * (freq_hz / 440.0).log2();
        let nearest = midi.round();
        if !(0.0..=127.0).contains(&nearest) {
            return None;
        }
        Some(Self {
            freq_hz,
            midi_note: nearest as u8,
            cents: (midi - nearest) * 100.0,
        })
    }

    /// Note name with octave, e.g. `A4`, `C♯3`.
    pub(crate) fn note_name(&self) -> String {
        let octave = i32::from(self.midi_note) / 12 - 1;
        format!("{}{octave}", NOTE_NAMES[usize::from(self.midi_note % 12)])
    }

    /// Within ±5 cents.
    pub(crate) fn in_tune(&self) -> bool {
        self.cents.abs() <= 5.0
    }
}

/// Fundamental frequency of `samples` via YIN, or `None` for silence or
/// an unpitched signal.
pub(crate) fn detect_pitch(samples: &[f32], sample_rate: u32) -> Option<f32> {
    let rate = sample_rate as f32;
    let rms = (samples.iter().map(|s| s * s).sum::<f32>() / samples.len().max(1) as f32).sqrt();
    if rms < SILENCE_RMS {
        return None;
    }
    let window = samples.len() / 2;
    let tau_min = ((rate / MAX_HZ).floor() as usize).max(2);
    let tau_max = ((rate / MIN_HZ).ceil() as usize).min(window - 1);
    if tau_min + 2 >= tau_max {
        return None;
    }
    // Difference function d(τ) and its cumulative-mean normalization d'(τ).
    let mut normalized = vec![1.0_f32; tau_max + 1];
    let mut running = 0.0_f32;
    for tau in 1..=tau_max {
        let mut diff = 0.0_f32;
        for i in 0..window {
            let delta = samples[i] - samples[i + tau];
            diff += delta * delta;
        }
        running += diff;
        normalized[tau] = if running > 0.0 {
            diff * tau as f32 / running
        } else {
            1.0
        };
    }
    // First dip under the threshold, walked down to its local minimum.
    let mut tau = tau_min;
    let found = loop {
        if tau >= tau_max {
            break None;
        }
        if normalized[tau] < YIN_THRESHOLD {
            while tau + 1 < tau_max && normalized[tau + 1] < normalized[tau] {
                tau += 1;
            }
            break Some(tau);
        }
        tau += 1;
    }?;
    // Parabolic interpolation around the minimum for sub-sample accuracy.
    let (a, b, c) = (
        normalized[found - 1],
        normalized[found],
        normalized[found + 1],
    );
    let denom = a - 2.0 * b + c;
    let offset = if denom.abs() > f32::EPSILON {
        (0.5 * (a - c) / denom).clamp(-0.5, 0.5)
    } else {
        0.0
    };
    let period = found as f32 + offset;
    Some(rate / period)
}

/// Inspector tuner state.
pub(crate) struct Tuner {
    pub enabled: bool,
    samples: Vec<f32>,
    last_written: u64,
    last_detect: f64,
    last_heard: f64,
    reading: Option<(u64, TunerReading)>,
}

impl Default for Tuner {
    fn default() -> Self {
        Self {
            enabled: false,
            samples: vec![0.0; ANALYZER_SAMPLES],
            last_written: 0,
            last_detect: f64::NEG_INFINITY,
            last_heard: f64::NEG_INFINITY,
            reading: None,
        }
    }
}

impl Tuner {
    /// Detects the selected track's pitch at most [`UPDATE_HZ`] times a
    /// second while enabled.
    pub(crate) fn update(&mut self, telemetry: &SharedTelemetry, sample_rate: u32, now: f64) {
        if !self.enabled || now - self.last_detect < 1.0 / UPDATE_HZ {
            return;
        }
        self.last_detect = now;
        if let Some((track, written)) = telemetry.read_analyzer(&mut self.samples)
            && written != self.last_written
        {
            self.last_written = written;
            if let Some(reading) =
                detect_pitch(&self.samples, sample_rate).and_then(TunerReading::from_freq)
            {
                self.reading = Some((track, reading));
                self.last_heard = now;
                return;
            }
        }
        if now - self.last_heard > HOLD_SECS {
            self.reading = None;
        }
    }

    /// The current reading for `track_id`, if any.
    pub(crate) fn reading_for(&self, track_id: u64) -> Option<TunerReading> {
        self.reading
            .filter(|(track, _)| *track == track_id)
            .map(|(_, reading)| reading)
    }
}

/// Inspector readout: note name, a ±50-cent meter with a needle, and the
/// detected frequency. Green within ±5 cents.
pub(crate) fn readout(ui: &mut eframe::egui::Ui, reading: Option<TunerReading>) {
    use eframe::egui;

    use crate::theme;
    let in_tune = egui::Color32::from_rgb(110, 210, 140);
    let off = egui::Color32::from_rgb(240, 170, 90);
    ui.horizontal(|ui| {
        let (name, color) = match reading {
            Some(reading) => (
                reading.note_name(),
                if reading.in_tune() { in_tune } else { off },
            ),
            None => ("—".to_owned(), theme::palette::TEXT_MUTED),
        };
        ui.add_sized(
            [44.0, 28.0],
            egui::Label::new(
                egui::RichText::new(name)
                    .size(20.0)
                    .color(color)
                    .font(egui::FontId::new(20.0, theme::semibold())),
            ),
        );
        let (rect, _) = ui.allocate_exact_size(egui::vec2(150.0, 28.0), egui::Sense::hover());
        let painter = ui.painter_at(rect);
        let mid = rect.center().x;
        let half = rect.width() / 2.0 - 4.0;
        painter.hline(
            rect.x_range(),
            rect.center().y,
            egui::Stroke::new(1.0, theme::palette::DIVIDER),
        );
        for cents in [-50.0_f32, -25.0, 0.0, 25.0, 50.0] {
            let x = mid + half * cents / 50.0;
            let tick = if cents == 0.0 { 9.0 } else { 5.0 };
            painter.vline(
                x,
                (rect.center().y - tick)..=(rect.center().y + tick),
                egui::Stroke::new(1.0, theme::palette::TEXT_MUTED),
            );
        }
        if let Some(reading) = reading {
            let x = mid + half * reading.cents.clamp(-50.0, 50.0) / 50.0;
            painter.vline(
                x,
                rect.y_range(),
                egui::Stroke::new(2.5, if reading.in_tune() { in_tune } else { off }),
            );
            ui.label(
                egui::RichText::new(format!("{:+.0}¢  {:.1} Hz", reading.cents, reading.freq_hz))
                    .monospace()
                    .size(11.0)
                    .color(theme::palette::TEXT_MUTED),
            );
        } else {
            ui.label(
                egui::RichText::new("Play a note")
                    .size(11.0)
                    .color(theme::palette::TEXT_MUTED),
            );
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(freq: f32, rate: u32, harmonics: usize) -> Vec<f32> {
        (0..ANALYZER_SAMPLES)
            .map(|i| {
                let t = i as f32 / rate as f32;
                (1..=harmonics)
                    .map(|h| {
                        (2.0 * std::f32::consts::PI * freq * h as f32 * t).sin() * 0.5 / h as f32
                    })
                    .sum()
            })
            .collect()
    }

    fn cents_between(a: f32, b: f32) -> f32 {
        1200.0 * (a / b).log2()
    }

    #[test]
    fn detects_sines_and_harmonic_tones_within_a_cent() {
        for (freq, harmonics) in [
            (440.0, 1),
            (82.41, 1),
            (110.0, 8),
            (329.63, 6),
            (1_046.5, 3),
        ] {
            for rate in [44_100, 48_000] {
                let detected = detect_pitch(&tone(freq, rate, harmonics), rate)
                    .unwrap_or_else(|| panic!("{freq} Hz ({harmonics} harmonics) detected"));
                assert!(
                    cents_between(detected, freq).abs() < 1.0,
                    "{freq} Hz at {rate}: got {detected}"
                );
            }
        }
    }

    #[test]
    fn silence_and_noise_floor_give_no_pitch() {
        assert_eq!(detect_pitch(&[0.0; ANALYZER_SAMPLES], 48_000), None);
        let quiet: Vec<f32> = tone(440.0, 48_000, 1).iter().map(|s| s * 1e-4).collect();
        assert_eq!(detect_pitch(&quiet, 48_000), None);
    }

    #[test]
    fn readings_name_notes_and_cents() {
        let a4 = TunerReading::from_freq(440.0).unwrap();
        assert_eq!((a4.note_name().as_str(), a4.midi_note), ("A4", 69));
        assert!(a4.cents.abs() < 1e-3 && a4.in_tune());
        let sharp = TunerReading::from_freq(445.0).unwrap();
        assert!((sharp.cents - 19.56).abs() < 0.1 && !sharp.in_tune());
        let low_e = TunerReading::from_freq(82.41).unwrap();
        assert_eq!(low_e.note_name(), "E2");
        assert_eq!(TunerReading::from_freq(277.18).unwrap().note_name(), "C♯4");
        assert!(TunerReading::from_freq(0.0).is_none());
    }

    #[test]
    fn tuner_follows_the_selected_track_and_holds_briefly() {
        let telemetry = SharedTelemetry::default();
        let mut tuner = Tuner {
            enabled: true,
            ..Tuner::default()
        };
        telemetry.push_analyzer(3, tone(196.0, 48_000, 4));
        tuner.update(&telemetry, 48_000, 1.0);
        let reading = tuner.reading_for(3).expect("G3 read");
        assert_eq!(reading.note_name(), "G3");
        assert!(tuner.reading_for(4).is_none());
        // Nothing new: the reading holds, then clears.
        tuner.update(&telemetry, 48_000, 1.3);
        assert!(tuner.reading_for(3).is_some());
        tuner.update(&telemetry, 48_000, 2.0);
        assert!(tuner.reading_for(3).is_none());
        // Disabled: no work, no reading.
        let mut off = Tuner::default();
        off.update(&telemetry, 48_000, 5.0);
        assert!(off.reading_for(3).is_none());
    }
}
````

### FILE `crates/daw-ui/src/engine_commands.rs` (373 lines, 11.7 KB)

````rust
use std::collections::VecDeque;

use daw_core::Command;
use daw_engine::clap_host::ClapTrackCommand;
use rtrb::{Producer, PushError};

/// Most commands kept waiting while the audio callback is not consuming.
/// Beyond this the engine is stalled (device gone or hung); the backlog is
/// dropped — a restarted engine is rebuilt from the project anyway.
const MAX_PENDING_COMMANDS: usize = 4_096;

/// Keeps pending UI commands in order until the audio callback can consume them.
pub(crate) struct EngineCommands {
    producer: Producer<Command>,
    pending: VecDeque<Command>,
    overflowed: bool,
}

impl EngineCommands {
    pub(crate) fn new(producer: Producer<Command>) -> Self {
        Self {
            producer,
            pending: VecDeque::new(),
            overflowed: false,
        }
    }

    pub(crate) fn send(&mut self, command: Command) {
        self.flush();
        // Every coalescing command is an idempotent "set state" command, so
        // the latest one supersedes any queued one for the same target, not
        // only the last queued command (alternating edits used to pile up).
        if let Some(index) = self
            .pending
            .iter()
            .rposition(|queued| coalesces(queued, &command))
        {
            self.pending.remove(index);
        }
        if self.pending.len() >= MAX_PENDING_COMMANDS {
            self.pending.clear();
            self.overflowed = true;
        }
        self.pending.push_back(command);
        self.flush();
    }

    /// Whether the backlog overflowed (and was dropped) since the last call.
    pub(crate) fn take_overflowed(&mut self) -> bool {
        std::mem::take(&mut self.overflowed)
    }

    #[cfg(test)]
    fn pending_len(&self) -> usize {
        self.pending.len()
    }

    pub(crate) fn flush(&mut self) {
        while let Some(command) = self.pending.pop_front() {
            if let Err(PushError::Full(command)) = self.producer.push(command) {
                self.pending.push_front(command);
                break;
            }
        }
    }
}

fn coalesces(previous: &Command, next: &Command) -> bool {
    use Command::*;

    match (previous, next) {
        (SeekTick { .. }, SeekTick { .. })
        | (SetBpm(_), SetBpm(_))
        | (SwapTempoMap(_), SwapTempoMap(_))
        | (SetLoopRange { .. }, SetLoopRange { .. })
        | (SetMasterVolume(_), SetMasterVolume(_))
        | (SetMasterMono(_), SetMasterMono(_))
        | (SetMetronome { .. }, SetMetronome { .. })
        | (SwapPreparedSequence(_), SwapPreparedSequence(_))
        | (SwapPreparedAudioClips(_), SwapPreparedAudioClips(_))
        | (SetConsumedMidiCcs { .. }, SetConsumedMidiCcs { .. })
        | (PreviewAudio(_), PreviewAudio(_))
        | (SetPreviewGain(_), SetPreviewGain(_)) => true,
        (SetTrackVolume { track_id: a, .. }, SetTrackVolume { track_id: b, .. })
        | (SetTrackPan { track_id: a, .. }, SetTrackPan { track_id: b, .. })
        | (SetTrackGain { track_id: a, .. }, SetTrackGain { track_id: b, .. })
        | (SetTrackAdsr { track_id: a, .. }, SetTrackAdsr { track_id: b, .. })
        | (SetTrackFilter { track_id: a, .. }, SetTrackFilter { track_id: b, .. })
        | (SetTrackUtility { track_id: a, .. }, SetTrackUtility { track_id: b, .. })
        | (SetTrackModulators { track_id: a, .. }, SetTrackModulators { track_id: b, .. })
        | (SetTrackNoteFx { track_id: a, .. }, SetTrackNoteFx { track_id: b, .. })
        | (SetTrackMidiInput { track_id: a, .. }, SetTrackMidiInput { track_id: b, .. })
        | (SetTrackMidiOutput { track_id: a, .. }, SetTrackMidiOutput { track_id: b, .. })
        | (SetTrackMidiArmed { track_id: a, .. }, SetTrackMidiArmed { track_id: b, .. })
        | (SetTrackRouting { track_id: a, .. }, SetTrackRouting { track_id: b, .. }) => a == b,
        _ => false,
    }
}

/// The CLAP command ring plus a UI-side backlog, so parameter and monitor commands wait for
/// room instead of being dropped when the ring is full.
pub(crate) struct ClapCommands {
    producer: Producer<ClapTrackCommand>,
    pending: VecDeque<ClapTrackCommand>,
}

impl ClapCommands {
    pub(crate) fn new(producer: Producer<ClapTrackCommand>) -> Self {
        Self {
            producer,
            pending: VecDeque::new(),
        }
    }

    /// Free ring slots right now, for callers that reserve room before pushing nodes.
    pub(crate) fn slots(&mut self) -> usize {
        self.flush();
        self.producer.slots()
    }

    /// Pushes straight into the ring (for node swaps whose room was reserved with
    /// [`Self::slots`]); fails instead of queueing.
    pub(crate) fn push(
        &mut self,
        command: ClapTrackCommand,
    ) -> Result<(), PushError<ClapTrackCommand>> {
        self.flush();
        self.producer.push(command)
    }

    /// Queues `command` behind any backlog; a newer value for the same parameter or monitor
    /// target replaces the queued one.
    pub(crate) fn send(&mut self, command: ClapTrackCommand) {
        self.flush();
        if let Some(index) = self
            .pending
            .iter()
            .rposition(|queued| clap_coalesces(queued, &command))
        {
            self.pending.remove(index);
        }
        self.pending.push_back(command);
        self.flush();
    }

    pub(crate) fn flush(&mut self) {
        while let Some(command) = self.pending.pop_front() {
            if let Err(PushError::Full(command)) = self.producer.push(command) {
                self.pending.push_front(command);
                break;
            }
        }
    }
}

fn clap_coalesces(previous: &ClapTrackCommand, next: &ClapTrackCommand) -> bool {
    use ClapTrackCommand::*;

    match (previous, next) {
        (
            SetParam {
                track_id: a,
                role: ra,
                param_id: pa,
                ..
            },
            SetParam {
                track_id: b,
                role: rb,
                param_id: pb,
                ..
            },
        ) => a == b && ra == rb && pa == pb,
        (
            SetSidechain {
                track_id: a,
                role: ra,
                ..
            },
            SetSidechain {
                track_id: b,
                role: rb,
                ..
            },
        )
        | (
            SetBypassed {
                track_id: a,
                role: ra,
                ..
            },
            SetBypassed {
                track_id: b,
                role: rb,
                ..
            },
        ) => a == b && ra == rb,
        (SetMonitorTrack { .. }, SetMonitorTrack { .. }) => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saturated_queue_coalesces_seek_and_preserves_note_off_and_stop() {
        let (producer, mut consumer) = rtrb::RingBuffer::new(1);
        let mut commands = EngineCommands::new(producer);
        commands.send(Command::SetBpm(132.0));
        commands.send(Command::SeekTick {
            tick: 1,
            generation: 1,
        });
        commands.send(Command::SeekTick {
            tick: 2,
            generation: 2,
        });
        commands.send(Command::NoteOff {
            track_id: 1,
            pitch: 64,
        });
        commands.send(Command::StopAndRewind { generation: 3 });
        assert!(matches!(consumer.pop(), Ok(Command::SetBpm(132.0))));
        commands.flush();
        assert!(matches!(
            consumer.pop(),
            Ok(Command::SeekTick {
                tick: 2,
                generation: 2
            })
        ));
        commands.flush();
        assert!(matches!(
            consumer.pop(),
            Ok(Command::NoteOff { pitch: 64, .. })
        ));
        commands.flush();
        assert!(matches!(
            consumer.pop(),
            Ok(Command::StopAndRewind { generation: 3 })
        ));
    }

    #[test]
    fn midi_commands_coalesce_per_track_and_consumed_mask_globally() {
        let mask = [[0_u64; 2]; 16];
        assert!(coalesces(
            &Command::SetTrackMidiInput {
                track_id: 7,
                port_mask: 0b01,
                channel: None,
            },
            &Command::SetTrackMidiInput {
                track_id: 7,
                port_mask: 0b11,
                channel: Some(3),
            },
        ));
        assert!(!coalesces(
            &Command::SetTrackMidiInput {
                track_id: 7,
                port_mask: 0b01,
                channel: None,
            },
            &Command::SetTrackMidiInput {
                track_id: 8,
                port_mask: 0b11,
                channel: None,
            },
        ));
        assert!(coalesces(
            &Command::SetTrackMidiOutput {
                track_id: 7,
                port_index: None,
                channel: 0,
            },
            &Command::SetTrackMidiOutput {
                track_id: 7,
                port_index: Some(2),
                channel: 1,
            },
        ));
        assert!(coalesces(
            &Command::SetTrackMidiArmed {
                track_id: 7,
                armed: false,
            },
            &Command::SetTrackMidiArmed {
                track_id: 7,
                armed: true,
            },
        ));
        assert!(coalesces(
            &Command::SetConsumedMidiCcs {
                mask_by_channel: Box::new(mask),
            },
            &Command::SetConsumedMidiCcs {
                mask_by_channel: Box::new(mask),
            },
        ));
        assert!(!coalesces(
            &Command::SetTrackMidiArmed {
                track_id: 7,
                armed: true,
            },
            &Command::SetConsumedMidiCcs {
                mask_by_channel: Box::new(mask),
            },
        ));
    }

    #[test]
    fn alternating_edits_coalesce_across_the_backlog_and_stay_bounded() {
        let (producer, _consumer) = rtrb::RingBuffer::new(1);
        let mut commands = EngineCommands::new(producer);
        commands.send(Command::SetPlaying(true)); // fills the ring
        for i in 0..1_000 {
            commands.send(Command::SetTrackVolume {
                track_id: 1,
                volume: i as f32 / 1_000.0,
            });
            commands.send(Command::SetTrackPan {
                track_id: 1,
                pan: 0.0,
            });
        }
        assert_eq!(commands.pending_len(), 2, "one volume + one pan");
        assert!(!commands.take_overflowed());
        for i in 0..(MAX_PENDING_COMMANDS as u64 + 10) {
            commands.send(Command::SeekTick {
                tick: i,
                generation: i,
            });
            commands.send(Command::SetTrackMute {
                track_id: 1,
                muted: true,
            });
            commands.send(Command::NoteOn {
                track_id: 1,
                pitch: 60,
                velocity: 1,
            });
        }
        assert!(commands.pending_len() <= MAX_PENDING_COMMANDS);
        assert!(commands.take_overflowed());
    }

    #[test]
    fn full_clap_ring_keeps_the_latest_parameter_value() {
        let (producer, mut consumer) = rtrb::RingBuffer::new(1);
        let mut commands = ClapCommands::new(producer);
        let role = daw_engine::clap_host::ClapPluginRole::Instrument;
        for value in [0.1, 0.2, 0.3] {
            commands.send(ClapTrackCommand::SetParam {
                track_id: 1,
                role,
                param_id: 4,
                value,
            });
        }
        assert!(
            matches!(consumer.pop(), Ok(ClapTrackCommand::SetParam { value, .. }) if value == 0.1)
        );
        commands.flush();
        assert!(
            matches!(consumer.pop(), Ok(ClapTrackCommand::SetParam { value, .. }) if value == 0.3)
        );
        commands.flush();
        assert!(consumer.pop().is_err());
    }
}
````

### FILE `crates/daw-ui/src/midi_input.rs` (153 lines, 5.6 KB)

````rust
//! Live MIDI input ports: every enabled hardware port feeds its own
//! lock-free queue into the audio engine.

use daw_core::{MAX_MIDI_IN_PORTS, TaggedMidiEvent};
use daw_engine::MultiMidiInputHost;
use rtrb::Producer;

/// Port bitmask for `port_name` from the backend's actual slot indices
/// (`connected_ports`): slots are first-free and disconnect leaves holes,
/// so a port's position in the enabled list is not its slot. `None` (all
/// ports) and unknown names yield `0xFF` (omni).
pub(crate) fn in_port_mask(connected_ports: &[(u8, String)], port_name: Option<&str>) -> u8 {
    port_name
        .and_then(|name| {
            connected_ports
                .iter()
                .find(|(_, connected)| connected == name)
                .map(|(slot, _)| *slot)
        })
        .and_then(|slot| 1_u8.checked_shl(u32::from(slot)))
        .unwrap_or(0xFF)
}

/// Output slot index for `port_name` from the backend's actual slots.
pub(crate) fn out_port_index(
    connected_ports: &[(u8, String)],
    port_name: Option<&str>,
) -> Option<u8> {
    let name = port_name?;
    connected_ports
        .iter()
        .find(|(_, connected)| connected == name)
        .map(|(slot, _)| *slot)
}

#[derive(Default)]
pub(crate) struct MidiInput {
    pub(crate) host: Option<MultiMidiInputHost>,
    pub(crate) available_ports: Vec<String>,
    /// First connected port (kept for the compact status display).
    pub(crate) selected_port: Option<String>,
    /// Ports the user enabled; reconnected after every engine restart.
    pub(crate) enabled_ports: Vec<String>,
    pub(crate) error: Option<String>,
    last_activity_count: u64,
    last_dropped_count: u64,
    pub(crate) last_activity_time: Option<f64>,
}

impl MidiInput {
    /// Starts with the ports found on the system, none of them open yet.
    pub(crate) fn new(available_ports: Vec<String>) -> Self {
        Self {
            available_ports,
            ..Self::default()
        }
    }

    /// Points MIDI input at a newly started engine's queues, opening every
    /// enabled port the first time.
    pub(crate) fn attach(&mut self, midi_in_txs: [Producer<TaggedMidiEvent>; MAX_MIDI_IN_PORTS]) {
        if let Some(host) = &mut self.host {
            self.error = host
                .replace_producers(midi_in_txs)
                .err()
                .map(|err| err.to_string());
        } else {
            let mut host = MultiMidiInputHost::new(midi_in_txs);
            for port in &self.enabled_ports {
                if let Err(err) = host.connect_port(port) {
                    self.error = Some(err.to_string());
                }
            }
            self.host = Some(host);
        }
        self.selected_port = self
            .host
            .as_ref()
            .and_then(MultiMidiInputHost::connected_port_name)
            .map(str::to_owned);
    }

    /// Opens or closes one input port.
    pub(crate) fn set_port_enabled(&mut self, port: &str, enabled: bool) {
        if enabled {
            if !self.enabled_ports.iter().any(|name| name == port) {
                self.enabled_ports.push(port.to_owned());
            }
            if let Some(host) = &mut self.host
                && let Err(err) = host.connect_port(port)
            {
                self.error = Some(err.to_string());
            }
        } else {
            self.enabled_ports.retain(|name| name != port);
            if let Some(host) = &mut self.host {
                host.disconnect_port(port);
            }
        }
        self.selected_port = self
            .host
            .as_ref()
            .and_then(MultiMidiInputHost::connected_port_name)
            .map(str::to_owned);
    }

    /// Notes input activity for the status bar. Returns `true` when events were dropped
    /// since the last call.
    pub(crate) fn poll_activity(&mut self, ui_time: f64) -> bool {
        let Some(host) = &self.host else {
            return false;
        };
        let count = host.activity_count();
        if count != self.last_activity_count {
            self.last_activity_count = count;
            self.last_activity_time = Some(ui_time);
        }
        let dropped = host.dropped_count();
        let increased = dropped > self.last_dropped_count;
        self.last_dropped_count = dropped;
        increased
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_helpers_map_enabled_order_and_default_to_omni() {
        let enabled = vec![(0_u8, "Alpha".to_owned()), (1, "Beta".to_owned())];
        assert_eq!(in_port_mask(&enabled, None), 0xFF);
        assert_eq!(in_port_mask(&enabled, Some("Alpha")), 0b01);
        assert_eq!(in_port_mask(&enabled, Some("Beta")), 0b10);
        assert_eq!(in_port_mask(&enabled, Some("Missing")), 0xFF);
        assert_eq!(out_port_index(&enabled, Some("Beta")), Some(1));
        assert_eq!(out_port_index(&enabled, Some("Missing")), None);
        assert_eq!(out_port_index(&enabled, None), None);
    }

    #[test]
    fn port_helpers_use_backend_slots_with_holes() {
        // Alpha (slot 0) disconnected: Beta stays in slot 1 even though
        // it is now first in the enabled list. Mask/index must follow
        // the slot, not the enabled position.
        let connected = vec![(1_u8, "Beta".to_owned()), (3, "Delta".to_owned())];
        assert_eq!(in_port_mask(&connected, Some("Beta")), 0b10);
        assert_eq!(in_port_mask(&connected, Some("Delta")), 0b1000);
        assert_eq!(in_port_mask(&connected, Some("Alpha")), 0xFF);
        assert_eq!(out_port_index(&connected, Some("Beta")), Some(1));
        assert_eq!(out_port_index(&connected, Some("Delta")), Some(3));
    }
}
````

