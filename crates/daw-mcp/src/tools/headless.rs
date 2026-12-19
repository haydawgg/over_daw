//! A co-producer host without a window. The project lives in memory and can
//! be saved to a file after each edit, so scripted sessions and beat evals
//! can drive the real tools and keep what the model made.

use super::*;
use daw_core::{CommitKind, CommitOutcome, EditLog};
use std::path::PathBuf;

/// In-memory [`LiveHostBackend`]: edits, undo, previews, sample search over
/// the given folders, and offline bounces. Built-in plug-ins only; there is
/// no audio device, recorder or plug-in scan.
pub struct HeadlessHost {
    project: Project,
    edits: EditLog,
    memory: SessionMemory,
    preview: Option<BatchPreview>,
    path: Option<PathBuf>,
    sample_folders: Vec<PathBuf>,
    playing: bool,
    playhead_tick: u64,
    metronome: (bool, f32),
}

impl HeadlessHost {
    /// A host on `project`. `path` is where [`Self::save`] writes and what
    /// relative media resolves against; `sample_folders` feed `search_samples`.
    #[must_use]
    pub fn new(project: Project, path: Option<PathBuf>, sample_folders: Vec<PathBuf>) -> Self {
        Self {
            project,
            edits: EditLog::default(),
            memory: SessionMemory::default(),
            preview: None,
            path,
            sample_folders,
            playing: false,
            playhead_tick: 0,
            metronome: (false, 0.5),
        }
    }

    /// The project a new desktop window starts with: one empty instrument
    /// track, no clips, 120 BPM 4/4, loop off.
    #[must_use]
    pub fn empty_project() -> Project {
        let mut p = Project::demo_4bar();
        p.name = "Untitled".to_owned();
        p.tracks.truncate(1);
        if let Some(t) = p.tracks.first_mut() {
            t.name = "Track 1".to_owned();
            t.clips.clear();
        }
        p.transport.playing = false;
        p.transport.playhead_tick = 0;
        p.transport.loop_region.enabled = false;
        p.ensure_valid_next_id();
        p
    }

    /// The current project.
    #[must_use]
    pub fn project(&self) -> &Project {
        &self.project
    }

    /// True while a staged preview is waiting for `apply_preview`.
    #[must_use]
    pub fn has_pending_preview(&self) -> bool {
        self.preview.is_some()
    }

    /// Increases with every committed edit, undo and redo.
    #[must_use]
    pub fn revision(&self) -> u64 {
        self.edits.history().revision()
    }

    /// Undo steps available.
    #[must_use]
    pub fn undo_depth(&self) -> usize {
        self.edits.undo_len()
    }

    /// Writes the project to its path, replacing the file. No-op without a path.
    pub fn save(&self) -> std::io::Result<()> {
        match &self.path {
            Some(path) => self.project.save_to_file_with_overwrite(path, true),
            None => Ok(()),
        }
    }
}

impl LiveHostBackend for HeadlessHost {
    fn project(&self) -> &Project {
        &self.project
    }

    fn memory(&mut self) -> &mut SessionMemory {
        &mut self.memory
    }

    fn batch_preview(&mut self) -> &mut Option<BatchPreview> {
        &mut self.preview
    }

    fn edit_revision(&self) -> (u64, u64) {
        (0, self.edits.history().revision())
    }

    fn discovered_plugins(&self) -> &[DiscoveredClapPlugin] {
        &[]
    }

    fn selection(&self) -> (Option<u64>, Option<u64>) {
        (None, None)
    }

    fn runtime_status(&self) -> HostRuntimeStatus {
        HostRuntimeStatus {
            playing: self.playing,
            playhead_tick: self.playhead_tick,
            playhead_pos: self
                .project
                .signature_map()
                .position(self.playhead_tick)
                .to_string(),
            metronome_enabled: self.metronome.0,
            metronome_gain: self.metronome.1,
            undo_depth: self.edits.undo_len(),
            redo_depth: self.edits.redo_len(),
            ..HostRuntimeStatus::default()
        }
    }

    fn list_slot_params(
        &mut self,
        track_id: u64,
        role: ClapPluginRole,
    ) -> Result<Vec<ParamDto>, String> {
        let cfg = project_slot_mut(&mut self.project, track_id, role)
            .ok_or_else(|| "no plug-in mounted in that slot".to_owned())?;
        inspect_builtin_params(&cfg.plugin_id, &cfg.state_blob).ok_or_else(|| {
            "only built-in plug-ins can be inspected without the desktop app".to_owned()
        })
    }

    fn set_live_params(&mut self, edit: &PluginParamEdit) -> Result<(), String> {
        self.mutate_project(
            EditSync::PLUGINS,
            "Co-Producer: set_plugin_params",
            Box::new(move |project, _focus| {
                edit.apply_to_project(project)?;
                Ok(Value::Null)
            }),
        )?;
        Ok(())
    }

    fn mutate_project(
        &mut self,
        _sync: EditSync,
        label: &str,
        f: ProjectMutation<'_>,
    ) -> Result<Value, String> {
        let before = self.project.clone();
        let mut focus = None;
        match f(&mut self.project, &mut focus) {
            Ok(val) => {
                // The desktop's commit rules: one labeled step, none for a
                // no-op, and a rollback when the result could not be saved.
                let outcome = self.edits.commit(
                    &before,
                    &mut self.project,
                    CommitKind::Immediate,
                    Some(label),
                );
                if let CommitOutcome::Rejected(err) = outcome {
                    return Err(err);
                }
                Ok(val)
            }
            Err(err) => {
                self.project = before;
                Err(err)
            }
        }
    }

    fn run_transport(&mut self, cmd: TransportCommand) -> Result<Value, String> {
        match cmd {
            TransportCommand::Play => self.playing = true,
            TransportCommand::Stop => {
                self.playing = false;
                self.playhead_tick = 0;
            }
            TransportCommand::Pause => self.playing = false,
            TransportCommand::TogglePlay => self.playing = !self.playing,
            TransportCommand::SeekTick(t) => self.playhead_tick = t,
            TransportCommand::SetLoopEnabled(en) => {
                self.project.transport.loop_region.enabled = en;
            }
            TransportCommand::SetMetronome { enabled, gain } => {
                if let Some(e) = enabled {
                    self.metronome.0 = e;
                }
                if let Some(g) = gain {
                    self.metronome.1 = g.clamp(0.0, 1.0);
                }
            }
        }
        serde_json::to_value(self.runtime_status()).map_err(|e| e.to_string())
    }

    fn undo(&mut self) -> Result<Value, String> {
        let prev = self
            .edits
            .undo_project(&self.project)
            .ok_or_else(|| "nothing to undo".to_owned())?;
        self.project = prev;
        Ok(json!({ "undone": true }))
    }

    fn redo(&mut self) -> Result<Value, String> {
        let next = self
            .edits
            .redo_project(&self.project)
            .ok_or_else(|| "nothing to redo".to_owned())?;
        self.project = next;
        Ok(json!({ "redone": true }))
    }

    fn project_path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    fn search_samples(&self, args: &Map<String, Value>) -> Result<Value, String> {
        search_sample_library(&self.sample_folders, &[], &[], args)
    }
}
