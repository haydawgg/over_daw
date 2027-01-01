//! Dedicated audio clip editor panel: gain/fades/process toolbar plus an
//! interactive waveform canvas (seek, fade handles, slip-edit, zoom).
//!
//! Extracted from the inline strip in `main.rs`; edits report back through
//! [`AudioClipEditorOutput`] so the app shell keeps ownership of undo
//! snapshots, engine sync, file picking, and the offline process worker.

use std::path::{Path, PathBuf};

use daw_core::{FadeCurve, GridDivision, Project, SignatureMap};
use daw_engine::AudioBufferCache;
use eframe::egui;

use crate::clip_process::ClipProcess;
use crate::theme::{self, Button, Icon, Kind};
use crate::timeline::draw_waveform;

/// What one frame of the audio clip editor changed.
#[derive(Debug, Default)]
pub struct AudioClipEditorOutput {
    pub audio_clips_dirty: bool,
    pub gesture_active: bool,
    pub discrete_edited: bool,
    pub seek_tick: Option<u64>,
    pub delete_clip: bool,
    /// Locate-file request for this source path.
    pub relink_path: Option<PathBuf>,
    pub retry_path: Option<PathBuf>,
    pub clip_process: Option<ClipProcess>,
    /// "Strip Silence…" was clicked.
    pub strip_silence: bool,
    /// "Slice to New Sampler Track" was clicked.
    pub slice_to_sampler: bool,
    pub transcribe: Option<crate::CommandId>,
    /// Why an edit did not apply, for the status line.
    pub status: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
enum AudioEditorDrag {
    #[default]
    None,
    Seek,
    FadeIn,
    FadeOut,
    Slip {
        start_x: f32,
    },
    /// Dragging warp marker by index into `clip.warp_markers`.
    Warp(usize),
}

/// Interactive audio clip editor state (zoom/scroll/drag survive across frames).
#[derive(Default)]
pub struct AudioClipEditor {
    /// Visible source-audio span in seconds (`None` fits the clip window).
    span_secs: Option<f64>,
    /// Visible start offset within the clip's source window, in seconds.
    scroll_secs: f64,
    /// Draw the real level instead of a quiet take made tall enough to read.
    true_height: bool,
    drag: AudioEditorDrag,
    /// The clips a slip drag moves, as they were when it started: each frame
    /// is worked out from them, so drag reversals stay lossless.
    slip_members: Vec<crate::timeline::SlipMember>,
    active_clip: Option<(u64, u64)>,
    /// Show detected transient markers on the waveform (UX 3.1).
    show_transients: bool,
    transient_cache: Option<TransientCache>,
    /// Last drawn canvas rect (test positioning).
    #[cfg(test)]
    pub(crate) canvas_rect: Option<egui::Rect>,
}

struct TransientCache {
    source: std::sync::Weak<daw_core::DecodedAudio>,
    window: std::ops::Range<usize>,
    frames: Vec<usize>,
}

fn heard_frames(
    clip: &daw_core::AudioClip,
    tempo: &daw_core::TempoMap,
    buf: &daw_core::DecodedAudio,
) -> std::ops::Range<usize> {
    let (start, end) = clip.heard_source_window(tempo);
    let frame = |s: f64| ((s * f64::from(buf.sample_rate)).round() as usize).min(buf.frame_count());
    frame(start)..frame(end).max(frame(start))
}

/// A fade's name, curve menu and length. A row too full for all three starts a new one
/// instead of leaving the name behind.
const FADE_ROOM: f32 = 230.0;

/// The line between two groups of a wrapping row, or the wrap itself.
fn next_group(ui: &mut egui::Ui, room: f32) {
    if ui.available_size_before_wrap().x < room {
        ui.end_row();
    } else {
        ui.separator();
    }
}

impl AudioClipEditor {
    #[allow(clippy::too_many_arguments)]
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        project: &mut Project,
        track_id: u64,
        clip_id: u64,
        audio_cache: &AudioBufferCache,
        playhead_tick: u64,
    ) -> AudioClipEditorOutput {
        let mut out = AudioClipEditorOutput::default();
        if self.active_clip != Some((track_id, clip_id)) {
            self.active_clip = Some((track_id, clip_id));
            self.span_secs = None;
            self.transient_cache = None;
            self.scroll_secs = 0.0;
            self.drag = AudioEditorDrag::None;
        }
        let Some(track_name) = project.track(track_id).map(|t| t.name.clone()) else {
            return out;
        };
        let Some(snapshot) = project.audio_clip(track_id, clip_id).cloned() else {
            return out;
        };
        let meter = project.signature_map();
        let tempo = project.tempo_map();

        // --- One toolbar row for what every take needs: gain, pitch, fades and
        // cleanup. The rest is under More, so the waveform keeps the space.
        let fade_ms = |ticks: u64, from_start: bool| -> String {
            let (a, b) = if from_start {
                (
                    snapshot.start_tick,
                    snapshot.start_tick.saturating_add(ticks),
                )
            } else {
                (
                    snapshot.end_tick().saturating_sub(ticks),
                    snapshot.end_tick(),
                )
            };
            let secs = tempo.tick_to_seconds(b) - tempo.tick_to_seconds(a);
            format!("{:.0} ms", (secs * 1000.0).max(0.0))
        };
        let mut gain_db = if snapshot.gain > 0.0 {
            20.0 * snapshot.gain.log10()
        } else {
            -60.0
        };
        ui.horizontal_wrapped(|ui| {
            // "Vocal" when the clip is named after its track, else "Take 2 on Vocal".
            let heading = if snapshot.name.trim().is_empty() || snapshot.name == track_name {
                track_name.clone()
            } else {
                format!("{} on {track_name}", snapshot.name)
            };
            ui.strong(heading);
            ui.separator();
            ui.label("Clip Gain");
            let gain_resp = ui
                .add(
                    theme::Slider::new(&mut gain_db, -60.0..=6.0)
                        .reset(0.0)
                        .width(120.0)
                        .label("Clip Gain"),
                )
                .on_hover_text("Clip gain in decibels; double-click resets to 0 dB");
            let linear = if gain_db <= -59.9 {
                0.0
            } else {
                10f32.powf(gain_db / 20.0)
            };
            ui.label(
                egui::RichText::new(if snapshot.gain <= 0.0 {
                    "-∞ dB".to_owned()
                } else {
                    format!("{gain_db:.1} dB")
                })
                .monospace()
                .size(12.0),
            );
            if gain_resp.changed() && project.set_audio_clip_gain(track_id, clip_id, linear) {
                out.audio_clips_dirty = true;
            }
            crate::track_slider_undo(
                &gain_resp,
                &mut out.gesture_active,
                &mut out.discrete_edited,
            );

            ui.separator();
            ui.label("Pitch");
            let mut pitch = i32::from(snapshot.pitch_semitones);
            let pitch_resp = ui
                .add(
                    crate::theme::boxed(egui::DragValue::new(&mut pitch)
                        .range(-24..=24)
                        .speed(0.1)
                        .suffix(" st")),
                )
                .on_hover_text("Non-destructive transpose (double-click to reset)");
            if pitch_resp.double_clicked() {
                pitch = 0;
            }
            if (pitch_resp.changed() || pitch_resp.double_clicked())
                && let Some(clip) = project.audio_clip_mut(track_id, clip_id)
            {
                clip.pitch_semitones = i8::try_from(pitch).unwrap_or(0).clamp(-24, 24);
                out.audio_clips_dirty = true;
            }
            crate::track_slider_undo(
                &pitch_resp,
                &mut out.gesture_active,
                &mut out.discrete_edited,
            );

            next_group(ui, FADE_ROOM);
            ui.horizontal(|ui| {
            ui.label("Fade In");
            let mut curve_in = snapshot.fade_in_curve;
            let before_in = curve_in;
            theme::Dropdown::new("audio_clip_fade_in_curve", curve_in.label())
                .small()
                .width(104.0)
                .tooltip("Fade-in curve shape")
                .show(ui, |ui| {
                    for curve in FadeCurve::ALL {
                        if ui
                            .selectable_label(curve_in == curve, curve.label())
                            .clicked()
                        {
                            curve_in = curve;
                            ui.close();
                        }
                    }
                });
            if curve_in != before_in
                && let Some(clip) = project.audio_clip_mut(track_id, clip_id)
            {
                clip.fade_in_curve = curve_in;
                out.audio_clips_dirty = true;
                out.discrete_edited = true;
            }
            ui.weak(fade_ms(snapshot.fade_in_ticks, true));
            });

            next_group(ui, FADE_ROOM);
            ui.horizontal(|ui| {
            ui.label("Fade Out");
            let mut curve_out = snapshot.fade_out_curve;
            let before_out = curve_out;
            theme::Dropdown::new("audio_clip_fade_out_curve", curve_out.label())
                .small()
                .width(104.0)
                .tooltip("Fade-out curve shape")
                .show(ui, |ui| {
                    for curve in FadeCurve::ALL {
                        if ui
                            .selectable_label(curve_out == curve, curve.label())
                            .clicked()
                        {
                            curve_out = curve;
                            ui.close();
                        }
                    }
                });
            if curve_out != before_out
                && let Some(clip) = project.audio_clip_mut(track_id, clip_id)
            {
                clip.fade_out_curve = curve_out;
                out.audio_clips_dirty = true;
                out.discrete_edited = true;
            }
            ui.weak(fade_ms(snapshot.fade_out_ticks, false));
            });

            ui.separator();
            if ui
                .add(
                    Button::new("Strip Silence…")
                        .small()
                        .tooltip("Preview and remove the quiet gaps in this clip"),
                )
                .clicked()
            {
                out.strip_silence = true;
            }
            for (label, process, tip) in [
                (
                    "Normalize",
                    ClipProcess::Normalize,
                    "Raise or lower the clip so its loudest moment reaches 0 dB",
                ),
                ("Reverse", ClipProcess::Reverse, "Play the clip backwards"),
            ] {
                if ui.add(Button::new(label).small().tooltip(tip)).clicked() {
                    out.clip_process = Some(process);
                }
            }
            let more = ui.add(
                Button::new("More")
                    .small()
                    .menu()
                    .tooltip("Tempo, stretch, detune, warp and conversion for this clip"),
            );
            egui::Popup::menu(&more)
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .show(|ui| {
                    ui.set_min_width(220.0);
            let mut follow = snapshot.follow_tempo;
            if ui
                .add(crate::theme::Check::new(&mut follow, "Follow Tempo"))
                .on_hover_text("Stretch the clip's audio when the tempo changes")
                .changed()
                && let Some(clip) = project.audio_clip_mut(track_id, clip_id)
            {
                clip.set_follow_tempo(follow, &tempo);
                out.audio_clips_dirty = true;
                out.discrete_edited = true;
            }

            ui.menu_button("Stretch Mode", |ui| {
                for mode in daw_core::StretchMode::ALL {
                    if ui
                        .selectable_label(snapshot.stretch_mode == mode, mode.label())
                        .on_hover_text("Spectral: independent pitch/time · Repitch: tape-style · Beats: transient slicing")
                        .clicked()
                    {
                        if let Some(clip) = project.audio_clip_mut(track_id, clip_id)
                            && clip.stretch_mode != mode
                        {
                            clip.stretch_mode = mode;
                            out.audio_clips_dirty = true;
                            out.discrete_edited = true;
                        }
                        ui.close();
                    }
                }
            });
            ui.horizontal(|ui| {
            ui.label("Detune");
            let mut detune = snapshot.detune_cents;
            let detune_resp = ui
                .add(
                    crate::theme::boxed(egui::DragValue::new(&mut detune)
                        .range(-100.0..=100.0)
                        .speed(0.2)
                        .suffix(" ct")),
                )
                .on_hover_text("Fine tuning in cents (double-click to reset)");
            if detune_resp.double_clicked() {
                detune = 0.0;
            }
            if (detune_resp.changed() || detune_resp.double_clicked())
                && let Some(clip) = project.audio_clip_mut(track_id, clip_id)
            {
                clip.detune_cents = if detune.is_finite() {
                    detune.clamp(-100.0, 100.0)
                } else {
                    0.0
                };
                out.audio_clips_dirty = true;
            }
            crate::track_slider_undo(
                &detune_resp,
                &mut out.gesture_active,
                &mut out.discrete_edited,
            );

            });
            ui.separator();
            ui.menu_button("Render Pitch Shift", |ui| {
                for (label, st) in [
                    ("Down 1 Octave (−12 st)", -12_i8),
                    ("Down 1 Semitone (−1 st)", -1),
                    ("Up 1 Semitone (+1 st)", 1),
                    ("Up 1 Octave (+12 st)", 12),
                ] {
                    if ui.button(label).clicked() {
                        out.clip_process = Some(ClipProcess::Pitch(st));
                        ui.close();
                    }
                }
            });
            ui.menu_button("Render Time-Stretch", |ui| {
                for (label, pct) in [
                    ("Double Speed (50%)", 50_u16),
                    ("Faster (75%)", 75),
                    ("Slower (150%)", 150),
                    ("Half Speed (200%)", 200),
                ] {
                    if ui.button(label).clicked() {
                        out.clip_process = Some(ClipProcess::Stretch(pct));
                        ui.close();
                    }
                }
            });
            ui.separator();
            crate::theme::checkbox(ui, &mut self.show_transients, "Show Transients")
                .on_hover_text("Show detected audio transients on the waveform");
            if ui
                .button("Auto-Warp")
                .on_hover_text("Snap warp markers to detected transients on the beat grid")
                .clicked()
            {
                if let Some(buf) = audio_cache.get_cached(Path::new(&snapshot.file_path))
                    && auto_warp_clip_to_transients(project, track_id, clip_id, buf)
                {
                    out.audio_clips_dirty = true;
                    out.discrete_edited = true;
                }
                ui.close();
            }
            ui.separator();
            if ui
                .button("Slice to Sampler")
                .on_hover_text("Detect transients and create a sampler track playing each slice")
                .clicked()
            {
                out.slice_to_sampler = true;
                ui.close();
            }
            for id in [
                crate::CommandId::TranscribeClip,
                crate::CommandId::TranscribeDrums,
                crate::CommandId::RecordingTempo,
            ] {
                if ui.add(id.button(ui.ctx())).clicked() {
                    out.transcribe = Some(id);
                    ui.close();
                }
            }
                });
            // Quiet, last in the row: deleting is one key away and in the clip
            // menu, so it should not shout between routine tools.
            if ui
                .add(
                    Button::new("Delete")
                        .kind(theme::Kind::Ghost)
                        .small()
                        .tooltip(crate::CommandId::Delete.hint(ui.ctx(), "Delete this clip")),
                )
                .clicked()
            {
                out.delete_clip = true;
            }
        });

        // --- Source row (existing locate/retry behavior, reported via output).
        let source = Path::new(&snapshot.file_path);
        let buffer = audio_cache.get_cached(source);
        let failure = audio_cache.cached_failure(source);
        if buffer.is_none() {
            ui.horizontal_wrapped(|ui| {
                if ui.add(Button::new("Locate File…").small()).clicked() {
                    out.relink_path = Some(source.to_path_buf());
                }
                if failure.is_some() && ui.add(Button::new("Retry").small()).clicked() {
                    out.retry_path = Some(source.to_path_buf());
                }
                if failure.is_some() {
                    ui.colored_label(ui.visuals().error_fg_color, "Source audio unavailable");
                } else {
                    ui.weak("Loading audio…");
                }
            });
            ui.collapsing(crate::project_files::media_name(source), |ui| {
                ui.label(&snapshot.file_path);
                if let Some(error) = failure {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
            });
        }

        self.draw_canvas(
            ui,
            &meter,
            project,
            track_id,
            clip_id,
            audio_cache,
            playhead_tick,
            &mut out,
        );
        // egui can deliver the final pointer movement on the release frame.
        // Keep the active mode until the canvas has consumed that position.
        if !ui.input(|i| i.pointer.primary_down()) {
            self.drag = AudioEditorDrag::None;
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_canvas(
        &mut self,
        ui: &mut egui::Ui,
        meter: &SignatureMap,
        project: &mut Project,
        track_id: u64,
        clip_id: u64,
        audio_cache: &AudioBufferCache,
        playhead_tick: u64,
        out: &mut AudioClipEditorOutput,
    ) {
        // Re-read after toolbar edits (follow-tempo can retime the clip).
        let Some(clip) = project.audio_clip(track_id, clip_id).cloned() else {
            return;
        };
        let color = project.track(track_id).map_or(theme::role::accent(), |t| {
            crate::clip_accent_color(t, clip.color)
        });
        let tempo = project.tempo_map();
        let buf = audio_cache.get_cached(Path::new(&clip.file_path)).cloned();
        let full_secs = buf
            .as_ref()
            .map_or(clip.offset_secs + 1.0, |b| b.duration_secs())
            .max(1e-6);
        let window_secs = clip.source_duration_secs(&tempo).max(1e-6);
        let mut span = self
            .span_secs
            .unwrap_or(window_secs)
            .clamp(0.05, full_secs.max(0.05))
            .min(full_secs.max(0.05));
        self.scroll_secs = self.scroll_secs.clamp(0.0, (window_secs - span).max(0.0));
        let scroll = self.scroll_secs;
        let vis_start = clip.offset_secs + scroll; // source seconds at the left edge

        let source_peak = buf.as_ref().map_or(0., |b| {
            window_peak(
                &b.peaks,
                clip.offset_secs / full_secs,
                window_secs / full_secs,
            )
        });
        let view_gain = if self.true_height {
            1.
        } else {
            fit_height(source_peak)
        };

        // Where the clip is, then how it is shown.
        ui.horizontal(|ui| {
            // The full path and the gestures stay one hover away.
            let source = Path::new(&clip.file_path);
            let name = crate::project_files::media_name(source);
            let file = buf.as_ref().map_or_else(
                || name.to_string(),
                |b| format!("{name} · {} Hz · {:.2} s", b.sample_rate, b.duration_secs()),
            );
            let mut about = format!(
                "Starts {}  ·  {}",
                meter.position(clip.start_tick),
                clip_length_label(&tempo, clip.start_tick, clip.length_ticks),
            );
            if source_peak > 0. {
                about += &format!("  ·  peak {}", crate::mixer::format_db(source_peak * clip.gain));
            }
            ui.weak(about).on_hover_text(format!(
                "{file}\n{}\nCtrl+wheel zooms · drag the ruler to seek · Alt+drag slips · drag the fade handles",
                clip.file_path
            ));
            ui.separator();
            if ui
                .add(
                    Button::new("Fit Height")
                        .small()
                        .toggled(!self.true_height, theme::role::accent(), theme::OnStyle::Tint)
                        .tooltip("Draw a quiet take taller so it is easy to read. The sound doesn't change."),
                )
                .clicked()
            {
                self.true_height = !self.true_height;
            }
            if view_gain > 1.05 {
                ui.weak(format!("shown {view_gain:.1}× taller"));
            }
            ui.separator();
            if ui
                .add(
                    Button::icon(Icon::Minus)
                        .small()
                        .kind(Kind::Ghost)
                        .tooltip("Zoom out"),
                )
                .clicked()
            {
                span = (span * 1.25).clamp(0.05, full_secs.max(0.05));
                self.span_secs = Some(span);
                self.scroll_secs = scroll.clamp(0.0, (window_secs - span).max(0.0));
            }
            if ui
                .add(
                    Button::icon(Icon::Plus)
                        .small()
                        .kind(Kind::Ghost)
                        .tooltip("Zoom in"),
                )
                .clicked()
            {
                span = (span / 1.25).clamp(0.05, full_secs.max(0.05));
                self.span_secs = Some(span);
                self.scroll_secs = scroll.clamp(0.0, (window_secs - span).max(0.0));
            }
            if ui.add(Button::new("Fit").small()).clicked() {
                self.span_secs = None;
                self.scroll_secs = 0.0;
                span = window_secs.min(full_secs.max(0.05));
            }
            if ui
                .add(crate::theme::Button::new("Playhead").small())
                .on_hover_text("Zoom to one second around the playhead")
                .clicked()
            {
                let at = clip.source_secs_at_tick(playhead_tick, &tempo) - clip.offset_secs;
                let length = window_secs.min(1.);
                self.span_secs = Some(length);
                self.scroll_secs = (at - length / 2.).clamp(0., (window_secs - length).max(0.));
            }
            if span < window_secs {
                let mut at = self.scroll_secs as f32;
                if ui
                    .add(
                        crate::theme::Slider::new(&mut at, 0.0..=(window_secs - span) as f32)
                            .label("Waveform position"),
                    )
                    .on_hover_text("Scroll through the waveform")
                    .changed()
                {
                    self.scroll_secs = f64::from(at);
                }
            }
        });

        let preview_size = egui::vec2(ui.available_width(), ui.available_height().max(96.0));
        let (wave_rect, wave_resp) =
            ui.allocate_exact_size(preview_size, egui::Sense::click_and_drag());
        #[cfg(test)]
        {
            self.canvas_rect = Some(wave_rect);
        }
        let wp = ui.painter_at(wave_rect);
        wp.rect_filled(wave_rect, 4.0, theme::role::wave_well());
        wp.rect_stroke(
            wave_rect,
            4.0,
            egui::Stroke::new(1.0, theme::alpha(color, 90)),
            egui::StrokeKind::Inside,
        );

        // The canvas X axis is timeline ticks, not source seconds: warp
        // markers store a tick position, so plotting in ticks lets a
        // dragged marker follow the cursor. (Plotting in source seconds
        // made `x_of_tick(marker)` invariant under `offset_ticks` edits,
        // freezing the diamond and ratcheting it to the clip edge.) The
        // view window stays defined in source seconds (`span`/`scroll`
        // state); its tick edges come from inverting the warp curve.
        let window_end_tick = if clip.looped {
            clip.start_tick.saturating_add(clip.loop_cycle_ticks())
        } else {
            clip.end_tick()
        };
        // The right edge is the end of the source interval, not the next
        // cycle's first sample. Rendering and editing must not wrap there.
        let source_at_window_tick = |tick: u64| -> f64 {
            if clip.looped {
                clip.source_secs_at_cycle_offset(tick.saturating_sub(clip.start_tick), &tempo)
            } else {
                clip.source_secs_at_tick(tick, &tempo)
            }
        };
        // The warp curve is monotonic in tick: binary-search the first
        // tick whose source position reaches `src` (the curve inverse).
        let tick_of_source = |src: f64| -> u64 {
            if src <= source_at_window_tick(clip.start_tick) {
                return clip.start_tick;
            }
            let (mut lo, mut hi) = (clip.start_tick, window_end_tick);
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if source_at_window_tick(mid) < src {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            lo
        };
        let vis_tick_start = tick_of_source(vis_start);
        let vis_tick_end = tick_of_source(vis_start + span);
        let vis_tick_span = vis_tick_end.saturating_sub(vis_tick_start).max(1);
        let x_of_tick = |tick: u64| -> f32 {
            let frac =
                (i128::from(tick) - i128::from(vis_tick_start)) as f64 / vis_tick_span as f64;
            wave_rect.left() + frac as f32 * wave_rect.width()
        };
        let tick_at_x = |x: f32| -> u64 {
            let frac = ((x - wave_rect.left()) / wave_rect.width().max(1.0)) as f64;
            let tick = vis_tick_start as f64 + frac * vis_tick_span as f64;
            (tick.round() as i128).clamp(i128::from(clip.start_tick), i128::from(window_end_tick))
                as u64
        };
        let x_of_source = |src: f64| -> f32 { x_of_tick(tick_of_source(src)) };
        let source_at_x = |x: f32| -> f64 { source_at_window_tick(tick_at_x(x)) };

        if let Some(buf) = &buf {
            // Warped waveform: each pixel column maps tick -> source
            // seconds through the clip's warp curve, so stretched and
            // compressed segments render at their timeline widths.
            let wave_inner = wave_rect.shrink2(egui::vec2(0.0, 6.0));
            draw_waveform(&wp, wave_inner, buf, clip.gain * view_gain, color, |u| {
                let x = wave_inner.left() + u as f32 * wave_inner.width();
                source_at_x(x) / full_secs
            });
        } else {
            wp.text(
                wave_rect.center(),
                egui::Align2::CENTER_CENTER,
                "Audio unavailable",
                egui::FontId::proportional(12.0),
                theme::palette::text_dim(),
            );
        }

        if self.show_transients
            && let Some(buf) = &buf
        {
            let window = heard_frames(&clip, &tempo, buf);
            let source = std::sync::Arc::downgrade(buf);
            if self
                .transient_cache
                .as_ref()
                .is_none_or(|cache| cache.window != window || !cache.source.ptr_eq(&source))
            {
                let frames =
                    daw_engine::audio_edit::detect_transients_in_range(buf, window.clone(), 0.55);
                self.transient_cache = Some(TransientCache {
                    source,
                    window,
                    frames,
                });
            }
            if let Some(TransientCache {
                frames: transients, ..
            }) = &self.transient_cache
            {
                let sr = f64::from(buf.sample_rate.max(1));
                for &frame in transients {
                    let secs = frame as f64 / sr;
                    if secs < vis_start || secs > vis_start + span {
                        continue;
                    }
                    let x = x_of_source(secs);
                    wp.line_segment(
                        [
                            egui::pos2(x, wave_rect.top() + 14.0),
                            egui::pos2(x, wave_rect.bottom() - 4.0),
                        ],
                        egui::Stroke::new(1.0, theme::alpha(color, 90)),
                    );
                }
            }
        }

        let length = clip.length_ticks.max(1);
        let vis_in = clip
            .fade_in_ticks
            .saturating_sub(clip.fade_in_offset_ticks)
            .min(length);
        let vis_out = clip
            .fade_out_ticks
            .saturating_sub(clip.fade_out_offset_ticks)
            .min(length);
        let fade_in_x = x_of_tick(clip.start_tick.saturating_add(vis_in));
        let fade_out_x = x_of_tick(
            clip.start_tick
                .saturating_add(length.saturating_sub(vis_out)),
        );
        let clip_left_x = x_of_tick(clip.start_tick);
        let clip_right_x = x_of_tick(clip.end_tick());
        let fade_out_end_visible = clip.end_tick() <= window_end_tick
            && (vis_tick_start..=vis_tick_end).contains(&clip.end_tick());

        // Fade shading: translucent mask over the faded-away part + curve line.
        let shade_fade = |from_x: f32,
                          to_x: f32,
                          curve: FadeCurve,
                          fade_in: bool,
                          total_ticks: u64,
                          offset_ticks: u64,
                          visible_ticks: u64,
                          wp: &egui::Painter| {
            if total_ticks == 0
                || visible_ticks == 0
                || to_x <= from_x
                || to_x < wave_rect.left()
                || from_x > wave_rect.right()
            {
                return;
            }
            let top = wave_rect.top() + 16.0;
            let bottom = wave_rect.bottom() - 6.0;
            let t_start = offset_ticks as f32 / total_ticks as f32;
            let t_span = visible_ticks as f32 / total_ticks as f32;
            let mut points = Vec::new();
            let steps = 24;
            for i in 0..=steps {
                let u = i as f32 / steps as f32;
                let x = from_x + (to_x - from_x) * u;
                // Fade-out mirrors the engine: gain falls eval(1 - t) from
                // the original fade start to zero at the original anchor.
                let t = if fade_in {
                    (t_start + t_span * u).clamp(0.0, 1.0)
                } else {
                    (t_start + t_span * (1.0 - u)).clamp(0.0, 1.0)
                };
                let gain = crate::audio_clip_editor::eval_fade_gain(t, curve);
                let y = top + (1.0 - gain) * (bottom - top);
                points.push(egui::pos2(x, y));
            }
            // Mask above the curve (the attenuated region) for both fades.
            // A whole fade mask can be concave. Fill one convex strip per segment.
            let mut mesh = egui::Mesh::default();
            let mask = theme::alpha(theme::palette::SCRIM, 110);
            for pair in points.windows(2) {
                let base = mesh.vertices.len() as u32;
                mesh.colored_vertex(egui::pos2(pair[0].x, top), mask);
                mesh.colored_vertex(egui::pos2(pair[1].x, top), mask);
                mesh.colored_vertex(pair[1], mask);
                mesh.colored_vertex(pair[0], mask);
                mesh.add_triangle(base, base + 1, base + 2);
                mesh.add_triangle(base, base + 2, base + 3);
            }
            wp.add(egui::Shape::mesh(mesh));
            for pair in points.windows(2) {
                wp.line_segment(
                    [pair[0], pair[1]],
                    egui::Stroke::new(1.5, theme::alpha(theme::palette::HIGHLIGHT, 200)),
                );
            }
        };
        shade_fade(
            clip_left_x,
            fade_in_x,
            clip.fade_in_curve,
            true,
            clip.fade_in_ticks,
            clip.fade_in_offset_ticks,
            vis_in,
            &wp,
        );
        shade_fade(
            fade_out_x,
            clip_right_x,
            clip.fade_out_curve,
            false,
            clip.fade_out_ticks,
            clip.fade_out_offset_ticks,
            vis_out,
            &wp,
        );

        // Fade handles: a flag on each side, hanging under the ruler where the
        // fade meets full level. Each opens toward the middle of the clip.
        let grip_in = fade_grip(wave_rect, fade_in_x, true);
        let grip_out = fade_grip(wave_rect, fade_out_x, false);
        let grip_at = |pos: egui::Pos2| -> Option<AudioEditorDrag> {
            let reach = |grip: egui::Rect| grip.expand2(egui::vec2(6., 4.)).contains(pos);
            let on_in = reach(grip_in) && fade_in_x >= wave_rect.left() - 1.;
            let on_out = fade_out_end_visible && reach(grip_out);
            match (on_in, on_out) {
                // Fades that meet have flags on top of each other: nearest wins.
                (true, true) => Some(if (pos.x - fade_in_x).abs() <= (pos.x - fade_out_x).abs() {
                    AudioEditorDrag::FadeIn
                } else {
                    AudioEditorDrag::FadeOut
                }),
                (true, false) => Some(AudioEditorDrag::FadeIn),
                (false, true) => Some(AudioEditorDrag::FadeOut),
                (false, false) => None,
            }
        };
        let hot = match self.drag {
            AudioEditorDrag::None => wave_resp.hover_pos().and_then(grip_at),
            drag => Some(drag),
        };
        for (kind, grip, x, shown, label) in [
            (
                AudioEditorDrag::FadeIn,
                grip_in,
                fade_in_x,
                fade_in_x >= wave_rect.left() - 1. && fade_in_x <= wave_rect.right(),
                "Fade in",
            ),
            (
                AudioEditorDrag::FadeOut,
                grip_out,
                fade_out_x,
                fade_out_end_visible && fade_out_x >= wave_rect.left(),
                "Fade out",
            ),
        ] {
            if !shown {
                continue;
            }
            let active = hot == Some(kind);
            let ink = theme::palette::HIGHLIGHT;
            wp.vline(
                x,
                grip.top()..=wave_rect.bottom(),
                egui::Stroke::new(1.0, theme::alpha(ink, if active { 200 } else { 70 })),
            );
            wp.rect_filled(grip, 3., theme::alpha(ink, if active { 255 } else { 205 }));
            for dx in [-2.5, 2.5] {
                wp.vline(
                    grip.center().x + dx,
                    grip.shrink2(egui::vec2(0., 5.)).y_range(),
                    egui::Stroke::new(1.5, theme::alpha(theme::palette::SHADOW, 190)),
                );
            }
            if active {
                ui.set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                let (at, align) = if kind == AudioEditorDrag::FadeIn {
                    (
                        grip.right_center() + egui::vec2(6., 0.),
                        egui::Align2::LEFT_CENTER,
                    )
                } else {
                    (
                        grip.left_center() - egui::vec2(6., 0.),
                        egui::Align2::RIGHT_CENTER,
                    )
                };
                let (a, b) = if kind == AudioEditorDrag::FadeIn {
                    (clip.start_tick, clip.start_tick.saturating_add(vis_in))
                } else {
                    (clip.end_tick().saturating_sub(vis_out), clip.end_tick())
                };
                let ms = (tempo.tick_to_seconds(b) - tempo.tick_to_seconds(a)).max(0.) * 1000.;
                let text = wp.layout_no_wrap(
                    format!("{label} · {ms:.0} ms"),
                    egui::FontId::proportional(12.),
                    ink,
                );
                let at = align.anchor_size(at, text.size());
                wp.rect_filled(at.expand2(egui::vec2(4., 2.)), 3., theme::role::wave_well());
                wp.galley(at.min, text, ink);
            }
        }

        // Ruler strip: beat lines + bar numbers along the top.
        let ruler_bottom = wave_rect.top() + 14.0;
        if wave_rect.height() > 20.0 {
            // Use the same tick axis as the warp handles. Skip hidden beats
            // and thin the grid for very long recordings.
            let first = meter.beat_index(vis_tick_start);
            let last = meter.beat_index(vis_tick_end);
            let stride = (last - first).div_ceil(2048).max(1);
            for beat in (first..=last).step_by(stride as usize) {
                let tick = meter.beat_tick(beat);
                let x = x_of_tick(tick);
                if x >= wave_rect.left() && x <= wave_rect.right() {
                    let bar = meter.bar_index(tick);
                    let is_bar = meter.bar_tick(bar) == tick;
                    wp.line_segment(
                        [
                            egui::pos2(x, wave_rect.top() + 2.0),
                            egui::pos2(
                                x,
                                if is_bar {
                                    ruler_bottom
                                } else {
                                    ruler_bottom - 4.0
                                },
                            ),
                        ],
                        egui::Stroke::new(
                            if is_bar { 1.0 } else { 0.6 },
                            theme::alpha(theme::palette::HIGHLIGHT, if is_bar { 110 } else { 50 }),
                        ),
                    );
                    if is_bar {
                        wp.text(
                            egui::pos2(x + 3.0, wave_rect.top() + 7.0),
                            egui::Align2::LEFT_CENTER,
                            format!("{}", bar + 1),
                            egui::FontId::monospace(10.5),
                            theme::alpha(theme::palette::HIGHLIGHT, 150),
                        );
                    }
                }
            }
        }

        // Warp markers: diamonds on the ruler strip + hairlines, drawn at
        // their timeline clip tick so dragging moves the diamond with the pointer.
        let marker_x = |marker: &daw_core::WarpMarker| {
            let tick = clip.start_tick.saturating_add(marker.offset_ticks);
            let x = x_of_tick(tick);
            (tick > clip.start_tick
                && tick < window_end_tick
                && (wave_rect.left()..=wave_rect.right()).contains(&x))
            .then_some(x)
        };
        for marker in &clip.warp_markers {
            let Some(x) = marker_x(marker) else {
                continue;
            };
            let cy = wave_rect.top() + 7.0;
            wp.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(x, cy - 4.0),
                    egui::pos2(x + 4.0, cy),
                    egui::pos2(x, cy + 4.0),
                    egui::pos2(x - 4.0, cy),
                ],
                theme::role::WARP,
                egui::Stroke::NONE,
            ));
            wp.line_segment(
                [
                    egui::pos2(x, wave_rect.top() + 12.0),
                    egui::pos2(x, wave_rect.bottom()),
                ],
                egui::Stroke::new(1.0, theme::alpha(theme::role::WARP, 110)),
            );
        }

        // Playhead needle.
        if playhead_tick >= clip.start_tick && playhead_tick <= clip.end_tick() {
            let tick = if clip.looped {
                clip.start_tick + (playhead_tick - clip.start_tick) % clip.loop_cycle_ticks().max(1)
            } else {
                playhead_tick
            };
            let x = x_of_tick(tick);
            if x >= wave_rect.left() && x <= wave_rect.right() {
                wp.line_segment(
                    [
                        egui::pos2(x, wave_rect.top()),
                        egui::pos2(x, wave_rect.bottom()),
                    ],
                    egui::Stroke::new(1.8, theme::role::PLAYHEAD_LINE),
                );
            }
        }

        for &(a, b) in &clip.recording_gaps {
            let x = x_of_source;
            if b > vis_start && a < vis_start + span {
                let rect = egui::Rect::from_min_max(
                    egui::pos2(x(a), wave_rect.top()),
                    egui::pos2(x(b).max(x(a) + 3.), wave_rect.bottom()),
                );
                wp.rect_filled(
                    rect.intersect(wave_rect),
                    0.,
                    theme::alpha(theme::role::DROPOUT, 155),
                );
            }
        }
        // Ctrl+wheel zoom around the pointer.
        if wave_resp.hovered() {
            let delta: f32 = ui.input(|i| {
                i.events
                    .iter()
                    .filter_map(|event| match event {
                        egui::Event::MouseWheel {
                            delta, modifiers, ..
                        } if modifiers.ctrl || modifiers.command => Some(delta.y),
                        _ => None,
                    })
                    .sum()
            });
            if delta != 0.0
                && let Some(pos) = wave_resp.interact_pointer_pos()
            {
                let frac_x = ((pos.x - wave_rect.left()) / wave_rect.width().max(1.0)) as f64;
                // Anchor on the source position under the cursor so the
                // tick window follows the warp curve across the zoom.
                let src_at_pointer = source_at_x(pos.x);
                let factor = (-delta * 0.15).exp() as f64;
                let new_span = (span * factor).clamp(0.05, full_secs.max(0.05));
                self.span_secs = Some(new_span);
                self.scroll_secs = (src_at_pointer - clip.offset_secs - frac_x * new_span)
                    .clamp(0.0, (window_secs - new_span).max(0.0));
            }
        }

        if wave_resp.hovered() && span < window_secs {
            let delta = ui.input(|i| {
                i.events
                    .iter()
                    .filter_map(|event| match event {
                        egui::Event::MouseWheel {
                            unit,
                            delta,
                            modifiers,
                            ..
                        } if !modifiers.ctrl && !modifiers.command => {
                            let x = if modifiers.shift && delta.x == 0. {
                                delta.y
                            } else {
                                delta.x
                            };
                            Some(
                                x * match unit {
                                    egui::MouseWheelUnit::Point => 1.,
                                    egui::MouseWheelUnit::Line => 24.,
                                    egui::MouseWheelUnit::Page => wave_rect.width(),
                                },
                            )
                        }
                        _ => None,
                    })
                    .sum::<f32>()
            });
            if delta != 0. {
                self.scroll_secs = (self.scroll_secs
                    - f64::from(delta / wave_rect.width().max(1.)) * span)
                    .clamp(0., window_secs - span);
            }
        }

        // Pointer interactions: press picks a mode, drag updates it.
        let near_handle = |x: f32, target: f32| (x - target).abs() <= 8.0;
        let warp_hit = |pos: egui::Pos2| {
            if pos.y < wave_rect.top() || pos.y >= ruler_bottom {
                return None;
            }
            clip.warp_markers
                .iter()
                .enumerate()
                .filter_map(|(idx, marker)| {
                    let x = marker_x(marker)?;
                    near_handle(pos.x, x).then_some((idx, (pos.x - x).abs()))
                })
                .min_by(|a, b| a.1.total_cmp(&b.1))
                .map(|(idx, _)| idx)
        };
        let press_pos = if wave_resp.drag_started_by(egui::PointerButton::Primary)
            || (wave_resp.clicked() && self.drag == AudioEditorDrag::None)
        {
            wave_resp.interact_pointer_pos()
        } else {
            None
        };
        if let Some(pos) = press_pos {
            let alt = ui.input(|i| i.modifiers.alt);
            // `drag_started` can fire a frame after the press, so mode picks
            // and the slip anchor use the original press origin when known.
            let origin = ui.input(|i| i.pointer.press_origin()).unwrap_or(pos);
            self.drag = if let Some(idx) = warp_hit(origin) {
                AudioEditorDrag::Warp(idx)
            } else if let Some(fade) = grip_at(origin) {
                fade
            } else if alt && origin.y >= wave_rect.top() + 16.0 {
                AudioEditorDrag::Slip { start_x: origin.x }
            } else if origin.y < wave_rect.top() + 16.0 {
                AudioEditorDrag::Seek
            } else {
                AudioEditorDrag::None
            };
            if let AudioEditorDrag::Slip { .. } = self.drag {
                // As in the arrangement: linked takes slip together, and a
                // group that no longer lines up slips only this clip.
                let (members, aligned) = crate::timeline::slip_members(project, track_id, clip_id);
                if !aligned {
                    out.status = Some(crate::timeline::LINK_WARNING.into());
                }
                self.slip_members = members;
            }
            if self.drag == AudioEditorDrag::Seek {
                out.seek_tick = Some(tick_at_x(pos.x));
            }
        }
        let dragging = wave_resp.dragged_by(egui::PointerButton::Primary);
        if self.drag != AudioEditorDrag::None
            && (dragging || wave_resp.drag_stopped_by(egui::PointerButton::Primary))
            && let Some(pos) = wave_resp.interact_pointer_pos()
        {
            if self.drag != AudioEditorDrag::Seek {
                out.gesture_active |= dragging;
                out.discrete_edited |= !dragging;
            }
            match self.drag {
                AudioEditorDrag::Seek => {
                    out.seek_tick = Some(tick_at_x(pos.x));
                }
                AudioEditorDrag::FadeIn | AudioEditorDrag::FadeOut => {
                    // Fade lengths are timeline ticks; read the pointer
                    // on the tick axis directly.
                    let at_tick = tick_at_x(pos.x).saturating_sub(clip.start_tick).min(length);
                    let fade_out = self.drag == AudioEditorDrag::FadeOut;
                    let wanted = if fade_out {
                        length.saturating_sub(at_tick)
                    } else {
                        at_tick
                    };
                    match crate::timeline::linked_audio_members(project, track_id, clip_id) {
                        Some(ids) => {
                            out.audio_clips_dirty |=
                                crate::timeline::fade_linked(project, &ids, fade_out, wanted).1;
                        }
                        None => out.status = Some(crate::timeline::LINK_WARNING.into()),
                    }
                }
                AudioEditorDrag::Slip { start_x } => {
                    // Slip in source seconds, measured through the warp
                    // curve between the drag-start and current ticks.
                    // The tick delta is unclamped so dragging past the
                    // canvas edge keeps slipping to the clamp below.
                    let frac_now = ((pos.x - wave_rect.left()) / wave_rect.width().max(1.0)) as f64;
                    let frac_start =
                        ((start_x - wave_rect.left()) / wave_rect.width().max(1.0)) as f64;
                    let dtick = (frac_now - frac_start) * vis_tick_span as f64;
                    let start_tick_at = tick_at_x(start_x);
                    let raw_target = start_tick_at as f64 + dtick;
                    let dx_secs = if raw_target < clip.start_tick as f64
                        || raw_target > window_end_tick as f64
                    {
                        // Past either edge the warp curve is extrapolated
                        // at its local rate so the drag keeps slipping
                        // until the offset clamp below stops it.
                        let (lo, hi) = if start_tick_at.saturating_add(120) <= window_end_tick {
                            (start_tick_at, start_tick_at.saturating_add(120))
                        } else {
                            (
                                start_tick_at.saturating_sub(120).max(clip.start_tick),
                                start_tick_at,
                            )
                        };
                        let rate = if hi > lo {
                            (source_at_window_tick(hi) - source_at_window_tick(lo))
                                / (hi - lo) as f64
                        } else {
                            0.0
                        };
                        dtick * rate
                    } else {
                        source_at_window_tick(raw_target as u64)
                            - source_at_window_tick(start_tick_at)
                    };
                    out.audio_clips_dirty |= crate::timeline::slip_linked(
                        project,
                        &self.slip_members,
                        dx_secs,
                        &tempo,
                        audio_cache,
                    )
                    .unwrap_or(false);
                }
                AudioEditorDrag::Warp(idx) => {
                    let alt = ui.input(|i| i.modifiers.alt);
                    let raw = tick_at_x(pos.x);
                    let snapped = if alt {
                        raw
                    } else {
                        meter.floor(raw, GridDivision::Beat)
                    };
                    let lo_tick = clip.start_tick.saturating_add(1);
                    let hi_tick = window_end_tick.saturating_sub(1);
                    if hi_tick >= lo_tick
                        && let Some(ac) = project.audio_clip_mut(track_id, clip_id)
                    {
                        // Clamp strictly between neighbours (no mid-drag
                        // re-sort: `idx` and source order stay stable).
                        let prev_tick = idx.checked_sub(1).and_then(|i| {
                            ac.warp_markers
                                .get(i)
                                .map(|m| clip.start_tick.saturating_add(m.offset_ticks))
                        });
                        let next_tick = ac
                            .warp_markers
                            .get(idx + 1)
                            .map(|m| clip.start_tick.saturating_add(m.offset_ticks));
                        let lo = lo_tick.max(prev_tick.map_or(lo_tick, |t| t.saturating_add(1)));
                        let hi = hi_tick.min(next_tick.map_or(hi_tick, |t| t.saturating_sub(1)));
                        if hi >= lo
                            && let Some(marker) = ac.warp_markers.get_mut(idx)
                        {
                            // Markers store clip-relative offsets.
                            let clamped = snapped.clamp(lo, hi) - clip.start_tick;
                            if marker.offset_ticks != clamped {
                                marker.offset_ticks = clamped;
                                out.audio_clips_dirty = true;
                            }
                        }
                    }
                }
                AudioEditorDrag::None => {}
            }
        }
        if wave_resp.clicked()
            && matches!(
                self.drag,
                AudioEditorDrag::FadeIn | AudioEditorDrag::FadeOut | AudioEditorDrag::Warp(_)
            )
        {
            out.discrete_edited = true;
        }
        // Double-click the ruler strip to add a warp marker; right-click a
        // marker to remove it.
        if wave_resp.double_clicked()
            && let Some(pos) = wave_resp.interact_pointer_pos()
            && pos.y < ruler_bottom
        {
            let alt = ui.input(|i| i.modifiers.alt);
            let raw = tick_at_x(pos.x);
            let snapped = if alt {
                raw
            } else {
                meter.floor(raw, GridDivision::Beat)
            };
            let lo_tick = clip.start_tick.saturating_add(1);
            let hi_tick = window_end_tick.saturating_sub(1);
            let clip_end_secs = source_at_window_tick(window_end_tick);
            if hi_tick >= lo_tick
                && let Some(ac) = project.audio_clip_mut(track_id, clip_id)
            {
                let tick = snapped.clamp(lo_tick, hi_tick);
                // Duplicate ticks are rejected; the source position comes
                // from piecewise-linear interpolation between the
                // neighbouring markers (or clip bounds) so the marker
                // sequence stays strictly monotonic in both axes.
                let offset = tick - clip.start_tick;
                if !ac.warp_markers.iter().any(|m| m.offset_ticks == offset) {
                    let prev_secs = ac
                        .warp_markers
                        .iter()
                        .filter(|m| m.offset_ticks > 0 && m.offset_ticks < offset)
                        .max_by_key(|m| m.offset_ticks)
                        .map_or(clip.offset_secs, |m| m.source_secs);
                    let next_secs = ac
                        .warp_markers
                        .iter()
                        .filter(|m| {
                            m.offset_ticks > offset
                                && m.offset_ticks < window_end_tick - clip.start_tick
                        })
                        .min_by_key(|m| m.offset_ticks)
                        .map_or(clip_end_secs, |m| m.source_secs);
                    let source_secs = source_at_window_tick(tick);
                    if source_secs > prev_secs && source_secs < next_secs {
                        ac.warp_markers.push(daw_core::WarpMarker {
                            source_secs,
                            offset_ticks: offset,
                        });
                        ac.warp_markers.sort_by_key(|m| m.offset_ticks);
                        out.audio_clips_dirty = true;
                        out.discrete_edited = true;
                    }
                }
            }
        }
        if wave_resp.secondary_clicked()
            && let Some(pos) = wave_resp.interact_pointer_pos()
            && let Some(idx) = warp_hit(pos)
            && let Some(ac) = project.audio_clip_mut(track_id, clip_id)
            && idx < ac.warp_markers.len()
        {
            ac.warp_markers.remove(idx);
            out.audio_clips_dirty = true;
            out.discrete_edited = true;
        }
    }
}

fn auto_warp_clip_to_transients(
    project: &mut Project,
    track_id: u64,
    clip_id: u64,
    buf: &daw_core::DecodedAudio,
) -> bool {
    let tempo = project.tempo_map();
    let meter = project.signature_map();
    let Some(clip) = project.audio_clip_mut(track_id, clip_id) else {
        return false;
    };
    let sr = f64::from(buf.sample_rate.max(1));
    let window_secs = clip.source_duration_secs(&tempo).max(1e-6);
    let window_ticks = if clip.looped {
        clip.loop_cycle_ticks()
    } else {
        clip.length_ticks
    };
    let transients = daw_engine::audio_edit::detect_transients_in_range(
        buf,
        heard_frames(clip, &tempo, buf),
        0.45,
    );
    let mut markers = Vec::new();
    for frame in transients {
        let src_secs = frame as f64 / sr;
        let rel = src_secs - clip.offset_secs;
        if rel <= 0.04 || rel >= window_secs - 0.04 {
            continue;
        }
        let raw_offset = ((rel / window_secs) * window_ticks as f64).round() as u64;
        let snapped = meter.snap_half_beat_offset(clip.start_tick, raw_offset);
        if snapped == 0 || snapped >= window_ticks {
            continue;
        }
        if markers.last().is_none_or(|prev: &daw_core::WarpMarker| {
            snapped > prev.offset_ticks && src_secs > prev.source_secs + 0.04
        }) {
            markers.push(daw_core::WarpMarker {
                source_secs: src_secs,
                offset_ticks: snapped,
            });
        }
        if markers.len() >= 32 {
            break;
        }
    }
    if markers.is_empty() {
        return false;
    }
    clip.warp_markers = markers;
    true
}

impl crate::DawApp {
    /// Detects transients in the clip and creates a sampler track whose
    /// chromatic trigger notes play each slice.
    pub(crate) fn slice_clip_to_sampler(&mut self, track_id: u64, clip_id: u64, ui_time: f64) {
        let Some(clip) = self.project.audio_clip(track_id, clip_id).cloned() else {
            return;
        };
        let Some(buf) = self
            .audio_cache
            .get_cached(Path::new(&clip.file_path))
            .cloned()
        else {
            self.set_status(
                "Audio is not loaded yet — cannot slice to a sampler",
                true,
                ui_time,
            );
            return;
        };
        let sr = buf.sample_rate.max(1) as f64;
        let tempo = self.project.tempo_map();
        // Restrict the detector itself so excluded hits cannot affect the
        // threshold or suppress the first transient through its refractory time.
        let window = heard_frames(&clip, &tempo, &buf);
        let window_start_frame = window.start;
        let win_len = window.len();
        if win_len > daw_plugins::sampler::MAX_SAMPLE_FRAMES {
            self.set_status(
                format!(
                    "Clip window is too long for the sampler ({} frames, max {})",
                    win_len,
                    daw_plugins::sampler::MAX_SAMPLE_FRAMES
                ),
                true,
                ui_time,
            );
            return;
        }
        // Trigger keys run 36..=127.
        const MAX_SLICES: usize = 92;
        let mut transients: Vec<usize> =
            daw_engine::audio_edit::detect_transients_in_range(&buf, window, 0.5)
                .into_iter()
                .map(|frame| frame - window_start_frame)
                .collect();
        let left_out = transients.len().saturating_sub(MAX_SLICES);
        // The last slice ends where the first one without a key begins.
        let slices_end = transients.get(MAX_SLICES).copied().unwrap_or(win_len);
        transients.truncate(MAX_SLICES);
        if transients.is_empty() {
            self.set_status("No transients detected in this clip", true, ui_time);
            return;
        }
        let before = self.project.clone();
        let Some(new_track) = self.project.add_track("Sliced Sampler") else {
            self.set_status("Maximum tracks reached", true, ui_time);
            return;
        };
        let slices: Vec<(u32, u32)> = transients
            .iter()
            .enumerate()
            .map(|(index, &frame)| {
                let end = transients.get(index + 1).copied().unwrap_or(slices_end);
                (frame as u32, end as u32)
            })
            .collect();
        // Reference the clip's source window instead of copying its PCM
        // into the project; the host expands it when loading the sampler.
        let state_blob: std::sync::Arc<[u8]> = daw_engine::sample_refs::pack_sampler_ref_state(
            &[],
            &daw_engine::sample_refs::SampleRef {
                path: clip.file_path.clone(),
                start_frame: u32::try_from(window_start_frame).unwrap_or(u32::MAX),
                frames: u32::try_from(win_len).unwrap_or(u32::MAX),
            },
            Some((36, &slices)),
        )
        .into();
        if let Some(track) = self.project.track_mut(new_track) {
            track.clap_instrument = Some(daw_core::ClapPluginConfig {
                bundle_path: daw_engine::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
                plugin_id: daw_plugins::SAMPLER_ID.to_owned(),
                plugin_name: "OverDAW Sampler".to_owned(),
                state_blob,
                ..Default::default()
            });
        }
        // Each hit triggers at the tick where the clip plays it, through its
        // warp markers and tempo. `frame` is rebased to the clip window;
        // restore the file frame.
        let offset_of_frame = |frame: usize| -> u64 {
            clip.tick_offset_at_source_secs((window_start_frame + frame) as f64 / sr, &tempo)
        };
        let first_hit = offset_of_frame(transients[0]);
        let last_hit = offset_of_frame(*transients.last().unwrap());
        // A loop's triggers repeat with it, so they keep its cycle.
        let cycle = clip.looped.then(|| clip.loop_cycle_ticks());
        let (origin, length) = if cycle.is_some() {
            (0, clip.length_ticks)
        } else {
            (first_hit, (last_hit - first_hit).max(480) + 480)
        };
        let Some(new_clip) = self.project.add_clip(
            new_track,
            "Slices",
            clip.start_tick.saturating_add(origin),
            length,
        ) else {
            return;
        };
        let mut notes: Vec<daw_core::MidiNote> = Vec::new();
        for (idx, &frame) in transients.iter().enumerate() {
            let start = offset_of_frame(frame).saturating_sub(origin);
            let end = transients.get(idx + 1).map_or_else(
                || (start + 480).min(cycle.unwrap_or(u64::MAX)),
                |&f| offset_of_frame(f).saturating_sub(origin),
            );
            let id = self.project.allocate_id();
            notes.push(daw_core::MidiNote {
                channel: None,
                id,
                pitch: (36 + idx).min(127) as u8,
                velocity: 110,
                start_tick: start,
                duration_ticks: end.saturating_sub(start).max(60),
            });
        }
        if let Some(c) = self.project.clip_mut(new_track, new_clip) {
            c.notes = notes;
            c.looped = cycle.is_some();
            c.loop_length_ticks = cycle;
        }
        self.commit_edit(&before, crate::edit::Sync::NONE);
        self.selected_track_id = Some(new_track);
        self.selected_clip = Some(crate::SelectedClip::Midi(new_clip));
        self.sync_project_to_engine(false, Some(ui_time));
        let made = format!("Sliced into {} sampler triggers", transients.len());
        if left_out == 0 {
            self.set_status(made, false, ui_time);
        } else {
            let hits = if left_out == 1 { "hit" } else { "hits" };
            self.set_status(
                format!(
                    "{made}. The last {left_out} {hits} were left out: a sampler has keys for \
                     {MAX_SLICES}. Split the clip to slice the rest"
                ),
                true,
                ui_time,
            );
        }
    }
}

/// Fade gain used for the canvas shading (mirrors the engine curves).
/// The grab area of a fade handle at `x`, opening toward the clip's middle.
fn fade_grip(wave: egui::Rect, x: f32, fade_in: bool) -> egui::Rect {
    let size = egui::vec2(14., 22.);
    let left = if fade_in { x } else { x - size.x };
    egui::Rect::from_min_size(egui::pos2(left, wave.top() + 16.), size)
}

/// Loudest sample in part of the source, from its waveform overview.
fn window_peak(peaks: &[(f32, f32)], start: f64, span: f64) -> f32 {
    let at = |fraction: f64| (fraction.clamp(0., 1.) * peaks.len() as f64) as usize;
    let first = at(start).min(peaks.len());
    let last = (at(start + span) + 1).clamp(first, peaks.len());
    peaks[first..last]
        .iter()
        .fold(0., |peak, (lo, hi)| peak.max(lo.abs()).max(hi.abs()))
}

/// How much taller to draw a take whose loudest sample is `peak`. The clip's own
/// gain is left out, so turning it up still looks louder. Near silence stays flat
/// instead of filling the view with noise.
pub(crate) fn fit_height(peak: f32) -> f32 {
    if peak < 0.004 {
        1.
    } else {
        (0.8 / peak).clamp(1., 24.)
    }
}

fn eval_fade_gain(x: f32, curve: FadeCurve) -> f32 {
    curve.eval(x)
}

/// "16 beats · 8.00 s" for a clip `length` ticks long starting at `start`.
fn clip_length_label(tempo: &daw_core::TempoMap, start: u64, length: u64) -> String {
    let beats = length as f64 / f64::from(daw_core::time::PPQ);
    let beats = if beats.fract().abs() < 1e-6 {
        format!("{beats:.0} beats")
    } else {
        format!("{beats:.2} beats")
    };
    let secs = tempo.tick_to_seconds(start.saturating_add(length)) - tempo.tick_to_seconds(start);
    format!("{beats} · {secs:.2} s")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trimmed_pickup_does_not_hide_warp_or_sampler_attacks() {
        let mut pcm = vec![0.; 48000];
        pcm[1500] = 0.9;
        for at in [18000, 24000, 31000] {
            pcm[at] = 0.03;
        }
        let audio = std::sync::Arc::new(daw_core::DecodedAudio::from_channels(
            48000,
            pcm.clone(),
            pcm,
            vec![],
        ));
        let mut app = crate::DawApp::new();
        app.project = crate::empty_project();
        app.project.transport.bpm = 120.;
        let t = app.project.tracks[0].id;
        let c = app
            .project
            .add_audio_clip(t, "Window", "loop.wav", 0, 960)
            .unwrap();
        let clip = app.project.audio_clip_mut(t, c).unwrap();
        clip.offset_secs = 0.25;
        clip.source_window_secs = Some(0.5);
        let mut warped = app.project.clone();
        assert!(auto_warp_clip_to_transients(&mut warped, t, c, &audio));
        app.audio_cache.insert("loop.wav", audio);
        app.slice_clip_to_sampler(t, c, 0.);
        assert_eq!(app.project.tracks.last().unwrap().clips[0].notes.len(), 3);
    }

    /// A clip of `hits` clicks, one every half second, sliced after `setup`.
    /// Returns each trigger's song tick and the source second it plays, over
    /// every cycle, plus the status line.
    fn sliced(hits: usize, setup: impl FnOnce(&mut daw_core::AudioClip)) -> SlicedClip {
        let rate = 8_000_usize;
        let mut pcm = vec![0.0_f32; rate / 2 * hits];
        for hit in 0..hits {
            for i in 0..400 {
                let decay = 1.0 - i as f32 / 400.0;
                pcm[hit * rate / 2 + i] = if i % 2 == 0 { 0.9 } else { -0.9 } * decay;
            }
        }
        let audio = daw_core::DecodedAudio::from_channels(
            rate as u32,
            pcm.clone(),
            pcm,
            vec![(-0.9, 0.9); 64],
        );
        let mut app = crate::DawApp::new();
        app.project = crate::empty_project();
        app.project.transport.bpm = 120.0;
        let track = app.project.tracks[0].id;
        // Half a second is a beat: 960 ticks.
        let clip = app
            .project
            .add_audio_clip(track, "Loop", "loop.wav", 1_920, 960 * hits as u64)
            .unwrap();
        let audio_clip = app.project.audio_clip_mut(track, clip).unwrap();
        audio_clip.source_window_secs = Some(hits as f64 * 0.5);
        setup(audio_clip);
        let source = audio_clip.clone();
        app.audio_cache
            .insert("loop.wav", std::sync::Arc::new(audio));
        app.slice_clip_to_sampler(track, clip, 0.0);
        let sampler = app.project.tracks.last().unwrap();
        assert_eq!(sampler.name, "Sliced Sampler");
        let midi = &sampler.clips[0];
        let cycle = midi.loop_length_ticks.unwrap_or(midi.length_ticks);
        let mut triggers = Vec::new();
        let mut base = midi.start_tick;
        while base < midi.start_tick + midi.length_ticks {
            for note in &midi.notes {
                let tick = base + note.start_tick;
                if tick < midi.start_tick + midi.length_ticks {
                    triggers.push((tick, f64::from(note.pitch - 36) * 0.5));
                    assert!(note.start_tick + note.duration_ticks <= cycle);
                }
            }
            base += cycle;
        }
        SlicedClip {
            source,
            triggers,
            tempo: app.project.tempo_map(),
            status: app.toast_state().0.unwrap_or_default(),
        }
    }

    struct SlicedClip {
        source: daw_core::AudioClip,
        triggers: Vec<(u64, f64)>,
        tempo: daw_core::TempoMap,
        status: String,
    }

    #[test]
    fn slices_play_where_the_clip_played_them() {
        let four = |setup: fn(&mut daw_core::AudioClip)| sliced(4, setup);
        let plain = four(|_| {});
        let looped = four(|clip| {
            clip.looped = true;
            clip.loop_length_ticks = Some(3_840);
            clip.length_ticks = 3_840 * 4;
        });
        // The third hit, a second in, is pulled a beat early.
        let warped = four(|clip| {
            clip.warp_markers = vec![daw_core::WarpMarker {
                source_secs: 1.0,
                offset_ticks: 960,
            }];
        });
        let stretched = four(|clip| {
            clip.follow_tempo = true;
            clip.length_ticks = 7_680;
        });
        for (name, sliced, hits) in [
            ("plain", plain, 4),
            ("looped", looped, 16),
            ("warped", warped, 4),
            ("stretched", stretched, 4),
        ] {
            assert_eq!(sliced.triggers.len(), hits, "{name}");
            for (tick, plays) in sliced.triggers {
                let heard = sliced.source.source_secs_at_tick(tick, &sliced.tempo);
                // Hit detection works in blocks of a few milliseconds.
                assert!(
                    (heard - plays).abs() < 0.03,
                    "{name}: at tick {tick} the clip plays {heard} s, the slice {plays} s"
                );
            }
            assert!(sliced.status.ends_with("4 sampler triggers"), "{name}");
        }
    }

    #[test]
    fn slicing_says_how_many_hits_have_no_key() {
        let sliced = sliced(100, |_| {});
        assert_eq!(sliced.triggers.len(), 92);
        assert!(
            sliced.status.contains("last 8 hits were left out"),
            "{}",
            sliced.status
        );
    }

    fn test_project() -> (Project, u64, u64) {
        let mut project = crate::empty_project();
        let track = project.tracks[0].id;
        let clip = project
            .add_audio_clip(track, "Take", "take.wav", 0, 1_920)
            .unwrap();
        let ac = project.audio_clip_mut(track, clip).unwrap();
        ac.gain = 1.0;
        ac.fade_in_ticks = 480;
        ac.fade_out_ticks = 480;
        (project, track, clip)
    }

    struct Harness {
        ctx: egui::Context,
        editor: AudioClipEditor,
        project: Project,
        track: u64,
        clip: u64,
        cache: AudioBufferCache,
    }

    impl Harness {
        fn new() -> Self {
            let (project, track, clip) = test_project();
            Self {
                ctx: egui::Context::default(),
                editor: AudioClipEditor::default(),
                project,
                track,
                clip,
                cache: AudioBufferCache::default(),
            }
        }

        fn frame(&mut self, events: Vec<egui::Event>) -> AudioClipEditorOutput {
            let (out, _) = self.frame_full(events);
            out
        }

        /// Sets gain/fade-curve/slip directly, mirroring what the controls do
        /// (the canvas coordinates are covered by the pure mapping helpers).
        fn apply_gain_db(&mut self, db: f32) {
            let linear = 10f32.powf(db / 20.0);
            assert!(
                self.project
                    .set_audio_clip_gain(self.track, self.clip, linear)
            );
        }

        fn frame_full(
            &mut self,
            events: Vec<egui::Event>,
        ) -> (AudioClipEditorOutput, egui::FullOutput) {
            let mut out = AudioClipEditorOutput::default();
            let mut full = self.ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(900.0, 500.0),
                    )),
                    focused: true,
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        out = self.editor.ui(
                            ui,
                            &mut self.project,
                            self.track,
                            self.clip,
                            &self.cache,
                            0,
                        );
                    });
                },
            );
            full.textures_delta.clear();
            (out, full)
        }

        fn click(&mut self, pos: egui::Pos2, modifiers: egui::Modifiers) {
            let button = |pressed: bool| egui::Event::PointerButton {
                pos,
                pressed,
                button: egui::PointerButton::Primary,
                modifiers,
            };
            self.frame_full(vec![egui::Event::PointerMoved(pos)]);
            self.frame_full(vec![button(true)]);
            self.frame_full(vec![egui::Event::PointerMoved(pos)]);
            self.frame_full(vec![button(false)]);
        }

        fn bounds_of(&self, full: &egui::FullOutput, label: &str) -> egui::Rect {
            let nodes = full
                .platform_output
                .accesskit_update
                .as_ref()
                .unwrap()
                .nodes
                .iter();
            // Two fades share their curve names: the first in reading order is meant.
            nodes
                .filter(|(_, node)| node.label() == Some(label))
                .filter_map(|(_, node)| node.bounds())
                .min_by(|a, b| a.y0.total_cmp(&b.y0).then(a.x0.total_cmp(&b.x0)))
                .map(|bounds| {
                    egui::Rect::from_min_max(
                        egui::pos2(bounds.x0 as f32, bounds.y0 as f32),
                        egui::pos2(bounds.x1 as f32, bounds.y1 as f32),
                    )
                })
                .unwrap_or_else(|| panic!("no accesskit bounds for {label}"))
        }
    }

    #[test]
    fn gain_db_mapping_and_fade_curve_defaults() {
        let mut harness = Harness::new();
        harness.frame(vec![]);
        let ac = harness
            .project
            .audio_clip(harness.track, harness.clip)
            .unwrap();
        assert_eq!(ac.gain, 1.0);
        assert_eq!(ac.fade_in_curve, FadeCurve::EqualPower);
        assert_eq!(ac.fade_out_curve, FadeCurve::EqualPower);

        harness.apply_gain_db(6.0);
        let ac = harness
            .project
            .audio_clip(harness.track, harness.clip)
            .unwrap();
        assert!((ac.gain - 1.995_262).abs() < 1e-4, "gain {}", ac.gain);
        harness.apply_gain_db(-6.0);
        let ac = harness
            .project
            .audio_clip(harness.track, harness.clip)
            .unwrap();
        assert!((ac.gain - 0.501_187_2).abs() < 1e-4, "gain {}", ac.gain);

        // Fade shading gains mirror the engine curves at the midpoint.
        assert!(
            (eval_fade_gain(0.5, FadeCurve::EqualPower) - std::f32::consts::FRAC_1_SQRT_2).abs()
                < 1e-6
        );
        assert_eq!(eval_fade_gain(0.5, FadeCurve::Linear), 0.5);
        assert_eq!(eval_fade_gain(0.5, FadeCurve::SmoothS), 0.5);
    }

    #[test]
    fn slip_drag_clamps_offset_to_the_source_window() {
        // Direct drag-state exercise: Alt-drag right decreases the offset,
        // clamped at 0; dragging far left clamps at full - window.
        let mut harness = Harness::new();
        harness.frame(vec![]);
        let ac = harness
            .project
            .audio_clip_mut(harness.track, harness.clip)
            .unwrap();
        ac.offset_secs = 1.0;
        ac.source_window_secs = Some(2.0);

        // Simulate the slip update the canvas applies for a +dx drag of one
        // full span (span = window = 2 s): offset 1.0 - 2.0 clamps to 0.
        let full_secs: f64 = 3.0;
        let window_secs: f64 = 2.0;
        let span: f64 = window_secs;
        let dx_secs: f64 = span;
        let max_offset: f64 = (full_secs - window_secs).max(0.0);
        let new_offset: f64 = (1.0 - dx_secs).clamp(0.0, max_offset);
        assert_eq!(new_offset, 0.0);
        // And a huge leftward drag clamps at max_offset.
        let new_offset: f64 = (1.0f64 + 100.0).clamp(0.0, max_offset);
        assert_eq!(new_offset, max_offset);
    }

    #[test]
    fn fade_curve_change_persists_on_the_clip() {
        let mut harness = Harness::new();
        harness.frame(vec![]);
        let ac = harness
            .project
            .audio_clip_mut(harness.track, harness.clip)
            .unwrap();
        ac.fade_in_curve = FadeCurve::Linear;
        ac.fade_out_curve = FadeCurve::SmoothS;
        harness.frame(vec![]);
        let ac = harness
            .project
            .audio_clip(harness.track, harness.clip)
            .unwrap();
        assert_eq!(ac.fade_in_curve, FadeCurve::Linear);
        assert_eq!(ac.fade_out_curve, FadeCurve::SmoothS);
    }

    #[test]
    fn gain_slider_click_sets_decibel_gain() {
        let mut harness = Harness::new();
        harness.ctx.enable_accesskit();
        let (_, full) = harness.frame_full(vec![]);
        let bounds = harness.bounds_of(&full, "Clip Gain");
        let pos = egui::pos2(bounds.left() + bounds.width() * 0.98, bounds.center().y);
        harness.click(pos, egui::Modifiers::NONE);
        let gain = harness
            .project
            .audio_clip(harness.track, harness.clip)
            .unwrap()
            .gain;
        assert!(
            gain > 1.3,
            "clicking near +6 dB should raise gain, got {gain}"
        );
    }

    #[test]
    fn fade_curve_dropdown_changes_the_clip_curve() {
        let mut harness = Harness::new();
        harness.ctx.enable_accesskit();
        let (_, full) = harness.frame_full(vec![]);
        let bounds = harness.bounds_of(&full, "Equal Power");
        harness.click(bounds.center(), egui::Modifiers::NONE);
        let (_, full) = harness.frame_full(vec![]);
        let linear = harness.bounds_of(&full, "Linear");
        harness.click(linear.center(), egui::Modifiers::NONE);
        let ac = harness
            .project
            .audio_clip(harness.track, harness.clip)
            .unwrap();
        assert_eq!(ac.fade_in_curve, FadeCurve::Linear);
    }

    #[test]
    fn alt_drag_slips_the_window_and_clamps_at_both_ends() {
        let mut harness = Harness::new();
        harness.cache.insert(
            std::path::PathBuf::from("take.wav"),
            std::sync::Arc::new(daw_core::DecodedAudio::from_channels(
                48_000,
                vec![0.0; 144_000],
                vec![0.0; 144_000],
                vec![(0.0, 0.5); 200],
            )),
        );
        let ac = harness
            .project
            .audio_clip_mut(harness.track, harness.clip)
            .unwrap();
        ac.offset_secs = 1.0;
        ac.source_window_secs = Some(1.0); // window 1 s (1920 ticks at 120 BPM) of a 3 s source: max slip = 2 s
        harness.frame(vec![]);
        let rect = harness.editor.canvas_rect.expect("canvas drawn");
        let center = rect.center();
        let alt = egui::Modifiers {
            alt: true,
            ..Default::default()
        };
        let button = |pos: egui::Pos2, pressed: bool| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: alt,
        };

        // Drag right: the window slips earlier (offset decreases).
        harness.frame_full(vec![
            egui::Event::ModifiersChanged(alt),
            egui::Event::PointerMoved(center),
            button(center, true),
        ]);
        harness.frame_full(vec![egui::Event::PointerMoved(
            center + egui::vec2(12.0, 0.0),
        )]);
        harness.frame_full(vec![egui::Event::PointerMoved(
            center + egui::vec2(rect.width() * 0.2, 0.0),
        )]);
        // The last 20% of the motion is delivered only on release.
        let release = harness.frame(vec![button(
            center + egui::vec2(rect.width() * 0.4, 0.0),
            false,
        )]);
        assert!(release.audio_clips_dirty);
        assert!(!release.gesture_active);
        assert_eq!(harness.editor.drag, AudioEditorDrag::None);
        let offset = harness
            .project
            .audio_clip(harness.track, harness.clip)
            .unwrap()
            .offset_secs;
        assert!(
            (offset - 0.6).abs() < 0.001,
            "slip should land at the release position, got offset {offset}"
        );

        // Drag far left: clamped at max_offset = full - window = 2 s.
        harness.frame_full(vec![
            egui::Event::ModifiersChanged(alt),
            egui::Event::PointerMoved(center),
            button(center, true),
        ]);
        harness.frame_full(vec![egui::Event::PointerMoved(
            center - egui::vec2(12.0, 0.0),
        )]);
        let far_left = egui::pos2(rect.left() - rect.width(), center.y);
        harness.frame_full(vec![
            egui::Event::ModifiersChanged(alt),
            egui::Event::PointerMoved(far_left),
        ]);
        harness.frame_full(vec![
            egui::Event::ModifiersChanged(alt),
            button(far_left, false),
        ]);
        let offset = harness
            .project
            .audio_clip(harness.track, harness.clip)
            .unwrap()
            .offset_secs;
        assert!(
            (offset - 2.0).abs() < 1e-9,
            "slip clamps at max offset 2.0, got {offset}"
        );
        // The clip never moved on the timeline.
        assert_eq!(
            harness
                .project
                .audio_clip(harness.track, harness.clip)
                .unwrap()
                .start_tick,
            0
        );
    }

    #[test]
    fn editor_frame_with_off_barline_clip_start_does_not_panic() {
        // Regression test (audit P0-4 / tests #3+#7): a clip starting at
        // tick 960 (beat 2, not a barline) used to underflow the ruler
        // loop's `tick - clip.start_tick` subtraction.
        let mut harness = Harness::new();
        harness
            .project
            .audio_clip_mut(harness.track, harness.clip)
            .unwrap()
            .start_tick = 960;
        harness.frame(vec![]);
        harness.frame(vec![]);
    }

    #[test]
    fn one_tick_clip_warp_drag_and_double_click_do_not_panic() {
        // Regression test (audit #8 / test #4): lo>hi clamp ranges on a
        // 1-tick clip must be guarded in both drag and double-click paths.
        let mut harness = Harness::new();
        {
            let ac = harness
                .project
                .audio_clip_mut(harness.track, harness.clip)
                .unwrap();
            ac.length_ticks = 1;
            ac.warp_markers = vec![daw_core::WarpMarker {
                source_secs: 0.0,
                offset_ticks: 0,
            }];
        }
        harness.frame(vec![]);
        let rect = harness.editor.canvas_rect.expect("canvas drawn");
        let on_marker = egui::pos2(rect.left() + 2.0, rect.top() + 7.0);
        let button = |pos: egui::Pos2, pressed: bool| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        };
        // Drag the marker: hi<lo guard must skip the move, not panic.
        harness.frame_full(vec![egui::Event::PointerMoved(on_marker)]);
        harness.frame_full(vec![button(on_marker, true)]);
        harness.frame_full(vec![egui::Event::PointerMoved(
            on_marker + egui::vec2(30.0, 0.0),
        )]);
        harness.frame_full(vec![button(on_marker + egui::vec2(30.0, 0.0), false)]);
        // Double-click the ruler: guarded add must skip, not panic.
        harness.click(on_marker, egui::Modifiers::NONE);
        harness.click(on_marker, egui::Modifiers::NONE);
        let ac = harness
            .project
            .audio_clip(harness.track, harness.clip)
            .unwrap();
        assert_eq!(ac.length_ticks, 1);
        assert_eq!(ac.warp_markers.len(), 1, "no marker added on a 1-tick clip");
    }
    #[test]
    fn secondary_click_removes_a_warp_marker_only_in_the_ruler() {
        let mut harness = Harness::new();
        let ac = harness
            .project
            .audio_clip_mut(harness.track, harness.clip)
            .unwrap();
        ac.looped = true;
        ac.loop_length_ticks = Some(960);
        ac.source_window_secs = Some(0.5);
        ac.warp_markers.push(daw_core::WarpMarker {
            source_secs: 0.25,
            offset_ticks: 480,
        });

        harness.frame(vec![]);
        let canvas = harness.editor.canvas_rect.unwrap();
        let mut secondary_click = |pos| {
            harness.frame(vec![egui::Event::PointerMoved(pos)]);
            let button = |pressed| egui::Event::PointerButton {
                pos,
                pressed,
                button: egui::PointerButton::Secondary,
                modifiers: egui::Modifiers::NONE,
            };
            harness.frame(vec![button(true)]);
            harness.frame(vec![button(false)]).audio_clips_dirty
        };

        assert!(
            !secondary_click(canvas.center()),
            "the marker's hairline is not a removal target"
        );
        assert!(secondary_click(egui::pos2(
            canvas.center().x,
            canvas.top() + 7.0
        )));
        assert!(
            harness
                .project
                .audio_clip(harness.track, harness.clip)
                .unwrap()
                .warp_markers
                .is_empty()
        );
    }

    #[test]
    fn first_loop_seam_is_not_a_fade_out_handle() {
        let mut harness = Harness::new();
        let ac = harness
            .project
            .audio_clip_mut(harness.track, harness.clip)
            .unwrap();
        ac.looped = true;
        ac.loop_length_ticks = Some(960);
        ac.source_window_secs = Some(0.5);

        harness.frame(vec![]);
        let canvas = harness.editor.canvas_rect.unwrap();
        let start = egui::pos2(canvas.right() - 3.0, canvas.top() + 26.0);
        let end = start - egui::vec2(canvas.width() / 4.0, 0.0);
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        };
        harness.frame(vec![egui::Event::PointerMoved(start), button(start, true)]);
        harness.frame(vec![egui::Event::PointerMoved(end)]);
        assert!(!harness.frame(vec![button(end, false)]).audio_clips_dirty);
        assert_eq!(
            harness
                .project
                .audio_clip(harness.track, harness.clip)
                .unwrap()
                .fade_out_ticks,
            480
        );
    }

    #[test]
    fn slipping_past_the_first_cycle_seam_does_not_wrap_the_source_delta() {
        let mut harness = Harness::new();
        harness.cache.insert(
            std::path::PathBuf::from("take.wav"),
            std::sync::Arc::new(daw_core::DecodedAudio::from_channels(
                48_000,
                vec![0.0; 144_000],
                vec![0.0; 144_000],
                vec![(0.0, 0.5); 200],
            )),
        );
        let ac = harness
            .project
            .audio_clip_mut(harness.track, harness.clip)
            .unwrap();
        ac.looped = true;
        ac.loop_length_ticks = Some(960);
        ac.source_window_secs = Some(0.5);
        ac.offset_secs = 1.0;
        ac.fade_in_ticks = 0;

        harness.frame(vec![]);
        let canvas = harness.editor.canvas_rect.unwrap();
        let start = egui::pos2(canvas.left() + canvas.width() * 0.875, canvas.center().y);
        let end = egui::pos2(canvas.left() + canvas.width() * 1.125, start.y);
        let alt = egui::Modifiers {
            alt: true,
            ..Default::default()
        };
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: alt,
        };
        harness.frame(vec![
            egui::Event::ModifiersChanged(alt),
            egui::Event::PointerMoved(start),
            button(start, true),
        ]);
        harness.frame(vec![egui::Event::PointerMoved(
            start + egui::vec2(12.0, 0.0),
        )]);
        harness.frame(vec![button(end, false)]);
        let offset = harness
            .project
            .audio_clip(harness.track, harness.clip)
            .unwrap()
            .offset_secs;
        assert!(
            (offset - 0.875).abs() < 0.002,
            "expected slip left, got {offset}"
        );
    }

    #[test]
    fn a_quiet_take_is_drawn_taller_but_silence_is_not() {
        assert_eq!(fit_height(0.0), 1.0);
        assert_eq!(fit_height(0.001), 1.0, "room noise stays flat");
        assert!((fit_height(0.1) - 8.0).abs() < 1e-4);
        assert_eq!(fit_height(1.0), 1.0, "never shorter than it is");
        let peaks = [(-0.1, 0.2), (-0.9, 0.3), (0.0, 0.05), (0.0, 0.01)];
        assert_eq!(window_peak(&peaks, 0.0, 1.0), 0.9);
        assert_eq!(window_peak(&peaks, 0.5, 0.5), 0.05, "only the clip's part");
        assert_eq!(window_peak(&[], 0.0, 1.0), 0.0);
    }

    #[test]
    fn both_fades_drag_from_their_flags_even_at_zero() {
        for fade_in in [true, false] {
            let mut harness = Harness::new();
            let ac = harness
                .project
                .audio_clip_mut(harness.track, harness.clip)
                .unwrap();
            ac.fade_in_ticks = 0;
            ac.fade_out_ticks = 0;
            harness.frame(vec![]);
            let canvas = harness.editor.canvas_rect.unwrap();
            let x = if fade_in {
                canvas.left()
            } else {
                canvas.right()
            };
            let start = fade_grip(canvas, x, fade_in).center();
            let toward = if fade_in { 0.25 } else { -0.25 };
            let end = start + egui::vec2(canvas.width() * toward, 0.0);
            let button = |pos, pressed| egui::Event::PointerButton {
                pos,
                pressed,
                button: egui::PointerButton::Primary,
                modifiers: egui::Modifiers::NONE,
            };
            harness.frame(vec![egui::Event::PointerMoved(start), button(start, true)]);
            harness.frame(vec![egui::Event::PointerMoved(end)]);
            harness.frame(vec![button(end, false)]);
            let ac = harness
                .project
                .audio_clip(harness.track, harness.clip)
                .unwrap();
            let (moved, still) = if fade_in {
                (ac.fade_in_ticks, ac.fade_out_ticks)
            } else {
                (ac.fade_out_ticks, ac.fade_in_ticks)
            };
            assert!((450..=520).contains(&moved), "{fade_in}: {moved}");
            assert_eq!(still, 0);
        }
    }

    /// The harness clip linked to an aligned one on a second microphone.
    fn linked_pair() -> (Harness, (u64, u64)) {
        let mut harness = Harness::new();
        for file in ["take.wav", "room.wav"] {
            harness.cache.insert(
                std::path::PathBuf::from(file),
                std::sync::Arc::new(daw_core::DecodedAudio::from_channels(
                    48_000,
                    vec![0.0; 144_000],
                    vec![0.0; 144_000],
                    vec![(0.0, 0.5); 200],
                )),
            );
        }
        let clip = harness
            .project
            .audio_clip_mut(harness.track, harness.clip)
            .unwrap();
        clip.offset_secs = 1.0;
        clip.source_window_secs = Some(1.0);
        clip.fade_in_ticks = 0;
        clip.fade_out_ticks = 0;
        let (start, length) = (clip.start_tick, clip.length_ticks);
        let room = harness.project.add_track("Room").unwrap();
        let other = harness
            .project
            .add_audio_clip(room, "Room", "room.wav", start, length)
            .unwrap();
        let clip = harness.project.audio_clip_mut(room, other).unwrap();
        clip.offset_secs = 1.25;
        clip.source_window_secs = Some(1.0);
        for track in [harness.track, room] {
            harness.project.track_mut(track).unwrap().edit_group = 1;
        }
        (harness, (room, other))
    }

    fn drag(
        harness: &mut Harness,
        from: egui::Pos2,
        to: egui::Pos2,
        modifiers: egui::Modifiers,
    ) -> AudioClipEditorOutput {
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers,
        };
        harness.frame(vec![
            egui::Event::ModifiersChanged(modifiers),
            egui::Event::PointerMoved(from),
            button(from, true),
        ]);
        let held = harness.frame(vec![egui::Event::PointerMoved(from.lerp(to, 0.5))]);
        harness.frame(vec![button(to, false)]);
        held
    }

    #[test]
    fn fades_and_slips_reach_every_linked_clip() {
        let alt = egui::Modifiers {
            alt: true,
            ..Default::default()
        };
        let (mut harness, (room, other)) = linked_pair();
        harness.frame(vec![]);
        let canvas = harness.editor.canvas_rect.unwrap();
        let clips = |h: &Harness| {
            [(h.track, h.clip), (room, other)]
                .map(|(t, c)| h.project.audio_clip(t, c).unwrap().clone())
        };
        for fade_in in [true, false] {
            let x = if fade_in {
                canvas.left()
            } else {
                canvas.right()
            };
            let from = fade_grip(canvas, x, fade_in).center();
            let toward = if fade_in { 0.25 } else { -0.25 };
            let to = from + egui::vec2(canvas.width() * toward, 0.);
            drag(&mut harness, from, to, egui::Modifiers::NONE);
            let fades = clips(&harness).map(|c| {
                if fade_in {
                    c.fade_in_ticks
                } else {
                    c.fade_out_ticks
                }
            });
            assert!((450..=520).contains(&fades[0]), "{fades:?}");
            assert_eq!(fades[0], fades[1], "fade in: {fade_in}");
        }
        let center = canvas.center();
        let to = center + egui::vec2(canvas.width() * 0.4, 0.);
        drag(&mut harness, center, to, alt);
        let [near, far] = clips(&harness).map(|c| c.offset_secs);
        assert!((near - 0.6).abs() < 0.002, "{near}");
        assert!((far - 0.85).abs() < 0.002, "{far}");
        // Both stop where the first of them runs out of audio.
        drag(
            &mut harness,
            center - egui::vec2(canvas.width() * 0.4, 0.),
            center + egui::vec2(canvas.width() * 0.5, 0.),
            alt,
        );
        let [near, far] = clips(&harness).map(|c| c.offset_secs);
        assert!(
            near.abs() < 1e-6 && (far - 0.25).abs() < 1e-6,
            "{near} {far}"
        );
    }

    #[test]
    fn a_link_that_no_longer_lines_up_warns_instead_of_fading_one_clip() {
        let (mut harness, (room, other)) = linked_pair();
        harness
            .project
            .audio_clip_mut(room, other)
            .unwrap()
            .start_tick += 480;
        harness.frame(vec![]);
        let canvas = harness.editor.canvas_rect.unwrap();
        let from = fade_grip(canvas, canvas.left(), true).center();
        let to = from + egui::vec2(canvas.width() * 0.25, 0.);
        let held = drag(&mut harness, from, to, egui::Modifiers::NONE);
        assert!(held.status.is_some());
        let clip = harness
            .project
            .audio_clip(harness.track, harness.clip)
            .unwrap();
        assert_eq!(clip.fade_in_ticks, 0);
    }
}
