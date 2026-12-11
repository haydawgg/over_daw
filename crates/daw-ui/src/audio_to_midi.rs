//! "Import Audio / YouTube to MIDI" panel.
//!
//! Collects a local file (via the shared async file picker) or a YouTube
//! URL, the separation backend, the stems to extract, and transcription
//! sensitivity controls; then drives the daw-engine background pipeline
//! ([`daw_engine::spawn_pipeline`]) without ever blocking the UI thread.
//! Finished results apply through the same history/sync path as a MIDI file
//! import, so a YouTube import is one ordinary undo step.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;

use daw_engine::audio_to_midi::StemKind as MidiStemKind;
use daw_engine::{
    AudioSource, PipelineConfig, PipelineProgress, SeparatorBackend, TranscriptionConfig,
    apply_import_result, spawn_pipeline,
};
use eframe::egui;

use crate::project_files::FilePicker;
use crate::{DawApp, first_selected_clip};

struct AudioToMidiJob {
    progress: Receiver<PipelineProgress>,
    cancel: Arc<AtomicBool>,
    /// The user pressed Cancel: ignore late progress and never apply a Ready.
    cancel_requested: bool,
    /// Project generation at start; a result landing after a project switch
    /// is discarded (the tracks it would attach to no longer exist).
    project_generation: u64,
    quantize: bool,
    adopt_bpm: bool,
}

/// Panel state for the audio-to-MIDI import dialog.
pub(crate) struct AudioToMidiPanel {
    pub open: bool,
    url: String,
    file_path: Option<PathBuf>,
    /// `false` = Local ONNX/on-device, `true` = Remote API.
    backend_api: bool,
    api_endpoint: String,
    stem_drums: bool,
    stem_bass: bool,
    stem_other: bool,
    stem_vocals: bool,
    onset_threshold: f32,
    frame_threshold: f32,
    min_note_secs: f32,
    quantize: bool,
    adopt_bpm: bool,
    job: Option<AudioToMidiJob>,
    error: Option<String>,
    stage: String,
    progress_fraction: f32,
}

impl Default for AudioToMidiPanel {
    fn default() -> Self {
        Self {
            open: false,
            url: String::new(),
            file_path: None,
            backend_api: false,
            api_endpoint: String::new(),
            stem_drums: true,
            stem_bass: true,
            stem_other: true,
            stem_vocals: true,
            onset_threshold: 0.5,
            frame_threshold: 0.3,
            min_note_secs: 0.08,
            quantize: true,
            adopt_bpm: true,
            job: None,
            error: None,
            stage: String::new(),
            progress_fraction: 0.0,
        }
    }
}

impl AudioToMidiPanel {
    fn enabled_stems(&self) -> Vec<MidiStemKind> {
        let mut stems = Vec::new();
        if self.stem_drums {
            stems.push(MidiStemKind::Drums);
        }
        if self.stem_bass {
            stems.push(MidiStemKind::Bass);
        }
        if self.stem_other {
            stems.push(MidiStemKind::Other);
        }
        if self.stem_vocals {
            stems.push(MidiStemKind::Vocals);
        }
        stems
    }

    fn has_source(&self) -> bool {
        !self.url.trim().is_empty() || self.file_path.is_some()
    }

    pub(crate) fn is_running(&self) -> bool {
        self.job.is_some()
    }

    /// Drops any running import without applying it (project replacement,
    /// app shutdown). The worker is cancelled and its result discarded.
    pub(crate) fn abandon(&mut self) {
        if let Some(job) = self.job.take() {
            job.cancel.store(true, Ordering::Relaxed);
        }
        self.stage.clear();
        self.progress_fraction = 0.0;
        self.error = None;
        self.open = false;
    }

    /// Records the file chosen in the shared picker (a file pick wins over
    /// any typed URL) and reopens the panel.
    pub(crate) fn set_file_path(&mut self, path: PathBuf) {
        self.file_path = Some(path);
        self.url.clear();
        self.error = None;
        self.open = true;
    }

    fn cancel(&mut self) {
        if let Some(job) = &mut self.job {
            job.cancel_requested = true;
            job.cancel.store(true, Ordering::Relaxed);
        }
    }
}

impl DawApp {
    /// Starts the background pipeline from the panel's current settings.
    fn start_audio_to_midi_import(&mut self, ui_time: f64) {
        let panel = &self.audio_to_midi;
        if panel.is_running() {
            return;
        }
        let enabled_stems = panel.enabled_stems();
        if enabled_stems.is_empty() {
            self.set_status("Choose at least one stem to extract", true, ui_time);
            return;
        }
        // Preflight the track budget: the pipeline can take minutes, and
        // discovering the limit only afterwards wastes that work.
        if self.project.tracks.len() + enabled_stems.len() > daw_core::MAX_TRACKS {
            let free = daw_core::MAX_TRACKS.saturating_sub(self.project.tracks.len());
            let message = format!(
                "Not enough track slots: {} stem(s) selected but only {free} free \
                 (the project limit is {})",
                enabled_stems.len(),
                daw_core::MAX_TRACKS
            );
            self.audio_to_midi.error = Some(message.clone());
            self.set_status(message, true, ui_time);
            return;
        }
        if panel.backend_api && panel.api_endpoint.trim().is_empty() {
            let message = "Enter the remote stem-separation API endpoint".to_owned();
            self.audio_to_midi.error = Some(message.clone());
            self.set_status(message, true, ui_time);
            return;
        }
        let source = if panel.url.trim().is_empty() {
            match &panel.file_path {
                Some(path) => AudioSource::File(path.clone()),
                None => {
                    self.set_status("Choose an audio file or paste a YouTube URL", true, ui_time);
                    return;
                }
            }
        } else {
            AudioSource::YouTube(panel.url.clone())
        };
        let backend = if panel.backend_api {
            SeparatorBackend::Api {
                endpoint: panel.api_endpoint.clone(),
            }
        } else {
            SeparatorBackend::LocalOnnx
        };
        let config = PipelineConfig {
            source,
            enabled_stems,
            backend,
            transcription: TranscriptionConfig {
                onset_threshold: panel.onset_threshold.clamp(0.0, 1.0),
                frame_threshold: panel.frame_threshold.clamp(0.0, 1.0),
                min_note_secs: f64::from(panel.min_note_secs.clamp(0.01, 1.0)),
            }
            .sanitized(),
        };
        let (rx, cancel) = match spawn_pipeline(config) {
            Ok(handles) => handles,
            Err(err) => {
                let message = err.to_string();
                self.audio_to_midi.error = Some(message.clone());
                self.set_status(message, true, ui_time);
                return;
            }
        };
        self.audio_to_midi.job = Some(AudioToMidiJob {
            progress: rx,
            cancel,
            cancel_requested: false,
            project_generation: self.project_generation,
            quantize: panel.quantize,
            adopt_bpm: panel.adopt_bpm,
        });
        self.audio_to_midi.error = None;
        self.audio_to_midi.stage = "Downloading / decoding…".to_owned();
        self.audio_to_midi.progress_fraction = 0.0;
        self.set_status("Importing audio to MIDI…", false, ui_time);
    }

    /// Drains worker progress; applies a finished import as one undo step.
    pub(crate) fn poll_audio_to_midi(&mut self, ui_time: f64) {
        if self.audio_to_midi.job.is_none() {
            return;
        }
        // A live gesture owns the undo history this frame. Leave terminal
        // events queued until it commits, or the import snapshot would split
        // one drag into two undo steps.
        if self.gesture_in_progress {
            return;
        }
        let (quantize, adopt_bpm, generation, cancel_requested) = {
            let Some(job) = &self.audio_to_midi.job else {
                return;
            };
            (
                job.quantize,
                job.adopt_bpm,
                job.project_generation,
                job.cancel_requested,
            )
        };
        let mut disconnected = false;
        let mut drained: Vec<PipelineProgress> = Vec::new();
        {
            let job = self.audio_to_midi.job.as_ref().expect("checked job");
            loop {
                match job.progress.try_recv() {
                    Ok(event) => drained.push(event),
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        if drained.is_empty() && !disconnected {
            return;
        }
        let terminal = disconnected
            || drained.iter().any(|event| {
                matches!(
                    event,
                    PipelineProgress::Ready(_)
                        | PipelineProgress::Cancelled
                        | PipelineProgress::Error(_)
                )
            });
        if !terminal {
            // Progress only: update the bar unless the user already cancelled.
            if !cancel_requested {
                for event in &drained {
                    match event {
                        PipelineProgress::Downloading(frac) => {
                            self.audio_to_midi.stage = "Downloading / decoding…".to_owned();
                            self.audio_to_midi.progress_fraction = frac.clamp(0.0, 1.0) * 0.3;
                        }
                        PipelineProgress::SeparatingStems(frac) => {
                            self.audio_to_midi.stage = "Separating stems…".to_owned();
                            self.audio_to_midi.progress_fraction = 0.3 + frac.clamp(0.0, 1.0) * 0.3;
                        }
                        PipelineProgress::TranscribingStem(kind, frac) => {
                            self.audio_to_midi.stage = format!("Transcribing {}…", kind.label());
                            self.audio_to_midi.progress_fraction = 0.6 + frac.clamp(0.0, 1.0) * 0.4;
                        }
                        PipelineProgress::Ready(_)
                        | PipelineProgress::Cancelled
                        | PipelineProgress::Error(_) => {}
                    }
                }
            }
            return;
        }
        self.audio_to_midi.job = None;
        self.audio_to_midi.progress_fraction = 0.0;
        self.audio_to_midi.stage.clear();

        if cancel_requested
            || drained
                .iter()
                .any(|event| matches!(event, PipelineProgress::Cancelled))
        {
            // The user asked to stop: never apply a Ready that raced the
            // cancel flag, and report cancellation as information, not an error.
            self.set_status("Audio-to-MIDI import cancelled", false, ui_time);
            return;
        }
        let failure = drained.iter().find_map(|event| match event {
            PipelineProgress::Error(message) => Some(message.clone()),
            _ => None,
        });
        let ready = drained.into_iter().find_map(|event| match event {
            PipelineProgress::Ready(result) => Some(result),
            _ => None,
        });
        if let Some(message) = failure {
            if message.trim().eq_ignore_ascii_case("cancelled") {
                self.set_status("Audio-to-MIDI import cancelled", false, ui_time);
            } else {
                self.audio_to_midi.error = Some(message.clone());
                self.set_status(message, true, ui_time);
            }
            return;
        }
        let Some(result) = ready else {
            let message = "the audio-to-MIDI worker stopped unexpectedly".to_owned();
            self.audio_to_midi.error = Some(message.clone());
            self.set_status(message, true, ui_time);
            return;
        };
        if generation != self.project_generation {
            self.audio_to_midi.error = Some(
                "The project changed while importing; the result was discarded. \
                 Run the import again."
                    .to_owned(),
            );
            self.set_status("Import discarded: project changed", true, ui_time);
            return;
        }
        // Fold any live CLAP parameter state into the project before the
        // pre-import snapshot, matching every other edit path.
        self.snapshot_clap_states_into_project();
        let before = self.project.clone();
        let created = apply_import_result(&mut self.project, &result, quantize, adopt_bpm);
        if created.is_empty() {
            // Applying may already have adopted the detected tempo; restore
            // the exact pre-import project so model and engine stay in sync.
            self.project = before;
            self.sync_selection_bounds();
            let message = "Could not add the transcribed stems (the project already has the \
                 maximum number of tracks)"
                .to_owned();
            self.audio_to_midi.error = Some(message.clone());
            self.set_status(message, true, ui_time);
            return;
        }
        // Through the undo funnel (records one step + dirty refresh); the
        // engine resync below stays explicit with this call's ui_time.
        self.commit_edit(&before, crate::edit::Sync::NONE);
        self.audio_to_midi.open = false;
        self.audio_to_midi.error = None;
        self.selected_track_id = Some(created[0]);
        self.selected_clip = first_selected_clip(&self.project, Some(created[0]));
        self.bottom_tab = crate::BottomTab::PianoRoll;
        // The tab change happens in logic(), before the UI's usual focus
        // reset; set focus here so Mixer focus cannot linger over the roll.
        self.editor_focus = crate::EditorFocus::PianoRoll;
        self.sync_project_to_engine(false, Some(ui_time));
        // Only stems that actually landed count toward the note total.
        let note_count: usize = result
            .stems
            .iter()
            .take(created.len())
            .map(|stem| stem.notes.len())
            .sum();
        let tempo_note = result.bpm.map_or_else(
            || "tempo not detected".to_owned(),
            |bpm| format!("~{bpm:.0} BPM"),
        );
        let partial = created.len() < result.stems.len();
        let message = if partial {
            format!(
                "Imported {} of {} stems from {} (track limit reached): \
                 {note_count} notes, {tempo_note}",
                created.len(),
                result.stems.len(),
                result.title
            )
        } else {
            format!(
                "Imported {}: {} stem(s), {note_count} notes, {tempo_note} ({})",
                result.title,
                created.len(),
                result.separator_label
            )
        };
        self.set_status(message, partial, ui_time);
    }

    /// Draws the import modal (no-op while closed).
    pub(crate) fn draw_audio_to_midi_panel(&mut self, ctx: &egui::Context, ui_time: f64) {
        if !self.audio_to_midi.open {
            return;
        }
        let mut start_clicked = false;
        let mut browse_clicked = false;
        let mut cancel_clicked = false;
        let mut close_clicked = false;
        let modal = egui::Modal::new(egui::Id::unique("audio_to_midi_import")).show(ctx, |ui| {
            ui.set_width(460.0);
            ui.label(crate::theme::heading("Import Audio / YouTube to MIDI").size(16.0));
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(
                    "Separates the audio into stems and transcribes each to a MIDI \
                     track. Runs in the background; the engine keeps playing.",
                )
                .color(crate::theme::palette::TEXT_MUTED),
            );
            ui.add_space(10.0);

            let running = self.audio_to_midi.is_running();
            let cancelling = self
                .audio_to_midi
                .job
                .as_ref()
                .is_some_and(|job| job.cancel_requested);
            // Scroll the body so the footer stays reachable on short windows
            // and high UI zoom (long yt-dlp errors can wrap many lines).
            egui::ScrollArea::vertical()
                .max_height(480.0)
                .show(ui, |ui| {
                    ui.set_width(440.0);
                    ui.add_enabled_ui(!running, |ui| {
                        ui.horizontal(|ui| {
                            ui.label("YouTube URL");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.audio_to_midi.url)
                                    .hint_text("https://www.youtube.com/watch?v=…")
                                    .desired_width(300.0),
                            );
                        });
                        ui.horizontal(|ui| {
                            ui.label("Audio file");
                            let name = self.audio_to_midi.file_path.as_ref().map_or_else(
                                || "No file chosen".to_owned(),
                                |path| {
                                    path.file_name().map_or_else(
                                        || path.display().to_string(),
                                        |n| n.to_string_lossy().into_owned(),
                                    )
                                },
                            );
                            ui.label(
                                egui::RichText::new(name).color(crate::theme::palette::TEXT_MUTED),
                            );
                            if ui.button("Browse…").clicked() {
                                browse_clicked = true;
                            }
                        });
                        if !self.audio_to_midi.url.trim().is_empty()
                            && self.audio_to_midi.file_path.is_some()
                        {
                            ui.label(
                                egui::RichText::new(
                                    "A YouTube URL is set, so the chosen file is ignored.",
                                )
                                .size(11.0)
                                .color(crate::theme::palette::TEXT_FAINT),
                            );
                        }
                        ui.add_space(6.0);

                        egui::ComboBox::from_label("Backend")
                            .selected_text(if self.audio_to_midi.backend_api {
                                "Remote API"
                            } else {
                                "Local ONNX (on-device)"
                            })
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut self.audio_to_midi.backend_api,
                                    false,
                                    "Local ONNX (on-device)",
                                )
                                .on_hover_text(
                                    "HTDemucs + Basic Pitch on this machine (downloads models \
                                     on first use); falls back to built-in DSP without the \
                                     ONNX build",
                                );
                                ui.selectable_value(
                                    &mut self.audio_to_midi.backend_api,
                                    true,
                                    "Remote API",
                                )
                                .on_hover_text("External stem-separation HTTP service (stubbed)");
                            });
                        if !cfg!(feature = "onnx") {
                            ui.label(
                                egui::RichText::new(
                                    "This build has no ONNX runtime: built-in DSP \
                                     separation/transcription will be used.",
                                )
                                .size(11.0)
                                .color(crate::theme::palette::TEXT_FAINT),
                            );
                        }
                        if self.audio_to_midi.backend_api {
                            ui.horizontal(|ui| {
                                ui.label("API endpoint");
                                ui.add(
                                    egui::TextEdit::singleline(
                                        &mut self.audio_to_midi.api_endpoint,
                                    )
                                    .hint_text("https://…/separate")
                                    .desired_width(280.0),
                                );
                            });
                        }
                        ui.add_space(4.0);

                        ui.label(egui::RichText::new("Stems to extract").strong());
                        ui.horizontal(|ui| {
                            ui.checkbox(&mut self.audio_to_midi.stem_drums, "Drums");
                            ui.checkbox(&mut self.audio_to_midi.stem_bass, "Bass");
                            ui.checkbox(&mut self.audio_to_midi.stem_other, "Other");
                            ui.checkbox(&mut self.audio_to_midi.stem_vocals, "Vocals");
                        });
                        ui.add_space(4.0);

                        ui.label(egui::RichText::new("Transcription").strong());
                        ui.add(
                            egui::Slider::new(&mut self.audio_to_midi.onset_threshold, 0.05..=0.95)
                                .text("Onset threshold"),
                        );
                        ui.add(
                            egui::Slider::new(&mut self.audio_to_midi.frame_threshold, 0.05..=0.9)
                                .text("Frame threshold"),
                        )
                        .on_hover_text(
                            "Sustain gate for melodic stems; drum transients use the \
                             onset threshold",
                        );
                        let min_ms = self.audio_to_midi.min_note_secs * 1000.0;
                        ui.add(
                            egui::Slider::new(&mut self.audio_to_midi.min_note_secs, 0.02..=0.5)
                                .text(format!("Min note length ({min_ms:.0} ms)")),
                        )
                        .on_hover_text(
                            "Shorter melodic notes are dropped; for drums this is the \
                             minimum spacing between hits on one piece",
                        );
                        ui.horizontal(|ui| {
                            ui.checkbox(&mut self.audio_to_midi.quantize, "Quantize to 1/16");
                            ui.checkbox(&mut self.audio_to_midi.adopt_bpm, "Adopt detected BPM");
                        });
                    });

                    if running {
                        ui.add_space(8.0);
                        let percent = self.audio_to_midi.progress_fraction * 100.0;
                        ui.add(
                            egui::ProgressBar::new(self.audio_to_midi.progress_fraction)
                                .desired_width(440.0)
                                .text(format!("{} — {percent:.0}%", self.audio_to_midi.stage)),
                        );
                    }
                    if let Some(error) = &self.audio_to_midi.error {
                        ui.add_space(6.0);
                        ui.colored_label(ui.visuals().error_fg_color, error);
                    }
                });
            ui.add_space(12.0);
            crate::theme::footer(ui, |ui| {
                use crate::theme::{Button, Kind};
                let has_stems = !self.audio_to_midi.enabled_stems().is_empty();
                let can_start = !running && self.audio_to_midi.has_source() && has_stems;
                let import = ui.add_enabled(can_start, Button::primary("Import").min_width(84.0));
                let import = if !self.audio_to_midi.has_source() {
                    import.on_disabled_hover_text("Choose an audio file or paste a YouTube URL")
                } else if !has_stems {
                    import.on_disabled_hover_text("Choose at least one stem to extract")
                } else {
                    import
                };
                if import.clicked() {
                    start_clicked = true;
                }
                if running {
                    if cancelling {
                        ui.add_enabled(false, Button::danger("Cancelling…"));
                    } else if ui.add(Button::danger("Cancel")).clicked() {
                        cancel_clicked = true;
                    }
                }
                if ui.add(Button::new("Close").kind(Kind::Ghost)).clicked() {
                    close_clicked = true;
                }
            });
        });
        if start_clicked {
            self.start_audio_to_midi_import(ui_time);
        }
        if cancel_clicked {
            self.audio_to_midi.cancel();
            self.audio_to_midi.stage = "Cancelling…".to_owned();
        }
        if browse_clicked {
            self.files.picker = Some(FilePicker::AudioToMidiAudio);
        }
        // While running, only the explicit Close button dismisses the panel:
        // backdrop/Escape would hide the only visible progress indicator.
        if close_clicked || (modal.should_close() && !self.audio_to_midi.is_running()) {
            // Closing the panel does not cancel a running import: its result
            // still lands (with a status message) when the worker finishes.
            self.audio_to_midi.open = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(not(feature = "onnx"))]
    use std::f32::consts::TAU;

    #[cfg(not(feature = "onnx"))]
    fn write_tone_wav(path: &std::path::Path) {
        let mut interleaved = Vec::with_capacity(44_100 * 2);
        for i in 0..44_100 {
            let t = i as f32 / 44_100.0;
            let mut sample = if t < 0.45 {
                0.5 * (TAU * 440.0 * t).sin()
            } else {
                0.5 * (TAU * 523.25 * t).sin()
            };
            let kick_t = t - 0.25;
            if kick_t >= 0.0 {
                sample += 0.8 * (TAU * 55.0 * t).sin() * (-kick_t * 25.0).exp();
            }
            interleaved.push(sample);
            interleaved.push(sample);
        }
        daw_engine::write_recording_wav(path, 44_100, &interleaved).unwrap();
    }

    // The panel's local backend is the real pipeline; under `--features onnx`
    // that would download ~316 MB of models during `cargo test`. The engine
    // layer covers the ONNX path with its own ignored smoke tests.
    #[cfg(not(feature = "onnx"))]
    #[test]
    fn panel_import_lands_tracks_and_one_undo_step() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("beat.wav");
        write_tone_wav(&path);

        let mut app = DawApp::new();
        let track_count_before = app.project.tracks.len();
        app.audio_to_midi.set_file_path(path);
        app.audio_to_midi.stem_bass = false;
        app.audio_to_midi.stem_vocals = false;
        app.start_audio_to_midi_import(0.0);
        assert!(app.audio_to_midi.is_running(), "worker started");

        for _ in 0..600 {
            app.poll_audio_to_midi(0.1);
            if !app.audio_to_midi.is_running() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert!(!app.audio_to_midi.is_running(), "worker finished");
        assert!(
            app.audio_to_midi.error.is_none(),
            "no panel error: {:?}",
            app.audio_to_midi.error
        );
        // Drums + Other (Melody) tracks were added with notes at bar 1.
        assert_eq!(app.project.tracks.len(), track_count_before + 2);
        let new_tracks: Vec<_> = app.project.tracks.iter().skip(track_count_before).collect();
        let total_notes: usize = new_tracks
            .iter()
            .flat_map(|track| track.clips.iter())
            .map(|clip| clip.notes.len())
            .sum();
        assert!(total_notes > 0, "transcribed notes landed: {new_tracks:?}");
        assert!(
            new_tracks.iter().all(|track| {
                track.clips.len() == 1 && track.clips.iter().all(|clip| clip.start_tick == 0)
            }),
            "exactly one clip per stem at bar 1: {new_tracks:?}"
        );
        // The drum stem carries the built-in GM drum instrument.
        let drums = new_tracks
            .iter()
            .find(|track| track.name == "Drums")
            .expect("drums track");
        assert_eq!(
            drums
                .clap_instrument
                .as_ref()
                .map(|cfg| cfg.plugin_id.as_str()),
            Some(daw_plugins::DRUMS_ID)
        );
        assert!(app.history.can_undo(), "import is one undo step");

        // Undo removes the imported tracks again; redo restores them.
        app.perform_undo(0.2);
        assert_eq!(app.project.tracks.len(), track_count_before);
        app.perform_redo(0.3);
        assert_eq!(app.project.tracks.len(), track_count_before + 2);
    }

    // Section B: undoing a conversion import must remove the generated
    // tracks/clips exactly (pre-import project restored, no orphan ids in
    // selection, timeline selection, or the engine track registry).
    #[cfg(not(feature = "onnx"))]
    #[test]
    fn panel_import_undo_leaves_no_orphans() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("beat.wav");
        write_tone_wav(&path);

        let mut app = DawApp::new();
        let before = app.project.clone();
        app.audio_to_midi.set_file_path(path);
        app.audio_to_midi.stem_bass = false;
        app.audio_to_midi.stem_vocals = false;
        app.start_audio_to_midi_import(0.0);
        for _ in 0..600 {
            app.poll_audio_to_midi(0.1);
            if !app.audio_to_midi.is_running() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert!(!app.audio_to_midi.is_running(), "worker finished");
        assert!(
            app.audio_to_midi.error.is_none(),
            "{:?}",
            app.audio_to_midi.error
        );
        let generated_ids: Vec<u64> = app
            .project
            .tracks
            .iter()
            .filter(|track| !before.tracks.iter().any(|old| old.id == track.id))
            .map(|track| track.id)
            .collect();
        assert!(!generated_ids.is_empty(), "import generated tracks");
        assert!(
            generated_ids
                .iter()
                .all(|id| app.selected_track_id == Some(*id) || app.project.track(*id).is_some()),
        );

        app.perform_undo(0.2);
        // update() runs this every frame; call it here for the same effect.
        app.sync_selection_bounds();

        assert!(
            !crate::projects_differ_ignoring_runtime(&app.project, &before),
            "undo restores the exact pre-import project"
        );
        for id in &generated_ids {
            assert!(
                app.project.track(*id).is_none(),
                "generated track {id} still in project after undo"
            );
            assert!(
                !app.engine_track_ids.contains(id),
                "generated track {id} still in engine_track_ids after undo"
            );
        }
        if let Some(tid) = app.selected_track_id {
            assert!(
                app.project.track(tid).is_some(),
                "selected_track_id {tid} dangles after undo"
            );
        }
        if let Some(clip) = app.selected_clip {
            let tid = app.selected_track_id.expect("clip implies a track");
            assert!(
                clip.bounds(&app.project, tid).is_some(),
                "selected_clip dangles after undo"
            );
        }
        for &(tid, clip) in &app.timeline.selection {
            assert!(
                clip.bounds(&app.project, tid).is_some(),
                "timeline selection ({tid}, {clip:?}) dangles after undo"
            );
        }
    }

    fn empty_result() -> daw_engine::ImportResult {
        daw_engine::ImportResult {
            title: "test".to_owned(),
            bpm: None,
            duration_secs: 0.0,
            stems: Vec::new(),
            separator_label: "stub".to_owned(),
            transcriber_label: "stub".to_owned(),
        }
    }

    /// Installs a fake job whose channel delivers `event` on the next poll.
    fn fake_job(
        app: &mut DawApp,
        event: PipelineProgress,
        cancel_requested: bool,
        generation_offset: u64,
    ) {
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(event).unwrap();
        // Keep the sender alive for the test, or the receiver reports
        // Disconnected after the queued event and looks terminal.
        std::mem::forget(tx);
        app.audio_to_midi.job = Some(AudioToMidiJob {
            progress: rx,
            cancel: Arc::new(AtomicBool::new(false)),
            cancel_requested,
            project_generation: app.project_generation.wrapping_add(generation_offset),
            quantize: false,
            adopt_bpm: false,
        });
    }

    #[test]
    fn stale_generation_discards_a_finished_import() {
        let mut app = DawApp::new();
        let before = app.project.tracks.len();
        fake_job(
            &mut app,
            PipelineProgress::Ready(Box::new(empty_result())),
            false,
            1, // simulate a project switch after the import started
        );
        app.poll_audio_to_midi(0.0);
        assert!(!app.audio_to_midi.is_running());
        assert_eq!(app.project.tracks.len(), before, "no tracks attached");
        let error = app.audio_to_midi.error.clone().expect("error shown");
        assert!(error.contains("project changed"), "{error}");
    }

    #[test]
    fn cancel_discards_a_ready_result_without_an_error() {
        let mut app = DawApp::new();
        let before = app.project.tracks.len();
        fake_job(
            &mut app,
            PipelineProgress::Ready(Box::new(empty_result())),
            true,
            0,
        );
        app.poll_audio_to_midi(0.0);
        assert!(!app.audio_to_midi.is_running());
        assert_eq!(
            app.project.tracks.len(),
            before,
            "cancelled import not applied"
        );
        assert!(app.audio_to_midi.error.is_none(), "cancel is not an error");
    }

    #[test]
    fn cancellable_progress_events_are_ignored_after_cancel() {
        let mut app = DawApp::new();
        fake_job(&mut app, PipelineProgress::SeparatingStems(0.5), true, 0);
        app.poll_audio_to_midi(0.0);
        assert!(app.audio_to_midi.is_running(), "progress is not terminal");
        assert!(
            app.audio_to_midi.stage.is_empty(),
            "stage must not overwrite Cancelling…: {:?}",
            app.audio_to_midi.stage
        );
    }

    #[test]
    fn track_limit_is_rejected_before_the_pipeline_runs() {
        let mut app = DawApp::new();
        while app.project.add_track("filler").is_some() {}
        app.audio_to_midi.set_file_path(PathBuf::from("beat.wav"));
        app.start_audio_to_midi_import(0.0);
        assert!(!app.audio_to_midi.is_running(), "no worker started");
        let error = app.audio_to_midi.error.clone().expect("preflight error");
        assert!(error.contains("Not enough track slots"), "{error}");
    }

    #[test]
    fn invalid_youtube_url_fails_fast_and_deterministically() {
        let mut app = DawApp::new();
        app.audio_to_midi.open = true;
        app.audio_to_midi.url = "ftp://example.com/x".to_owned();
        app.start_audio_to_midi_import(0.0);
        for _ in 0..100 {
            app.poll_audio_to_midi(0.1);
            if !app.audio_to_midi.is_running() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(!app.audio_to_midi.is_running());
        let error = app.audio_to_midi.error.clone().expect("panel error");
        assert!(error.contains("not a URL"), "{error}");
    }

    #[test]
    fn youtube_without_yt_dlp_surfaces_an_actionable_error() {
        if daw_engine::audio_to_midi::ingest::find_executable("yt-dlp").is_some() {
            // With yt-dlp installed this would attempt a real download;
            // the missing-tool path is covered where the tool is absent.
            return;
        }
        let mut app = DawApp::new();
        app.audio_to_midi.open = true;
        app.audio_to_midi.url = "https://www.youtube.com/watch?v=dQw4w9WgXcQ".to_owned();
        app.start_audio_to_midi_import(0.0);
        for _ in 0..200 {
            app.poll_audio_to_midi(0.1);
            if !app.audio_to_midi.is_running() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert!(!app.audio_to_midi.is_running());
        let error = app
            .audio_to_midi
            .error
            .clone()
            .expect("panel shows the failure");
        assert!(error.contains("yt-dlp"), "{error}");
        assert!(error.contains("install"), "{error}");
    }
}
