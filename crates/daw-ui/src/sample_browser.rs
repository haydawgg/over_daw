//! Docked sample browser: browse configured folders, audition files through
//! the engine preview path, insert at the playhead, or drag onto the timeline.

use std::path::{Path, PathBuf};

use daw_core::Command;
use eframe::egui;

use crate::project_files::FilePicker;
use crate::{DawApp, theme};

const AUDIO_EXTENSIONS: &[&str] = &["wav", "flac", "mp3", "ogg"];
const MAX_WALK_DEPTH: usize = 6;

#[derive(Debug, Default)]
pub(crate) struct SampleBrowser {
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
}

impl SampleBrowser {
    pub(crate) fn from_settings(folders: Vec<PathBuf>, open: bool) -> Self {
        let mut browser = Self {
            open,
            folders,
            ..Self::default()
        };
        if open {
            browser.refresh();
        }
        browser
    }

    /// Rescans every configured folder for audio files.
    pub(crate) fn refresh(&mut self) {
        let mut files = Vec::new();
        for folder in &self.folders {
            collect_audio_files(folder, 0, &mut files);
        }
        files.sort();
        files.dedup();
        self.files = files;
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
            return;
        }
        let mut open = true;
        egui::Panel::left("sample_browser")
            .resizable(true)
            .default_size(260.0)
            .min_size(180.0)
            .max_size(440.0)
            .show_collapsible(ui, &mut open, |ui| {
                ui.label(theme::heading("Samples"));
                ui.label(
                    egui::RichText::new("Click to audition · double-click inserts at the playhead · drag onto a track")
                        .small()
                        .color(theme::palette::TEXT_MUTED),
                );
                ui.add_space(4.0);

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
                ui.add(
                    egui::TextEdit::singleline(&mut self.samples.filter)
                        .hint_text("Filter files")
                        .desired_width(f32::INFINITY),
                );

                let files = self.samples.filtered();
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
                            let resp = ui
                                .add(
                                    egui::Button::new(label)
                                        .selected(is_selected)
                                        .sense(egui::Sense::click_and_drag()),
                                )
                                .on_hover_text(path.display().to_string());
                            if resp.drag_started() || resp.dragged() {
                                self.samples.selected = Some(path.clone());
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
            });
        if !open {
            self.set_sample_browser_open(false);
        }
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

        let mut browser = SampleBrowser::from_settings(vec![root.clone()], true);
        assert_eq!(browser.files.len(), 2, "found files: {:?}", browser.files);
        assert!(browser.files.iter().any(|p| p.ends_with("kick.wav")));
        assert!(browser.files.iter().any(|p| p.ends_with("snare.mp3")));

        browser.filter = "待".to_owned(); // non-matching filter hides everything
        assert!(browser.filtered().is_empty());
        browser.filter = "KICK".to_owned(); // case-insensitive name match
        assert_eq!(browser.filtered().len(), 1);

        let _ = std::fs::remove_dir_all(&root);
    }
}
