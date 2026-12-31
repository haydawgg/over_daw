//! Transient A/B monitoring. No project edits, undo entries or export inputs.
use std::{path::PathBuf, sync::Arc};

use daw_core::{Command, DecodedAudio};
use eframe::egui;

use crate::{DawApp, media::MediaUse, project_files::FilePicker};

#[derive(Default)]
pub(super) struct ReferenceState {
    source: Option<(PathBuf, Arc<DecodedAudio>)>,
    loading: bool,
    generation: u64,
    listen: bool,
    trim_db: f32,
}

impl DawApp {
    pub(super) fn reference_ready(&self) -> bool {
        self.reference.source.is_some()
    }

    pub(super) fn choose_reference(&mut self) {
        self.files.picker = Some(FilePicker::ReferenceAudio(self.reference.generation));
    }

    pub(super) fn toggle_reference(&mut self) {
        if self.reference_ready() {
            self.reference.listen = !self.reference.listen;
            self.sync_reference();
        }
    }

    pub(super) fn capture_reference(&mut self) {
        let audio = Arc::new(daw_core::DecodedAudio::from_channels(
            48000,
            vec![0.; 48000],
            vec![0.; 48000],
            vec![],
        ));
        self.reference.source = Some(("Reference mix.wav".into(), audio));
        self.sync_reference();
    }

    pub(super) fn sync_reference(&mut self) {
        self.send_command(Command::SetReference {
            audio: self
                .reference
                .source
                .as_ref()
                .map(|(_, audio)| audio.clone()),
            listen: self.reference.listen,
            gain: 10.0_f32.powf(self.reference.trim_db / 20.0),
        });
    }

    pub(super) fn clear_reference(&mut self) {
        let loaded = self.reference.source.is_some();
        self.reference = ReferenceState {
            generation: self.reference.generation.wrapping_add(1),
            ..Default::default()
        };
        if loaded {
            self.sync_reference();
        }
    }

    pub(super) fn load_reference(&mut self, path: PathBuf, generation: u64, time: f64) {
        if generation != self.reference.generation {
            return;
        }
        self.reference.generation = generation.wrapping_add(1);
        let id = self.reference.generation;
        self.reference.loading = true;
        if let Some(audio) = self.audio_cache.get_cached(&path).cloned() {
            self.finish_reference(path, id, Ok(audio), time);
        } else if !self.media_loader.request(path, MediaUse::Reference(id)) {
            self.reference.loading = false;
            self.set_status("Reference decoder unavailable".to_owned(), true, time);
        }
    }

    pub(super) fn finish_reference(
        &mut self,
        path: PathBuf,
        id: u64,
        result: Result<Arc<DecodedAudio>, String>,
        time: f64,
    ) {
        if id != self.reference.generation || !self.reference.loading {
            return;
        }
        self.reference.loading = false;
        match result {
            Ok(audio) if audio.frame_count() > 0 => {
                self.audio_cache.insert(path.clone(), audio.clone());
                self.reference.source = Some((path, audio));
                self.reference.listen = false;
                self.reference.trim_db = 0.0;
                self.sync_reference();
            }
            failure => {
                let reason = failure.err().unwrap_or_else(|| "empty audio".to_owned());
                self.set_status(
                    format!("Could not load reference {}: {reason}", path.display()),
                    true,
                    time,
                );
            }
        }
    }

    pub(super) fn reference_controls(&mut self, ui: &mut egui::Ui) {
        let ready = self.reference.source.is_some();
        let mut changed = false;
        ui.menu_button(
            if self.reference.loading {
                "Reference (loading…)"
            } else {
                "Reference A/B"
            },
            |ui| {
                ui.set_min_width(240.0);
                ui.label("A · Project mix     B · Reference");
                ui.weak("Monitor only · Exports always use A");
                ui.weak("Playback follows the song from time zero.");
                ui.separator();
                if let Some((path, _)) = &self.reference.source {
                    ui.label(path.file_name().unwrap_or_default().to_string_lossy())
                        .on_hover_text(path.display().to_string());
                }
                if ui.button("Choose audio file…").clicked() {
                    self.choose_reference();
                    ui.close();
                }
                if ready {
                    changed |= ui
                        .add(
                            crate::theme::ValueSlider::new(
                                &mut self.reference.trim_db,
                                -36.0..=12.0,
                            )
                            .step_by(0.1)
                            .suffix(" dB")
                            .text("B trim"),
                        )
                        .changed();
                }
                if (ready || self.reference.loading) && ui.button("Clear reference").clicked() {
                    self.clear_reference();
                    ui.close();
                }
            },
        );
        if self.reference_ready() {
            for (b, label) in [(false, "A"), (true, "B")] {
                if ui
                    .selectable_label(self.reference.listen == b, label)
                    .on_hover_text(if b {
                        "Monitor reference"
                    } else {
                        "Monitor project mix"
                    })
                    .clicked()
                {
                    self.reference.listen = b;
                    changed = true;
                }
            }
        }
        if changed {
            self.sync_reference();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reference_monitor_only_accepts_the_latest_decode() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first.wav");
        let second = dir.path().join("second.wav");
        for file in [&first, &second] {
            daw_engine::write_recording_wav(file, 8_000, &[0.1; 128]).unwrap();
        }
        let mut app = DawApp::new();
        let before = app.project.clone();
        app.load_reference(first.clone(), app.reference.generation, 0.0);
        app.clear_reference();
        app.load_reference(second.clone(), app.reference.generation, 0.0);
        for _ in 0..300 {
            app.poll_media(0.0);
            if !app.reference.loading {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(app.reference.source.as_ref().unwrap().0, second);
        assert!(app.audio_cache.get_cached(&first).is_none());
        assert!(app.audio_cache.get_cached(&second).is_some());
        assert_eq!(before, app.project);
    }

    #[test]
    fn reference_monitor_survives_failed_audio_start_during_replacement() {
        let mut app = DawApp::new();
        let source = PathBuf::from("reference.wav");
        let audio = Arc::new(DecodedAudio::from_channels(
            48_000,
            vec![0.1; 16],
            vec![0.2; 16],
            vec![],
        ));
        app.audio_cache.insert(source.clone(), audio.clone());
        app.load_reference(source.clone(), app.reference.generation, 0.0);
        app.toggle_reference();
        app.reference.trim_db = -6.0;

        // A decode worker has not yet delivered the replacement. Complete it
        // explicitly after the restart attempt so the test does not race it.
        app.reference.generation = app.reference.generation.wrapping_add(1);
        app.reference.loading = true;
        let pending = app.reference.generation;
        let before = app.project.clone();
        let mut request = app.audio.requested_output.clone();
        request.backend = None;
        request.device = Some("\0OverDAW missing output".to_owned());
        let error = app.start_audio_device(request).unwrap_err();
        assert!(error.contains("isn't connected"), "{error}");
        assert!(
            app.audio.error_detail.is_some(),
            "the driver's words are kept"
        );

        let (path, retained) = app.reference.source.as_ref().unwrap();
        assert_eq!(path, &source);
        assert!(Arc::ptr_eq(retained, &audio));
        assert!(app.reference.listen);
        assert_eq!(app.reference.trim_db, -6.0);
        assert_eq!(app.reference.generation, pending);
        assert!(app.reference.loading);

        let replacement = PathBuf::from("replacement.wav");
        app.finish_reference(replacement.clone(), pending, Ok(audio), 0.0);
        assert_eq!(app.reference.source.as_ref().unwrap().0, replacement);
        assert!(!app.reference.loading);
        assert_eq!(app.project, before);
    }

    #[test]
    fn reference_monitor_reuses_cache_and_rejects_stale_sources() {
        let mut app = DawApp::new();
        let before = app.project.clone();
        let audio = Arc::new(DecodedAudio::from_channels(
            48000,
            vec![0.1; 16],
            vec![0.2; 16],
            vec![],
        ));
        let path = PathBuf::from("reference.wav");
        app.audio_cache.insert(path.clone(), audio.clone());
        app.load_reference(path.clone(), app.reference.generation, 0.0);
        assert!(Arc::ptr_eq(
            &app.reference.source.as_ref().unwrap().1,
            &audio
        ));
        assert!(!app.reference.listen);
        app.reference.listen = true;
        app.reference.trim_db = -6.0;
        app.sync_reference();
        assert_eq!(before, app.project);
        let old = app.reference.generation;
        app.edits.mark_clean();
        app.request_project_action(crate::project_files::ProjectAction::New, 0.0);
        app.load_reference(path.clone(), old, 0.0);
        app.finish_reference(path, old, Ok(audio), 0.0);
        assert!(app.reference.source.is_none());
        assert!(!app.reference.listen);
        assert_eq!(app.reference.trim_db, 0.0);
    }
}
