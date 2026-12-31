//! Transport bar UI: Play/Stop, BPM slider, loop toggle & range, click-to-seek strip,
//! and live bar/beat/tick playhead readout bound directly to `Project::transport`.

use crate::engine_commands::EngineCommands;
use crate::theme::{self, Button, Icon, OnStyle, Size, palette, role};
use crate::timeline::AutoWriteMode;
use daw_core::{
    Command, MAX_BPM, MIN_BPM, SignatureMap, TelemetrySnapshot, TempoMap, TimeSignature,
    TransportState,
};
use eframe::egui;

/// The card at the right end of the transport row.
fn end_card() -> egui::Frame {
    egui::Frame::new()
        .fill(palette::bg0())
        .stroke(egui::Stroke::new(
            1.0,
            theme::alpha(theme::palette::HIGHLIGHT, 20),
        ))
        .corner_radius(egui::CornerRadius::same(theme::radius::MD))
        .inner_margin(egui::Margin::symmetric(10, 6))
}

/// The end card with only the song overview, as tall as [`master_controls`].
fn overview_card<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    end_card()
        .show(ui, |ui| {
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), add)
                .inner
        })
        .inner
}

/// Master output: fader, level, meter and (when `wide`) a scaled meter with a
/// loudness readout. `lead` fills the room left of the controls (the song overview
/// in a wide header) and gets the engine channel after the fader is done with it.
fn master_controls<R>(
    ui: &mut egui::Ui,
    mut master: TransportMasterUi<'_>,
    mut cmd_tx: Option<&mut EngineCommands>,
    out: &mut TransportOutput,
    wide: bool,
    lead: impl FnOnce(&mut egui::Ui, Option<&mut EngineCommands>) -> R,
) -> R {
    end_card()
        .show(ui, |ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if wide {
                    loudness_readout(ui, master.loudness_short_term, master.loudness_integrated);
                }
                draw_master_meter(ui, &mut master, if wide { 220.0 } else { 96.0 }, wide);
                ui.label(
                    egui::RichText::new(crate::mixer::format_db(*master.volume))
                        .monospace()
                        .size(12.0)
                        .color(role::display()),
                );
                ui.spacing_mut().slider_width = 74.0;
                let mut position = crate::mixer::gain_to_fader(*master.volume);
                let response = crate::mixer::volume_slider(ui, &mut position, false);
                if response.double_clicked() || response.changed() {
                    *master.volume = if response.double_clicked() {
                        1.0
                    } else {
                        crate::mixer::fader_to_gain(position)
                    };
                    if let Some(tx) = cmd_tx.as_deref_mut() {
                        tx.send(Command::SetMasterVolume(*master.volume));
                    }
                }
                if response.dragged()
                    || (response.is_pointer_button_down_on()
                        && ui.input(|i| i.pointer.primary_down()))
                {
                    out.gesture_active = true;
                    out.master_volume_written = Some(*master.volume);
                } else if response.double_clicked() || response.changed() {
                    if response.double_clicked() {
                        out.master_volume_written = Some(*master.volume);
                    }
                    out.discrete_edited = true;
                }
                theme::caption(ui, "Master");
                ui.add_space(8.0);
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    lead(ui, cmd_tx)
                })
                .inner
            })
            .inner
        })
        .inner
}

/// Short-term loudness with the integrated value in the tooltip.
fn loudness_readout(ui: &mut egui::Ui, short_term: Option<f32>, integrated: Option<f32>) {
    let format = |value: Option<f32>| match value {
        Some(v) if v.is_finite() && v > -70.0 => format!("{v:.1}"),
        _ => "-∞".to_owned(),
    };
    // A sized cell: an unsized vertical child in a right-to-left row claims the
    // whole remaining width.
    ui.allocate_ui_with_layout(
        egui::vec2(50.0, 30.0),
        egui::Layout::top_down(egui::Align::Min),
        |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.label(
                egui::RichText::new(format(short_term))
                    .monospace()
                    .size(13.0)
                    .color(role::display()),
            );
            ui.label(
                egui::RichText::new("LUFS S")
                    .size(10.5)
                    .color(palette::text_faint()),
            );
        },
    )
    .response
    .on_hover_text(format!(
        "Short-term loudness (3 s window): {} LUFS\nIntegrated since playback started: {} LUFS",
        format(short_term),
        format(integrated)
    ));
}

/// Recording display & control options passed into [`TransportBar::ui`].
pub struct TransportRecordUi<'a> {
    pub recording: bool,
    pub count_in_beats_left: Option<u32>,
    /// Playhead used to seed a punch range when none is set.
    pub playhead_tick: u64,
    /// Global automation write mode, visible in every view.
    pub auto_write_mode: &'a mut crate::timeline::AutoWriteMode,
    /// Automation points move, duplicate and delete along with their clips.
    pub auto_follow: &'a mut bool,
    /// Touch-mode glide back time after a control is released.
    pub touch_return_ms: &'a mut f32,
    pub auto_write_writing: bool,
    pub count_in_bars: &'a mut u8,
    pub pre_roll_bars: &'a mut u8,
    pub punch_region: &'a mut daw_core::PunchRegion,
    pub punch_locked: bool,
    pub loop_region: daw_core::LoopRegion,
    /// Record the audio input (true) or MIDI (false).
    pub record_audio: &'a mut bool,
    pub target_id: Option<u64>,
    /// A take uses its original inputs, even if selection or arm state changes.
    pub(crate) session: Option<&'a crate::recording::RecordSession>,
    /// MIDI recording overdubs into an existing overlapping clip (true) or replaces (false).
    pub midi_overdub: &'a mut bool,
    /// Enable live monitoring on armed audio tracks.
    pub monitor_audio: &'a mut bool,
    pub metronome_enabled: &'a mut bool,
    pub metronome_gain: &'a mut f32,
    /// 0..=1 flash at each count-in beat (1 right on the beat).
    pub count_in_flash: f32,
    /// Armed track name or destination count.
    pub armed_track_name: Option<String>,
    /// Display name of the active audio input ("System default" when unset).
    pub audio_input_name: Option<String>,
    /// Active input channel label, e.g. `Input 2 (Mono)`.
    pub audio_channel_label: Option<String>,
    /// Retrospective buffer holds played notes waiting to be captured.
    pub capture_ready: bool,
    /// MIDI Learn is on: Play/Stop/Record clicks arm a learn target
    /// instead of performing their transport action.
    pub midi_learn_mode: bool,
    /// Currently armed learn target (for the overlay's WAIT state).
    pub midi_learn_target: Option<daw_core::MidiLearnTarget>,
    /// Precomputed mapping badges for Play / Stop / Record, in that order.
    pub learn_badges: [Option<String>; 3],
}

/// Short tags for the record-options button, most important first (punch
/// changes what is kept; count-in only delays the start). Painted right to
/// left, dropping any that do not fit.
fn record_option_tags(record: &TransportRecordUi<'_>) -> Vec<&'static str> {
    let mut tags = Vec::new();
    if crate::punch::active(*record.punch_region) {
        tags.push("PUNCH");
    }
    let taking = record.session.is_some() || record.recording;
    match *record.count_in_bars {
        _ if taking => {}
        0 => {}
        1 => tags.push("COUNT 1"),
        _ => tags.push("COUNT 2"),
    }
    tags
}

/// Tooltip lines spelling out the tags in full.
fn record_option_details(record: &TransportRecordUi<'_>, meter: &SignatureMap) -> String {
    let mut details = String::new();
    match *record.count_in_bars {
        0 => {}
        1 => details.push_str("\nCount-in: 1 bar"),
        bars => details.push_str(&format!("\nCount-in: {bars} bars")),
    }
    if crate::punch::active(*record.punch_region) {
        details.push('\n');
        details.push_str(&crate::punch::label(*record.punch_region, meter));
    }
    details
}

/// The destination is also the recording-options button. Its fixed footprint
/// keeps the next control still for long names, multi-arm and count-in.
fn destination_button(
    ui: &mut egui::Ui,
    width: f32,
    record: &TransportRecordUi<'_>,
    tracks: &[daw_core::Shared<daw_core::Track>],
    meter: &SignatureMap,
) -> egui::Response {
    let armed = record.armed_track_name.as_deref();
    let name = armed
        .or_else(|| {
            tracks
                .iter()
                .find(|t| Some(t.id) == record.target_id)
                .map(|t| t.name.as_str())
        })
        .unwrap_or("Arm a track");
    let (label, color) = if record.session.is_some() {
        ("RECORDING TO", role::ON_DANGER_CONTAINER)
    } else if armed.is_some() {
        ("ARMED", role::ON_DANGER_CONTAINER)
    } else if record.target_id.is_some() {
        ("RECORD TO", palette::text_muted())
    } else {
        ("NO TARGET", palette::text_muted())
    };
    let round = Size::Large.radius();
    let response = ui.add(
        Button::new("")
            .large()
            .fixed_width(width)
            .corners(egui::CornerRadius {
                nw: 0,
                sw: 0,
                ne: round,
                se: round,
            })
            .accessible_label(format!("Recording options: {label} · {name}"))
            .tooltip(format!(
                "{label} · {name}{}\nRecording options: source, count-in, punch, and metronome level",
                record_option_details(record, meter)
            )),
    );
    let rect = response.rect;
    let painter = ui.painter_at(rect);
    if width < 80.0 {
        theme::paint_icon(&painter, Icon::ChevronDown, rect.center(), 8.0, color);
        return response;
    }
    // Two lines, centered as a pair in the button.
    let (upper, lower) = (rect.top() + 10.0, rect.top() + 22.0);
    let left = rect.left() + 8.0;
    painter.text(
        egui::pos2(left, upper),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::new(10.5, theme::semibold()),
        color,
    );
    // Count-in and punch change what Record does, so their state shows on
    // the button instead of only inside the options popover.
    let label_right = left
        + painter
            .layout_no_wrap(
                label.to_owned(),
                egui::FontId::new(10.5, theme::semibold()),
                color,
            )
            .size()
            .x;
    let mut tag_right = rect.right() - 22.0;
    for tag in record_option_tags(record) {
        let galley = painter.layout_no_wrap(
            tag.to_owned(),
            egui::FontId::new(10.5, theme::semibold()),
            role::accent(),
        );
        let tag_left = tag_right - galley.size().x;
        if tag_left < label_right + 6.0 {
            break;
        }
        painter.galley(
            egui::pos2(tag_left, upper - galley.size().y / 2.0),
            galley,
            role::accent(),
        );
        tag_right = tag_left - 5.0;
    }
    let mut job = egui::text::LayoutJob::simple_singleline(
        name.to_owned(),
        theme::typography::label(),
        palette::text(),
    );
    job.wrap = egui::text::TextWrapping::truncate_at_width(width - 28.0);
    let name = painter.layout_job(job);
    painter.galley(
        egui::pos2(left, lower - name.size().y / 2.0),
        name,
        palette::text(),
    );
    theme::paint_icon(
        &painter,
        Icon::ChevronDown,
        rect.right_center() - egui::vec2(11.5, 0.0),
        7.0,
        palette::text_muted(),
    );
    response
}

/// Master output shown at the right end of the transport row, in every view that
/// doesn't have the master strip.
pub struct TransportMasterUi<'a> {
    pub volume: &'a mut f32,
    pub peak_left: f32,
    pub peak_right: f32,
    /// Decaying peak-hold levels painted as ticks on the master meter.
    pub hold_left: f32,
    pub hold_right: f32,
    /// Latched when the output went over 0 dBFS; cleared by clicking the meter.
    pub clipped: &'a mut bool,
    /// BS.1770 loudness of the master output (shown when the header has room).
    pub loudness_short_term: Option<f32>,
    pub loudness_integrated: Option<f32>,
}

/// Transport button clicked while MIDI Learn is active.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum TransportLearnTarget {
    #[default]
    Play,
    Stop,
    Record,
}

/// Action and undo-tracking signals returned by [`TransportBar::ui`].
#[derive(Debug, Default, Clone, Copy)]
pub struct TransportOutput {
    pub play_toggled: bool,
    pub learn_transport: Option<TransportLearnTarget>,
    pub gesture_active: bool,
    pub discrete_edited: bool,
    pub overview_tick: Option<u64>,
    pub stopped: bool,
    pub record_toggled: bool,
    /// Retrospective MIDI capture requested.
    pub capture_clicked: bool,
    pub open_audio_settings: bool,
    pub metronome_changed: bool,
    pub monitor_toggled: bool,
    /// Master fader value while dragging, for Touch/Latch automation writes.
    pub master_volume_written: Option<f32>,
    /// The undo toast's Undo pill was clicked.
    pub undo_clicked: bool,
}

/// Transient UI state for the DAW transport bar (canonical settings live in `TransportState`).
pub struct TransportBar {
    pub playhead_sample: u64,
    pub playhead_tick: u64,
    pub sample_rate: u32,
    pending_seek_generation: u64,
    /// How many times the playhead was moved by hand (ruler, marker,
    /// command). Tells a jump apart from playback that merely advanced.
    pub(crate) seeks: u64,
    requested_playing: Option<bool>,
    last_seek_tick: Option<u64>,
    /// Recent tap-tempo presses (`ui` time, seconds).
    taps: Vec<f64>,
    pub(crate) focus_tempo: bool,
    /// Show the position as minutes:seconds instead of bar:beat:tick.
    pub(crate) show_clock: bool,
    /// Section spans to draw on the overview (set by the app each frame).
    pub sections: Vec<daw_core::SongSection>,
    pub show_overview: bool,
    /// Hide the overview regardless of `show_overview` (e.g. in the Mixer view).
    pub suppress_overview: bool,
    /// The master strip is on screen, so a wide header leaves the master to it.
    pub master_strip_shown: bool,
    /// Overview drag: ticks between the visible window's left edge and the pointer.
    overview_grab: Option<u64>,
    /// Smoothed playhead for drawing between audio callbacks.
    display: DisplayClock,
}

/// The engine reports the playhead once per audio buffer (5 to 40 ms), which the
/// UI samples at its own frame rate, so the raw position moves in uneven steps.
/// This clock advances by elapsed time and eases toward the reported position.
#[derive(Debug, Clone, Copy, Default)]
struct DisplayClock {
    /// Smoothed position in ticks, valid while `playing`.
    tick: f64,
    last_time: f64,
    /// Engine tick and UI time when that tick was first seen.
    anchor: Option<(u64, f64)>,
    /// Ticks per second at the anchor.
    rate: f64,
    playing: bool,
}

impl Default for TransportBar {
    fn default() -> Self {
        Self {
            playhead_sample: 0,
            playhead_tick: 0,
            sample_rate: 48_000,
            pending_seek_generation: 0,
            seeks: 0,
            requested_playing: None,
            last_seek_tick: None,
            taps: Vec::new(),
            focus_tempo: false,
            show_clock: false,
            sections: Vec::new(),
            show_overview: false,
            suppress_overview: false,
            master_strip_shown: false,
            overview_grab: None,
            display: DisplayClock::default(),
        }
    }
}

/// Meters offered in the time-signature menu.
pub(crate) const TIME_SIGNATURES: [(u8, u8); 8] = [
    (2, 4),
    (3, 4),
    (4, 4),
    (5, 4),
    (6, 8),
    (7, 8),
    (9, 8),
    (12, 8),
];

/// Tempo from tap times: the average of the last (up to) four intervals, or `None`
/// until there are two taps.
pub(crate) fn tap_tempo(taps: &[f64]) -> Option<f64> {
    let recent = &taps[taps.len().saturating_sub(5)..];
    if recent.len() < 2 {
        return None;
    }
    let span = recent[recent.len() - 1] - recent[0];
    let interval = span / (recent.len() - 1) as f64;
    (interval > 0.0).then(|| (60.0 / interval).clamp(MIN_BPM, MAX_BPM))
}

/// Beat-pulse intensity: `1.0` on the beat, fading to `0` by 22% through it.
pub(crate) fn beat_pulse_intensity(playhead_tick: u64, ticks_per_beat: u64) -> f32 {
    let tpb = ticks_per_beat.max(1);
    let phase = (playhead_tick % tpb) as f32 / tpb as f32;
    if phase < 0.22 {
        1.0 - phase / 0.22
    } else {
        0.0
    }
}

/// Reads a typed tempo: "120", "120.5" or "120 BPM".
fn parse_bpm(text: &str) -> Option<f64> {
    let text = text.trim().to_ascii_lowercase();
    text.trim_end_matches("bpm").trim().parse().ok()
}

/// The loop start and end boxes.
const LOOP_BOX: egui::Vec2 = egui::vec2(38.0, 20.0);

/// Use the same editors in the strip and its narrow-screen overflow. They
/// must keep the same engine notifications and recording locks in either home.
fn timing_fields(
    ui: &mut egui::Ui,
    current: TimeSignature,
    meter: &SignatureMap,
    max_beats: u64,
    (start_beat, end_beat): (&mut u64, &mut u64),
    recording: bool,
    in_overflow: bool,
) -> (Option<TimeSignature>, egui::Response, egui::Response) {
    let mut chosen = None;
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 1.0;
        ui.label(theme::micro_heading("Meter"));
        if recording {
            ui.disable();
        }
        // Opening a second root popup would dismiss the overflow menu.
        // Offer every supported signature directly in two rows instead.
        let mut choices = |ui: &mut egui::Ui, row: &[(u8, u8)]| {
            for &(numerator, denominator) in row {
                let signature = TimeSignature {
                    numerator,
                    denominator,
                };
                let selected = signature == current;
                let name = format!("{numerator}/{denominator}");
                let clicked = if in_overflow {
                    ui.add(Button::new(name).small().fixed_width(38.0).toggled(
                        selected,
                        role::accent(),
                        OnStyle::Tint,
                    ))
                    .clicked()
                } else {
                    ui.selectable_label(selected, name).clicked()
                };
                if clicked && !recording && !selected {
                    chosen = Some(signature);
                    if !in_overflow {
                        ui.close();
                    }
                }
            }
        };
        if in_overflow {
            ui.spacing_mut().item_spacing = egui::vec2(3.0, 3.0);
            for row in TIME_SIGNATURES.chunks(4) {
                ui.horizontal(|ui| choices(ui, row));
            }
        } else {
            theme::Dropdown::new(
                "transport_time_signature",
                format!("{}/{}", current.numerator, current.denominator),
            )
            .small()
            .width(62.0)
            .tooltip("Edit the meter active at the playhead")
            .show(ui, |ui| choices(ui, &TIME_SIGNATURES));
        }
    });
    theme::divider_v(ui, 32.0);
    let (start, end) = ui
        .vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.label(theme::micro_heading("Loop"));
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                // Like the Loop toggle, the loop range is locked
                // while recording (loop passes become takes).
                if recording {
                    ui.disable();
                }
                let start_resp = theme::value_box_sized(
                    ui,
                    LOOP_BOX,
                    egui::DragValue::new(start_beat)
                        .update_while_editing(false)
                        .range(0..=max_beats - 1)
                        .speed(0.2)
                        .custom_formatter(|v, _| format_loop_start(v as u64, meter))
                        .custom_parser(|text| parse_loop_start(text, meter)),
                )
                .on_hover_text("Loop start: bar or bar.beat (2 or 2.3)");
                ui.label(
                    egui::RichText::new("–")
                        .size(13.0)
                        .color(palette::text_muted()),
                );
                let end_resp = theme::value_box_sized(
                    ui,
                    LOOP_BOX,
                    egui::DragValue::new(end_beat)
                        .update_while_editing(false)
                        .range(1..=max_beats)
                        .speed(0.2)
                        .custom_formatter(|v, _| format_loop_end(v as u64, meter))
                        .custom_parser(|text| parse_loop_end(text, meter)),
                )
                .on_hover_text("Loop end, inclusive: bar or bar.beat (4 = through bar 4)");
                (start_resp, end_resp)
            })
            .inner
        })
        .inner;
    (chosen, start, end)
}

fn tap_button(ui: &mut egui::Ui, taps: &mut Vec<f64>, value: &mut f64, out: &mut TransportOutput) {
    let now = ui.input(|i| i.time);
    if ui
        .add(
            Button::new("Tap")
                .small()
                .tooltip("Tap in time (2+ taps) to set the tempo"),
        )
        .clicked()
    {
        if taps.last().is_some_and(|&last| now - last > 2.0) {
            taps.clear();
        }
        taps.push(now);
        if taps.len() > 8 {
            taps.remove(0);
        }
        if let Some(bpm) = tap_tempo(taps) {
            *value = (bpm * 10.0).round() / 10.0;
            out.discrete_edited = true;
        }
    }
}

fn toggles(
    ui: &mut egui::Ui,
    transport: &mut TransportState,
    metronome_enabled: &mut bool,
    recording: bool,
    out: &mut TransportOutput,
    tx: Option<&mut EngineCommands>,
) {
    let loop_on = transport.loop_region.enabled;
    let click_on = *metronome_enabled;
    let click_resp = ui.add(
        Button::icon(Icon::Metronome)
            .large()
            .min_width(40.0)
            .toggled(click_on, role::METRONOME, OnStyle::Tint)
            .tooltip("Metronome (the count-in always clicks)"),
    );
    if click_resp.clicked() {
        *metronome_enabled = !click_on;
        out.metronome_changed = true;
    }

    {
        let loop_resp = ui.add_enabled(
            !recording,
            Button::icon(Icon::Loop)
                .large()
                .min_width(40.0)
                .toggled(loop_on, role::LOOP, OnStyle::Tint)
                .icon_color(if loop_on {
                    role::LOOP
                } else {
                    palette::text_muted()
                })
                .accessible_label("Loop")
                .tooltip("Repeat the loop range during playback"),
        );
        if loop_resp.clicked() {
            transport.loop_region.enabled = !loop_on;
            if let Some(tx) = tx {
                tx.send(Command::SetLoopEnabled(transport.loop_region.enabled));
            }
            out.discrete_edited = true;
        }
    }
}

pub(crate) fn automation_settings(
    ui: &mut egui::Ui,
    mode: &mut AutoWriteMode,
    touch_return_ms: &mut f32,
    follow: &mut bool,
) {
    ui.set_min_width(260.0);
    ui.label(theme::heading("Automation"));
    ui.add_space(2.0);
    for (value, detail) in crate::auto_write::AUTOMATION_MODES {
        let name = crate::auto_write::automation_mode_label(value);
        let selected = *mode == value;
        let response = ui.add(
            egui::Button::selectable(selected, egui::RichText::new(name).strong())
                .right_text(
                    egui::RichText::new(detail)
                        .size(12.0)
                        .color(palette::text_faint()),
                )
                .min_size(egui::vec2(ui.available_width(), 24.0)),
        );
        if response.clicked() {
            *mode = value;
        }
    }
    if matches!(*mode, AutoWriteMode::Touch | AutoWriteMode::Trim) {
        ui.horizontal(|ui| {
            theme::caption(ui, "Return");
            ui.add(crate::theme::boxed(
                egui::DragValue::new(touch_return_ms)
                    .range(0.0..=2_000.0)
                    .speed(5.0)
                    .suffix(" ms"),
            ))
            .on_hover_text(
                "How long a released control glides back to the \
                 automation underneath",
            );
        });
    }
    ui.separator();
    crate::theme::checkbox(ui, follow, "Points follow clips")
        .on_hover_text("Automation points move, duplicate, and delete along with their clips");
}

impl TransportBar {
    /// Updates engine-owned runtime playhead fields from atomic telemetry.
    ///
    /// Uses the engine's acknowledged playback state and ignores stale positions during seeks.
    pub fn sync_from_telemetry(
        &mut self,
        telemetry: &TelemetrySnapshot,
        transport: &mut TransportState,
    ) {
        self.sample_rate = telemetry.sample_rate.max(1);
        if telemetry.applied_seek_generation >= self.pending_seek_generation {
            self.playhead_sample = telemetry.playhead_sample;
            self.playhead_tick = telemetry.playhead_tick;
            transport.playhead_tick = telemetry.playhead_tick;
            transport.playing = telemetry.playing;
            self.requested_playing = None;
        }
    }

    /// Advances the smoothed playhead to UI time `now` (call once per frame, after
    /// [`Self::sync_from_telemetry`]). `tempo` is only built when the engine's
    /// position changed.
    pub(crate) fn update_display_clock(
        &mut self,
        transport: &TransportState,
        now: f64,
        tempo: impl FnOnce() -> daw_core::TempoMap,
    ) {
        let clock = &mut self.display;
        if !transport.playing {
            *clock = DisplayClock::default();
            return;
        }
        let engine_tick = self.playhead_tick;
        if clock.anchor.is_none_or(|(tick, _)| tick != engine_tick) {
            let tempo = tempo();
            let rate = self.sample_rate.max(1);
            let sample = tempo.tick_to_sample(engine_tick, rate);
            clock.rate = (tempo.sample_to_tick_f64(sample + u64::from(rate), rate)
                - tempo.sample_to_tick_f64(sample, rate))
            .max(0.0);
            clock.anchor = Some((engine_tick, now));
        }
        let (anchor_tick, anchor_time) = clock.anchor.unwrap_or((engine_tick, now));
        // Never extrapolate far past the last report (a stalled stream stops).
        let measured = anchor_tick as f64 + (now - anchor_time).clamp(0.0, 0.1) * clock.rate;
        let predicted = clock.tick + (now - clock.last_time).clamp(0.0, 0.1) * clock.rate;
        let error = measured - predicted;
        clock.tick = if !clock.playing || error.abs() > clock.rate * 0.1 {
            // Start, seek or loop wrap: jump straight to the engine.
            measured
        } else {
            // Ease toward the engine without ever stepping backwards.
            (predicted + error * 0.25).max(clock.tick)
        };
        if transport.loop_region.enabled
            && engine_tick < transport.loop_region.end_tick
            && engine_tick >= transport.loop_region.start_tick
        {
            // Hold at the loop end until the engine wraps.
            clock.tick = clock
                .tick
                .min(transport.loop_region.end_tick.saturating_sub(1) as f64);
        }
        clock.last_time = now;
        clock.playing = true;
    }

    /// The playhead to draw: smoothed while playing, the engine's position otherwise.
    #[must_use]
    pub(crate) fn display_tick(&self) -> u64 {
        if self.display.playing {
            self.display.tick.max(0.0).round() as u64
        } else {
            self.playhead_tick
        }
    }

    /// Resets transient seek generation tracking when restarting the audio stream.
    pub fn reset_stream_state(&mut self, sample_rate: u32) {
        self.sample_rate = sample_rate.max(1);
        self.playhead_sample = 0;
        self.playhead_tick = 0;
        self.pending_seek_generation = 0;
        self.requested_playing = None;
        self.last_seek_tick = None;
    }

    /// Emits a generation-tagged `Command::SeekTick` and immediately updates UI playhead state.
    pub fn issue_seek_tick(
        &mut self,
        tick: u64,
        transport: &mut TransportState,
        cmd_tx: Option<&mut EngineCommands>,
    ) {
        self.playhead_tick = tick;
        self.seeks = self.seeks.wrapping_add(1);
        transport.playhead_tick = tick;
        if let Some(tx) = cmd_tx {
            self.pending_seek_generation = self.pending_seek_generation.saturating_add(1);
            tx.send(Command::SeekTick {
                tick,
                generation: self.pending_seek_generation,
            });
        }
    }

    /// Whether playback is running or has been requested (the engine may not have caught up).
    pub fn playing_target(&self, transport: &TransportState) -> bool {
        self.requested_playing.unwrap_or(transport.playing)
    }

    /// Starts or pauses playback unless that is already the requested state.
    pub fn set_playing(
        &mut self,
        transport: &mut TransportState,
        playing: bool,
        cmd_tx: Option<&mut EngineCommands>,
    ) {
        if self.playing_target(transport) != playing {
            self.toggle_play(transport, cmd_tx);
        }
    }

    /// Always queue a fresh transport fence, even if already stopped.
    /// The first frame after count-in may be the first UI poll of this pass.
    pub(crate) fn begin_count_in(&mut self, tx: &mut EngineCommands, beats: u32) -> u64 {
        self.requested_playing = Some(false);
        self.pending_seek_generation = self.pending_seek_generation.saturating_add(1);
        tx.send(Command::SetPlayingAcknowledged {
            playing: false,
            generation: self.pending_seek_generation,
        });
        tx.send(Command::StartCountIn { beats });
        self.pending_seek_generation
    }

    /// A real Punch In owns the start point even with zero pre-roll or an
    /// already rolling transport. Do not capture until the seek is acknowledged.
    pub(crate) fn begin_punch(
        &mut self,
        tick: u64,
        transport: &mut TransportState,
        tx: &mut EngineCommands,
    ) -> u64 {
        self.issue_seek_tick(tick, transport, Some(tx));
        self.set_playing(transport, true, Some(tx));
        self.pending_seek_generation
    }

    /// Toggles Play/Pause and dispatches the command to the audio engine.
    pub fn toggle_play(
        &mut self,
        transport: &mut TransportState,
        cmd_tx: Option<&mut EngineCommands>,
    ) {
        if let Some(tx) = cmd_tx {
            let playing = !self.playing_target(transport);
            self.requested_playing = Some(playing);
            self.pending_seek_generation = self.pending_seek_generation.saturating_add(1);
            tx.send(Command::SetPlayingAcknowledged {
                playing,
                generation: self.pending_seek_generation,
            });
        }
    }

    /// Stops playback and rewinds the playhead to loop start (or 0) with a monotonic generation.
    pub fn stop_and_rewind(
        &mut self,
        transport: &mut TransportState,
        cmd_tx: Option<&mut EngineCommands>,
    ) {
        let target_tick = if transport.loop_region.enabled {
            transport.loop_region.start_tick
        } else {
            0
        };
        self.playhead_tick = target_tick;
        transport.playhead_tick = target_tick;
        if let Some(tx) = cmd_tx {
            self.requested_playing = Some(false);
            self.pending_seek_generation = self.pending_seek_generation.saturating_add(1);
            tx.send(Command::StopAndRewind {
                generation: self.pending_seek_generation,
            });
        } else {
            transport.playing = false;
        }
    }

    /// Renders transport controls and live playhead readout bound directly to `transport`.
    #[allow(clippy::too_many_arguments)]
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        transport: &mut TransportState,
        timing: &TempoMap,
        points: &mut [daw_core::SignaturePoint],
        tracks: &[daw_core::Shared<daw_core::Track>],
        total_display_bars: u32,
        viewport: Option<(u64, u64)>,
        record: TransportRecordUi<'_>,
        mut master: TransportMasterUi<'_>,
        mut cmd_tx: Option<&mut EngineCommands>,
    ) -> TransportOutput {
        let mut out = TransportOutput::default();
        let meter = SignatureMap::new(transport.time_signature, points);
        let sig = meter.at(self.playhead_tick);
        let max_bars = total_display_bars.max(4);
        let width = ui.available_width();
        // Decide what fits from width alone. View, count-in, playback,
        // clipping, long destination names and offline mode never reflow the row.
        let tiny = width < 610.0;
        let short_readout = width < 810.0;
        let condensed = width < 1120.0;
        let inline_auto = width >= 920.0;
        let compact = width < 1360.0;
        // The Mixer has no overview row, so its header always has room for one.
        let inline = !self.show_overview || self.suppress_overview;
        let recording =
            record.session.is_some() || record.recording || record.count_in_beats_left.is_some();
        // At high zoom keep the dropdown (and its full accessible name)
        // without spending the meter and More button's space on track text.
        let (button_w, record_w, destination_w) = if width < 448.0 {
            (32.0, 48.0, 24.0)
        } else if tiny {
            (32.0, 48.0, 96.0)
        } else if short_readout {
            (36.0, 54.0, 110.0)
        } else if compact {
            (40.0, 60.0, 120.0)
        } else {
            (60.0, 72.0, 144.0)
        };

        ui.allocate_ui_with_layout(egui::vec2(width, 54.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = if tiny { 3.0 } else { 6.0 };
            let audio_ready = cmd_tx.is_some();

            // Play ↔ Pause: one fixed-size icon button whose glyph morphs.
            let playing_target = self.playing_target(transport);
            // Springs into the pause bars with one small stretch; never undershoots
            // past the triangle, whose tip would fold over itself.
            let morph = crate::motion::spring(
                ui.ctx(),
                egui::Id::NULL.with("transport_play_morph"),
                if playing_target { 1.0 } else { 0.0 },
                crate::motion::Spring::MORPH,
            )
            .clamp(0.0, 1.15);
            let play = Button::icon(Icon::Play)
                .large()
                .min_width(button_w)
                .morph(morph)
                .toggled(transport.playing, role::PLAY, OnStyle::Solid)
                .acts()
                .tooltip(crate::CommandId::Play.hint(ui.ctx(),if playing_target { "Pause" } else { "Play" }));
            let play_resp = ui
                .add_enabled(
                    (audio_ready && !recording) || record.midi_learn_mode,
                    play,
                )
                .on_disabled_hover_text(if audio_ready {
                    "Stop recording first"
                } else {
                    "Choose an audio output in Audio & MIDI to enable playback"
                });
            if record.midi_learn_mode {
                crate::midi_learn::paint_learn_overlay(
                    ui,
                    play_resp.rect,
                    record.midi_learn_target
                        == Some(daw_core::MidiLearnTarget::TransportPlay),
                    record.learn_badges[0].as_deref(),
                );
            }
            crate::motion::ripple_on_rise(
                ui,
                egui::Id::NULL.with("transport_play_ripple"),
                playing_target,
                play_resp.rect,
                f32::from(Size::Large.radius()),
                role::PLAY,
            );
            if play_resp.clicked() {
                if record.midi_learn_mode {
                    out.learn_transport = Some(TransportLearnTarget::Play);
                } else {
                    out.play_toggled = true;
                }
            }

            let stop_resp = ui.add(
                Button::icon(Icon::Stop)
                    .large()
                    .min_width(button_w)
                    .tooltip("Stop and return to the start"),
            );
            if record.midi_learn_mode {
                crate::midi_learn::paint_learn_overlay(
                    ui,
                    stop_resp.rect,
                    record.midi_learn_target
                        == Some(daw_core::MidiLearnTarget::TransportStop),
                    record.learn_badges[1].as_deref(),
                );
            }
            if stop_resp.clicked() {
                if record.midi_learn_mode {
                    out.learn_transport = Some(TransportLearnTarget::Stop);
                } else {
                    out.stopped = true;
                }
            }

            // Record: red when armed for capture, pulsing while recording, flashing on
            // each count-in beat with the beats left shown beside the dot.
            let counting = record.count_in_beats_left;
            let rec_text = counting.map_or_else(String::new, |beats| beats.to_string());
            let active = recording;
            let glow = if record.recording {
                0.35 + 0.65 * theme::pulse(ui.ctx(), 1.0)
            } else if counting.is_some() {
                record.count_in_flash
            } else {
                0.0
            };
            let rec = Button::new(rec_text)
                .with_icon(Icon::Record)
                .large()
                // Wide enough for the dot plus a two-digit count-in, so it never resizes.
                .fixed_width(record_w)
                .toggled(active, role::RECORD, OnStyle::Solid)
                .acts()
                .corners(egui::CornerRadius {
                    nw: Size::Large.radius(),
                    sw: Size::Large.radius(),
                    ne: 0,
                    se: 0,
                })
                .glow(glow)
                .accessible_label(match counting {
                    Some(beats) => format!("Cancel count-in, {beats} beats left"),
                    None if record.recording => "Stop recording".to_owned(),
                    None if recording => "Cancel pre-roll".to_owned(),
                    None => "Record armed tracks".to_owned(),
                })
                .tooltip(if record.recording {
                    "Stop recording"
                } else if counting.is_some() {
                    "Counting in — click to cancel"
                } else if recording {
                    "Pre-roll — click to cancel"
                } else {
                    "Record all armed tracks or the selected track if none are armed"
                });
            let options = ui
                .allocate_ui_with_layout(
                    egui::vec2(record_w + 1.0 + destination_w, Size::Large.height()),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        let rec_resp = ui
                            .add_enabled(audio_ready || record.midi_learn_mode, rec)
                            .on_disabled_hover_text("Choose an audio output before recording");
                        if record.midi_learn_mode {
                            crate::midi_learn::paint_learn_overlay(
                                ui,
                                rec_resp.rect,
                                record.midi_learn_target
                                    == Some(daw_core::MidiLearnTarget::TransportRecord),
                                record.learn_badges[2].as_deref(),
                            );
                        }
                        if rec_resp.clicked() {
                            if record.midi_learn_mode {
                                out.learn_transport = Some(TransportLearnTarget::Record);
                            } else {
                                out.record_toggled = true;
                            }
                        }
                        if !active && audio_ready {
                            // Idle record dot stays red so the button reads as "record",
                            // and squeezes with the button's own glyph when pressed.
                            let squeeze = crate::motion::current(
                                ui.ctx(),
                                rec_resp.id.with("icon_press"),
                            )
                            .unwrap_or(0.0);
                            theme::paint_icon(
                                ui.painter(),
                                Icon::Record,
                                rec_resp.rect.center(),
                                14.0 * (1.0 - 0.14 * squeeze),
                                role::RECORD_ICON,
                            );
                        }
                        crate::motion::ripple_on_rise(
                            ui,
                            egui::Id::NULL.with("transport_record_ripple"),
                            record.recording,
                            rec_resp.rect,
                            f32::from(Size::Large.radius()),
                            role::RECORD,
                        );

                        destination_button(ui, destination_w + 1.0, &record, tracks, &meter)
                    },
                )
                .inner;
            let mode = *record.auto_write_mode;
            // Reading is the normal state; the mode shows here while it will write.
            // Transport > Automation holds the same settings at any time.
            if inline_auto && mode != AutoWriteMode::Read {
                let label = match mode {
                    AutoWriteMode::Read => "Auto Read",
                    AutoWriteMode::Touch => "Auto Touch",
                    AutoWriteMode::Latch => "Auto Latch",
                    AutoWriteMode::Write => "Auto Write",
                    AutoWriteMode::Trim => "Auto Trim",
                };
                let resp = ui.add(
                    Button::new(label)
                        .small()
                        .menu()
                        .fixed_width(100.0)
                        .toggled(mode != AutoWriteMode::Read, if record.auto_write_writing { role::RECORD } else { role::AUTO_PARAM }, OnStyle::Tint)
                        .tooltip("Automation: write mode and how points follow clips"),
                );
                // The one home for automation settings, visible in every view.
                egui::Popup::menu(&resp)
                    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                    .show(|ui| {
                        automation_settings(ui, record.auto_write_mode, record.touch_return_ms, record.auto_follow);
                    });
            }
            // Appears once there is a phrase to keep. Its space stays reserved so
            // the row doesn't move under the pointer while someone plays.
            if !compact && ui
                .add_visible(
                    record.capture_ready && !recording,
                    Button::new("Capture MIDI")
                        .small()
                        .tooltip(
                            "Keep your recent phrase on the instruments you played, including notes held across a loop",
                        ),
                )
                .clicked()
            {
                out.capture_clicked = true;
            }
            egui::Popup::menu(&options)
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .show(|ui| {
                    ui.set_width(320.0);
                    egui::ScrollArea::vertical().id_salt("record_settings")
                        .max_height((ui.ctx().content_rect().bottom() - options.rect.bottom() - 24.0).max(96.0))
                        .show(ui, |ui| {
                    ui.label(theme::heading("Record"));
                    if compact && ui.add_enabled(record.capture_ready && !recording, Button::new("Capture Recent MIDI").tooltip("Keep your phrase on the instruments you played"))
                        .on_disabled_hover_text("Play some notes first, then capture them").clicked() {
                        out.capture_clicked=true;
                        ui.close();
                    }
                    ui.set_max_width(320.0);
                    if let Some(track) = tracks.iter().find(|t| Some(t.id) == record.target_id) {
                        ui.label(format!("Rec Input for {}", track.name));
                        ui.add_enabled_ui(record.session.is_none(), |ui| {
                            theme::segmented(
                                ui,
                                "record_source",
                                record.record_audio,
                                &[(false, "MIDI"), (true, "Audio In")],
                                Size::Small,
                            );
                        });
                    }
                    let mut has_audio = false;
                    let mut has_midi = false;
                    egui::ScrollArea::vertical()
                        .id_salt("record_destinations")
                        .max_height(96.0)
                        .show(ui, |ui| {
                            for track in tracks.iter().filter(|t| {
                                record.session.map_or_else(
                                    || t.accepts_clips() && (t.armed || Some(t.id) == record.target_id),
                                    |s| s.includes(t.id),
                                )
                            }) {
                                let label = if Some(track.id) == record.target_id {
                                    record.audio_channel_label.clone().filter(|_| *record.record_audio)
                                } else {
                                    crate::recording::audio_map(track.input_source).map(|map| map.label())
                                };
                                has_audio |= label.is_some();
                                has_midi |= label.is_none();
                                ui.weak(format!("{} / {}", track.name, label.as_deref().unwrap_or("MIDI")));
                            }
                        });
                    ui.weak("Set each track's Rec Input in the inspector.");
                    if has_audio || *record.monitor_audio {
                        ui.label(record.audio_input_name.as_deref().unwrap_or("System default"));
                        ui.horizontal(|ui| {
                            let (icon_rect, _) = ui
                                .allocate_exact_size(egui::vec2(16.0, 16.0), egui::Sense::hover());
                            theme::paint_icon(
                                ui.painter(),
                                Icon::Mic,
                                icon_rect.center(),
                                13.0,
                                palette::text_muted(),
                            );
                            if crate::theme::checkbox(
ui,record.monitor_audio, "Monitor input")
                                .on_hover_text(
                                    "Hear armed audio tracks with their Monitor switch on. \
                                     Use headphones: speakers can feed back into a microphone.",
                                )
                                .clicked()
                            {
                                out.monitor_toggled = true;
                            }
                        });
                        if ui
                            .add(Button::new("Audio & MIDI Settings…").small())
                            .clicked()
                        {
                            out.open_audio_settings = true;
                            ui.close();
                        }
                    }
                    if has_midi {
                        let mut overdub = *record.midi_overdub;
                        if theme::segmented(
                            ui,
                            "record_midi_mode",
                            &mut overdub,
                            &[(false, "Replace"), (true, "Overdub")],
                            Size::Small,
                        ) {
                            *record.midi_overdub = overdub;
                        }
                        theme::help_text(
                            ui,
                            "Replace keeps earlier passes in the clip's take menu. Overdub adds the new notes to them.",
                        );
                    }
                    ui.add_space(6.0);
                    ui.label(theme::heading("Auto Punch"));
                    ui.label(crate::punch::label(*record.punch_region, &meter));
                    ui.add_enabled_ui(!record.punch_locked, |ui| {
                        ui.horizontal(|ui| {
                            let punch_in = crate::theme::checkbox(ui, &mut record.punch_region.punch_in, "Punch In");
                            let punch_out = crate::theme::checkbox(ui, &mut record.punch_region.punch_out, "Punch Out");
                            if (punch_in.changed() || punch_out.changed())
                                && crate::punch::active(*record.punch_region)
                                && !record.punch_region.is_valid()
                            {
                                let (start, end) = crate::punch::seeded(
                                    record.loop_region,
                                    record.playhead_tick,
                                    &meter,
                                );
                                record.punch_region.start_tick = start;
                                record.punch_region.end_tick = end;
                            }
                            if ui
                                .add_enabled(record.loop_region.is_valid(),
                                    Button::new("Set Punch = Loop").small())
                                .on_disabled_hover_text("Set a valid loop range first")
                                .clicked()
                            {
                                *record.punch_region = crate::punch::both(
                                    record.loop_region.start_tick,
                                    record.loop_region.end_tick,
                                );
                            }
                        });
                    });
                    if record.punch_locked {
                        theme::help_text(ui, crate::punch::LOCKED);
                    } else {
                        theme::help_text(ui, "Drag with Ctrl/⌘+Shift on the arrangement ruler to set a range without changing Loop.");
                    }
                    ui.add_space(6.0);
                    ui.label(theme::heading("Count-in"));
                    let mut bars = *record.count_in_bars;
                    if theme::segmented(
                        ui,
                        "count_in",
                        &mut bars,
                        &[(0, "Off"), (1, "1 bar"), (2, "2 bars")],
                        Size::Small,
                    ) {
                        *record.count_in_bars = bars;
                    }
                    ui.label(theme::heading("Pre-Roll"));
                    let mut pre_roll = *record.pre_roll_bars;
                    if theme::segmented(
                        ui,
                        "pre_roll",
                        &mut pre_roll,
                        &[(0, "Off"), (1, "1 bar"), (2, "2 bars")],
                        Size::Small,
                    ) {
                        *record.pre_roll_bars = pre_roll.min(4);
                    }
                    ui.add_space(6.0);
                    ui.label(theme::heading("Metronome level"));
                    let mut percent = *record.metronome_gain * 100.0;
                    ui.horizontal(|ui| {
                        let resp = ui.add(
                            theme::Slider::new(&mut percent, 0.0..=100.0)
                                .width(150.0)
                                .label("Metronome level"),
                        );
                        ui.label(format!("{percent:.0} %"));
                        if resp.changed() {
                            *record.metronome_gain = percent / 100.0;
                            out.metronome_changed = true;
                        }
                    });
                        });
                });

            // Loop range values, edited in the readout capsule below; the toggle
            // itself sits here beside the metronome. From/To read and edit as
            // "bar" or "bar.beat" (To is the last beat included).
            let loop_on = transport.loop_region.enabled;
            let ticks_per_beat = sig.ticks_per_beat().max(1);
            let max_beats = meter.beat_index(meter.bar_tick(u64::from(max_bars) + 16));
            let region = transport.loop_region;
            let mut start_beat = meter.beat_index(region.start_tick).min(max_beats - 1);
            let mut end_beat = (meter.beat_index(region.end_tick.saturating_sub(1)) + 1)
                .clamp(start_beat + 1, max_beats);

            if !tiny {
                toggles(ui, transport, record.metronome_enabled, recording, &mut out, cmd_tx.as_deref_mut());
                ui.add_space(4.0);
            }

            // One recessed readout capsule: POSITION / TEMPO / METER / LOOP share a
            // matte BG0 well, the same cell height, and 1 px hairline dividers.
            let readout = if self.show_clock {
                format_clock(self.playhead_tick, timing)
            } else {
                meter.position(self.playhead_tick).to_string()
            };
            let mut range_edit = None;
            let mut timing_tools = |ui: &mut egui::Ui| {
                timing_fields(ui, sig, &meter, max_beats, (&mut start_beat, &mut end_beat), recording, condensed)
            };
            let (state, state_color) = if !audio_ready {
                ("OFFLINE", role::ON_DANGER_CONTAINER)
            } else if record.recording {
                ("RECORDING", role::ON_DANGER_CONTAINER)
            } else if counting.is_some() {
                ("COUNT IN", role::ON_DANGER_CONTAINER)
            } else if recording {
                ("PRE-ROLL", role::ON_DANGER_CONTAINER)
            } else if playing_target {
                ("PLAYING", role::PLAY)
            } else if self.playhead_tick > 0 && !(loop_on && self.playhead_tick == region.start_tick) {
                ("PAUSED", role::display())
            } else {
                ("STOPPED", palette::text_muted())
            };
            egui::Frame::new()
                .fill(palette::bg0())
                .stroke(egui::Stroke::new(1.0, theme::alpha(theme::palette::HIGHLIGHT, 20)))
                .corner_radius(egui::CornerRadius::same(theme::radius::MD))
                .inner_margin(egui::Margin::symmetric(if short_readout { 4 } else { 10 }, 6))
                .show(ui, |ui| {
                    ui.horizontal_centered(|ui| {
                        ui.spacing_mut().item_spacing.x = if short_readout { 3.0 } else { 8.0 };
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 1.0;
                            ui.label(theme::micro_heading(state).color(state_color));
                            ui.allocate_ui_with_layout(
                                egui::vec2(if short_readout { 72.0 } else { 104.0 }, 20.0),
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    let clicked = ui
                                        .add(
                                            egui::Label::new(
                                                egui::RichText::new(readout.clone())
                                                    .monospace()
                                                    .size(if short_readout { 12.0 } else { 15.0 })
                                                    .color(role::display()),
                                            )
                                            .truncate()
                                            .sense(egui::Sense::click()),
                                        )
                                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                                        .on_hover_text(if self.show_clock {
                                            "Minutes : seconds · click for bar : beat : tick"
                                        } else {
                                            "Bar : beat : tick · click for minutes : seconds"
                                        })
                                        .clicked();
                                    if clicked {
                                        self.show_clock = !self.show_clock;
                                    }
                                    if short_readout {
                                        return;
                                    }
                                    // Beat-pulse dot: lit at each beat's start,
                                    // green playing / red recording / gray stopped.
                                    let pulse =
                                        beat_pulse_intensity(u64::from(meter.position(self.playhead_tick).tick), ticks_per_beat);
                                    let (dot_rect, _) = ui.allocate_exact_size(
                                        egui::vec2(12.0, 20.0),
                                        egui::Sense::hover(),
                                    );
                                    let dot_color = if record.recording {
                                        role::RECORD
                                    } else if playing_target {
                                        role::ONLINE
                                    } else {
                                        palette::text_faint()
                                    };
                                    let alpha = if playing_target || record.recording {
                                        (0.25 + 0.75 * pulse).clamp(0.0, 1.0)
                                    } else {
                                        0.35
                                    };
                                    ui.painter().circle_filled(
                                        dot_rect.center(),
                                        2.5 + 2.0 * pulse,
                                        dot_color.gamma_multiply(alpha),
                                    );
                                },
                            );
                        });
                        theme::divider_v(ui, 32.0);
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 1.0;
                            ui.label(theme::micro_heading(if short_readout {
                                "BPM"
                            } else {
                                "Tempo"
                            }));
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                // Tempo is locked while a take is recording: the
                                // take's timing is measured against it.
                                if recording {
                                    ui.disable();
                                }
                                // The unit is part of the text, so both are set in the
                                // same face and sit in the middle of the box together.
                                let unit = if short_readout { "" } else { " BPM" };
                                let bpm = transport.bpm;
                                let bpm_resp = theme::value_box_sized(
                                    ui,
                                    egui::vec2(if short_readout { 54.0 } else { 80.0 }, 20.0),
                                    egui::DragValue::new(&mut transport.bpm)
                                        .update_while_editing(false)
                                        .range(MIN_BPM..=MAX_BPM)
                                        .speed(0.2)
                                        .fixed_decimals(1)
                                        .custom_formatter(move |v, _| format!("{v:.1}{unit}"))
                                        .custom_parser(theme::keep_unedited(
                                            bpm,
                                            format!("{bpm:.1}{unit}"),
                                            parse_bpm,
                                        )),
                                )
                                    .on_hover_text(
                                        "Drag or click to set the tempo at the start of the song",
                                    );
                                if std::mem::take(&mut self.focus_tempo) && !recording {
                                    bpm_resp.request_focus();
                                }
                                if bpm_resp.dragged() {
                                    out.gesture_active = true;
                                } else if bpm_resp.changed() {
                                    out.discrete_edited = true;
                                }
                                if !short_readout {
                                    tap_button(ui, &mut self.taps, &mut transport.bpm, &mut out);
                                }
                            });
                        });
                        if !condensed {
                            theme::divider_v(ui, 32.0);
                            range_edit = Some(timing_tools(ui));
                        }
                    });
                });
            // Reserve the level meter and an unambiguous way to reach the
            // fader before spending any remaining width on song navigation.
            let room = ui.available_width();
            let card_width = if self.show_overview { 340.0 } else { 480.0 };
            let can_seek = !(recording || out.stopped);
            if condensed || room < card_width {
                let gap = ui.spacing().item_spacing.x;
                let menu_w = if room < 152.0 { 32.0 } else { 78.0 };
                let meter_w = (room - menu_w - gap - 3.0).clamp(24.0, 96.0);
                let lead = room - menu_w - meter_w - 2.0 * gap - 2.0;
                if inline && lead >= 120.0 {
                    out.overview_tick = ui.allocate_ui_with_layout(
                        egui::vec2(lead, 28.0),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| self.draw_bar_progress(ui, transport, tracks, &meter, max_bars,
                            viewport, can_seek, cmd_tx.as_deref_mut()),
                    ).inner;
                } else {
                    ui.add_space((lead + gap).max(0.0));
                }
                draw_master_meter(ui, &mut master, meter_w, false);
                let more = if menu_w == 32.0 {
                    Button::icon(Icon::MoreVert).large().accessible_label("More transport controls")
                } else {
                    Button::new(if condensed { "More" } else { "Master" }).menu()
                };
                let response = ui.add(more.fixed_width(menu_w)
                    .toggled(!inline_auto && mode != AutoWriteMode::Read,
                        if record.auto_write_writing { role::RECORD } else { role::AUTO_PARAM }, OnStyle::Tint)
                    .tooltip(if condensed { "Master output, timing and transport options" } else { "Master volume and output meters" }));
                egui::Popup::menu(&response)
                    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                    .show(|ui| {
                        ui.set_width(336.0);
                        egui::ScrollArea::vertical().id_salt("transport_more")
                            .max_height((ui.ctx().content_rect().bottom() - response.rect.bottom() - 24.0).max(96.0))
                            .show(ui, |ui| {
                                if short_readout {
                                    ui.horizontal(|ui| {
                                        if tiny {
                                            toggles(ui, transport, record.metronome_enabled, recording, &mut out, cmd_tx.as_deref_mut());
                                        }
                                        ui.add_enabled_ui(!recording, |ui| {
                                            tap_button(ui, &mut self.taps, &mut transport.bpm, &mut out);
                                        });
                                    });
                                }
                                if condensed {
                                    range_edit = Some(ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 8.0;
                                        timing_tools(ui)
                                    }).inner);
                                    ui.separator();
                                }
                                master_controls(ui, master, cmd_tx.as_deref_mut(), &mut out, false, |_, _| ());
                                if !inline_auto {
                                    ui.separator();
                                    automation_settings(ui, record.auto_write_mode, record.touch_return_ms, record.auto_follow);
                                }
                            });
                    });
            } else {
                let wide = room >= 680.0;
                if room >= 360.0 && inline && self.master_strip_shown {
                    out.overview_tick = overview_card(ui, |ui| {
                        self.draw_bar_progress(
                            ui, transport, tracks, &meter, max_bars, viewport, can_seek,
                            cmd_tx.as_deref_mut(),
                        )
                    });
                } else {
                let mut card_out = TransportOutput::default();
                let overview_tick = master_controls(
                    ui,
                    master,
                    cmd_tx.as_deref_mut(),
                    &mut card_out,
                    wide,
                    |ui, cmd_tx| {
                        (inline && ui.available_width() >= 120.0).then(|| {
                            self.draw_bar_progress(
                                ui,
                                transport,
                                tracks,
                                &meter,
                                max_bars,
                                viewport,
                                can_seek, cmd_tx,
                            )
                        })
                    },
                );
                out.overview_tick = overview_tick.flatten();
                out.gesture_active |= card_out.gesture_active;
                out.discrete_edited |= card_out.discrete_edited;
                out.master_volume_written = card_out.master_volume_written;
                }
            }

            if let Some((chosen, start_resp, end_resp)) = range_edit {
                if let Some(signature) = chosen {
                    if let Some(point) = points.iter_mut().rev().find(|p| p.tick <= self.playhead_tick) {
                        point.signature = signature;
                    } else {
                        transport.time_signature = signature;
                    }
                    if let Some(tx) = cmd_tx.as_deref_mut() {
                        tx.send(Command::SwapSignatureMap(SignatureMap::new(
                            transport.time_signature,
                            points,
                        )));
                    }
                    out.discrete_edited = true;
                }
                let loop_range_changed = start_resp.changed() || end_resp.changed();
                if start_resp.dragged()
                    || start_resp.is_pointer_button_down_on()
                    || end_resp.dragged()
                    || end_resp.is_pointer_button_down_on()
                {
                    out.gesture_active = true;
                } else if loop_range_changed {
                    out.discrete_edited = true;
                }
                if loop_range_changed {
                    // Only the edited end moves, so the other keeps any sub-beat position.
                    let mut start_tick = if start_resp.changed() {
                        meter.beat_tick(start_beat)
                    } else {
                        region.start_tick
                    };
                    let mut end_tick = if end_resp.changed() {
                        meter.beat_tick(end_beat)
                    } else {
                        region.end_tick
                    };
                    if end_tick <= start_tick {
                        if start_resp.changed() {
                            end_tick = meter.beat_tick(start_beat+1);
                        } else {
                            start_tick = meter.beat_tick(end_beat.saturating_sub(1));
                        }
                    }
                    transport.loop_region.start_tick = start_tick;
                    transport.loop_region.end_tick = end_tick;
                    if let Some(tx) = cmd_tx.as_deref_mut() {
                        tx.send(Command::SetLoopRange {
                            start_tick,
                            end_tick,
                        });
                    }
                }
            }
        });

        // Interactive bar progress & click-to-seek strip.
        if !self.show_overview || self.suppress_overview {
            return out;
        }
        ui.add_space(4.0);
        out.overview_tick = self.draw_bar_progress(
            ui,
            transport,
            tracks,
            &meter,
            max_bars,
            viewport,
            !(recording || out.stopped),
            cmd_tx,
        );
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_bar_progress(
        &mut self,
        ui: &mut egui::Ui,
        transport: &mut TransportState,
        tracks: &[daw_core::Shared<daw_core::Track>],
        meter: &SignatureMap,
        total_display_bars: u32,
        viewport: Option<(u64, u64)>,
        can_seek: bool,
        cmd_tx: Option<&mut EngineCommands>,
    ) -> Option<u64> {
        let total_ticks = meter.bar_tick(u64::from(total_display_bars.max(4)));
        let desired_size = egui::vec2(ui.available_width().max(120.0), 28.0);
        let (rect, resp) = ui.allocate_exact_size(desired_size, egui::Sense::click_and_drag());
        let resp = resp
            .on_hover_text("Click to seek · drag the highlighted window to scroll the arrangement");
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Song overview"));
        let mut navigate_to = None;

        if resp.hovered() || resp.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }

        if (resp.clicked() || resp.dragged())
            && let Some(pointer_pos) = resp.interact_pointer_pos()
            && crate::modal_focus::editors_enabled(ui.ctx())
        {
            let tick_at = |pos: egui::Pos2| {
                let frac = ((pos.x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0);
                (f64::from(frac) * total_ticks as f64).round() as u64
            };
            let seek_tick = tick_at(pointer_pos);
            // Grab the visible window where it was pressed (or by its middle when the press
            // lands outside it) so dragging pans smoothly instead of jumping.
            if resp.drag_started() {
                let press = ui
                    .input(|i| i.pointer.press_origin())
                    .map_or(seek_tick, tick_at);
                self.overview_grab = Some(match viewport {
                    Some((start, end)) if (start..=end).contains(&press) => press - start,
                    Some((start, end)) => (end - start) / 2,
                    None => 0,
                });
            }
            let target = seek_tick.saturating_sub(self.overview_grab.unwrap_or(0));
            if resp.clicked() || resp.drag_started() || self.last_seek_tick != Some(target) {
                self.last_seek_tick = Some(target);
                navigate_to = resp.dragged().then_some(target);
                // A plain click seeks. Dragging the overview pans the arranger.
                if resp.clicked() && can_seek {
                    self.issue_seek_tick(seek_tick, transport, cmd_tx);
                    if let Some((start, end)) = viewport
                        && !(start..end).contains(&seek_tick)
                    {
                        navigate_to = Some(seek_tick.saturating_sub((end - start) / 2));
                    }
                }
            }
        } else if !resp.dragged() {
            self.last_seek_tick = None;
            self.overview_grab = None;
        }

        let painter = ui.painter_at(rect);
        // A minimap, not a second ruler: quiet background, small labels, loop as a thin band.
        painter.rect_filled(rect, 3.0, theme::palette::bg1());
        painter.rect_stroke(
            rect,
            3.0,
            egui::Stroke::new(1.0, theme::palette::BORDER),
            egui::StrokeKind::Inside,
        );

        let total_f = total_ticks as f32;

        // Loop region highlight.
        if transport.loop_region.enabled && transport.loop_region.is_valid() {
            let start_frac = (transport.loop_region.start_tick.min(total_ticks) as f32) / total_f;
            let end_frac = (transport.loop_region.end_tick.min(total_ticks) as f32) / total_f;
            let loop_rect = egui::Rect::from_min_max(
                egui::pos2(rect.left() + rect.width() * start_frac, rect.top()),
                egui::pos2(rect.left() + rect.width() * end_frac, rect.bottom()),
            );
            painter.rect_filled(
                egui::Rect::from_min_max(
                    loop_rect.left_top(),
                    egui::pos2(loop_rect.right(), loop_rect.top() + 2.0),
                ),
                1.0,
                theme::role::LOOP.gamma_multiply(0.8),
            );
        }

        // Beat & bar grid ticks across the full project extent.
        let total_beats = meter.beat_index(total_ticks);
        let min_label_spacing = 56.0;
        let label_count = (rect.width() / min_label_spacing).max(1.0) as u64;
        let bar_step = u64::from(total_display_bars)
            .div_ceil(label_count)
            .max(1)
            .next_power_of_two();
        let detailed = rect.width() / total_beats as f32 >= 8.0;
        let last = if detailed {
            total_beats
        } else {
            u64::from(total_display_bars)
        };
        for index in (0..=last).step_by(if detailed { 1 } else { bar_step as usize }) {
            let tick = if detailed {
                meter.beat_tick(index)
            } else {
                meter.bar_tick(index)
            };
            let bar = meter.bar_index(tick);
            let x = rect.left() + rect.width() * (tick as f32 / total_f);
            let is_bar = meter.bar_tick(bar) == tick;
            let color = if is_bar {
                theme::palette::BORDER
            } else {
                theme::palette::bg2()
            };
            painter.line_segment(
                [egui::pos2(x, rect.top()), egui::pos2(x, rect.bottom())],
                egui::Stroke::new(if is_bar { 1.5 } else { 1.0 }, color),
            );
            if self.sections.is_empty()
                && is_bar
                && tick < total_ticks
                && bar.is_multiple_of(bar_step)
            {
                let bar_num = bar + 1;
                painter.text(
                    egui::pos2(x + 4.0, rect.top() + 8.0),
                    egui::Align2::LEFT_CENTER,
                    bar_num.to_string(),
                    egui::FontId::proportional(10.5),
                    theme::palette::text_faint(),
                );
            }
        }

        // Keep the lower half for clip activity. Names only appear when they fit.
        let x = |tick: u64| rect.left() + rect.width() * (tick.min(total_ticks) as f32 / total_f);
        for section in &self.sections {
            let span = egui::Rect::from_min_max(
                egui::pos2(x(section.start_tick), rect.top() + 2.0),
                egui::pos2(x(section.end_tick) - 1.0, rect.top() + 14.0),
            );
            if !span.is_positive() {
                continue;
            }
            let color = crate::timeline::section_color(&section.name);
            painter.rect_filled(span, 2.0, theme::mix(palette::bg1(), color, 0.38));
            painter.vline(span.left(), span.y_range(), egui::Stroke::new(1.5, color));
            let label = painter.layout_no_wrap(
                section.name.clone(),
                egui::FontId::new(10.5, theme::semibold()),
                palette::text(),
            );
            if label.size().x + 6.0 <= span.width() {
                painter.galley(span.center() - label.size() * 0.5, label, palette::text());
            }
        }

        let lane_height = (rect.height() - 16.0) / tracks.len().max(1) as f32;
        for (index, track) in tracks.iter().enumerate() {
            let y = rect.top() + 15.0 + index as f32 * lane_height;
            let color = crate::track_accent_color(track);
            let intervals = track
                .clips
                .iter()
                .map(|clip| (clip.start_tick, clip.length_ticks))
                .chain(
                    track
                        .playback_audio_clips()
                        .iter()
                        .map(|clip| (clip.start_tick, clip.length_ticks)),
                );
            for (start, length) in intervals {
                let region = egui::Rect::from_min_max(
                    egui::pos2(x(start), y),
                    egui::pos2(
                        x(start.saturating_add(length)).max(x(start) + 1.0),
                        y + (lane_height - 1.0).clamp(1.0, 5.0),
                    ),
                );
                painter.rect_filled(region, 1.0, color);
            }
        }

        // Playhead needle: only wrap when loop is enabled; clamp past end otherwise.
        let (needle_tick, past_end) = if transport.loop_region.enabled {
            (self.display_tick().min(total_ticks), false)
        } else {
            (
                self.display_tick().min(total_ticks),
                self.display_tick() > total_ticks,
            )
        };
        let playhead_x = rect.left() + rect.width() * ((needle_tick as f32) / total_f);
        if let Some((start, end)) = viewport {
            let visible = egui::Rect::from_min_max(
                egui::pos2(x(start), rect.top()),
                egui::pos2(x(end).max(x(start) + 1.0).min(rect.right()), rect.bottom()),
            );
            if visible.is_positive() {
                painter.rect_filled(visible, 2.0, theme::alpha(theme::palette::HIGHLIGHT, 10));
                painter.rect_stroke(
                    visible,
                    2.0,
                    egui::Stroke::new(1.0, theme::role::OVERVIEW_WINDOW),
                    egui::StrokeKind::Inside,
                );
            }
        }
        let needle_color = if past_end {
            theme::role::LOOP
        } else {
            theme::role::PLAYHEAD_LINE
        };
        painter.line_segment(
            [
                egui::pos2(playhead_x, rect.top()),
                egui::pos2(playhead_x, rect.bottom()),
            ],
            egui::Stroke::new(2.0, needle_color),
        );
        navigate_to
    }
}

/// Compact horizontal L/R output meter with a latched clip light (click to clear).
fn draw_master_meter(
    ui: &mut egui::Ui,
    master: &mut TransportMasterUi<'_>,
    width: f32,
    scaled: bool,
) {
    let clipped = &mut *master.clipped;
    // The wide header meter is longer and carries a dB scale under the bars.
    let height = if scaled { 30.0 } else { 20.0 };
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::Role::Meter,
            true,
            "Master level meter (click to clear the clip light)",
        )
    });
    if response.clicked() {
        *clipped = false;
    }
    let response = response.on_hover_text(if *clipped {
        "Master output clipped (went over 0 dBFS). Click to clear."
    } else {
        "Master output level, -60 to 0 dBFS"
    });
    let painter = ui.painter_at(rect);
    painter.rect(
        rect,
        4.0,
        palette::bg0(),
        egui::Stroke::new(1.0, palette::BORDER),
        egui::StrokeKind::Inside,
    );
    let led = egui::Rect::from_min_max(
        egui::pos2(
            rect.right() - 16.0,
            rect.top() + if scaled { 3.0 } else { 4.0 },
        ),
        egui::pos2(
            rect.right() - 4.0,
            if scaled {
                rect.top() + 13.0
            } else {
                rect.bottom() - 4.0
            },
        ),
    );
    painter.rect_filled(
        led,
        2.0,
        if *clipped {
            role::DANGER
        } else {
            palette::bg3()
        },
    );
    let bars = egui::Rect::from_min_max(
        egui::pos2(
            rect.left() + 4.0,
            rect.top() + if scaled { 3.0 } else { 4.0 },
        ),
        egui::pos2(
            led.left() - 4.0,
            if scaled {
                rect.top() + 13.0
            } else {
                rect.bottom() - 4.0
            },
        ),
    );
    if scaled {
        for db in [-48.0_f32, -24.0, -12.0, -6.0, 0.0] {
            let x = bars.left() + bars.width() * crate::mixer::level_position(db);
            painter.vline(
                x,
                // Short of the numbers below, whose tops start at 18.
                egui::Rangef::new(bars.bottom() + 1.0, bars.bottom() + 3.5),
                egui::Stroke::new(1.0, palette::text_faint()),
            );
            painter.text(
                egui::pos2(x, rect.bottom() - 1.0),
                if db == 0.0 {
                    egui::Align2::RIGHT_BOTTOM
                } else {
                    egui::Align2::CENTER_BOTTOM
                },
                format!("{}", db.abs()),
                egui::FontId::monospace(10.5),
                palette::text_faint(),
            );
        }
    }
    let row_h = (bars.height() - 2.0) / 2.0;
    for (index, (amp, hold)) in [
        (master.peak_left, master.hold_left),
        (master.peak_right, master.hold_right),
    ]
    .into_iter()
    .enumerate()
    {
        let row = egui::Rect::from_min_size(
            egui::pos2(bars.left(), bars.top() + index as f32 * (row_h + 2.0)),
            egui::vec2(bars.width(), row_h),
        );
        crate::mixer::paint_zoned_level(&painter, row, amp, false);
        // 2 px peak-hold tick at the decaying hold level.
        let hold_norm = crate::mixer::gain_to_fader(hold);
        // A very narrow header (high UI zoom) leaves no room for the tick.
        if hold_norm > 0.01 && row.width() > 2.0 {
            let x =
                (row.left() + row.width() * hold_norm).clamp(row.left() + 1.0, row.right() - 1.0);
            painter.rect_filled(
                egui::Rect::from_min_max(
                    egui::pos2(x - 1.0, row.top()),
                    egui::pos2(x + 1.0, row.bottom()),
                ),
                0.0,
                if hold >= 0.97 {
                    role::DANGER
                } else {
                    theme::palette::HIGHLIGHT.gamma_multiply(0.85)
                },
            );
        }
    }
    if response.hovered() && *clipped {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
}

/// Playhead as `mm:ss.mmm` at the project tempo.
pub(super) fn format_clock(tick: u64, tempo: &TempoMap) -> String {
    let millis = (tempo.tick_to_seconds(tick) * 1000.0).round() as u64;
    format!(
        "{:02}:{:02}.{:03}",
        millis / 60_000,
        millis / 1000 % 60,
        millis % 1000
    )
}

fn format_loop_start(beat: u64, meter: &SignatureMap) -> String {
    let pos = meter.position(meter.beat_tick(beat));
    if pos.beat == 1 {
        pos.bar.to_string()
    } else {
        format!("{}.{}", pos.bar, pos.beat)
    }
}

fn format_loop_end(end: u64, meter: &SignatureMap) -> String {
    let pos = meter.position(meter.beat_tick(end.saturating_sub(1)));
    if meter.position(meter.beat_tick(end)).beat == 1 {
        pos.bar.to_string()
    } else {
        format!("{}.{}", pos.bar, pos.beat)
    }
}

/// Parses "bar" or "bar.beat" into `(bar, Some(beat))`, both 1-based and in range.
fn parse_bar_beat(text: &str, beats_per_bar: u64) -> Option<(u64, Option<u64>)> {
    let mut parts = text.trim().splitn(2, ['.', ':']);
    let bar: u64 = parts.next()?.trim().parse().ok()?;
    let beat = match parts.next() {
        Some(beat) if !beat.trim().is_empty() => Some(beat.trim().parse::<u64>().ok()?),
        _ => None,
    };
    (bar >= 1 && beat.is_none_or(|b| (1..=beats_per_bar).contains(&b))).then_some((bar, beat))
}

fn parse_loop_field(text: &str, meter: &SignatureMap, end: bool) -> Option<f64> {
    let (bar, beat) = parse_bar_beat(text, 255)?;
    let first = meter.beat_index(meter.bar_tick(bar - 1));
    let next = meter.beat_index(meter.bar_tick(bar));
    if beat.is_some_and(|b| b > next - first) {
        return None;
    }
    Some(match beat {
        Some(b) => first + b - 1 + u64::from(end),
        None if end => next,
        None => first,
    } as f64)
}

fn parse_loop_start(text: &str, meter: &SignatureMap) -> Option<f64> {
    parse_loop_field(text, meter, false)
}
fn parse_loop_end(text: &str, meter: &SignatureMap) -> Option<f64> {
    parse_loop_field(text, meter, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn punch_defaults_to_the_loop_or_one_bar_from_the_playhead() {
        let meter = SignatureMap::new(TimeSignature::FOUR_FOUR, &[]);
        let (start, end) = crate::punch::seeded(
            daw_core::LoopRegion::bars(2, 4, TimeSignature::FOUR_FOUR, true),
            0,
            &meter,
        );
        assert_eq!((start, end), (7_680, 15_360));

        let (start, end) = crate::punch::seeded(
            daw_core::LoopRegion {
                enabled: false,
                ..daw_core::LoopRegion::default()
            },
            meter.at(1).ticks_per_bar() + 10,
            &meter,
        );
        assert_eq!(start, meter.at(1).ticks_per_bar());
        assert_eq!(end, start + meter.at(start).ticks_per_bar());
        assert!(end > start);
    }

    #[test]
    fn record_and_options_stay_put_during_count_in_at_minimum_width() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        ctx.enable_accesskit();
        let mut bar = TransportBar::default();
        let mut transport = TransportState::default();
        let (producer, _consumer) = rtrb::RingBuffer::new(8);
        let mut commands = EngineCommands::new(producer);
        let mut draw = |count_in_beats_left, recording| {
            let mut count_in_bars = 2;
            let mut metronome_enabled = false;
            let mut metronome_gain = 0.5;
            let mut auto_write_mode = crate::timeline::AutoWriteMode::Read;
            let mut master_volume = 1.0;
            let mut master_clipped = false;
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(800.0, 480.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    bar.ui(
                        ui,
                        &mut transport,
                        &TempoMap::constant(daw_core::DEFAULT_BPM),
                        &mut [],
                        &[],
                        8,
                        None,
                        TransportRecordUi {
                            recording,
                            count_in_beats_left,
                            playhead_tick: 0,
                            auto_write_mode: &mut auto_write_mode,
                            auto_follow: &mut true,
                            touch_return_ms: &mut 0.0,
                            auto_write_writing: false,
                            count_in_bars: &mut count_in_bars,
                            pre_roll_bars: &mut 0,
                            punch_region: &mut daw_core::PunchRegion::default(),
                            punch_locked: false,
                            loop_region: daw_core::LoopRegion::default(),
                            record_audio: &mut false,
                            target_id: None,
                            session: None,
                            midi_overdub: &mut false,
                            monitor_audio: &mut false,
                            metronome_enabled: &mut metronome_enabled,
                            metronome_gain: &mut metronome_gain,
                            count_in_flash: 1.0,
                            armed_track_name: None,
                            audio_input_name: None,
                            audio_channel_label: None,
                            capture_ready: false,
                            midi_learn_mode: false,
                            midi_learn_target: None,
                            learn_badges: [None, None, None],
                        },
                        TransportMasterUi {
                            volume: &mut master_volume,
                            peak_left: 0.0,
                            peak_right: 0.0,
                            hold_left: 0.0,
                            hold_right: 0.0,
                            clipped: &mut master_clipped,
                            loudness_short_term: None,
                            loudness_integrated: None,
                        },
                        Some(&mut commands),
                    );
                },
            );
            output.textures_delta.clear();
            let nodes = output.platform_output.accesskit_update.unwrap().nodes;
            let bounds = |prefix: &str| {
                nodes
                    .iter()
                    .find_map(|(_, node)| {
                        node.label().filter(|label| label.starts_with(prefix))?;
                        node.bounds()
                    })
                    .unwrap()
            };
            let record = if recording {
                "Stop recording"
            } else if count_in_beats_left.is_some() {
                "Cancel count-in"
            } else {
                "Record armed tracks"
            };
            (bounds(record), bounds("Recording options"))
        };
        let idle = draw(None, false);
        assert_eq!(draw(Some(24), false), idle);
        assert_eq!(draw(Some(1), false), idle);
        assert_eq!(draw(None, true), idle);
    }

    #[test]
    fn beat_pulse_lights_first_22_percent_of_each_beat() {
        let tpb = 960;
        assert_eq!(beat_pulse_intensity(0, tpb), 1.0);
        let mid = beat_pulse_intensity(105, tpb); // ~11% through
        assert!((mid - 0.5).abs() < 0.05, "{mid}");
        assert_eq!(beat_pulse_intensity(300, tpb), 0.0);
        assert_eq!(beat_pulse_intensity(tpb, tpb), 1.0);
        assert_eq!(beat_pulse_intensity(tpb * 3 + 300, tpb), 0.0);
    }

    #[test]
    fn tap_tempo_averages_recent_intervals() {
        assert_eq!(tap_tempo(&[1.0]), None);
        assert_eq!(tap_tempo(&[1.0, 1.5]), Some(120.0));
        // Uses the last five taps (four intervals) only.
        let taps = [0.0, 3.0, 3.5, 4.0, 4.5, 5.0];
        assert_eq!(tap_tempo(&taps), Some(120.0));
        assert_eq!(tap_tempo(&[0.0, 10.0]), Some(MIN_BPM));
    }
}

#[cfg(test)]
mod loop_field_tests {
    use super::*;

    #[test]
    fn clock_readout_uses_the_tempo() {
        let ppq = u64::from(daw_core::PPQ);
        assert_eq!(format_clock(0, &TempoMap::constant(120.0)), "00:00.000");
        // At 120 BPM a beat lasts half a second.
        assert_eq!(
            format_clock(ppq / 4, &TempoMap::constant(120.0)),
            "00:00.125"
        );
        assert_eq!(
            format_clock(ppq * 130, &TempoMap::constant(120.0)),
            "01:05.000"
        );
        assert_eq!(
            format_clock(ppq * 3, &TempoMap::constant(90.0)),
            "00:02.000"
        );
    }

    #[test]
    fn loop_fields_round_trip_bars_and_beats() {
        let meter = SignatureMap::new(TimeSignature::default(), &[]);
        assert_eq!(format_loop_start(0, &meter), "1");
        assert_eq!(format_loop_start(6, &meter), "2.3");
        assert_eq!(format_loop_end(16, &meter), "4");
        assert_eq!(format_loop_end(10, &meter), "3.2");
        let mixed = SignatureMap::new(
            TimeSignature::default(),
            &[daw_core::SignaturePoint {
                tick: 3840,
                signature: TimeSignature {
                    numerator: 7,
                    denominator: 8,
                },
            }],
        );
        for meter in [&meter, &mixed] {
            for beat in 0..32 {
                assert_eq!(
                    parse_loop_start(&format_loop_start(beat, meter), meter),
                    Some(beat as f64)
                );
                let end = beat + 1;
                assert_eq!(
                    parse_loop_end(&format_loop_end(end, meter), meter),
                    Some(end as f64)
                );
            }
        }
        assert_eq!(parse_loop_start("2:3", &meter), Some(6.0));
        assert_eq!(parse_loop_start("0", &meter), None);
        assert_eq!(parse_loop_end("3.5", &meter), None);
    }
}
