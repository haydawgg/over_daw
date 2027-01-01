//! A co-producer host without a window. The project lives in memory and can
//! be saved to a file after each edit, so scripted sessions and beat evals
//! can drive the real tools and keep what the model made.

use super::*;
use daw_core::{CommitKind, CommitOutcome, EditLog};
use std::path::PathBuf;

/// In-memory [`LiveHostBackend`]: edits, undo, previews, sample search over
/// the given folders, and offline bounces. Built-in plug-ins only; there is
/// no audio device, recorder or plug-in scan.
fn fingerprint(path: &Path) -> std::io::Result<Option<[u8; 32]>> {
    use sha2::{Digest, Sha256};
    let mut file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut hash = Sha256::new();
    std::io::copy(&mut file, &mut hash)?;
    Ok(Some(hash.finalize().into()))
}

pub struct HeadlessHost {
    persisted: Option<Option<[u8; 32]>>,
    saved_revision: u64,
    project: Project,
    edits: EditLog,
    memory: SessionMemory,
    preview: Option<BatchPreview>,
    path: Option<PathBuf>,
    sample_folders: Vec<PathBuf>,
    playing: bool,
    playhead_tick: u64,
    metronome: (bool, f32),
    /// When set, every bounce is written here and nowhere else.
    bounce_dir: Option<PathBuf>,
    bounces: u32,
    share_images: bool,
}

impl HeadlessHost {
    /// A host on `project`. `path` is where [`Self::save`] writes and what
    /// relative media resolves against; `sample_folders` feed `search_samples`.
    #[must_use]
    pub fn new(project: Project, path: Option<PathBuf>, sample_folders: Vec<PathBuf>) -> Self {
        Self {
            persisted: path.as_deref().and_then(|p| fingerprint(p).ok()),
            saved_revision: 0,
            project,
            edits: EditLog::default(),
            memory: SessionMemory::default(),
            preview: None,
            path,
            sample_folders,
            playing: false,
            playhead_tick: 0,
            metronome: (false, 0.5),
            bounce_dir: None,
            bounces: 0,
            share_images: false,
        }
    }

    /// Keeps every bounce inside `dir`: a bounce without `output_path` gets
    /// `bounce-N.wav` there, a relative `output_path` resolves against it,
    /// and a path outside it is refused, however either path is spelled. A
    /// scripted session can then never write audio anywhere else on the
    /// machine.
    #[must_use]
    pub fn with_bounce_dir(mut self, dir: PathBuf) -> Self {
        self.bounce_dir = Some(dir);
        self
    }

    /// Lets `view_audio` answer. Off unless whoever starts the session asks.
    #[must_use]
    pub fn with_image_sharing(mut self, share: bool) -> Self {
        self.share_images = share;
        self
    }

    /// `args` with `output_path` placed inside the bounce folder, or why not.
    fn confine_bounce(
        &mut self,
        dir: &Path,
        args: &Map<String, Value>,
    ) -> Result<Map<String, Value>, String> {
        let outside = || {
            format!(
                "output_path must be a .wav file name inside this session's bounce folder ({}); pass a name such as \"mix.wav\", or leave output_path out",
                dir.display()
            )
        };
        let mut args = args.clone();
        let path = match args.get("output_path") {
            None => loop {
                self.bounces += 1;
                let p = dir.join(format!("bounce-{}.wav", self.bounces));
                if !p.exists() {
                    break p;
                }
            },
            Some(v) => {
                let given = Path::new(v.as_str().ok_or_else(outside)?);
                // No "..", even one that would come back inside.
                if given
                    .components()
                    .any(|c| matches!(c, std::path::Component::ParentDir))
                {
                    return Err(outside());
                }
                // An absolute path replaces `dir` here. Compare resolved
                // folders, not spellings: the same folder can be written
                // `C:\run` or `\\?\C:\run`, or reached through a symlink.
                let joined = dir.join(given);
                let name = joined.file_name().ok_or_else(outside)?;
                let parent = joined.parent().ok_or_else(outside)?;
                let real_dir = dir
                    .canonicalize()
                    .map_err(|e| format!("bounce folder: {e}"))?;
                let real_parent = parent.canonicalize().map_err(|_| outside())?;
                let below = real_parent.strip_prefix(&real_dir).map_err(|_| outside())?;
                dir.join(below).join(name)
            }
        };
        args.insert("output_path".into(), json!(path.display().to_string()));
        Ok(args)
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

    /// Borrow the actual staged snapshots for offline evaluation without applying.
    #[must_use]
    pub fn choices(&self) -> Vec<&BatchPreview> {
        self.preview
            .as_ref()
            .map(|p| self.memory.directions(p))
            .unwrap_or_default()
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

    /// Whether this session still holds edits that have not reached disk.
    pub fn save_pending(&self) -> bool {
        self.path.is_some() && self.revision() != self.saved_revision
    }
    /// Retry unsaved edits at EOF. Preserve an independent sibling when
    /// the original has been replaced or remains obstructed.
    pub fn finish_save(&mut self) -> std::io::Result<()> {
        if !self.save_pending() {
            return Ok(());
        }
        let Err(err) = self.save() else { return Ok(()) };
        let Some(path) = &self.path else {
            return Err(err);
        };
        let recovery = path.with_extension(format!(
            "recovery-{}.json",
            crate::generate_session_token().map_err(std::io::Error::other)?
        ));
        let mut copy = daw_save::paths::prepare_for_save(&self.project, &recovery);
        copy.journal_id = None;
        match copy.save_to_file_with_overwrite(&recovery, false) {
            Ok(()) => Err(std::io::Error::other(format!(
                "{err} Unsaved edits recovered to {}",
                recovery.display()
            ))),
            Err(other) => Err(std::io::Error::other(format!(
                "{err} Could not write recovery file: {other}"
            ))),
        }
    }

    /// Write only if the previously observed file is still current.
    pub fn save(&mut self) -> std::io::Result<()> {
        match &self.path {
            Some(path) => {
                // Share the desktop SaveJob's transaction lock. Checking the
                // old bytes without holding it through replacement and the
                // new fingerprint would allow two successful, lost edits.
                let _write_guard = daw_save::save::lock_project_write(path)?;
                if Some(fingerprint(path)?) != self.persisted {
                    return Err(std::io::Error::other(
                        "Project changed on disk. Refusing to overwrite external edits.",
                    ));
                }
                // Keep project-local media portable, including references
                // inside sampler/rack state. The runtime retains its resolved
                // paths and external library files remain linked in place.
                daw_save::paths::prepare_for_save(&self.project, path)
                    .save_to_file_with_overwrite(path, self.persisted != Some(None))?;
                self.persisted = Some(fingerprint(path)?);
                self.saved_revision = self.revision();
                Ok(())
            }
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

    fn session_access(&self) -> Value {
        json!({"read_only":false,"recording":false,"image_sharing":self.share_images})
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
            Ok(mut val) => {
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
                super::add_phrase_news(&mut val, &self.edits.take_phrase_news());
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
                self.mutate_project(
                    EditSync::NONE,
                    "Co-Producer: transport",
                    Box::new(move |project, _focus| {
                        project.transport.loop_region.enabled = en;
                        Ok(Value::Null)
                    }),
                )?;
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

    fn bounce_and_analyze(&mut self, args: &Map<String, Value>) -> Result<Value, String> {
        let args = match self.bounce_dir.clone() {
            Some(dir) => self.confine_bounce(&dir, args)?,
            None => args.clone(),
        };
        bounce_and_analyze_project(&self.project, self.path.as_deref(), &args)
    }

    fn search_samples(&self, args: &Map<String, Value>) -> Result<Value, String> {
        search_sample_library(&self.sample_folders, &[], &[], args)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headless_regular_and_recovery_saves_keep_project_local_samples_portable() {
        use daw_engine::sample_refs::{SampleRef, pack_sampler_ref_state, project_sample_paths};
        let temp = tempfile::tempdir().unwrap();
        let origin = temp.path().join("Old song folder");
        let moved = temp.path().join("New song folder");
        std::fs::create_dir(&origin).unwrap();
        let sample = origin.join("Kiln wire.wav");
        let external = temp.path().join("Library source.wav");
        std::fs::write(&sample, b"project-local").unwrap();
        std::fs::write(&external, b"externally linked").unwrap();
        let path = origin.join("Firefly.overdaw.json");
        let mut song = Project::demo_4bar();
        let id = song.tracks[0].id;
        song.track_mut(id).unwrap().clap_instrument = Some(daw_core::ClapPluginConfig {
            bundle_path: daw_engine::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
            plugin_id: daw_plugins::SAMPLER_ID.to_owned(),
            state_blob: pack_sampler_ref_state(
                &[],
                &SampleRef::whole(sample.to_string_lossy()),
                None,
            )
            .into(),
            ..Default::default()
        });
        let audio_id = song
            .add_audio_clip(id, "External", external.to_string_lossy(), 0, 480)
            .unwrap();
        let mut host = HeadlessHost::new(song, Some(path.clone()), vec![]);
        host.save().unwrap();
        let published = Project::load_from_file(&path).unwrap();
        assert_eq!(project_sample_paths(&published), ["Kiln wire.wav"]);
        assert_eq!(
            project_sample_paths(host.project()),
            [sample.to_string_lossy()]
        );
        assert_eq!(
            published.audio_clip(id, audio_id).unwrap().file_path,
            external.to_string_lossy()
        );

        // An independent edit wins. The recovery sibling must still be
        // shareable, rather than reintroducing the old machine's paths.
        call_tool(&mut host, "create_track", &json!({"name":"Recover me"})).unwrap();
        let mut winner = published;
        winner.name = "Other editor".into();
        winner.save_to_file_with_overwrite(&path, true).unwrap();
        assert!(
            host.finish_save()
                .unwrap_err()
                .to_string()
                .contains("recovered to")
        );
        std::fs::rename(&origin, &moved).unwrap();
        let recovery = std::fs::read_dir(&moved)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .find(|p| {
                p.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .contains(".recovery-")
            })
            .unwrap();
        let mut recovered = Project::load_from_file(&recovery).unwrap();
        assert_eq!(project_sample_paths(&recovered), ["Kiln wire.wav"]);
        daw_save::resolve_paths(&mut recovered, &recovery);
        assert_eq!(
            project_sample_paths(&recovered),
            [moved.join("Kiln wire.wav").to_string_lossy()]
        );
        assert!(recovered.tracks.iter().any(|t| t.name == "Recover me"));
        assert_eq!(
            Project::load_from_file(&moved.join("Firefly.overdaw.json"))
                .unwrap()
                .name,
            "Other editor"
        );
    }

    #[test]
    fn desktop_and_headless_saves_serialize_before_check_and_preserve_losing_edit() {
        use std::sync::mpsc;
        use std::time::Duration;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Song.overdaw.json");
        let base = HeadlessHost::empty_project();
        base.save_to_file(&path).unwrap();
        let stamp = daw_save::FileStamp::read(&path).unwrap();
        let mut host = HeadlessHost::new(base.clone(), Some(path.clone()), vec![]);
        call_tool(&mut host, "create_track", &json!({"name":"Agent edit"})).unwrap();
        assert!(host.save_pending());
        let mut desktop = base;
        desktop.name = "Desktop edit".into();
        let (entered, entering) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let desktop_job = daw_save::SaveJob::start_with_preparation(
            desktop,
            path.clone(),
            daw_save::Existing::ReplaceKnown(stamp),
            true,
            move || {
                entered.send(()).unwrap();
                released.recv().unwrap();
                Ok(|| {})
            },
        );
        entering.recv_timeout(Duration::from_secs(10)).unwrap();
        let (started, starting) = mpsc::channel();
        let (done, finished) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            started.send(()).unwrap();
            let saved = host.save();
            done.send((host, saved)).unwrap();
        });
        starting.recv_timeout(Duration::from_secs(10)).unwrap();
        // Always release/join even when the old implementation publishes
        // prematurely; the assertion must not hang the test's worker.
        let early = finished.recv_timeout(Duration::from_millis(200));
        release.send(()).unwrap();
        let desktop_outcome = desktop_job.finish();
        let was_early = early.is_ok();
        let (mut host, saved) =
            early.unwrap_or_else(|_| finished.recv_timeout(Duration::from_secs(10)).unwrap());
        worker.join().unwrap();
        assert!(
            !was_early,
            "headless save completed while desktop transaction was in progress"
        );
        assert!(desktop_outcome.result.is_ok());
        assert!(
            saved.is_err(),
            "stale session must refuse the desktop's version"
        );
        assert!(host.save_pending());
        assert_eq!(Project::load_from_file(&path).unwrap().name, "Desktop edit");
        let recovery = host.finish_save().unwrap_err();
        assert!(recovery.to_string().contains("recovered to"));
        let recovered = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .map(|x| x.path())
            .find(|x| {
                x.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .contains(".recovery-")
            })
            .unwrap();
        let recovered = Project::load_from_file(&recovered).unwrap();
        assert!(recovered.tracks.iter().any(|t| t.name == "Agent edit"));
        assert_eq!(Project::load_from_file(&path).unwrap().name, "Desktop edit");
    }

    fn host_in(dir: &Path) -> HeadlessHost {
        let mut h = HeadlessHost::new(HeadlessHost::empty_project(), None, Vec::new())
            .with_bounce_dir(dir.to_path_buf());
        let beat = json!({"actions":[
            {"tool":"set_tempo_meter_loop","args":{"bpm":120.0,"loop_bars":1,"loop_enabled":true}},
            {"tool":"create_track","args":{"name":"Kit","plugin":"drums"}},
            {"tool":"upsert_drum_pattern","args":{"track":"Kit","lanes":{"kick":"x...x...x...x..."}}}
        ]});
        call_tool(&mut h, "batch", &beat).unwrap();
        h
    }

    fn bounce(h: &mut HeadlessHost, args: Value) -> Result<Value, String> {
        let mut args = args;
        args["range"] = json!("loop");
        args["tail_secs"] = json!(0);
        args["analyze_tracks"] = json!(false);
        call_tool(h, "bounce_and_analyze", &args)
    }

    #[test]
    fn bounces_stay_in_the_bounce_folder() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("run");
        std::fs::create_dir(&dir).unwrap();
        let mut h = host_in(&dir);

        // No path, then a plain name: both land in the folder.
        let r = bounce(&mut h, json!({})).unwrap();
        assert_eq!(
            Path::new(r["wav_path"].as_str().unwrap()),
            dir.join("bounce-1.wav")
        );
        let r = bounce(&mut h, json!({"output_path":"mix.wav"})).unwrap();
        assert_eq!(
            Path::new(r["wav_path"].as_str().unwrap()),
            dir.join("mix.wav")
        );
        let inside = dir.join("v2.wav");
        bounce(&mut h, json!({"output_path":inside})).unwrap();
        assert!(inside.exists());

        // Elsewhere, upward, into a missing folder or through a symlink
        // that leaves the folder: refused, and nothing is written.
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.path(), dir.join("out")).unwrap();
        let refused = [
            root.path().join("escape.wav").display().to_string(),
            "../escape.wav".to_owned(),
            "missing/escape.wav".to_owned(),
            // Through the symlink on Unix; a missing folder elsewhere.
            "out/escape.wav".to_owned(),
        ];
        for path in refused {
            let err = bounce(&mut h, json!({"output_path":path})).unwrap_err();
            assert!(err.contains("bounce folder"), "{path}: {err}");
        }
        assert!(!root.path().join("escape.wav").exists());
        let mut names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.retain(|n| n != "out");
        names.sort();
        assert_eq!(names, ["bounce-1.wav", "mix.wav", "v2.wav"]);
    }

    /// The folder and the caller's path can spell the same place
    /// differently: `serve` resolves its project path, which on Windows
    /// gives `\\?\C:\run` where a client says `C:\run`.
    #[test]
    fn absolute_bounce_paths_match_the_folder_however_it_is_spelled() {
        let root = tempfile::tempdir().unwrap();
        let real = root.path().join("run");
        std::fs::create_dir_all(real.join("takes")).unwrap();
        #[cfg(unix)]
        let plain = {
            let link = root.path().join("link");
            std::os::unix::fs::symlink(&real, &link).unwrap();
            link
        };
        #[cfg(not(unix))]
        let plain = real.clone();
        let resolved = real.canonicalize().unwrap();
        assert_ne!(plain, resolved);

        for (n, (dir, caller)) in [(&resolved, &plain), (&plain, &resolved)]
            .into_iter()
            .enumerate()
        {
            let mut h = host_in(dir);
            for name in [format!("mix-{n}.wav"), format!("takes/mix-{n}.wav")] {
                let r = bounce(&mut h, json!({"output_path": caller.join(&name)})).unwrap();
                // Reported under the session's own folder, like other bounces.
                assert_eq!(Path::new(r["wav_path"].as_str().unwrap()), dir.join(&name));
                assert!(real.join(&name).exists());
            }

            // The other spelling is no way out of the folder.
            for outside in [
                caller.parent().unwrap().join("escape.wav"),
                caller.join("..").join("escape.wav"),
                caller.join("missing").join("escape.wav"),
                caller.with_file_name("run-2").join("escape.wav"),
                caller.clone(),
            ] {
                let err = bounce(&mut h, json!({"output_path": outside})).unwrap_err();
                assert!(
                    err.contains("bounce folder"),
                    "{}: {err}",
                    outside.display()
                );
            }
        }
        assert!(!root.path().join("escape.wav").exists());
    }
}
