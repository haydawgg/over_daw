use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use daw_core::file_io::write_atomically;
use daw_core::{Project, export_project_to_midi_bytes, import_midi_file};
use daw_engine::export::RenderOmission;
use daw_engine::{
    AudioBufferCache, ExportConfig, ExportError, ExportFormat, ExportMetadata, ExportRange,
    ExportSummary, WavFormat,
};
use eframe::egui;

use crate::{DawApp, empty_project, first_selected_clip};

mod collect;
mod mix_version;
mod recovery;
mod relink_folder;
mod save;
mod save_journal;
#[cfg(test)]
mod soundfont_relink_tests;
#[cfg(test)]
mod tests;

const AUDIO_EXTENSIONS: &[&str] = &["wav", "flac", "mp3", "ogg"];

/// Use local instruments only. Return whether GM patches had to fall back;
/// the program events still belong to the clip and export either way.
fn assign_midi_instruments(
    project: &mut Project,
    tracks: &[u64],
    soundfont: Option<&Path>,
) -> bool {
    let mut fallback = false;
    for &id in tracks {
        let Some(track) = project.track(id) else {
            continue;
        };
        let drums = track.midi_output_channel == 9;
        let program = track
            .clips
            .iter()
            .flat_map(|clip| &clip.control_events)
            .find(|p| p.kind == daw_core::MidiControlKind::ProgramChange);
        if !drums && program.is_none() {
            continue;
        }
        let mut config = if let Some(path) = soundfont {
            // Do not anticipate a later patch change at the beginning of the song.
            let initial = program.filter(|p| p.tick == 0).map_or(0, |p| p.value as u8);
            daw_transcribe::gm_player_config(path, initial, drums, None)
        } else {
            fallback |= program.is_some();
            if !drums {
                continue;
            }
            daw_core::ClapPluginConfig {
                bundle_path: daw_core::BUILTIN_CLAP_BUNDLE.into(),
                plugin_id: "org.overdaw.drums".into(),
                plugin_name: "OverDAW Drums".into(),
                ..Default::default()
            }
        };
        config.uid = project.allocate_id();
        if let Some(track) = project.track_mut(id) {
            track.clap_instrument = Some(config);
        }
    }
    fallback
}

#[derive(Debug)]
pub(crate) enum FilePicker {
    OpenProject,
    /// Cancellation should return to the launch choices, not the editor.
    OpenFromStart,
    SetupFromStart,
    SaveProject {
        before_action: bool,
    },
    CollectProject(u64),
    ImportMidi,
    ExportMidi,
    Diagnostics(Vec<u8>),
    ImportAudio,
    ReferenceAudio(u64),
    /// Choose an audio file for the Audio-to-MIDI import panel.
    AudioToMidiAudio,
    ImportMedia,
    RelinkAudio(PathBuf),
    RelinkFolder {
        generation: u64,
        missing: Vec<PathBuf>,
    },
    ExportWav(ExportFormat),
    /// Choose the output folder for stem exports.
    ExportStemsFolder,
    /// Save a parked failed take to a chosen WAV destination.
    SaveTakeAs,
    /// Load an audio file into the sampler on `(track, role)`.
    LoadSampleAudio(u64, daw_engine::clap_host::ClapPluginRole),
    /// Load an audio file onto a drum-rack pad `(track, pad_index)`.
    LoadDrumPadSample(u64, usize),
    /// Pick a SoundFont file for a GM Player `(track, role)`.
    LoadGmSoundFont(u64, daw_engine::clap_host::ClapPluginRole),
    /// Add a folder to the docked sample browser.
    SampleBrowserFolder,
}

#[derive(Debug)]
pub(crate) enum ProjectAction {
    New,
    Demo,
    /// A start-screen starting point.
    Starter(crate::demo::Starter),
    Open(PathBuf),
    /// Reuse the saved project's sound and routing, not its song or save path.
    NewFromSetup(PathBuf),
    Close,
}

#[derive(Default)]
pub(crate) struct FileWorkflow {
    pub picker: Option<FilePicker>,
    pub pending_action: Option<ProjectAction>,
    pub closing: bool,
    pub export: ExportDialog,
    pub recovery: Option<daw_save::RecoveryStore>,
    /// A project named on the command line while the recovery prompt was up.
    pub open_after_recovery: Option<PathBuf>,
    pub show_missing_media: bool,
    pub(crate) media_scan: Option<MediaScan>,
    folder_relink: Option<relink_folder::FolderRelink>,
    /// Second confirmation before discarding parked recordings with the
    /// project's unsaved changes.
    confirm_discard_takes: bool,
    last_directory: Option<PathBuf>,
    action_error: Option<String>,
    active_picker: Option<ActivePicker>,
    /// Project save writing on a background thread.
    saving: Option<PendingSave>,
    /// Collect All copying on a background thread.
    collecting: Option<collect::Collecting>,
    /// A save that found somebody else's version of the song.
    save_conflict: Option<save::SaveConflict>,
    save_journal: Option<save_journal::SaveJournalChoice>,
    /// Write project saves on a background thread so serializing and
    /// fsyncing a large project never freezes the UI. Off by default so
    /// tests observe a save as soon as it is requested; the app turns it on.
    background_saves: bool,
}

impl FileWorkflow {
    pub(crate) fn new() -> Self {
        Self {
            background_saves: !cfg!(test),
            ..Self::default()
        }
    }
}

/// Check referenced files once per dialog or reference change, without
/// decoding every alternate take or performing disk I/O on a paint pass.
pub(crate) struct MediaScan {
    paths: Vec<PathBuf>,
    result: std::sync::mpsc::Receiver<Vec<PathBuf>>,
    missing: Option<Vec<PathBuf>>,
}

impl MediaScan {
    fn start(paths: Vec<PathBuf>) -> Self {
        let (sender, result) = std::sync::mpsc::channel();
        let files = paths.clone();
        let _ = std::thread::Builder::new()
            .name("overdaw-check-media".into())
            .spawn(move || {
                let missing = files
                    .into_iter()
                    .filter(|p| !p.is_file() || std::fs::File::open(p).is_err())
                    .collect();
                let _ = sender.send(missing);
            });
        Self {
            paths,
            result,
            missing: None,
        }
    }
}

/// A project save whose file write may still be running, with what the
/// app does once it lands.
struct PendingSave {
    job: daw_save::SaveJob,
    generation: u64,
    before_action: bool,
    collect: bool,
}

struct ActivePicker {
    request: FilePicker,
    future: std::pin::Pin<Box<dyn std::future::Future<Output = Option<rfd::FileHandle>>>>,
}

struct PickerWake(egui::Context);
impl std::task::Wake for PickerWake {
    fn wake(self: std::sync::Arc<Self>) {
        self.0.request_repaint();
    }
}

impl FileWorkflow {
    pub fn modal_open(&self) -> bool {
        self.modal_reason().is_some()
    }

    /// What the user is being asked, while a file prompt blocks edits.
    pub fn modal_reason(&self) -> Option<&'static str> {
        if self
            .recovery
            .as_ref()
            .is_some_and(|recovery| recovery.previous().is_some())
        {
            Some("OverDAW is asking whether to recover the last session")
        } else if self.save_journal.is_some() {
            Some("OverDAW is asking whether to copy the Creative Journal")
        } else if self.save_conflict.is_some() {
            Some("OverDAW is asking about a song file that changed on disk")
        } else if self.pending_action.is_some() {
            Some("OverDAW is asking about unsaved changes")
        } else if self.folder_relink.is_some() {
            Some("OverDAW is reviewing missing media folder matches")
        } else if self.picker.is_some() || self.active_picker.is_some() {
            Some("A file dialog is open in OverDAW")
        } else {
            None
        }
    }
}

/// What the Export WAV dialog renders: one master mix or per-track stems.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ExportMode {
    #[default]
    MasterMix,
    Stems,
}

/// Approval covers this ordered export plan and only files already present
/// when the user checked the overwrite box.
struct StemApproval {
    items: Vec<(u64, PathBuf)>,
    existing: BTreeSet<PathBuf>,
}

fn existing_stems(items: &[(u64, PathBuf)]) -> BTreeSet<PathBuf> {
    items
        .iter()
        .filter(|(_, path)| path.exists())
        .map(|(_, path)| path.clone())
        .collect()
}

pub(crate) struct ExportDialog {
    pub open: bool,
    config: ExportConfig,
    pub(crate) destination: Option<PathBuf>,
    /// Refresh on path changes and completion, not every frame: a mix
    /// destination may be on a network drive. Recheck when starting a job.
    existing_mix: bool,
    /// Native or explicit overwrite consent for this exact path, one job only.
    overwrite_mix: bool,
    /// One job only. Track order affects filenames, so remember the exact
    /// numbered destinations, not just the folder or a collision count.
    approved_stems: Option<StemApproval>,
    pub(crate) state: ExportState,
    /// Set to stop the render worker (e.g. a plug-in hangs).
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Render progress counters published by the worker while an export runs.
    pub(crate) progress_done: std::sync::Arc<std::sync::atomic::AtomicU64>,
    pub(crate) progress_total: std::sync::Arc<std::sync::atomic::AtomicU64>,
    pub(crate) mode: ExportMode,
    /// Project generation the running/last export started under.
    bound_generation: u64,
    /// Track ids included in a stem export (seeded with all non-returns).
    stem_selection: std::collections::HashSet<u64>,
    /// Whether the stem selection has been seeded for this dialog/project;
    /// once true, an empty selection stays empty (zero-stem export).
    stem_selection_initialized: bool,
    include_returns: bool,
    metadata: ExportMetadata,
    /// Cached `ffmpeg_available()` probe; cleared when the dialog closes
    /// so re-opening refreshes it (probing PATH every frame is wasteful).
    ffmpeg_available: Option<bool>,
    /// Export was pressed before a destination existed: start as soon as the
    /// save/folder picker returns one. Consumed on every terminal result.
    start_after_pick: bool,
}

impl Default for ExportDialog {
    /// Opens on the High-quality WAV preset.
    fn default() -> Self {
        Self {
            open: false,
            config: ExportConfig {
                format: WavFormat::Pcm24,
                ..ExportConfig::default()
            },
            destination: None,
            existing_mix: false,
            overwrite_mix: false,
            approved_stems: None,
            state: ExportState::default(),
            cancel: Default::default(),
            progress_done: Default::default(),
            progress_total: Default::default(),
            mode: ExportMode::default(),
            bound_generation: 0,
            stem_selection: Default::default(),
            stem_selection_initialized: false,
            include_returns: false,
            metadata: ExportMetadata::default(),
            ffmpeg_available: None,
            start_after_pick: false,
        }
    }
}

/// Whether nothing on an audible track plays between `start` and `end`, so a
/// mix of that range would be a silent file.
fn range_is_silent(project: &Project, (start, end): (u64, u64)) -> bool {
    let any_solo = project.tracks.iter().any(|t| t.solo && !t.is_return());
    let inside = |from: u64, length: u64| from < end && from.saturating_add(length) > start;
    project.master_volume <= 0.0
        || !project.tracks.iter().any(|track| {
            !track.muted
                && track.volume > 0.0
                && (!any_solo || daw_core::Track::solo_audible(track, &project.tracks))
                && (track.clips.iter().any(|c| {
                    !c.muted && !c.notes.is_empty() && inside(c.start_tick, c.length_ticks)
                }) || track
                    .audio_clips
                    .iter()
                    .any(|c| !c.muted && inside(c.start_tick, c.length_ticks)))
        })
}

impl ExportDialog {
    /// A render (or its destination check) is still running.
    pub(crate) fn rendering(&self) -> bool {
        matches!(
            self.state,
            ExportState::FindingVersion(_) | ExportState::Rendering(_)
        )
    }
}

#[derive(Default)]
pub(crate) enum ExportState {
    #[default]
    Idle,
    FindingVersion(Receiver<std::io::Result<PathBuf>>),
    Rendering(Receiver<Result<ExportSummary, ExportError>>),
    Finished(Result<ExportSummary, ExportError>),
}

impl ExportState {
    fn missing_media_error(&self) -> bool {
        matches!(
            self,
            Self::Finished(Err(
                ExportError::MissingMedia(_) | ExportError::MissingPluginMedia { .. }
            ))
        )
    }
    fn has_gaps(&self) -> bool {
        matches!(self, Self::Finished(Ok(summary)) if !summary.omissions.is_empty())
    }
}

fn omission_label(project: &Project, omission: &RenderOmission) -> String {
    match omission {
        RenderOmission::Audio(item) => item.to_string(),
        RenderOmission::Plugin {
            track_id,
            plugin_id,
            reason,
        } => {
            let track = if *track_id == daw_core::MASTER_BUS_ID {
                "Master".into()
            } else {
                project
                    .track(*track_id)
                    .map_or_else(|| format!("Track {track_id}"), |track| track.name.clone())
            };
            format!("{track} · {plugin_id}: {reason}")
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExportPreset {
    Mp3,
    Wav,
    Stems,
}

impl ExportDialog {
    fn picker(&self) -> FilePicker {
        match self.mode {
            ExportMode::MasterMix => FilePicker::ExportWav(self.config.effective_format()),
            ExportMode::Stems => FilePicker::ExportStemsFolder,
        }
    }

    fn matches_picker(&self, request: &FilePicker) -> bool {
        match (self.picker(), request) {
            (FilePicker::ExportWav(format), FilePicker::ExportWav(picked)) => format == *picked,
            (FilePicker::ExportStemsFolder, FilePicker::ExportStemsFolder) => true,
            _ => false,
        }
    }

    fn take_mix_approval(&mut self, path: &Path) -> bool {
        self.existing_mix = path.exists();
        std::mem::take(&mut self.overwrite_mix) && self.existing_mix
    }

    /// A depth/bitrate tweak preserves consent. A different suffix is a
    /// different file, even if the previous path was approved in the picker.
    fn refresh_extension(&mut self, previous: &str) {
        let next = self.config.effective_format().extension();
        if previous == next {
            return;
        }
        if self.mode == ExportMode::MasterMix
            && let Some(path) = &mut self.destination
        {
            path.set_extension(next);
            self.existing_mix = path.exists();
        }
        self.overwrite_mix = false;
        self.approved_stems = None;
    }

    fn draw_presets(&mut self, ui: &mut egui::Ui) {
        use crate::theme::{Button, OnStyle, role};
        let format = self.config.effective_format();
        let stems = self.mode == ExportMode::Stems;
        ui.horizontal_wrapped(|ui| {
            let compact = ui.available_width() < 440.;
            if compact {
                crate::theme::caption(ui, "Preset");
            } else {
                crate::theme::caption_fixed(ui, "Preset");
            }
            for (preset, label, on) in [
                (
                    ExportPreset::Wav,
                    if compact { "WAV" } else { "High-quality WAV" },
                    !stems && format == ExportFormat::Wav(WavFormat::Pcm24),
                ),
                (
                    ExportPreset::Mp3,
                    if compact { "MP3" } else { "Share MP3" },
                    !stems && format == ExportFormat::Mp3 { bitrate_kbps: 320 },
                ),
                (
                    ExportPreset::Stems,
                    if compact { "Stems" } else { "Separate tracks" },
                    stems,
                ),
            ] {
                if ui
                    .add(Button::new(label).toggled(on, role::accent(), OnStyle::Tint))
                    .clicked()
                {
                    self.choose_preset(preset);
                }
            }
        });
    }

    fn stem_name(&self, number: usize, track: &str) -> String {
        let extension = self.config.effective_format().extension();
        format!("{number:02} - {}.{extension}", stem_filename(track))
    }

    fn draw_tracks(&mut self, ui: &mut egui::Ui, project: &Project) -> bool {
        if !self.stem_selection_initialized {
            self.stem_selection = project
                .tracks
                .iter()
                .filter(|t| !t.is_vca() && !t.is_return())
                .map(|t| t.id)
                .collect();
            self.stem_selection_initialized = true;
        }
        let mut changed = false;
        ui.horizontal_wrapped(|ui| {
            if crate::theme::checkbox(ui, &mut self.include_returns, "Include return tracks")
                .changed()
            {
                changed = true;
                if !self.include_returns {
                    for track in project.tracks.iter().filter(|t| t.is_return()) {
                        self.stem_selection.remove(&track.id);
                    }
                }
            }
            if ui
                .add(crate::theme::Button::new("Select all").small())
                .clicked()
            {
                self.stem_selection = project
                    .tracks
                    .iter()
                    .filter(|t| !t.is_vca() && (!t.is_return() || self.include_returns))
                    .map(|t| t.id)
                    .collect();
                changed = true;
            }
            if ui.add(crate::theme::Button::new("Clear").small()).clicked() {
                self.stem_selection.clear();
                changed = true;
            }
        });
        let mut selected = 0;
        for track in project.tracks.iter().filter(|t| !t.is_vca()) {
            let mut checked = self.stem_selection.contains(&track.id);
            ui.horizontal(|ui| {
                let enabled = !track.is_return() || self.include_returns;
                let width = ui.available_width() * 0.48;
                ui.allocate_ui(egui::vec2(width, 24.), |ui| {
                    ui.set_width(width);
                    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                    if ui
                        .add_enabled(enabled, crate::theme::Check::new(&mut checked, &track.name))
                        .changed()
                    {
                        if checked {
                            self.stem_selection.insert(track.id);
                        } else {
                            self.stem_selection.remove(&track.id);
                        }
                        changed = true;
                    }
                });
                if checked {
                    selected += 1;
                    let name = self.stem_name(selected, &track.name);
                    ui.add(egui::Label::new(egui::RichText::new(&name).weak()).truncate())
                        .on_hover_text(name);
                }
            });
        }
        changed
    }

    fn draw_summary(
        &self,
        ui: &mut egui::Ui,
        project: &Project,
        count: usize,
        compact_recovery: bool,
    ) {
        use crate::theme;
        let mode = match self.mode {
            ExportMode::MasterMix => "Master mix".to_owned(),
            ExportMode::Stems if count == 1 => "1 stem".to_owned(),
            ExportMode::Stems => format!("{count} stems"),
        };
        let format = match self.config.effective_format() {
            ExportFormat::Wav(bits) => format!("WAV {}", bits.label()),
            ExportFormat::Flac16 => "FLAC 16-bit".to_owned(),
            ExportFormat::Flac24 => "FLAC 24-bit".to_owned(),
            ExportFormat::Mp3 { bitrate_kbps } => format!("MP3 {bitrate_kbps} kbps"),
            ExportFormat::OggVorbis { quality } => format!("OGG Vorbis Q{quality}"),
        };
        let (start, end) = self.config.range.bounds(project);
        let meter = project.signature_map();
        let tempo = project.tempo_map();
        let rate = self.config.sample_rate;
        let frames = tempo
            .tick_to_sample(end, rate)
            .saturating_sub(tempo.tick_to_sample(start, rate));
        let minimum = if self.config.auto_plugin_tail {
            "at least "
        } else {
            ""
        };
        let duration = frames as f64 / f64::from(rate) + f64::from(self.config.tail_secs);
        let tight = ui.ctx().content_rect().height() < 400.;
        let margin = if tight {
            egui::Margin::symmetric(6, 3)
        } else {
            egui::Margin::symmetric(12, 9)
        };
        theme::card_with_margin(ui, margin, |ui| {
            ui.set_min_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = if tight { 1. } else { 4. };
            let duration_detail = format!(
                "{}  ·  {} to {}  ·  {minimum}{duration:.2} s including tail",
                self.config.range.label(),
                meter.position(start),
                meter.position(end)
            );
            let rate_khz = rate as f64 / 1000.0;
            if compact_recovery && let Some(path) = &self.destination {
                // Seeing the file matters more than a second format line
                // when the user is deciding how to handle an existing mix.
                ui.horizontal(|ui| {
                    theme::caption(ui, "Existing file");
                    ui.add(
                        egui::Label::new(egui::RichText::new(media_name(path)).monospace())
                            .truncate(),
                    )
                    .on_hover_text(format!(
                        "{}\n{format} · {rate_khz} kHz\n{duration_detail}",
                        path.display()
                    ));
                });
                return;
            }
            ui.horizontal(|ui| {
                ui.colored_label(theme::role::accent(), egui::RichText::new(mode).strong());
                ui.label(format!("{format}  ·  {rate_khz} kHz"));
            });
            ui.add(egui::Label::new(egui::RichText::new(duration_detail).size(12.0)).truncate());
            if let Some(path) = &self.destination {
                let full = path.display().to_string();
                ui.horizontal(|ui| {
                    theme::caption(
                        ui,
                        if self.mode == ExportMode::Stems {
                            "Folder"
                        } else {
                            "File"
                        },
                    );
                    // In a deep folder, keep the new version number visible
                    // rather than cutting off the filename at the right edge.
                    let font = egui::TextStyle::Monospace.resolve(ui.style());
                    let text = if self.mode == ExportMode::MasterMix
                        && ui
                            .painter()
                            .layout_no_wrap(full.clone(), font, egui::Color32::PLACEHOLDER)
                            .size()
                            .x
                            > ui.available_width()
                    {
                        format!("…{}{}", std::path::MAIN_SEPARATOR, media_name(path))
                    } else {
                        full.clone()
                    };
                    ui.add(egui::Label::new(egui::RichText::new(text).monospace()).truncate())
                        .on_hover_text(full);
                });
            } else {
                theme::caption(
                    ui,
                    if self.mode == ExportMode::Stems {
                        "Export… will ask for a folder."
                    } else {
                        "Export… will ask for a filename."
                    },
                );
            }
        });
    }

    /// Keep consent beside the file and the primary action, not at the
    /// bottom of a potentially very long track list. Return true if blocked.
    fn draw_collisions(
        &mut self,
        ui: &mut egui::Ui,
        items: Vec<(u64, PathBuf)>,
        compact_recovery: bool,
    ) -> bool {
        let Some(path) = &self.destination else {
            return false;
        };
        let warn = ui.visuals().warn_fg_color;
        let complete = matches!(self.state, ExportState::Finished(Ok(_)));
        if self.mode == ExportMode::MasterMix {
            if !self.existing_mix {
                return false;
            }
            let mut version = false;
            ui.horizontal(|ui| {
                version = ui.add(
                    crate::theme::Button::new("Use next version")
                        .small()
                        .tooltip("Choose a free numbered filename in this folder. Review it before exporting."),
                ).clicked();
                crate::theme::checkbox(ui, &mut self.overwrite_mix, "Replace existing file");
                if complete || compact_recovery {
                    return;
                }
                let note = format!("{} already exists", media_name(path));
                ui.add(egui::Label::new(egui::RichText::new(&note).color(warn)).truncate())
                    .on_hover_text(path.display().to_string());
            });
            if version {
                self.find_mix_version(ui.ctx().clone());
            }
            return !self.overwrite_mix;
        }
        let existing = existing_stems(&items);
        let collisions = existing.len();
        if collisions == 0
            || self
                .approved_stems
                .as_ref()
                .is_some_and(|a| a.items != items || a.existing != existing)
        {
            self.approved_stems = None;
        }
        if collisions == 0 {
            return false;
        }
        let mut approved = self.approved_stems.is_some();
        ui.horizontal(|ui| {
            if crate::theme::checkbox(ui, &mut approved, "Replace existing stems").changed() {
                self.approved_stems = approved.then_some(StemApproval { items, existing });
            }
            if complete {
                return;
            }
            ui.colored_label(
                warn,
                if collisions == 1 {
                    "1 file already exists".to_owned()
                } else {
                    format!("{collisions} files already exist")
                },
            );
        });
        !approved
    }

    fn draw_progress(&self, ui: &mut egui::Ui) {
        use std::sync::atomic::Ordering;
        let stopping = self.cancel.load(Ordering::Relaxed);
        let total = self.progress_total.load(Ordering::Relaxed);
        let done = self.progress_done.load(Ordering::Relaxed);
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(if stopping {
                "Cancelling…"
            } else {
                "Rendering audio…"
            });
            if total > 0 {
                ui.label(format!(
                    "{:.0}%",
                    100.0 * done.min(total) as f64 / total as f64
                ));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add_enabled(!stopping, crate::theme::Button::new("Cancel").large())
                    .clicked()
                {
                    self.cancel.store(true, Ordering::Relaxed);
                }
            });
        });
        if total > 0 {
            crate::theme::linear_progress(ui, done as f32 / total as f32);
        }
    }

    pub(crate) fn choose_preset(&mut self, preset: ExportPreset) {
        if self.is_running() {
            return;
        }
        let mode = if preset == ExportPreset::Stems {
            ExportMode::Stems
        } else {
            ExportMode::MasterMix
        };
        let format = if preset == ExportPreset::Mp3 {
            ExportFormat::Mp3 { bitrate_kbps: 320 }
        } else {
            ExportFormat::Wav(WavFormat::Pcm24)
        };
        if self.mode != mode || self.config.effective_format().extension() != format.extension() {
            self.destination = None;
            self.existing_mix = false;
        }
        self.state = ExportState::Idle;
        self.start_after_pick = false;
        self.overwrite_mix = false;
        self.approved_stems = None;
        self.mode = mode;
        self.config.format = WavFormat::Pcm24;
        self.config.container = Some(format);
        if preset == ExportPreset::Mp3 && self.config.sample_rate > 48000 {
            self.config.sample_rate = 48000;
        }
    }

    /// Use the same paths for preview, overwrite approval and publication.
    /// Before a folder is picked, show just the numbered filenames.
    fn stem_items(&self, project: &Project) -> Vec<(u64, PathBuf)> {
        let folder = self.destination.as_deref().unwrap_or_else(|| Path::new(""));
        project
            .tracks
            .iter()
            .filter(|track| !track.is_vca() && self.stem_selection.contains(&track.id))
            .enumerate()
            .map(|(index, track)| {
                (
                    track.id,
                    folder.join(self.stem_name(index + 1, &track.name)),
                )
            })
            .collect()
    }

    fn take_stem_approval(
        &mut self,
        items: &[(u64, PathBuf)],
    ) -> Result<BTreeSet<PathBuf>, ExportError> {
        let approval = self.approved_stems.take();
        let existing = existing_stems(items);
        if existing.is_empty()
            || approval.is_some_and(|a| a.items == items && a.existing == existing)
        {
            Ok(existing)
        } else {
            Err(ExportError::DestinationExists)
        }
    }

    pub fn is_running(&self) -> bool {
        matches!(self.state, ExportState::Rendering(_))
    }
}

impl DawApp {
    pub(crate) fn clear_missing_export_error(&mut self) {
        if self.files.export.state.missing_media_error() {
            self.files.export.state = ExportState::Idle;
        }
    }

    // Mix and stem workers protect the project they were launched with,
    // not a replacement. Cancel is asynchronous: wait for the completion
    // channel, not the button press, before changing the active document.
    fn export_blocks_project_change(&mut self, ui_time: f64) -> bool {
        if self.files.collecting.is_some() {
            self.set_status(
                "Finish or cancel Collect All before switching projects",
                false,
                ui_time,
            );
            return true;
        }
        if !self.files.export.is_running() {
            return false;
        }
        self.set_status(
            "Finish or cancel the export before switching projects",
            false,
            ui_time,
        );
        true
    }

    pub(crate) fn request_project_action(&mut self, action: ProjectAction, ui_time: f64) {
        if self.export_blocks_project_change(ui_time) {
            return;
        }
        // An active or parked recording take blocks project replacement
        // even on a clean project — recording sets neither dirty nor gesture.
        if self.edits.is_dirty()
            || self.edits.dragging()
            || self.recording.session.is_some()
            || self.recording.is_finalizing()
            || !self.recording.unsaved_takes.is_empty()
            || self.auto_write.writing()
        {
            self.files.pending_action = Some(action);
            self.files.action_error = None;
        } else {
            self.apply_project_action(action, ui_time);
        }
    }

    fn apply_project_action(&mut self, action: ProjectAction, ui_time: f64) {
        // Also cover deferred actions after a guarded save.
        if self.export_blocks_project_change(ui_time) {
            return;
        }
        match action {
            ProjectAction::New => {
                self.replace_project(empty_project(), None, false, ui_time);
                // History was cleared by replace_project, so the toast's
                // can_undo gate keeps the Undo pill hidden for this one.
                self.set_undoable_status("Created new project", ui_time);
            }
            ProjectAction::Demo => {
                self.replace_project(crate::demo::starter_demo(), None, false, ui_time);
                self.set_status("Opened the OverDAW demo", false, ui_time);
            }
            ProjectAction::Starter(starter) => {
                let mut project = starter.project();
                if matches!(starter, crate::demo::Starter::Record)
                    && let Some(track) = project.tracks.iter_mut().find(|t| t.armed)
                {
                    track.input_source =
                        crate::recording::audio_source(self.recording.input_channel_map);
                    track.monitor_input = false;
                }
                self.replace_project(project, None, false, ui_time);
                self.set_status(format!("Started: {}", starter.title()), false, ui_time);
                self.set_desk_open(matches!(starter, crate::demo::Starter::Beat));
                if self.desk.open {
                    self.desk_show_board(crate::pattern_desk::Board::Rack);
                } else {
                    self.reveal_timeline();
                }
                self.timeline.fit_starter = matches!(starter, crate::demo::Starter::Song);
            }
            ProjectAction::NewFromSetup(path) => match Project::load_from_file_with_report(&path) {
                Ok((source, repairs)) => {
                    let mut project = source.into_song_setup();
                    // Resolve instruments against the source before detaching its
                    // path. Do not open the old song, even for a single frame.
                    daw_save::resolve_paths(&mut project, &path);
                    self.replace_project(project, None, false, ui_time);
                    self.timeline.scroll_to(0);
                    self.selected_track_id = self
                        .project
                        .tracks
                        .iter()
                        .find(|track| track.accepts_clips())
                        .map(|track| track.id);
                    if repairs.is_empty() {
                        self.set_status("Started a new song from the saved setup", false, ui_time);
                    } else {
                        self.set_status(
                            format!(
                                "Started from a repaired setup ({}). Original unchanged.",
                                repairs[0]
                            ),
                            true,
                            ui_time,
                        );
                    }
                }
                Err(err) => self.set_status(format!("Could not use setup: {err}"), true, ui_time),
            },
            ProjectAction::Open(path) => {
                // Taken before reading, so a change in between is noticed.
                let on_disk = daw_save::FileStamp::read(&path);
                match Project::load_from_file_with_report(&path) {
                    Ok((mut project, repair_notes)) => {
                        daw_save::resolve_paths(&mut project, &path);
                        self.doc.remember_recent(&path);
                        self.replace_project(project, Some(path.clone()), false, ui_time);
                        self.doc.on_disk = on_disk;
                        if repair_notes.is_empty() {
                            self.set_status(format!("Opened {}", path.display()), false, ui_time);
                        } else {
                            // The file needed automatic repairs: keep the
                            // original untouched until the user saves, and say
                            // why the project is dirty.
                            self.edits.forget_saved();
                            self.set_status(repair_warning_message(&repair_notes), true, ui_time);
                        }
                    }
                    Err(err) => self.set_status(format!("Open failed: {err}"), true, ui_time),
                }
            }
            ProjectAction::Close => {
                self.clear_recovery();
                self.files.closing = true;
            }
        }
    }

    fn replace_project(
        &mut self,
        project: Project,
        path: Option<PathBuf>,
        dirty: bool,
        ui_time: f64,
    ) {
        self.flush_midi_learn_gesture();
        // Learn targets, held CC edges and active plug-in gestures all
        // belong to the previous document, even when track IDs are reused.
        self.midi_learn = Default::default();
        self.edits.abandon_param_gesture();
        self.reset_live_views();
        self.doc.generation = self.doc.generation.wrapping_add(1);
        self.files.folder_relink = None;
        self.files.media_scan = None;
        self.clear_recovery();
        self.release_all_live_inputs();
        self.stop_idea();
        self.retro.reset(); // Track IDs and played positions belong to the old song.
        self.doc.title_draft = None;
        self.project = project;
        crate::recording::normalize_armed_tracks(&mut self.project);
        let _ = self.piano_roll.close_clip();
        self.timeline.reset_project_state();
        self.desk.reset_document();
        self.lab = Default::default();
        self.timeline.cue_panel_open = false;
        self.studio.last_takes.clear();
        let strip_size = self.mixer.strip_size;
        self.mixer = Default::default();
        self.mixer.strip_size = strip_size;
        self.submix_prompt = None;
        self.doc.path = path;
        self.doc.on_disk = None;
        self.clap.retimed.clear();
        self.files.save_conflict = None;
        self.files.save_journal = None;
        self.edits.reset(&self.project, dirty);
        self.clear_reference();
        self.audio_cache = AudioBufferCache::default();
        self.stop_sample_preview();
        self.recording.session = None;
        self.clap.editor_slot = None;
        self.files.show_missing_media = false;
        self.files.export = ExportDialog::default();
        self.files.collecting = None;
        self.media_loader.reset();
        self.track_render = None;
        // Transient gesture state belonging to the old project must not
        // leak into the new one (stale `before` snapshots / write targets).
        self.auto_write.discard();
        self.edits.discard_batch();
        self.clip_process = None;
        self.recording_tempo = crate::recording_tempo::RecordingTempo::default();
        // The old import belongs to the replaced project: cancel it and clear
        // its panel so it cannot block or attach to the new project.
        self.send_command(daw_core::Command::PreviewAudio(None));
        self.audio_to_midi.abandon();
        self.selected_track_id = self.project.tracks.first().map(|track| track.id);
        self.selected_clip = first_selected_clip(&self.project, self.selected_track_id);
        self.piano_roll.reveal = None;
        self.bottom_tab = crate::BottomTab::PianoRoll;
        self.restore_arrange_panes();
        // Mirror the startup rule (see `DawApp::new`): with no clip to edit,
        // focus lands on the Arrangement so its shortcuts own the keys —
        // stale Piano Roll focus would swallow Delete/arrows/Ctrl+Shift+D.
        // A project switch can also land here from the recovery dialog,
        // after the central panel already ran its tab-change focus reset.
        self.focus.editor = if self.selected_clip.is_some()
            && self.layout.panes != crate::app_state::Panes::Timeline
        {
            crate::EditorFocus::PianoRoll
        } else {
            crate::EditorFocus::Timeline
        };
        self.relink_plugins_to_local_installs(ui_time);
        self.sync_project_to_engine(true, Some(ui_time));
    }

    /// Re-points plug-ins saved on another machine at locally scanned
    /// bundles with the same CLAP id (see `relink_missing_plugins`). Not an
    /// undo step: it repairs paths, and marks the project dirty so the fix
    /// can be saved.
    pub(crate) fn relink_plugins_to_local_installs(&mut self, ui_time: f64) -> usize {
        let relinked =
            daw_engine::clap_host::relink_missing_plugins(&mut self.project, &self.clap.discovered);
        if relinked > 0 {
            self.update_dirty_state();
            self.set_status(
                format!(
                    "Relinked {} to this computer's installed copies (matched by plug-in ID)",
                    crate::theme::counted(relinked, "plug-in")
                ),
                false,
                ui_time,
            );
        }
        relinked
    }

    /// Loads `path` into a sampler slot: applied immediately when the file is
    /// already decoded, otherwise decoded on the media thread and applied
    /// by `poll_media` when it lands.
    pub(crate) fn load_sample_into_sampler(
        &mut self,
        track_id: u64,
        role: daw_engine::clap_host::ClapPluginRole,
        path: PathBuf,
        ui_time: f64,
    ) {
        // A cache hit is also a new choice and must supersede any in-flight decode.
        let target = crate::media::SampleTarget::Sampler(track_id, role);
        self.media_loader.cancel_sample_load(target);
        if let Some(decoded) = self.audio_cache.get_cached(&path).cloned() {
            self.apply_sampler_sample(track_id, role, &path, &decoded, ui_time);
        } else if self
            .media_loader
            .request_sample(&self.project, target, path.clone())
        {
            self.set_status(
                format!("Loading sample {}…", media_name(&path)),
                false,
                ui_time,
            );
        }
    }

    /// Points a sampler slot at a decoded sample file (one undo step).
    pub(crate) fn apply_sampler_sample(
        &mut self,
        track_id: u64,
        role: daw_engine::clap_host::ClapPluginRole,
        path: &Path,
        decoded: &daw_core::DecodedAudio,
        ui_time: f64,
    ) {
        if decoded.left_slice().len() > daw_plugins::sampler::MAX_SAMPLE_FRAMES {
            self.set_status(
                format!(
                    "Sample {} is too long for the sampler ({} frames, max {})",
                    media_name(path),
                    decoded.left_slice().len(),
                    daw_plugins::sampler::MAX_SAMPLE_FRAMES
                ),
                true,
                ui_time,
            );
            return;
        }
        self.snapshot_clap_states_into_project();
        let before = self.project.clone();
        let mut applied = false;
        if let Some(cfg) =
            crate::clap_ui::project_plugin_slot_mut(&mut self.project, track_id, role)
            && cfg.plugin_id == daw_plugins::SAMPLER_ID
        {
            // Full ODP1 blob (params preserved) referencing the sample file:
            // the project stores the path, the host expands it to PCM when
            // loading the plug-in.
            cfg.state_blob = daw_engine::sample_refs::pack_sampler_ref_state(
                &cfg.state_blob,
                &daw_engine::sample_refs::SampleRef::whole(path.to_string_lossy().into_owned()),
                None,
            )
            .into();
            applied = true;
        }
        if applied {
            self.commit_edit(&before, crate::edit::Sync::CLAP);
            self.set_status(
                format!(
                    "Loaded sample {} ({:.1} s)",
                    media_name(path),
                    decoded.duration_secs()
                ),
                false,
                ui_time,
            );
        } else {
            self.set_status("Sampler slot no longer exists".to_owned(), true, ui_time);
        }
    }

    pub(crate) fn poll_file_jobs(&mut self, ctx: &egui::Context, ui_time: f64) {
        let close_requested = ctx.input(|input| input.viewport().close_requested());
        // Closing waits for an in-flight save, so it is judged on the
        // saved state and the write is never cut off by process exit.
        self.poll_pending_save(close_requested, ui_time);
        self.poll_collecting(ui_time);
        if close_requested
            && !self.files.closing
            && (self.edits.is_dirty()
                || self.edits.dragging()
                || self.files.export.is_running()
                || self.files.collecting.is_some()
                || self.audio_to_midi.is_running()
                || self.files.pending_action.is_some()
                || self.auto_write.writing()
                || self.recording.session.is_some()
                || self.recording.is_finalizing()
                || !self.recording.unsaved_takes.is_empty())
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            if self.files.export.is_running() {
                self.set_status(
                    "Wait for the export to finish before closing",
                    true,
                    ui_time,
                );
            } else if self.files.collecting.is_some() {
                self.set_status(
                    "Collect All is still copying. Wait for it or cancel it before closing",
                    true,
                    ui_time,
                );
            } else if self.audio_to_midi.is_running() {
                self.set_status(
                    "Cancel the audio-to-MIDI import (or wait for it) before closing",
                    true,
                    ui_time,
                );
            } else if self.files.pending_action.is_none() {
                self.request_project_action(ProjectAction::Close, ui_time);
            }
        }
        if let ExportState::Rendering(rx) = &self.files.export.state {
            match rx.try_recv() {
                Ok(Err(ExportError::Io(err))) if err.kind() == std::io::ErrorKind::Interrupted => {
                    self.files.export.state = ExportState::Idle;
                    self.set_status("Export cancelled", false, ui_time);
                }
                Ok(result) => {
                    let failure = match &result {
                        Ok(_) => None,
                        Err(ExportError::MissingMedia(_)) => Some(
                            "Export failed: audio media is unavailable (missing media)".to_owned(),
                        ),
                        Err(err @ ExportError::MissingPluginMedia { .. }) => {
                            Some(format!("Export failed: missing plug-in media: {err}"))
                        }
                        Err(err) => Some(format!("Export failed: {err}")),
                    };
                    let missing_media = matches!(
                        result,
                        Err(ExportError::MissingMedia(_) | ExportError::MissingPluginMedia { .. })
                    );
                    let gaps = match &result {
                        Ok(summary) => summary.omissions.len(),
                        Err(_) => 0,
                    };
                    let latency_capped = matches!(&result, Ok(summary) if summary.latency_capped);
                    let stale_origin = self.files.export.bound_generation != self.doc.generation;
                    if self.files.export.mode == ExportMode::MasterMix {
                        self.files.export.existing_mix = self
                            .files
                            .export
                            .destination
                            .as_ref()
                            .is_some_and(|path| result.is_ok() || path.exists());
                    }
                    self.files.export.state = ExportState::Finished(result);
                    if let ExportState::Finished(Ok(_)) = self.files.export.state
                        && let Some(path_text) = self
                            .files
                            .export
                            .destination
                            .as_ref()
                            .map(|path| path.display().to_string())
                    {
                        if stale_origin {
                            self.files.export.destination = None;
                            self.files.export.overwrite_mix = false;
                        }
                        self.clear_export_gap_status();
                        if gaps > 0 {
                            // A partial export did create files, but must never
                            // look like a clean success. Reopen the result
                            // panel, even if the user closed it while rendering.
                            if !stale_origin {
                                self.files.export.open = true;
                            }
                            let latency = if latency_capped {
                                "; a plug-in chain also exceeded latency compensation"
                            } else {
                                ""
                            };
                            self.set_status(format!(
                                "Exported with gaps: {path_text} ({gaps} missing media notices{latency})"
                            ), true, ui_time);
                        } else if latency_capped {
                            self.set_status(
                                format!(
                                    "Exported {path_text} with a warning: a plug-in chain \
                                     exceeded max latency compensation and played late"
                                ),
                                true,
                                ui_time,
                            );
                        } else {
                            self.set_status(format!("Exported {path_text}"), false, ui_time);
                        }
                    } else if let Some(message) = failure {
                        if missing_media && !stale_origin {
                            // Surface the dialog (with its per-file Locate
                            // actions) even if it was closed while rendering.
                            self.files.export.open = true;
                        }
                        self.set_status(message, true, ui_time);
                    }
                }
                Err(TryRecvError::Disconnected) => {
                    self.files.export.state = ExportState::Finished(Err(ExportError::Io(
                        std::io::Error::other("the export worker stopped"),
                    )));
                    self.set_status("Export failed: the export worker stopped", true, ui_time);
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        self.poll_recovery(ui_time);
    }

    pub(crate) fn handle_dropped_files(&mut self, ctx: &egui::Context, ui_time: f64) {
        let paths: Vec<_> = ctx.input_mut(|input| {
            std::mem::take(&mut input.raw.dropped_files)
                .into_iter()
                .map(|file| file.path().to_path_buf())
                .collect()
        });
        if self.files.pending_action.is_some()
            || self.files.modal_open()
            || crate::modal_focus::modal_surface_open(self, ctx)
            || self.audio_to_midi.open
            || self.palette.is_open()
        {
            // A drop behind a blocking picker/recovery/guard/export surface
            // must never replace or edit the project out from under it.
            return;
        }
        if let Some(path) = paths.iter().find(|path| extension_is(path, &["json"])) {
            self.request_project_action(ProjectAction::Open(path.clone()), ui_time);
            return;
        }
        if paths.is_empty() {
            return;
        }
        let target = self.timeline.file_drop_target;
        let new_track_tick = self.timeline.file_drop_new_track_tick;
        let (audio, others): (Vec<_>, Vec<_>) = paths
            .into_iter()
            .partition(|path| extension_is(path, AUDIO_EXTENSIONS));
        if let Some((track, tick)) = target {
            self.import_audio_files_at(audio, track, tick);
        } else if let Some(tick) = new_track_tick {
            // One track each, all from the same place.
            for path in audio {
                self.import_audio_new_track(path, tick);
            }
        } else if !audio.is_empty() {
            self.import_audio_files(audio, ui_time);
        }
        for path in others {
            if extension_is(&path, &["mid", "midi"]) {
                self.import_midi(&path, ui_time);
            } else {
                self.set_status(
                    format!("Unsupported file type: {}", path.display()),
                    true,
                    ui_time,
                );
            }
        }
    }

    pub(crate) fn show_file_workflows(
        &mut self,
        ctx: &egui::Context,
        frame: &eframe::Frame,
        ui_time: f64,
    ) {
        self.draw_export_dialog(ctx);
        self.draw_missing_media(ctx);
        self.draw_project_guard(ctx, ui_time);
        self.draw_recovery_dialog(ctx, ui_time);
        self.run_file_picker(ctx, frame, ui_time);
        if self.files.closing {
            self.poll_pending_save(true, ui_time);
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn draw_project_guard(&mut self, ctx: &egui::Context, ui_time: f64) {
        if self.files.save_journal.is_some() {
            self.draw_save_journal(ctx, ui_time);
            return;
        }
        if self.files.save_conflict.is_some() {
            self.draw_save_conflict(ctx, ui_time);
            return;
        }
        if self.files.pending_action.is_none() {
            return;
        }
        if self.guard_save_pending() {
            egui::Modal::new(egui::Id::unique("saving_before_project_action")).show(ctx, |ui| {
                ui.label("Saving project…");
                ui.spinner();
            });
            return;
        }
        if self.recording.is_finalizing() {
            egui::Modal::new(egui::Id::unique("finalizing_before_project_action")).show(
                ctx,
                |ui| {
                    ui.label("Finalizing recording…");
                    ui.spinner();
                    if ui.button("Cancel project action").clicked() {
                        self.files.pending_action = None;
                        self.recording.save_after_finalization = None;
                        self.recording.save_as_after_finalization = None;
                    }
                },
            );
            return;
        }
        if self.files.confirm_discard_takes {
            let mut choice = None;
            let modal = egui::Modal::new(egui::Id::unique("discard_take_too")).show(ctx, |ui| {
                ui.set_width(380.0);
                ui.label(crate::theme::heading("Discard the unsaved recording too?").size(15.0));
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(
                        "The parked take is the only copy of that performance. \
                         Don't Save will delete it along with the project's unsaved changes.",
                    )
                    .color(crate::theme::palette::text_muted()),
                );
                ui.add_space(12.0);
                crate::theme::footer(ui, |ui| {
                    use crate::theme::Button;
                    if ui.add(Button::danger("Discard Take & Changes")).clicked() {
                        choice = Some("Discard Take And Changes");
                    }
                    if ui.add(Button::primary("Save Take As…")).clicked() {
                        choice = Some("Save Take As");
                    }
                    if ui.add(Button::new("Cancel")).clicked() {
                        choice = Some("Cancel");
                    }
                });
            });
            if let Some(choice) = choice {
                self.apply_project_guard_choice(choice, ui_time);
            } else if self
                .focus
                .modal_should_close(&modal, crate::modal_focus::Modal::Files)
            {
                self.files.confirm_discard_takes = false;
            }
            return;
        }
        let mut choice = None;
        let modal = egui::Modal::new(egui::Id::unique("save_project_first")).show(ctx, |ui| {
            ui.set_width(360.0);
            ui.label(crate::theme::heading("Save changes before closing this project?").size(15.0));
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new("Your edits will be lost if you don't save them.")
                    .color(crate::theme::palette::text_muted()),
            );
            if let Some(error) = &self.files.action_error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            ui.add_space(12.0);
            crate::theme::footer(ui, |ui| {
                use crate::theme::Button;
                if ui.add(Button::primary("Save").min_width(84.0)).clicked() {
                    choice = Some("Save");
                }
                if ui.add(Button::danger("Don't Save")).clicked() {
                    choice = Some("Discard Changes");
                }
                if !self.recording.unsaved_takes.is_empty()
                    && ui.add(Button::new("Discard Take Only")).clicked()
                {
                    choice = Some("Discard Take Only");
                }
                if ui.add(Button::new("Cancel")).clicked() {
                    choice = Some("Cancel");
                }
            });
        });
        if let Some(choice) = choice {
            self.apply_project_guard_choice(choice, ui_time);
        } else if self
            .focus
            .modal_should_close(&modal, crate::modal_focus::Modal::Files)
        {
            self.files.confirm_discard_takes = false;
            self.files.pending_action = None;
        }
    }

    /// Applies a button choice from the project-action guard dialog. An
    /// active recording session must be resolved first: Save commits the
    /// take into the project before saving (and cancels the action if the
    /// take can only be parked), Don't Save ends it without writing audio.
    pub(crate) fn apply_project_guard_choice(&mut self, choice: &str, ui_time: f64) {
        if self.recording.is_finalizing() || self.guard_save_pending() {
            return;
        }
        match choice {
            "Save" => {
                if self.recording.session.is_some() {
                    self.finish_recording_as_edit(ui_time);
                    if self.recording.is_finalizing() {
                        self.recording.save_after_finalization = Some(true);
                        return;
                    }
                    if !self.recording.unsaved_takes.is_empty() {
                        // The take could not land and is parked in the
                        // banner; replacing the project now would drop it.
                        self.files.pending_action = None;
                        self.set_status(
                            "Recording couldn't be saved — action cancelled; \
                             Retry or Discard the take in the banner above",
                            true,
                            ui_time,
                        );
                        return;
                    }
                }
                if !self.recording.unsaved_takes.is_empty() {
                    // A previously parked take is not part of the project:
                    // saving/replacing now would silently drop it. Route to
                    // Save Take As first (the pending action stays queued).
                    self.files.picker = Some(FilePicker::SaveTakeAs);
                    self.set_status("Save the unsaved recording take first", true, ui_time);
                    return;
                }
                // Finalize any live Touch/Latch write into the project
                // first, so the save captures the thinned lane.
                self.finish_auto_write(ui_time);
                self.save_project_or_pick(true, ui_time);
            }
            "Discard Changes" => {
                if !self.recording.unsaved_takes.is_empty() {
                    // Never delete the only copy of a parked performance as
                    // a side effect of discarding project changes.
                    self.files.confirm_discard_takes = true;
                    return;
                }
                self.files.confirm_discard_takes = false;
                if self.recording.session.is_some() {
                    self.finish_recording(ui_time, false);
                }
                self.auto_write.discard();
                self.edits.discard_batch();
                if let Some(action) = self.files.pending_action.take() {
                    self.apply_project_action(action, ui_time);
                }
            }
            "Discard Take And Changes" => {
                self.files.confirm_discard_takes = false;
                self.discard_unsaved_takes();
                if self.recording.session.is_some() {
                    self.finish_recording(ui_time, false);
                }
                self.auto_write.discard();
                self.edits.discard_batch();
                if let Some(action) = self.files.pending_action.take() {
                    self.apply_project_action(action, ui_time);
                }
            }
            "Save Take As" => {
                self.files.confirm_discard_takes = false;
                self.files.picker = Some(FilePicker::SaveTakeAs);
                self.set_status("Save the unsaved recording take first", true, ui_time);
            }
            "Discard Take Only" => {
                self.discard_unsaved_takes();
                self.set_status("Discarded the unsaved recording", false, ui_time);
                // Keep the pending action: with unsaved project edits the modal
                // redraws next frame with the normal Save prompt; without any
                // (and no active recording), the action can proceed right away.
                if !self.edits.is_dirty()
                    && !self.edits.dragging()
                    && self.recording.session.is_none()
                    && !self.auto_write.writing()
                    && let Some(action) = self.files.pending_action.take()
                {
                    self.apply_project_action(action, ui_time);
                }
            }
            "Cancel" => {
                self.files.confirm_discard_takes = false;
                self.files.pending_action = None;
            }
            _ => {}
        }
    }

    fn run_file_picker(&mut self, ctx: &egui::Context, frame: &eframe::Frame, ui_time: f64) {
        use FilePicker::*;
        if self.files.active_picker.is_none() {
            let Some(request) = self.files.picker.take() else {
                return;
            };
            if let Some(sequence) = self.capture.as_mut().and_then(|c| c.sequence.as_mut()) {
                // Scripted captures answer pickers themselves, never with a native dialog.
                let picked = sequence.take_pick().map(rfd::FileHandle::from);
                self.files.active_picker = Some(ActivePicker {
                    request,
                    future: Box::pin(std::future::ready(picked)),
                });
                return self.run_file_picker(ctx, frame, ui_time);
            }
            let mut dialog = rfd::AsyncFileDialog::new().set_parent(frame);
            if let Some(dir) = &self.files.last_directory {
                dialog = dialog.set_directory(dir);
            }
            let (title, filter, extensions, save_name): (
                String,
                &'static str,
                &'static [&'static str],
                Option<String>,
            ) = match &request {
                OpenProject | OpenFromStart | SetupFromStart => (
                    if matches!(request, SetupFromStart) {
                        "Choose a project to reuse its setup"
                    } else {
                        "Open Project"
                    }
                    .to_owned(),
                    "OverDAW project",
                    &["json"][..],
                    None,
                ),
                SaveProject { .. } | CollectProject(_) => (
                    "Save Project".to_owned(),
                    "OverDAW project",
                    &["json"][..],
                    Some("Untitled.overdaw.json".to_owned()),
                ),
                ImportMidi => (
                    "Import MIDI".to_owned(),
                    "MIDI files",
                    &["mid", "midi"][..],
                    None,
                ),
                Diagnostics(_) => (
                    "Save session diagnostics".into(),
                    "Diagnostics",
                    &["json"][..],
                    Some("OverDAW-diagnostics.json".into()),
                ),
                ExportMidi => (
                    "Export MIDI".to_owned(),
                    "MIDI files",
                    &["mid"][..],
                    Some("OverDAW.mid".to_owned()),
                ),
                ImportMedia => (
                    "Import Audio or MIDI".to_owned(),
                    "Audio and MIDI",
                    &["wav", "flac", "mp3", "ogg", "mid", "midi"][..],
                    None,
                ),
                ReferenceAudio(_) => (
                    "Choose Reference Audio".to_owned(),
                    "Audio files",
                    AUDIO_EXTENSIONS,
                    None,
                ),
                ImportAudio => (
                    "Import Audio".to_owned(),
                    "Audio files",
                    AUDIO_EXTENSIONS,
                    None,
                ),
                AudioToMidiAudio => (
                    "Import Audio for MIDI".to_owned(),
                    "Audio files",
                    AUDIO_EXTENSIONS,
                    None,
                ),
                RelinkAudio(previous) if self.is_soundfont_reference(previous) => (
                    "Locate SoundFont".to_owned(),
                    "SoundFont2",
                    &["sf2"][..],
                    None,
                ),
                RelinkAudio(_) => (
                    "Locate Source Audio".to_owned(),
                    "Audio files",
                    AUDIO_EXTENSIONS,
                    None,
                ),
                ExportWav(format) => (
                    format!("Choose {} Destination", format.label()),
                    format.label(),
                    match format {
                        ExportFormat::Wav(_) => &["wav"][..],
                        ExportFormat::Flac16 | ExportFormat::Flac24 => &["flac"][..],
                        ExportFormat::Mp3 { .. } => &["mp3"][..],
                        ExportFormat::OggVorbis { .. } => &["ogg"][..],
                    },
                    Some(format!("OverDAW.{}", format.extension())),
                ),
                RelinkFolder { .. } => (
                    "Locate Missing Media in Folder".to_owned(),
                    "",
                    &[][..],
                    None,
                ),
                ExportStemsFolder => ("Export Stems Folder".to_owned(), "", &[][..], None),
                SaveTakeAs => (
                    "Save Recording".to_owned(),
                    "WAV audio",
                    &["wav"][..],
                    Some("Take.wav".to_owned()),
                ),
                SampleBrowserFolder => ("Choose Sample Folder".to_owned(), "", &[][..], None),
                LoadSampleAudio(..) => (
                    "Load Sample Audio".to_owned(),
                    "Audio files",
                    AUDIO_EXTENSIONS,
                    None,
                ),
                LoadDrumPadSample(..) => (
                    "Load Drum Pad Sample".to_owned(),
                    "Audio files",
                    AUDIO_EXTENSIONS,
                    None,
                ),
                LoadGmSoundFont(..) => (
                    "Load SoundFont".to_owned(),
                    "SoundFont2",
                    &["sf2"][..],
                    None,
                ),
            };
            let dialog = dialog.set_title(title);
            let is_folder = matches!(
                request,
                ExportStemsFolder | SampleBrowserFolder | RelinkFolder { .. }
            );
            let dialog = if is_folder {
                dialog
            } else {
                dialog.add_filter(filter, extensions)
            };
            let future = async move {
                if is_folder {
                    dialog.pick_folder().await
                } else if let Some(name) = save_name {
                    dialog.set_file_name(name).save_file().await
                } else {
                    dialog.pick_file().await
                }
            };
            self.files.active_picker = Some(ActivePicker {
                request,
                future: Box::pin(future),
            });
        }
        let Some(picker) = &mut self.files.active_picker else {
            return;
        };
        let waker = std::task::Waker::from(std::sync::Arc::new(PickerWake(ctx.clone())));
        let std::task::Poll::Ready(picked) = picker
            .future
            .as_mut()
            .poll(&mut std::task::Context::from_waker(&waker))
        else {
            // Some dialog backends never wake the task; keep polling at a low rate as a fallback.
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
            return;
        };
        let request = self.files.active_picker.take().unwrap().request;
        // Take the one-shot intent before any early return. A cancelled picker,
        // suffix collision or stale request must never arm a later selection.
        let start_export = matches!(request, ExportWav(_) | ExportStemsFolder)
            && std::mem::take(&mut self.files.export.start_after_pick);
        let Some(mut path) = picked.map(|handle| handle.path().to_owned()) else {
            if matches!(request, OpenFromStart | SetupFromStart) {
                self.layout.show_start = true;
            }
            return;
        };
        let save_name = matches!(
            request,
            FilePicker::SaveProject { .. }
                | FilePicker::CollectProject(_)
                | FilePicker::Diagnostics(_)
                | FilePicker::ExportMidi
                | FilePicker::ExportWav(_)
                | FilePicker::SaveTakeAs
        );

        let mut overwrite = path.exists();
        if save_name {
            let (suffix, accepted): (&str, &[&str]) = match request {
                SaveProject { .. } | CollectProject(_) => (".overdaw.json", &["json"]),
                Diagnostics(_) => (".json", &["json"]),
                ExportMidi => (".mid", &["mid", "midi"]),
                ExportWav(format) => match format {
                    ExportFormat::Wav(_) => (".wav", &["wav"]),
                    ExportFormat::Flac16 | ExportFormat::Flac24 => (".flac", &["flac"]),
                    ExportFormat::Mp3 { .. } => (".mp3", &["mp3"]),
                    ExportFormat::OggVorbis { .. } => (".ogg", &["ogg"]),
                },
                _ => (".wav", &["wav"]),
            };
            // Append (not replace) the extension, so "My.Song" becomes "My.Song.overdaw.json".
            if !extension_is(&path, accepted) {
                let mut name = path.file_name().unwrap_or_default().to_os_string();
                name.push(suffix);
                path.set_file_name(name);
                // Native overwrite consent applies only to the exact name the
                // user picked, never to another path created by adding a suffix.
                // Audio exports can resolve that collision in their own dialog.
                if matches!(request, ExportWav(_)) {
                    overwrite = false;
                } else if path.exists() {
                    self.set_status(
                        format!(
                            "{} already exists. Choose it in the save dialog to replace it.",
                            path.display()
                        ),
                        true,
                        ui_time,
                    );
                    return;
                }
            }
        }
        self.files.last_directory = path.parent().map(Path::to_path_buf);
        // The native save picker confirms replacement when the chosen path exists.
        match request {
            SetupFromStart => {
                self.request_project_action(ProjectAction::NewFromSetup(path), ui_time)
            }
            OpenProject | OpenFromStart => {
                self.request_project_action(ProjectAction::Open(path), ui_time)
            }
            CollectProject(generation) => {
                if generation == self.doc.generation && !self.recording.is_finalizing() {
                    self.finish_save_with_collection(path, overwrite, false, true, ui_time);
                } else {
                    self.set_status(
                        "Project or recording changed; choose Collect All again",
                        true,
                        ui_time,
                    );
                }
            }
            SaveProject { before_action } => {
                self.choose_save_journal(path, overwrite, before_action, ui_time)
            }
            ImportMidi => self.import_midi(&path, ui_time),
            Diagnostics(bytes) => {
                let result =
                    daw_save::check_destination(&self.project, &path, self.doc.path.as_deref())
                        .and_then(|()| write_atomically(&path, &bytes, overwrite));
                match result {
                    Ok(()) => self.set_status("Saved session diagnostics", false, ui_time),
                    Err(err) => {
                        self.set_status(format!("Could not save diagnostics: {err}"), true, ui_time)
                    }
                }
            }
            ExportMidi => {
                let result =
                    daw_save::check_destination(&self.project, &path, self.doc.path.as_deref())
                        .and_then(|()| {
                            export_project_to_midi_bytes(&self.project)
                                .map_err(std::io::Error::other)
                        })
                        .and_then(|bytes| write_atomically(&path, &bytes, overwrite));
                match result {
                    Ok(()) => self.set_status(
                        format!("Exported MIDI to {}", path.display()),
                        false,
                        ui_time,
                    ),
                    Err(err) => {
                        self.set_status(format!("MIDI export failed: {err}"), true, ui_time)
                    }
                }
            }
            ImportMedia if extension_is(&path, &["mid", "midi"]) => {
                self.import_midi(&path, ui_time)
            }
            ReferenceAudio(generation) => self.load_reference(path, generation, ui_time),
            ImportAudio | ImportMedia => self.import_audio(path, ui_time),
            AudioToMidiAudio => {
                self.audio_to_midi.set_file_path(path);
            }
            RelinkAudio(previous) => self.relink_audio(previous, path),
            RelinkFolder {
                generation,
                missing,
            } => {
                if self.files.show_missing_media && generation == self.doc.generation {
                    self.start_folder_relink(path, missing);
                }
            }
            ExportWav(_) | ExportStemsFolder => {
                let export = &mut self.files.export;
                if export.is_running() || !export.open || !export.matches_picker(&request) {
                    return;
                }
                export.existing_mix = export.mode == ExportMode::MasterMix && path.exists();
                export.overwrite_mix = export.existing_mix && overwrite;
                export.destination = Some(path);
                export.approved_stems = None;
                export.state = ExportState::Idle;
                if start_export && (!export.existing_mix || export.overwrite_mix) {
                    self.start_wav_export(false, ctx.clone());
                }
                ctx.request_repaint();
            }
            SaveTakeAs => {
                match daw_save::check_destination(&self.project, &path, self.doc.path.as_deref()) {
                    Ok(()) => self.commit_unsaved_take_to(&path, overwrite, ui_time),
                    Err(err) => {
                        self.set_status(format!("Can't save the take there: {err}"), true, ui_time);
                        false
                    }
                };
            }
            LoadDrumPadSample(track_id, pad) => {
                self.load_drum_pad_sample(track_id, pad, path, ui_time);
            }
            // Decoded through the shared cache: the mount's reference
            // expansion reuses this decode instead of reading the file again.
            LoadSampleAudio(track_id, role) => {
                // Decoded on the media thread (cache hits apply at once), so
                // a long sample never freezes the window.
                self.load_sample_into_sampler(track_id, role, path, ui_time);
            }
            LoadGmSoundFont(track_id, role) => {
                self.load_gm_soundfont(track_id, role, &path, ui_time);
            }
            SampleBrowserFolder => {
                self.samples.add_folder(path.clone());
                self.set_status(
                    format!("Browsing samples in {}", path.display()),
                    false,
                    ui_time,
                );
            }
        }
    }

    pub(crate) fn import_midi(&mut self, path: &Path, ui_time: f64) {
        match import_midi_file(path) {
            Ok(imported) => {
                let requested = imported.tracks.len();
                let before = self.project.clone();
                let tracks = self.project.import_midi(imported);
                if let Some(&first) = tracks.first() {
                    let fallback = assign_midi_instruments(
                        &mut self.project,
                        &tracks,
                        daw_plugins::find_available_soundfont().as_deref(),
                    );
                    if !self.commit_edit(&before, crate::edit::Sync::NONE) {
                        // Rejected (too large to save); the reason is shown.
                        return;
                    }
                    self.selected_track_id = Some(first);
                    self.selected_clip = first_selected_clip(&self.project, Some(first));
                    self.sync_project_to_engine(false, Some(ui_time));
                    self.set_status(
                        format!("Imported {} of {requested} MIDI tracks{}", tracks.len(), if fallback {
                            ". No local SoundFont: using fallback sounds; MIDI programs preserved."
                        } else { "" }),
                        tracks.len() != requested || fallback,
                        ui_time,
                    );
                } else {
                    self.project = before;
                    self.set_status(
                        "No MIDI tracks imported: the file is empty, the track limit was \
                         reached, or the notes or controllers exceed the playback budget.",
                        true,
                        ui_time,
                    );
                }
            }
            Err(err) => self.set_status(format!("MIDI import failed: {err}"), true, ui_time),
        }
    }

    fn draw_export_dialog(&mut self, ctx: &egui::Context) {
        use crate::theme::{self, Button, OnStyle, role};
        let picker_open = self.files.active_picker.is_some() || self.files.picker.is_some();
        let export = &mut self.files.export;
        export.poll_mix_version();
        if !export.open {
            return;
        }
        let mut open = export.open;
        let mut start = None;
        let mut show_folder = false;
        let mut locate_missing = false;
        let running = export.is_running();
        let finding_version = matches!(export.state, ExportState::FindingVersion(_));
        let waiting = picker_open || export.start_after_pick || finding_version;
        let screen = ctx.content_rect().size();
        let short = screen.y < 400.;
        let narrow = screen.x < 480.;
        let height = (screen.y - if short { 8. } else { 28. }).clamp(100., 620.);
        let mut frame = egui::Frame::window(&ctx.global_style());
        if short || narrow {
            frame.inner_margin = egui::Margin::same(8);
        }
        egui::Window::new(crate::theme::window_title("Export Audio"))
            .id(crate::modal_focus::Window::Export.id())
            .frame(frame)
            .anchor(egui::Align2::CENTER_CENTER, [0., 0.])
            .open(&mut open)
            .collapsible(false)
            .default_width(508.)
            .min_width((screen.x - 36.).clamp(200., 424.))
            .default_height(height)
            .min_height(height.min(300.))
            .max_height(height)
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = if short { 3. } else { 6. };
                // Reserve space directly above the pinned primary action for
                // recovery. Otherwise a long summary/settings body can hide
                // the checks needed to proceed, even with no advanced options.
                let pin_mix_recovery = short && !running && !finding_version
                    && export.mode == ExportMode::MasterMix && export.existing_mix
                    && export.destination.is_some()
                    && !matches!(export.state, ExportState::Finished(Err(ExportError::ProtectedDestination)));
                let compact_recovery = pin_mix_recovery && screen.y < 280.;
                let mut body = |ui: &mut egui::Ui| {
                let mut settings_changed = false;
                let missing_audio = export.state.missing_media_error() || export.state.has_gaps();
                // When a filename collides, keep the destination and its
                // recovery controls in view even with Advanced settings open.
                // Short-window body scrolling remains a fallback for tall warnings.
                let details_height = if pin_mix_recovery {
                    (height - 154.).max(32.)
                } else {
                    (ui.available_height() - 196.).max(48.)
                };
                ui.add_enabled_ui(!running && !waiting, |ui| {
                    egui::ScrollArea::new([narrow, !short || pin_mix_recovery])
                        .id_salt(("export_settings", missing_audio))
                        .min_scrolled_height(details_height.min(48.))
                        .max_height(details_height)
                        .show(ui, |ui| {
                            if let ExportState::Finished(Err(ExportError::MissingMedia(missing))) = &export.state {
                                for item in missing {
                                    let path = Path::new(&item.path);
                                    ui.horizontal(|ui| {
                                        if ui.add(Button::new("Locate File…").small()).clicked() {
                                            self.files.picker = Some(FilePicker::RelinkAudio(path.to_owned()));
                                        }
                                        ui.add(egui::Label::new(media_name(path)).truncate()).on_hover_text(item.to_string());
                                    });
                                }
                                ui.separator();
                            }
                            if let ExportState::Finished(Ok(summary)) = &export.state
                                && !summary.omissions.is_empty()
                            {
                                ui.strong(if export.mode == ExportMode::Stems {
                                    "Omissions reported across stems"
                                } else { "Omitted from this render" });
                                for omission in &summary.omissions {
                                    ui.horizontal_wrapped(|ui| {
                                        if let RenderOmission::Audio(item) = omission
                                            && ui.add(Button::new("Locate File…").small()).clicked() {
                                            self.files.picker = Some(FilePicker::RelinkAudio(PathBuf::from(&item.path)));
                                        }
                                        ui.label(omission_label(&self.project, omission));
                                    });
                                }
                            }
                            if missing_audio {
                                locate_missing |= ui.add(Button::new("Review Missing Media…").small()).clicked();
                                if export.state.has_gaps() {
                                    ui.label("Repair sources, then export again. The existing files keep their gaps until you replace them or choose a new destination.");
                                }
                                ui.separator();
                            }
                            export.draw_presets(ui);
                            let advanced = ui.make_persistent_id("export_advanced");
                            let mut expanded = ui.data(|d| d.get_temp::<bool>(advanced).unwrap_or_default());
                            ui.horizontal_wrapped(|ui| {
                                let compact = ui.available_width() < 440.;
                                if compact {
                                    theme::caption(ui, "Range");
                                } else {
                                    theme::caption_fixed(ui, "Range");
                                }
                                settings_changed |= theme::segmented(
                                    ui,
                                    "export_range",
                                    &mut export.config.range,
                                    &[
                                        (ExportRange::FullSong, ExportRange::FullSong.label()),
                                        (ExportRange::LoopRegion, ExportRange::LoopRegion.label()),
                                    ],
                                    theme::Size::Small,
                                );
                                let icon = if expanded { theme::Icon::ChevronUp } else { theme::Icon::ChevronDown };
                                if ui.add(Button::new(if compact { "Advanced" } else { "Advanced settings" }).with_icon(icon)
                                    .toggled(expanded, role::accent(), OnStyle::Tint).small()).clicked() {
                                    expanded = !expanded;
                                    ui.data_mut(|d| d.insert_temp(advanced, expanded));
                                }
                            });
                            if export.mode == ExportMode::Stems {
                                settings_changed |= export.draw_tracks(ui, &self.project);
                            }
                            if !expanded {
                                return;
                            }
                            let mut row =
                                |ui: &mut egui::Ui,
                                 label: &str,
                                 add: &mut dyn FnMut(&mut egui::Ui) -> bool| {
                                    ui.horizontal(|ui| {
                                        theme::caption_fixed(ui, label);
                                        settings_changed |= add(ui);
                                    });
                                };
                            row(ui, "Sample rate", &mut |ui| {
                                crate::theme::segmented(
                                    ui,
                                    "export_rate",
                                    &mut export.config.sample_rate,
                                    &[(44_100, "44.1 kHz"), (48_000, "48 kHz"), (96_000, "96 kHz")],
                                    crate::theme::Size::Small,
                                )
                            });
                            #[derive(Debug, Clone, Copy, PartialEq, Eq)]
                            enum Container {
                                Wav,
                                Flac,
                                Mp3,
                                Ogg,
                            }
                            let prev_ext = export.config.effective_format().extension();
                            let mut container = match export.config.effective_format() {
                                ExportFormat::Wav(_) => Container::Wav,
                                ExportFormat::Flac16 | ExportFormat::Flac24 => Container::Flac,
                                ExportFormat::Mp3 { .. } => Container::Mp3,
                                ExportFormat::OggVorbis { .. } => Container::Ogg,
                            };
                            row(ui, "Container", &mut |ui| {
                                let changed = crate::theme::segmented(
                                    ui,
                                    "export_container",
                                    &mut container,
                                    &[
                                        (Container::Wav, "WAV"),
                                        (Container::Flac, "FLAC"),
                                        (Container::Mp3, "MP3"),
                                        (Container::Ogg, "OGG"),
                                    ],
                                    crate::theme::Size::Small,
                                );
                                if changed {
                                    export.config.container = Some(match container {
                                        Container::Wav => ExportFormat::Wav(export.config.format),
                                        Container::Flac => ExportFormat::Flac16,
                                        Container::Mp3 => ExportFormat::Mp3 { bitrate_kbps: 192 },
                                        Container::Ogg => ExportFormat::OggVorbis { quality: 6 },
                                    });
                                }
                                changed
                            });
                            row(ui, "Format", &mut |ui| match container {
                                Container::Wav => {
                                    let changed = crate::theme::segmented(
                                        ui,
                                        "export_format",
                                        &mut export.config.format,
                                        &[
                                            (WavFormat::Pcm16, WavFormat::Pcm16.label()),
                                            (WavFormat::Pcm24, WavFormat::Pcm24.label()),
                                            (WavFormat::Float32, WavFormat::Float32.label()),
                                        ],
                                        crate::theme::Size::Small,
                                    );
                                    if changed {
                                        export.config.container =
                                            Some(ExportFormat::Wav(export.config.format));
                                    }
                                    changed
                                }
                                Container::Flac => {
                                    let mut bits24 =
                                        export.config.effective_format() == ExportFormat::Flac24;
                                    let changed = crate::theme::segmented(
                                        ui,
                                        "export_flac_depth",
                                        &mut bits24,
                                        &[(false, "16-bit"), (true, "24-bit")],
                                        crate::theme::Size::Small,
                                    );
                                    if changed {
                                        export.config.container = Some(if bits24 {
                                            ExportFormat::Flac24
                                        } else {
                                            ExportFormat::Flac16
                                        });
                                    }
                                    changed
                                }
                                Container::Mp3 => {
                                    let mut kbps = match export.config.effective_format() {
                                        ExportFormat::Mp3 { bitrate_kbps } => bitrate_kbps,
                                        _ => 192,
                                    };
                                    let changed = crate::theme::segmented(
                                        ui,
                                        "export_mp3_bitrate",
                                        &mut kbps,
                                        &[
                                            (128_u16, "128k"),
                                            (192, "192k"),
                                            (256, "256k"),
                                            (320, "320k"),
                                        ],
                                        crate::theme::Size::Small,
                                    );
                                    if changed {
                                        export.config.container =
                                            Some(ExportFormat::Mp3 { bitrate_kbps: kbps });
                                    }
                                    changed
                                }
                                Container::Ogg => {
                                    let mut quality = match export.config.effective_format() {
                                        ExportFormat::OggVorbis { quality } => quality,
                                        _ => 6,
                                    };
                                    let changed = crate::theme::segmented(
                                        ui,
                                        "export_ogg_quality",
                                        &mut quality,
                                        &[
                                            (4_u8, "Q4 (~128k)"),
                                            (6, "Q6 (~192k)"),
                                            (8, "Q8 (~256k)"),
                                        ],
                                        crate::theme::Size::Small,
                                    );
                                    if changed {
                                        export.config.container =
                                            Some(ExportFormat::OggVorbis { quality });
                                    }
                                    changed
                                }
                            });
                            export.refresh_extension(prev_ext);
                            let effective = export.config.effective_format();
                            row(ui, "Dither", &mut |ui| {
                                let dither_applies = matches!(
                                    effective,
                                    ExportFormat::Wav(WavFormat::Pcm16) | ExportFormat::Flac16
                                );
                                ui.add_enabled(
                                    dither_applies,
                                    crate::theme::Switch::new(&mut export.config.dither)
                                        .text("TPDF dither"),
                                )
                                .on_disabled_hover_text(
                                    "Dither applies to 16-bit PCM and 16-bit FLAC exports",
                                )
                                .changed()
                            });
                            egui::CollapsingHeader::new("Tags (Metadata)")
                                .default_open(false)
                                .show(ui, |ui| {
                                    for (label, field) in [
                                        ("Title", &mut export.metadata.title),
                                        ("Artist", &mut export.metadata.artist),
                                        ("Album", &mut export.metadata.album),
                                    ] {
                                        ui.horizontal(|ui| {
                                            crate::theme::caption_fixed(ui, label);
                                            let mut edit = egui::TextEdit::singleline(field)
                                                .desired_width(240.0);
                                            if label == "Title" {
                                                // Blank means "no title tag";
                                                // the project name is only a hint.
                                                edit = edit.hint_text(self.project.name.clone());
                                            }
                                            ui.add(edit);
                                        });
                                    }
                                });
                            row(ui, "Loudness", &mut |ui| {
                                // LUFS targets set normalize_target_lufs; the
                                // -1 dB Peak option sets the peak ceiling field.
                                let mut choice: Option<f32> = export
                                    .config
                                    .normalize_target_lufs
                                    .or(export.config.normalize_peak_ceiling_db);
                                let changed = crate::theme::segmented(
                                    ui,
                                    "export_loudness",
                                    &mut choice,
                                    &[
                                        (None, "Off"),
                                        (Some(-14.0), "-14 LUFS"),
                                        (Some(-16.0), "-16 LUFS"),
                                        (Some(-1.0), "-1 dB Peak"),
                                    ],
                                    crate::theme::Size::Small,
                                );
                                match choice {
                                    None => {
                                        export.config.normalize_target_lufs = None;
                                        export.config.normalize_peak_ceiling_db = None;
                                    }
                                    Some(-1.0) => {
                                        export.config.normalize_target_lufs = None;
                                        export.config.normalize_peak_ceiling_db = Some(-1.0);
                                    }
                                    Some(lufs) => {
                                        export.config.normalize_target_lufs = Some(lufs);
                                        export.config.normalize_peak_ceiling_db = None;
                                    }
                                }
                                changed
                            });
                            if export.mode == ExportMode::Stems {
                                ui.weak(
                                    "Stem exports are not normalized per stem, so the stem sum keeps the mix balance",
                                );
                            }
                            ui.horizontal(|ui| {
                                crate::theme::caption_fixed(ui, "Tail");
                                let slider_resp = ui.add(
                                    crate::theme::Slider::new(
                                        &mut export.config.tail_secs,
                                        0.0..=10.0,
                                    )
                                    .reset(1.5)
                                    .width(180.0)
                                    .label("Export tail"),
                                );
                                let field_resp = crate::theme::value_box_sized(
                                    ui,
                                    egui::vec2(
                                        crate::theme::VALUE_WIDTH,
                                        ui.spacing().interact_size.y,
                                    ),
                                    egui::DragValue::new(&mut export.config.tail_secs)
                                        .range(0.0..=10.0)
                                        .speed(0.03)
                                        .suffix(" s")
                                        .fixed_decimals(1),
                                );
                                settings_changed |= slider_resp.changed() || field_resp.changed();
                            });
                            ui.horizontal(|ui| {
                                crate::theme::caption_fixed(ui, "Auto tail");
                                settings_changed |= ui
                                    .add(
                                        crate::theme::Switch::new(
                                            &mut export.config.auto_plugin_tail,
                                        )
                                        .text("Include instrument and effect tails"),
                                    )
                                    .on_hover_text(
                                        "Allow ringing instruments and effects to finish: count native synth \
                                         releases and active plug-in tails along each route (up to 30 s)",
                                    )
                                    .changed();
                            });
                        });
                });
                if settings_changed && !running {
                    export.state = ExportState::Idle;
                }
                let stems = export.mode == ExportMode::Stems;
                let items = if stems { export.stem_items(&self.project) } else { Vec::new() };
                let empty = stems && items.is_empty();
                export.draw_summary(ui, &self.project, items.len(), compact_recovery);
                if running {
                    export.draw_progress(ui);
                    return None;
                }
                if finding_version {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Finding the next available version…");
                    });
                    return None;
                }

                ui.add_enabled_ui(!waiting, |ui| {
                    let format = export.config.effective_format();
                    let needs_encoder = format.requires_ffmpeg() && !*export.ffmpeg_available.get_or_insert_with(daw_engine::ffmpeg_available);
                    let protected = matches!(export.state, ExportState::Finished(Err(ExportError::ProtectedDestination)));
                    let collision = !protected && if pin_mix_recovery && !stems {
                        export.existing_mix && !export.overwrite_mix
                    } else {
                        export.draw_collisions(ui, items, false)
                    };
                    let warn = ui.visuals().warn_fg_color;
                    if needs_encoder {
                        ui.horizontal(|ui| {
                            ui.colored_label(warn, format!("{} requires FFmpeg.", format.label()));
                            if ui.add(Button::new("Use WAV").small()).clicked() {
                                export.config.container = Some(ExportFormat::Wav(export.config.format));
                                export.refresh_extension(format.extension());
                                export.state = ExportState::Idle;
                            }
                            if ui.add(Button::new("Check again").small()).clicked() {
                                export.ffmpeg_available = None;
                            }
                        });
                    } else if empty {
                        ui.colored_label(warn, "Select at least one track to export.");
                    } else {
                        match &export.state {
                            ExportState::Finished(Ok(summary)) => {
                                let suffix = if stems { " total across stems" } else { "" };
                                ui.horizontal(|ui| {
                                    if summary.omissions.is_empty() {
                                        ui.colored_label(role::PLAY, format!("Exported {:.2} s{suffix}", summary.duration_secs));
                                    } else {
                                        ui.colored_label(warn, format!("Exported with gaps · {:.2} s{suffix}", summary.duration_secs));
                                    }
                                    if export.destination.is_some() {
                                        show_folder = ui.add(Button::new("Show in Folder").small()).clicked();
                                    }
                                });
                                if summary.latency_capped {
                                    ui.colored_label(warn, "A plug-in chain exceeded max latency compensation and played late.");
                                }
                            }
                            ExportState::Finished(Err(ExportError::MissingPluginMedia {track_id, plugin_id, reason})) => {
                                ui.colored_label(warn, omission_label(&self.project, &RenderOmission::Plugin {
                                    track_id: *track_id, plugin_id: plugin_id.clone(), reason: reason.clone()
                                }));
                                ui.label("Review missing media or explicitly allow omitted sources.");
                            }
                            ExportState::Finished(Err(ExportError::MissingMedia(missing))) => {
                                ui.colored_label(warn, format!("Missing audio: {}. Locate files above or leave gaps silent.", missing.len()));
                            }
                            ExportState::Finished(Err(ExportError::DestinationExists)) if collision || export.overwrite_mix || export.approved_stems.is_some() => {}
                            ExportState::Finished(Err(error)) => {
                                let reason = error.to_string();
                                ui.add(egui::Label::new(egui::RichText::new(&reason).color(ui.visuals().error_fg_color)).truncate()).on_hover_text(reason);
                            }
                            ExportState::Idle if !stems && range_is_silent(&self.project, export.config.range.bounds(&self.project)) => {
                                ui.add(egui::Label::new(egui::RichText::new("The file would be silent: nothing plays in this range.").color(warn)).truncate())
                                    .on_hover_text("Check the range, muted or soloed tracks, and the master fader.");
                            }
                            _ => {}
                        }
                    }
                    Some((collision || protected, needs_encoder, empty, protected))
                }).inner
                };
                // Keep actions pinned even if warnings and collision details
                // need more height than a high-zoom viewport can provide.
                let result = if short {
                    let recovery_height = if pin_mix_recovery {
                        theme::Size::Small.height() + ui.spacing().item_spacing.y
                    } else {
                        0.
                    };
                    egui::ScrollArea::vertical()
                        .id_salt("export_body")
                        .min_scrolled_height(32.)
                        .max_height((ui.available_height() - theme::Size::Large.height() - 6. - recovery_height).max(32.))
                        .auto_shrink([false, true])
                        .show(ui, body).inner
                } else {
                    body(ui)
                };
                let Some((mut choose_again, needs_encoder, empty, protected)) = result else { return; };
                ui.add_enabled_ui(!waiting, |ui| {
                    if pin_mix_recovery && !protected && export.mode == ExportMode::MasterMix {
                        // Same widget/consent rules as the regular layout.
                        choose_again = export.draw_collisions(ui, Vec::new(), compact_recovery);
                    }
                    theme::footer(ui, |ui| {
                        // If overwrite was not approved, the primary action
                        // always offers a safe path out, never an implicit replace.
                        let stems = export.mode == ExportMode::Stems;
                        let retry = matches!(export.state, ExportState::Finished(Err(_)));
                        let needs_destination = export.destination.is_none();
                        let replacing = export.overwrite_mix || export.approved_stems.is_some();
                        let label = if choose_again {
                            if stems { "Choose another folder…" } else { "Choose another file…" }
                        } else if needs_destination {
                            "Export…"
                        } else if replacing {
                            "Replace & export"
                        } else if retry {
                            "Retry"
                        } else {
                            "Export"
                        };
                        let disabled = if waiting {
                            Some("Waiting for a destination…")
                        } else if choose_again {
                            None
                        } else if needs_encoder {
                            Some("Install FFmpeg or use WAV")
                        } else if empty {
                            Some("Select at least one track to export")
                        } else {
                            None
                        };
                        if ui.add_enabled(disabled.is_none(), Button::primary(label).large().min_width(110.))
                            .on_disabled_hover_text(disabled.unwrap_or_default())
                            .clicked() {
                            if choose_again || needs_destination {
                                export.start_after_pick = !choose_again;
                                self.files.picker = Some(export.picker());
                            } else {
                                start = Some(false);
                            }
                        }
                        if !choose_again {
                            if export.state.missing_media_error() && !needs_destination
                                && ui.add_enabled(disabled.is_none(), Button::new("Export with silence")
                                    .tooltip("Unavailable media may be omitted; review the gaps before sharing")).clicked()
                            {
                                start = Some(true);
                            }
                            let choose = match (stems, needs_destination) {
                                (true, false) => "Change folder…",
                                (true, true) => "Choose folder…",
                                (false, false) => "Change destination…",
                                (false, true) => "Choose destination…",
                            };
                            if ui.add(Button::new(choose)).clicked() {
                                export.start_after_pick = false;
                                self.files.picker = Some(export.picker());
                            }
                        }
                    });
                });
            });
        export.open = open;
        if !open {
            export.poll_mix_version();
            export.ffmpeg_available = None;
            export.start_after_pick = false;
            export.approved_stems = None;
            export.overwrite_mix = false;
        }
        if show_folder {
            self.show_export_folder(ctx.input(|input| input.time));
        }
        if locate_missing {
            self.files.show_missing_media = true;
            self.files.media_scan = None;
        }
        if let Some(allow_missing_media) = start {
            self.start_wav_export(allow_missing_media, ctx.clone());
        }
    }

    fn draw_missing_media(&mut self, ctx: &egui::Context) {
        if !self.files.show_missing_media {
            self.files.media_scan = None;
            self.files.folder_relink = None;
            return;
        }
        self.poll_folder_relink(ctx);
        let mut references = self
            .project
            .tracks
            .iter()
            .flat_map(|t| t.all_media_paths())
            .map(PathBuf::from)
            .chain(
                daw_engine::sample_refs::project_sample_paths(&self.project)
                    .into_iter()
                    .map(PathBuf::from),
            )
            .collect::<Vec<_>>();
        references.sort_unstable();
        references.dedup();
        if self
            .files
            .media_scan
            .as_ref()
            .is_none_or(|scan| scan.paths != references)
        {
            self.files.media_scan = Some(MediaScan::start(references));
        }
        let Some(scan) = self.files.media_scan.as_mut() else {
            return;
        };
        let mut notice = None;
        if scan.missing.is_none() {
            match scan.result.try_recv() {
                Ok(missing) => scan.missing = Some(missing),
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    notice = Some("Checking project media…");
                    ctx.request_repaint_after(std::time::Duration::from_millis(50));
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    notice = Some("Media check incomplete. Reopen to retry.")
                }
            }
        }
        let paths = scan
            .paths
            .iter()
            .filter(|path| {
                self.audio_cache.cached_failure(path).is_some()
                    || scan
                        .missing
                        .as_ref()
                        .is_some_and(|missing| missing.binary_search(path).is_ok())
            })
            .cloned()
            .collect::<Vec<_>>();
        let scan_complete = scan.missing.is_some();
        let mut open = self.files.show_missing_media;
        egui::Window::new(crate::theme::window_title("Missing Media"))
            .id(crate::modal_focus::Window::MissingMedia.id())
            .open(&mut open)
            .default_width(400.0)
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center())
            .collapsible(false)
            .show(ctx, |ui| {
                if self.draw_folder_relink(ui) {
                    return;
                }
                if !paths.is_empty()
                    && ui
                        .add_enabled(scan_complete, crate::theme::Button::new("Locate Folder…"))
                        .on_hover_text(
                            "Preview exact filename matches in a folder and its subfolders",
                        )
                        .clicked()
                {
                    self.files.picker = Some(FilePicker::RelinkFolder {
                        generation: self.doc.generation,
                        missing: paths.clone(),
                    });
                }
                if let Some(notice) = notice {
                    ui.label(notice);
                } else if paths.is_empty() {
                    ui.label("No missing media found.");
                }
                egui::ScrollArea::vertical()
                    .max_height(300.0)
                    .show(ui, |ui| {
                        for path in paths {
                            ui.horizontal_wrapped(|ui| {
                                if ui
                                    .add(crate::theme::Button::new("Locate File…").small())
                                    .clicked()
                                {
                                    self.files.picker = Some(FilePicker::RelinkAudio(path.clone()));
                                }
                                ui.label(media_name(&path))
                                    .on_hover_text(path.display().to_string());
                            });
                        }
                    });
            });
        self.files.show_missing_media = open;
        if !open {
            self.files.folder_relink = None;
        }
    }

    pub(crate) fn show_export_folder(&mut self, time: f64) {
        // In Stems mode the destination IS the folder; in Master Mix mode it
        // is the exported file, so open its parent.
        let folder = match self.files.export.mode {
            ExportMode::Stems => self.files.export.destination.clone(),
            ExportMode::MasterMix => self
                .files
                .export
                .destination
                .as_deref()
                .and_then(Path::parent)
                .map(Path::to_path_buf),
        };
        if let Some(folder) = folder
            && let Err(err) = open_folder(&folder)
        {
            self.set_status(err.to_string(), true, time);
        }
    }

    fn start_wav_export(&mut self, allow_missing_media: bool, ctx: egui::Context) {
        // A picker callback can arrive after a replacement was requested.
        // Never displace an existing job or race a pending switch.
        if self.files.export.is_running()
            || self.files.pending_action.is_some()
            || self.guard_save_pending()
            || self.files.closing
        {
            return;
        }
        self.flush_midi_learn_gesture();
        let Some(path) = self.files.export.destination.clone() else {
            return;
        };
        // Over-budget (safe-mode) projects refuse to export up front
        // with a clear reason instead of starting a render that would
        // silently truncate loops. The engine export entry points
        // enforce the same budget as a backstop.
        if let Err(err) = self.project.validate_loop_budgets() {
            self.files.export.state =
                ExportState::Finished(Err(ExportError::LoopBudgetExceeded(err.to_string())));
            let ui_time = ctx.input(|i| i.time);
            self.set_status(
                format!(
                    "Export refused: project too large ({err}). \
                     Shorten or delete looped material and retry."
                ),
                true,
                ui_time,
            );
            return;
        }
        let export = &mut self.files.export;
        let stems_mode = export.mode == ExportMode::Stems;
        if !stems_mode
            && let Err(error) = daw_engine::export::validate_export_destination(
                &self.project,
                &path,
                self.doc.path.as_deref(),
            )
        {
            export.overwrite_mix = false;
            export.state = ExportState::Finished(Err(error));
            return;
        }
        let mut stems = Vec::new();
        let mut approved_stems = BTreeSet::new();
        if stems_mode {
            stems = export.stem_items(&self.project);
            // Includes auto-start after folder selection and retries. Send only
            // the approved collisions; late arrivals must still be protected.
            approved_stems = match export.take_stem_approval(&stems) {
                Ok(approved) => approved,
                Err(error) => {
                    export.state = ExportState::Finished(Err(error));
                    return;
                }
            };
            if stems.is_empty() {
                export.state = ExportState::Idle;
                return;
            }
        }
        let overwrite = !stems_mode && export.take_mix_approval(&path);
        if !stems_mode && export.existing_mix && !overwrite {
            export.state = ExportState::Finished(Err(ExportError::DestinationExists));
            return;
        }
        let failures = self.snapshot_all_clap_states_into_project();
        if let Some(message) = crate::clap_sync::snapshot_abort_message(&failures) {
            let ui_time = ctx.input(|i| i.time);
            self.set_status(message, true, ui_time);
            return;
        }
        let project = self.project.clone();
        let origin = self.doc.path.clone();
        let config = self.files.export.config;
        let metadata = self.files.export.metadata.clone();
        self.files.export.bound_generation = self.doc.generation;
        let (tx, rx) = mpsc::channel();
        self.files.export.state = ExportState::Rendering(rx);
        self.files
            .export
            .progress_done
            .store(0, std::sync::atomic::Ordering::Relaxed);
        self.files
            .export
            .progress_total
            .store(0, std::sync::atomic::Ordering::Relaxed);
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.files.export.cancel = std::sync::Arc::clone(&cancel);
        let progress_done = std::sync::Arc::clone(&self.files.export.progress_done);
        let progress_total = std::sync::Arc::clone(&self.files.export.progress_total);
        std::thread::spawn(move || {
            let result = if stems_mode {
                crate::plugin_worker::export_stems(
                    project,
                    stems,
                    origin,
                    config,
                    approved_stems,
                    allow_missing_media,
                    metadata,
                    &cancel,
                    Some((&progress_done, &progress_total)),
                )
            } else {
                crate::plugin_worker::export(
                    project,
                    path,
                    origin,
                    config,
                    overwrite,
                    allow_missing_media,
                    metadata,
                    &cancel,
                    Some((&progress_done, &progress_total)),
                )
            };
            let _ = tx.send(result);
            ctx.request_repaint();
        });
    }
}

pub(crate) fn media_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

/// OS-safe stem filename stem: illegal path characters and control chars
/// become `_`, trailing dots/spaces are trimmed, empty names fall back.
fn stem_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_control() || "<>:\"/\\|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned.trim_end_matches(['.', ' ']);
    if cleaned.is_empty() {
        "Track".to_owned()
    } else {
        cleaned.to_owned()
    }
}

fn open_folder(path: &Path) -> std::io::Result<()> {
    #[cfg(target_os = "windows")]
    let command = "explorer.exe";
    #[cfg(target_os = "macos")]
    let command = "open";
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let command = "xdg-open";
    std::process::Command::new(command)
        .arg(path)
        .spawn()
        .map(|_| ())
}

fn extension_is(path: &Path, extensions: &[&str]) -> bool {
    path.extension().is_some_and(|ext| {
        extensions
            .iter()
            .any(|expected| ext.eq_ignore_ascii_case(expected))
    })
}

/// One-line summary shown when a loaded project needed automatic repairs.
fn repair_warning_message(notes: &[String]) -> String {
    format!(
        "Opened project with {} automatic repairs ({}). Save As to keep the original.",
        notes.len(),
        notes.first().map_or("see log", String::as_str)
    )
}
