# OverDAW AI Studio context - daw-ui: project files, CLAP UI, plugin workers and media

Generated: 2026-12-11 21:56
Repository: https://github.com/haydawgg/over_daw.git
Commit: 1fd465d (main)
Working tree: modified tracked files (packs contain the working tree)

Contents (7 files):
- `crates/daw-ui/src/project_files.rs` (2922 lines, 124.3 KB)
- `crates/daw-ui/src/audio_to_midi.rs` (1916 lines, 82.8 KB)
- `crates/daw-ui/src/clap_ui.rs` (1782 lines, 80.2 KB)
- `crates/daw-ui/src/plugin_worker.rs` (1126 lines, 44.3 KB)
- `crates/daw-ui/src/clap_sync.rs` (909 lines, 36.2 KB)
- `crates/daw-ui/src/plugin_probe.rs` (270 lines, 9.2 KB)
- `crates/daw-ui/src/media.rs` (677 lines, 26.5 KB)

Every file is verbatim. It starts after a `### FILE` heading and a four-backtick fence, and ends at the matching fence.

---

### FILE `crates/daw-ui/src/project_files.rs` (2922 lines, 124.3 KB)

````rust
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use daw_core::file_io::{paths_refer_to_same_file, write_atomically};
use daw_core::{Project, export_project_to_midi_bytes, import_midi_file, tick_to_musical_position};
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
    SaveProject {
        before_action: bool,
    },
    ImportMidi,
    ExportMidi,
    ImportAudio,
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
    /// Add a folder to the docked sample browser.
    SampleBrowserFolder,
}

#[derive(Debug)]
pub(crate) enum ProjectAction {
    New,
    Demo,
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
    last_directory: Option<PathBuf>,
    action_error: Option<String>,
    active_picker: Option<ActivePicker>,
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
    pub fn blocks_editor_keys(&self) -> bool {
        self.pending_action.is_some()
            || self.picker.is_some()
            || self.active_picker.is_some()
            || self.export.open
            || self.show_missing_media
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

#[derive(Default)]
pub(crate) struct ExportDialog {
    pub open: bool,
    config: ExportConfig,
    pub(crate) destination: Option<PathBuf>,
    overwrite: bool,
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
}

#[derive(Default)]
pub(crate) enum ExportState {
    #[default]
    Idle,
    Rendering(Receiver<Result<ExportSummary, ExportError>>),
    Finished(Result<ExportSummary, ExportError>),
}

impl ExportDialog {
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
        if self.is_dirty
            || self.gesture_in_progress
            || self.recording.session.is_some()
            || self.recording.is_finalizing()
            || !self.recording.unsaved_takes.is_empty()
            || self.auto_session.is_some()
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
                self.replace_project(Project::demo_4bar(), None, false, ui_time);
                self.set_status("Opened the OverDAW demo", false, ui_time);
            }
            ProjectAction::Open(path) => match Project::load_from_file_with_report(&path) {
                Ok((mut project, repair_notes)) => {
                    resolve_project_paths(&mut project, &path);
                    self.remember_recent_project(&path);
                    self.replace_project(project, Some(path.clone()), false, ui_time);
                    if repair_notes.is_empty() {
                        self.set_status(format!("Opened {}", path.display()), false, ui_time);
                    } else {
                        // The file needed automatic repairs: keep the
                        // original untouched until the user saves, and say
                        // why the project is dirty.
                        self.saved_project = None;
                        self.is_dirty = true;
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
        self.project_generation = self.project_generation.wrapping_add(1);
        self.clear_recovery();
        self.release_all_live_inputs();
        self.history.clear();
        self.gesture_in_progress = false;
        self.project_title_draft = None;
        self.project = project;
        crate::recording::normalize_armed_tracks(&mut self.project);
        let _ = self.piano_roll.close_clip();
        self.timeline.reset_project_state();
        self.mixer = Default::default();
        self.current_project_path = path;
        self.saved_project = (!dirty).then(|| self.project.clone());
        self.is_dirty = dirty;
        self.audio_cache = AudioBufferCache::default();
        self.stop_sample_preview();
        self.recording.session = None;
        self.discard_unsaved_takes();
        self.clap.editor_slot = None;
        self.files.show_missing_media = false;
        if !self.files.export.is_running() {
            self.files.export = ExportDialog::default();
        } else {
            // The render itself is bound to its origin project (cloned at
            // launch); drop the dialog's destination/overwrite so the new
            // project can't inherit them when the render finishes.
            self.files.export.destination = None;
            self.files.export.overwrite = false;
        }
        self.media_loader.reset();
        self.track_render = None;
        // Transient gesture state belonging to the old project must not
        // leak into the new one (stale `before` snapshots / write targets).
        self.auto_session = None;
        self.auto_write_request = None;
        self.clip_process = None;
        // The old import belongs to the replaced project: cancel it and clear
        // its panel so it cannot block or attach to the new project.
        self.audio_to_midi.abandon();
        self.selected_track_id = self.project.tracks.first().map(|track| track.id);
        self.selected_clip = first_selected_clip(&self.project, self.selected_track_id);
        self.bottom_tab = crate::BottomTab::PianoRoll;
        // Mirror the startup rule (see `DawApp::new`): with no clip to edit,
        // focus lands on the Arrangement so its shortcuts own the keys —
        // stale Piano Roll focus would swallow Delete/arrows/Ctrl+Shift+D.
        // A project switch can also land here from the recovery dialog,
        // after the central panel already ran its tab-change focus reset.
        self.editor_focus = if self.selected_clip.is_some() {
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

    pub(crate) fn save_project_or_pick(&mut self, before_action: bool, ui_time: f64) {
        if self.recording.is_finalizing() {
            self.recording.save_after_finalization = Some(before_action);
            self.set_status("Finalizing recording before saving…", false, ui_time);
            return;
        }
        self.flush_midi_learn_gesture();
        if let Some(path) = self.current_project_path.clone() {
            self.finish_save(path, true, before_action, ui_time);
        } else {
            self.files.picker = Some(FilePicker::SaveProject { before_action });
        }
    }

    fn finish_save(&mut self, path: PathBuf, overwrite: bool, before_action: bool, ui_time: f64) {
        self.flush_midi_learn_gesture();
        let failures = self.snapshot_all_clap_states_into_project();
        if let Some(message) = crate::clap_sync::snapshot_abort_message(&failures) {
            // A plug-in refused to save its state: abort before writing so
            // the project keeps its previous blob, stays dirty, and keeps
            // its recovery snapshot (never silently lose the edits).
            self.set_status(message, true, ui_time);
            return;
        }
        let mut saved = self.project.clone();
        if let Some(folder) = path.parent().and_then(|dir| std::path::absolute(dir).ok()) {
            relativize_saved_project_paths(&mut saved, &folder);
            for plugin in &mut saved.master_effects {
                if let Ok(relative) = Path::new(&plugin.bundle_path).strip_prefix(&folder) {
                    plugin.bundle_path = relative.to_string_lossy().into_owned();
                }
            }
        }
        match check_destination(&self.project, &path, None)
            .and_then(|()| saved.save_to_file_with_overwrite(&path, overwrite))
        {
            Ok(()) => {
                self.remember_recent_project(&path);
                self.current_project_path = Some(path.clone());
                self.saved_project = Some(self.project.clone());
                self.is_dirty = false;
                self.gesture_in_progress = false;
                self.clear_recovery();
                self.set_status(format!("Saved {}", path.display()), false, ui_time);
                if before_action && let Some(action) = self.files.pending_action.take() {
                    self.apply_project_action(action, ui_time);
                }
                if self.files.collect_after_save {
                    self.files.collect_after_save = false;
                    self.collect_all_media(ui_time);
                }
            }
            Err(err) => {
                let message = format!("Save failed: {err}");
                if before_action {
                    self.files.action_error = Some(message.clone());
                }
                self.set_status(message, true, ui_time);
            }
        }
    }

    /// Copies every referenced audio file into `<project_dir>/Media/`
    /// (de-duplicated by file name), rewrites the clips to point at the
    /// copies as one undo step, and saves. For an unsaved project the save
    /// picker runs first and the collection follows the save.
    pub(crate) fn collect_all_media(&mut self, ui_time: f64) {
        let Some(project_path) = self.current_project_path.clone() else {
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
        let mapping = match collect_media_files(&project_dir, &sources) {
            Ok(mapping) => mapping,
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
        self.finish_save(project_path, true, false, ui_time);
        if !self.is_dirty {
            self.set_status(
                format!("Collected {} media file(s) into Media/", mapping.len()),
                false,
                ui_time,
            );
        }
    }

    pub(crate) fn poll_file_jobs(&mut self, ctx: &egui::Context, ui_time: f64) {
        if ctx.input(|input| input.viewport().close_requested())
            && !self.files.closing
            && (self.is_dirty
                || self.gesture_in_progress
                || self.files.export.is_running()
                || self.audio_to_midi.is_running()
                || self.files.pending_action.is_some()
                || self.auto_session.is_some()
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
                    let stale_origin =
                        self.files.export.bound_generation != self.project_generation;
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
                            self.files.export.overwrite = false;
                        } else {
                            self.files.export.overwrite = true;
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
    fn write_recovery(&mut self, ui_time: f64, wait: bool) {
        self.reap_recovery_writer(false, ui_time);
        let Some(recovery) = self.files.recovery.as_mut() else {
            return;
        };
        if recovery.writer.is_some()
            || !self.is_dirty
            || recovery.previous.is_some()
            || ui_time < recovery.next_save
        {
            return;
        }
        recovery.next_save = ui_time + 10.0;
        let path = recovery.path.clone();
        self.snapshot_clap_states_into_project();
        let Some(recovery) = self.files.recovery.as_mut() else {
            return;
        };
        if recovery
            .last_written
            .as_ref()
            .is_some_and(|last| !crate::projects_differ_ignoring_runtime(last, &self.project))
        {
            return;
        }
        recovery.last_written = Some(self.project.clone());
        let mut backup_project = self.project.clone();
        backup_project.sanitize_floats_for_save();
        let backup = RecoverySnapshot {
            origin: self.current_project_path.clone(),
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
                    self.reap_recovery_writer(true, ui_time);
                }
            }
            Err(err) => {
                // Nothing was written: forget the state so the next tick
                // retries it instead of believing it is protected.
                if let Some(recovery) = self.files.recovery.as_mut() {
                    recovery.last_written = None;
                }
                self.set_status(format!("Recovery snapshot failed: {err}"), true, ui_time);
            }
        }
    }

    /// Forces a recovery snapshot of the current project now (bypassing
    /// the 10 s poll gate) and waits for it. Used after a recording lands
    /// so its journal/manifest can be released with placement durable.
    /// Whether a recovery snapshot file currently exists.
    pub(crate) fn recovery_snapshot_exists(&self) -> bool {
        self.files
            .recovery
            .as_ref()
            .is_some_and(|recovery| recovery.path.exists())
    }

    pub(crate) fn write_recovery_now(&mut self, ui_time: f64) {
        self.reap_recovery_writer(true, ui_time);
        if let Some(recovery) = self.files.recovery.as_mut() {
            recovery.next_save = 0.0;
        }
        self.write_recovery(ui_time, true);
    }

    /// Collects a finished recovery write (or waits for it when `block`), reporting errors.
    fn reap_recovery_writer(&mut self, block: bool, ui_time: f64) {
        let Some(handle) = self
            .files
            .recovery
            .as_mut()
            .and_then(|recovery| recovery.writer.take_if(|h| block || h.is_finished()))
        else {
            return;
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
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn draw_project_guard(&mut self, ctx: &egui::Context, ui_time: f64) {
        if self.files.pending_action.is_none() {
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
                    }
                },
            );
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
        } else if modal.should_close() {
            self.files.pending_action = None;
        }
    }

    /// Applies a button choice from the project-action guard dialog. An
    /// active recording session must be resolved first: Save commits the
    /// take into the project before saving (and cancels the action if the
    /// take can only be parked), Don't Save ends it without writing audio.
    pub(crate) fn apply_project_guard_choice(&mut self, choice: &str, ui_time: f64) {
        if self.recording.is_finalizing() {
            return;
        }
        match choice {
            "Save" => {
                if self.recording.session.is_some() {
                    let before = self.project.clone();
                    if self.finish_recording(ui_time, true) {
                        // The committed take is a project edit like any
                        // other: one undo step + dirty tracking, so a
                        // cancelled/failed save cannot lose it silently.
                        self.commit_edit(&before, crate::edit::Sync::NONE);
                    }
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
                if self.recording.session.is_some() {
                    self.finish_recording(ui_time, false);
                }
                self.auto_session = None;
                self.auto_write_request = None;
                if let Some(action) = self.files.pending_action.take() {
                    self.apply_project_action(action, ui_time);
                }
            }
            "Discard Take Only" => {
                self.discard_unsaved_takes();
                self.set_status("Discarded the unsaved recording", false, ui_time);
                // Keep the pending action: with unsaved project edits the modal
                // redraws next frame with the normal Save prompt; without any
                // (and no active recording), the action can proceed right away.
                if !self.is_dirty
                    && !self.gesture_in_progress
                    && self.recording.session.is_none()
                    && self.auto_session.is_none()
                    && let Some(action) = self.files.pending_action.take()
                {
                    self.apply_project_action(action, ui_time);
                }
            }
            "Cancel" => self.files.pending_action = None,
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
                let result = std::fs::read(&path).and_then(|data| {
                    serde_json::from_slice::<RecoverySnapshot>(&data).map_err(std::io::Error::other)
                });
                match result {
                    Ok(snapshot) => {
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
                        // Written synchronously: the old file is only removed once this exists.
                        self.write_recovery(ui_time, true);
                        if self
                            .files
                            .recovery
                            .as_ref()
                            .is_some_and(|state| state.path.exists())
                        {
                            let _ = std::fs::remove_file(path);
                        }
                        if recovered_with_repairs {
                            self.set_status(repair_warning_message(&repair_notes), true, ui_time);
                        } else {
                            self.set_status("Recovered unsaved edits", false, ui_time);
                        }
                    }
                    Err(err) => self.set_status(
                        format!("Could not read recovery snapshot: {err}"),
                        true,
                        ui_time,
                    ),
                }
            } else {
                if let Some(recovery) = &mut self.files.recovery {
                    recovery.previous = None;
                }
                let _ = std::fs::remove_file(path);
            }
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
                OpenProject => (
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
            return;
        };
        let save_name = matches!(
            request,
            FilePicker::SaveProject { .. }
                | FilePicker::ExportMidi
                | FilePicker::ExportWav(_)
                | FilePicker::SaveTakeAs
        );

        let overwrite = path.exists();
        if save_name {
            let (suffix, accepted): (&str, &[&str]) = match request {
                SaveProject { .. } => (".overdaw.json", &["json"]),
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
            OpenProject => self.request_project_action(ProjectAction::Open(path), ui_time),
            SaveProject { before_action } => {
                self.finish_save(path, overwrite, before_action, ui_time)
            }
            ImportMidi => self.import_midi(&path, ui_time),
            ExportMidi => {
                let result =
                    check_destination(&self.project, &path, self.current_project_path.as_deref())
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
            ImportAudio | ImportMedia => self.import_audio(path, ui_time),
            AudioToMidiAudio => {
                self.audio_to_midi.set_file_path(path);
            }
            RelinkAudio(previous) => self.relink_audio(previous, path),
            ExportWav(_) => {
                self.files.export.destination = Some(path);
                self.files.export.overwrite = overwrite;
                self.files.export.state = ExportState::Idle;
            }
            SaveTakeAs => {
                match check_destination(&self.project, &path, self.current_project_path.as_deref())
                {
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
                self.files.export.overwrite = false;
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
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .open(&mut open)
            .collapsible(false)
            .default_width(410.0)
            .max_height((ctx.content_rect().height() - 80.0).max(320.0))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .max_height((ui.ctx().content_rect().height() - 170.0).max(180.0))
                    .show(ui, |ui| {
                        let mut settings_changed = false;
                        ui.add_enabled_ui(!running, |ui| {
                            ui.horizontal(|ui| {
                                let stems_mode = export.mode == ExportMode::Stems;
                                let choose = if stems_mode {
                                    if export.destination.is_some() {
                                        crate::theme::Button::new("Change folder…")
                                    } else {
                                        crate::theme::Button::primary("Choose folder…")
                                    }
                                } else if export.destination.is_some() {
                                    crate::theme::Button::new("Change destination…")
                                } else {
                                    crate::theme::Button::primary("Choose destination…")
                                };
                                if ui.add(choose).clicked() {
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
                                    .wrap(),
                                );
                            }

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
                            row(ui, "Target", &mut |ui| {
                                let changed = crate::theme::segmented(
                                    ui,
                                    "export_mode",
                                    &mut export.mode,
                                    &[
                                        (ExportMode::MasterMix, "Master Mix"),
                                        (ExportMode::Stems, "Stems"),
                                    ],
                                    crate::theme::Size::Small,
                                );
                                if changed {
                                    // A destination picked for one mode (file
                                    // vs folder) is stale for the other.
                                    export.destination = None;
                                    export.state = ExportState::Idle;
                                }
                                changed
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
                                let mut preview: Vec<String> = Vec::new();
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
                                    if export.stem_selection.contains(&track.id) {
                                        preview.push(format!(
                                            "{:02} - {}.{}",
                                            preview.len() + 1,
                                            stem_filename(&track.name),
                                            export.config.effective_format().extension()
                                        ));
                                    }
                                }
                                for name in preview.iter().take(6) {
                                    ui.weak(name.as_str());
                                }
                                if preview.len() > 6 {
                                    ui.weak(format!("… and {} more", preview.len() - 6));
                                }
                                // Stem overwrite guard: planned paths are
                                // known up front, so warn about collisions
                                // instead of silently clobbering existing files.
                                if let Some(folder) = &export.destination {
                                    let collisions = self
                                        .project
                                        .tracks
                                        .iter()
                                        .filter(|t| export.stem_selection.contains(&t.id))
                                        .enumerate()
                                        .filter(|(index, track)| {
                                            folder
                                                .join(format!(
                                                    "{:02} - {}.{}",
                                                    index + 1,
                                                    stem_filename(&track.name),
                                                    export.config.effective_format().extension()
                                                ))
                                                .exists()
                                        })
                                        .count();
                                    if collisions > 0 {
                                        ui.label(format!(
                                            "{collisions} of {} stem file(s) already exist",
                                            preview.len()
                                        ));
                                        ui.checkbox(
                                            &mut export.overwrite,
                                            "Overwrite existing stem files",
                                        );
                                    }
                                }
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
                                export.overwrite = false;
                            }
                            let effective = export.config.effective_format();
                            let ffmpeg_ok = *export
                                .ffmpeg_available
                                .get_or_insert_with(daw_engine::ffmpeg_available);
                            if effective.requires_ffmpeg() && !ffmpeg_ok {
                                ui.colored_label(
                                    ui.visuals().warn_fg_color,
                                    "ffmpeg was not found on PATH: MP3/OGG export is unavailable.",
                                );
                            }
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
                                        .text("Extend for CLAP tails"),
                                    )
                                    .on_hover_text(
                                        "Extend the export to at least the longest tail reported \
                                         by active CLAP plug-ins (capped at 30 s)",
                                    )
                                    .changed();
                            });
                            let (start_tick, end_tick) = export.config.range.bounds(&self.project);
                            let transport = &self.project.transport;
                            let rate = export.config.sample_rate;
                            let tempo = self.project.tempo_map();
                            let frames = tempo
                                .tick_to_sample(end_tick, rate)
                                .saturating_sub(tempo.tick_to_sample(start_tick, rate));
                            ui.label(format!(
                                "{} to {} · {:.2} s including tail",
                                tick_to_musical_position(start_tick, transport.time_signature),
                                tick_to_musical_position(end_tick, transport.time_signature),
                                frames as f64 / f64::from(rate)
                                    + f64::from(export.config.tail_secs)
                            ));
                            ui.add_space(8.0);
                            crate::theme::footer(ui, |ui| {
                                let can_export = export.destination.is_some()
                                    && (export.mode == ExportMode::MasterMix
                                        || !export.stem_selection.is_empty());
                                if ui
                                    .add_enabled(
                                        can_export,
                                        crate::theme::Button::primary("Export")
                                            .large()
                                            .min_width(110.0),
                                    )
                                    .on_disabled_hover_text(if export.mode == ExportMode::Stems {
                                        "Choose a folder and at least one track first"
                                    } else {
                                        "Choose a destination file first"
                                    })
                                    .clicked()
                                {
                                    start = Some(false);
                                }
                            });
                        });
                        if settings_changed {
                            export.state = ExportState::Idle;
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
                                ui.label(format!("Exported {:.2} s", summary.duration_secs));
                                if let Some(path) = &export.destination {
                                    ui.label(path.display().to_string());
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
                                    .max_height(160.0)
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
            });
        export.open = open;
        if !open {
            export.ffmpeg_available = None;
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
    /// `(track_id, destination)` pairs for a stem export, numbered in track
    /// order so duplicate track names still land in distinct files.
    fn stem_items(&self) -> Vec<(u64, PathBuf)> {
        let Some(folder) = &self.files.export.destination else {
            return Vec::new();
        };
        let mut items = Vec::new();
        for track in &self.project.tracks {
            if self.files.export.stem_selection.contains(&track.id) {
                let n = items.len() + 1;
                items.push((
                    track.id,
                    folder.join(format!(
                        "{:02} - {}.{}",
                        n,
                        stem_filename(&track.name),
                        self.files.export.config.effective_format().extension()
                    )),
                ));
            }
        }
        items
    }

    fn start_wav_export(&mut self, allow_missing_media: bool, ctx: egui::Context) {
        self.flush_midi_learn_gesture();
        let Some(path) = self.files.export.destination.clone() else {
            return;
        };
        let failures = self.snapshot_all_clap_states_into_project();
        if let Some(message) = crate::clap_sync::snapshot_abort_message(&failures) {
            let ui_time = ctx.input(|i| i.time);
            self.set_status(message, true, ui_time);
            return;
        }
        let project = self.project.clone();
        let origin = self.current_project_path.clone();
        let config = self.files.export.config;
        let overwrite = self.files.export.overwrite;
        let metadata = self.files.export.metadata.clone();
        self.files.export.bound_generation = self.project_generation;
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
        let stems_mode = self.files.export.mode == ExportMode::Stems;
        let stems = if stems_mode {
            self.stem_items()
        } else {
            Vec::new()
        };
        if stems_mode && stems.is_empty() {
            self.files.export.state = ExportState::Idle;
            return;
        }
        std::thread::spawn(move || {
            let result = if stems_mode {
                crate::plugin_worker::export_stems(
                    project,
                    stems,
                    origin,
                    config,
                    overwrite,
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
/// Media map to themselves. Returns `(source, destination)` pairs in input
/// order; missing sources are skipped.
fn collect_media_files(
    project_dir: &Path,
    sources: &[PathBuf],
) -> std::io::Result<Vec<(PathBuf, PathBuf)>> {
    let media_dir = project_dir.join("Media");
    std::fs::create_dir_all(&media_dir)?;
    let media_absolute = std::path::absolute(&media_dir)?;
    let mut mapping: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut used_names: std::collections::HashSet<String> = std::collections::HashSet::new();
    for source in sources {
        if mapping.iter().any(|(existing, _)| existing == source) || !source.is_file() {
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
            used_names.insert(file_name.to_lowercase());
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
            std::fs::copy(source, &destination)?;
        }
        mapping.push((source.clone(), destination));
    }
    Ok(mapping)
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
    let inputs = project_path
        .into_iter()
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

        let mapping = collect_media_files(
            &project_dir,
            &[
                kick_a.clone(),
                kick_b.clone(),
                snare.clone(),
                kick_a.clone(),           // duplicate source deduped
                root.join("missing.wav"), // missing source skipped
            ],
        )
        .unwrap();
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
        let again = collect_media_files(&project_dir, &[mapping[0].1.clone()]).unwrap();
        assert_eq!(again, vec![(mapping[0].1.clone(), mapping[0].1.clone())]);

        let _ = std::fs::remove_dir_all(&root);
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
        let items = app.stem_items();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].1, PathBuf::from("/tmp/stems/01 - Track 1.wav"));
        assert_eq!(items[1].1, PathBuf::from("/tmp/stems/02 - Track 1.wav"));
        assert_eq!(items[0].0, first);
        assert_eq!(items[1].0, second);
    }

    #[test]
    fn export_dialog_enables_export_after_a_destination_is_chosen() {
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
        assert!(
            nodes
                .iter()
                .any(|(_, n)| n.label() == Some("Export") && n.is_disabled())
        );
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
        assert!(!app.is_dirty);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn new_project_without_clip_resets_piano_roll_focus_to_arrangement() {
        // Startup already starts clipless projects in Arrangement focus;
        // replacing the project must do the same instead of leaving stale
        // Piano Roll focus swallowing arrangement shortcuts.
        let mut app = DawApp::new();
        app.editor_focus = crate::EditorFocus::PianoRoll;
        assert!(!app.is_dirty);

        app.request_project_action(ProjectAction::New, 0.0);

        assert_eq!(app.project.name, "Untitled", "New was applied (clean)");
        assert_eq!(
            app.editor_focus,
            crate::EditorFocus::Timeline,
            "no clip to edit: Arrangement owns the keys"
        );
    }

    #[test]
    fn replace_project_clears_auto_write_transients() {
        let mut app = DawApp::new();
        let track_id = app.project.tracks[0].id;
        app.auto_session = Some(crate::auto_write::AutoWriteSession {
            track_id,
            kind: crate::auto_write::AutoLaneKind::Volume,
            start_tick: 0,
            last_write_tick: 0,
            last_value: 0.5,
            last_call: 0.0,
            before: app.project.clone(),
            origin: None,
        });
        app.auto_write_request = Some((track_id, crate::auto_write::AutoLaneKind::Volume, 0.5));
        app.project.name = "Guarded song".to_owned();
        assert!(!app.is_dirty);

        // A clean project with a live write session is guarded: New queues
        // instead of silently replacing (which would drop the gesture).
        app.request_project_action(ProjectAction::New, 0.0);
        assert!(
            matches!(app.files.pending_action, Some(ProjectAction::New)),
            "New must queue behind the guard dialog"
        );
        assert!(
            app.auto_session.is_some(),
            "session survives until a choice"
        );
        assert_eq!(app.project.name, "Guarded song");

        app.apply_project_guard_choice("Discard Changes", 0.1);

        assert!(app.auto_session.is_none(), "stale write session cleared");
        assert!(app.auto_write_request.is_none(), "queued write cleared");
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
        assert!(app.auto_session.is_some());
        app.request_project_action(ProjectAction::New, 0.02);
        assert!(matches!(app.files.pending_action, Some(ProjectAction::New)));
        // Save finalizes the live write (thins into the lane) before saving.
        app.apply_project_guard_choice("Save", 0.03);
        assert!(app.auto_session.is_none(), "session finalized by Save");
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
        std::fs::write(&path, project.to_json_pretty().unwrap()).unwrap();

        let mut app = DawApp::new();
        assert!(!app.is_dirty);
        app.apply_project_action(ProjectAction::Open(path), 0.0);

        assert!(app.is_dirty, "repaired load must mark the project dirty");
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
````

### FILE `crates/daw-ui/src/audio_to_midi.rs` (1916 lines, 82.8 KB)

````rust
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;

use daw_core::ClapPluginConfig;
use daw_engine::audio_to_midi::StemKind as MidiStemKind;
use daw_engine::{
    AudioSource, ImportOptions, ImportResult, InstrumentChoice, InstrumentRole, PipelineConfig,
    PipelineProgress, SeparatorBackend, TranscriptionConfig, TranscriptionMode,
    apply_import_result_with_options, spawn_pipeline,
};
use eframe::egui;

use crate::project_files::FilePicker;
use crate::{DawApp, first_selected_clip};

struct AudioToMidiJob {
    progress: Receiver<PipelineProgress>,
    cancel: Arc<AtomicBool>,
    cancel_requested: bool,
    project_generation: u64,
    /// Scratch space for staged stem WAVs / sampled kits. Dropping it
    /// deletes everything the analysis wrote (cancel, error, discard).
    staging: Option<tempfile::TempDir>,
}

struct PendingReview {
    result: ImportResult,
    choices: Vec<InstrumentChoice>,
    enabled: Vec<bool>,
    /// The job's staging space; the review's audio paths point into it.
    /// Committing copies only the selected media into the project and
    /// then drops this (deleting the rest); closing the review drops it.
    _staging: Option<tempfile::TempDir>,
}

pub(crate) struct AudioToMidiPanel {
    pub open: bool,
    url: String,
    file_path: Option<PathBuf>,
    backend_api: bool,
    api_endpoint: String,
    stem_drums: bool,
    stem_bass: bool,
    stem_guitar: bool,
    stem_piano: bool,
    stem_other: bool,
    stem_vocals: bool,
    onset_threshold: f32,
    frame_threshold: f32,
    min_note_secs: f32,
    quantize_strength: f32,
    /// Per-instrument quantize (drums strict, pitched gentle, vocals light).
    quantize_per_instrument: bool,
    align_to_beat: bool,
    adopt_bpm: bool,
    match_mix_levels: bool,
    replace_existing: bool,
    replace_initialized: bool,
    job: Option<AudioToMidiJob>,
    review: Option<PendingReview>,
    error: Option<String>,
    stage: String,
    progress_fraction: f32,
    /// Batch 2/3: transcription engine, cleanup, GM SoundFont and A/B stems.
    mode: TranscriptionMode,
    prune_out_of_key_bleed: bool,
    follow_tempo_drift: bool,
    include_muted_audio_stems: bool,
    /// Stage separated stem audio so the review can offer original-audio
    /// tracks and a song-sampled drum kit. Off = MIDI/GM only, no WAVs.
    keep_stem_audio: bool,
    soundfont_path: Option<PathBuf>,
    sf_download_rx: Option<Receiver<std::result::Result<PathBuf, String>>>,
    sf_download_progress: Arc<std::sync::atomic::AtomicU32>,
    sf_download_cancel: Option<Arc<AtomicBool>>,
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
            stem_guitar: false,
            stem_piano: true,
            stem_other: true,
            stem_vocals: true,
            onset_threshold: 0.38,
            frame_threshold: 0.25,
            min_note_secs: 0.05,
            quantize_strength: 0.0,
            quantize_per_instrument: false,
            align_to_beat: true,
            adopt_bpm: true,
            match_mix_levels: true,
            replace_existing: true,
            replace_initialized: false,
            job: None,
            review: None,
            error: None,
            stage: String::new(),
            progress_fraction: 0.0,
            mode: TranscriptionMode::default(),
            prune_out_of_key_bleed: false,
            follow_tempo_drift: false,
            include_muted_audio_stems: false,
            keep_stem_audio: true,
            soundfont_path: daw_engine::find_available_soundfont(),
            sf_download_rx: None,
            sf_download_progress: Arc::new(std::sync::atomic::AtomicU32::new(0)),
            sf_download_cancel: None,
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
        if self.stem_guitar {
            stems.push(MidiStemKind::Guitar);
        }
        if self.stem_piano {
            stems.push(MidiStemKind::Piano);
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

    /// Whether the one-click SoundFont download is in flight (its
    /// progress bar needs the same repaint polling as a running job).
    pub(crate) fn sf_download_active(&self) -> bool {
        self.sf_download_rx.is_some()
    }

    pub(crate) fn abandon(&mut self) {
        if let Some(job) = self.job.take() {
            retire_job(job);
        }
        if let Some(cancel) = &self.sf_download_cancel {
            cancel.store(true, Ordering::Relaxed);
        }
        self.review = None;
        self.stage.clear();
        self.progress_fraction = 0.0;
        self.error = None;
        self.open = false;
        self.replace_initialized = false;
    }

    pub(crate) fn set_file_path(&mut self, path: PathBuf) {
        self.file_path = Some(path);
        self.url.clear();
        self.review = None;
        self.error = None;
        self.open = true;
    }

    fn cancel(&mut self) {
        if let Some(job) = &mut self.job {
            job.cancel_requested = true;
            job.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Starts the one-click GM SoundFont download on a background thread.
    fn start_soundfont_download(&mut self) {
        if self.sf_download_rx.is_some() {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let progress = Arc::clone(&self.sf_download_progress);
        let (tx, rx) = std::sync::mpsc::channel();
        let worker_cancel = Arc::clone(&cancel);
        if std::thread::Builder::new()
            .name("overdaw-soundfont-download".to_owned())
            .spawn(move || {
                let result = daw_engine::ensure_default_soundfont(&worker_cancel, &|frac| {
                    progress.store(frac.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
                })
                .map_err(|err| err.to_string());
                let _ = tx.send(result);
            })
            .is_err()
        {
            self.error = Some("Could not start the SoundFont download thread".to_owned());
            return;
        }
        self.sf_download_rx = Some(rx);
        self.sf_download_cancel = Some(cancel);
        self.sf_download_progress
            .store(0.0_f32.to_bits(), Ordering::Relaxed);
    }
}

/// Deletes the project-media copies `adopt_import_media` made for an import
/// that was then not committed (nothing references them).
fn remove_adopted_media(result: &ImportResult) {
    for stem in &result.stems {
        if let Some(path) = &stem.audio_stem_path {
            let _ = std::fs::remove_file(path);
        }
        if let Some(kit) = &stem.extracted_drum_kit {
            for path in daw_engine::sample_refs::sample_ref_paths(
                &kit.plugin_config.plugin_id,
                &kit.plugin_config.state_blob,
            ) {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

/// Cancels a job that is being abandoned (panel closed, project switched)
/// without deleting its staging folder under the still-running worker:
/// the worker may be mid-write, and deleting first would let it recreate
/// the folder and orphan the files. A small reaper thread drains the
/// progress channel until the worker exits (the channel disconnects when
/// its thread ends) and only then drops — deletes — the staging folder.
fn retire_job(job: AudioToMidiJob) {
    job.cancel.store(true, Ordering::Relaxed);
    let Some(staging) = job.staging else {
        return;
    };
    // Detach the folder from `TempDir` first: if the thread cannot start,
    // the dropped closure must not delete it under the worker.
    let folder = staging.keep();
    let progress = job.progress;
    let spawned = std::thread::Builder::new()
        .name("overdaw-a2m-reaper".to_owned())
        .spawn(move || {
            while progress.recv().is_ok() {}
            let _ = std::fs::remove_dir_all(&folder);
        });
    if let Err(err) = spawned {
        // Could not wait for the worker: keep the folder (leaving temp
        // files behind is safer than deleting under a live writer).
        eprintln!("audio-to-MIDI: could not start cleanup thread ({err}); staging kept");
    }
}

fn is_unmodified_starter_project(app: &DawApp) -> bool {
    app.current_project_path.is_none()
        && !app.is_dirty
        && app.project.tracks.len() == 1
        && app.project.tracks[0].name == "Lead Synth"
}

fn choice_label(choice: &InstrumentChoice) -> String {
    match choice {
        InstrumentChoice::GmSoundFont { program, drum_mode } => {
            if *drum_mode {
                format!("GM Drum Kit (program {program})")
            } else {
                let idx = usize::from((*program).min(127));
                format!("GM: {}", daw_plugins::GM_PROGRAM_NAMES[idx])
            }
        }
        InstrumentChoice::SampledDrumKit => "Sampled Kit from Song (Drum Rack)".to_owned(),
        InstrumentChoice::BuiltIn(role) => role.label().to_owned(),
        InstrumentChoice::Clap(cfg) => {
            if cfg.plugin_name.is_empty() {
                cfg.plugin_id.clone()
            } else {
                format!("CLAP: {}", cfg.plugin_name)
            }
        }
        InstrumentChoice::AudioStem => "Keep as Original Audio Stem".to_owned(),
        InstrumentChoice::Skip => "Skip".to_owned(),
    }
}

impl DawApp {
    fn start_audio_to_midi_import(&mut self, ui_time: f64) {
        let panel = &self.audio_to_midi;
        if panel.is_running() {
            return;
        }
        let enabled_stems = panel.enabled_stems();
        if enabled_stems.is_empty() && panel.mode == TranscriptionMode::SixStemHybrid {
            self.set_status("Choose at least one stem to extract", true, ui_time);
            return;
        }
        let existing_count = if panel.replace_existing {
            0
        } else {
            self.project.tracks.len()
        };
        if panel.mode == TranscriptionMode::SixStemHybrid
            && existing_count + enabled_stems.len() > daw_core::MAX_TRACKS
        {
            let free = daw_core::MAX_TRACKS.saturating_sub(existing_count);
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
        // Stem audio is only written when the user wants it offered (and
        // only the 6-stem engine produces stems).
        let staging = if panel.keep_stem_audio && panel.mode == TranscriptionMode::SixStemHybrid {
            match tempfile::Builder::new()
                .prefix("overdaw-audio-to-midi-")
                .tempdir()
            {
                Ok(dir) => Some(dir),
                Err(err) => {
                    let message =
                        format!("Could not create a scratch folder for stem audio: {err}");
                    self.audio_to_midi.error = Some(message.clone());
                    self.set_status(message, true, ui_time);
                    return;
                }
            }
        } else {
            None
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
            // Staged in scratch space, never in the OS model cache: only
            // what the review commits is copied into project media.
            audio_staging_dir: staging.as_ref().map(|dir| dir.path().to_path_buf()),
            mode: panel.mode,
            prune_out_of_key_bleed: panel.prune_out_of_key_bleed,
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
        self.audio_to_midi.review = None;
        self.audio_to_midi.job = Some(AudioToMidiJob {
            progress: rx,
            cancel,
            cancel_requested: false,
            project_generation: self.project_generation,
            staging,
        });
        self.audio_to_midi.error = None;
        self.audio_to_midi.stage = "Downloading / decoding…".to_owned();
        self.audio_to_midi.progress_fraction = 0.0;
        self.set_status("Analyzing audio to MIDI…", false, ui_time);
    }

    fn commit_reviewed_import(&mut self, ui_time: f64) {
        // Replacing every track would strand a live recording and any
        // parked (unsaved) takes, whose retry would target dead tracks.
        if self.audio_to_midi.replace_existing
            && (self.recording.session.is_some() || !self.recording.unsaved_takes.is_empty())
        {
            self.set_status(
                "Finish or discard the current recording before replacing tracks",
                true,
                ui_time,
            );
            return;
        }
        self.flush_midi_learn_gesture();
        let Some(review) = self.audio_to_midi.review.take() else {
            return;
        };
        let track_choices: Vec<InstrumentChoice> = review
            .choices
            .iter()
            .cloned()
            .zip(review.enabled.iter().copied())
            .map(|(choice, on)| if on { choice } else { InstrumentChoice::Skip })
            .collect();
        let options = ImportOptions {
            quantize_strength: self.audio_to_midi.quantize_strength,
            quantize_per_instrument: self.audio_to_midi.quantize_per_instrument,
            align_to_beat: self.audio_to_midi.align_to_beat,
            adopt_bpm: self.audio_to_midi.adopt_bpm,
            replace_existing_tracks: self.audio_to_midi.replace_existing,
            match_mix_levels: self.audio_to_midi.match_mix_levels,
            include_muted_audio_stems: self.audio_to_midi.include_muted_audio_stems,
            soundfont_path: self.audio_to_midi.soundfont_path.clone(),
            follow_tempo_drift: self.audio_to_midi.follow_tempo_drift,
            track_choices,
        };
        // Never cut an import short at the track limit: check the whole
        // import against the free slots first and explain the shortfall.
        let needed = daw_engine::import_track_count(&review.result, &options);
        let existing = if options.replace_existing_tracks {
            0
        } else {
            self.project.tracks.len()
        };
        let free = daw_core::MAX_TRACKS.saturating_sub(existing);
        if needed > free {
            let message = format!(
                "This import needs {needed} track(s) but only {free} of {} are free. \
                 Turn off some instruments{} or enable \"Replace current tracks\".",
                daw_core::MAX_TRACKS,
                if options.include_muted_audio_stems {
                    " or the muted A/B audio stems"
                } else {
                    ""
                }
            );
            self.audio_to_midi.error = Some(message.clone());
            self.set_status(message, true, ui_time);
            self.audio_to_midi.review = Some(review);
            return;
        }
        // Copy only the media this import uses out of the scratch space
        // into project-owned storage (beside the project once saved;
        // "Collect media" moves it into Media/ like recordings).
        // Nothing is created on disk for a MIDI/GM-only import.
        let media_dir = crate::recording::recordings_dir(self.current_project_path.as_deref())
            .join("Audio to MIDI");
        let result = match daw_engine::adopt_import_media(
            &review.result,
            &options.track_choices,
            options.include_muted_audio_stems,
            &media_dir,
        ) {
            Ok(adopted) => adopted,
            Err(err) => {
                let message = format!("Could not copy stem audio into the project: {err}");
                self.audio_to_midi.error = Some(message.clone());
                self.set_status(message, true, ui_time);
                self.audio_to_midi.review = Some(review);
                return;
            }
        };
        self.snapshot_clap_states_into_project();
        let before = self.project.clone();
        let created = apply_import_result_with_options(&mut self.project, &result, &options);
        let committed = !created.is_empty() && {
            if self.commit_edit(&before, crate::edit::Sync::NONE) {
                true
            } else {
                // Rejected as a whole (too large to save).
                self.sync_selection_bounds();
                self.audio_to_midi.error =
                    Some("The import is too large to save; deselect some instruments.".to_owned());
                false
            }
        };
        if !committed {
            if created.is_empty() {
                self.project = before;
                self.sync_selection_bounds();
                let message =
                    "No tracks were added (check that at least one track is enabled)".to_owned();
                self.audio_to_midi.error = Some(message.clone());
                self.set_status(message, true, ui_time);
            }
            // Nothing references the copies made for this attempt.
            remove_adopted_media(&result);
            self.audio_to_midi.review = Some(review);
            return;
        }
        // Committed: the staged scratch space (and every stem the user did
        // not import) is deleted when `review` drops at the end.
        // The import may have pruned track-targeted MIDI mappings on
        // replace; release their CC ownership to match.
        self.sync_consumed_midi_ccs();
        self.audio_to_midi.open = false;
        self.audio_to_midi.error = None;
        self.audio_to_midi.replace_initialized = false;
        self.selected_track_id = Some(created[0]);
        self.selected_clip = first_selected_clip(&self.project, Some(created[0]));
        self.bottom_tab = crate::BottomTab::PianoRoll;
        self.editor_focus = crate::EditorFocus::PianoRoll;
        self.sync_project_to_engine(options.replace_existing_tracks, Some(ui_time));

        let note_count: usize = review
            .result
            .stems
            .iter()
            .zip(&options.track_choices)
            .filter(|(_, c)| !matches!(c, InstrumentChoice::Skip))
            .map(|(stem, _)| stem.notes.len())
            .sum();
        let tempo_note = review.result.bpm.map_or_else(
            || "tempo not detected".to_owned(),
            |bpm| format!("~{bpm:.1} BPM"),
        );
        self.set_status(
            format!(
                "Imported {}: {} track(s), {note_count} notes, {tempo_note} ({}, {})",
                review.result.title,
                created.len(),
                review.result.separator_label,
                review.result.transcriber_label
            ),
            false,
            ui_time,
        );
    }

    pub(crate) fn poll_audio_to_midi(&mut self, ui_time: f64) {
        // Batch 2: harvest a finished SoundFont download even between jobs.
        if let Some(rx) = self.audio_to_midi.sf_download_rx.take() {
            match rx.try_recv() {
                Ok(Ok(path)) => {
                    self.audio_to_midi.sf_download_cancel = None;
                    self.audio_to_midi.soundfont_path = Some(path);
                    if let Some(review) = &mut self.audio_to_midi.review {
                        for (idx, stem) in review.result.stems.iter().enumerate() {
                            let current = &review.choices[idx];
                            if matches!(
                                current,
                                InstrumentChoice::Skip
                                    | InstrumentChoice::SampledDrumKit
                                    | InstrumentChoice::AudioStem
                            ) {
                                continue;
                            }
                            review.choices[idx] = InstrumentChoice::GmSoundFont {
                                program: stem.gm_program,
                                drum_mode: stem.is_drum,
                            };
                        }
                    }
                    self.set_status("GM SoundFont ready", false, ui_time);
                }
                Ok(Err(message)) => {
                    self.audio_to_midi.sf_download_cancel = None;
                    let message = format!("SoundFont download failed: {message}");
                    self.audio_to_midi.error = Some(message.clone());
                    self.set_status(message, true, ui_time);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    self.audio_to_midi.sf_download_rx = Some(rx);
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.audio_to_midi.sf_download_cancel = None;
                }
            }
        }
        if self.audio_to_midi.job.is_none() || self.gesture_in_progress {
            return;
        }
        let (generation, cancel_requested) = {
            let Some(job) = &self.audio_to_midi.job else {
                return;
            };
            (job.project_generation, job.cancel_requested)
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
            if !cancel_requested {
                for event in &drained {
                    match event {
                        PipelineProgress::Downloading(frac) => {
                            self.audio_to_midi.stage = "Downloading / decoding…".to_owned();
                            self.audio_to_midi.progress_fraction = frac.clamp(0.0, 1.0) * 0.25;
                        }
                        PipelineProgress::SeparatingStems(frac) => {
                            self.audio_to_midi.stage = if self.audio_to_midi.mode
                                == TranscriptionMode::MuScriptorMultiInstrument
                            {
                                "Transcribing instruments (MuScriptor)…".to_owned()
                            } else {
                                "Separating 6 stems…".to_owned()
                            };
                            self.audio_to_midi.progress_fraction =
                                0.25 + frac.clamp(0.0, 1.0) * 0.40;
                        }
                        PipelineProgress::TranscribingStem(kind, frac) => {
                            self.audio_to_midi.stage = format!("Transcribing {}…", kind.label());
                            self.audio_to_midi.progress_fraction =
                                0.65 + frac.clamp(0.0, 1.0) * 0.35;
                        }
                        PipelineProgress::Warning(warning) => {
                            self.audio_to_midi.stage = warning.clone();
                        }
                        PipelineProgress::Ready(_)
                        | PipelineProgress::Cancelled
                        | PipelineProgress::Error(_) => {}
                    }
                }
            }
            return;
        }

        // Taking the job keeps its staging space alive only if the result
        // reaches review; every early return below drops (deletes) it.
        let staging = self.audio_to_midi.job.take().and_then(|job| job.staging);
        self.audio_to_midi.progress_fraction = 0.0;
        self.audio_to_midi.stage.clear();

        if cancel_requested
            || drained
                .iter()
                .any(|event| matches!(event, PipelineProgress::Cancelled))
        {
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
                "The project changed while analyzing; the result was discarded. Run again."
                    .to_owned(),
            );
            self.set_status("Import discarded: project changed", true, ui_time);
            return;
        }

        // Batch 2/3 smart defaults: sampled kit for drums when extracted,
        // GM SoundFont when available, otherwise the sculpted built-in.
        let sf2_ready = self.audio_to_midi.soundfont_path.is_some();
        let choices: Vec<InstrumentChoice> = result
            .stems
            .iter()
            .map(|s| {
                if s.kind == MidiStemKind::Drums && s.extracted_drum_kit.is_some() {
                    InstrumentChoice::SampledDrumKit
                } else if s.kind == MidiStemKind::Vocals && s.audio_stem_path.is_some() {
                    // A sung vocal as synth MIDI is rarely wanted; keep the
                    // real voice by default (editable in the review step).
                    InstrumentChoice::AudioStem
                } else if sf2_ready {
                    InstrumentChoice::GmSoundFont {
                        program: s.gm_program,
                        drum_mode: s.is_drum,
                    }
                } else {
                    InstrumentChoice::BuiltIn(s.role)
                }
            })
            .collect();
        let any_notes = result.stems.iter().any(|s| !s.notes.is_empty());
        let enabled: Vec<bool> = result
            .stems
            .iter()
            .map(|s| !any_notes || !s.notes.is_empty())
            .collect();
        self.audio_to_midi.review = Some(PendingReview {
            result: *result,
            choices,
            enabled,
            _staging: staging,
        });
        self.audio_to_midi.open = true;
        self.audio_to_midi.error = None;
        self.set_status(
            "Analysis complete — review and choose instruments",
            false,
            ui_time,
        );
    }

    pub(crate) fn draw_audio_to_midi_panel(&mut self, ctx: &egui::Context, ui_time: f64) {
        if !self.audio_to_midi.open {
            self.audio_to_midi.replace_initialized = false;
            return;
        }
        crate::modal_focus::claim_modal_keyboard(ctx);
        if !self.audio_to_midi.replace_initialized {
            self.audio_to_midi.replace_existing = is_unmodified_starter_project(self);
            self.audio_to_midi.replace_initialized = true;
        }

        let discovered_instruments: Vec<ClapPluginConfig> = self
            .clap
            .discovered
            .iter()
            .filter(|p| p.is_instrument)
            .map(|p| ClapPluginConfig {
                bundle_path: p.path.to_string_lossy().into_owned(),
                plugin_id: p.id.clone(),
                plugin_name: p.name.clone(),
                ..Default::default()
            })
            .collect();

        let mut start_clicked = false;
        let mut apply_clicked = false;
        let mut back_clicked = false;
        let mut browse_clicked = false;
        let mut cancel_clicked = false;
        let mut close_clicked = false;
        let mut sf_download_clicked = false;

        let modal = egui::Modal::new(egui::Id::unique("audio_to_midi_import")).show(ctx, |ui| {
            ui.set_width(540.0);
            let reviewing = self.audio_to_midi.review.is_some();
            ui.label(
                crate::theme::heading(if reviewing {
                    "Review & Choose Instruments"
                } else {
                    "Import Audio / YouTube to MIDI"
                })
                .size(16.0),
            );
            ui.add_space(4.0);

            if let Some(review) = &mut self.audio_to_midi.review {
                let tempo_str = review.result.bpm.map_or_else(
                    || "Unknown BPM".to_owned(),
                    |bpm| format!("{bpm:.1} BPM"),
                );
                let key_str = review
                    .result
                    .detected_key
                    .map_or_else(String::new, |k| format!(" · Key: {}", k.label()));
                ui.label(
                    egui::RichText::new(format!(
                        "{} · {:.1}s · {} · {} · {}{}",
                        review.result.title,
                        review.result.duration_secs,
                        tempo_str,
                        review.result.separator_label,
                        review.result.transcriber_label,
                        key_str
                    ))
                    .size(11.5)
                    .color(crate::theme::palette::TEXT_MUTED),
                );
                for warning in &review.result.warnings {
                    ui.label(
                        egui::RichText::new(warning)
                            .size(11.5)
                            .color(ui.visuals().error_fg_color),
                    );
                }
                ui.add_space(6.0);
                // Batch 2: one-click GM SoundFont download when none is cached.
                if self.audio_to_midi.soundfont_path.is_none() {
                    egui::Frame::new()
                        .fill(crate::theme::palette::BG2)
                        .corner_radius(6.0)
                        .inner_margin(egui::Margin::symmetric(8, 6))
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    "Realistic GM instruments need a SoundFont: download \
                                     MuseScore General (MIT, ~215 MB) for pianos, guitars, \
                                     strings & drums.",
                                );
                                if self.audio_to_midi.sf_download_rx.is_some() {
                                    let frac = f32::from_bits(
                                        self.audio_to_midi
                                            .sf_download_progress
                                            .load(Ordering::Relaxed),
                                    )
                                    .clamp(0.0, 1.0);
                                    ui.add(
                                        egui::ProgressBar::new(frac)
                                            .desired_width(140.0)
                                            .text(format!("{:.0}%", frac * 100.0)),
                                    );
                                } else if ui
                                    .add(crate::theme::Button::new("Download SoundFont").small())
                                    .clicked()
                                {
                                    sf_download_clicked = true;
                                }
                            });
                        });
                    ui.add_space(6.0);
                }
                // Batch 3: one-click instrumentation palettes for every track.
                ui.horizontal_wrapped(|ui| {
                    ui.label("Assign all:");
                    if ui
                        .add_enabled(
                            self.audio_to_midi.soundfont_path.is_some(),
                            crate::theme::Button::new("GM SoundFont").small(),
                        )
                        .clicked()
                    {
                        for (i, stem) in review.result.stems.iter().enumerate() {
                            review.choices[i] = InstrumentChoice::GmSoundFont {
                                program: stem.gm_program,
                                drum_mode: stem.is_drum,
                            };
                        }
                    }
                    if ui
                        .add(crate::theme::Button::new("Auto-Match CLAPs").small())
                        .on_hover_text("Match each track to your installed third-party CLAP plug-ins (falls back to GM/Built-in)")
                        .clicked()
                    {
                        let gm_ready = self.audio_to_midi.soundfont_path.is_some();
                        for (i, stem) in review.result.stems.iter().enumerate() {
                            // No qualifying plug-in: an explicit GM/built-in
                            // fallback, never a random unrelated instrument.
                            review.choices[i] = crate::clap_matcher::match_installed_clap(
                                stem.role,
                                stem.gm_program,
                                &self.clap.discovered,
                            )
                            .unwrap_or(if gm_ready {
                                InstrumentChoice::GmSoundFont {
                                    program: stem.gm_program,
                                    drum_mode: stem.is_drum,
                                }
                            } else {
                                InstrumentChoice::BuiltIn(stem.role)
                            });
                        }
                    }
                    if ui
                        .add(crate::theme::Button::new("Built-in Synths").small())
                        .clicked()
                    {
                        for (i, stem) in review.result.stems.iter().enumerate() {
                            review.choices[i] = InstrumentChoice::BuiltIn(stem.role);
                        }
                    }
                });
                ui.add_space(8.0);
                egui::ScrollArea::vertical()
                    .max_height(360.0)
                    .show(ui, |ui| {
                        for (idx, stem) in review.result.stems.iter().enumerate() {
                            egui::Frame::new()
                                .fill(crate::theme::palette::BG2)
                                .corner_radius(6.0)
                                .inner_margin(egui::Margin::symmetric(8, 6))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.checkbox(&mut review.enabled[idx], "");
                                        ui.vertical(|ui| {
                                            ui.label(egui::RichText::new(&stem.name).strong());
                                            let pan_label = crate::mixer::format_pan(stem.profile.pan);
                                            let bend_info = if stem.control_events.is_empty() {
                                                ""
                                            } else {
                                                " · pitch bend"
                                            };
                                            ui.label(
                                                egui::RichText::new(format!(
                                                    "{} · {} notes · {:.0} LUFS · {}{}",
                                                    stem.kind.label(),
                                                    stem.notes.len(),
                                                    stem.profile.integrated_lufs.max(-60.0),
                                                    pan_label,
                                                    bend_info
                                                ))
                                                .size(11.0)
                                                .color(crate::theme::palette::TEXT_FAINT),
                                            );
                                        });
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                let current = &mut review.choices[idx];
                                                egui::ComboBox::from_id_salt((
                                                    "a2m_inst_choice",
                                                    idx,
                                                ))
                                                .width(210.0)
                                                .selected_text(choice_label(current))
                                                .show_ui(ui, |ui| {
                                                    if stem.extracted_drum_kit.is_some() {
                                                        ui.selectable_value(
                                                            current,
                                                            InstrumentChoice::SampledDrumKit,
                                                            "Sampled Drum Kit from Song (Drum Rack)",
                                                        );
                                                    }
                                                    if stem.audio_stem_path.is_some() {
                                                        ui.selectable_value(
                                                            current,
                                                            InstrumentChoice::AudioStem,
                                                            "Keep as Original Audio Stem",
                                                        );
                                                    }
                                                    if self.audio_to_midi.soundfont_path.is_some() {
                                                        ui.separator();
                                                        ui.label(
                                                            egui::RichText::new("GM SoundFont")
                                                                .small()
                                                                .strong(),
                                                        );
                                                        if stem.is_drum {
                                                            ui.selectable_value(
                                                                current,
                                                                InstrumentChoice::GmSoundFont {
                                                                    program: 0,
                                                                    drum_mode: true,
                                                                },
                                                                "GM Drum Kit (Standard)",
                                                            );
                                                            ui.selectable_value(
                                                                current,
                                                                InstrumentChoice::GmSoundFont {
                                                                    program: 25,
                                                                    drum_mode: true,
                                                                },
                                                                "GM Drum Kit (808 / Electronic)",
                                                            );
                                                        } else {
                                                            for (prog, name) in
                                                                daw_plugins::GM_PROGRAM_NAMES
                                                                    .iter()
                                                                    .enumerate()
                                                            {
                                                                ui.selectable_value(
                                                                    current,
                                                                    InstrumentChoice::GmSoundFont {
                                                                        program: prog as u8,
                                                                        drum_mode: false,
                                                                    },
                                                                    *name,
                                                                );
                                                            }
                                                        }
                                                    }
                                                    ui.separator();
                                                    ui.label(
                                                        egui::RichText::new("Built-in Sculpted")
                                                            .small()
                                                            .strong(),
                                                    );
                                                    for role in InstrumentRole::ALL {
                                                        let opt = InstrumentChoice::BuiltIn(role);
                                                        ui.selectable_value(
                                                            current,
                                                            opt,
                                                            role.label(),
                                                        );
                                                    }
                                                    if !discovered_instruments.is_empty() {
                                                        ui.separator();
                                                        ui.label(
                                                            egui::RichText::new(
                                                                "Installed CLAP Instruments",
                                                            )
                                                            .small()
                                                            .strong(),
                                                        );
                                                        for cfg in &discovered_instruments {
                                                            let opt =
                                                                InstrumentChoice::Clap(cfg.clone());
                                                            ui.selectable_value(
                                                                current,
                                                                opt,
                                                                format!("CLAP: {}", cfg.plugin_name),
                                                            );
                                                        }
                                                    }
                                                });
                                            },
                                        );
                                    });
                                });
                            ui.add_space(4.0);
                        }
                    });

                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.checkbox(
                        &mut self.audio_to_midi.replace_existing,
                        "Replace current tracks",
                    )
                    .on_hover_text(
                        "Clears existing tracks (like the starter demo) and sets project BPM & loop to the song",
                    );
                    ui.checkbox(&mut self.audio_to_midi.adopt_bpm, "Adopt BPM");
                    ui.checkbox(&mut self.audio_to_midi.align_to_beat, "Align beat 1");
                    ui.checkbox(
                        &mut self.audio_to_midi.match_mix_levels,
                        "Match stem volume & pan",
                    );
                    ui.checkbox(
                        &mut self.audio_to_midi.include_muted_audio_stems,
                        "Add muted original audio stems (A/B compare)",
                    );
                    if !review.result.tempo_points.is_empty() {
                        ui.checkbox(
                            &mut self.audio_to_midi.follow_tempo_drift,
                            "Follow tempo drift (tempo map)",
                        );
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Quantize");
                    let current = (
                        self.audio_to_midi.quantize_strength,
                        self.audio_to_midi.quantize_per_instrument,
                    );
                    egui::ComboBox::from_id_salt("a2m_quantize_review")
                        .selected_text(quantize_label(current.0, current.1))
                        .show_ui(ui, |ui| {
                            for (strength, per_instrument) in
                                [(0.0, false), (0.0, true), (0.5, false), (1.0, false)]
                            {
                                let selected = (current.0 - strength).abs() < 1e-6
                                    && current.1 == per_instrument;
                                if ui
                                    .selectable_label(
                                        selected,
                                        quantize_label(strength, per_instrument),
                                    )
                                    .clicked()
                                {
                                    self.audio_to_midi.quantize_strength = strength;
                                    self.audio_to_midi.quantize_per_instrument = per_instrument;
                                }
                            }
                        });
                });
                if let Some(error) = &self.audio_to_midi.error {
                    ui.add_space(6.0);
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
                ui.add_space(10.0);
                crate::theme::footer(ui, |ui| {
                    use crate::theme::{Button, Kind};
                    let any_enabled = review.enabled.iter().any(|&on| on);
                    if ui
                        .add_enabled(any_enabled, Button::primary("Add to Project").min_width(110.0))
                        .clicked()
                    {
                        apply_clicked = true;
                    }
                    if ui.add(Button::new("Back").kind(Kind::Ghost)).clicked() {
                        back_clicked = true;
                    }
                    if ui.add(Button::new("Close").kind(Kind::Ghost)).clicked() {
                        close_clicked = true;
                    }
                });
                return;
            }

            ui.label(
                egui::RichText::new(
                    "Separates the song into 6 stems (Drums, Bass, Guitar, Piano, Synth/Other, \
                     Vocals), transcribes each with pitch bend & dynamics, and lets you pick \
                     instruments before adding to your project.",
                )
                .color(crate::theme::palette::TEXT_MUTED),
            );
            ui.add_space(8.0);

            if !cfg!(any(
                feature = "onnx",
                feature = "cuda",
                feature = "directml",
                feature = "coreml",
                feature = "rocm",
                feature = "migraphx"
            )) {
                egui::Frame::new()
                    .fill(crate::theme::role::DANGER_CONTAINER)
                    .corner_radius(6.0)
                    .inner_margin(egui::Margin::symmetric(8, 6))
                    .show(ui, |ui| {
                        ui.label(
                            egui::RichText::new(
                                "ONNX neural models are disabled in this build — using basic DSP \
                                 fallback. For studio-quality 6-stem HTDemucs + Basic Pitch, run \
                                 with: cargo run -p daw-ui --features onnx (or cuda/rocm on supported GPUs)",
                            )
                            .size(11.5)
                            .color(crate::theme::role::ON_DANGER_CONTAINER),
                        );
                    });
                ui.add_space(8.0);
            }

            let running = self.audio_to_midi.is_running();
            let cancelling = self
                .audio_to_midi
                .job
                .as_ref()
                .is_some_and(|job| job.cancel_requested);

            egui::ScrollArea::vertical()
                .max_height(460.0)
                .show(ui, |ui| {
                    ui.set_width(516.0);
                    ui.add_enabled_ui(!running, |ui| {
                        ui.horizontal(|ui| {
                            ui.label("YouTube URL");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.audio_to_midi.url)
                                    .hint_text("https://www.youtube.com/watch?v=…")
                                    .desired_width(360.0),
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
                                egui::RichText::new(name)
                                    .color(crate::theme::palette::TEXT_MUTED),
                            );
                            if ui.button("Browse…").clicked() {
                                browse_clicked = true;
                            }
                        });
                        ui.add_space(6.0);
                        egui::ComboBox::from_label("Transcription engine")
                            .selected_text(match self.audio_to_midi.mode {
                                TranscriptionMode::SixStemHybrid => {
                                    "6-Stem HTDemucs + Basic Pitch + OaF Drums (MIT/Apache)"
                                }
                                TranscriptionMode::MuScriptorMultiInstrument => {
                                    "MuScriptor Multi-Instrument — experimental (up to 35 instruments · CC BY-NC 4.0)"
                                }
                            })
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut self.audio_to_midi.mode,
                                    TranscriptionMode::SixStemHybrid,
                                    "6-Stem HTDemucs + Basic Pitch + OaF Drums (MIT/Apache)",
                                )
                                .on_hover_text(
                                    "Separates 6 clean audio stems (lets you keep real vocal audio & sample the song's drum kit) + pitch bend.",
                                );
                                if cfg!(any(
                                    feature = "onnx",
                                    feature = "cuda",
                                    feature = "directml",
                                    feature = "coreml",
                                    feature = "rocm",
                                    feature = "migraphx"
                                )) {
                                    ui.selectable_value(
                                        &mut self.audio_to_midi.mode,
                                        TranscriptionMode::MuScriptorMultiInstrument,
                                        "MuScriptor Multi-Instrument — experimental (up to 35 instruments · CC BY-NC 4.0)",
                                    )
                                    .on_hover_text(
                                        "Kyutai × Mirelo × IRCAM 103M transformer (~412 MB download). Transcribes piano, guitars, bass, strings, brass, reeds, choir, synths & drums directly. Non-commercial weights (CC BY-NC 4.0).",
                                    );
                                } else {
                                    ui.label(
                                        "MuScriptor (requires an ONNX build: --features onnx)",
                                    );
                                }
                            });
                        ui.add_space(6.0);
                        ui.add_enabled_ui(
                            self.audio_to_midi.mode == TranscriptionMode::SixStemHybrid,
                            |ui| {
                        ui.label(egui::RichText::new("Stems to extract (6-stem)").strong());
                        ui.horizontal_wrapped(|ui| {
                            ui.checkbox(&mut self.audio_to_midi.stem_drums, "Drums");
                            ui.checkbox(&mut self.audio_to_midi.stem_bass, "Bass");
                            ui.checkbox(&mut self.audio_to_midi.stem_guitar, "Guitar");
                            ui.checkbox(&mut self.audio_to_midi.stem_piano, "Piano");
                            ui.checkbox(&mut self.audio_to_midi.stem_other, "Other / Synth");
                            ui.checkbox(&mut self.audio_to_midi.stem_vocals, "Vocals");
                        });
                            },
                        );
                        if self.audio_to_midi.mode == TranscriptionMode::MuScriptorMultiInstrument {
                            ui.label(
                                egui::RichText::new(
                                    "Stem selection is ignored in MuScriptor mode (it transcribes the full mix).",
                                )
                                .small()
                                .color(crate::theme::palette::TEXT_MUTED),
                            );
                        }
                        ui.add_space(4.0);
                        ui.label(egui::RichText::new("Transcription & Mix").strong());
                        ui.add_enabled_ui(
                            self.audio_to_midi.mode == TranscriptionMode::SixStemHybrid,
                            |ui| {
                        ui.add(
                            egui::Slider::new(&mut self.audio_to_midi.onset_threshold, 0.05..=0.95)
                                .text("Onset threshold"),
                        );
                        ui.add(
                            egui::Slider::new(&mut self.audio_to_midi.frame_threshold, 0.05..=0.9)
                                .text("Frame threshold"),
                        );
                        let min_ms = self.audio_to_midi.min_note_secs * 1000.0;
                        ui.add(
                            egui::Slider::new(&mut self.audio_to_midi.min_note_secs, 0.02..=0.5)
                                .text(format!("Min note length ({min_ms:.0} ms)")),
                        );
                            },
                        );
                        ui.horizontal_wrapped(|ui| {
                            ui.checkbox(
                                &mut self.audio_to_midi.replace_existing,
                                "Replace current tracks",
                            );
                            ui.checkbox(&mut self.audio_to_midi.adopt_bpm, "Adopt BPM");
                            ui.checkbox(&mut self.audio_to_midi.align_to_beat, "Align beat 1");
                            ui.checkbox(
                                &mut self.audio_to_midi.prune_out_of_key_bleed,
                                "Clean out-of-key bleed",
                            )
                            .on_hover_text(
                                "Detect the song key and softly prune short, quiet out-of-key bleed notes",
                            );
                            ui.add_enabled(
                                self.audio_to_midi.mode == TranscriptionMode::SixStemHybrid,
                                egui::Checkbox::new(
                                    &mut self.audio_to_midi.keep_stem_audio,
                                    "Offer stem audio & sampled drum kit",
                                ),
                            )
                            .on_hover_text(
                                "Keeps the separated stem audio while you review, so a stem can stay as real audio \
                                 or the song's own drum hits can become a Drum Rack. Only what you import is \
                                 copied next to the project; the rest is deleted. Turn off for MIDI-only imports.",
                            );
                        });
                    });

                    if running {
                        ui.add_space(8.0);
                        let percent = self.audio_to_midi.progress_fraction * 100.0;
                        ui.add(
                            egui::ProgressBar::new(self.audio_to_midi.progress_fraction)
                                .desired_width(516.0)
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
                let has_stems = !self.audio_to_midi.enabled_stems().is_empty()
                    || self.audio_to_midi.mode
                        == TranscriptionMode::MuScriptorMultiInstrument;
                let can_start = !running && self.audio_to_midi.has_source() && has_stems;
                if ui
                    .add_enabled(can_start, Button::primary("Analyze").min_width(92.0))
                    .clicked()
                {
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
        if apply_clicked {
            self.commit_reviewed_import(ui_time);
        }
        if back_clicked {
            self.audio_to_midi.review = None;
        }
        if cancel_clicked {
            self.audio_to_midi.cancel();
            self.audio_to_midi.stage = "Cancelling…".to_owned();
        }
        if browse_clicked {
            self.files.picker = Some(FilePicker::AudioToMidiAudio);
        }
        if sf_download_clicked {
            self.audio_to_midi.start_soundfont_download();
        }
        if close_clicked || (modal.should_close() && !self.audio_to_midi.is_running()) {
            self.audio_to_midi.open = false;
        }
    }
}

fn quantize_label(strength: f32, per_instrument: bool) -> &'static str {
    if per_instrument {
        "Per instrument (drums 100%, bass/keys/guitar 50%, vocals/other 25%)"
    } else if strength <= 0.01 {
        "Off (original feel)"
    } else if strength < 0.85 {
        "Gentle (50% to 1/16)"
    } else {
        "Strict (100% 1/16)"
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
    // that would download ~258 MB of models during `cargo test`. The engine
    // layer covers the ONNX path with its own ignored smoke tests.
    #[cfg(not(feature = "onnx"))]
    #[test]
    fn panel_import_lands_tracks_and_one_undo_step() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("beat.wav");
        write_tone_wav(&path);

        let mut app = DawApp::new();
        // Imported media lands beside the (saved) project, not in the
        // user's data folder.
        app.current_project_path = Some(dir.path().join("Song.overdaw"));
        let track_count_before = app.project.tracks.len();
        app.audio_to_midi.set_file_path(path);
        app.audio_to_midi.stem_bass = false;
        app.audio_to_midi.stem_guitar = false;
        app.audio_to_midi.stem_piano = false;
        app.audio_to_midi.stem_vocals = false;
        app.audio_to_midi.replace_existing = false;
        app.start_audio_to_midi_import(0.0);
        assert!(app.audio_to_midi.is_running(), "worker started");
        let staging = app
            .audio_to_midi
            .job
            .as_ref()
            .and_then(|job| job.staging.as_ref())
            .map(|dir| dir.path().to_path_buf())
            .expect("stem audio is staged in scratch space");
        assert!(
            !staging.starts_with(daw_engine::audio_to_midi::model_cache_dir()),
            "never in the OS model cache"
        );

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
        // Batch 1 parks the result in the review step; committing it applies
        // the import as one undo step.
        assert!(app.audio_to_midi.review.is_some(), "review pending");
        app.commit_reviewed_import(0.1);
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
        // The drum stem carries a drum instrument: the Batch 2 sampled kit
        // (Drum Rack) when extraction found clean hits in this tone, else
        // the built-in GM drum instrument.
        let drums = new_tracks
            .iter()
            .find(|track| track.name == "Drums")
            .expect("drums track");
        let drum_plugin = drums
            .clap_instrument
            .as_ref()
            .map(|cfg| cfg.plugin_id.as_str());
        assert!(
            matches!(
                drum_plugin,
                Some(daw_plugins::DRUMS_ID) | Some(daw_plugins::DRUM_RACK_ID)
            ),
            "drums track uses a drum instrument, got {drum_plugin:?}"
        );
        // Every referenced sample is project media that outlives the
        // scratch space, which is gone once the import is committed.
        if let Some(cfg) = &drums.clap_instrument {
            for sample in daw_engine::sample_refs::sample_ref_paths(&cfg.plugin_id, &cfg.state_blob)
            {
                assert!(
                    std::path::Path::new(&sample).starts_with(dir.path()),
                    "{sample} is project media"
                );
                assert!(std::path::Path::new(&sample).is_file());
            }
        }
        assert!(!staging.exists(), "scratch stems deleted after the import");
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
        app.audio_to_midi.stem_guitar = false;
        app.audio_to_midi.stem_piano = false;
        app.audio_to_midi.stem_vocals = false;
        app.audio_to_midi.replace_existing = false;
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
        assert!(app.audio_to_midi.review.is_some(), "review pending");
        app.commit_reviewed_import(0.1);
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
            beat_phase_secs: 0.0,
            duration_secs: 0.0,
            stems: Vec::new(),
            separator_label: "stub".to_owned(),
            transcriber_label: "stub".to_owned(),
            detected_key: None,
            tempo_points: Vec::new(),
            warnings: Vec::new(),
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
            staging: None,
        });
    }

    #[test]
    fn cancelled_or_failed_jobs_delete_their_staged_stems() {
        for event in [
            PipelineProgress::Cancelled,
            PipelineProgress::Error("boom".to_owned()),
        ] {
            let mut app = DawApp::new();
            fake_job(&mut app, event, false, 0);
            let staging = tempfile::tempdir().unwrap();
            let staged = staging.path().join("stems").join("song-drums.wav");
            std::fs::create_dir_all(staged.parent().unwrap()).unwrap();
            std::fs::write(&staged, b"x").unwrap();
            let root = staging.path().to_path_buf();
            app.audio_to_midi.job.as_mut().unwrap().staging = Some(staging);
            app.poll_audio_to_midi(0.0);
            assert!(!app.audio_to_midi.is_running());
            assert!(!root.exists(), "staged stems removed");
        }
    }

    #[test]
    fn import_larger_than_the_free_track_slots_is_refused_whole() {
        let mut app = DawApp::new();
        while app.project.add_track("Filler").is_some() {}
        let tracks_before = app.project.tracks.len();
        let mut result = empty_result();
        result.duration_secs = 2.0;
        let stem = daw_engine::audio_to_midi::StemTranscription {
            kind: MidiStemKind::Bass,
            name: "Bass".to_owned(),
            role: InstrumentRole::classify(MidiStemKind::Bass, &Default::default()),
            gm_program: 33,
            is_drum: false,
            profile: Default::default(),
            notes: Vec::new(),
            control_events: Vec::new(),
            audio_stem_path: None,
            extracted_drum_kit: None,
        };
        result.stems = vec![stem.clone(), stem];
        app.audio_to_midi.replace_existing = false;
        app.audio_to_midi.review = Some(PendingReview {
            choices: vec![InstrumentChoice::BuiltIn(result.stems[0].role); 2],
            enabled: vec![true, true],
            result,
            _staging: None,
        });
        app.commit_reviewed_import(0.0);
        assert_eq!(
            app.project.tracks.len(),
            tracks_before,
            "nothing partially added"
        );
        assert!(
            app.audio_to_midi.review.is_some(),
            "review kept for adjustment"
        );
        let error = app.audio_to_midi.error.clone().unwrap_or_default();
        assert!(error.contains("needs 2 track(s)"), "{error}");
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
        app.audio_to_midi.replace_existing = false;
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

    #[test]
    fn rejected_audio_to_midi_import_keeps_project_engine_and_review() {
        use crate::edit::tests::{attach_engine, dense_app, engine_ids, project_ids};
        let mut app = dense_app(70_000);
        let mut engine = attach_engine(&mut app);
        let before = app.project.clone();
        let mut result = empty_result();
        result.bpm = Some(120.0);
        result.duration_secs = 8.0;
        let notes: Vec<daw_engine::audio_to_midi::TranscribedNote> = (0..70_000)
            .map(|i| daw_engine::audio_to_midi::TranscribedNote {
                pitch: 21 + (i % 88) as u8,
                velocity: 90,
                start_secs: f64::from(i) * 0.0001,
                end_secs: f64::from(i) * 0.0001 + 0.05,
                pitch_bend: None,
            })
            .collect();
        result.stems = vec![daw_engine::audio_to_midi::StemTranscription {
            kind: MidiStemKind::Piano,
            name: "Piano".to_owned(),
            role: InstrumentRole::classify(MidiStemKind::Piano, &Default::default()),
            gm_program: 0,
            is_drum: false,
            profile: Default::default(),
            notes,
            control_events: Vec::new(),
            audio_stem_path: None,
            extracted_drum_kit: None,
        }];
        app.audio_to_midi.replace_existing = false;
        app.audio_to_midi.review = Some(PendingReview {
            choices: vec![InstrumentChoice::BuiltIn(result.stems[0].role)],
            enabled: vec![true],
            result,
            _staging: None,
        });
        app.commit_reviewed_import(0.0);
        assert!(app.last_edit_rejected);
        assert!(!crate::projects_differ_ignoring_runtime(
            &before,
            &app.project
        ));
        assert_eq!(engine_ids(&mut engine), project_ids(&app));
        assert!(app.audio_to_midi.review.is_some(), "review kept to adjust");
        assert_eq!(app.history.undo_len(), 0);
    }

    #[test]
    fn abandoning_a_running_job_keeps_staging_until_the_worker_exits() {
        let mut app = DawApp::new();
        let (tx, rx) = std::sync::mpsc::channel::<PipelineProgress>();
        let staging = tempfile::tempdir().unwrap();
        let root = staging.path().to_path_buf();
        let cancel = Arc::new(AtomicBool::new(false));
        app.audio_to_midi.job = Some(AudioToMidiJob {
            progress: rx,
            cancel: Arc::clone(&cancel),
            cancel_requested: false,
            project_generation: app.project_generation,
            staging: Some(staging),
        });
        // A "worker" still writing stems when the panel is abandoned.
        let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
        let stems = root.join("stems");
        let worker = std::thread::spawn(move || {
            go_rx.recv().unwrap();
            std::fs::create_dir_all(&stems).unwrap();
            std::fs::write(stems.join("drums.wav"), b"late write").unwrap();
            let _ = tx.send(PipelineProgress::Cancelled);
            // `tx` drops here: the worker thread is done.
        });
        app.audio_to_midi.abandon();
        assert!(cancel.load(Ordering::Relaxed), "cancellation requested");
        assert!(root.exists(), "not deleted under the running worker");
        go_tx.send(()).unwrap();
        worker.join().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while root.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            !root.exists(),
            "removed once the worker exited, late files included"
        );
    }
}
````

### FILE `crates/daw-ui/src/clap_ui.rs` (1782 lines, 80.2 KB)

````rust
//! CLAP plug-in rack, discovery, and parameter editor.

use std::collections::HashMap;
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

use daw_core::ClapPluginConfig;
use daw_engine::DiscoveredClapPlugin;
use daw_engine::clap_host::{ClapPluginRole, ClapTrackCommand, LoadedClapPlugin};
use eframe::egui;

use crate::{ClapSlot, DawApp, MountedClapRecord, plugin_worker, theme, timeline};

/// A structural edit to a track's insert chain, applied after plug-in states are saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChainEdit {
    Remove,
    MoveUp,
    MoveDown,
}

/// Everything the app tracks about hosted CLAP plug-ins: the scanned catalog, live
/// instances and the track slots they are mounted in, and the open editor's state.
pub(crate) struct ClapHosting {
    pub(crate) discovered: Vec<DiscoveredClapPlugin>,
    pub(crate) scan_rx: Option<mpsc::Receiver<Vec<DiscoveredClapPlugin>>>,
    /// A background scan already ran to relink foreign plug-in paths.
    pub(crate) auto_scanned: bool,
    pub(crate) editor_slot: Option<(u64, ClapPluginRole)>,
    pub(crate) param_filter: String,
    /// `(instance_id, fetched_at, params)` for the open CLAP editor. Listing parameters
    /// crosses the plugin ABI and allocates per parameter, so it is refreshed a few times
    /// a second instead of every frame.
    pub(crate) param_cache: Option<(u64, f64, Vec<daw_engine::ClapParamInfo>)>,
    pub(crate) instances: HashMap<u64, LoadedClapPlugin>,
    pub(crate) mounted: HashMap<ClapSlot, MountedClapRecord>,
    pub(crate) restarting: HashMap<u64, ClapSlot>,
    pub(crate) inactive: Vec<(ClapSlot, LoadedClapPlugin)>,
    pub(crate) error: Option<String>,
    pub(crate) sync_pending: bool,
    /// Slots still waiting to mount: `sync_clap_plugins_to_engine` mounts
    /// within a per-frame time budget and `logic` continues the rest on
    /// the following frames, so opening a heavy project never freezes the
    /// window for every plug-in at once.
    pub(crate) mount_backlog: bool,
    /// Slots whose mount failed, with the `(bundle_path, plugin_id)` that
    /// failed. Backlog continuations skip them (no retry every frame);
    /// every normal sync clears this and retries, as before.
    pub(crate) failed_mounts: HashMap<ClapSlot, (String, String)>,
    /// Pre-mount safety checks of third-party plug-ins.
    pub(crate) probes: crate::plugin_probe::PluginProbes,
    /// Slots held back by a safety check: `(probe key, failure message)`;
    /// no message = the check is still running. Rebuilt on every sync.
    pub(crate) probe_held: HashMap<ClapSlot, (String, Option<String>)>,
    /// Factory presets for the open editor's plug-in (loaded on open).
    pub(crate) factory_presets: Vec<daw_engine::clap_host::FactoryPresetInfo>,
    /// User presets for the open editor's plug-in.
    pub(crate) user_presets: Vec<(String, Vec<u8>)>,
    /// Plug-in id the cached preset lists belong to.
    pub(crate) presets_for: Option<String>,
    /// Selected preset index in the combined factory+user list.
    pub(crate) preset_index: Option<usize>,
    /// Inline "save preset" name draft.
    pub(crate) preset_draft: String,
    pub(crate) preset_saving: bool,
}

impl Default for ClapHosting {
    fn default() -> Self {
        Self {
            discovered: daw_engine::clap_host::builtin_clap_plugins(),
            scan_rx: None,
            auto_scanned: false,
            editor_slot: None,
            param_filter: String::new(),
            param_cache: None,
            instances: HashMap::new(),
            mounted: HashMap::new(),
            restarting: HashMap::new(),
            inactive: Vec::new(),
            error: None,
            sync_pending: false,
            mount_backlog: false,
            failed_mounts: HashMap::new(),
            probes: crate::plugin_probe::PluginProbes::load(
                crate::plugin_probe::PluginProbes::default_path(),
            ),
            probe_held: HashMap::new(),
            factory_presets: Vec::new(),
            user_presets: Vec::new(),
            presets_for: None,
            preset_index: None,
            preset_draft: String::new(),
            preset_saving: false,
        }
    }
}

impl DawApp {
    pub(super) fn poll_clap_scan(&mut self, ctx: &egui::Context, ui_time: f64) {
        let Some(rx) = &self.clap.scan_rx else {
            return;
        };
        match rx.try_recv() {
            Ok(found) => {
                let count = found.len();
                self.clap.discovered = found;
                self.clap.scan_rx = None;
                self.set_status(
                    format!("Scanned CLAP plugins: found {count}"),
                    false,
                    ui_time,
                );
                // Plug-ins that failed to load from a foreign path may now
                // resolve by ID; remount them.
                if self.relink_plugins_to_local_installs(ui_time) > 0 {
                    self.sync_clap_plugins_to_engine(Some(ui_time));
                }
            }
            Err(mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(50));
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.clap.scan_rx = None;
            }
        }
    }

    pub(super) fn draw_clap_rack_section(&mut self, ui: &mut egui::Ui, ui_time: f64) -> bool {
        let Some(track_id) = self.active_track_id() else {
            return false;
        };
        let sc_tracks: Vec<(u64, String)> = self
            .project
            .tracks
            .iter()
            .filter(|t| t.id != track_id && !t.is_return())
            .map(|t| (t.id, t.name.clone()))
            .collect();
        let Some(track) = self.project.track_mut(track_id) else {
            return false;
        };

        let mut retry = false;
        let scanning = self.clap.scan_rx.is_some();
        ui.horizontal(|ui| {
            ui.label(theme::micro_heading("Insert FX"));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if scanning {
                    ui.spinner();
                    ui.weak("Scanning…");
                } else if ui
                    .add(
                        theme::Button::new("Scan")
                            .small()
                            .kind(theme::Kind::Ghost)
                            .tooltip("Search the standard CLAP folders for plug-ins"),
                    )
                    .clicked()
                {
                    let (tx, rx) = mpsc::channel();
                    self.clap.scan_rx = Some(rx);
                    std::thread::spawn(move || {
                        let _ = tx.send(plugin_worker::scan());
                    });
                }
                if self.clap.error.is_some()
                    && ui.add(theme::Button::new("Retry").small()).clicked()
                {
                    retry = true;
                }
            });
        });

        let mut changed = false;
        let mut open_editor: Option<(u64, ClapPluginRole)> = None;
        let mut toggle_window: Option<(u64, String)> = None;
        let track_name = track.name.clone();
        // The chain is edited as a list of optional slots: each existing effect, plus an
        // empty "add" slot while there is room. Removing or reordering is applied after the
        // loop so plug-in states can be saved first (their slot indices change).
        let effect_count = track.clap_effects.len();
        // Which plug-in sits in each automation slot before this frame's edits.
        let mut effect_slots: Vec<Option<ClapPluginConfig>> =
            track.clap_effects.drain(..).map(Some).collect();
        if effect_slots.len() < daw_core::MAX_TRACK_EFFECTS {
            effect_slots.push(None);
        }
        let mut chain_edit: Option<(usize, ChainEdit)> = None;
        for (index, slot) in effect_slots.iter_mut().enumerate() {
            let role = ClapPluginRole::Effect(index as u8);
            if index < effect_count {
                let Some(cfg) = slot.as_mut() else {
                    continue;
                };
                let mounted = self.clap.mounted.contains_key(&(track_id, role));
                let instance_id = self
                    .clap
                    .mounted
                    .get(&(track_id, role))
                    .map(|record| record.instance_id);
                let window = instance_id
                    .and_then(|id| self.clap.instances.get_mut(&id))
                    .map(|loaded| (loaded.has_editor(), loaded.editor_open()));
                let mut replacement = None;
                egui::Frame::new()
                    .fill(theme::palette::BG0)
                    .corner_radius(egui::CornerRadius::same(8))
                    .inner_margin(egui::Margin::symmetric(8, 6))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let mut active = !cfg.bypassed;
                            let active_label = if active { "Active" } else { "Bypassed" };
                            if ui
                                .add(
                                    theme::Switch::new(&mut active)
                                        .text(active_label)
                                        .tooltip("Insert effect active"),
                                )
                                .changed()
                            {
                                cfg.bypassed = !active;
                                changed = true;
                            }
                            let plugin_name = if cfg.plugin_name.is_empty() {
                                cfg.plugin_id.clone()
                            } else {
                                cfg.plugin_name.clone()
                            };
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(plugin_name)
                                        .family(theme::semibold())
                                        .size(13.0)
                                        .color(theme::palette::TEXT),
                                )
                                .truncate(),
                            );
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let menu_resp = ui.add(
                                    theme::Button::icon(theme::Icon::MoreVert)
                                        .small()
                                        .kind(theme::Kind::Ghost)
                                        .accessible_label("Insert effect controls")
                                        .tooltip("Insert effect controls"),
                                );
                                egui::Popup::menu(&menu_resp).show(|ui| {
                                    ui.set_min_width(210.0);
                                    theme::menu_button(
                                        ui,
                                        theme::Button::new("Replace…").small(),
                                        |ui| {
                                            let mut any = false;
                                            for plugin in self
                                                .clap
                                                .discovered
                                                .iter()
                                                .filter(|plugin| plugin.is_effect)
                                            {
                                                any = true;
                                                let selected = cfg.plugin_id == plugin.id
                                                    && Path::new(&cfg.bundle_path) == plugin.path;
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
                                                    replacement = Some(Some(ClapPluginConfig {
                                                        bundle_path: plugin.path.to_string_lossy().into_owned(),
                                                        plugin_id: plugin.id.clone(),
                                                        plugin_name: plugin.name.clone(),
                                                        ..ClapPluginConfig::default()
                                                    }));
                                                    ui.close();
                                                }
                                            }
                                            if !any {
                                                ui.weak("No effects listed. Use Scan to search the CLAP folders.");
                                            }
                                        },
                                    );
                                    let has_sidechain = cfg.plugin_id == "org.overdaw.compressor"
                                        || self.clap.discovered.iter().any(|plugin| {
                                            plugin.id == cfg.plugin_id
                                                && plugin.has_sidechain
                                        })
                                        || instance_id.is_some_and(|id| {
                                            self.clap
                                                .instances
                                                .get(&id)
                                                .is_some_and(|loaded| loaded.has_sidechain())
                                        });
                                    if has_sidechain {
                                        let current_name = cfg
                                            .sidechain_track_id
                                            .and_then(|sid| {
                                                sc_tracks
                                                    .iter()
                                                    .find(|(id, _)| *id == sid)
                                                    .map(|(_, name)| name.clone())
                                            })
                                            .unwrap_or_else(|| "None".to_owned());
                                        theme::menu_button(
                                            ui,
                                            theme::Button::new(format!(
                                                "Sidechain Input ▸ {current_name}"
                                            ))
                                            .small(),
                                            |ui| {
                                                ui.set_min_width(190.0);
                                                if ui
                                                    .selectable_label(
                                                        cfg.sidechain_track_id.is_none(),
                                                        "None",
                                                    )
                                                    .clicked()
                                                {
                                                    cfg.sidechain_track_id = None;
                                                    changed = true;
                                                    ui.close();
                                                }
                                                for (sid, sname) in &sc_tracks {
                                                    if ui
                                                        .selectable_label(
                                                            cfg.sidechain_track_id == Some(*sid),
                                                            sname,
                                                        )
                                                        .clicked()
                                                    {
                                                        cfg.sidechain_track_id = Some(*sid);
                                                        changed = true;
                                                        ui.close();
                                                    }
                                                }
                                            },
                                        );
                                    }
                                    if ui
                                        .add_enabled(
                                            index > 0,
                                            egui::Button::new(
                                                egui::RichText::new("Move Earlier").color(
                                                    if index > 0 {
                                                        theme::palette::TEXT
                                                    } else {
                                                        theme::palette::TEXT_FAINT
                                                    },
                                                ),
                                            ),
                                        )
                                        .clicked()
                                    {
                                        chain_edit = Some((index, ChainEdit::MoveUp));
                                        ui.close();
                                    }
                                    if ui
                                        .add_enabled(
                                            index + 1 < effect_count,
                                            egui::Button::new(
                                                egui::RichText::new("Move Later").color(
                                                    if index + 1 < effect_count {
                                                        theme::palette::TEXT
                                                    } else {
                                                        theme::palette::TEXT_FAINT
                                                    },
                                                ),
                                            ),
                                        )
                                        .clicked()
                                    {
                                        chain_edit = Some((index, ChainEdit::MoveDown));
                                        ui.close();
                                    }
                                    ui.separator();
                                    if ui
                                        .add(egui::Button::new(
                                            egui::RichText::new("Remove Insert")
                                                .color(theme::role::ON_DANGER_CONTAINER),
                                        ))
                                        .clicked()
                                    {
                                        chain_edit = Some((index, ChainEdit::Remove));
                                        ui.close();
                                    }
                                });
                            });
                        });
                        ui.horizontal_wrapped(|ui| {
                            use theme::{Button, Icon, OnStyle};
                            let (has_window, window_open) = window.unwrap_or((false, false));
                            if ui
                                .add_enabled(
                                    has_window,
                                    Button::new("Window")
                                        .with_icon(Icon::Window)
                                        .small()
                                        .toggled(window_open, theme::role::ACCENT, OnStyle::Tint),
                                )
                                .on_hover_text("Show or hide the plug-in's own editor window")
                                .on_disabled_hover_text(if mounted {
                                    "This plug-in has no editor window; use Parameters… instead"
                                } else {
                                    "Audio output must be active to open the plug-in"
                                })
                                .clicked()
                                && let Some(id) = instance_id
                            {
                                let name = if cfg.plugin_name.is_empty() {
                                    &cfg.plugin_id
                                } else {
                                    &cfg.plugin_name
                                };
                                toggle_window = Some((
                                    id,
                                    format!("{name} — {track_name} (Insert {})", index + 1),
                                ));
                            }
                            if ui
                                .add_enabled(mounted, Button::new("Parameters…").small())
                                .on_hover_text("Edit this plug-in's parameters as sliders")
                                .on_disabled_hover_text("Audio output must be active to edit plugin")
                                .clicked()
                            {
                                open_editor = Some((track_id, role));
                            }

                        });
                    });
                if let Some(config) = replacement {
                    *slot = config;
                    changed = true;
                }
            } else {
                // The empty add slot: one full-width dashed button.
                let resp = theme::dashed_button(ui, "Add Insert Effect…");
                let mut replacement = None;
                egui::Popup::menu(&resp).show(|ui| {
                    ui.set_min_width(220.0);
                    let mut any = false;
                    for plugin in self
                        .clap
                        .discovered
                        .iter()
                        .filter(|plugin| plugin.is_effect)
                    {
                        any = true;
                        if ui
                            .selectable_label(false, &plugin.name)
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
                        {
                            replacement = Some(Some(ClapPluginConfig {
                                bundle_path: plugin.path.to_string_lossy().into_owned(),
                                plugin_id: plugin.id.clone(),
                                plugin_name: plugin.name.clone(),
                                ..ClapPluginConfig::default()
                            }));
                            ui.close();
                        }
                    }
                    if !any {
                        ui.weak("No effects listed. Use Scan to search the CLAP folders.");
                    }
                });
                if let Some(config) = replacement {
                    *slot = config;
                    changed = true;
                }
            }
        }

        // Put the edited slots back on the track, then apply any remove / reorder.
        // Snapshot live state first so a same-frame replacement's undo
        // restores the replaced plug-in's settings, not stale blobs.
        self.snapshot_clap_states_into_project();
        if let Some(track) = self.project.track_mut(track_id) {
            track.clap_effects = effect_slots.into_iter().flatten().collect();
        }
        // A replaced plug-in is a new instance (uid 0): lanes, modulator
        // targets and MIDI mappings of the old one are dropped by uid.
        self.project.normalize_plugin_refs();
        if let Some((index, edit)) = chain_edit {
            self.snapshot_clap_states_into_project();
            if let Some(track) = self.project.track_mut(track_id) {
                let len = track.clap_effects.len();
                match edit {
                    ChainEdit::Remove if index < len => {
                        match self.clap.editor_slot {
                            Some((owner, daw_engine::clap_host::ClapPluginRole::Effect(i)))
                                if owner == track_id && usize::from(i) == index =>
                            {
                                self.clap.editor_slot = None;
                            }
                            Some((owner, daw_engine::clap_host::ClapPluginRole::Effect(i)))
                                if owner == track_id && usize::from(i) > index =>
                            {
                                self.clap.editor_slot = Some((
                                    track_id,
                                    daw_engine::clap_host::ClapPluginRole::Effect(i - 1),
                                ));
                            }
                            _ => {}
                        }
                        track.clap_effects.remove(index);
                    }
                    ChainEdit::MoveUp if index > 0 && index < len => {
                        match self.clap.editor_slot {
                            Some((owner, daw_engine::clap_host::ClapPluginRole::Effect(i)))
                                if owner == track_id && usize::from(i) == index =>
                            {
                                self.clap.editor_slot = Some((
                                    track_id,
                                    daw_engine::clap_host::ClapPluginRole::Effect(
                                        (index - 1) as u8,
                                    ),
                                ));
                            }
                            Some((owner, daw_engine::clap_host::ClapPluginRole::Effect(i)))
                                if owner == track_id && usize::from(i) == index - 1 =>
                            {
                                self.clap.editor_slot = Some((
                                    track_id,
                                    daw_engine::clap_host::ClapPluginRole::Effect(index as u8),
                                ));
                            }
                            _ => {}
                        }
                        track.clap_effects.swap(index - 1, index);
                    }
                    ChainEdit::MoveDown if index + 1 < len => {
                        match self.clap.editor_slot {
                            Some((owner, daw_engine::clap_host::ClapPluginRole::Effect(i)))
                                if owner == track_id && usize::from(i) == index =>
                            {
                                self.clap.editor_slot = Some((
                                    track_id,
                                    daw_engine::clap_host::ClapPluginRole::Effect(
                                        (index + 1) as u8,
                                    ),
                                ));
                            }
                            Some((owner, daw_engine::clap_host::ClapPluginRole::Effect(i)))
                                if owner == track_id && usize::from(i) == index + 1 =>
                            {
                                self.clap.editor_slot = Some((
                                    track_id,
                                    daw_engine::clap_host::ClapPluginRole::Effect(index as u8),
                                ));
                            }
                            _ => {}
                        }
                        track.clap_effects.swap(index, index + 1);
                    }
                    _ => {}
                }
                changed = true;
            }
            // References follow their plug-in by uid through the reorder;
            // the removed insert's references are dropped.
            self.project.normalize_plugin_refs();
        }
        if let Some(slot) = open_editor {
            self.clap.editor_slot = Some(slot);
        }
        if let Some((id, title)) = toggle_window {
            self.toggle_clap_window(id, &title, ui_time);
        }
        if changed || retry {
            self.sync_clap_plugins_to_engine(Some(ui_time));
        }
        if changed {
            // Parameter lanes follow their plug-ins through the chain.
            self.sync_sequence_to_engine();
            // Modulators target plug-in slots too; without this they keep
            // pointing at the pre-reorder slot until an unrelated edit.
            self.sync_modulators_to_engine();
        }
        if let Some(err) = &self.clap.error {
            ui.colored_label(ui.visuals().error_fg_color, err);
        }
        changed
    }

    /// Shows or hides a mounted plug-in's native editor window by instance id.
    pub(super) fn toggle_clap_window(&mut self, id: u64, title: &str, ui_time: f64) {
        if let Some(loaded) = self.clap.instances.get_mut(&id) {
            if loaded.editor_open() {
                loaded.close_editor();
            } else if let Err(err) = loaded.open_editor(title) {
                let message = format!("{}: {err}", loaded.plugin_name);
                self.clap.error = Some(message.clone());
                self.set_status(message, true, ui_time);
            }
        }
    }

    /// "Load SoundFont…" row for the GM Player, shown in both the device
    /// chain and the floating Parameters window. Swapping the file keeps
    /// every other GM setting (program, bank, mix) from the current blob.
    pub(super) fn draw_gm_soundfont_controls(
        &mut self,
        ui: &mut egui::Ui,
        track_id: u64,
        role: ClapPluginRole,
        cfg: &daw_core::ClapPluginConfig,
        ui_time: f64,
    ) -> bool {
        if cfg.plugin_id != daw_plugins::GM_PLAYER_ID {
            return false;
        }
        let mut picked: Option<std::path::PathBuf> = None;
        ui.horizontal(|ui| {
            let stored = daw_plugins::gm_soundfont_path(&cfg.state_blob);
            let label = stored.as_deref().unwrap_or("No SoundFont stored");
            ui.label(
                egui::RichText::new(label)
                    .small()
                    .color(ui.visuals().weak_text_color()),
            )
            .on_hover_text(
                stored
                    .as_deref()
                    .unwrap_or("Automatic discovery will load a SoundFont when one is installed"),
            );
            if ui
                .button("Load SoundFont…")
                .on_hover_text("Choose a .sf2 file for this GM Player")
                .clicked()
            {
                picked = rfd::FileDialog::new()
                    .add_filter("SoundFont2", &["sf2"])
                    .set_title("Load SoundFont")
                    .pick_file();
            }
        });
        let Some(path) = picked else {
            return false;
        };
        let (program, drum_mode, bank, reverb, chorus, level) =
            daw_plugins::gm_state_params(&cfg.state_blob);
        let blob: Vec<u8> = daw_plugins::pack_gm_state(
            &path.to_string_lossy(),
            program,
            drum_mode,
            bank,
            reverb,
            chorus,
            level,
        );
        self.edit(crate::edit::Sync::PLUGINS, |app| {
            let slot = match role {
                ClapPluginRole::Instrument => None,
                ClapPluginRole::Effect(index) => Some(usize::from(index)),
            };
            if track_id == daw_core::MASTER_BUS_ID {
                if let Some(index) = slot
                    && let Some(master_cfg) = app.project.master_effects.get_mut(index)
                {
                    master_cfg.state_blob = blob.clone().into();
                }
            } else if let Some(track) = app.project.track_mut(track_id) {
                match slot {
                    None => {
                        if let Some(inst) = &mut track.clap_instrument {
                            inst.state_blob = blob.clone().into();
                        }
                    }
                    Some(index) => {
                        if let Some(fx) = track.clap_effects.get_mut(index) {
                            fx.state_blob = blob.clone().into();
                        }
                    }
                }
            }
        });
        self.set_status(
            format!("SoundFont loaded: {}", path.display()),
            false,
            ui_time,
        );
        true
    }

    pub(super) fn draw_clap_editor_window(&mut self, ctx: &egui::Context, ui_time: f64) {
        let Some((track_id, role)) = self.clap.editor_slot else {
            return;
        };
        // Escape is suppressed globally while this window is open (see
        // keyboard_input), so the window itself must consume it to close.
        if crate::modal_focus::escape_closes_dialog(self, ctx) {
            self.clap.editor_slot = None;
            return;
        }
        if self
            .project
            .track(track_id)
            .is_some_and(daw_core::Track::is_frozen)
        {
            self.clap.editor_slot = None;
            return;
        }
        let Some(rec) = self.clap.mounted.get(&(track_id, role)) else {
            self.clap.editor_slot = None;
            return;
        };
        let instance_id = rec.instance_id;
        let plugin_id = rec.config.plugin_id.clone();
        // Lazily load factory + user presets when the editor opens on a plug-in.
        if self.clap.presets_for.as_deref() != Some(plugin_id.as_str()) {
            self.clap.factory_presets = daw_engine::clap_host::factory_presets(&plugin_id);
            self.clap.user_presets = load_user_presets(&plugin_id);
            self.clap.presets_for = Some(plugin_id.clone());
            self.clap.preset_index = None;
            self.clap.preset_saving = false;
        }
        let plugin_name = if rec.config.plugin_name.is_empty() {
            rec.config.plugin_id.clone()
        } else {
            rec.config.plugin_name.clone()
        };
        let track_name = if track_id == daw_core::MASTER_BUS_ID {
            "Master".to_owned()
        } else {
            self.project
                .track(track_id)
                .map(|t| t.name.clone())
                .unwrap_or_else(|| format!("Track {track_id}"))
        };
        let role_label = match role {
            ClapPluginRole::Instrument => "Instrument",
            ClapPluginRole::Effect(_) => "Insert Effect",
        };
        const PARAM_REFRESH_SECS: f64 = 0.25;
        let stale = self
            .clap
            .param_cache
            .as_ref()
            .is_none_or(|(id, fetched, _)| {
                // Mid-drag, a fresh read could return the value before the audio thread
                // applied the edit and make the slider jump back.
                *id != instance_id
                    || (!self.param_gesture_active(crate::edit::ParamGestureKey::ClapWindow)
                        && ui_time - fetched >= PARAM_REFRESH_SECS)
            });
        if stale {
            let fresh = self
                .clap
                .instances
                .get_mut(&instance_id)
                .map(|loaded| loaded.list_params())
                .unwrap_or_default();
            self.clap.param_cache = Some((instance_id, ui_time, fresh));
        }
        let (fetched_at, mut params) = self
            .clap
            .param_cache
            .take()
            .map_or((ui_time, Vec::new()), |(_, fetched, params)| {
                (fetched, params)
            });

        let mut open = true;
        let mut bypass_changed = false;
        let mut preset_apply_index: Option<usize> = None;
        let mut save_preset_requested = false;
        let mut edited_params: Vec<(u32, f64)> = Vec::new();
        let mut midi_learn_param: Option<u32> = None;
        let mut reset_param: Option<(u32, f64)> = None;
        let mut param_held = false;
        let mut automate: Option<daw_core::ParamLane> = None;
        let automation_slot = match role {
            ClapPluginRole::Instrument => 0,
            ClapPluginRole::Effect(i) => i + 1,
        };
        let automated: Vec<(u32, bool)> = if track_id == daw_core::MASTER_BUS_ID {
            self.project
                .master_param_automation
                .iter()
                .filter(|p| p.slot == automation_slot)
                .map(|p| (p.param_id, p.lane.is_active()))
                .collect()
        } else {
            self.project
                .track(track_id)
                .map(|t| {
                    t.param_automation
                        .iter()
                        .filter(|p| p.slot == automation_slot)
                        .map(|p| (p.param_id, p.lane.is_active()))
                        .collect()
                })
                .unwrap_or_default()
        };

        egui::Window::new(format!("{plugin_name} ({track_name} · {role_label})"))
            .id(egui::Id::NULL.with("clap_plugin_editor_window"))
            .open(&mut open)
            .collapsible(false)
            .default_width(380.0)
            .max_height((ctx.input(|i| i.content_rect().height()) - 100.0).max(200.0))
            .show(ctx, |ui| {
                if plugin_id == daw_plugins::GM_PLAYER_ID {
                    let gm_cfg = if track_id == daw_core::MASTER_BUS_ID {
                        match role {
                            ClapPluginRole::Effect(index) => self
                                .project
                                .master_effects
                                .get(usize::from(index))
                                .cloned(),
                            ClapPluginRole::Instrument => None,
                        }
                    } else {
                        self.project.track(track_id).and_then(|track| match role {
                            ClapPluginRole::Instrument => track.clap_instrument.clone(),
                            ClapPluginRole::Effect(index) => {
                                track.clap_effects.get(usize::from(index)).cloned()
                            }
                        })
                    };
                    if let Some(gm_cfg) = gm_cfg {
                        self.draw_gm_soundfont_controls(ui, track_id, role, &gm_cfg, ui_time);
                        ui.separator();
                    }
                }
                // Preset bar: factory + user presets, prev/next, save, and
                // (for the sampler) loading an audio file as the sample.
                {
                    let factory_count = self.clap.factory_presets.len();
                    let total = factory_count + self.clap.user_presets.len();
                    let current_name = self
                        .clap
                        .preset_index
                        .filter(|&index| index < total)
                        .map_or_else(
                            || "Preset…".to_owned(),
                            |index| {
                                if index < factory_count {
                                    self.clap.factory_presets[index].name.clone()
                                } else {
                                    self.clap.user_presets[index - factory_count].0.clone()
                                }
                            },
                        );
                    ui.horizontal(|ui| {
                        ui.label("Preset:");
                        let mut chosen: Option<usize> = None;
                        theme::Dropdown::new("clap_preset", current_name)
                            .small()
                            .width(150.0)
                            .tooltip("Factory and user presets for this plug-in")
                            .show(ui, |ui| {
                                for (index, preset) in
                                    self.clap.factory_presets.iter().enumerate()
                                {
                                    if ui
                                        .selectable_label(
                                            self.clap.preset_index == Some(index),
                                            &preset.name,
                                        )
                                        .clicked()
                                    {
                                        chosen = Some(index);
                                        ui.close();
                                    }
                                }
                                if !self.clap.user_presets.is_empty() {
                                    ui.separator();
                                    ui.label("User");
                                }
                                for (offset, (name, _)) in
                                    self.clap.user_presets.iter().enumerate()
                                {
                                    let index = factory_count + offset;
                                    if ui
                                        .selectable_label(
                                            self.clap.preset_index == Some(index),
                                            name,
                                        )
                                        .clicked()
                                    {
                                        chosen = Some(index);
                                        ui.close();
                                    }
                                }
                                if total == 0 {
                                    ui.weak("No presets available for this plug-in.");
                                }
                            });
                        if let Some(index) = chosen {
                            self.clap.preset_index = Some(index);
                            preset_apply_index = Some(index);
                        }
                        if total > 0 {
                            if ui
                                .add(theme::Button::new("<").small().tooltip("Previous preset"))
                                .clicked()
                            {
                                let next = match self.clap.preset_index {
                                    Some(index) if index > 0 => index - 1,
                                    _ => total - 1,
                                };
                                self.clap.preset_index = Some(next);
                                preset_apply_index = Some(next);
                            }
                            if ui
                                .add(theme::Button::new(">").small().tooltip("Next preset"))
                                .clicked()
                            {
                                let next = match self.clap.preset_index {
                                    Some(index) => (index + 1) % total,
                                    None => 0,
                                };
                                self.clap.preset_index = Some(next);
                                preset_apply_index = Some(next);
                            }
                        }
                        if plugin_id == "org.overdaw.sampler"
                            && ui
                                .add(
                                    theme::Button::new("Load Sample…")
                                        .small()
                                        .tooltip("Replace the sampler's audio with a WAV/FLAC/MP3/OGG file"),
                                )
                                .clicked()
                        {
                            self.files.picker = Some(
                                crate::project_files::FilePicker::LoadSampleAudio(track_id, role),
                            );
                        }
                        if ui
                            .add(
                                theme::Button::new("Save Preset…")
                                    .small()
                                    .tooltip("Save the plug-in's current state as a user preset"),
                            )
                            .clicked()
                        {
                            self.clap.preset_saving = !self.clap.preset_saving;
                        }
                    });
                    if self.clap.preset_saving {
                        ui.horizontal(|ui| {
                            ui.label("Name:");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.clap.preset_draft)
                                    .desired_width(160.0)
                                    .hint_text("Preset name"),
                            );
                            if ui.add(theme::Button::primary("Save").small()).clicked() {
                                save_preset_requested = true;
                            }
                        });
                    }
                    ui.separator();
                }
                ui.horizontal(|ui| {
                    if let Some(cfg) =
                        project_plugin_slot_mut(&mut self.project, track_id, role)
                    {
                        bypass_changed = ui
                            .add(theme::Switch::new(&mut cfg.bypassed).text("Bypass"))
                            .changed();
                    }
                    ui.separator();
                    ui.label("Filter:");
                    ui.text_edit_singleline(&mut self.clap.param_filter);
                });
                ui.separator();

                if params.is_empty() {
                    ui.weak("This CLAP plugin exposes no editable parameters.");
                } else {
                    let needle = self.clap.param_filter.trim().to_ascii_lowercase();
                    egui::ScrollArea::vertical()
                        .id_salt("clap_param_editor_scroll")
                        .show(ui, |ui| {
                            for p in &mut params {
                                if !needle.is_empty()
                                    && !p.name.to_ascii_lowercase().contains(&needle)
                                    && !p.module.to_ascii_lowercase().contains(&needle)
                                {
                                    continue;
                                }
                                let title = if p.module.is_empty() {
                                    p.name.clone()
                                } else {
                                    format!("{} / {}", p.module, p.name)
                                };
                                ui.horizontal(|ui| {
                                    let lane = automated.iter().find(|(id, _)| *id == p.id).map(|(_, active)| *active);
                                    let tip = match lane {
                                        Some(true) => "Automated (Read): show its lane in the arrangement",
                                        Some(false) => "Has an automation lane (Off): show it in the arrangement",
                                        None => "Automate this parameter: adds a lane to the track in the arrangement",
                                    };
                                    let mut auto_btn = theme::Button::icon(theme::Icon::Automation).small().tooltip(tip);
                                    if let Some(active) = lane {
                                        auto_btn = auto_btn.toggled(
                                            true,
                                            egui::Color32::from_rgb(196, 150, 255),
                                            if active { theme::OnStyle::Solid } else { theme::OnStyle::Tint },
                                        );
                                    }
                                    let auto_enabled = !p.is_readonly;
                                    if ui.add_enabled(auto_enabled, auto_btn).clicked() {
                                        let mut lane = daw_core::ParamLane { plugin_uid: 0,
                                            slot: automation_slot,
                                            param_id: p.id,
                                            name: p.name.clone(),
                                            min: p.min_value,
                                            max: p.max_value,
                                            stepped: p.is_stepped,
                                            lane: daw_core::AutomationLane { enabled: true, points: Vec::new() },
                                        };
                                        let start = lane.normalize(p.value);
                                        lane.lane.insert_point(0, start);
                                        automate = Some(lane);
                                    }
                                    ui.add_sized([140.0, 20.0], egui::Label::new(title).truncate());
                                    let mut val = p.value;
                                    let changed = if p.is_stepped
                                        && (p.min_value - 0.0).abs() < 1e-6
                                        && (p.max_value - 1.0).abs() < 1e-6
                                    {
                                        let mut on = val >= 0.5;
                                        let resp = ui.add_enabled(
                                            !p.is_readonly,
                                            egui::Checkbox::without_text(&mut on),
                                        );
                                        if self.midi_learn_mode {
                                            let target = daw_core::MidiLearnTarget::ClapParam {
                                                track_id,
                                                slot: automation_slot,
                                                param_id: p.id,
                                                plugin_uid: 0,
                                            };
                                            crate::midi_learn::paint_learn_overlay(
                                                ui,
                                                resp.rect,
                                                self.midi_learn_target.as_ref() == Some(&target),
                                                crate::midi_learn::mapping_badge_for(
                                                    &self.project,
                                                    &target,
                                                )
                                                .as_deref(),
                                            );
                                            if resp.clicked() {
                                                midi_learn_param = Some(p.id);
                                            }
                                        }
                                        if resp.changed() {
                                            val = if on { 1.0 } else { 0.0 };
                                            true
                                        } else {
                                            false
                                        }
                                    } else {
                                        let mut val_f = val as f32;
                                        let live = crate::midi_learn::param_live_value(
                                            &self.project,
                                            track_id,
                                            automation_slot,
                                            p.id,
                                            self.transport.playhead_tick,
                                        );
                                        let mut slider = theme::Slider::new(
                                            &mut val_f,
                                            (p.min_value as f32)..=(p.max_value as f32),
                                        )
                                        .reset(p.default_value as f32)
                                        .width((ui.available_width() - 90.0).max(60.0))
                                        .label(p.name.clone());
                                        if p.is_stepped {
                                            slider = slider.step_by(1.0);
                                        }
                                        if let Some(live) = live {
                                            slider = slider
                                                .automation(Some(theme::role::AUTO_PARAM))
                                                .live_value(Some(live));
                                        }
                                        let resp = ui.add_enabled(!p.is_readonly, slider);
                                        if !p.is_readonly {
                                            let param_id = p.id;
                                            let default_value = p.default_value;
                                            resp.context_menu(|ui| {
                                                if ui.button("MIDI Learn Parameter").clicked() {
                                                    midi_learn_param = Some(param_id);
                                                    ui.close();
                                                }
                                                if ui.button("Reset to Default").clicked() {
                                                    reset_param = Some((param_id, default_value));
                                                    ui.close();
                                                }
                                            });
                                        }
                                        if self.midi_learn_mode {
                                            let target = daw_core::MidiLearnTarget::ClapParam {
                                                track_id,
                                                slot: automation_slot,
                                                param_id: p.id,
                                                plugin_uid: 0,
                                            };
                                            crate::midi_learn::paint_learn_overlay(
                                                ui,
                                                resp.rect,
                                                self.midi_learn_target.as_ref() == Some(&target),
                                                crate::midi_learn::mapping_badge_for(
                                                    &self.project,
                                                    &target,
                                                )
                                                .as_deref(),
                                            );
                                            if resp.clicked() {
                                                midi_learn_param = Some(p.id);
                                            }
                                        }
                                        let primary_held = resp.is_pointer_button_down_on()
                                            && ui.input(|i| i.pointer.primary_down());
                                        param_held |= primary_held || resp.dragged();
                                        if resp.changed() {
                                            val = f64::from(val_f);
                                        }
                                        if resp.dragged() || primary_held {
                                            let normalize = |value: f64| {
                                                if p.max_value > p.min_value {
                                                    ((value - p.min_value)
                                                        / (p.max_value - p.min_value))
                                                        .clamp(0.0, 1.0)
                                                        as f32
                                                } else {
                                                    0.0
                                                }
                                            };
                                            let kind = crate::auto_write::AutoLaneKind::Param {
                                                slot: automation_slot,
                                                param_id: p.id,
                                                min: p.min_value,
                                                max: p.max_value,
                                                stepped: p.is_stepped,
                                                name: p.name.clone(),
                                            };
                                            // `p.value` is still the pre-edit
                                            // value: Touch's return target.
                                            self.pending_auto_origin = Some((
                                                track_id,
                                                kind.clone(),
                                                normalize(p.value),
                                            ));
                                            self.auto_write_request =
                                                Some((track_id, kind, normalize(val)));
                                        }
                                        resp.changed()
                                    };
                                    if changed {
                                        p.value = val;
                                        edited_params.push((p.id, val));
                                    }
                                    ui.label(egui::RichText::new(&p.display).small().monospace());
                                });
                            }
                        });
                }
            });

        if open {
            self.clap.param_cache = Some((instance_id, fetched_at, params));
        } else {
            self.clap.editor_slot = None;
        }
        // Right-click MIDI Learn / Reset from a parameter slider (UX 1.2).
        // The reset rides the normal edited-params path below (gesture
        // snapshot, lane switch-off, SetParam) like a slider edit.
        if let Some(pid) = midi_learn_param {
            self.midi_learn_mode = true;
            self.arm_midi_learn(
                daw_core::MidiLearnTarget::ClapParam {
                    track_id,
                    slot: automation_slot,
                    param_id: pid,
                    plugin_uid: 0,
                },
                ui_time,
            );
        }
        if let Some(reset) = reset_param {
            edited_params.push(reset);
        }
        // This window draws after the frame's undo bookkeeping, so it records its own steps.
        if let Some(index) = preset_apply_index {
            let factory_count = self.clap.factory_presets.len();
            let blob = if index < factory_count {
                self.clap
                    .factory_presets
                    .get(index)
                    .map(|preset| preset.state_blob.clone())
            } else {
                self.clap
                    .user_presets
                    .get(index - factory_count)
                    .map(|(_, state)| state.clone())
            };
            if let Some(blob) = blob {
                let before = self.project.clone();
                if let Some(cfg) = project_plugin_slot_mut(&mut self.project, track_id, role) {
                    // Parameter-only factory presets must not wipe a
                    // loaded sample: keep the current extra payload.
                    let merged = daw_plugins::merge_preset_state(&cfg.state_blob, &blob);
                    cfg.state_blob = merged.into();
                }
                self.commit_edit(&before, crate::edit::Sync::CLAP);
            }
        }
        if save_preset_requested {
            let name = self.clap.preset_draft.trim().to_owned();
            let state = self
                .clap
                .instances
                .get_mut(&instance_id)
                .and_then(|loaded| loaded.save_state().ok());
            match (name.is_empty(), state) {
                (true, _) => {
                    self.set_status("Name the preset first", true, ui_time);
                }
                (false, Some(state)) => match save_user_preset(&plugin_id, &name, &state) {
                    Ok(_) => {
                        self.clap.user_presets = load_user_presets(&plugin_id);
                        self.clap.preset_saving = false;
                        self.clap.preset_draft.clear();
                        self.set_status(format!("Saved preset “{name}”"), false, ui_time);
                    }
                    Err(err) => {
                        self.set_status(
                            format!("Couldn't save preset “{name}”: {err}"),
                            true,
                            ui_time,
                        );
                    }
                },
                (false, None) => {
                    self.set_status("Couldn't read the plug-in's current state", true, ui_time);
                }
            }
        }
        if bypass_changed {
            let mut before = self.project.clone();
            if let Some(cfg) = project_plugin_slot_mut(&mut before, track_id, role) {
                cfg.bypassed = !cfg.bypassed;
            }
            self.commit_edit(&before, crate::edit::Sync::CLAP);
        }
        if let Some(new_lane) = automate {
            let (new_slot, new_param_id) = (new_lane.slot, new_lane.param_id);
            let before = self.project.clone();
            let mut added = false;
            let mut full = false;
            if track_id == daw_core::MASTER_BUS_ID {
                if self
                    .project
                    .master_param_automation
                    .iter()
                    .any(|p| p.slot == new_lane.slot && p.param_id == new_lane.param_id)
                {
                    added = true;
                } else if self.project.master_param_automation.len() < daw_core::MAX_PARAM_LANES {
                    self.project.master_param_automation.push(new_lane);
                    added = true;
                } else {
                    full = true;
                }
            } else if let Some(track) = self.project.track_mut(track_id) {
                if track
                    .param_lane_index(new_lane.slot, new_lane.param_id)
                    .is_some()
                {
                    added = true;
                } else if track.param_automation.len() < daw_core::MAX_PARAM_LANES {
                    track.param_automation.push(new_lane);
                    added = true;
                } else {
                    full = true;
                }
            }
            if added {
                let param = timeline::AutoParam::Plugin {
                    slot: new_slot,
                    param_id: new_param_id,
                };
                if track_id == daw_core::MASTER_BUS_ID {
                    self.timeline.show_master_automation = true;
                    if !self.timeline.master_auto_lanes.contains(&param) {
                        self.timeline.master_auto_lanes.push(param);
                    }
                } else {
                    let lanes = self.timeline.automation_lanes.entry(track_id).or_default();
                    if !lanes.contains(&param) {
                        lanes.push(param);
                    }
                }
                if self.project != before {
                    self.commit_edit(&before, crate::edit::Sync::SEQUENCE);
                    self.set_status(
                        "Automation lane added: click in the lane to add points",
                        false,
                        ui_time,
                    );
                }
            } else if full {
                self.set_status(
                    format!(
                        "A track can automate at most {} plug-in parameters",
                        daw_core::MAX_PARAM_LANES
                    ),
                    true,
                    ui_time,
                );
            }
        }
        if (param_held || !edited_params.is_empty())
            && self.begin_param_gesture(crate::edit::ParamGestureKey::ClapWindow)
        {
            // The snapshot holds the pre-edit state (lane still Read); switching
            // the lane Off now folds into the same single undo step.
            // While Touch/Latch writing is active the lane stays enabled
            // (the write itself drives it); switching it Off mid-gesture
            // would fight the live write.
            let writing = self.project.transport.playing
                && self.timeline.auto_write_mode != crate::timeline::AutoWriteMode::Read;
            let mut switched_off = false;
            if !writing {
                for (param_id, _) in &edited_params {
                    switched_off |= switch_param_lane_off(
                        &mut self.project,
                        track_id,
                        automation_slot,
                        *param_id,
                    );
                }
            }
            if switched_off {
                // The lane switch mutated the project after the gesture's
                // snapshot and after `begin_param_gesture` rebased the frame
                // transaction; re-anchor it so the frame end does not record
                // this as a second undo step.
                self.rebase_frame_undo();
                // The engine still compiles the lane as Read until the next
                // sequence sync, and would override this hand edit within a
                // chunk. Push the recompiled sequence now (the SetParam
                // sends below then land on a lane the engine no longer
                // drives). This window draws after the frame's sync points,
                // so relying on the next frame's `timeline_dirty` is too late.
                self.sync_sequence_to_engine();
                self.set_status(
                    "Parameter edited by hand; its automation lane is Off (Read) — \
                     re-enable Read in the lane to let automation drive it again",
                    false,
                    ui_time,
                );
            }
        }
        if !edited_params.is_empty() {
            if let Some(ch) = &mut self.channels {
                for (param_id, value) in edited_params {
                    ch.clap_cmd_tx.send(ClapTrackCommand::SetParam {
                        track_id,
                        role,
                        param_id,
                        value,
                    });
                }
            }
            self.is_dirty = true;
        }
        // Gesture finished: snapshot final plug-in state into the project
        // without recording another undo step (P1-9).
        if !param_held {
            self.end_param_gesture(crate::edit::ParamGestureKey::ClapWindow);
        }
    }
}

/// OS-safe preset directory/file component: illegal characters become `_`.
fn preset_component(text: &str) -> String {
    let cleaned: String = text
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
        "preset".to_owned()
    } else {
        cleaned.to_owned()
    }
}

fn user_preset_dir(plugin_id: &str) -> Option<std::path::PathBuf> {
    crate::app_settings::data_dir()?
        .join("Presets")
        .join(preset_component(plugin_id))
        .into()
}

/// Saves a user preset JSON (`{name, plugin_id, state}`) under `dir`.
fn save_user_preset_at(
    dir: &Path,
    plugin_id: &str,
    name: &str,
    state: &[u8],
) -> std::io::Result<std::path::PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(format!("{}.json", preset_component(name)));
    let json = serde_json::json!({
        "name": name,
        "plugin_id": plugin_id,
        "state": state,
    })
    .to_string();
    daw_core::file_io::write_atomically(&path, json.as_bytes(), true)?;
    Ok(path)
}

/// Saves a user preset under the app data directory's `Presets/<plug-in>/`.
fn save_user_preset(
    plugin_id: &str,
    name: &str,
    state: &[u8],
) -> std::io::Result<std::path::PathBuf> {
    let dir = user_preset_dir(plugin_id)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no data directory"))?;
    save_user_preset_at(&dir, plugin_id, name, state)
}

/// Loads user presets (`(name, state)` sorted by name) from `dir`.
fn load_user_presets_at(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut presets = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        let Some(state) = value
            .get("state")
            .and_then(serde_json::Value::as_array)
            .map(|numbers| {
                numbers
                    .iter()
                    .filter_map(|n| n.as_u64().and_then(|v| u8::try_from(v).ok()))
                    .collect::<Vec<u8>>()
            })
        else {
            continue;
        };
        let name = value
            .get("name")
            .and_then(serde_json::Value::as_str)
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| {
                path.file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "Preset".to_owned())
            });
        presets.push((name, state));
    }
    presets.sort_by(|a, b| a.0.cmp(&b.0));
    presets
}

fn load_user_presets(plugin_id: &str) -> Vec<(String, Vec<u8>)> {
    user_preset_dir(plugin_id).map_or_else(Vec::new, |dir| load_user_presets_at(&dir))
}

/// Hand-editing a parameter overrides its automation: switch the lane Off
/// (points are kept) so the ear wins over Read. Returns whether a lane was
/// switched. Callers must snapshot the pre-edit project *before* calling
/// this, so one Undo restores both the value and Read.
pub(crate) fn switch_param_lane_off(
    project: &mut daw_core::Project,
    track_id: u64,
    slot: u8,
    param_id: u32,
) -> bool {
    let lane = if track_id == daw_core::MASTER_BUS_ID {
        project
            .master_param_automation
            .iter_mut()
            .find(|lane| lane.slot == slot && lane.param_id == param_id)
    } else {
        project.track_mut(track_id).and_then(|track| {
            track
                .param_automation
                .iter_mut()
                .find(|lane| lane.slot == slot && lane.param_id == param_id)
        })
    };
    let Some(lane) = lane else {
        return false;
    };
    if lane.lane.is_active() {
        lane.lane.enabled = false;
        true
    } else {
        false
    }
}

/// Which built-in face (if any) a plug-in id gets in the device chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BuiltinKind {
    Eq,
    Compressor,
    Limiter,
    Drums,
    DrumRack,
    Sampler,
    Other,
}

pub(crate) fn builtin_kind(plugin_id: &str) -> BuiltinKind {
    match plugin_id {
        daw_plugins::EQ_ID => BuiltinKind::Eq,
        daw_plugins::COMPRESSOR_ID => BuiltinKind::Compressor,
        daw_plugins::LIMITER_ID => BuiltinKind::Limiter,
        daw_plugins::DRUMS_ID => BuiltinKind::Drums,
        daw_plugins::DRUM_RACK_ID => BuiltinKind::DrumRack,
        daw_plugins::SAMPLER_ID => BuiltinKind::Sampler,
        _ => BuiltinKind::Other,
    }
}

/// Display name of a CLAP plug-in (its name, else its id).
pub(crate) fn plugin_label(cfg: &daw_core::ClapPluginConfig) -> &str {
    if cfg.plugin_name.is_empty() {
        &cfg.plugin_id
    } else {
        &cfg.plugin_name
    }
}

/// The plug-in config mounted in `role` on `track`, if any.
fn plugin_slot_mut(
    track: &mut daw_core::Track,
    role: ClapPluginRole,
) -> Option<&mut ClapPluginConfig> {
    match role {
        ClapPluginRole::Instrument => track.clap_instrument.as_mut(),
        ClapPluginRole::Effect(index) => track.clap_effects.get_mut(usize::from(index)),
    }
}

/// Like [`plugin_slot_mut`] but project-wide, routing the master bus to
/// `master_effects`.
pub(crate) fn project_plugin_slot_mut(
    project: &mut daw_core::Project,
    track_id: u64,
    role: ClapPluginRole,
) -> Option<&mut ClapPluginConfig> {
    if track_id == daw_core::MASTER_BUS_ID {
        return match role {
            ClapPluginRole::Effect(index) => project.master_effects.get_mut(usize::from(index)),
            ClapPluginRole::Instrument => None,
        };
    }
    let track = project.track_mut(track_id)?;
    plugin_slot_mut(track, role)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_preset_save_load_round_trips_in_a_temp_dir() {
        let dir = std::env::temp_dir().join(format!(
            "overdaw-presets-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let state = vec![1_u8, 2, 3, 250, 0, 99];
        let path = save_user_preset_at(&dir, "org.overdaw.compressor", "My Glue: Live?", &state)
            .expect("save preset");
        assert!(path.exists());
        let loaded = load_user_presets_at(&dir);
        assert_eq!(loaded, vec![("My Glue: Live?".to_owned(), state)]);
        // Illegal filename characters are sanitized on disk.
        assert!(
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .contains("My Glue_ Live_")
        );
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(preset_component("..."), "preset");
        assert_eq!(preset_component("  "), "preset");
    }

    #[test]
    fn drawing_the_rack_keeps_plugin_automation_lanes() {
        let mut app = DawApp::new();
        app.project = daw_core::Project::demo_4bar();
        let track_id = app.project.tracks[0].id;
        app.selected_track_id = Some(track_id);
        let track = app.project.track_mut(track_id).unwrap();
        track.clap_instrument = Some(ClapPluginConfig {
            bundle_path: "/nowhere/test.clap".to_owned(),
            plugin_id: "test.instrument".to_owned(),
            ..Default::default()
        });
        track.param_automation.push(daw_core::ParamLane {
            slot: 0,
            param_id: 7,
            name: "Cutoff".to_owned(),
            max: 1.0,
            ..Default::default()
        });

        let ctx = egui::Context::default();
        for _ in 0..2 {
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                app.draw_clap_rack_section(ui, 0.0);
            });
            output.textures_delta.clear();
        }
        let track = app.project.track(track_id).unwrap();
        assert_eq!(track.param_automation.len(), 1, "lane survives a redraw");
        assert!(track.clap_instrument.is_some());
    }

    fn app_with_read_lane() -> (DawApp, u64) {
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
    fn master_param_hand_edit_switches_lane_off_and_undo_restores_it() {
        let mut app = DawApp::new();
        app.project = daw_core::Project::demo_4bar();
        let mut lane = daw_core::AutomationLane {
            enabled: true,
            points: Vec::new(),
        };
        lane.insert_point(0, 0.25);
        app.project
            .master_param_automation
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

        let before = app.project.clone();
        app.history.record_snapshot(&before);
        assert!(switch_param_lane_off(
            &mut app.project,
            daw_core::MASTER_BUS_ID,
            1,
            5
        ));
        assert!(!app.project.master_param_automation[0].lane.enabled);

        let restored = app.history.undo(&app.project).unwrap();
        assert!(
            restored.master_param_automation[0].lane.enabled,
            "one Undo restores the master lane to Read"
        );
    }

    #[test]
    fn floating_param_edit_switches_lane_off_in_the_same_undo_step() {
        // The floating Parameters… window records its snapshot first (pre-edit
        // state, lane still Read), then switches the lane Off.
        let (mut app, track_id) = app_with_read_lane();
        let before = app.project.clone();
        app.history.record_snapshot(&before);
        assert!(switch_param_lane_off(&mut app.project, track_id, 1, 5));
        assert!(
            !app.project.track(track_id).unwrap().param_automation[0]
                .lane
                .enabled
        );
        assert_eq!(app.history.undo_len(), 1);

        let restored = app.history.undo(&app.project).unwrap();
        assert!(
            restored.track(track_id).unwrap().param_automation[0]
                .lane
                .enabled,
            "one Undo restores the lane to Read"
        );
        assert_eq!(app.history.undo_len(), 0);
    }

    #[test]
    fn in_frame_param_edit_switches_lane_off_without_double_recording() {
        // The in-frame (inline) ordering: the frame clone is the pre-edit
        // snapshot, so commit_frame_undo must record exactly one step.
        let (mut app, track_id) = app_with_read_lane();
        let frame_before = app.project.clone();
        assert!(switch_param_lane_off(&mut app.project, track_id, 1, 5));
        let mut gesture = false;
        crate::commit_frame_undo(
            &mut app.history,
            &mut gesture,
            &app.project,
            Some(&frame_before),
            false,
            true,
        );
        assert_eq!(app.history.undo_len(), 1);
        let restored = app.history.undo(&app.project).unwrap();
        assert!(
            restored.track(track_id).unwrap().param_automation[0]
                .lane
                .enabled,
            "one Undo restores the lane to Read"
        );
    }
}
````

### FILE `crates/daw-ui/src/plugin_worker.rs` (1126 lines, 44.3 KB)

````rust
use daw_core::Project;
use daw_engine::{
    DiscoveredClapPlugin, ExportConfig, ExportError, ExportMetadata, ExportOptions, ExportSummary,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::{Duration, Instant},
};

#[derive(Deserialize, Serialize)]
struct Render {
    project: Project,
    path: PathBuf,
    origin: Option<PathBuf>,
    config: ExportConfig,
    overwrite: bool,
    allow_missing_media: bool,
    #[serde(default)]
    track_id: Option<u64>,
    /// Stem mode: render each `(track_id, destination)` to its own file.
    #[serde(default)]
    stems: Option<Vec<(u64, PathBuf)>>,
    #[serde(default)]
    metadata: ExportMetadata,
    /// File whose appearance requests cooperative cancellation inside the
    /// worker (so a running ffmpeg grandchild is killed, not orphaned).
    #[serde(default)]
    cancel_path: Option<PathBuf>,
}

#[derive(Deserialize, Serialize)]
enum RenderResult {
    Finished(ExportSummary),
    Missing(Vec<daw_engine::MissingMedia>),
    Failed(String),
}

/// How long a plug-in bundle may take to be scanned before it counts as hung.
const SCAN_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a render may go without reporting progress before it counts as hung.
/// The clock starts at launch, so a hang during startup/setup times out too.
const EXPORT_IDLE_TIMEOUT: Duration = Duration::from_secs(120);

/// Tracks the last observed render progress and reports when it has stalled.
/// Progress only counts when it *advances*: repeating the same value does not
/// reset the idle clock, so a wedged render still times out.
struct IdleWatchdog {
    idle: Duration,
    last_advance: Instant,
    /// (written, total, rendered) — `rendered` advances through pre-roll
    /// phases where written is still zero, so slow renders don't time out.
    last_seen: Option<(u64, u64, u64)>,
}

impl IdleWatchdog {
    fn new(idle: Duration) -> Self {
        Self {
            idle,
            last_advance: Instant::now(),
            last_seen: None,
        }
    }

    /// Records what the heartbeat currently says; returns `true` when the
    /// render has been idle for at least the configured duration.
    fn observe(&mut self, now: Instant, seen: Option<(u64, u64, u64)>) -> bool {
        if seen.is_some() && seen != self.last_seen {
            self.last_seen = seen;
            self.last_advance = now;
        }
        now.duration_since(self.last_advance) >= self.idle
    }
}

fn parse_progress(text: &str) -> Option<(u64, u64, u64)> {
    let mut parts = text.trim().split('/');
    let done: u64 = parts.next()?.trim().parse().ok()?;
    let total: u64 = parts.next()?.trim().parse().ok()?;
    // Older workers wrote only done/total; rendered then defaults to done.
    let rendered: u64 = parts
        .next()
        .and_then(|part| part.trim().parse().ok())
        .unwrap_or(done);
    Some((done, total, rendered))
}

#[allow(clippy::too_many_arguments)]
fn child(
    mode: &str,
    input: &Path,
    output: &Path,
    progress: Option<&Path>,
    timeout: Option<Duration>,
    idle_timeout: Option<Duration>,
    progress_out: Option<(&std::sync::atomic::AtomicU64, &std::sync::atomic::AtomicU64)>,
    cancel: Option<&AtomicBool>,
    cancel_file: Option<&Path>,
) -> io::Result<()> {
    let mut command = Command::new(std::env::current_exe()?);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let mut command = command.arg(mode).arg(input).arg(output);
    if let Some(progress) = progress {
        command = command.arg(progress);
    }
    let mut process = command.spawn()?;
    let deadline = timeout.map(|timeout| Instant::now() + timeout);
    let mut watchdog = idle_timeout.map(IdleWatchdog::new);
    let mut last_read = Instant::now() - Duration::from_secs(1);
    // With a cancel file, first ask the worker to stop cooperatively (it
    // kills its own ffmpeg child and cleans up); only force-kill if it
    // does not exit within the grace period.
    let mut cancel_requested_at: Option<Instant> = None;
    let status = loop {
        if let Some(status) = process.try_wait()? {
            break status;
        }
        if cancel.is_some_and(|cancel| cancel.load(Ordering::Relaxed)) {
            let force_kill = match (cancel_file, cancel_requested_at) {
                (Some(path), None) => {
                    let _ = fs::write(path, b"cancel");
                    cancel_requested_at = Some(Instant::now());
                    false
                }
                (Some(_), Some(requested)) => requested.elapsed() >= Duration::from_secs(3),
                (None, _) => true,
            };
            if force_kill {
                let _ = process.kill();
                let _ = process.wait();
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "Export cancelled",
                ));
            }
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            let _ = process.kill();
            let _ = process.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Plugin worker did not finish in time",
            ));
        }
        if let (Some(watchdog), Some(progress_path)) = (&mut watchdog, progress)
            && last_read.elapsed() >= Duration::from_millis(100)
        {
            last_read = Instant::now();
            // Transient read errors (atomic replace on Windows) are ignored:
            // the next poll sees the new contents then.
            let seen = fs::read_to_string(progress_path)
                .ok()
                .and_then(|text| parse_progress(&text));
            if let (Some((done, total, _rendered)), Some((out_done, out_total))) =
                (seen, progress_out)
            {
                out_done.store(done, Ordering::Relaxed);
                out_total.store(total, Ordering::Relaxed);
            }
            if watchdog.observe(Instant::now(), seen) {
                let _ = process.kill();
                let _ = process.wait();
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!(
                        "Export stalled: no progress for {} seconds",
                        watchdog.idle.as_secs()
                    ),
                ));
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "Plugin worker exited with {status}"
        )))
    }
}

pub fn run_requested() -> Option<io::Result<()>> {
    let mut args = std::env::args_os().skip(1);
    let mode = args.next()?;
    if mode != "--scan-clap" && mode != "--render-wav" && mode != "--probe-clap" {
        return None;
    }
    Some((|| {
        let input = PathBuf::from(
            args.next()
                .ok_or_else(|| io::Error::other("Missing worker input"))?,
        );
        let output = args
            .next()
            .ok_or_else(|| io::Error::other("Missing worker output"))?;
        let progress_path = args.next().map(PathBuf::from);
        let bytes = if mode == "--scan-clap" {
            serde_json::to_vec(&daw_engine::clap_host::scan_clap_plugins_in(&[input]))?
        } else if mode == "--probe-clap" {
            // Hard stop: a hung plug-in must never outlive the check, even
            // when the app that started it has already quit (the parent's
            // own timeout only runs while the parent does). A thread can end
            // the process while the main thread is stuck inside the plug-in.
            std::thread::spawn(|| {
                std::thread::sleep(PROBE_TIMEOUT + Duration::from_secs(5));
                std::process::exit(3);
            });
            let job: ProbeJob = serde_json::from_reader(fs::File::open(input)?)?;
            let result = run_probe(&job);
            serde_json::to_vec(&ProbeReport {
                error: result.err(),
            })?
        } else {
            let job: Render = serde_json::from_reader(fs::File::open(input)?)?;
            // A heartbeat thread republishes the render counters to the
            // progress file (atomically) whenever they change, so the parent
            // can tell a slow render from a wedged one.
            let progress_done = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
            let progress_total = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
            let progress_rendered = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
            let finished = std::sync::Arc::new(AtomicBool::new(false));
            let heartbeat = progress_path.as_ref().map(|path| {
                let path = path.clone();
                let done = std::sync::Arc::clone(&progress_done);
                let total = std::sync::Arc::clone(&progress_total);
                let rendered = std::sync::Arc::clone(&progress_rendered);
                let finished = std::sync::Arc::clone(&finished);
                std::thread::spawn(move || {
                    let mut last_written: Option<(u64, u64, u64)> = None;
                    while !finished.load(Ordering::Relaxed) {
                        let total_now = total.load(Ordering::Relaxed);
                        let seen = (
                            done.load(Ordering::Relaxed),
                            total_now,
                            rendered.load(Ordering::Relaxed),
                        );
                        if (total_now > 0 || seen.2 > 0) && Some(seen) != last_written {
                            let text = format!("{}/{}/{}", seen.0, seen.1, seen.2);
                            if daw_core::file_io::write_atomically(&path, text.as_bytes(), true)
                                .is_ok()
                            {
                                last_written = Some(seen);
                            }
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                })
            });
            // Cooperative cancellation from the parent: a watcher thread
            // turns the cancel file into the flag ExportOptions polls, so
            // a running ffmpeg is killed inside this worker instead of
            // being orphaned when the parent kills us.
            let job_cancel = std::sync::Arc::new(AtomicBool::new(false));
            if let Some(cancel_path) = &job.cancel_path {
                let flag = std::sync::Arc::clone(&job_cancel);
                let path = cancel_path.clone();
                std::thread::spawn(move || {
                    while !flag.load(Ordering::Relaxed) {
                        if path.exists() {
                            flag.store(true, Ordering::Relaxed);
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(25));
                    }
                });
            }
            let options = ExportOptions {
                overwrite: job.overwrite,
                allow_missing_media: job.allow_missing_media,
                project_path: job.origin.as_deref(),
                progress_done: Some(&progress_done),
                progress_total: Some(&progress_total),
                progress_rendered: Some(&progress_rendered),
                cancel: Some(&job_cancel),
                metadata: Some(&job.metadata),
            };
            let rendered = if let Some(stems) = job.stems.clone() {
                // Stems: render each track to its own file, publishing
                // cumulative progress across the whole set.
                let rate = job.config.sample_rate.clamp(8_000, 192_000);
                let tempo = job.project.tempo_map();
                let tail_secs = if job.config.tail_secs.is_finite() {
                    job.config.tail_secs.clamp(0.0, 10.0)
                } else {
                    0.0
                };
                let tail_frames = (f64::from(tail_secs) * f64::from(rate)).round() as u64;
                // Total from each stem's own bounds (a group stem includes
                // its members), not the full project's — otherwise the
                // percentage stalls below 100% for subset stem exports.
                let total_frames: u64 = stems
                    .iter()
                    .map(|(track_id, _)| {
                        let mut single = job.project.clone();
                        let group_selected = single
                            .tracks
                            .iter()
                            .find(|track| track.id == *track_id)
                            .is_some_and(|track| track.is_group());
                        single.tracks.retain(|track| {
                            track.id == *track_id
                                || (group_selected && track.output_bus == Some(*track_id))
                        });
                        let (start_tick, end_tick) = job.config.range.bounds(&single);
                        tempo
                            .tick_to_sample(end_tick, rate)
                            .saturating_sub(tempo.tick_to_sample(start_tick, rate))
                            .saturating_add(tail_frames)
                    })
                    .sum();
                progress_total.store(total_frames, Ordering::Relaxed);
                let mut completed = 0_u64;
                let mut completed_rendered = 0_u64;
                let mut aggregate = ExportSummary {
                    frames_written: 0,
                    duration_secs: 0.0,
                    peak_amplitude: 0.0,
                    latency_capped: false,
                };
                // Pre-flight collision check: without overwrite consent, fail
                // before rendering any stem rather than clobbering (or
                // half-writing) the set.
                let mut failure: Option<ExportError> = (!job.overwrite
                    && stems
                        .iter()
                        .any(|(_, path)| path.try_exists().unwrap_or(false)))
                .then_some(ExportError::DestinationExists);
                // Preflight EVERY destination (protected media/project/
                // bundles) before rendering stem 1, so a late protected
                // destination cannot leave earlier stems committed.
                if failure.is_none() {
                    for (_, path) in &stems {
                        if let Err(err) = daw_engine::export::validate_export_destination(
                            &job.project,
                            path,
                            job.origin.as_deref(),
                        ) {
                            failure = Some(err);
                            break;
                        }
                    }
                }
                // Staged renders: stems land in temp files beside their
                // destinations and are committed together only after every
                // stem succeeds. A failure/cancel leaves zero destinations.
                let staged_paths: Vec<PathBuf> = stems
                    .iter()
                    .enumerate()
                    .map(|(index, (_, path))| {
                        let mut staged = path.clone();
                        let file_name = path
                            .file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "stem".to_owned());
                        staged.set_file_name(format!(
                            ".{file_name}.stemstage-{}-{index}.tmp.{}",
                            std::process::id(),
                            job.config.effective_format().extension()
                        ));
                        staged
                    })
                    .collect();
                let cleanup_staged = |paths: &[PathBuf]| {
                    for staged in paths {
                        let _ = fs::remove_file(staged);
                    }
                };
                // Per-stem normalization would destroy stem-sum balance, so
                // stems render unnormalized (the dialog says so).
                let stem_config = ExportConfig {
                    normalize_target_lufs: None,
                    normalize_peak_ceiling_db: None,
                    ..job.config
                };
                for ((track_id, stem_path), staged_path) in stems.iter().zip(&staged_paths) {
                    let _ = stem_path;
                    if failure.is_some() {
                        break;
                    }
                    let stem_done = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
                    let stem_total = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
                    let stem_rendered = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
                    let stem_finished = std::sync::Arc::new(AtomicBool::new(false));
                    let forwarder = {
                        let done = std::sync::Arc::clone(&progress_done);
                        let stem_done = std::sync::Arc::clone(&stem_done);
                        let rendered = std::sync::Arc::clone(&progress_rendered);
                        let stem_rendered = std::sync::Arc::clone(&stem_rendered);
                        let stop = std::sync::Arc::clone(&stem_finished);
                        let base = completed;
                        let base_rendered = completed_rendered;
                        std::thread::spawn(move || {
                            while !stop.load(Ordering::Relaxed) {
                                done.store(
                                    base + stem_done.load(Ordering::Relaxed),
                                    Ordering::Relaxed,
                                );
                                rendered.store(
                                    base_rendered + stem_rendered.load(Ordering::Relaxed),
                                    Ordering::Relaxed,
                                );
                                std::thread::sleep(Duration::from_millis(50));
                            }
                        })
                    };
                    let stem_options = ExportOptions {
                        // Staged temp file: always writable; the real
                        // destination's overwrite consent was preflighted.
                        overwrite: true,
                        allow_missing_media: job.allow_missing_media,
                        project_path: job.origin.as_deref(),
                        progress_done: Some(&stem_done),
                        progress_total: Some(&stem_total),
                        progress_rendered: Some(&stem_rendered),
                        cancel: Some(&job_cancel),
                        metadata: Some(&job.metadata),
                    };
                    let result = daw_engine::export_tracks_to_audio(
                        &job.project,
                        staged_path,
                        stem_config,
                        stem_options,
                        &[*track_id],
                    );
                    stem_finished.store(true, Ordering::Relaxed);
                    let _ = forwarder.join();
                    match result {
                        Ok(summary) => {
                            completed += summary.frames_written;
                            progress_done.store(completed, Ordering::Relaxed);
                            completed_rendered = completed_rendered
                                .saturating_add(stem_rendered.load(Ordering::Relaxed));
                            progress_rendered.store(completed_rendered, Ordering::Relaxed);
                            aggregate.frames_written += summary.frames_written;
                            aggregate.duration_secs += summary.duration_secs;
                            aggregate.peak_amplitude =
                                aggregate.peak_amplitude.max(summary.peak_amplitude);
                            aggregate.latency_capped |= summary.latency_capped;
                        }
                        Err(err) => {
                            failure = Some(err);
                            break;
                        }
                    }
                }
                // Commit staged stems together (two-phase, with rollback),
                // or clean them all up.
                if failure.is_none() {
                    failure = commit_staged_stems(&staged_paths, &stems, job.overwrite).err();
                }
                if failure.is_some() {
                    cleanup_staged(&staged_paths);
                }
                match failure {
                    Some(err) => Err(err),
                    None => Ok(aggregate),
                }
            } else {
                match job.track_id {
                    Some(id) => daw_engine::export_tracks_to_audio(
                        &job.project,
                        &job.path,
                        job.config,
                        options,
                        &[id],
                    ),
                    None => daw_engine::export_project_to_audio(
                        &job.project,
                        &job.path,
                        job.config,
                        options,
                    ),
                }
            };
            finished.store(true, Ordering::Relaxed);
            if let Some(heartbeat) = heartbeat {
                let _ = heartbeat.join();
            }
            let result = match rendered {
                Ok(summary) => RenderResult::Finished(summary),
                Err(ExportError::MissingMedia(paths)) => RenderResult::Missing(paths),
                Err(error) => RenderResult::Failed(error.to_string()),
            };
            serde_json::to_vec(&result)?
        };
        fs::write(output, bytes)
    })())
}

#[allow(clippy::too_many_arguments)]
pub fn export(
    project: Project,
    path: PathBuf,
    origin: Option<PathBuf>,
    config: ExportConfig,
    overwrite: bool,
    allow_missing_media: bool,
    metadata: ExportMetadata,
    cancel: &AtomicBool,
    progress: Option<(&AtomicU64, &AtomicU64)>,
) -> Result<ExportSummary, ExportError> {
    run_render(
        Render {
            project,
            path,
            origin,
            config,
            overwrite,
            allow_missing_media,
            track_id: None,
            stems: None,
            metadata,
            cancel_path: None,
        },
        Some(cancel),
        progress,
    )
}

pub fn render_track(
    project: Project,
    path: PathBuf,
    origin: Option<PathBuf>,
    config: ExportConfig,
    track_id: u64,
) -> Result<ExportSummary, ExportError> {
    run_render(
        Render {
            project,
            path,
            origin,
            config,
            // The caller reserved this unique path before starting the worker.
            overwrite: true,
            allow_missing_media: false,
            track_id: Some(track_id),
            stems: None,
            metadata: ExportMetadata::default(),
            cancel_path: None,
        },
        None,
        None,
    )
}

/// Two-phase commit of staged stem files (Windows-safe: rename-over an
/// existing destination is not atomic there, so it is never assumed).
///
/// Phase 1 moves every existing destination aside to a `.bak` sibling in
/// the same directory; phase 2 renames each staged file into place. On
/// any failure, newly placed destinations are removed, every `.bak` is
/// restored to its original destination, and staged leftovers are
/// cleaned up — the destination set is left exactly as it was. `.bak`
/// files are deleted only after every stem succeeds.
fn commit_staged_stems(
    staged_paths: &[PathBuf],
    stems: &[(u64, PathBuf)],
    overwrite: bool,
) -> Result<(), ExportError> {
    // Without overwrite consent, refuse to touch any destination that
    // exists at commit time — the pre-render collision check cannot see
    // files created while the (potentially long) render was running.
    if !overwrite
        && stems
            .iter()
            .any(|(_, destination)| destination.try_exists().unwrap_or(false))
    {
        cleanup_staged_files(staged_paths);
        return Err(ExportError::DestinationExists);
    }
    // Phase 1: move existing destinations aside.
    let mut backups: Vec<(PathBuf, PathBuf)> = Vec::new();
    for (index, (_, destination)) in stems.iter().enumerate() {
        if !destination.try_exists().unwrap_or(false) {
            continue;
        }
        if destination.is_dir() {
            rollback_stem_commit(&backups, &[]);
            cleanup_staged_files(staged_paths);
            return Err(ExportError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("stem destination is a directory: {}", destination.display()),
            )));
        }
        let bak = unique_backup_path(destination, index);
        match fs::rename(destination, &bak) {
            Ok(()) => backups.push((destination.clone(), bak)),
            Err(err) => {
                rollback_stem_commit(&backups, &[]);
                cleanup_staged_files(staged_paths);
                return Err(ExportError::Io(err));
            }
        }
    }
    // Phase 2: rename staged files into place.
    let mut placed: Vec<PathBuf> = Vec::new();
    for (staged, (_, destination)) in staged_paths.iter().zip(stems) {
        match fs::rename(staged, destination) {
            Ok(()) => placed.push(destination.clone()),
            Err(err) => {
                rollback_stem_commit(&backups, &placed);
                cleanup_staged_files(staged_paths);
                return Err(ExportError::Io(err));
            }
        }
    }
    for (_, bak) in &backups {
        let _ = fs::remove_file(bak);
    }
    Ok(())
}

/// Removes newly placed destinations and restores every `.bak` backup.
fn rollback_stem_commit(backups: &[(PathBuf, PathBuf)], placed: &[PathBuf]) {
    for destination in placed {
        let _ = fs::remove_file(destination);
    }
    for (destination, bak) in backups {
        let _ = fs::rename(bak, destination);
    }
}

fn cleanup_staged_files(paths: &[PathBuf]) {
    for path in paths {
        let _ = fs::remove_file(path);
    }
}

/// A `.<name>.stembak-<pid>-<index>.tmp` sibling path that does not exist.
fn unique_backup_path(destination: &Path, index: usize) -> PathBuf {
    let file_name = destination
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "stem".to_owned());
    let mut n = 0_u32;
    loop {
        let suffix = if n == 0 {
            String::new()
        } else {
            format!("-{n}")
        };
        let mut bak = destination.to_path_buf();
        bak.set_file_name(format!(
            ".{file_name}.stembak-{}-{index}{suffix}.tmp",
            std::process::id()
        ));
        if !bak.try_exists().unwrap_or(false) {
            return bak;
        }
        n += 1;
    }
}

/// Renders each `(track_id, destination)` stem to its own WAV in a worker.
#[allow(clippy::too_many_arguments)]
pub fn export_stems(
    project: Project,
    stems: Vec<(u64, PathBuf)>,
    origin: Option<PathBuf>,
    config: ExportConfig,
    overwrite: bool,
    allow_missing_media: bool,
    metadata: ExportMetadata,
    cancel: &AtomicBool,
    progress: Option<(&AtomicU64, &AtomicU64)>,
) -> Result<ExportSummary, ExportError> {
    let first_path = stems
        .first()
        .map(|(_, path)| path.clone())
        .unwrap_or_default();
    run_render(
        Render {
            project,
            path: first_path,
            origin,
            config,
            overwrite,
            allow_missing_media,
            track_id: None,
            stems: Some(stems),
            metadata,
            cancel_path: None,
        },
        Some(cancel),
        progress,
    )
}

fn run_render(
    mut job: Render,
    cancel: Option<&AtomicBool>,
    progress: Option<(&AtomicU64, &AtomicU64)>,
) -> Result<ExportSummary, ExportError> {
    let dir = tempfile::tempdir()?;
    let input = dir.path().join("render.json");
    let output = dir.path().join("result.json");
    let progress_path = dir.path().join("progress.txt");
    let cancel_file = dir.path().join("cancel.flag");
    if cancel.is_some() {
        job.cancel_path = Some(cancel_file.clone());
    }
    serde_json::to_writer(fs::File::create(&input)?, &job).map_err(io::Error::other)?;
    child(
        "--render-wav",
        &input,
        &output,
        Some(&progress_path),
        None,
        Some(EXPORT_IDLE_TIMEOUT),
        progress,
        cancel,
        job.cancel_path.as_deref(),
    )?;
    match serde_json::from_reader(fs::File::open(output)?).map_err(io::Error::other)? {
        RenderResult::Finished(summary) => Ok(summary),
        RenderResult::Missing(paths) => Err(ExportError::MissingMedia(paths)),
        RenderResult::Failed(message) => Err(ExportError::Io(io::Error::other(message))),
    }
}

/// A pre-mount safety check of one plug-in (Plan 7.4 phase A).
#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct ProbeJob {
    pub bundle_path: String,
    pub plugin_id: String,
    pub plugin_name: String,
    pub instrument: bool,
    pub sample_rate: u32,
}

#[derive(Deserialize, Serialize)]
struct ProbeReport {
    error: Option<String>,
}

/// How a probe ended.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) enum ProbeOutcome {
    Ok,
    /// The worker died (crash, abort) without reporting.
    Crashed(String),
    /// The worker did not finish within [`PROBE_TIMEOUT`].
    Hung,
    /// The plug-in reported an error (load/activate/state failure).
    Failed(String),
}

/// Longest a probe may take before the plug-in counts as hung.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Runs inside the worker: load, activate, process silence, noise and (for
/// instruments) a note, save and reload state, then tear down.
fn run_probe(job: &ProbeJob) -> Result<(), String> {
    #[cfg(debug_assertions)]
    match std::env::var("OVERDAW_PROBE_TEST").as_deref() {
        Ok("crash") => std::process::abort(),
        Ok("hang") => loop {
            std::thread::sleep(Duration::from_secs(60));
        },
        _ => {}
    }
    use daw_engine::clap_host::{ClapPluginRole, LoadedClapPlugin};
    let role = if job.instrument {
        ClapPluginRole::Instrument
    } else {
        ClapPluginRole::Effect(0)
    };
    let (mut loaded, mut node) = LoadedClapPlugin::load_from_path(
        Path::new(&job.bundle_path),
        &job.plugin_id,
        &job.plugin_name,
        role,
        job.sample_rate.max(8_000),
        daw_engine::MAX_BLOCK_FRAMES,
        None,
    )
    .map_err(|err| err.to_string())?;
    let frames = daw_engine::MAX_BLOCK_FRAMES.min(512);
    let mut noise_state = 0x1234_5678_u32;
    let mut in_l = vec![0.0_f32; frames];
    let mut in_r = vec![0.0_f32; frames];
    let mut out_l = vec![0.0_f32; frames];
    let mut out_r = vec![0.0_f32; frames];
    for block in 0..16 {
        if block >= 8 {
            for (l, r) in in_l.iter_mut().zip(&mut in_r) {
                noise_state = noise_state
                    .wrapping_mul(1_664_525)
                    .wrapping_add(1_013_904_223);
                let sample = (noise_state >> 8) as f32 / (1 << 24) as f32 * 0.5 - 0.25;
                (*l, *r) = (sample, -sample);
            }
        }
        if job.instrument {
            match block {
                2 => node.queue_note_on(0, 60, 100, None),
                6 => node.queue_note_off(0, 60, None),
                _ => {}
            }
        }
        node.process_block(&in_l, &in_r, &mut out_l, &mut out_r, frames, None);
    }
    let state = loaded.save_state().map_err(|err| err.to_string())?;
    if !state.is_empty() {
        loaded.load_state(&state).map_err(|err| err.to_string())?;
    }
    drop(node);
    drop(loaded);
    Ok(())
}

/// Probes `job` in a worker process. Never panics; any way the worker can
/// end maps to an outcome.
pub(crate) fn probe(job: &ProbeJob) -> ProbeOutcome {
    let Ok(dir) = tempfile::tempdir() else {
        return ProbeOutcome::Failed("could not create a temporary folder".to_owned());
    };
    let input = dir.path().join("probe.json");
    let output = dir.path().join("report.json");
    if let Err(err) = serde_json::to_vec(job)
        .map_err(io::Error::other)
        .and_then(|bytes| fs::write(&input, bytes))
    {
        return ProbeOutcome::Failed(err.to_string());
    }
    let result = child(
        "--probe-clap",
        &input,
        &output,
        None,
        Some(PROBE_TIMEOUT),
        None,
        None,
        None,
        None,
    );
    let report = fs::File::open(&output)
        .ok()
        .and_then(|file| serde_json::from_reader::<_, ProbeReport>(file).ok());
    classify_probe(result, report.map(|report| report.error))
}

/// Maps a finished worker run onto a [`ProbeOutcome`]. `report` is the
/// worker's own result, when it got as far as writing one.
fn classify_probe(result: io::Result<()>, report: Option<Option<String>>) -> ProbeOutcome {
    match (result, report) {
        (Err(err), _) if err.kind() == io::ErrorKind::TimedOut => ProbeOutcome::Hung,
        (_, Some(Some(error))) => ProbeOutcome::Failed(error),
        (Ok(()), Some(None)) => ProbeOutcome::Ok,
        (Ok(()), None) => ProbeOutcome::Crashed("the check exited without a report".to_owned()),
        (Err(err), None) => ProbeOutcome::Crashed(err.to_string()),
        (Err(err), Some(None)) => ProbeOutcome::Crashed(err.to_string()),
    }
}

pub fn scan() -> Vec<DiscoveredClapPlugin> {
    // Built-ins are our own code, so they are listed in-process instead of in a scan worker.
    let mut plugins = daw_engine::clap_host::builtin_clap_plugins();
    let builtin_count = plugins.len();
    let Ok(dir) = tempfile::tempdir() else {
        return plugins;
    };
    let output = dir.path().join("plugins.json");
    let blacklist = crate::app_settings::data_dir().map(|dir| dir.join("clap-scan-failures.json"));
    let mut failed: BTreeMap<PathBuf, std::time::SystemTime> = blacklist
        .as_ref()
        .and_then(|p| fs::File::open(p).ok())
        .and_then(|f| serde_json::from_reader(f).ok())
        .unwrap_or_default();
    for path in daw_engine::clap_host::clap_bundle_paths(&daw_engine::default_clap_search_paths()) {
        let Ok(modified) = fs::metadata(&path).and_then(|m| m.modified()) else {
            continue;
        };
        if failed.get(&path) == Some(&modified) {
            continue;
        }
        // A plug-in that exits early without writing must not leave the previous
        // bundle's results behind to be read again.
        let _ = fs::remove_file(&output);
        if child(
            "--scan-clap",
            &path,
            &output,
            None,
            Some(SCAN_TIMEOUT),
            None,
            None,
            None,
            None,
        )
        .is_err()
        {
            failed.insert(path, modified);
        } else if let Ok(entries) = fs::File::open(&output).and_then(|f| {
            serde_json::from_reader::<_, Vec<DiscoveredClapPlugin>>(f).map_err(io::Error::other)
        }) {
            failed.remove(&path);
            plugins.extend(entries);
        }
    }
    // Built-ins first, then everything found on disk by name (not by folder).
    plugins[builtin_count..].sort_by_cached_key(|p| (p.name.to_lowercase(), p.id.clone()));
    if let Some(path) = blacklist
        && let Some(dir) = path.parent()
        && fs::create_dir_all(dir).is_ok()
        && let Ok(bytes) = serde_json::to_vec(&failed)
    {
        let _ = daw_core::file_io::write_atomically(&path, &bytes, true);
    }
    plugins
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watchdog_times_out_when_no_heartbeat_ever_arrives() {
        // The idle clock starts at launch: a hang during startup/setup is
        // caught even though no progress was ever published.
        let mut watchdog = IdleWatchdog::new(Duration::from_secs(120));
        let start = Instant::now();
        assert!(!watchdog.observe(start + Duration::from_secs(119), None));
        assert!(watchdog.observe(start + Duration::from_secs(120), None));
    }

    #[test]
    fn watchdog_resets_only_when_progress_advances() {
        let mut watchdog = IdleWatchdog::new(Duration::from_secs(120));
        let start = Instant::now();
        // First pulse after setup resets the clock.
        assert!(!watchdog.observe(start + Duration::from_secs(60), Some((0, 48000, 0))));
        // Repeating the same value does not reset it.
        assert!(!watchdog.observe(start + Duration::from_secs(179), Some((0, 48000, 0))));
        assert!(watchdog.observe(start + Duration::from_secs(180), Some((0, 48000, 0))));
        // Advancing progress (even after the deadline passed for the old value)
        // resets the clock again.
        assert!(!watchdog.observe(start + Duration::from_secs(180), Some((512, 48000, 512))));
        assert!(!watchdog.observe(start + Duration::from_secs(299), Some((512, 48000, 512))));
        assert!(watchdog.observe(start + Duration::from_secs(300), Some((512, 48000, 512))));
    }

    #[test]
    fn progress_text_parses_done_over_total() {
        assert_eq!(parse_progress("512/48000"), Some((512, 48000, 512)));
        assert_eq!(parse_progress(" 0 / 48000\n"), Some((0, 48000, 0)));
        assert_eq!(parse_progress("0/48000/96000"), Some((0, 48000, 96000)));
        assert_eq!(parse_progress(""), None);
        assert_eq!(parse_progress("512"), None);
        assert_eq!(parse_progress("a/b"), None);
    }

    #[test]
    fn stem_commit_rolls_back_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let dest_a = dir.path().join("stemA.wav");
        std::fs::write(&dest_a, b"OLD1").unwrap();
        // Stem B's destination sits in a missing directory: its phase-2
        // rename fails after stem A was moved aside and placed.
        let dest_b = dir.path().join("missing").join("stemB.wav");
        let staged_a = dir.path().join("stagedA.tmp");
        let staged_b = dir.path().join("stagedB.tmp");
        std::fs::write(&staged_a, b"NEW-A").unwrap();
        std::fs::write(&staged_b, b"NEW-B").unwrap();
        let stems = vec![(1, dest_a.clone()), (2, dest_b.clone())];
        let staged = vec![staged_a.clone(), staged_b.clone()];

        assert!(
            commit_staged_stems(&staged, &stems, true).is_err(),
            "stem B cannot be placed"
        );
        assert_eq!(
            std::fs::read(&dest_a).unwrap(),
            b"OLD1",
            "stem A restored from its .bak, untouched by the failed batch"
        );
        assert!(!dest_b.exists());
        assert!(
            !staged_a.exists() && !staged_b.exists(),
            "staged cleaned up"
        );
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains("stembak") || name.contains("staged"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "no .bak/staged leftovers: {leftovers:?}"
        );
    }

    #[test]
    fn stem_commit_rejects_directory_destination() {
        let dir = tempfile::tempdir().unwrap();
        let dest_a = dir.path().join("stemA.wav");
        std::fs::write(&dest_a, b"OLD1").unwrap();
        let dest_b = dir.path().join("stemB.wav");
        std::fs::create_dir(&dest_b).unwrap();
        let staged_a = dir.path().join("stagedA.tmp");
        let staged_b = dir.path().join("stagedB.tmp");
        std::fs::write(&staged_a, b"NEW-A").unwrap();
        std::fs::write(&staged_b, b"NEW-B").unwrap();
        let stems = vec![(1, dest_a.clone()), (2, dest_b.clone())];
        let staged = vec![staged_a.clone(), staged_b.clone()];

        assert!(commit_staged_stems(&staged, &stems, true).is_err());
        assert_eq!(std::fs::read(&dest_a).unwrap(), b"OLD1");
        assert!(dest_b.is_dir(), "directory destination untouched");
        assert!(!staged_a.exists() && !staged_b.exists());
    }

    #[test]
    fn stem_commit_without_overwrite_never_clobbers_late_arrivals() {
        // Regression: the no-overwrite collision check runs before the
        // long render, but a file created at a destination *during*
        // rendering must not be backed up, replaced, and deleted by the
        // commit just because the commit itself has no consent flag.
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("stemA.wav");
        std::fs::write(&dest, b"ARRIVED-DURING-RENDER").unwrap();
        let staged = dir.path().join("stagedA.tmp");
        std::fs::write(&staged, b"NEW-A").unwrap();
        let stems = vec![(1, dest.clone())];

        let result = commit_staged_stems(std::slice::from_ref(&staged), &stems, false);
        assert!(
            matches!(result, Err(ExportError::DestinationExists)),
            "no-overwrite commit must refuse a destination that appeared during rendering, got: {result:?}"
        );
        assert_eq!(
            std::fs::read(&dest).unwrap(),
            b"ARRIVED-DURING-RENDER",
            "late-arriving destination preserved byte-for-byte"
        );
        assert!(!staged.exists(), "staged file cleaned up on refusal");
    }

    #[test]
    fn stem_commit_success_replaces_all_and_cleans_backups() {
        let dir = tempfile::tempdir().unwrap();
        let dest_a = dir.path().join("stemA.wav");
        let dest_b = dir.path().join("stemB.wav");
        std::fs::write(&dest_a, b"OLD1").unwrap();
        std::fs::write(&dest_b, b"OLD2").unwrap();
        let staged_a = dir.path().join("stagedA.tmp");
        let staged_b = dir.path().join("stagedB.tmp");
        std::fs::write(&staged_a, b"NEW-A").unwrap();
        std::fs::write(&staged_b, b"NEW-B").unwrap();
        let stems = vec![(1, dest_a.clone()), (2, dest_b.clone())];
        let staged = vec![staged_a.clone(), staged_b.clone()];

        commit_staged_stems(&staged, &stems, true).expect("both stems commit");
        assert_eq!(std::fs::read(&dest_a).unwrap(), b"NEW-A");
        assert_eq!(std::fs::read(&dest_b).unwrap(), b"NEW-B");
        assert!(!staged_a.exists() && !staged_b.exists());
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            names
                .iter()
                .all(|name| name == "stemA.wav" || name == "stemB.wav"),
            ".bak files deleted after success, dir holds {names:?}"
        );
    }

    #[test]
    fn probe_outcomes_classify_every_way_a_worker_ends() {
        let timed_out = || Err(io::Error::new(io::ErrorKind::TimedOut, "slow"));
        let exited = || {
            Err(io::Error::other(
                "Plugin worker exited with exit code: 0xc0000409",
            ))
        };
        assert_eq!(classify_probe(Ok(()), Some(None)), ProbeOutcome::Ok);
        assert_eq!(classify_probe(timed_out(), None), ProbeOutcome::Hung);
        assert_eq!(classify_probe(timed_out(), Some(None)), ProbeOutcome::Hung);
        assert!(matches!(
            classify_probe(exited(), None),
            ProbeOutcome::Crashed(_)
        ));
        assert!(matches!(
            classify_probe(Ok(()), None),
            ProbeOutcome::Crashed(_)
        ));
        assert_eq!(
            classify_probe(exited(), Some(Some("activate failed".to_owned()))),
            ProbeOutcome::Failed("activate failed".to_owned())
        );
    }

    #[test]
    fn probe_runs_a_builtin_plugin_cleanly_in_process() {
        for (plugin_id, instrument) in [("org.overdaw.eq", false), ("org.overdaw.drums", true)] {
            let job = ProbeJob {
                bundle_path: daw_engine::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
                plugin_id: plugin_id.to_owned(),
                plugin_name: plugin_id.to_owned(),
                instrument,
                sample_rate: 48_000,
            };
            assert_eq!(run_probe(&job), Ok(()), "{plugin_id}");
        }
        let missing = ProbeJob {
            bundle_path: "C:/nowhere/missing.clap".to_owned(),
            plugin_id: "com.example.missing".to_owned(),
            plugin_name: "Missing".to_owned(),
            instrument: false,
            sample_rate: 48_000,
        };
        assert!(run_probe(&missing).is_err());
    }
}
````

### FILE `crates/daw-ui/src/clap_sync.rs` (909 lines, 36.2 KB)

````rust
//! CLAP plug-in lifecycle: mounting the project's plug-ins on the engine, servicing
//! their main-thread requests, saving their state into the project, and retiring
//! instances the engine hands back.

use std::collections::HashMap;
use std::path::Path;

use daw_engine::MAX_BLOCK_FRAMES;
use daw_engine::clap_host::{
    ClapPluginGarbage, ClapPluginRole, ClapTrackCommand, LoadedClapPlugin,
};

use crate::{ClapSlot, DawApp, MountedClapRecord};

impl DawApp {
    pub(crate) fn drain_clap_garbage(&mut self) {
        let mut retired = Vec::new();
        if let Some(ch) = &mut self.channels {
            while ch.monitor_garbage_rx.pop().is_ok() {}
            while let Ok(ClapPluginGarbage::Node(node)) = ch.clap_garbage_rx.pop() {
                retired.push(node);
            }
        }
        for node in retired {
            self.retired_garbage_count += 1;
            let id = node.instance_id();
            let restarting = self.clap.restarting.remove(&id);
            if let Some(mut instance) = self.clap.instances.remove(&id) {
                instance.deactivate_node(node);
                if let Some(slot) = restarting
                    && self
                        .clap
                        .mounted
                        .get(&slot)
                        .is_some_and(|record| record.instance_id == id)
                {
                    self.clap.inactive.push((slot, instance));
                    continue;
                }
            }
            self.clap.mounted.retain(|_, rec| rec.instance_id != id);
        }
    }

    /// Detaches every mounted plug-in while the stream still runs and waits (bounded) for
    /// the engine to hand the nodes back, so each one is stopped and deactivated through
    /// [`LoadedClapPlugin::deactivate_node`] instead of being torn down inside the engine
    /// when the audio host drops. Plug-ins that do not come back in time (a stalled
    /// device) fall back to the old drop path.
    pub(crate) fn retire_all_clap_nodes(&mut self, timeout: std::time::Duration) {
        if self.audio_host.is_none() {
            return;
        }
        let Some(ch) = &mut self.channels else {
            return;
        };
        // Returned nodes should retire, not wait in `inactive` for a restart.
        self.clap.restarting.clear();
        let slots: Vec<ClapSlot> = self.clap.mounted.keys().copied().collect();
        for (track_id, role) in slots {
            ch.clap_cmd_tx.send(ClapTrackCommand::SetNode {
                track_id,
                role,
                node: None,
            });
        }
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if let Some(ch) = &mut self.channels {
                ch.clap_cmd_tx.flush();
            }
            self.drain_clap_garbage();
            if self.clap.instances.is_empty() || std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    pub(crate) fn service_clap_instances(&mut self) {
        let (Some(host), Some(ch)) = (&self.audio_host, &mut self.channels) else {
            return;
        };
        let mut state_dirty = false;
        for loaded in self.clap.instances.values_mut() {
            loaded.poll_main_thread();
            loaded.poll_editor();
            if loaded.take_params_rescan() {
                self.clap.param_cache = None;
                self.device_chain.param_cache.clear();
            }
            state_dirty |= loaded.poll_dirty();
        }
        for (&(track_id, role), rec) in &self.clap.mounted {
            if ch.clap_cmd_tx.slots() == 0 {
                break;
            }
            if !self.clap.restarting.contains_key(&rec.instance_id)
                && self
                    .clap
                    .instances
                    .get(&rec.instance_id)
                    .is_some_and(|loaded| loaded.take_restart_requested())
            {
                ch.clap_cmd_tx
                    .push(ClapTrackCommand::SetNode {
                        track_id,
                        role,
                        node: None,
                    })
                    .expect("reserved a command slot for the restart");
                self.clap
                    .restarting
                    .insert(rec.instance_id, (track_id, role));
            }
        }

        let mut remaining = Vec::new();
        for (slot, mut loaded) in std::mem::take(&mut self.clap.inactive) {
            let Some(record) = self.clap.mounted.get_mut(&slot) else {
                continue;
            };
            if record.instance_id != loaded.instance_id() {
                continue;
            }
            // Effects need a second slot to re-send their sidechain route.
            let needed = if matches!(slot.1, ClapPluginRole::Effect(_)) {
                2
            } else {
                1
            };
            if ch.clap_cmd_tx.slots() < needed {
                remaining.push((slot, loaded));
                continue;
            }
            match loaded.reactivate(host.sample_rate, MAX_BLOCK_FRAMES) {
                Ok(mut node) => {
                    node.set_bypassed(record.config.bypassed);
                    let id = loaded.instance_id();
                    ch.clap_cmd_tx
                        .push(ClapTrackCommand::SetNode {
                            track_id: slot.0,
                            role: slot.1,
                            node: Some(node),
                        })
                        .expect("reserved a command slot for the reactivated plug-in");
                    if matches!(slot.1, ClapPluginRole::Effect(_)) {
                        ch.clap_cmd_tx
                            .push(ClapTrackCommand::SetSidechain {
                                track_id: slot.0,
                                role: slot.1,
                                source_track_id: record.config.sidechain_track_id,
                            })
                            .expect("reserved a command slot for the sidechain route");
                    }
                    record.instance_id = id;
                    self.clap.instances.insert(id, loaded);
                }
                Err(err) => {
                    self.clap.error =
                        Some(format!("Could not restart {}: {err}", loaded.plugin_name));
                    self.clap.mounted.remove(&slot);
                }
            }
        }
        self.clap.inactive = remaining;
        if state_dirty {
            let failures = self.snapshot_clap_states_into_project();
            if !self.poll_snapshot_failed(&failures) {
                self.update_dirty_state();
            }
        }
    }

    /// Handles failures from the background (poll-driven) CLAP snapshot.
    /// A plug-in whose `state.save` keeps failing stays dirty and retries
    /// every frame; dropping the failures and recomputing dirty state
    /// would compare the project's stale blob with the saved project and
    /// wrongly clear the dirty flag (and recovery), losing the edits on
    /// close/crash with no warning. Surface the error and keep the
    /// project dirty instead. Returns whether the snapshot failed, in
    /// which case the caller must skip the dirty recompute.
    pub(crate) fn poll_snapshot_failed(&mut self, failures: &[ClapStateSaveFailure]) -> bool {
        let Some(message) = snapshot_abort_message(failures) else {
            return false;
        };
        if self.clap.error.as_deref() != Some(message.as_str()) {
            self.clap.error = Some(message.clone());
            self.set_status(message, true, self.last_ui_time);
        }
        self.is_dirty = true;
        true
    }

    /// Removes one insert effect, remapping parameter-automation slots.
    /// Callers snapshot live CLAP state first (see `main.rs` handling).
    pub(crate) fn apply_fx_remove(&mut self, track_id: u64, fx_idx: usize) -> bool {
        if !self
            .project
            .track(track_id)
            .is_some_and(|track| !track.is_frozen() && fx_idx < track.clap_effects.len())
        {
            return false;
        }
        let Some(track) = self.project.track_mut(track_id) else {
            return false;
        };
        track.clap_effects.remove(fx_idx);
        // Lanes, modulator targets and MIDI mappings follow their plug-in
        // by uid; the removed insert's references are dropped.
        self.project.normalize_plugin_refs();
        true
    }

    /// Moves or copies an insert between slots/tracks. Cross-track moves
    /// verify destination capacity BEFORE removing from the source, so a
    /// full destination can never swallow the insert.
    pub(crate) fn apply_fx_drop(
        &mut self,
        src_track: u64,
        src_idx: usize,
        dst_track: u64,
        dst_idx: usize,
        clone: bool,
    ) -> bool {
        // Frozen source/destination tracks reject chain edits outright.
        if self.project.track(src_track).is_some_and(|t| t.is_frozen())
            || self.project.track(dst_track).is_some_and(|t| t.is_frozen())
        {
            return false;
        }
        let Some(mut cfg) = self
            .project
            .track(src_track)
            .and_then(|t| t.clap_effects.get(src_idx).cloned())
        else {
            return false;
        };
        // An effect cannot sidechain from its own destination track.
        if cfg.sidechain_track_id == Some(dst_track) {
            cfg.sidechain_track_id = None;
        }
        if src_track == dst_track && !clone {
            let Some(len) = self.project.track(dst_track).map(|t| t.clap_effects.len()) else {
                return false;
            };
            let to = dst_idx.min(len.saturating_sub(1));
            if to == src_idx {
                return false;
            }
            let Some(track) = self.project.track_mut(dst_track) else {
                return false;
            };
            // A reorder keeps the instance's identity, so its references
            // follow it to the new position.
            let item = track.clap_effects.remove(src_idx);
            track.clap_effects.insert(to, item);
            self.project.normalize_plugin_refs();
            return true;
        }
        let Some(dst_len) = self.project.track(dst_track).map(|t| t.clap_effects.len()) else {
            return false;
        };
        if dst_len >= daw_core::MAX_TRACK_EFFECTS {
            return false;
        }
        // A copy, or an instance landing on another track, is a new
        // identity there: none of the destination's references point at it.
        cfg.uid = 0;
        if !clone && !self.apply_fx_remove(src_track, src_idx) {
            return false;
        }
        let Some(track) = self.project.track_mut(dst_track) else {
            return false;
        };
        let at = dst_idx.min(track.clap_effects.len());
        track.clap_effects.insert(at, cfg);
        self.project.normalize_plugin_refs();
        true
    }

    /// Folds the live state of every plug-in whose state may have changed
    /// (see `LoadedClapPlugin::save_state_if_dirty`) into the project. Cheap
    /// when nothing changed: no `save_state` call, no blob copy.
    pub(crate) fn snapshot_clap_states_into_project(&mut self) -> Vec<ClapStateSaveFailure> {
        self.snapshot_clap_states(false)
    }

    /// Like [`Self::snapshot_clap_states_into_project`] but saves every
    /// mounted plug-in, for durable writes (save, recovery, export, render)
    /// that must not trust plug-ins to report `mark_dirty`.
    pub(crate) fn snapshot_all_clap_states_into_project(&mut self) -> Vec<ClapStateSaveFailure> {
        self.snapshot_clap_states(true)
    }

    fn snapshot_clap_states(&mut self, force: bool) -> Vec<ClapStateSaveFailure> {
        let mut failures = Vec::new();
        // Read every slot first and write back only the blobs that changed, so tracks
        // still shared with undo snapshots are not copied for nothing.
        let mut changes = Vec::new();
        for (track_index, track) in self.project.tracks.iter().enumerate() {
            if track.is_frozen() {
                continue;
            }
            let effects = track
                .clap_effects
                .iter()
                .enumerate()
                .map(|(index, cfg)| (ClapPluginRole::Effect(index as u8), cfg));
            for (role, cfg) in track
                .clap_instrument
                .as_ref()
                .map(|cfg| (ClapPluginRole::Instrument, cfg))
                .into_iter()
                .chain(effects)
            {
                let Some(rec) = self.clap.mounted.get_mut(&(track.id, role)) else {
                    continue;
                };
                if rec.config.bundle_path != cfg.bundle_path
                    || rec.config.plugin_id != cfg.plugin_id
                    || rec.config.state_blob != cfg.state_blob
                {
                    continue;
                }
                let Some(loaded) = self.clap.instances.get_mut(&rec.instance_id) else {
                    continue;
                };
                let result = save_if_needed(loaded, force).map(|r| r.map_err(|e| e.to_string()));
                let Some(blob) = apply_snapshot_result(&mut failures, &cfg.plugin_id, result)
                else {
                    continue;
                };
                let blob = compact_with(&cfg.plugin_id, blob, &rec.config.state_blob);
                if cfg.state_blob.as_ref() != blob.as_slice() {
                    rec.config.state_blob = blob.into();
                    changes.push((track_index, role, rec.config.state_blob.clone()));
                }
            }
        }
        for (track_index, role, blob) in changes {
            let track = &mut self.project.tracks[track_index];
            let cfg = match role {
                ClapPluginRole::Instrument => track.clap_instrument.as_mut(),
                ClapPluginRole::Effect(index) => track.clap_effects.get_mut(usize::from(index)),
            };
            if let Some(cfg) = cfg {
                cfg.state_blob = blob;
            }
        }
        // Master-bus inserts snapshot into master_effects the same way.
        let mut master_changes = Vec::new();
        for (index, cfg) in self.project.master_effects.iter().enumerate() {
            let role = ClapPluginRole::Effect(index as u8);
            let Some(rec) = self.clap.mounted.get_mut(&(daw_core::MASTER_BUS_ID, role)) else {
                continue;
            };
            if rec.config.bundle_path != cfg.bundle_path
                || rec.config.plugin_id != cfg.plugin_id
                || rec.config.state_blob != cfg.state_blob
            {
                continue;
            }
            let Some(loaded) = self.clap.instances.get_mut(&rec.instance_id) else {
                continue;
            };
            let result = save_if_needed(loaded, force).map(|r| r.map_err(|e| e.to_string()));
            let Some(blob) = apply_snapshot_result(&mut failures, &cfg.plugin_id, result) else {
                continue;
            };
            let blob = compact_with(&cfg.plugin_id, blob, &rec.config.state_blob);
            if cfg.state_blob.as_ref() != blob.as_slice() {
                rec.config.state_blob = blob.into();
                master_changes.push((index, rec.config.state_blob.clone()));
            }
        }
        for (index, blob) in master_changes {
            if let Some(cfg) = self.project.master_effects.get_mut(index) {
                cfg.state_blob = blob;
            }
        }
        failures
    }

    /// Collects finished plug-in safety checks; re-syncs so passed
    /// plug-ins mount and failed ones report. Called once per frame.
    pub(crate) fn poll_plugin_probes(&mut self, ui_time: f64) {
        let (finished, failures) = self.clap.probes.poll();
        if finished > 0 {
            self.sync_clap_plugins_to_engine(Some(ui_time));
        }
        if let Some(first) = failures.into_iter().next() {
            self.set_status(first, true, ui_time);
        }
    }

    pub(crate) fn sync_clap_plugins_to_engine(&mut self, ui_time: Option<f64>) {
        if self.playback_blocked_over_budget() {
            return;
        }
        self.clap.failed_mounts.clear();
        self.sync_clap_plugins(ui_time, false);
    }

    /// Mounts more of the backlog left by a budgeted sync (see
    /// [`ClapHosting::mount_backlog`]); called once per frame.
    pub(crate) fn continue_clap_mount_backlog(&mut self) {
        self.sync_clap_plugins(Some(self.last_ui_time), true);
    }

    fn sync_clap_plugins(&mut self, ui_time: Option<f64>, continuation: bool) {
        let mut budget = MountBudget::start(std::time::Instant::now());
        self.drain_clap_garbage();
        self.clap.sync_pending = false;
        self.clap.mount_backlog = false;
        let (Some(host), Some(ch)) = (&self.audio_host, &mut self.channels) else {
            return;
        };

        // Insertion order = project order (instrument before its inserts,
        // tracks top to bottom, master last), so mounts land predictably.
        let mut order: Vec<ClapSlot> = Vec::new();
        let mut desired = HashMap::new();
        for track in self
            .project
            .tracks
            .iter()
            .filter(|track| !track.is_frozen())
        {
            if let Some(cfg) = &track.clap_instrument {
                desired.insert((track.id, ClapPluginRole::Instrument), cfg);
                order.push((track.id, ClapPluginRole::Instrument));
            }
            for (index, cfg) in track
                .clap_effects
                .iter()
                .take(daw_core::MAX_TRACK_EFFECTS)
                .enumerate()
            {
                desired.insert((track.id, ClapPluginRole::Effect(index as u8)), cfg);
                order.push((track.id, ClapPluginRole::Effect(index as u8)));
            }
        }
        for (index, cfg) in self
            .project
            .master_effects
            .iter()
            .take(daw_core::MAX_TRACK_EFFECTS)
            .enumerate()
        {
            desired.insert(
                (daw_core::MASTER_BUS_ID, ClapPluginRole::Effect(index as u8)),
                cfg,
            );
            order.push((daw_core::MASTER_BUS_ID, ClapPluginRole::Effect(index as u8)));
        }

        // Each desired slot can need a SetNode reload plus a sidechain
        // route; each mounted slot can need a bypass command. Reserve for
        // the worst case. The audio thread only frees slots.
        if ch.clap_cmd_tx.slots() < self.clap.mounted.len() + desired.len() * 2 {
            self.clap.sync_pending = true;
            return;
        }
        let mut send = |cmd| {
            ch.clap_cmd_tx
                .push(cmd)
                .expect("reserved space for CLAP sync")
        };

        self.clap.mounted.retain(|&(track_id, role), _| {
            if desired.contains_key(&(track_id, role)) {
                return true;
            }
            send(ClapTrackCommand::SetNode {
                track_id,
                role,
                node: None,
            });
            false
        });

        self.clap.probe_held.clear();
        let mut first_err: Option<String> = None;
        let mut foreign_path_failed = false;
        let mut state_loaded = false;
        for key in order {
            let (track_id, role) = key;
            let cfg = desired[&key];
            if let Some(rec) = self.clap.mounted.get_mut(&key)
                && rec.config.bundle_path == cfg.bundle_path
                && rec.config.plugin_id == cfg.plugin_id
                && rec.config.isolated == cfg.isolated
                && (rec.config.state_blob == cfg.state_blob || {
                    if cfg.state_blob.is_empty() && !rec.config.state_blob.is_empty() {
                        // Undo restored "no state" (e.g. a sampler back to
                        // no sample): a clean reload below drops any stale
                        // extra the mounted instance still holds.
                        false
                    } else {
                        let target = if cfg.state_blob.is_empty() {
                            rec.initial_state.clone()
                        } else {
                            Some(cfg.state_blob.clone())
                        };
                        let audio_cache = &mut self.audio_cache;
                        let loaded = target.is_some_and(|blob| {
                            // Sample references expand to inline PCM for the
                            // plug-in; a missing pad loads silently.
                            let expanded = daw_engine::sample_refs::expand_for_plugin_reporting(
                                &cfg.plugin_id,
                                &blob,
                                audio_cache,
                            )
                            .map_or_else(|_| blob.to_vec(), |(state, _)| state.into_owned());
                            self.clap
                                .instances
                                .get_mut(&rec.instance_id)
                                .is_some_and(|instance| instance.load_state(&expanded).is_ok())
                        });
                        // Parameter values changed under the editor; re-read them.
                        state_loaded |= loaded;
                        loaded
                    }
                })
            {
                rec.config.state_blob = cfg.state_blob.clone();
                // Keep the mounted record's sidechain routing in sync too —
                // the send loop below routes from rec.config, so live edits
                // to the sidechain source otherwise never reach the engine.
                rec.config.sidechain_track_id = cfg.sidechain_track_id;
                if rec.config.bypassed != cfg.bypassed {
                    send(ClapTrackCommand::SetBypassed {
                        track_id,
                        role,
                        bypassed: cfg.bypassed,
                    });
                    rec.config.bypassed = cfg.bypassed;
                }
                continue;
            }

            // A fresh load: skip slots that already failed with this exact
            // plug-in during this backlog, and stop for this frame once the
            // budget is spent (the rest mount on the following frames).
            if continuation
                && self
                    .clap
                    .failed_mounts
                    .get(&key)
                    .is_some_and(|(bundle, id)| *bundle == cfg.bundle_path && *id == cfg.plugin_id)
            {
                continue;
            }
            // Third-party plug-ins pass a one-time safety check in a worker
            // process before their first live mount (Plan 7.4 phase A).
            if crate::plugin_probe::needs_probe(&cfg.bundle_path)
                && let Some(probe_key) =
                    crate::plugin_probe::probe_key(&cfg.bundle_path, &cfg.plugin_id)
            {
                use crate::plugin_probe::Gate;
                match self.clap.probes.gate(&probe_key) {
                    Gate::Mount => {}
                    Gate::Checking => {
                        self.clap.probes.start(
                            &probe_key,
                            crate::plugin_worker::ProbeJob {
                                bundle_path: cfg.bundle_path.clone(),
                                plugin_id: cfg.plugin_id.clone(),
                                plugin_name: cfg.plugin_name.clone(),
                                instrument: role == ClapPluginRole::Instrument,
                                sample_rate: host.sample_rate,
                            },
                        );
                        self.clap.probe_held.insert(key, (probe_key, None));
                        continue;
                    }
                    Gate::Blocked(message) => {
                        let name = if cfg.plugin_name.is_empty() {
                            &cfg.plugin_id
                        } else {
                            &cfg.plugin_name
                        };
                        first_err.get_or_insert_with(|| format!("{name} {message}"));
                        self.clap.probe_held.insert(key, (probe_key, Some(message)));
                        if self.clap.mounted.remove(&key).is_some() {
                            send(ClapTrackCommand::SetNode {
                                track_id,
                                role,
                                node: None,
                            });
                        }
                        continue;
                    }
                }
            }
            if !budget.allow(std::time::Instant::now()) {
                self.clap.mount_backlog = true;
                continue;
            }
            let expanded = match daw_engine::sample_refs::expand_for_plugin_reporting(
                &cfg.plugin_id,
                &cfg.state_blob,
                &mut self.audio_cache,
            ) {
                Ok((expanded, warnings)) => {
                    // A missing drum pad is skipped, not fatal: report it
                    // while still mounting the other pads.
                    if let Some(warning) = warnings.into_iter().next() {
                        first_err.get_or_insert_with(|| format!("{}: {warning}", cfg.plugin_name));
                    }
                    expanded.into_owned()
                }
                Err(err) => {
                    // Like missing timeline media: mount without the sample
                    // (the reference stays in the project for a relink).
                    first_err.get_or_insert_with(|| format!("{}: {err}", cfg.plugin_name));
                    cfg.state_blob.to_vec()
                }
            };
            let state_opt = (!expanded.is_empty()).then_some(expanded.as_slice());
            match LoadedClapPlugin::load_from_path(
                Path::new(&cfg.bundle_path),
                &cfg.plugin_id,
                &cfg.plugin_name,
                role,
                host.sample_rate,
                MAX_BLOCK_FRAMES,
                state_opt,
            ) {
                Ok((mut loaded, mut node)) => {
                    node.set_bypassed(cfg.bypassed);
                    if cfg.isolated {
                        let child_state = loaded.save_state().ok();
                        if let Err(err) =
                            node.isolate(Path::new(&cfg.bundle_path), host.sample_rate, child_state)
                        {
                            first_err.get_or_insert_with(|| {
                                format!(
                                    "{}: isolation unavailable ({err}); running in-process",
                                    cfg.plugin_name
                                )
                            });
                        }
                    }
                    let instance_id = loaded.instance_id();
                    let initial_state = loaded
                        .save_state()
                        .ok()
                        .map(|saved| {
                            daw_engine::sample_refs::compact_saved_state(
                                &cfg.plugin_id,
                                &saved,
                                &cfg.state_blob,
                            )
                            .unwrap_or(saved)
                        })
                        .map(Into::into);
                    send(ClapTrackCommand::SetNode {
                        track_id,
                        role,
                        node: Some(node),
                    });
                    self.clap.instances.insert(instance_id, loaded);
                    self.clap.mounted.insert(
                        key,
                        MountedClapRecord {
                            instance_id,
                            config: cfg.clone(),
                            initial_state,
                        },
                    );
                }
                Err(err) => {
                    self.clap
                        .failed_mounts
                        .insert(key, (cfg.bundle_path.clone(), cfg.plugin_id.clone()));
                    first_err
                        .get_or_insert_with(|| format!("Could not load {}: {err}", cfg.plugin_id));
                    if !daw_engine::clap_host::bundle_path_loads_here(&cfg.bundle_path) {
                        foreign_path_failed = true;
                    }
                    if self.clap.mounted.remove(&key).is_some() {
                        send(ClapTrackCommand::SetNode {
                            track_id,
                            role,
                            node: None,
                        });
                    }
                }
            }
        }

        // Route sidechain sources for every mounted effect (idempotent).
        for (&(track_id, role), rec) in &self.clap.mounted {
            if matches!(role, ClapPluginRole::Effect(_)) {
                send(ClapTrackCommand::SetSidechain {
                    track_id,
                    role,
                    source_track_id: rec.config.sidechain_track_id,
                });
            }
        }

        if state_loaded {
            self.clap.param_cache = None;
            self.device_chain.param_cache.clear();
        }
        if let Some(err) = first_err {
            self.clap.error = Some(err.clone());
            if let Some(t) = ui_time {
                self.set_status(err, true, t);
            }
        } else if !continuation {
            // A continuation that hit no new error keeps earlier errors.
            self.clap.error = None;
        }
        // A plug-in saved under a path this machine does not have (another
        // OS or install location): scan once in the background so it can be
        // relinked by plug-in ID when the scan lands (`poll_clap_scan`).
        if foreign_path_failed && self.clap.scan_rx.is_none() && !self.clap.auto_scanned {
            self.clap.auto_scanned = true;
            let (tx, rx) = std::sync::mpsc::channel();
            self.clap.scan_rx = Some(rx);
            std::thread::spawn(move || {
                let _ = tx.send(crate::plugin_worker::scan());
            });
        }
    }
}

/// Per-frame time budget for instantiating/activating plug-ins. The first
/// mount always proceeds (so a backlog always drains); later ones only
/// while the frame has spent less than [`MountBudget::LIMIT`].
struct MountBudget {
    started: std::time::Instant,
    mounts: usize,
}

impl MountBudget {
    const LIMIT: std::time::Duration = std::time::Duration::from_millis(12);

    fn start(now: std::time::Instant) -> Self {
        Self {
            started: now,
            mounts: 0,
        }
    }

    /// Whether another mount fits this frame (counts it when it does).
    fn allow(&mut self, now: std::time::Instant) -> bool {
        if self.mounts > 0 && now.duration_since(self.started) >= Self::LIMIT {
            return false;
        }
        self.mounts += 1;
        true
    }
}

/// Re-attaches the sample references of the state the host last loaded
/// (`reference`) to a state read back from the plug-in, so projects and
/// undo steps never hold the plug-in's inline PCM.
fn compact_with(plugin_id: &str, saved: Vec<u8>, reference: &[u8]) -> Vec<u8> {
    daw_engine::sample_refs::compact_saved_state(plugin_id, &saved, reference).unwrap_or(saved)
}

/// Saves a plug-in's state when forced or when it may have changed.
fn save_if_needed(
    loaded: &mut daw_engine::clap_host::LoadedClapPlugin,
    force: bool,
) -> Option<Result<Vec<u8>, daw_engine::clap_host::ClapHostError>> {
    if force {
        Some(loaded.save_state_clearing_dirty())
    } else {
        loaded.save_state_if_dirty()
    }
}

/// A plug-in whose `state.save` failed during a snapshot. Durable-write
/// paths (save, export) surface these instead of silently writing the
/// project's stale state blob and marking the project clean.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ClapStateSaveFailure {
    pub plugin_id: String,
    pub error: String,
}

/// Folds one plug-in save attempt into `failures`: `Ok` yields the blob,
/// `Err` is recorded (never silently dropped), `None` (plug-in not dirty)
/// is skipped without a failure.
fn apply_snapshot_result(
    failures: &mut Vec<ClapStateSaveFailure>,
    plugin_id: &str,
    result: Option<Result<Vec<u8>, String>>,
) -> Option<Vec<u8>> {
    match result {
        Some(Ok(blob)) => Some(blob),
        Some(Err(error)) => {
            failures.push(ClapStateSaveFailure {
                plugin_id: plugin_id.to_owned(),
                error,
            });
            None
        }
        None => None,
    }
}

/// Abort message for durable writes when any plug-in state failed to
/// save. Callers return before writing and before clearing the dirty
/// flag or recovery snapshot.
pub(crate) fn snapshot_abort_message(failures: &[ClapStateSaveFailure]) -> Option<String> {
    failures.first().map(|failure| {
        format!(
            "Couldn't save plug-in state for {}: {} — nothing was written. \
             Fix or reload the plug-in, then save again",
            failure.plugin_id, failure.error
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_errors_propagate_and_block_durable_save() {
        let mut failures = Vec::new();
        // Err is recorded with its slot, not silently dropped.
        assert_eq!(
            apply_snapshot_result(
                &mut failures,
                "org.example.bad",
                Some(Err("state.save exploded".to_owned())),
            ),
            None
        );
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].plugin_id, "org.example.bad");
        assert!(
            failures[0].error.contains("exploded"),
            "error text preserved: {}",
            failures[0].error
        );
        // Ok passes the blob through; None (clean plug-in) records nothing.
        assert_eq!(
            apply_snapshot_result(&mut failures, "org.example.good", Some(Ok(vec![1, 2, 3]))),
            Some(vec![1, 2, 3])
        );
        assert_eq!(
            apply_snapshot_result(&mut failures, "org.example.clean", None),
            None
        );
        assert_eq!(failures.len(), 1, "only the real failure is recorded");
        // Durable-save gate: a recorded failure blocks the write (callers
        // return before clearing dirty/recovery); no failure passes.
        let message =
            snapshot_abort_message(&failures).expect("recorded failure must block durable save");
        assert!(
            message.contains("org.example.bad"),
            "names the plug-in: {message}"
        );
        assert!(message.contains("exploded"), "carries the error: {message}");
        assert!(snapshot_abort_message(&[]).is_none());
    }

    #[test]
    fn poll_snapshot_failure_keeps_project_dirty_and_surfaces_error() {
        let mut app = DawApp::new();
        let failures = vec![ClapStateSaveFailure {
            plugin_id: "org.example.bad".to_owned(),
            error: "state.save exploded".to_owned(),
        }];
        assert!(
            app.poll_snapshot_failed(&failures),
            "a failed poll snapshot must abort the dirty recompute"
        );
        assert!(app.is_dirty, "project stays dirty while a snapshot fails");
        assert!(
            app.clap
                .error
                .as_deref()
                .is_some_and(|error| error.contains("exploded")),
            "failure is surfaced, not silently dropped: {:?}",
            app.clap.error
        );
        // A clean snapshot pass does not abort and does not force dirty.
        let mut clean = DawApp::new();
        assert!(!clean.poll_snapshot_failed(&[]));
        assert!(!clean.is_dirty);
    }

    #[test]
    fn mount_budget_always_allows_one_then_stops_at_the_limit() {
        let t0 = std::time::Instant::now();
        let mut budget = MountBudget::start(t0);
        let late = t0 + MountBudget::LIMIT * 3;
        assert!(budget.allow(late), "the first mount always proceeds");
        assert!(
            !budget.allow(late),
            "then the spent budget stops further mounts"
        );
        let mut quick = MountBudget::start(t0);
        for _ in 0..5 {
            assert!(quick.allow(t0 + std::time::Duration::from_millis(1)));
        }
        assert!(!quick.allow(t0 + MountBudget::LIMIT));
    }
}
````

### FILE `crates/daw-ui/src/plugin_probe.rs` (270 lines, 9.2 KB)

````rust
//! Pre-mount safety checks for third-party plug-ins (Plan 7.4 phase A).
//!
//! The first time a plug-in version is about to be mounted live, it is
//! loaded, activated, run and state-round-tripped in a worker process
//! (`plugin_worker::probe`). Results are cached per bundle version in the
//! data folder; a plug-in that crashed, hung or failed is not mounted until
//! the user chooses "Mount anyway". Built-in plug-ins are never probed.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use serde::{Deserialize, Serialize};

use crate::plugin_worker::{ProbeJob, ProbeOutcome};

/// Cache key: plug-in id, bundle path and the bundle's size and
/// modification time, so updating a plug-in re-checks it. `None` when the
/// bundle cannot be inspected (the mount then reports its own error).
pub(crate) fn probe_key(bundle_path: &str, plugin_id: &str) -> Option<String> {
    let metadata = std::fs::metadata(bundle_path).ok()?;
    let modified = metadata
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some(format!(
        "{plugin_id}|{bundle_path}|{}|{modified}",
        metadata.len()
    ))
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct ProbeRecord {
    outcome: ProbeOutcome,
    /// The user chose "Mount anyway" for a failed check.
    #[serde(default)]
    allowed: bool,
}

/// What the mount path should do with a slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Gate {
    Mount,
    /// A check is running (or must start); mount when it passes.
    Checking,
    /// The check failed; the message says how.
    Blocked(String),
}

/// Probe results (persisted) and the checks currently running.
#[derive(Default)]
pub(crate) struct PluginProbes {
    path: Option<PathBuf>,
    records: BTreeMap<String, ProbeRecord>,
    running: HashMap<String, mpsc::Receiver<ProbeOutcome>>,
}

impl PluginProbes {
    /// Loads cached results from `path` (missing or corrupt = empty).
    pub(crate) fn load(path: Option<PathBuf>) -> Self {
        let records = path
            .as_deref()
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self {
            path,
            records,
            running: HashMap::new(),
        }
    }

    /// `<data dir>/plugin-probes.json`.
    pub(crate) fn default_path() -> Option<PathBuf> {
        Some(crate::app_settings::data_dir()?.join("plugin-probes.json"))
    }

    fn save(&self) {
        let Some(path) = &self.path else {
            return;
        };
        if let Some(dir) = path.parent()
            && std::fs::create_dir_all(dir).is_ok()
            && let Ok(bytes) = serde_json::to_vec_pretty(&self.records)
        {
            let _ = daw_core::file_io::write_atomically(path, &bytes, true);
        }
    }

    /// Whether `key` may mount now.
    pub(crate) fn gate(&self, key: &str) -> Gate {
        match self.records.get(key) {
            Some(record) if record.allowed => Gate::Mount,
            Some(ProbeRecord {
                outcome: ProbeOutcome::Ok,
                ..
            }) => Gate::Mount,
            Some(ProbeRecord { outcome, .. }) => Gate::Blocked(describe(outcome)),
            None => Gate::Checking,
        }
    }

    /// Starts a background check for `key` unless one is already running.
    pub(crate) fn start(&mut self, key: &str, job: ProbeJob) {
        self.start_with(key, move || crate::plugin_worker::probe(&job));
    }

    fn start_with(&mut self, key: &str, run: impl FnOnce() -> ProbeOutcome + Send + 'static) {
        if self.running.contains_key(key) || self.records.contains_key(key) {
            return;
        }
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(run());
        });
        self.running.insert(key.to_owned(), rx);
    }

    /// Collects finished checks. Returns `(newly finished, failures as
    /// messages)`; the caller re-syncs plug-ins when anything finished.
    pub(crate) fn poll(&mut self) -> (usize, Vec<String>) {
        let mut finished = Vec::new();
        self.running.retain(|key, rx| match rx.try_recv() {
            Ok(outcome) => {
                finished.push((key.clone(), outcome));
                false
            }
            Err(mpsc::TryRecvError::Empty) => true,
            Err(mpsc::TryRecvError::Disconnected) => {
                finished.push((
                    key.clone(),
                    ProbeOutcome::Crashed("the check stopped unexpectedly".to_owned()),
                ));
                false
            }
        });
        let count = finished.len();
        let mut failures = Vec::new();
        for (key, outcome) in finished {
            if outcome != ProbeOutcome::Ok {
                let name = key.split('|').next().unwrap_or_default();
                failures.push(format!("{name}: {}", describe(&outcome)));
            }
            self.records.insert(
                key,
                ProbeRecord {
                    outcome,
                    allowed: false,
                },
            );
        }
        if count > 0 {
            self.save();
        }
        (count, failures)
    }

    /// "Mount anyway" for a failed check.
    pub(crate) fn allow(&mut self, key: &str) {
        if let Some(record) = self.records.get_mut(key) {
            record.allowed = true;
            self.save();
        }
    }

    /// Forgets a result so the next mount checks again ("Retry check").
    pub(crate) fn forget(&mut self, key: &str) {
        if self.records.remove(key).is_some() {
            self.save();
        }
    }

    pub(crate) fn any_running(&self) -> bool {
        !self.running.is_empty()
    }
}

fn describe(outcome: &ProbeOutcome) -> String {
    match outcome {
        ProbeOutcome::Ok => "passed its safety check".to_owned(),
        ProbeOutcome::Crashed(detail) => {
            format!("crashed during its safety check ({detail}), so it wasn't loaded")
        }
        ProbeOutcome::Hung => {
            "stopped responding during its safety check, so it wasn't loaded".to_owned()
        }
        ProbeOutcome::Failed(error) => format!("failed its safety check: {error}"),
    }
}

/// Whether `bundle_path` is one of OverDAW's own plug-ins (never probed).
pub(crate) fn needs_probe(bundle_path: &str) -> bool {
    !daw_engine::clap_host::is_builtin_bundle(Path::new(bundle_path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait(probes: &mut PluginProbes) -> (usize, Vec<String>) {
        for _ in 0..200 {
            let polled = probes.poll();
            if polled.0 > 0 {
                return polled;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("probe never finished");
    }

    #[test]
    fn checks_run_once_persist_and_gate_mounting() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plugin-probes.json");
        let mut probes = PluginProbes::load(Some(path.clone()));
        assert_eq!(probes.gate("good"), Gate::Checking);
        probes.start_with("good", || ProbeOutcome::Ok);
        probes.start_with("good", || panic!("never started twice"));
        probes.start_with("bad", || ProbeOutcome::Hung);
        let mut finished = 0;
        let mut failures = Vec::new();
        while finished < 2 {
            let (count, mut more) = wait(&mut probes);
            finished += count;
            failures.append(&mut more);
        }
        assert_eq!(probes.gate("good"), Gate::Mount);
        assert!(
            matches!(probes.gate("bad"), Gate::Blocked(message) if message.contains("stopped responding"))
        );
        assert_eq!(failures.len(), 1);
        assert!(!probes.any_running());

        // Persisted, and "Mount anyway" sticks across a reload.
        let mut reloaded = PluginProbes::load(Some(path.clone()));
        assert_eq!(reloaded.gate("good"), Gate::Mount);
        reloaded.allow("bad");
        assert_eq!(
            PluginProbes::load(Some(path.clone())).gate("bad"),
            Gate::Mount
        );
        // Retry: forgetting returns it to Checking.
        reloaded.forget("bad");
        assert_eq!(PluginProbes::load(Some(path)).gate("bad"), Gate::Checking);
    }

    #[test]
    fn a_check_that_dies_counts_as_a_crash() {
        let mut probes = PluginProbes::load(None);
        probes.start_with("dies", || panic!("worker thread died"));
        let (_, failures) = wait(&mut probes);
        assert!(failures[0].contains("crashed"), "{failures:?}");
    }

    #[test]
    fn keys_change_when_the_bundle_changes() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("Plug.clap");
        std::fs::write(&bundle, b"v1").unwrap();
        let path = bundle.to_string_lossy();
        let first = probe_key(&path, "com.example.plug").unwrap();
        std::fs::write(&bundle, b"version 2").unwrap();
        assert_ne!(probe_key(&path, "com.example.plug").unwrap(), first);
        assert!(probe_key("C:/missing/Plug.clap", "x").is_none());
        assert!(!needs_probe(daw_engine::clap_host::BUILTIN_BUNDLE_PATH));
        assert!(needs_probe(&path));
    }
}
````

### FILE `crates/daw-ui/src/media.rs` (677 lines, 26.5 KB)

````rust
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};

use daw_core::{Command, DecodedAudio, PreparedAudioClips, Project, snap_tick_floor};
use daw_engine::{TempoClipRender, decode_audio_file};

use crate::{DawApp, SelectedClip};

pub(crate) enum MediaUse {
    Session,
    Import {
        track_id: u64,
        tick: u64,
    },
    /// Drop-to-new-track: appends the track and clip atomically (one undo
    /// step) only after the decode succeeds.
    ImportNewTrack {
        tick: u64,
    },
    Relink {
        previous: PathBuf,
    },
    Tempo(TempoClipRender),
    /// Audition decode for the sample browser preview path.
    Preview,
    /// A sample for a sampler slot (applied when the decode lands).
    SamplerSample {
        track_id: u64,
        role: daw_engine::clap_host::ClapPluginRole,
    },
    /// A sample for a drum rack pad (applied when the decode lands).
    DrumPadSample {
        track_id: u64,
        pad: usize,
    },
}

struct Request {
    session: u64,
    path: PathBuf,
    usage: MediaUse,
}

struct Reply {
    request: Request,
    decoded: Result<Arc<DecodedAudio>, String>,
}

pub(crate) struct MediaLoader {
    session: Arc<AtomicU64>,
    requests: Sender<Request>,
    replies: Receiver<Reply>,
    pending: HashSet<PathBuf>,
    pending_tempo: HashSet<(u64, u64)>,
    jobs: usize,
}

impl MediaLoader {
    pub(crate) fn new() -> Self {
        let (requests, input) = mpsc::channel::<Request>();
        let (output, replies) = mpsc::channel();
        let session = Arc::new(AtomicU64::new(0));
        let active_session = Arc::clone(&session);
        std::thread::spawn(move || {
            while let Ok(request) = input.recv() {
                if request.session != active_session.load(Ordering::Relaxed) {
                    continue;
                }
                let decoded = match &request.usage {
                    MediaUse::Tempo(render) => render.render().map_err(|err| err.to_string()),
                    _ => decode_audio_file(&request.path).map_err(|err| err.to_string()),
                };
                if output.send(Reply { request, decoded }).is_err() {
                    break;
                }
            }
        });
        Self {
            session,
            requests,
            replies,
            pending: HashSet::new(),
            pending_tempo: HashSet::new(),
            jobs: 0,
        }
    }

    pub(crate) fn reset(&mut self) {
        self.session.fetch_add(1, Ordering::Relaxed);
        self.pending.clear();
        self.pending_tempo.clear();
        self.jobs = 0;
    }

    pub(crate) fn is_loading(&self) -> bool {
        self.jobs > 0
    }

    pub(crate) fn request(&mut self, path: PathBuf, usage: MediaUse) -> bool {
        if self
            .requests
            .send(Request {
                session: self.session.load(Ordering::Relaxed),
                path,
                usage,
            })
            .is_ok()
        {
            self.jobs += 1;
            true
        } else {
            false
        }
    }
}

impl DawApp {
    pub(crate) fn sync_audio_clips_to_engine(&mut self) {
        if self.playback_blocked_over_budget() {
            return;
        }
        self.audio_cache.retain_project_media_in(
            &self.project,
            self.current_project_path.as_deref().and_then(Path::parent),
        );
        for clip in self.project.tracks.iter().flat_map(|t| t.media_clips()) {
            let path = Path::new(&clip.file_path);
            if self.audio_cache.get_cached(path).is_none()
                && self.audio_cache.cached_failure(path).is_none()
                && self.media_loader.pending.insert(path.to_path_buf())
            {
                self.media_loader
                    .request(path.to_path_buf(), MediaUse::Session);
            }
        }
        let tempo = self.project.tempo_map();
        for clip in self
            .project
            .tracks
            .iter()
            .flat_map(|t| t.playback_audio_clips())
        {
            for render in self.audio_cache.pending_tempo_renders(clip, &tempo) {
                let key = (render.clip_id, render.iter_index);
                if !self.media_loader.pending_tempo.contains(&key)
                    && self
                        .media_loader
                        .request(PathBuf::from(&clip.file_path), MediaUse::Tempo(render))
                {
                    self.media_loader.pending_tempo.insert(key);
                }
            }
        }
        let (schedule, _) = self.audio_cache.build_cached_schedule(&self.project);
        self.send_command(daw_core::Command::SwapPreparedAudioClips(Box::new(
            PreparedAudioClips::new(schedule),
        )));
    }

    pub(crate) fn import_audio(&mut self, path: PathBuf, ui_time: f64) {
        let Some(track_id) = self.active_track_id() else {
            self.set_status("Select a track to import audio", true, ui_time);
            return;
        };
        let tick = snap_tick_floor(
            self.transport.playhead_tick,
            self.timeline
                .snap
                .ticks(self.project.transport.time_signature),
        );
        self.import_audio_at(path, track_id, tick);
    }

    pub(crate) fn import_audio_at(&mut self, path: PathBuf, track_id: u64, tick: u64) {
        if self
            .project
            .track(track_id)
            .is_some_and(daw_core::Track::is_frozen)
        {
            self.set_status(
                "Unfreeze the track before importing audio",
                true,
                self.last_ui_time,
            );
            return;
        }
        self.media_loader
            .request(path, MediaUse::Import { track_id, tick });
    }

    pub(crate) fn import_audio_new_track(&mut self, path: PathBuf, tick: u64) {
        self.media_loader
            .request(path, MediaUse::ImportNewTrack { tick });
    }

    pub(crate) fn relink_audio(&mut self, previous: PathBuf, path: PathBuf) {
        self.media_loader
            .request(path, MediaUse::Relink { previous });
    }

    pub(crate) fn poll_media(&mut self, ui_time: f64) {
        let mut changed = false;
        while let Ok(Reply { request, decoded }) = self.media_loader.replies.try_recv() {
            let Request {
                session,
                path,
                usage,
            } = request;
            if session != self.media_loader.session.load(Ordering::Relaxed) {
                continue;
            }
            self.media_loader.jobs -= 1;
            if let MediaUse::Tempo(render) = usage {
                self.media_loader
                    .pending_tempo
                    .remove(&(render.clip_id, render.iter_index));
                if references(&self.project, &path) {
                    if let Err(error) = &decoded {
                        self.set_status(
                            format!("Could not stretch audio to the project tempo: {error}"),
                            true,
                            ui_time,
                        );
                    }
                    self.audio_cache.cache_tempo_audio(render, decoded);
                }
                changed = true;
                continue;
            }
            if matches!(usage, MediaUse::Session) {
                self.media_loader.pending.remove(&path);
                if !references(&self.project, &path) {
                    continue;
                }
            }
            let buffer = match decoded {
                Ok(buffer) => buffer,
                Err(error) => {
                    self.set_status(
                        format!("Could not load {}: {error}", path.display()),
                        true,
                        ui_time,
                    );
                    if matches!(usage, MediaUse::Session) {
                        self.audio_cache.record_failure(path.clone(), error);
                    }
                    // Only clear the pending marker when the failed load is
                    // the one still pending; a stale error must not cancel
                    // a newer preview request.
                    if matches!(usage, MediaUse::Preview)
                        && self.samples.preview_pending.as_deref() == Some(path.as_path())
                    {
                        self.samples.preview_pending = None;
                    }
                    continue;
                }
            };

            match usage {
                MediaUse::Session => {}
                MediaUse::SamplerSample { track_id, role } => {
                    self.audio_cache.insert(path.clone(), Arc::clone(&buffer));
                    self.apply_sampler_sample(track_id, role, &path, &buffer, ui_time);
                    continue;
                }
                MediaUse::DrumPadSample { track_id, pad } => {
                    self.audio_cache.insert(path.clone(), Arc::clone(&buffer));
                    self.apply_drum_pad_sample(track_id, pad, &path, &buffer, ui_time);
                    continue;
                }
                MediaUse::Preview => {
                    if self.samples.preview_pending.as_deref() == Some(path.as_path()) {
                        self.samples.preview_pending = None;
                        self.samples.previewing = Some(path.clone());
                        self.send_command(Command::PreviewAudio(Some(Arc::clone(&buffer))));
                    }
                    // Audition buffers never enter the session cache.
                    continue;
                }
                MediaUse::ImportNewTrack { tick } => {
                    if self.project.tracks.len() >= daw_core::MAX_TRACKS {
                        continue;
                    }
                    if self.gesture_in_progress {
                        self.history.end_gesture(&self.project);
                        self.gesture_in_progress = false;
                    }
                    let before = self.project.clone();
                    let tempo = self.project.tempo_map();
                    let end =
                        tempo.seconds_to_tick(tempo.tick_to_seconds(tick) + buffer.duration_secs());
                    let length_ticks = end.saturating_sub(tick).max(1);
                    let name = path
                        .file_stem()
                        .and_then(|stem| stem.to_str())
                        .unwrap_or("Audio Clip");
                    let (track_id, cmd) = crate::append_track(&mut self.project);
                    let Some(id) = self.project.add_audio_clip(
                        track_id,
                        name,
                        path.to_string_lossy(),
                        tick,
                        length_ticks,
                    ) else {
                        continue;
                    };
                    if let Some(clip) = self.project.audio_clip_mut(track_id, id) {
                        clip.source_window_secs = Some(buffer.duration_secs());
                    }
                    // Track + clip land as one atomic undo step. A rejected
                    // edit (too large to save) must not reach the engine.
                    if !self.commit_edit(&before, crate::edit::Sync::NONE) {
                        continue;
                    }
                    self.send_command(cmd);
                    self.selected_track_id = Some(track_id);
                    self.selected_clip = Some(SelectedClip::Audio(id));
                    self.bottom_tab = crate::BottomTab::PianoRoll;
                    self.set_status(format!("Imported {name}"), false, ui_time);
                }
                MediaUse::Tempo(_) => unreachable!("tempo render handled before media import"),
                MediaUse::Import { track_id, tick } => {
                    if !self
                        .project
                        .track(track_id)
                        .is_some_and(daw_core::Track::accepts_clips)
                    {
                        continue;
                    }
                    if self.gesture_in_progress {
                        self.history.end_gesture(&self.project);
                        self.gesture_in_progress = false;
                    }
                    let before = self.project.clone();
                    let tempo = self.project.tempo_map();
                    let end =
                        tempo.seconds_to_tick(tempo.tick_to_seconds(tick) + buffer.duration_secs());
                    let length_ticks = end.saturating_sub(tick).max(1);
                    let name = path
                        .file_stem()
                        .and_then(|stem| stem.to_str())
                        .unwrap_or("Audio Clip");
                    let Some(id) = self.project.add_audio_clip(
                        track_id,
                        name,
                        path.to_string_lossy(),
                        tick,
                        length_ticks,
                    ) else {
                        continue;
                    };
                    if let Some(clip) = self.project.audio_clip_mut(track_id, id) {
                        clip.source_window_secs = Some(buffer.duration_secs());
                    }
                    if !self.commit_edit(&before, crate::edit::Sync::NONE) {
                        continue;
                    }
                    self.selected_track_id = Some(track_id);
                    self.selected_clip = Some(SelectedClip::Audio(id));
                    self.bottom_tab = crate::BottomTab::PianoRoll;
                    self.set_status(format!("Imported {name}"), false, ui_time);
                }
                MediaUse::Relink { previous } => {
                    if !references(&self.project, &previous) {
                        continue;
                    }
                    if path != previous {
                        if self.gesture_in_progress {
                            self.history.end_gesture(&self.project);
                            self.gesture_in_progress = false;
                        }
                        let before = self.project.clone();
                        let new_path = path.to_string_lossy().into_owned();
                        let new_duration = buffer.duration_secs();
                        for clip in self
                            .project
                            .tracks
                            .iter_mut()
                            .filter(|track| {
                                track
                                    .all_media_paths()
                                    .any(|media| Path::new(media) == previous)
                            })
                            .flat_map(|track| {
                                let track = &mut **track;
                                track.audio_clips.iter_mut().chain(&mut track.frozen)
                            })
                        {
                            if Path::new(&clip.file_path) == previous {
                                clip.file_path = new_path.clone();
                                // Refresh a stale/absent duration against
                                // the newly linked file's actual length.
                                let refresh = match clip.source_window_secs {
                                    None => true,
                                    Some(duration) => clip.offset_secs + duration > new_duration,
                                };
                                if refresh {
                                    clip.source_window_secs =
                                        Some((new_duration - clip.offset_secs).max(0.0));
                                }
                            }
                            for take in &mut clip.takes {
                                if Path::new(&take.file_path) == previous {
                                    take.file_path = new_path.clone();
                                }
                            }
                        }
                        // Sampler / drum rack references point at the same
                        // missing file: relink them too. Drum pads store the
                        // file length, so refresh their frame window to the
                        // replacement's actual length.
                        // Clamp to the pad limit: expansion truncates PCM to
                        // MAX_PAD_FRAMES, so storing more would over-count
                        // the rack's total-frame cap in `pad_sample_frames`.
                        let pad_frames =
                            u32::try_from(buffer.frame_count().min(daw_plugins::MAX_PAD_FRAMES))
                                .unwrap_or(u32::MAX);
                        let relinked_samples =
                            daw_engine::sample_refs::remap_project_sample_paths_with_frames(
                                &mut self.project,
                                |reference| {
                                    (Path::new(reference) == previous)
                                        .then(|| (new_path.clone(), Some(pad_frames)))
                                },
                            );
                        // Cache the replacement before the CLAP resync so
                        // expansion reuses this decode instead of
                        // synchronously re-decoding the file on the UI
                        // thread (matching SamplerSample / DrumPadSample).
                        self.audio_cache.insert(path.clone(), Arc::clone(&buffer));
                        self.commit_edit(
                            &before,
                            if relinked_samples > 0 {
                                crate::edit::Sync::CLAP
                            } else {
                                crate::edit::Sync::NONE
                            },
                        );
                    }
                    self.clear_missing_export_error();
                    self.set_status(format!("Loaded {}", path.display()), false, ui_time);
                }
            }
            self.audio_cache.insert(path, buffer);
            changed = true;
        }
        if changed {
            self.sync_audio_clips_to_engine();
        }
    }
}

fn references(project: &Project, path: &Path) -> bool {
    project
        .tracks
        .iter()
        .flat_map(|t| t.all_media_paths())
        .any(|media_path| Path::new(media_path) == path)
        || daw_engine::sample_refs::project_sample_paths(project)
            .iter()
            .any(|media_path| Path::new(media_path) == path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relink_updates_inactive_take_paths() {
        let dir = tempfile::tempdir().unwrap();
        let replacement = dir.path().join("replacement.wav");
        let missing = dir.path().join("missing.wav");
        daw_engine::write_recording_wav(&replacement, 8_000, &[0.1; 16_000]).unwrap();

        let mut app = crate::DawApp::new();
        let track = app.project.tracks[0].id;
        let clip_id = app
            .project
            .add_audio_clip(track, "Take", "present.wav", 0, 960)
            .unwrap();
        let clip = app.project.audio_clip_mut(track, clip_id).unwrap();
        clip.takes = vec![
            daw_core::AudioTake {
                name: "Take 1".to_owned(),
                file_path: "present.wav".to_owned(),
                offset_secs: 0.0,
            },
            daw_core::AudioTake {
                name: "Take 2".to_owned(),
                file_path: missing.to_string_lossy().into_owned(),
                offset_secs: 0.2,
            },
        ];
        clip.active_take = 0;

        app.relink_audio(missing.clone(), replacement.clone());
        for _ in 0..300 {
            app.poll_media(0.0);
            let updated = app
                .project
                .audio_clip(track, clip_id)
                .unwrap()
                .takes
                .iter()
                .any(|take| Path::new(&take.file_path) == replacement);
            if updated {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let clip = app.project.audio_clip(track, clip_id).unwrap();
        assert_eq!(clip.file_path, "present.wav", "active file untouched");
        assert_eq!(
            clip.takes[1].file_path,
            replacement.to_string_lossy(),
            "inactive take relinked"
        );
        assert!(
            !references(&app.project, &missing),
            "old missing path no longer referenced"
        );
    }

    #[test]
    fn relink_updates_sampler_and_drum_rack_references() {
        let dir = tempfile::tempdir().unwrap();
        let replacement = dir.path().join("replacement.wav");
        let missing = dir.path().join("missing.wav");
        daw_engine::write_recording_wav(&replacement, 8_000, &[0.1; 16_000]).unwrap();

        let mut app = crate::DawApp::new();
        let sampler_track = app.project.tracks[0].id;
        app.project
            .track_mut(sampler_track)
            .unwrap()
            .clap_instrument = Some(daw_core::ClapPluginConfig {
            plugin_id: daw_plugins::SAMPLER_ID.to_owned(),
            state_blob: daw_engine::sample_refs::pack_sampler_ref_state(
                &[],
                &daw_engine::sample_refs::SampleRef::whole(missing.to_string_lossy()),
                None,
            )
            .into(),
            ..Default::default()
        });
        let rack_track = app.project.add_track("Rack").unwrap();
        app.project.track_mut(rack_track).unwrap().clap_instrument =
            Some(daw_core::ClapPluginConfig {
                plugin_id: daw_plugins::DRUM_RACK_ID.to_owned(),
                state_blob: daw_engine::sample_refs::set_pad_sample_ref(
                    &[],
                    0,
                    &daw_plugins::DrumPadMeta::default(),
                    daw_engine::sample_refs::SampleRef {
                        path: missing.to_string_lossy().into_owned(),
                        start_frame: 0,
                        frames: 1_600,
                    },
                )
                .into(),
                ..Default::default()
            });

        assert!(
            references(&app.project, &missing),
            "sample refs count as project media"
        );
        app.relink_audio(missing.clone(), replacement.clone());
        for _ in 0..300 {
            app.poll_media(0.0);
            let sampler_done = app
                .project
                .track(sampler_track)
                .and_then(|track| track.clap_instrument.as_ref())
                .and_then(|cfg| daw_engine::sample_refs::sampler_sample_ref(&cfg.state_blob))
                .is_some_and(|sample| Path::new(&sample.path) == replacement);
            if sampler_done {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let sampler = app
            .project
            .track(sampler_track)
            .and_then(|track| track.clap_instrument.as_ref())
            .and_then(|cfg| daw_engine::sample_refs::sampler_sample_ref(&cfg.state_blob))
            .unwrap();
        assert_eq!(Path::new(&sampler.path), replacement);
        let pad = app
            .project
            .track(rack_track)
            .and_then(|track| track.clap_instrument.as_ref())
            .and_then(|cfg| daw_engine::sample_refs::pad_sample_ref(&cfg.state_blob, 0))
            .unwrap();
        assert_eq!(Path::new(&pad.path), replacement);
        assert_eq!(
            pad.frames, 8_000,
            "relink must refresh the drum pad's stored frame length"
        );
        assert!(!references(&app.project, &missing));
    }

    #[test]
    fn relink_clamps_drum_pad_frames_to_pad_limit() {
        // Expansion truncates pad PCM to MAX_PAD_FRAMES, so the stored
        // frame count from a relink must be clamped too — otherwise
        // `pad_sample_frames` over-counts the rack's total-frame cap and
        // falsely blocks loading other pads.
        let dir = tempfile::tempdir().unwrap();
        let replacement = dir.path().join("long-replacement.wav");
        let missing = dir.path().join("missing.wav");
        // Twice the pad limit plus slack (the stereo writer halves the
        // slice into frames), so the decoded buffer exceeds MAX_PAD_FRAMES.
        let samples = vec![0.1_f32; daw_plugins::MAX_PAD_FRAMES * 2 + 2_000];
        daw_engine::write_recording_wav(&replacement, 8_000, &samples).unwrap();

        let mut app = crate::DawApp::new();
        let rack_track = app.project.add_track("Rack").unwrap();
        app.project.track_mut(rack_track).unwrap().clap_instrument =
            Some(daw_core::ClapPluginConfig {
                plugin_id: daw_plugins::DRUM_RACK_ID.to_owned(),
                state_blob: daw_engine::sample_refs::set_pad_sample_ref(
                    &[],
                    0,
                    &daw_plugins::DrumPadMeta::default(),
                    daw_engine::sample_refs::SampleRef {
                        path: missing.to_string_lossy().into_owned(),
                        start_frame: 0,
                        frames: 1_600,
                    },
                )
                .into(),
                ..Default::default()
            });

        app.relink_audio(missing.clone(), replacement.clone());
        for _ in 0..300 {
            app.poll_media(0.0);
            let done = app
                .project
                .track(rack_track)
                .and_then(|track| track.clap_instrument.as_ref())
                .and_then(|cfg| daw_engine::sample_refs::pad_sample_ref(&cfg.state_blob, 0))
                .is_some_and(|pad| Path::new(&pad.path) == replacement);
            if done {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let pad = app
            .project
            .track(rack_track)
            .and_then(|track| track.clap_instrument.as_ref())
            .and_then(|cfg| daw_engine::sample_refs::pad_sample_ref(&cfg.state_blob, 0))
            .unwrap();
        assert_eq!(Path::new(&pad.path), replacement);
        assert_eq!(
            pad.frames as usize,
            daw_plugins::MAX_PAD_FRAMES,
            "relink must clamp the pad frame count to MAX_PAD_FRAMES"
        );
        assert!(
            daw_engine::sample_refs::pad_sample_frames(
                &app.project
                    .track(rack_track)
                    .unwrap()
                    .clap_instrument
                    .as_ref()
                    .unwrap()
                    .state_blob
            )[0] <= daw_plugins::MAX_PAD_FRAMES
        );
    }
}
````

