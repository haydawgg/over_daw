use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use daw_core::file_io::{paths_refer_to_same_file, write_atomically};
use daw_core::{Project, export_project_to_midi_bytes, import_midi_file};
use daw_engine::{
    AudioBufferCache, ExportConfig, ExportError, ExportFormat, ExportMetadata, ExportRange,
    ExportSummary, WavFormat,
};
use eframe::egui;
use serde::{Deserialize, Serialize};

use crate::{DawApp, empty_project, first_selected_clip};

const AUDIO_EXTENSIONS: &[&str] = &["wav", "flac", "mp3", "ogg"];

#[derive(Debug)]
pub(crate) enum FilePicker {
    OpenProject,
    /// Cancellation should return to the launch choices, not the editor.
    OpenFromStart,
    SaveProject {
        before_action: bool,
    },
    ImportMidi,
    ExportMidi,
    Diagnostics(Vec<u8>),
    ImportAudio,
    ReferenceAudio(u64),
    /// Choose an audio file for the Audio-to-MIDI import panel.
    AudioToMidiAudio,
    ImportMedia,
    RelinkAudio(PathBuf),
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
    Close,
}

#[derive(Default)]
pub(crate) struct FileWorkflow {
    pub picker: Option<FilePicker>,
    pub pending_action: Option<ProjectAction>,
    pub closing: bool,
    pub export: ExportDialog,
    pub recovery: Option<Recovery>,
    pub show_missing_media: bool,
    /// Run Collect All & Save once the pending save picker completes.
    pub collect_after_save: bool,
    /// Second confirmation before discarding parked recordings with the
    /// project's unsaved changes.
    confirm_discard_takes: bool,
    last_directory: Option<PathBuf>,
    action_error: Option<String>,
    active_picker: Option<ActivePicker>,
    /// Project save writing on a background thread.
    saving: Option<PendingSave>,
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

/// A project save whose file write is still running.
struct PendingSave {
    writer: SaveWriter,
    path: PathBuf,
    generation: u64,
    /// The project exactly as written, which becomes the saved baseline.
    snapshot: Project,
    before_action: bool,
}

enum SaveWriter {
    Thread(std::thread::JoinHandle<std::io::Result<()>>),
    /// Written in the foreground (or the thread could not be started).
    Done(std::io::Result<()>),
}

impl SaveWriter {
    fn is_finished(&self) -> bool {
        match self {
            Self::Thread(handle) => handle.is_finished(),
            Self::Done(_) => true,
        }
    }

    fn join(self) -> std::io::Result<()> {
        match self {
            Self::Thread(handle) => handle
                .join()
                .unwrap_or_else(|_| Err(std::io::Error::other("save writer panicked"))),
            Self::Done(result) => result,
        }
    }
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
        self.pending_action.is_some()
            || self.picker.is_some()
            || self.active_picker.is_some()
            || self
                .recovery
                .as_ref()
                .is_some_and(|recovery| recovery.previous.is_some())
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

#[derive(Default)]
pub(crate) struct ExportDialog {
    pub open: bool,
    config: ExportConfig,
    pub(crate) destination: Option<PathBuf>,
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
    /// save/folder picker returns one. Cleared if the picker is cancelled.
    start_after_pick: bool,
}

#[derive(Default)]
pub(crate) enum ExportState {
    #[default]
    Idle,
    Rendering(Receiver<Result<ExportSummary, ExportError>>),
    Finished(Result<ExportSummary, ExportError>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExportPreset {
    Mp3,
    Wav,
    Stems,
}

impl ExportDialog {
    fn draw_presets(&mut self, ui: &mut egui::Ui) -> (ExportFormat, bool) {
        ui.horizontal_wrapped(|ui| {
            for (preset, label) in [
                (ExportPreset::Mp3, "Share MP3"),
                (ExportPreset::Wav, "High-quality WAV"),
                (ExportPreset::Stems, "Separate tracks"),
            ] {
                if ui.button(label).clicked() {
                    self.choose_preset(preset);
                }
            }
        });
        let format = self.config.effective_format();
        ui.weak(format!(
            "{} · {} Hz · {}",
            if self.mode == ExportMode::Stems {
                "Stems"
            } else {
                "Master mix"
            },
            self.config.sample_rate,
            match format {
                ExportFormat::Mp3 { bitrate_kbps } => format!("MP3 {bitrate_kbps} kbps"),
                ExportFormat::Wav(bits) => format!("WAV {}", bits.label()),
                _ => format.label().to_owned(),
            }
        ));
        let encoder_ready = !format.requires_ffmpeg()
            || *self
                .ffmpeg_available
                .get_or_insert_with(daw_engine::ffmpeg_available);
        if !encoder_ready {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                "Install ffmpeg for MP3/OGG or choose WAV.",
            );
        }
        (format, encoder_ready)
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
        let ext = self.config.effective_format().extension();
        project
            .tracks
            .iter()
            .filter(|track| self.stem_selection.contains(&track.id))
            .enumerate()
            .map(|(index, track)| {
                let name = stem_filename(&track.name);
                (
                    track.id,
                    folder.join(format!("{:02} - {name}.{ext}", index + 1)),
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

#[derive(Serialize, Deserialize)]
struct RecoverySnapshot {
    origin: Option<PathBuf>,
    project: Project,
}

pub(crate) struct Recovery {
    path: PathBuf,
    previous: Option<PathBuf>,
    /// Project name and save time of the previous session's snapshot, read
    /// once at discovery so the dialog never re-parses JSON per frame.
    previous_name: Option<String>,
    previous_saved_at: Option<std::time::SystemTime>,
    _session_lock: std::fs::File,
    previous_lock: Option<std::fs::File>,
    next_save: f64,
    /// Background serialize-and-write of the latest snapshot, so a large project never
    /// stalls the UI thread. At most one runs at a time.
    writer: Option<std::thread::JoinHandle<std::io::Result<()>>>,
    /// The project as last written, so an unchanged (but still dirty)
    /// project is not re-serialized every 10 seconds. Cheap: tracks are
    /// shared copy-on-write with the live project.
    last_written: Option<Project>,
}

/// Deletes lock files left by sessions whose snapshot is gone (clean exits, discarded or
/// restored snapshots). A lock another running session still holds is left alone.
fn remove_orphaned_locks(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for path in entries.filter_map(Result::ok).map(|entry| entry.path()) {
        let is_lock = path.extension().is_some_and(|ext| ext == "lock")
            && path
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("session-"));
        if is_lock && !path.with_extension("json").exists() && recovery_lock(&path).is_some() {
            // The handle above was dropped, releasing the lock, before the delete.
            let _ = std::fs::remove_file(&path);
        }
    }
}

fn recovery_lock(snapshot: &Path) -> Option<std::fs::File> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .read(true)
        .open(snapshot.with_extension("lock"))
        .ok()?;
    file.try_lock().ok()?;
    Some(file)
}

/// Formats a snapshot time as `YYYY-MM-DD HH:MM` (UTC) without a date library.
fn format_snapshot_time(at: std::time::SystemTime) -> String {
    let secs = at
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs()) as i64;
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    // Civil-from-days conversion (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!(
        "{year:04}-{m:02}-{d:02} {:02}:{:02}",
        tod / 3_600,
        (tod % 3_600) / 60
    )
}

impl Recovery {
    pub fn discover() -> Option<Self> {
        let dir = crate::app_settings::data_dir()?.join("Recovery");
        std::fs::create_dir_all(&dir).ok()?;
        remove_orphaned_locks(&dir);
        let previous = std::fs::read_dir(&dir)
            .ok()
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter(|entry| {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                name.starts_with("session-") && name.ends_with(".json")
            })
            .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
            .filter_map(|(modified, path)| {
                let lock = recovery_lock(&path)?;
                Some((modified, (path, lock)))
            })
            .max_by_key(|(modified, _)| *modified)
            .map(|(modified, (path, lock))| (modified, path, lock));
        let (previous, previous_lock, previous_saved_at) = match previous {
            Some((modified, path, lock)) => (Some(path), Some(lock), Some(modified)),
            None => (None, None, None),
        };
        // Read the snapshot once, here at discovery, to learn which project it
        // belongs to; the dialog only shows the cached name and timestamp.
        let previous_name = previous.as_deref().and_then(|path| {
            let bytes = std::fs::read(path).ok()?;
            serde_json::from_slice::<RecoverySnapshot>(&bytes)
                .ok()
                .map(|snapshot| snapshot.project.name)
        });
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_nanos();
        let path = dir.join(format!("session-{}-{nonce}.json", std::process::id()));
        let session_lock = recovery_lock(&path)?;
        Some(Self {
            _session_lock: session_lock,
            previous_lock,
            path,
            previous,
            previous_name,
            previous_saved_at,
            next_save: 0.0,
            writer: None,
            last_written: None,
        })
    }

    /// Media files the previous session's snapshot already references
    /// (clip/take paths and sampler/drum-rack samples, relative ones
    /// resolved against the snapshot's origin project folder). Startup
    /// recording recovery uses this to avoid moving a published take out
    /// from underneath the snapshot it is about to offer for restore.
    pub(crate) fn previous_media_paths(&self) -> Vec<PathBuf> {
        let Some(previous) = self.previous.as_deref() else {
            return Vec::new();
        };
        let Ok(bytes) = std::fs::read(previous) else {
            return Vec::new();
        };
        let Ok(snapshot) = serde_json::from_slice::<RecoverySnapshot>(&bytes) else {
            return Vec::new();
        };
        let folder = snapshot
            .origin
            .as_deref()
            .and_then(|origin| origin.parent())
            .map(Path::to_path_buf);
        let mut paths: Vec<PathBuf> = Vec::new();
        let mut push = |reference: &str| {
            let path = Path::new(reference);
            let resolved = if path.is_relative() {
                folder
                    .as_ref()
                    .map_or_else(|| path.to_path_buf(), |folder| folder.join(path))
            } else {
                path.to_path_buf()
            };
            if !paths.contains(&resolved) {
                paths.push(resolved);
            }
        };
        for track in &snapshot.project.tracks {
            for clip in track.media_clips() {
                push(&clip.file_path);
                for take in &clip.takes {
                    push(&take.file_path);
                }
            }
        }
        for sample in daw_engine::sample_refs::project_sample_paths(&snapshot.project) {
            push(&sample);
        }
        paths
    }
}

impl DawApp {
    pub(crate) fn clear_missing_export_error(&mut self) {
        if matches!(
            self.files.export.state,
            ExportState::Finished(Err(ExportError::MissingMedia(_)))
        ) {
            self.files.export.state = ExportState::Idle;
        }
    }

    pub(crate) fn request_project_action(&mut self, action: ProjectAction, ui_time: f64) {
        // An active or parked recording take blocks project replacement
        // even on a clean project — recording sets neither dirty nor gesture.
        if self.doc.dirty
            || self.undo.gesture_in_progress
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
                self.timeline.fit_starter = matches!(starter, crate::demo::Starter::Song);
            }
            ProjectAction::Open(path) => match Project::load_from_file_with_report(&path) {
                Ok((mut project, repair_notes)) => {
                    resolve_project_paths(&mut project, &path);
                    self.doc.remember_recent(&path);
                    self.replace_project(project, Some(path.clone()), false, ui_time);
                    if repair_notes.is_empty() {
                        self.set_status(format!("Opened {}", path.display()), false, ui_time);
                    } else {
                        // The file needed automatic repairs: keep the
                        // original untouched until the user saves, and say
                        // why the project is dirty.
                        self.doc.saved = None;
                        self.doc.dirty = true;
                        self.set_status(repair_warning_message(&repair_notes), true, ui_time);
                    }
                }
                Err(err) => self.set_status(format!("Open failed: {err}"), true, ui_time),
            },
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
        self.doc.generation = self.doc.generation.wrapping_add(1);
        self.files.collect_after_save = false;
        self.clear_recovery();
        self.release_all_live_inputs();
        self.undo.history.clear();
        self.undo.gesture_in_progress = false;
        self.doc.title_draft = None;
        self.project = project;
        crate::recording::normalize_armed_tracks(&mut self.project);
        let _ = self.piano_roll.close_clip();
        self.timeline.reset_project_state();
        self.studio.last_takes.clear();
        self.mixer = Default::default();
        self.doc.path = path;
        self.doc.saved = (!dirty).then(|| self.project.clone());
        self.doc.dirty = dirty;
        self.clear_reference();
        self.audio_cache = AudioBufferCache::default();
        self.stop_sample_preview();
        self.recording.session = None;
        self.clap.editor_slot = None;
        self.files.show_missing_media = false;
        if !self.files.export.is_running() {
            self.files.export = ExportDialog::default();
        } else {
            // The render itself is bound to its origin project (cloned at
            // launch); drop the dialog's destination/overwrite so the new
            // project can't inherit them when the render finishes.
            self.files.export.destination = None;
            self.files.export.overwrite_mix = false;
        }
        self.media_loader.reset();
        self.track_render = None;
        // Transient gesture state belonging to the old project must not
        // leak into the new one (stale `before` snapshots / write targets).
        self.auto_write.discard();
        self.clip_process = None;
        // The old import belongs to the replaced project: cancel it and clear
        // its panel so it cannot block or attach to the new project.
        self.send_command(daw_core::Command::PreviewAudio(None));
        self.audio_to_midi.abandon();
        self.selected_track_id = self.project.tracks.first().map(|track| track.id);
        self.selected_clip = first_selected_clip(&self.project, self.selected_track_id);
        self.bottom_tab = crate::BottomTab::PianoRoll;
        // Mirror the startup rule (see `DawApp::new`): with no clip to edit,
        // focus lands on the Arrangement so its shortcuts own the keys —
        // stale Piano Roll focus would swallow Delete/arrows/Ctrl+Shift+D.
        // A project switch can also land here from the recovery dialog,
        // after the central panel already ran its tab-change focus reset.
        self.focus.editor = if self.selected_clip.is_some() {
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
                    "Relinked {relinked} plug-in(s) to this computer's installed copies \
                     (matched by plug-in ID)"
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
        if let Some(decoded) = self.audio_cache.get_cached(&path).cloned() {
            self.apply_sampler_sample(track_id, role, &path, &decoded, ui_time);
        } else if self.media_loader.request(
            path.clone(),
            crate::media::MediaUse::SamplerSample { track_id, role },
        ) {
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

    /// A pending Save As can change the implicit destination. A guarded
    /// save can even replace the whole document. Resolve these *before*
    /// reading the path or snapshotting anything for the next request.
    fn settle_prior_saves(&mut self, ui_time: f64) -> bool {
        let generation = self.doc.generation;
        // A completed Save As can start another write (Collect All).
        while self.files.saving.is_some() {
            if !self.poll_pending_save(true, ui_time)
                || self.doc.generation != generation
                || self.files.closing
            {
                return false;
            }
        }
        true
    }

    fn guard_save_pending(&self) -> bool {
        self.files
            .saving
            .as_ref()
            .is_some_and(|save| save.before_action && save.generation == self.doc.generation)
    }

    pub(crate) fn save_project_or_pick(&mut self, before_action: bool, ui_time: f64) {
        if self.recording.is_finalizing() {
            self.recording.save_after_finalization = Some(before_action);
            self.set_status("Finalizing recording before saving…", false, ui_time);
            return;
        }
        if !self.settle_prior_saves(ui_time) {
            return;
        }
        self.flush_midi_learn_gesture();
        if let Some(path) = self.doc.path.clone() {
            self.finish_save(path, true, before_action, ui_time);
        } else {
            self.files.picker = Some(FilePicker::SaveProject { before_action });
        }
    }

    /// Saves to a destination chosen in the Save picker. While a stopped
    /// take is finalizing the save waits for it: writing now would store
    /// the project without the recording, report it saved and drop its
    /// recovery snapshot.
    pub(crate) fn save_project_as(
        &mut self,
        path: PathBuf,
        overwrite: bool,
        before_action: bool,
        ui_time: f64,
    ) {
        if self.recording.is_finalizing() {
            self.recording.save_as_after_finalization = Some((path, overwrite, before_action));
            self.set_status("Finalizing recording before saving…", false, ui_time);
            return;
        }
        self.finish_save(path, overwrite, before_action, ui_time);
    }

    pub(crate) fn finish_save(
        &mut self,
        path: PathBuf,
        overwrite: bool,
        before_action: bool,
        ui_time: f64,
    ) {
        // Explicit Save As and recording finalization also enter here.
        if !self.settle_prior_saves(ui_time) {
            return;
        }
        self.flush_midi_learn_gesture();
        let failures = self.snapshot_all_clap_states_into_project();
        if let Some(message) = crate::clap_sync::snapshot_abort_message(&failures) {
            // A plug-in refused to save its state: abort before writing so
            // the project keeps its previous blob, stays dirty, and keeps
            // its recovery snapshot (never silently lose the edits).
            self.set_status(message, true, ui_time);
            return;
        }
        let snapshot = self.project.clone();
        let mut saved = snapshot.clone();
        if let Some(folder) = path.parent().and_then(|dir| std::path::absolute(dir).ok()) {
            relativize_saved_project_paths(&mut saved, &folder);
            for plugin in &mut saved.master_effects {
                if let Ok(relative) = Path::new(&plugin.bundle_path).strip_prefix(&folder) {
                    plugin.bundle_path = relative.to_string_lossy().into_owned();
                }
            }
        }
        self.undo.gesture_in_progress = false;
        let checked = snapshot.clone();
        let destination = path.clone();
        let write = move || {
            check_destination(&checked, &destination, None)
                .and_then(|()| saved.save_to_file_with_overwrite(&destination, overwrite))
        };
        let writer = if self.files.background_saves {
            match std::thread::Builder::new()
                .name("overdaw-save".into())
                .spawn(write)
            {
                Ok(handle) => SaveWriter::Thread(handle),
                Err(err) => SaveWriter::Done(Err(err)),
            }
        } else {
            SaveWriter::Done(write())
        };
        self.files.saving = Some(PendingSave {
            writer,
            path,
            generation: self.doc.generation,
            snapshot,
            before_action,
        });
        if self.files.background_saves {
            self.set_status("Saving…", false, ui_time);
        } else {
            self.poll_pending_save(true, ui_time);
        }
    }

    /// Whether a project save is still being written.
    #[cfg(test)]
    pub(crate) fn save_in_progress(&self) -> bool {
        self.files.saving.is_some()
    }

    /// Completes a finished background save (or waits for it when `block`):
    /// updates the saved baseline and runs whatever waited on the save.
    /// Returns false when a failed write or a guarded action must stop a follow-up save.
    pub(crate) fn poll_pending_save(&mut self, block: bool, ui_time: f64) -> bool {
        let Some(pending) = self
            .files
            .saving
            .take_if(|pending| block || pending.writer.is_finished())
        else {
            return true;
        };
        let PendingSave {
            writer,
            path,
            generation,
            snapshot,
            before_action,
        } = pending;
        let result = writer.join();
        if result.is_ok() {
            self.recording.release_saved_journals(&snapshot);
        }
        // The old write may finish after opening or creating another project.
        // The file belongs to the old project, not the current document.
        if generation != self.doc.generation {
            if let Err(err) = result {
                self.set_status(
                    format!("Save failed for {}: {err}", path.display()),
                    true,
                    ui_time,
                );
            }
            return true;
        }
        match result {
            Ok(()) => {
                self.doc.remember_recent(&path);
                self.doc.path = Some(path.clone());
                // Edits made while the file was being written stay dirty.
                self.doc.dirty = crate::projects_differ_ignoring_runtime(&snapshot, &self.project);
                self.doc.saved = Some(snapshot);
                if !self.doc.dirty {
                    self.clear_recovery();
                }
                self.set_status(format!("Saved {}", path.display()), false, ui_time);
                if before_action && self.doc.dirty && self.files.pending_action.is_some() {
                    self.files.action_error =
                        Some("The project changed during saving. Save the new edits first.".into());
                    return false;
                }
                if before_action && let Some(action) = self.files.pending_action.take() {
                    self.apply_project_action(action, ui_time);
                    return false;
                }
                if self.files.collect_after_save {
                    self.files.collect_after_save = false;
                    self.collect_all_media(ui_time);
                }
                true
            }
            Err(err) => {
                let message = format!("Save failed: {err}");
                if before_action {
                    self.files.action_error = Some(message.clone());
                }
                self.set_status(message, true, ui_time);
                false
            }
        }
    }

    /// Copies every referenced audio file into `<project_dir>/Media/`
    /// (de-duplicated by file name), rewrites the clips to point at the
    /// copies as one undo step, and saves. For an unsaved project the save
    /// picker runs first and the collection follows the save.
    pub(crate) fn collect_all_media(&mut self, ui_time: f64) {
        if !self.settle_prior_saves(ui_time) {
            return;
        }
        let Some(project_path) = self.doc.path.clone() else {
            self.files.collect_after_save = true;
            self.save_project_or_pick(false, ui_time);
            return;
        };
        let Some(project_dir) = project_path.parent().map(Path::to_path_buf) else {
            self.set_status(
                "Project folder is unknown; save the project first",
                true,
                ui_time,
            );
            return;
        };
        let mut sources: Vec<PathBuf> = Vec::new();
        for track in &self.project.tracks {
            for clip in track.media_clips() {
                for reference in std::iter::once(&clip.file_path)
                    .chain(clip.takes.iter().map(|take| &take.file_path))
                {
                    let path = PathBuf::from(reference);
                    if !sources.contains(&path) {
                        sources.push(path);
                    }
                }
            }
        }
        // Sampler / drum rack sample files are project media too.
        for sample in daw_engine::sample_refs::project_sample_paths(&self.project) {
            let path = PathBuf::from(sample);
            if !sources.contains(&path) {
                sources.push(path);
            }
        }
        if sources.is_empty() {
            self.set_status("This project references no audio files", false, ui_time);
            return;
        }
        let (mapping, missing) = match collect_media_files(&project_dir, &sources) {
            Ok(result) => result,
            Err(err) => {
                self.set_status(format!("Collect All failed: {err}"), true, ui_time);
                return;
            }
        };
        if mapping.is_empty() {
            self.set_status(
                "None of the referenced media files exist on disk",
                true,
                ui_time,
            );
            return;
        }
        let before = self.project.clone();
        let rewrite = |reference: &mut String, mapping: &[(PathBuf, PathBuf)]| {
            let path = Path::new(reference.as_str());
            if let Some((_, destination)) = mapping.iter().find(|(source, _)| source == path) {
                *reference = destination.to_string_lossy().into_owned();
            }
        };
        for track in &mut self.project.tracks {
            let track = &mut **track;
            for clip in track.audio_clips.iter_mut().chain(&mut track.frozen) {
                rewrite(&mut clip.file_path, &mapping);
                for take in &mut clip.takes {
                    rewrite(&mut take.file_path, &mapping);
                }
            }
        }
        daw_engine::sample_refs::remap_project_sample_paths(&mut self.project, |reference| {
            mapping
                .iter()
                .find(|(source, _)| source == Path::new(reference))
                .map(|(_, destination)| destination.to_string_lossy().into_owned())
        });
        self.commit_edit(&before, crate::edit::Sync::CLAP);
        self.sync_audio_clips_to_engine();
        // The copy is complete even if the project save is asynchronous.
        // Errors persist in the status bar across the later "Saved" notice.
        if let Some(first) = missing.first() {
            self.set_status(
                format!(
                    "Collected {} media file(s) into Media/, but {} referenced \
                     file(s) are missing (first: {})",
                    mapping.len(),
                    missing.len(),
                    first.display()
                ),
                true,
                ui_time,
            );
        }
        self.finish_save(project_path, true, false, ui_time);
        if missing.is_empty() && !self.doc.dirty {
            self.set_status(
                format!("Collected {} media file(s) into Media/", mapping.len()),
                false,
                ui_time,
            );
        }
    }

    pub(crate) fn poll_file_jobs(&mut self, ctx: &egui::Context, ui_time: f64) {
        let close_requested = ctx.input(|input| input.viewport().close_requested());
        // Closing waits for an in-flight save, so it is judged on the
        // saved state and the write is never cut off by process exit.
        self.poll_pending_save(close_requested, ui_time);
        if close_requested
            && !self.files.closing
            && (self.doc.dirty
                || self.undo.gesture_in_progress
                || self.files.export.is_running()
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
                        Err(err) => Some(format!("Export failed: {err}")),
                    };
                    let missing_media = matches!(result, Err(ExportError::MissingMedia(_)));
                    let latency_capped = matches!(&result, Ok(summary) if summary.latency_capped);
                    let stale_origin = self.files.export.bound_generation != self.doc.generation;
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
                        } else if self.files.export.mode == ExportMode::MasterMix {
                            self.files.export.overwrite_mix = true;
                        }
                        if latency_capped {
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

    pub(super) fn recovery_activity(&self) -> &'static str {
        match self.files.recovery.as_ref() {
            None => "Unavailable",
            Some(r) if r.previous.is_some() => "Review pending",
            Some(r) if r.writer.is_some() => "Writing",
            Some(r) if r.last_written.is_some() => "Snapshot written",
            Some(_) if self.doc.dirty => "Pending",
            Some(_) => "Idle",
        }
    }

    fn poll_recovery(&mut self, ui_time: f64) {
        if let Some(r) = &mut self.files.recovery
            && r.previous.is_none()
        {
            r.previous_lock.take();
        }
        self.write_recovery(ui_time, false);
    }

    /// Starts a recovery snapshot when one is due. The plugin state is captured here (it
    /// needs the UI thread); serializing and writing happen on a worker thread. `wait`
    /// blocks until the file is written.
    ///
    /// Returns whether the snapshot file on disk now holds the *current*
    /// project state: the synchronous worker joined with `Ok(())`, or
    /// `last_written` already matched the live project and its file is
    /// still there. A merely-started (async) or skipped write returns
    /// `false` — callers releasing recording journals rely on this instead
    /// of guessing from the mere existence of some snapshot file. A poll
    /// without `wait` that isn't due returns `false` without touching disk.
    fn write_recovery(&mut self, ui_time: f64, wait: bool) -> bool {
        self.reap_recovery_writer(false, ui_time);
        // A writer may still be running with an older capture. Joined
        // synchronously when forced; otherwise the caller cannot treat
        // the current state as persisted yet.
        let writer_running = self
            .files
            .recovery
            .as_ref()
            .is_some_and(|recovery| recovery.writer.is_some());
        if writer_running {
            if !wait {
                return false;
            }
            if !self.reap_recovery_writer(true, ui_time) {
                return false;
            }
            // The reaped writer may have captured an older project; fall
            // through and write the current state if it differs.
        }
        let Some(recovery) = self.files.recovery.as_mut() else {
            return false;
        };
        // The per-frame poll (`wait == false`) ignores the answer, so it
        // skips the file stat and the project comparison behind it.
        if recovery.previous.is_some() || (!wait && ui_time < recovery.next_save) {
            return wait && self.recovery_snapshot_matches_current();
        }
        if !self.doc.dirty {
            return wait && self.recovery_snapshot_matches_current();
        }
        recovery.next_save = ui_time + 10.0;
        let path = recovery.path.clone();
        self.snapshot_clap_states_into_project();
        let Some(recovery) = self.files.recovery.as_mut() else {
            return false;
        };
        if recovery
            .last_written
            .as_ref()
            .is_some_and(|last| !crate::projects_differ_ignoring_runtime(last, &self.project))
        {
            // Already on disk exactly as captured: confirmed persisted
            // (provided the file is still there).
            return recovery.path.exists();
        }
        recovery.last_written = Some(self.project.clone());
        let mut backup_project = self.project.clone();
        backup_project.sanitize_floats_for_save();
        let backup = RecoverySnapshot {
            origin: self.doc.path.clone(),
            project: backup_project,
        };
        let spawned = std::thread::Builder::new()
            .name("overdaw-recovery".into())
            .spawn(move || {
                if let Some(dir) = path.parent() {
                    std::fs::create_dir_all(dir)?;
                }
                write_atomically(&path, &serde_json::to_vec(&backup)?, true)
            });
        match spawned {
            Ok(handle) => {
                if let Some(recovery) = self.files.recovery.as_mut() {
                    recovery.writer = Some(handle);
                }
                if wait {
                    self.reap_recovery_writer(true, ui_time)
                } else {
                    // Started, but not yet confirmed on disk.
                    false
                }
            }
            Err(err) => {
                // Nothing was written: forget the state so the next tick
                // retries it instead of believing it is protected.
                if let Some(recovery) = self.files.recovery.as_mut() {
                    recovery.last_written = None;
                }
                self.set_status(format!("Recovery snapshot failed: {err}"), true, ui_time);
                false
            }
        }
    }

    /// Whether the recovery snapshot file on disk holds exactly the live
    /// project (`last_written` matches and the file still exists).
    fn recovery_snapshot_matches_current(&self) -> bool {
        let Some(recovery) = self.files.recovery.as_ref() else {
            return false;
        };
        recovery.path.exists()
            && recovery
                .last_written
                .as_ref()
                .is_some_and(|last| !crate::projects_differ_ignoring_runtime(last, &self.project))
    }

    /// Forces a recovery snapshot of the current project now (bypassing
    /// the 10 s poll gate) and waits for it. Used after a recording lands
    /// so its journal/manifest can be released with placement durable.
    ///
    /// Returns whether the current project state is confirmed in the
    /// snapshot file: the synchronous worker wrote it with `Ok(())`, or
    /// `last_written` already matched the live project on disk. Callers
    /// must release transaction records only on `true` — a snapshot file
    /// merely *existing* (written for an older state) proves nothing
    /// about the take that just landed.
    pub(crate) fn write_recovery_now(&mut self, ui_time: f64) -> bool {
        if let Some(recovery) = self.files.recovery.as_mut() {
            recovery.next_save = 0.0;
        }
        self.write_recovery(ui_time, true)
    }

    /// Collects a finished recovery write (or waits for it when `block`), reporting errors.
    /// Returns `false` only when a collected writer failed or panicked;
    /// no-in-flight-writer is `true` (callers that need an in-flight write
    /// confirmed call with `block`, which always collects it).
    fn reap_recovery_writer(&mut self, block: bool, ui_time: f64) -> bool {
        let Some(handle) = self
            .files
            .recovery
            .as_mut()
            .and_then(|recovery| recovery.writer.take_if(|h| block || h.is_finished()))
        else {
            return true;
        };
        let result = handle
            .join()
            .unwrap_or_else(|_| Err(std::io::Error::other("recovery writer panicked")));
        if let Err(err) = result {
            // Retry this state on the next tick instead of assuming it landed.
            if let Some(recovery) = self.files.recovery.as_mut() {
                recovery.last_written = None;
            }
            self.set_status(format!("Recovery snapshot failed: {err}"), true, ui_time);
            false
        } else {
            true
        }
    }

    pub(crate) fn clear_recovery(&mut self) {
        if let Some(recovery) = &mut self.files.recovery {
            // Let an in-flight write land first, or it would re-create the file.
            if let Some(handle) = recovery.writer.take() {
                let _ = handle.join();
            }
            let _ = std::fs::remove_file(&recovery.path);
            recovery.last_written = None;
        }
    }

    pub(crate) fn handle_dropped_files(&mut self, ctx: &egui::Context, ui_time: f64) {
        let paths: Vec<_> = ctx.input_mut(|input| {
            std::mem::take(&mut input.raw.dropped_files)
                .into_iter()
                .map(|file| file.path().to_path_buf())
                .collect()
        });
        if self.files.pending_action.is_some() {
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
        for path in paths {
            if extension_is(&path, AUDIO_EXTENSIONS) {
                if let Some((track, tick)) = target {
                    self.import_audio_at(path, track, tick);
                } else if let Some(tick) = new_track_tick {
                    self.import_audio_new_track(path, tick);
                } else {
                    self.import_audio(path, ui_time);
                }
            } else if extension_is(&path, &["mid", "midi"]) {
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
                ui.label(crate::theme::heading("Discard the unsaved recording too?").size(16.0));
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(
                        "The parked take is the only copy of that performance. \
                         Don't Save will delete it along with the project's unsaved changes.",
                    )
                    .color(crate::theme::palette::TEXT_MUTED),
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
            ui.label(crate::theme::heading("Save changes before closing this project?").size(16.0));
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new("Your edits will be lost if you don't save them.")
                    .color(crate::theme::palette::TEXT_MUTED),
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
                if !self.doc.dirty
                    && !self.undo.gesture_in_progress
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

    fn draw_recovery_dialog(&mut self, ctx: &egui::Context, ui_time: f64) {
        let Some(path) = self
            .files
            .recovery
            .as_ref()
            .and_then(|state| state.previous.clone())
        else {
            return;
        };
        let mut restore = None;
        egui::Modal::new(egui::Id::unique("restore_project")).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.label(crate::theme::heading("Recover your last session?").size(16.0));
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(
                    "OverDAW closed before your latest edits were saved. A recovery copy is available.",
                )
                .color(crate::theme::palette::TEXT_MUTED),
            );
            if let Some(name) = self
                .files
                .recovery
                .as_ref()
                .and_then(|recovery| recovery.previous_name.as_deref())
            {
                ui.label(
                    egui::RichText::new(format!("Project: {name}"))
                        .color(crate::theme::palette::TEXT),
                );
            }
            if let Some(saved_at) = self
                .files
                .recovery
                .as_ref()
                .and_then(|recovery| recovery.previous_saved_at)
            {
                ui.label(
                    egui::RichText::new(format!(
                        "Snapshot saved {}",
                        format_snapshot_time(saved_at)
                    ))
                    .color(crate::theme::palette::TEXT_MUTED),
                );
            }
            ui.add_space(12.0);
            crate::theme::footer(ui, |ui| {
                use crate::theme::Button;
                if ui.add(Button::primary("Recover").min_width(84.0)).clicked() {
                    restore = Some(true);
                }
                if ui.add(Button::danger("Discard")).clicked() {
                    restore = Some(false);
                }
            });
        });
        if let Some(restore) = restore {
            // `recovery.previous` is cleared only once the restore has
            // succeeded (or the user Discards): a failed read must keep
            // the prompt (and the snapshot file) available for retry.
            if restore {
                self.restore_recovery_snapshot(&path, ui_time);
            } else {
                if let Some(recovery) = &mut self.files.recovery {
                    recovery.previous = None;
                }
                let _ = std::fs::remove_file(path);
            }
        }
    }

    /// Applies the recovery dialog's Recover choice for the snapshot at
    /// `path`. On success the dialog closes exactly once: `previous` is
    /// cleared immediately after the project is replaced (before the new
    /// snapshot is written, whose writer refuses to run while a previous
    /// snapshot is still pending) so the modal cannot loop. The old
    /// snapshot file and its lock are released only once the new current
    /// state is confirmed in this session's snapshot file; if that write
    /// fails the old file stays on disk for the next launch and the user
    /// is warned, without the modal reopening.
    fn restore_recovery_snapshot(&mut self, path: &Path, ui_time: f64) {
        let result = std::fs::read(path).and_then(|data| {
            serde_json::from_slice::<RecoverySnapshot>(&data).map_err(std::io::Error::other)
        });
        let snapshot = match result {
            Ok(snapshot) => snapshot,
            Err(err) => {
                self.set_status(
                    format!("Could not read recovery snapshot: {err}"),
                    true,
                    ui_time,
                );
                return;
            }
        };
        if snapshot.project.format_version > daw_core::CURRENT_FORMAT_VERSION {
            self.set_status(
                format!(
                    "Recovery snapshot requires a newer version of OverDAW \
                     (format_version {}, current {})",
                    snapshot.project.format_version,
                    daw_core::CURRENT_FORMAT_VERSION
                ),
                true,
                ui_time,
            );
            return;
        }
        let (sanitized, repair_notes) = snapshot.project.sanitized_with_report();
        // Over-budget snapshots restore too: replace_project
        // lands them in safe mode (editing/saving work,
        // playback preparation is withheld).
        let recovered_with_repairs = !repair_notes.is_empty();
        self.replace_project(sanitized, snapshot.origin, true, ui_time);
        // Clear `previous` *now*: `write_recovery` early-returns while a
        // previous snapshot is pending, and leaving it set would redraw
        // this modal every frame (an infinite loop). The local `path`
        // still names the old file for the cleanup below.
        if let Some(recovery) = &mut self.files.recovery {
            recovery.previous = None;
        }
        // Written synchronously: the old file is only removed once the
        // new snapshot is confirmed to hold the recovered state.
        let persisted = self.write_recovery_now(ui_time);
        if persisted {
            let _ = std::fs::remove_file(path);
            if let Some(recovery) = &mut self.files.recovery {
                recovery.previous_lock.take();
            }
            if recovered_with_repairs {
                self.set_status(repair_warning_message(&repair_notes), true, ui_time);
            } else {
                self.set_status("Recovered unsaved edits", false, ui_time);
            }
        } else {
            self.set_status(
                format!(
                    "Recovered unsaved edits, but the new recovery snapshot could \
                     not be written; the previous snapshot was kept at {}",
                    path.display()
                ),
                true,
                ui_time,
            );
        }
    }

    fn run_file_picker(&mut self, ctx: &egui::Context, frame: &eframe::Frame, ui_time: f64) {
        use FilePicker::*;
        if self.files.active_picker.is_none() {
            let Some(request) = self.files.picker.take() else {
                return;
            };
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
                OpenProject | OpenFromStart => (
                    "Open Project".to_owned(),
                    "OverDAW project",
                    &["json"][..],
                    None,
                ),
                SaveProject { .. } => (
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
            let is_folder = matches!(request, ExportStemsFolder | SampleBrowserFolder);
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
        let Some(mut path) = picked.map(|handle| handle.path().to_owned()) else {
            if matches!(request, OpenFromStart) {
                self.layout.show_start = true;
            }
            if matches!(
                request,
                FilePicker::ExportWav(_) | FilePicker::ExportStemsFolder
            ) {
                self.files.export.start_after_pick = false;
            }
            return;
        };
        let save_name = matches!(
            request,
            FilePicker::SaveProject { .. }
                | FilePicker::Diagnostics(_)
                | FilePicker::ExportMidi
                | FilePicker::ExportWav(_)
                | FilePicker::SaveTakeAs
        );

        let overwrite = path.exists();
        if save_name {
            let (suffix, accepted): (&str, &[&str]) = match request {
                SaveProject { .. } => (".overdaw.json", &["json"]),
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
                // The save dialog only confirmed the name without the extension.
                if path.exists() {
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
            OpenProject | OpenFromStart => {
                self.request_project_action(ProjectAction::Open(path), ui_time)
            }
            SaveProject { before_action } => {
                self.save_project_as(path, overwrite, before_action, ui_time)
            }
            ImportMidi => self.import_midi(&path, ui_time),
            Diagnostics(bytes) => {
                let result = check_destination(&self.project, &path, self.doc.path.as_deref())
                    .and_then(|()| write_atomically(&path, &bytes, overwrite));
                match result {
                    Ok(()) => self.set_status("Saved session diagnostics", false, ui_time),
                    Err(err) => {
                        self.set_status(format!("Could not save diagnostics: {err}"), true, ui_time)
                    }
                }
            }
            ExportMidi => {
                let result = check_destination(&self.project, &path, self.doc.path.as_deref())
                    .and_then(|()| {
                        export_project_to_midi_bytes(&self.project).map_err(std::io::Error::other)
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
            ExportWav(_) => {
                self.files.export.destination = Some(path);
                self.files.export.overwrite_mix = overwrite;
                self.files.export.approved_stems = None;
                self.files.export.state = ExportState::Idle;
            }
            SaveTakeAs => {
                match check_destination(&self.project, &path, self.doc.path.as_deref()) {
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
            ExportStemsFolder => {
                self.files.export.destination = Some(path);
                // Safe default: never overwrite existing stems unless the
                // user confirms after seeing the collision count.
                self.files.export.overwrite_mix = false;
                self.files.export.approved_stems = None;
                self.files.export.state = ExportState::Idle;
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
                    if !self.commit_edit(&before, crate::edit::Sync::NONE) {
                        // Rejected (too large to save); the reason is shown.
                        return;
                    }
                    self.selected_track_id = Some(first);
                    self.selected_clip = first_selected_clip(&self.project, Some(first));
                    self.sync_project_to_engine(false, Some(ui_time));
                    self.set_status(
                        format!("Imported {} of {requested} MIDI tracks", tracks.len()),
                        tracks.len() != requested,
                        ui_time,
                    );
                } else {
                    self.project = before;
                    self.set_status(
                        "No MIDI tracks imported: the file is empty, the track limit was \
                         reached, or the notes would make the project too large to save.",
                        true,
                        ui_time,
                    );
                }
            }
            Err(err) => self.set_status(format!("MIDI import failed: {err}"), true, ui_time),
        }
    }

    fn draw_export_dialog(&mut self, ctx: &egui::Context) {
        let export = &mut self.files.export;
        if !export.open {
            return;
        }
        let mut open = export.open;
        let mut start = None;
        let mut show_folder = false;
        let running = export.is_running();
        egui::Window::new("Export Audio")
            .id(crate::modal_focus::Window::Export.id())
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .open(&mut open)
            .collapsible(false)
            .default_width(410.0)
            .default_height(610.0)
            .min_height(340.0)
            .max_height((ctx.content_rect().height() - 80.0).max(320.0))
            .show(ctx, |ui| {
                let mut settings_changed = false;
                ui.add_enabled_ui(!running, |ui| {
                    let (format,encoder_ready)=export.draw_presets(ui);
                    ui.horizontal(|ui| {
                        let stems_mode = export.mode == ExportMode::Stems;
                        // Secondary: the footer's Export button is the one primary
                        // action and asks for a destination itself when needed.
                        let choose = crate::theme::Button::new(
                            match (stems_mode, export.destination.is_some()) {
                                (true, true) => "Change folder…",
                                (true, false) => "Choose folder…",
                                (false, true) => "Change destination…",
                                (false, false) => "Choose destination…",
                            },
                        );
                        if ui.add(choose).clicked() {
                            export.start_after_pick = false;
                            self.files.picker = Some(if stems_mode {
                                FilePicker::ExportStemsFolder
                            } else {
                                FilePicker::ExportWav(export.config.effective_format())
                            });
                        }
                    });
                    if let Some(path) = &export.destination {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(path.display().to_string()).size(12.0),
                            )
                            .truncate(),
                        ).on_hover_text(path.display().to_string());
                    }

                    // Keep the destination, duration and action visible as settings grow.
                    let reserve = match &export.state {
                        ExportState::Idle => 80.0,
                        ExportState::Finished(Err(_)) => 200.0,
                        _ => 144.0,
                    };
                    egui::ScrollArea::vertical()
                        .id_salt("export_settings")
                        .max_height((ui.available_height() - reserve).max(100.0))
                        .show(ui, |ui| {
                            let mut stems_changed = false;
                            let mut row =
                                |ui: &mut egui::Ui,
                                 label: &str,
                                 add: &mut dyn FnMut(&mut egui::Ui) -> bool| {
                                    ui.horizontal(|ui| {
                                        crate::theme::caption_fixed(ui, label);
                                        settings_changed |= add(ui);
                                    });
                                };
                            row(ui, "Range", &mut |ui| {
                                crate::theme::segmented(
                                    ui,
                                    "export_range",
                                    &mut export.config.range,
                                    &[
                                        (ExportRange::FullSong, ExportRange::FullSong.label()),
                                        (ExportRange::LoopRegion, ExportRange::LoopRegion.label()),
                                    ],
                                    crate::theme::Size::Small,
                                )
                            });
                            if export.mode == ExportMode::Stems {
                                if !export.stem_selection_initialized {
                                    export.stem_selection = self
                                        .project
                                        .tracks
                                        .iter()
                                        .filter(|t| !t.is_return())
                                        .map(|t| t.id)
                                        .collect();
                                    export.stem_selection_initialized = true;
                                }
                                if ui
                                    .checkbox(&mut export.include_returns, "Include return tracks")
                                    .changed()
                                    && !export.include_returns
                                {
                                    // Unchecking drops any selected returns
                                    // from the stem list immediately.
                                    let return_ids: std::collections::HashSet<u64> = self
                                        .project
                                        .tracks
                                        .iter()
                                        .filter(|t| t.is_return())
                                        .map(|t| t.id)
                                        .collect();
                                    export.stem_selection.retain(|id| !return_ids.contains(id));
                                }
                                for track in &self.project.tracks {
                                    let enabled = !track.is_return() || export.include_returns;
                                    let mut checked = export.stem_selection.contains(&track.id);
                                    let resp = ui.add_enabled(
                                        enabled,
                                        egui::Checkbox::new(&mut checked, &track.name),
                                    );
                                    if resp.changed() {
                                        if checked {
                                            export.stem_selection.insert(track.id);
                                        } else {
                                            export.stem_selection.remove(&track.id);
                                        }
                                        stems_changed = true;
                                    }
                                }
                                let items = export.stem_items(&self.project);
                                for (_, path) in items.iter().take(6) {
                                    ui.weak(media_name(path));
                                }
                                if items.len() > 6 {
                                    ui.weak(format!("… and {} more", items.len() - 6));
                                }
                                let existing = if export.destination.is_some() {
                                    existing_stems(&items)
                                } else {
                                    BTreeSet::new()
                                };
                                let collisions = existing.len();
                                if collisions == 0 || export.approved_stems.as_ref().is_some_and(|a| a.items != items || a.existing != existing) {
                                    export.approved_stems = None;
                                }
                                if collisions > 0 {
                                    ui.label(format!(
                                        "{collisions} of {} stem file(s) already exist",
                                        items.len()
                                    ));
                                    let mut approved = export.approved_stems.is_some();
                                    if ui.checkbox(&mut approved, "Overwrite existing stem files").changed() {
                                        export.approved_stems = approved.then_some(StemApproval { items, existing });
                                    }
                                }
                            }
                            let advanced = ui.make_persistent_id("export_advanced");
                            let mut expanded = ui.data(|d| d.get_temp::<bool>(advanced).unwrap_or_default());
                            ui.toggle_value(&mut expanded, "Advanced settings");
                            ui.data_mut(|d| d.insert_temp(advanced, expanded));
                            if !expanded {
                                settings_changed |= stems_changed;
                                return;
                            }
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
                            // Only an actual extension change renames the
                            // destination and resets overwrite consent (in
                            // both modes); bit-depth/bitrate tweaks that keep
                            // the extension must not silently drop consent.
                            let next_ext = export.config.effective_format().extension();
                            if prev_ext != next_ext {
                                if export.mode == ExportMode::MasterMix
                                    && let Some(path) = &mut export.destination
                                {
                                    path.set_extension(next_ext);
                                }
                                export.overwrite_mix = false;
                                export.approved_stems = None;
                            }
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
                            settings_changed |= stems_changed;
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
                                crate::theme::caption_fixed(ui, "Plugin tail");
                                settings_changed |= ui
                                    .add(
                                        crate::theme::Switch::new(
                                            &mut export.config.auto_plugin_tail,
                                        )
                                        .text("Extend for plug-in tails"),
                                    )
                                    .on_hover_text(
                                        "Extend the export to at least the longest tail reported \
                                         by active plug-ins (capped at 30 s)",
                                    )
                                    .changed();
                            });
                        });
                    let (start_tick, end_tick) = export.config.range.bounds(&self.project);
                    let meter = self.project.signature_map();
                    let rate = export.config.sample_rate;
                    let tempo = self.project.tempo_map();
                    let frames = tempo
                        .tick_to_sample(end_tick, rate)
                        .saturating_sub(tempo.tick_to_sample(start_tick, rate));
                    let minimum = if export.config.auto_plugin_tail { "at least " } else { "" };
                    ui.label(format!(
                        "{} to {} · {minimum}{:.2} s including tail",
                        meter.position(start_tick),
                        meter.position(end_tick),
                        frames as f64 / f64::from(rate)
                            + f64::from(export.config.tail_secs)
                    ));
                    ui.add_space(8.0);
                    crate::theme::footer(ui, |ui| {
                        let has_tracks = export.mode == ExportMode::MasterMix
                            || !export.stem_selection.is_empty();
                        let needs_destination = export.destination.is_none();
                        let waiting = export.start_after_pick && needs_destination;
                        let label = if needs_destination { "Export…" } else { "Export" };
                        if ui
                            .add_enabled(
                                has_tracks && !waiting && encoder_ready && format == export.config.effective_format(),
                                crate::theme::Button::primary(label)
                                    .large()
                                    .min_width(110.0)
                                    .tooltip(if needs_destination {
                                        "Choose where to save, then export"
                                    } else {
                                        "Render with these settings"
                                    }),
                            )
                            .on_disabled_hover_text(if waiting {
                                "Waiting for a destination…"
                            } else {
                                "Select at least one track to export"
                            })
                            .clicked()
                        {
                            if needs_destination {
                                export.start_after_pick = true;
                                self.files.picker = Some(if export.mode == ExportMode::Stems {
                                    FilePicker::ExportStemsFolder
                                } else {
                                    FilePicker::ExportWav(export.config.effective_format())
                                });
                            } else {
                                start = Some(false);
                            }
                        }
                    });
                });
                if settings_changed {
                    export.state = ExportState::Idle;
                }
                if export.start_after_pick && export.destination.is_some() && !running {
                    export.start_after_pick = false;
                    start = Some(false);
                }
                match &export.state {
                    ExportState::Idle => {}
                    ExportState::Rendering(_) => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Rendering audio…");
                            if ui
                                .add(
                                    crate::theme::Button::new("Cancel")
                                        .small()
                                        .tooltip("Stop the export; nothing is written"),
                                )
                                .clicked()
                            {
                                export
                                    .cancel
                                    .store(true, std::sync::atomic::Ordering::Relaxed);
                            }
                        });
                        let total = export
                            .progress_total
                            .load(std::sync::atomic::Ordering::Relaxed);
                        if total > 0 {
                            let done = export
                                .progress_done
                                .load(std::sync::atomic::Ordering::Relaxed);
                            crate::theme::linear_progress(ui, done as f32 / total as f32);
                        }
                    }
                    ExportState::Finished(Ok(summary)) => {
                        let suffix = if export.mode == ExportMode::Stems { " total across stems" } else { "" };
                        ui.label(format!("Exported {:.2} s{suffix}", summary.duration_secs));
                        if export.destination.is_some() {
                            show_folder = ui
                                .add(crate::theme::Button::new("Show in Folder").small())
                                .clicked();
                        }
                    }
                    ExportState::Finished(Err(ExportError::MissingMedia(missing))) => {
                        ui.colored_label(
                            ui.visuals().error_fg_color,
                            "Some source audio is missing",
                        );
                        egui::ScrollArea::vertical()
                            .max_height((ui.available_height() - 50.0).clamp(48.0, 160.0))
                            .show(ui, |ui| {
                                for item in missing {
                                    ui.horizontal_wrapped(|ui| {
                                        if ui
                                            .add(
                                                crate::theme::Button::new("Locate File…")
                                                    .small(),
                                            )
                                            .clicked()
                                        {
                                            self.files.picker =
                                                Some(FilePicker::RelinkAudio(
                                                    PathBuf::from(&item.path),
                                                ));
                                        }
                                        ui.label(media_name(Path::new(&item.path)))
                                            .on_hover_text(item.to_string());
                                    });
                                }
                            });
                        if ui
                            .add(
                                crate::theme::Button::new(
                                    "Export Anyway (Missing Audio Silent)",
                                )
                                .small(),
                            )
                            .clicked()
                        {
                            start = Some(true);
                        }
                    }
                    ExportState::Finished(Err(err)) => {
                        ui.colored_label(ui.visuals().error_fg_color, err.to_string());
                    }
                }
            });
        export.open = open;
        if !open {
            export.ffmpeg_available = None;
            export.start_after_pick = false;
            export.approved_stems = None;
        }
        if show_folder {
            // Stems mode: destination IS the folder; Master Mix: its parent.
            self.show_export_folder(ctx.input(|input| input.time));
        }
        if let Some(allow_missing_media) = start {
            self.start_wav_export(allow_missing_media, ctx.clone());
        }
    }

    fn draw_missing_media(&mut self, ctx: &egui::Context) {
        if !self.files.show_missing_media {
            return;
        }
        let mut paths = self
            .project
            .tracks
            .iter()
            .flat_map(|t| t.media_clips())
            .map(|clip| PathBuf::from(&clip.file_path))
            .filter(|path| self.audio_cache.cached_failure(path).is_some())
            .collect::<Vec<_>>();
        // Sampler / drum rack references are project media too; a failed
        // expansion records the same decode error.
        for sample in daw_engine::sample_refs::project_sample_paths(&self.project) {
            let path = PathBuf::from(sample);
            if self.audio_cache.cached_failure(&path).is_some() {
                paths.push(path);
            }
        }
        paths.sort_unstable();
        paths.dedup();
        egui::Window::new("Missing Media")
            .id(crate::modal_focus::Window::MissingMedia.id())
            .open(&mut self.files.show_missing_media)
            .default_width(400.0)
            .collapsible(false)
            .show(ctx, |ui| {
                if paths.is_empty() {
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
        self.flush_midi_learn_gesture();
        let Some(path) = self.files.export.destination.clone() else {
            return;
        };
        // Over-budget (safe-mode) projects refuse to export up front
        // with a clear reason instead of starting a render that would
        // silently truncate loops. The engine export entry points
        // enforce the same budget as a backstop.
        if let Err(err) = self.project.validate_loop_budgets() {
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
        let overwrite = export.overwrite_mix;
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

/// Copies each existing source into `<project_dir>/Media/`, de-duplicating
/// by file name (`kick.wav`, then `kick (2).wav`, …). Sources already inside
/// Media map to themselves. Returns the `(source, destination)` pairs in
/// input order plus every source that does not exist on disk, so the
/// caller can warn instead of reporting a clean collection while
/// references still point at missing files. Copies are staged beside the
/// destination and published by rename ([`daw_core::file_io::AtomicFile`]),
/// never written directly to the destination path.
#[allow(clippy::type_complexity)]
fn collect_media_files(
    project_dir: &Path,
    sources: &[PathBuf],
) -> std::io::Result<(Vec<(PathBuf, PathBuf)>, Vec<PathBuf>)> {
    let media_dir = project_dir.join("Media");
    std::fs::create_dir_all(&media_dir)?;
    let media_absolute = std::path::absolute(&media_dir)?;
    let mut mapping: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut missing: Vec<PathBuf> = Vec::new();
    let mut used_names: std::collections::HashSet<String> = std::collections::HashSet::new();
    // Reserve local references before publishing *any* copy. Otherwise an
    // external kick.wav can silently "repair" a missing Media/kick.wav
    // with unrelated audio, even before the missing source is inspected.
    for source in sources {
        if let Some(name) = source.file_name()
            && std::path::absolute(source)?.parent() == Some(media_absolute.as_path())
        {
            used_names.insert(name.to_string_lossy().to_lowercase());
        }
    }
    for source in sources {
        if mapping.iter().any(|(existing, _)| existing == source) {
            continue;
        }
        if !source.is_file() {
            if !missing.contains(source) {
                missing.push(source.clone());
            }
            continue;
        }
        let Some(file_name) = source
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
        else {
            continue;
        };
        // Already collected: keep the path as-is.
        if std::path::absolute(source)?.parent() == Some(media_absolute.as_path()) {
            mapping.push((source.clone(), source.clone()));
            continue;
        }
        let (stem, ext) = match file_name.rfind('.') {
            Some(dot) if dot > 0 => (&file_name[..dot], &file_name[dot..]),
            _ => (file_name.as_str(), ""),
        };
        let mut candidate = file_name.clone();
        let mut suffix = 2_u32;
        loop {
            let destination = media_dir.join(&candidate);
            let same_file = destination.is_file()
                && daw_core::file_io::paths_refer_to_same_file(&destination, source)?;
            let taken = used_names.contains(&candidate.to_lowercase())
                || (destination.exists() && !same_file);
            if !taken {
                break;
            }
            candidate = format!("{stem} ({suffix}){ext}");
            suffix += 1;
        }
        used_names.insert(candidate.to_lowercase());
        let destination = media_dir.join(&candidate);
        let same_file = destination.is_file()
            && daw_core::file_io::paths_refer_to_same_file(&destination, source)?;
        if !same_file {
            // Stage beside the destination and publish by rename, so an
            // interrupted copy never leaves a truncated media file that
            // looks collected (and a racing destination is never clobbered).
            let mut staged = daw_core::file_io::AtomicFile::create(&destination)?;
            let mut input = std::fs::File::open(source)?;
            std::io::copy(&mut input, staged.file_mut())?;
            staged.commit(false)?;
        }
        mapping.push((source.clone(), destination));
    }
    Ok((mapping, missing))
}

/// One-line summary shown when a loaded project needed automatic repairs.
fn repair_warning_message(notes: &[String]) -> String {
    format!(
        "Opened project with {} automatic repairs ({}). Save As to keep the original.",
        notes.len(),
        notes.first().map_or("see log", String::as_str)
    )
}

/// Whether any path on `track` would actually be rewritten by
/// relativizing against `folder` (read-only check, so untouched
/// `Shared<Track>`s are never COW-cloned on save).
fn track_needs_path_rewrite(track: &daw_core::Track, folder: &Path) -> bool {
    let under_folder = |path: &str| Path::new(path).strip_prefix(folder).is_ok();
    track
        .audio_clips
        .iter()
        .chain(track.frozen.iter())
        .any(|clip| {
            under_folder(&clip.file_path)
                || clip.takes.iter().any(|take| under_folder(&take.file_path))
        })
        || track
            .clap_instrument
            .iter()
            .chain(&track.clap_effects)
            .any(|plugin| under_folder(&plugin.bundle_path))
}

/// Rewrites absolute-under-`folder` paths on `track` to folder-relative
/// ones. Caller must have confirmed a rewrite is needed (see
/// [`track_needs_path_rewrite`]) so `Shared<Track>` COW clones stay rare.
fn relativize_track_paths(track: &mut daw_core::Track, folder: &Path) {
    fn relativize(reference: &mut String, folder: &Path) {
        if let Ok(relative) = Path::new(&*reference).strip_prefix(folder) {
            *reference = relative.to_string_lossy().into_owned();
        }
    }
    for clip in track.audio_clips.iter_mut().chain(&mut track.frozen) {
        relativize(&mut clip.file_path, folder);
        for take in &mut clip.takes {
            relativize(&mut take.file_path, folder);
        }
    }
    for plugin in track
        .clap_instrument
        .iter_mut()
        .chain(&mut track.clap_effects)
    {
        relativize(&mut plugin.bundle_path, folder);
    }
}

/// Relativizes every track path in `saved` that points under `folder`,
/// skipping the `Shared<Track>` COW clone for tracks with nothing to
/// rewrite (the common case when paths are already relative).
fn relativize_saved_project_paths(saved: &mut Project, folder: &Path) {
    for track in &mut saved.tracks {
        if track_needs_path_rewrite(track, folder) {
            let track = &mut **track;
            relativize_track_paths(track, folder);
        }
    }
    // Sampler / drum rack sample references live inside plug-in state blobs.
    daw_engine::sample_refs::remap_project_sample_paths(saved, |reference| {
        Path::new(reference)
            .strip_prefix(folder)
            .ok()
            .map(|relative| relative.to_string_lossy().into_owned())
    });
}

fn resolve_project_paths(project: &mut Project, path: &Path) {
    let folder = path.parent().unwrap_or_else(|| Path::new("."));
    let resolved = |reference: &str| -> Option<String> {
        let relative = Path::new(reference);
        if !relative.is_relative() || daw_engine::clap_host::is_builtin_bundle(relative) {
            return None;
        }
        let from_project = folder.join(relative);
        let source = if from_project.exists() || !relative.exists() {
            from_project.as_path()
        } else {
            relative
        };
        std::path::absolute(source)
            .ok()
            .map(|absolute| absolute.to_string_lossy().into_owned())
    };
    let resolve = |reference: &mut String| {
        if let Some(absolute) = resolved(reference) {
            *reference = absolute;
        }
    };
    for track in &mut project.tracks {
        let track = &mut **track;
        for clip in track.audio_clips.iter_mut().chain(&mut track.frozen) {
            resolve(&mut clip.file_path);
            for take in &mut clip.takes {
                resolve(&mut take.file_path);
            }
        }
        for plugin in track
            .clap_instrument
            .iter_mut()
            .chain(track.clap_effects.iter_mut())
        {
            resolve(&mut plugin.bundle_path);
        }
    }
    for plugin in &mut project.master_effects {
        resolve(&mut plugin.bundle_path);
    }
    // Sampler / drum rack sample references are saved relative to the
    // project folder; resolve them just like audio clips.
    daw_engine::sample_refs::remap_project_sample_paths(project, resolved);
}

pub(crate) fn check_destination(
    project: &Project,
    destination: &Path,
    project_path: Option<&Path>,
) -> std::io::Result<()> {
    // Sampler / drum rack (and GM soundfont) sample files are project
    // media too: overwriting one would corrupt the instrument that
    // references it, exactly like overwriting a clip.
    let sample_paths = daw_engine::sample_refs::project_sample_paths(project);
    let inputs = project_path
        .into_iter()
        .chain(sample_paths.iter().map(|path| Path::new(path.as_str())))
        .chain(project.tracks.iter().flat_map(|track| {
            track.all_media_paths().map(Path::new).chain(
                track
                    .clap_instrument
                    .iter()
                    .chain(track.clap_effects.iter())
                    .map(|plugin| Path::new(&plugin.bundle_path))
                    .filter(|path| !daw_engine::clap_host::is_builtin_bundle(path)),
            )
        }))
        .chain(
            project
                .master_effects
                .iter()
                .map(|plugin| Path::new(&plugin.bundle_path))
                .filter(|path| !daw_engine::clap_host::is_builtin_bundle(path)),
        );
    for input in inputs {
        if paths_refer_to_same_file(destination, input)? {
            return Err(std::io::Error::other(
                "the chosen file is used by the current project",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn record_starter_respects_tested_input() {
        let mut app = DawApp::new();
        app.recording.input_channel_map = daw_engine::InputChannelMap::Mono(1);
        app.apply_project_action(ProjectAction::Starter(crate::demo::Starter::Record), 0.);
        let t = app.project.tracks.iter().find(|t| t.armed).unwrap();
        assert_eq!(t.input_source, daw_core::TrackInputSource::AudioMono(1));
        assert!(!t.monitor_input);
    }
    use super::*;

    #[test]
    fn snapshot_times_format_as_utc_dates() {
        let epoch = std::time::UNIX_EPOCH;
        assert_eq!(format_snapshot_time(epoch), "1970-01-01 00:00");
        assert_eq!(
            format_snapshot_time(epoch + std::time::Duration::from_secs(1_700_000_000)),
            "2023-11-14 22:13"
        );
    }

    #[test]
    fn collect_all_reserves_missing_references_and_warns_after_background_save() {
        for external_first in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let folder = dir.path().join("song");
            let project_path = folder.join("project.overdaw.json");
            let missing = folder.join("Media").join("kick.wav");
            let external = dir.path().join("kick.wav");
            std::fs::write(&external, b"different kick").unwrap();
            let mut app = DawApp::new();
            app.files.background_saves = true;
            app.doc.path = Some(project_path.clone());
            let track = app.project.tracks[0].id;
            let mut sources = [&external, &missing];
            if !external_first {
                sources.reverse();
            }
            for (index, source) in sources.into_iter().enumerate() {
                app.project
                    .add_audio_clip(
                        track,
                        "Kick",
                        source.to_string_lossy(),
                        index as u64 * 960,
                        960,
                    )
                    .unwrap();
            }
            app.collect_all_media(0.0);
            app.poll_pending_save(true, 0.1);
            assert!(!missing.exists());
            assert_eq!(
                std::fs::read(folder.join("Media").join("kick (2).wav")).unwrap(),
                b"different kick"
            );
            let saved = Project::load_from_file(&project_path).unwrap();
            let clips = &saved.track(track).unwrap().audio_clips;
            assert_ne!(clips[0].file_path, clips[1].file_path);
            assert!(
                app.status_messages_for_test()
                    .iter()
                    .any(|msg| msg.contains("are missing") && msg.contains("kick.wav"))
            );
        }
    }

    #[test]
    fn collect_media_copies_and_deduplicates_basenames() {
        let root = std::env::temp_dir().join(format!(
            "overdaw-collect-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let dir_a = root.join("a");
        let dir_b = root.join("b");
        let project_dir = root.join("proj");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        let kick_a = dir_a.join("kick.wav");
        let kick_b = dir_b.join("kick.wav");
        let snare = dir_a.join("snare.wav");
        std::fs::write(&kick_a, b"one").unwrap();
        std::fs::write(&kick_b, b"two").unwrap();
        std::fs::write(&snare, b"snare").unwrap();

        let (mapping, missing) = collect_media_files(
            &project_dir,
            &[
                kick_a.clone(),
                kick_b.clone(),
                snare.clone(),
                kick_a.clone(),           // duplicate source deduped
                root.join("missing.wav"), // missing source reported, not skipped silently
            ],
        )
        .unwrap();
        assert_eq!(missing, vec![root.join("missing.wav")]);
        assert_eq!(mapping.len(), 3);
        let mut names: Vec<String> = mapping
            .iter()
            .map(|(_, dest)| dest.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, vec!["kick (2).wav", "kick.wav", "snare.wav"]);
        assert_eq!(std::fs::read(&mapping[0].1).unwrap(), b"one");
        assert_eq!(std::fs::read(&mapping[1].1).unwrap(), b"two");

        // A second run over the collected file maps it to itself.
        let (again, again_missing) =
            collect_media_files(&project_dir, &[mapping[0].1.clone()]).unwrap();
        assert_eq!(again, vec![(mapping[0].1.clone(), mapping[0].1.clone())]);
        assert!(again_missing.is_empty());

        let _ = std::fs::remove_dir_all(&root);
    }

    /// A `Recovery` wired to `new_path` (this session) with `old_path` as
    /// the pending previous snapshot; lock handles are plain temp files.
    fn recovery_with_previous(dir: &Path, new_path: PathBuf, old_path: PathBuf) -> Recovery {
        let lock_file = |name: &str| {
            std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .read(true)
                .open(dir.join(name))
                .unwrap()
        };
        Recovery {
            path: new_path,
            previous: Some(old_path),
            previous_name: None,
            previous_saved_at: None,
            _session_lock: lock_file("session.lock"),
            previous_lock: Some(lock_file("previous.lock")),
            next_save: 0.0,
            writer: None,
            last_written: None,
        }
    }

    fn write_snapshot(path: &Path, project: Project) {
        let snapshot = RecoverySnapshot {
            origin: None,
            project,
        };
        std::fs::write(path, serde_json::to_vec(&snapshot).unwrap()).unwrap();
    }

    #[test]
    fn cancelling_open_returns_only_to_the_screen_that_launched_it() {
        for (request, from_start) in [
            (FilePicker::OpenFromStart, true),
            (FilePicker::OpenProject, false),
        ] {
            let mut app = DawApp::new();
            app.doc.dirty = true;
            app.files.active_picker = Some(ActivePicker {
                request,
                future: Box::pin(std::future::ready(None)),
            });
            let frame = eframe::Frame::_new_kittest();
            app.run_file_picker(&egui::Context::default(), &frame, 0.0);
            assert!(!app.files.modal_open());
            assert_eq!(app.start_screen_visible(), from_start);
            assert!(app.doc.dirty);
        }
    }

    #[test]
    fn native_picker_and_recovery_block_keys_only_while_pending() {
        let dir = tempfile::tempdir().unwrap();
        let mut files = FileWorkflow {
            active_picker: Some(ActivePicker {
                request: FilePicker::OpenProject,
                future: Box::pin(std::future::pending()),
            }),
            ..Default::default()
        };
        assert!(files.modal_open());
        files.active_picker = None;
        assert!(!files.modal_open());
        files.recovery = Some(recovery_with_previous(
            dir.path(),
            dir.path().join("new.json"),
            dir.path().join("old.json"),
        ));
        assert!(files.modal_open());
        files.recovery.as_mut().unwrap().previous = None;
        assert!(!files.modal_open());
    }

    #[test]
    fn recovery_restore_writes_new_snapshot_and_deletes_old_once() {
        let dir = tempfile::tempdir().unwrap();
        let old_path = dir.path().join("session-old.json");
        let new_path = dir.path().join("session-new.json");
        let mut recovered = Project::demo_4bar();
        recovered.name = "Recovered song".to_owned();
        write_snapshot(&old_path, recovered);

        let mut app = DawApp::new();
        app.files.recovery = Some(recovery_with_previous(
            dir.path(),
            new_path.clone(),
            old_path.clone(),
        ));
        app.restore_recovery_snapshot(&old_path, 0.0);

        assert_eq!(app.project.name, "Recovered song");
        let recovery = app.files.recovery.as_ref().unwrap();
        assert!(
            recovery.previous.is_none(),
            "previous cleared: the dialog cannot loop"
        );
        assert!(recovery.previous_lock.is_none(), "lock released on success");
        assert!(!old_path.exists(), "old snapshot deleted once replaced");
        let new_snapshot: RecoverySnapshot =
            serde_json::from_slice(&std::fs::read(&new_path).unwrap()).unwrap();
        assert_eq!(new_snapshot.project.name, "Recovered song");
    }

    #[test]
    fn recovery_restore_keeps_old_snapshot_when_the_new_write_fails() {
        let dir = tempfile::tempdir().unwrap();
        let old_path = dir.path().join("session-old.json");
        // The new snapshot's parent is a regular file: its write must fail.
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, b"x").unwrap();
        let new_path = blocker.join("session-new.json");
        let mut recovered = Project::demo_4bar();
        recovered.name = "Recovered song".to_owned();
        write_snapshot(&old_path, recovered);

        let mut app = DawApp::new();
        app.files.recovery = Some(recovery_with_previous(
            dir.path(),
            new_path,
            old_path.clone(),
        ));
        app.restore_recovery_snapshot(&old_path, 0.0);

        assert_eq!(
            app.project.name, "Recovered song",
            "the edits are still restored live"
        );
        assert!(
            app.files.recovery.as_ref().unwrap().previous.is_none(),
            "the modal does not reopen"
        );
        assert!(
            old_path.exists(),
            "old snapshot kept when the new write fails"
        );
        assert!(
            app.status_messages_for_test()
                .iter()
                .any(|msg| msg.contains("previous snapshot was kept")),
            "user is warned: {:?}",
            app.status_messages_for_test()
        );
    }

    #[test]
    fn previous_snapshot_media_paths_resolve_against_origin() {
        let dir = tempfile::tempdir().unwrap();
        let project_dir = dir.path().join("proj");
        std::fs::create_dir_all(project_dir.join("Recordings")).unwrap();
        let published = project_dir.join("Recordings").join("take.wav");
        std::fs::write(&published, b"take").unwrap();
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project
            .add_audio_clip(
                track,
                "Take",
                published.to_string_lossy().into_owned(),
                0,
                1_920,
            )
            .unwrap();
        project
            .add_audio_clip(track, "Rel", "Media/rel.wav".to_owned(), 1_920, 1_920)
            .unwrap();
        let old_path = dir.path().join("session-old.json");
        let snapshot = RecoverySnapshot {
            origin: Some(project_dir.join("song.overdaw.json")),
            project,
        };
        std::fs::write(&old_path, serde_json::to_vec(&snapshot).unwrap()).unwrap();

        let recovery =
            recovery_with_previous(dir.path(), dir.path().join("session-new.json"), old_path);
        let paths = recovery.previous_media_paths();
        assert!(paths.contains(&published), "{paths:?}");
        assert!(
            paths.contains(&project_dir.join("Media/rel.wav")),
            "{paths:?}"
        );
    }

    #[test]
    fn check_destination_rejects_sampler_sample_paths() {
        let dir = tempfile::tempdir().unwrap();
        let kick = dir.path().join("kick.wav");
        std::fs::write(&kick, b"kick").unwrap();
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project.track_mut(track).unwrap().clap_instrument = Some(daw_core::ClapPluginConfig {
            bundle_path: daw_engine::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
            plugin_id: daw_plugins::SAMPLER_ID.to_owned(),
            state_blob: daw_engine::sample_refs::pack_sampler_ref_state(
                &[],
                &daw_engine::sample_refs::SampleRef::whole(kick.to_string_lossy()),
                None,
            )
            .into(),
            ..Default::default()
        });
        assert!(
            check_destination(&project, &kick, None).is_err(),
            "a sampler sample file must never be an overwrite destination"
        );
        assert!(check_destination(&project, &dir.path().join("other.wav"), None).is_ok());
    }

    #[test]
    fn stem_filenames_are_sanitized_and_numbered_uniquely() {
        assert_eq!(stem_filename("Lead Synth"), "Lead Synth");
        assert_eq!(stem_filename("A/B:C*D?E\"F<G>H|I"), "A_B_C_D_E_F_G_H_I");
        assert_eq!(stem_filename("..."), "Track");
        assert_eq!(stem_filename("  "), "Track");
        assert_eq!(stem_filename("Name...  "), "Name");

        let mut app = DawApp::new();
        let first = app.project.tracks[0].id;
        let second = app.project.add_track("Track 1").unwrap();
        app.project.track_mut(first).unwrap().name = "Track 1".to_owned();
        app.files.export.destination = Some(PathBuf::from("/tmp/stems"));
        app.files.export.stem_selection.insert(first);
        app.files.export.stem_selection.insert(second);
        let items = app.files.export.stem_items(&app.project);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].1, PathBuf::from("/tmp/stems/01 - Track 1.wav"));
        assert_eq!(items[1].1, PathBuf::from("/tmp/stems/02 - Track 1.wav"));
        assert_eq!(items[0].0, first);
        assert_eq!(items[1].0, second);
    }

    #[test]
    fn stem_approval_is_one_shot_and_bound_to_exact_outputs() {
        let mut app = DawApp::new();
        let track = app.project.tracks[0].id;
        let export = &mut app.files.export;
        export.choose_preset(ExportPreset::Stems);
        let dir = tempfile::tempdir().unwrap();
        export.destination = Some(dir.path().to_owned());
        export.stem_selection.insert(track);
        let first = export.stem_items(&app.project);
        std::fs::write(&first[0].1, b"mix").unwrap();
        let approve = || StemApproval {
            items: first.clone(),
            existing: existing_stems(&first),
        };
        export.approved_stems = Some(approve());
        assert_eq!(
            export.take_stem_approval(&first).unwrap(),
            existing_stems(&first)
        );
        assert!(export.take_stem_approval(&first).is_err());

        export.approved_stems = Some(approve());
        app.project.track_mut(track).unwrap().name = "Renamed".to_owned();
        let renamed = export.stem_items(&app.project);
        std::fs::write(&renamed[0].1, b"other mix").unwrap();
        assert!(export.take_stem_approval(&renamed).is_err());
        assert!(export.take_stem_approval(&first).is_err());
    }

    #[test]
    fn stem_approval_excludes_new_collisions_in_the_same_selection() {
        let dir = tempfile::tempdir().unwrap();
        let mut export = ExportDialog::default();
        let items = vec![(1, dir.path().join("A.wav")), (2, dir.path().join("B.wav"))];
        std::fs::write(&items[0].1, b"old A").unwrap();
        let approve = || StemApproval {
            items: items.clone(),
            existing: existing_stems(&items),
        };
        export.approved_stems = Some(approve());
        assert_eq!(
            export.take_stem_approval(&items).unwrap(),
            BTreeSet::from([items[0].1.clone()])
        );

        export.approved_stems = Some(approve());
        std::fs::write(&items[1].1, b"new B").unwrap();
        assert!(matches!(
            export.take_stem_approval(&items),
            Err(ExportError::DestinationExists)
        ));
        assert!(export.approved_stems.is_none());
    }

    #[test]
    fn successful_stem_export_does_not_authorize_the_next_selection() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = DawApp::new();
        let drums = app.project.tracks[0].id;
        app.project.track_mut(drums).unwrap().name = "Drums".to_owned();
        let bass = app.project.add_track("Bass").unwrap();
        let export = &mut app.files.export;
        export.choose_preset(ExportPreset::Stems);
        export.destination = Some(dir.path().to_owned());
        export.stem_selection.insert(drums);
        export.bound_generation = app.doc.generation;
        let (tx, rx) = mpsc::channel();
        export.state = ExportState::Rendering(rx);
        tx.send(Ok(ExportSummary {
            frames_written: 48_000,
            duration_secs: 1.0,
            peak_amplitude: 0.5,
            latency_capped: false,
        }))
        .unwrap();
        let ctx = egui::Context::default();
        app.poll_file_jobs(&ctx, 0.0);
        assert!(matches!(
            app.files.export.state,
            ExportState::Finished(Ok(_))
        ));

        let existing = dir.path().join("01 - Bass.wav");
        std::fs::write(&existing, b"previous mix").unwrap();
        app.files.export.stem_selection = [bass].into_iter().collect();
        app.start_wav_export(false, ctx);
        assert!(matches!(
            app.files.export.state,
            ExportState::Finished(Err(ExportError::DestinationExists))
        ));
        assert_eq!(std::fs::read(existing).unwrap(), b"previous mix");
    }

    #[test]
    fn sharing_presets_render_decodable_stereo() {
        let project = Project::demo_4bar();
        let dir = tempfile::tempdir().unwrap();
        for preset in [ExportPreset::Wav, ExportPreset::Mp3] {
            if preset == ExportPreset::Mp3 && !daw_engine::ffmpeg_available() {
                continue;
            }
            let mut e = ExportDialog::default();
            e.choose_preset(preset);
            let rate = e.config.sample_rate;
            let path = dir
                .path()
                .join(format!("mix.{}", e.config.effective_format().extension()));
            let summary = daw_engine::export_project_to_audio(
                &project,
                &path,
                e.config,
                daw_engine::ExportOptions::default(),
            )
            .unwrap();
            let audio = daw_engine::decode_audio_file(&path).unwrap();
            assert_eq!(audio.sample_rate, rate);
            assert_eq!(audio.left_slice().len(), audio.right_slice().len());
            assert!(audio.left_slice().iter().any(|s| s.abs() > 0.001));
            let padding = if preset == ExportPreset::Mp3 { 2304 } else { 0 };
            assert!((audio.frame_count() as u64).abs_diff(summary.frames_written) <= padding);
        }
    }
    #[test]
    fn presets_preserve_range_and_invalidate_incompatible_destinations() {
        let mut e = ExportDialog::default();
        e.config.range = ExportRange::LoopRegion;
        e.choose_preset(ExportPreset::Wav);
        assert_eq!(
            e.config.effective_format(),
            ExportFormat::Wav(WavFormat::Pcm24)
        );
        e.destination = Some("old.wav".into());
        e.overwrite_mix = true;
        e.choose_preset(ExportPreset::Mp3);
        assert_eq!(
            e.config.effective_format(),
            ExportFormat::Mp3 { bitrate_kbps: 320 }
        );
        assert!(e.destination.is_none() && !e.overwrite_mix);
        e.choose_preset(ExportPreset::Stems);
        assert_eq!(e.mode, ExportMode::Stems);
        assert_eq!(e.config.range, ExportRange::LoopRegion);
    }
    #[test]
    fn export_controls_and_tail_estimate_stay_visible_with_many_stems() {
        let mut app = DawApp::new();
        for _ in 0..24 {
            app.project.add_track("Stem").unwrap();
        }
        app.files.export.mode = ExportMode::Stems;
        app.files.export.open = true;
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        for size in [egui::vec2(1340., 880.), egui::vec2(1280., 720.)] {
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
            let draw = |app: &mut DawApp| {
                let mut frame = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    },
                    |_| app.draw_export_dialog(&ctx),
                );
                frame.textures_delta.clear();
                frame.shapes
            };
            for auto in [false, true] {
                app.files.export.config.auto_plugin_tail = auto;
                draw(&mut app);
                let shapes = draw(&mut app);
                let visible: Vec<_> = shapes
                    .iter()
                    .filter_map(|shape| {
                        let egui::Shape::Text(t) = &shape.shape else {
                            return None;
                        };
                        screen
                            .intersect(shape.clip_rect)
                            .contains_rect(t.visual_bounding_rect())
                            .then(|| t.galley.text())
                    })
                    .collect();
                assert!(visible.contains(&"Choose folder…"), "{visible:?}");
                assert!(visible.contains(&"Export…"), "{visible:?}");
                let estimate = visible
                    .iter()
                    .find(|s| s.contains("including tail"))
                    .unwrap();
                assert_eq!(estimate.contains("at least "), auto);
            }
        }
    }

    #[test]
    fn export_dialog_asks_for_a_destination_from_the_export_button() {
        let mut app = DawApp::new();
        app.files.export.open = true;
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        ctx.enable_accesskit();
        let draw = |app: &mut DawApp| {
            let mut frame = ctx.run_ui(egui::RawInput::default(), |_| app.draw_export_dialog(&ctx));
            frame.textures_delta.clear();
            frame.platform_output.accesskit_update.unwrap().nodes
        };
        // Allow the window's first sizing pass to finish.
        draw(&mut app);
        let nodes = draw(&mut app);
        assert!(
            nodes
                .iter()
                .any(|(_, n)| n.label() == Some("Choose destination…"))
        );
        // Export is the one primary action: with no destination yet it asks for one.
        assert!(
            nodes
                .iter()
                .any(|(_, n)| n.label() == Some("Export…") && !n.is_disabled())
        );
        // While the picker is open the button waits instead of opening a second one.
        app.files.export.start_after_pick = true;
        let nodes = draw(&mut app);
        assert!(
            nodes
                .iter()
                .any(|(_, n)| n.label() == Some("Export…") && n.is_disabled())
        );
        app.files.export.start_after_pick = false;
        let destination = std::env::temp_dir().join("Mixes").join("Demo.wav");
        app.files.export.destination = Some(destination.clone());
        let nodes = draw(&mut app);
        assert!(
            nodes
                .iter()
                .any(|(_, n)| n.label() == Some("Export") && !n.is_disabled())
        );
        assert!(
            nodes
                .iter()
                .any(|(_, n)| n.label() == Some("Change destination…"))
        );
        let full_path = destination.to_string_lossy();
        assert!(
            nodes
                .iter()
                .any(|(_, n)| n.label() == Some(&*full_path) || n.value() == Some(&*full_path))
        );
    }

    #[test]
    fn dirty_project_is_preserved_until_the_pending_action_is_saved() {
        let path = std::env::temp_dir().join(format!(
            "overdaw-save-guard-{}-{}.json",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut app = DawApp::new();
        app.project.name = "Unsaved song".to_owned();
        app.update_dirty_state();

        app.request_project_action(ProjectAction::Close, 0.0);
        assert!(!app.files.closing);
        assert!(matches!(
            app.files.pending_action,
            Some(ProjectAction::Close)
        ));
        app.request_project_action(ProjectAction::New, 0.1);
        assert_eq!(app.project.name, "Unsaved song");
        assert!(matches!(app.files.pending_action, Some(ProjectAction::New)));

        app.finish_save(path.clone(), false, true, 0.2);
        assert_eq!(Project::load_from_file(&path).unwrap().name, "Unsaved song");
        assert_eq!(app.project.name, "Untitled");
        assert!(app.files.pending_action.is_none());
        assert!(!app.doc.dirty);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn background_save_lands_and_keeps_edits_made_while_writing_dirty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("song.overdaw.json");
        let mut app = DawApp::new();
        app.files.background_saves = true;
        app.project.name = "Written".to_owned();
        app.update_dirty_state();

        app.finish_save(path.clone(), false, false, 0.0);
        // An edit while the file is still being written.
        app.project.name = "Edited during save".to_owned();
        app.poll_pending_save(true, 0.1);

        assert!(!app.save_in_progress());
        assert_eq!(Project::load_from_file(&path).unwrap().name, "Written");
        assert_eq!(app.doc.path.as_deref(), Some(path.as_path()));
        assert!(app.doc.dirty, "the edit made during the write is unsaved");
        app.project.name = "Written".to_owned();
        app.update_dirty_state();
        assert!(!app.doc.dirty, "the baseline is the project as written");
    }

    #[test]
    fn repeated_guard_save_cannot_write_the_new_project_to_the_old_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("original.overdaw.json");
        let mut app = DawApp::new();
        app.files.background_saves = true;
        app.doc.path = Some(path.clone());
        app.project.name = "Keep my edits".to_owned();
        app.update_dirty_state();
        app.request_project_action(ProjectAction::New, 0.0);
        app.apply_project_guard_choice("Save", 0.1);

        // Completion runs only when polled, even if the writer already finished.
        assert!(app.guard_save_pending());
        app.apply_project_guard_choice("Save", 0.2);
        assert!(app.guard_save_pending());
        app.poll_pending_save(true, 0.3);

        assert!(!app.save_in_progress());
        assert_eq!(app.project.name, "Untitled");
        assert!(app.doc.path.is_none());
        assert_eq!(
            Project::load_from_file(&path).unwrap().name,
            "Keep my edits"
        );
    }

    #[test]
    fn follow_up_save_aborts_if_draining_the_writer_opens_another_song() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("original.overdaw.json");
        let other = dir.path().join("other.overdaw.json");
        let mut app = DawApp::new();
        app.files.background_saves = true;
        app.project.name = "Other song".to_owned();
        app.project.save_to_file(&other).unwrap();
        app.doc.path = Some(old.clone());
        app.project.name = "Original edits".to_owned();
        app.update_dirty_state();
        app.request_project_action(ProjectAction::Open(other.clone()), 0.0);
        app.apply_project_guard_choice("Save", 0.1);

        // A second request outside the modal must also respect document identity.
        app.save_project_or_pick(false, 0.2);
        app.poll_pending_save(true, 0.3);
        assert_eq!(app.doc.path.as_deref(), Some(other.as_path()));
        assert_eq!(app.project.name, "Other song");
        assert_eq!(
            Project::load_from_file(&old).unwrap().name,
            "Original edits"
        );
    }

    #[test]
    fn save_during_save_as_uses_the_new_destination() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("original.overdaw.json");
        let new = dir.path().join("copy.overdaw.json");
        let mut app = DawApp::new();
        app.files.background_saves = true;
        app.doc.path = Some(old.clone());
        app.project.name = "Original".to_owned();
        app.project.save_to_file(&old).unwrap();

        app.save_project_as(new.clone(), false, false, 0.0);
        app.project.name = "New version".to_owned();
        app.save_project_or_pick(false, 0.1);
        app.poll_pending_save(true, 0.2);

        assert_eq!(app.doc.path.as_deref(), Some(new.as_path()));
        assert_eq!(Project::load_from_file(&old).unwrap().name, "Original");
        assert_eq!(Project::load_from_file(&new).unwrap().name, "New version");
        assert!(!app.doc.dirty);
    }

    #[test]
    fn failed_save_as_does_not_fall_back_to_overwriting_the_original() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("original.overdaw.json");
        let new = dir.path().join("existing.overdaw.json");
        let mut app = DawApp::new();
        app.files.background_saves = true;
        app.doc.path = Some(old.clone());
        app.project.name = "Original".to_owned();
        app.project.save_to_file(&old).unwrap();
        std::fs::write(&new, b"unrelated").unwrap();

        app.project.name = "New version".to_owned();
        app.update_dirty_state();
        app.save_project_as(new.clone(), false, false, 0.0);
        app.save_project_or_pick(false, 0.1);
        app.poll_pending_save(true, 0.2);

        assert_eq!(Project::load_from_file(&old).unwrap().name, "Original");
        assert_eq!(std::fs::read(&new).unwrap(), b"unrelated");
        assert!(app.doc.dirty);
    }

    #[test]
    fn background_save_does_not_retarget_a_replacement_project() {
        let dir = tempfile::tempdir().unwrap();
        let old_path = dir.path().join("original.overdaw.json");
        let next_path = dir.path().join("other.overdaw.json");
        let mut app = DawApp::new();
        app.files.background_saves = true;
        app.files.collect_after_save = true;
        app.project.name = "Original".to_owned();
        app.finish_save(old_path.clone(), false, false, 0.0);

        let mut next = empty_project();
        next.name = "Other".to_owned();
        app.replace_project(next, Some(next_path.clone()), false, 0.1);
        app.poll_pending_save(true, 0.2);

        assert!(!app.save_in_progress());
        assert!(!app.files.collect_after_save);
        assert_eq!(app.doc.path.as_deref(), Some(next_path.as_path()));
        assert_eq!(app.doc.saved.as_ref().unwrap().name, "Other");
        assert!(!app.doc.dirty);
        assert_eq!(Project::load_from_file(&old_path).unwrap().name, "Original");

        app.project.name = "Other, edited".to_owned();
        app.save_project_or_pick(false, 0.3);
        app.poll_pending_save(true, 0.4);
        assert_eq!(
            Project::load_from_file(&next_path).unwrap().name,
            "Other, edited"
        );
        assert_eq!(Project::load_from_file(&old_path).unwrap().name, "Original");
    }

    #[test]
    fn save_before_replacing_project_waits_for_edits_made_during_save() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("song.overdaw.json");
        let mut app = DawApp::new();
        app.files.background_saves = true;
        app.project.name = "First snapshot".to_owned();
        app.update_dirty_state();
        app.request_project_action(ProjectAction::New, 0.0);
        app.finish_save(path.clone(), false, true, 0.1);

        app.project.name = "Last edit".to_owned();
        app.poll_pending_save(true, 0.2);

        assert!(app.doc.dirty);
        assert!(matches!(app.files.pending_action, Some(ProjectAction::New)));
        assert_eq!(app.project.name, "Last edit");
        assert_eq!(
            Project::load_from_file(&path).unwrap().name,
            "First snapshot"
        );

        app.apply_project_guard_choice("Save", 0.3);
        app.poll_pending_save(true, 0.4);
        assert!(app.files.pending_action.is_none());
        assert!(app.doc.path.is_none());
        assert_eq!(Project::load_from_file(&path).unwrap().name, "Last edit");
    }

    #[test]
    fn new_project_without_clip_resets_piano_roll_focus_to_arrangement() {
        // Startup already starts clipless projects in Arrangement focus;
        // replacing the project must do the same instead of leaving stale
        // Piano Roll focus swallowing arrangement shortcuts.
        let mut app = DawApp::new();
        app.focus.editor = crate::EditorFocus::PianoRoll;
        assert!(!app.doc.dirty);

        app.request_project_action(ProjectAction::New, 0.0);

        assert_eq!(app.project.name, "Untitled", "New was applied (clean)");
        assert_eq!(
            app.focus.editor,
            crate::EditorFocus::Timeline,
            "no clip to edit: Arrangement owns the keys"
        );
    }

    #[test]
    fn replace_project_clears_auto_write_transients() {
        let mut app = DawApp::new();
        let track_id = app.project.tracks[0].id;
        app.timeline.auto_write_mode = crate::timeline::AutoWriteMode::Latch;
        app.project.transport.playing = true;
        app.note_auto_write(track_id, crate::auto_write::AutoLaneKind::Volume, 0.5, 0.0);
        app.auto_write
            .requests
            .push((track_id, crate::auto_write::AutoLaneKind::Volume, 0.5));
        app.project.name = "Guarded song".to_owned();
        assert!(!app.doc.dirty);

        // A clean project with a live write session is guarded: New queues
        // instead of silently replacing (which would drop the gesture).
        app.request_project_action(ProjectAction::New, 0.0);
        assert!(
            matches!(app.files.pending_action, Some(ProjectAction::New)),
            "New must queue behind the guard dialog"
        );
        assert!(app.auto_write.writing(), "session survives until a choice");
        assert_eq!(app.project.name, "Guarded song");

        app.apply_project_guard_choice("Discard Changes", 0.1);

        assert!(!app.auto_write.writing(), "stale write session cleared");
        assert!(app.auto_write.requests.is_empty(), "queued write cleared");
    }
    #[test]
    fn guard_save_finalizes_latch_session_into_project() {
        let mut app = DawApp::new();
        app.timeline.auto_write_mode = crate::timeline::AutoWriteMode::Latch;
        app.project.transport.playing = true;
        let track_id = app.project.tracks[0].id;
        app.transport.playhead_tick = 0;
        app.note_auto_write(track_id, crate::auto_write::AutoLaneKind::Volume, 0.5, 0.0);
        app.transport.playhead_tick = 480;
        app.note_auto_write(track_id, crate::auto_write::AutoLaneKind::Volume, 0.6, 0.01);
        assert!(app.auto_write.writing());
        app.request_project_action(ProjectAction::New, 0.02);
        assert!(matches!(app.files.pending_action, Some(ProjectAction::New)));
        // Save finalizes the live write (thins into the lane) before saving.
        app.apply_project_guard_choice("Save", 0.03);
        assert!(!app.auto_write.writing(), "session finalized by Save");
        let lane = &app.project.track(track_id).unwrap().volume_automation;
        assert!(lane.enabled);
        assert!(
            lane.points.iter().any(|p| p.tick == 480 && p.value == 0.6),
            "written lane finalized into project: {:?}",
            lane.points
        );
    }
    #[test]
    fn opening_repaired_project_marks_dirty_and_warns() {
        let mut project = daw_core::Project::demo_4bar();
        let first_id = project.tracks[0].id;
        let second = project.add_track("Second").unwrap();
        project.track_mut(second).unwrap().id = first_id;
        while project.tracks.len() < daw_core::MAX_TRACKS + 2 {
            let mut extra = project.tracks[0].clone();
            extra.id = 100_000 + project.tracks.len() as u64;
            project.tracks.push(extra);
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("repaired.overdaw.json");
        let original = project.to_json_pretty().unwrap();
        std::fs::write(&path, &original).unwrap();

        let mut app = DawApp::new();
        assert!(!app.doc.dirty);
        app.apply_project_action(ProjectAction::Open(path.clone()), 0.0);

        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        assert!(
            app.status_messages_for_test()
                .iter()
                .any(|msg| msg.contains(&format!("{}-track limit", daw_core::MAX_TRACKS)))
        );
        assert!(app.doc.dirty, "repaired load must mark the project dirty");
        assert!(
            app.status_messages_for_test()
                .iter()
                .any(|msg| msg.contains("automatic repairs")),
            "warning status set: {:?}",
            app.status_messages_for_test()
        );
        assert_eq!(app.project.tracks.len(), daw_core::MAX_TRACKS);
    }
    #[test]
    fn save_relativization_skips_cow_clone_for_normalized_tracks() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().to_path_buf();
        let mut project = daw_core::Project::demo_4bar();
        let plain = project.tracks[0].id;
        let plain_clip = project
            .add_audio_clip(plain, "Take", "Media/take.wav", 0, 960)
            .unwrap();
        project
            .audio_clip_mut(plain, plain_clip)
            .unwrap()
            .takes
            .push(daw_core::AudioTake {
                name: "Alt".to_owned(),
                file_path: "Media/alt.wav".to_owned(),
                offset_secs: 0.0,
            });
        let absolute_track = project.add_track("Absolute").unwrap();
        let absolute_path = folder.join("Media").join("abs.wav");
        let abs_clip = project
            .add_audio_clip(
                absolute_track,
                "Take",
                absolute_path.to_string_lossy(),
                0,
                960,
            )
            .unwrap();

        let mut saved = project.clone();
        relativize_saved_project_paths(&mut saved, &folder);

        assert!(
            daw_core::Shared::ptr_eq(&saved.tracks[0], &project.tracks[0]),
            "normalized track must not be COW-cloned on save"
        );
        assert!(
            !daw_core::Shared::ptr_eq(&saved.tracks[1], &project.tracks[1]),
            "track with an absolute path is cloned for rewriting"
        );
        let rewritten = saved.audio_clip(absolute_track, abs_clip).unwrap();
        assert_eq!(
            Path::new(&rewritten.file_path),
            Path::new("Media/abs.wav"),
            "absolute path relativized in the saved copy"
        );
        assert_eq!(
            project
                .audio_clip(absolute_track, abs_clip)
                .unwrap()
                .file_path,
            absolute_path.to_string_lossy(),
            "live project untouched by save relativization"
        );
    }

    #[test]
    fn save_relativizes_and_open_resolves_sampler_references() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().to_path_buf();
        let media = folder.join("Media");
        std::fs::create_dir_all(&media).unwrap();
        let kick = media.join("kick.wav");
        std::fs::write(&kick, b"placeholder").unwrap();
        let mut project = daw_core::Project::demo_4bar();
        let track = project.tracks[0].id;
        project.track_mut(track).unwrap().clap_instrument = Some(daw_core::ClapPluginConfig {
            bundle_path: daw_engine::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
            plugin_id: daw_plugins::SAMPLER_ID.to_owned(),
            state_blob: daw_engine::sample_refs::pack_sampler_ref_state(
                &[],
                &daw_engine::sample_refs::SampleRef::whole(kick.to_string_lossy()),
                None,
            )
            .into(),
            ..Default::default()
        });
        let sampler_ref = |project: &daw_core::Project| {
            daw_engine::sample_refs::sampler_sample_ref(
                &project
                    .track(track)
                    .unwrap()
                    .clap_instrument
                    .as_ref()
                    .unwrap()
                    .state_blob,
            )
            .unwrap()
            .path
        };

        let mut saved = project.clone();
        relativize_saved_project_paths(&mut saved, &folder);
        assert_eq!(
            Path::new(&sampler_ref(&saved)),
            Path::new("Media/kick.wav"),
            "absolute sampler path relativized in the saved copy"
        );
        assert_eq!(
            sampler_ref(&project),
            kick.to_string_lossy(),
            "live project untouched by save relativization"
        );

        resolve_project_paths(&mut saved, &folder.join("song.overdaw.json"));
        assert_eq!(
            Path::new(&sampler_ref(&saved)),
            kick.as_path(),
            "relative sampler path resolves against the project folder"
        );
    }

    #[test]
    fn sample_drop_does_not_overwrite_a_replaced_plug_in_slot() {
        let mut app = DawApp::new();
        let track = app.project.tracks[0].id;
        let decoder =
            daw_core::DecodedAudio::from_channels(8_000, vec![0.1; 16], vec![0.1; 16], Vec::new());

        // The user swapped the Sampler for a Drum Rack while the decode ran.
        app.project.track_mut(track).unwrap().clap_instrument = Some(daw_core::ClapPluginConfig {
            plugin_id: daw_plugins::DRUM_RACK_ID.to_owned(),
            state_blob: vec![1, 2, 3].into(),
            ..Default::default()
        });
        app.apply_sampler_sample(
            track,
            daw_engine::clap_host::ClapPluginRole::Instrument,
            std::path::Path::new("kick.wav"),
            &decoder,
            0.0,
        );
        let blob = &app
            .project
            .track(track)
            .unwrap()
            .clap_instrument
            .as_ref()
            .unwrap()
            .state_blob;
        assert_eq!(
            blob.as_ref(),
            &[1, 2, 3],
            "sampler decode must not overwrite a replaced slot"
        );

        // The reverse: a drum-pad decode lands after the slot became a Sampler.
        app.project.track_mut(track).unwrap().clap_instrument = Some(daw_core::ClapPluginConfig {
            plugin_id: daw_plugins::SAMPLER_ID.to_owned(),
            state_blob: vec![4, 5, 6].into(),
            ..Default::default()
        });
        app.apply_drum_pad_sample(track, 0, std::path::Path::new("snare.wav"), &decoder, 0.0);
        let blob = &app
            .project
            .track(track)
            .unwrap()
            .clap_instrument
            .as_ref()
            .unwrap()
            .state_blob;
        assert_eq!(
            blob.as_ref(),
            &[4, 5, 6],
            "drum-pad decode must not overwrite a replaced slot"
        );
    }
}
