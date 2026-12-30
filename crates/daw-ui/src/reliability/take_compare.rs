//! Review one loop pass at a time without selecting it or seeking the session.
//! The preview voice reads a window of the original decoded recording. The
//! project changes only when the user explicitly keeps a take or a bar.

use crate::{DawApp, SelectedClip, edit::Sync, theme::palette, timeline};
use daw_core::{AudioClip, Command, DecodedAudio, MappedChannels, TempoMap};
use eframe::egui;
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

pub(crate) struct Preview {
    track: u64,
    clip: u64,
    pass: usize,
}

/// A zero-copy view, including for long recordings backed by mapped PCM.
/// Both the view and its source are retired off the audio thread.
struct Window {
    source: Arc<DecodedAudio>,
    frames: Range<usize>,
    padded: bool,
}

impl MappedChannels for Window {
    fn left(&self) -> &[f32] {
        &self.source.left_slice()[self.frames.clone()]
    }

    fn right(&self) -> &[f32] {
        &self.source.right_slice()[self.frames.clone()]
    }

    fn frames(&self) -> usize {
        self.frames.len()
    }
}

fn source_window(
    clip: &AudioClip,
    pass: usize,
    range: &Range<u64>,
    tempo: &TempoMap,
    cache: &daw_engine::AudioBufferCache,
) -> Option<Window> {
    let take = clip.takes.get(pass)?;
    // Until a frame edit commits, the visible clip may have been slipped
    // or relinked more recently than its active-take snapshot.
    let (path, offset) = if pass == clip.active_take {
        (&clip.file_path, clip.offset_secs)
    } else {
        (&take.file_path, take.offset_secs)
    };
    let audio = cache.get_cached(Path::new(path))?;
    let frame = |tick| {
        let local = clip.source_secs_at_tick(tick, tempo) - clip.offset_secs;
        ((offset + local) * f64::from(audio.sample_rate)).round() as usize
    };
    // Loop passes normally share a continuous recording. Never spill over
    // into the next pass if the clip was lengthened after it was recorded.
    let end = clip
        .takes
        .get(pass + 1)
        .filter(|next| &next.file_path == path && next.offset_secs > offset)
        .map_or(audio.frame_count(), |next| {
            ((next.offset_secs * f64::from(audio.sample_rate)).round() as usize)
                .min(audio.frame_count())
        });
    let requested_end = frame(range.end);
    let frames = frame(range.start)..requested_end.min(end);
    // The final pass can stop early. Don't advertise a silent tail as a
    // usable replacement, or pad it: a shorter bar can still be auditioned.
    if frames.len() < 2 || requested_end > end.saturating_add(1) {
        return None;
    }
    let rate = f64::from(audio.sample_rate);
    let padded =
        path == &clip.file_path
            && clip.recording_gaps.iter().take(4096).any(|&(a, b)| {
                a < b && a * rate < frames.end as f64 && b * rate > frames.start as f64
            });
    Some(Window {
        source: Arc::clone(audio),
        padded,
        frames,
    })
}

impl DawApp {
    pub(crate) fn stop_take_preview(&mut self) {
        if self.studio.take_preview.take().is_some() {
            self.send_command(Command::PreviewAudio(None));
        }
    }

    pub(crate) fn check_take_preview(&mut self) {
        let Some(p) = &self.studio.take_preview else {
            return;
        };
        if self.audio.preview_voice.strong_count() == 0 {
            self.studio.take_preview = None;
        } else if !self.reliability.open
            || self.reliability.page != super::Page::Takes
            || self.project.transport.playing
            || self.recording.session.is_some()
            || self.recording.is_finalizing()
            || self.selected_track_id != Some(p.track)
            || self.selected_clip != Some(SelectedClip::Audio(p.clip))
            || self
                .project
                .audio_clip(p.track, p.clip)
                .is_none_or(|c| c.takes.len() < 2 || c.looped)
        {
            self.stop_take_preview();
        }
    }

    fn audition_pass(&mut self, track: u64, clip: u64, pass: usize, source: Window) {
        self.stop_sample_preview();
        let packet = Arc::new(DecodedAudio::from_mapped(
            source.source.sample_rate,
            Vec::new(),
            Arc::new(source),
        ));
        self.send_command(Command::PreviewAudio(Some(packet)));
        self.studio.take_preview = Some(Preview { track, clip, pass });
    }

    /// Bar numbers are one-based, with zero reserved for the entire clip.
    /// Keep this UI-only choice scoped to the document and clip.
    fn choose_take_range(
        &self,
        ui: &mut egui::Ui,
        key: egui::Id,
        clip: &AudioClip,
    ) -> (Range<u64>, bool) {
        let meter = self.project.signature_map();
        let first = meter.bar_index(clip.start_tick) + 1;
        let last = meter.bar_index(clip.end_tick() - 1) + 1;
        let mut bar = ui.data(|d| d.get_temp::<u64>(key)).unwrap_or(0);
        let old = bar;
        if first != last {
            ui.horizontal_wrapped(|ui| {
                ui.selectable_value(&mut bar, 0, "Whole clip");
                if ui.selectable_label(bar > 0, "One bar").clicked() && bar == 0 {
                    let at = self.transport.playhead_tick;
                    bar = if (clip.start_tick..clip.end_tick()).contains(&at) {
                        meter.bar_index(at) + 1
                    } else {
                        first
                    };
                }
                if bar > 0 {
                    bar = bar.clamp(first, last);
                    ui.add(crate::theme::boxed(
                        egui::DragValue::new(&mut bar)
                            .range(first..=last)
                            .prefix("Bar "),
                    ));
                    if ui
                        .add_enabled(bar > first, egui::Button::new("Previous"))
                        .clicked()
                    {
                        bar -= 1;
                    }
                    if ui
                        .add_enabled(bar < last, egui::Button::new("Next"))
                        .clicked()
                    {
                        bar += 1;
                    }
                }
            });
        } else {
            bar = 0;
        }
        if bar != old {
            ui.data_mut(|d| d.insert_temp(key, bar));
        }
        let range = if bar == 0 {
            clip.start_tick..clip.end_tick()
        } else {
            clip.start_tick.max(meter.bar_tick(bar - 1))..clip.end_tick().min(meter.bar_tick(bar))
        };
        (range, bar != old)
    }

    pub(super) fn take_comparison(&mut self, ui: &mut egui::Ui, unlocked: bool) {
        let (Some(track), Some(SelectedClip::Audio(id))) =
            (self.selected_track_id, self.selected_clip)
        else {
            return;
        };
        let Some(clip) = self
            .project
            .audio_clip(track, id)
            .filter(|c| c.takes.len() > 1 && c.length_ticks > 0)
        else {
            return;
        };
        ui.heading(format!("Compare takes · {}", clip.name));
        if clip.looped {
            ui.weak("Use the take lanes to compare a repeated clip.");
            ui.separator();
            return;
        }
        let key = ui
            .scope_id()
            .with(("take_bar", self.doc.generation, track, id));
        let (range, mut stop) = self.choose_take_range(ui, key, clip);
        let whole = range == (clip.start_tick..clip.end_tick());
        let tempo = self.project.tempo_map();
        // Never split just one mic. Preflight the same group that the
        // arrangement's take switcher uses, including its frozen-track check.
        let members = timeline::linked_audio_members(&self.project, track, id).filter(|ids| {
            ids.iter().all(|&(t, c)| {
                self.project.audio_clip(t, c).is_some_and(|other| {
                    !other.looped
                        && other.active_take == clip.active_take
                        && other.takes.len() == clip.takes.len()
                })
            })
        });
        let listening = self.studio.take_preview.as_ref().map(|p| p.pass);
        let can_listen = unlocked && self.audio.engine.is_some() && !self.project.transport.playing;
        if !unlocked {
            ui.weak("Finish recording or editing before comparing takes.");
        } else if self.project.transport.playing {
            ui.weak("Stop playback to listen to individual takes.");
        } else if self.audio.engine.is_none() {
            ui.weak("Connect an audio output to listen.");
        } else {
            ui.weak("Listen to this track’s raw recording, without effects or edits.");
        }
        match members.as_deref() {
            None => {
                ui.weak("To keep a take, align the linked clips and active passes and unfreeze all tracks.");
            }
            Some(ids) if ids.len() > 1 => {
                ui.weak(format!("Keep applies to all {} linked tracks.", ids.len()));
            }
            _ => {}
        }
        let mut listen = None;
        let mut keep = None;
        let row_height = ui.spacing().interact_size.y.max(26.);
        egui::ScrollArea::vertical()
            .id_salt(key)
            .max_height(190.)
            .show_rows(ui, row_height, clip.takes.len(), |ui, rows| {
                for pass in rows {
                    let window = source_window(clip, pass, &range, &tempo, &self.audio_cache);
                    let playing = listening == Some(pass);
                    ui.horizontal(|ui| {
                        ui.set_height(row_height);
                        let label =
                            format!("{} {}", if playing { "Stop" } else { "Listen" }, pass + 1);
                        let button = egui::Button::new(label).min_size(egui::vec2(80., 0.));
                        if ui
                            .add_enabled(playing || (can_listen && window.is_some()), button)
                            .clicked()
                        {
                            if playing {
                                stop = true;
                            } else {
                                listen = Some(pass);
                            }
                        }
                        let Some(w) = &window else {
                            ui.weak("Incomplete or missing audio");
                            return;
                        };
                        let color = if playing || pass == clip.active_take {
                            palette::HIGHLIGHT
                        } else {
                            palette::text_muted()
                        };
                        let width = (ui.available_width() - 138.).clamp(24., 270.);
                        let (rect, _) =
                            ui.allocate_exact_size(egui::vec2(width, 22.), egui::Sense::hover());
                        timeline::draw_waveform(ui.painter(), rect, &w.source, 1., color, |x| {
                            (w.frames.start as f64 + x * w.frames.len() as f64)
                                / w.source.frame_count() as f64
                        });
                        if w.padded {
                            ui.colored_label(crate::theme::role::ON_DANGER_CONTAINER, "Gap")
                                .on_hover_text(
                                    "Input dropped out here. This pass contains padded silence.",
                                );
                        }
                        if pass == clip.active_take {
                            ui.colored_label(color, "In use");
                        } else if ui
                            .add_enabled(
                                unlocked && members.is_some(),
                                egui::Button::new(if whole { "Keep take" } else { "Keep bar" }),
                            )
                            .clicked()
                        {
                            keep = Some(pass);
                        }
                    });
                }
            });
        ui.separator();
        if let (Some(pass), Some(ids)) = (keep, members) {
            if ids.iter().any(|&(t, c)| {
                let member = self.project.audio_clip(t, c).expect("preflighted clip");
                source_window(member, pass, &range, &tempo, &self.audio_cache).is_none()
            }) {
                self.studio.notice =
                    "A linked pass is incomplete or missing. Nothing was changed.".into();
                return;
            }
            let split_prefix = range.start > clip.start_tick;
            self.stop_take_preview();
            self.studio.notice.clear();
            self.edit(Sync::AUDIO, |app| {
                for (t, c) in ids {
                    if whole {
                        app.project.set_audio_clip_take(t, c, pass);
                    } else {
                        app.project
                            .comp_audio_take_range(t, c, pass, range.start, range.end);
                    }
                }
                // A comp leaves the original ID on the first piece. If
                // there's a prefix, follow the chosen bar immediately after it.
                if split_prefix
                    && let Some(selected_piece) = app
                        .project
                        .track(track)
                        .and_then(|t| t.audio_clips.iter().skip_while(|c| c.id != id).nth(1))
                        .filter(|c| c.start_tick == range.start)
                {
                    let selected = SelectedClip::Audio(selected_piece.id);
                    app.selected_clip = Some(selected);
                    app.timeline.selection = vec![(track, selected)];
                }
            });
        } else if let Some(pass) = listen
            && let Some(w) = source_window(clip, pass, &range, &tempo, &self.audio_cache)
        {
            self.audition_pass(track, id, pass, w);
        } else if stop {
            self.stop_take_preview();
        }
    }
}
