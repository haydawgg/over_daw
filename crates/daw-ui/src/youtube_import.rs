//! File ▸ Import YouTube Audio…: downloads a video's audio as an MP3 (via
//! `yt-dlp` + `ffmpeg`) into the project's recordings folder, then places it
//! on a new track at the playhead, the same way dropping an audio file on
//! the empty area below the tracks does.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use daw_transcribe::youtube_audio::{self, Stage};
use eframe::egui;

use crate::DawApp;

const STAGES: [Stage; 3] = [Stage::Checking, Stage::Downloading, Stage::Saving];

struct Job {
    cancel: Arc<AtomicBool>,
    /// Index into [`STAGES`], written by the worker.
    stage: Arc<AtomicU8>,
    result: Receiver<Result<PathBuf, String>>,
    /// Where the clip lands: the playhead when the download started.
    tick: u64,
    /// Project generation at start; a replaced project never receives the clip.
    generation: u64,
}

#[derive(Default)]
pub(crate) struct YouTubeImport {
    pub(crate) open: bool,
    url: String,
    error: Option<String>,
    job: Option<Job>,
    focus_url: bool,
}

impl YouTubeImport {
    pub(crate) fn show(&mut self) {
        if !self.open {
            self.open = true;
            self.focus_url = true;
        }
    }

    pub(crate) fn is_running(&self) -> bool {
        self.job.is_some()
    }

    /// Stops the worker (killing any yt-dlp/ffmpeg child); its temp dir is
    /// cleaned up as the worker unwinds.
    pub(crate) fn cancel(&mut self) {
        if let Some(job) = self.job.take() {
            job.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Cancels any download and closes the dialog (app shutdown).
    pub(crate) fn abandon(&mut self) {
        self.cancel();
        self.open = false;
    }

    fn stage_label(&self) -> &'static str {
        self.job.as_ref().map_or("", |job| {
            STAGES
                .get(usize::from(job.stage.load(Ordering::Relaxed)))
                .map_or("", |stage| stage.label())
        })
    }
}

impl DawApp {
    fn start_youtube_import(&mut self, ui_time: f64) {
        if self.youtube_import.is_running() {
            return;
        }
        if self.project.tracks.len() >= daw_core::MAX_TRACKS {
            let message = format!(
                "No free track slot for the download (the project limit is {} tracks)",
                daw_core::MAX_TRACKS
            );
            self.youtube_import.error = Some(message.clone());
            self.set_status(message, true, ui_time);
            return;
        }
        let url = self.youtube_import.url.trim().to_owned();
        let dest = crate::recording::recordings_dir(self.doc.path.as_deref()).join("YouTube");
        let cancel = Arc::new(AtomicBool::new(false));
        let stage = Arc::new(AtomicU8::new(0));
        let (send, result) = mpsc::channel();
        let worker_cancel = Arc::clone(&cancel);
        let worker_stage = Arc::clone(&stage);
        let spawned = std::thread::Builder::new()
            .name("youtube-mp3".to_owned())
            .spawn(move || {
                let outcome =
                    youtube_audio::download_youtube_mp3(&url, &dest, &worker_cancel, &|current| {
                        let index = STAGES.iter().position(|s| *s == current).unwrap_or(0);
                        worker_stage.store(index as u8, Ordering::Relaxed);
                    })
                    .map_err(|err| err.to_string());
                // The dialog may have been cancelled; nobody is listening then.
                let _ = send.send(outcome);
            });
        if let Err(err) = spawned {
            let message = format!("Could not start the download: {err}");
            self.youtube_import.error = Some(message.clone());
            self.set_status(message, true, ui_time);
            return;
        }
        let tick = self
            .project
            .signature_map()
            .floor(self.transport.playhead_tick, self.timeline.snap);
        self.youtube_import.error = None;
        self.youtube_import.job = Some(Job {
            cancel,
            stage,
            result,
            tick,
            generation: self.doc.generation,
        });
    }

    pub(crate) fn poll_youtube_import(&mut self, ui_time: f64) {
        let Some(job) = &self.youtube_import.job else {
            return;
        };
        let outcome = match job.result.try_recv() {
            Ok(outcome) => outcome,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                Err("the download worker stopped unexpectedly".to_owned())
            }
        };
        let Some(job) = self.youtube_import.job.take() else {
            return;
        };
        match outcome {
            Ok(path) if job.generation == self.doc.generation => {
                let name = path
                    .file_stem()
                    .map_or_else(String::new, |stem| stem.to_string_lossy().into_owned());
                self.youtube_import.open = false;
                self.youtube_import.url.clear();
                self.youtube_import.error = None;
                self.set_status(format!("Downloaded {name}; importing…"), false, ui_time);
                // Decodes off-thread; poll_media adds the track and clip as
                // one undo step and reports "Imported …".
                self.import_audio_new_track(path, job.tick);
            }
            Ok(path) => {
                self.youtube_import.open = false;
                self.set_status(
                    format!(
                        "Downloaded {} (a different project is open now, so it was not \
                         imported)",
                        path.display()
                    ),
                    false,
                    ui_time,
                );
            }
            Err(error) => {
                let message = format!("YouTube import failed: {error}");
                self.youtube_import.error = Some(message.clone());
                self.set_status(message, true, ui_time);
            }
        }
    }

    pub(crate) fn draw_youtube_import(&mut self, ctx: &egui::Context, ui_time: f64) {
        if !self.youtube_import.open {
            return;
        }
        let running = self.youtube_import.is_running();
        let stage = self.youtube_import.stage_label();
        let mut start = false;
        let mut cancel = false;
        let mut close = false;

        let modal = egui::Modal::new(egui::Id::unique("youtube_audio_import")).show(ctx, |ui| {
            ui.set_width(460.0);
            ui.label(crate::theme::heading("Import YouTube Audio").size(15.0));
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(
                    "Downloads the video's audio as an MP3 into the project's \
                     recordings folder and places it on a new track at the playhead.",
                )
                .size(12.0)
                .color(crate::theme::palette::text_muted()),
            );
            ui.add_space(8.0);
            ui.add_enabled_ui(!running, |ui| {
                ui.horizontal(|ui| {
                    ui.label("YouTube URL");
                    let field = ui.add(
                        egui::TextEdit::singleline(&mut self.youtube_import.url)
                            .hint_text("https://www.youtube.com/watch?v=…")
                            .desired_width(340.0),
                    );
                    if std::mem::take(&mut self.youtube_import.focus_url) {
                        field.request_focus();
                    }
                    if field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        start = true;
                    }
                });
            });
            if running {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(stage);
                });
            }
            if let Some(error) = &self.youtube_import.error {
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new(error)
                        .size(12.0)
                        .color(ui.visuals().error_fg_color),
                );
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if running {
                    cancel = ui.button("Cancel").clicked();
                } else {
                    let ready = !self.youtube_import.url.trim().is_empty();
                    start |= ui
                        .add_enabled(ready, egui::Button::new("Download & Import"))
                        .clicked();
                    close = ui.button("Close").clicked();
                }
            });
        });

        if start && !running && !self.youtube_import.url.trim().is_empty() {
            self.start_youtube_import(ui_time);
        }
        if cancel {
            self.youtube_import.cancel();
            self.set_status("YouTube import cancelled", false, ui_time);
        }
        // A stray backdrop click or Escape must not throw away a download in
        // progress; only the Cancel button stops it.
        if close
            || (!running
                && self
                    .focus
                    .modal_should_close(&modal, crate::modal_focus::Modal::YouTubeImport))
        {
            self.youtube_import.open = false;
            self.youtube_import.error = None;
        }
        if running {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daw_core::Project;

    fn app() -> DawApp {
        let mut app = DawApp::new();
        app.project = Project::demo_4bar();
        app
    }

    /// Stands in for a finished worker: the outcome is already queued.
    fn finished_job(app: &mut DawApp, outcome: Result<PathBuf, String>, tick: u64) {
        let (send, result) = mpsc::channel();
        send.send(outcome).unwrap();
        app.youtube_import.open = true;
        app.youtube_import.job = Some(Job {
            cancel: Arc::new(AtomicBool::new(false)),
            stage: Arc::new(AtomicU8::new(1)),
            result,
            tick,
            generation: app.doc.generation,
        });
    }

    fn write_wav(path: &std::path::Path) {
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 48_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(path, spec).unwrap();
        for _ in 0..48_000 * 2 {
            writer.write_sample(0_i16).unwrap();
        }
        writer.finalize().unwrap();
    }

    #[test]
    fn finished_download_lands_on_a_new_track_at_the_start_tick() {
        let dir = tempfile::tempdir().unwrap();
        let beat = dir.path().join("Night Beat.wav");
        write_wav(&beat);
        let mut app = app();
        let tracks_before = app.project.tracks.len();
        finished_job(&mut app, Ok(beat.clone()), 1920);

        app.poll_youtube_import(0.0);
        assert!(!app.youtube_import.open, "dialog closes on success");
        assert!(!app.youtube_import.is_running());
        for _ in 0..300 {
            app.poll_media(0.0);
            if app.project.tracks.len() > tracks_before {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(app.project.tracks.len(), tracks_before + 1);
        let track = app.project.tracks.last().unwrap();
        let clip = track.media_clips().next().expect("imported clip");
        assert_eq!(clip.name, "Night Beat");
        assert_eq!(clip.start_tick, 1920);
        assert_eq!(std::path::Path::new(&clip.file_path), beat);
    }

    #[test]
    fn download_for_a_replaced_project_is_not_imported() {
        let mut app = app();
        let tracks_before = app.project.tracks.len();
        finished_job(&mut app, Ok(PathBuf::from("/nowhere/beat.mp3")), 0);
        app.doc.generation += 1;

        app.poll_youtube_import(0.0);
        assert!(!app.youtube_import.is_running());
        assert!(!app.media_loader.is_loading(), "no decode was requested");
        assert_eq!(app.project.tracks.len(), tracks_before);
    }

    #[test]
    fn failed_download_keeps_the_dialog_open_with_the_error() {
        let mut app = app();
        finished_job(&mut app, Err("yt-dlp not found: install it".to_owned()), 0);

        app.poll_youtube_import(0.0);
        assert!(app.youtube_import.open);
        assert!(!app.youtube_import.is_running());
        let error = app.youtube_import.error.as_deref().unwrap();
        assert!(error.contains("yt-dlp not found"), "{error}");
    }

    #[test]
    fn cancel_signals_the_worker_and_drops_the_job() {
        let mut app = app();
        let (_send, result) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        app.youtube_import.job = Some(Job {
            cancel: Arc::clone(&cancel),
            stage: Arc::new(AtomicU8::new(0)),
            result,
            tick: 0,
            generation: 0,
        });
        assert_eq!(app.youtube_import.stage_label(), Stage::Checking.label());
        app.youtube_import.cancel();
        assert!(cancel.load(Ordering::Relaxed));
        assert!(!app.youtube_import.is_running());
    }
}
