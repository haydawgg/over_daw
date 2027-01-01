use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};

use daw_core::{Command, DecodedAudio, PreparedAudioClips, Project};
use daw_engine::{TempoClipRender, decode_audio_file};

use daw_transcribe::sample_facts::SampleFacts;

use crate::sample_browser::facts;
use crate::{ClapPluginRole, DawApp, SelectedClip};

pub(crate) enum MediaUse {
    Session,
    Import {
        track_id: u64,
        /// Where the clip starts. Files imported together share it: each
        /// moves it to its own end for the next.
        next_tick: Arc<AtomicU64>,
        destination: std::sync::Weak<()>,
        /// Tempo of a browser loop that should follow the song's.
        fit: Option<SampleFacts>,
    },
    /// Drop-to-new-track: appends the track and clip atomically (one undo
    /// step) only after the decode succeeds.
    ImportNewTrack {
        tick: u64,
        fit: Option<SampleFacts>,
    },
    Relink {
        previous: PathBuf,
    },
    RelinkSoundFont {
        previous: PathBuf,
    },
    Tempo(TempoClipRender),
    /// Audition decode for the sample browser preview path. `fit` is the
    /// song's tempo, and the sample's where already known.
    Preview {
        fit: Option<(f64, Option<SampleFacts>)>,
        /// Set once decoded: a loop that belongs on a bar of the song.
        on_bar: bool,
    },
    Reference(u64),
    /// Queued selections belong to one destination and one choice within it.
    DeviceSample {
        target: SampleTarget,
        generation: u64,
    },
}

struct Request {
    session: u64,
    path: PathBuf,
    usage: MediaUse,
}

enum Reply {
    Audio {
        request: Request,
        decoded: Result<Arc<DecodedAudio>, String>,
    },
    SoundFont {
        session: u64,
        previous: PathBuf,
        path: PathBuf,
        validated: Result<(), &'static str>,
    },
}

pub(crate) struct MediaLoader {
    // Undo can rewind Project::next_id. Only the UI owns these tokens:
    // a queued decode must not keep a removed destination alive.
    import_targets: HashMap<u64, Arc<()>>,
    session: Arc<AtomicU64>,
    requests: Sender<Request>,
    replies: Receiver<Reply>,
    pending: HashSet<PathBuf>,
    pending_tempo: HashSet<(u64, u64)>,
    jobs: usize,
    sample_generation: u64,
    pending_samples: HashMap<SampleTarget, PendingSample>,
}

struct PendingSample {
    uid: u64,
    generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum SampleTarget {
    Sampler(u64, ClapPluginRole),
    DrumPad(u64, usize),
}

impl SampleTarget {
    fn uid(self, project: &Project) -> Option<u64> {
        let (track_id, role, plugin_id) = match self {
            Self::Sampler(track_id, role) => (track_id, role, daw_plugins::SAMPLER_ID),
            Self::DrumPad(track_id, _) => (
                track_id,
                ClapPluginRole::Instrument,
                daw_plugins::DRUM_RACK_ID,
            ),
        };
        let config = match role {
            ClapPluginRole::Instrument => project.track(track_id)?.clap_instrument.as_ref()?,
            ClapPluginRole::Effect(index) if track_id == daw_core::MASTER_BUS_ID => {
                project.master_effects.get(usize::from(index))?
            }
            ClapPluginRole::Effect(index) => project
                .track(track_id)?
                .clap_effects
                .get(usize::from(index))?,
        };
        (config.plugin_id == plugin_id).then_some(config.uid)
    }
}

impl MediaLoader {
    pub(crate) fn new() -> Self {
        let (requests, input) = mpsc::channel::<Request>();
        let (output, replies) = mpsc::channel();
        let session = Arc::new(AtomicU64::new(0));
        let active_session = Arc::clone(&session);
        std::thread::spawn(move || {
            while let Ok(mut request) = input.recv() {
                if request.session != active_session.load(Ordering::Relaxed) {
                    continue;
                }
                let reply = match request.usage {
                    MediaUse::RelinkSoundFont { previous } => {
                        let validated = daw_plugins::gm_player::validate_soundfont(&request.path);
                        Reply::SoundFont {
                            session: request.session,
                            previous,
                            path: request.path,
                            validated,
                        }
                    }
                    _ => {
                        let mut decoded = match &request.usage {
                            MediaUse::Tempo(render) => {
                                render.render().map_err(|err| err.to_string())
                            }
                            _ => decode_audio_file(&request.path).map_err(|err| err.to_string()),
                        };
                        if let (
                            Ok(audio),
                            MediaUse::Preview {
                                fit: Some((bpm, known)),
                                on_bar,
                            },
                        ) = (&mut decoded, &mut request.usage)
                        {
                            (*audio, *on_bar) =
                                facts::fit_audio(&request.path, Arc::clone(audio), *known, *bpm);
                        }
                        Reply::Audio { request, decoded }
                    }
                };
                if output.send(reply).is_err() {
                    break;
                }
            }
        });
        Self {
            import_targets: HashMap::new(),
            session,
            requests,
            replies,
            pending: HashSet::new(),
            pending_tempo: HashSet::new(),
            jobs: 0,
            sample_generation: 0,
            pending_samples: HashMap::new(),
        }
    }

    pub(crate) fn retain_import_targets(&mut self, project: &Project) {
        self.import_targets
            .retain(|&id, token| Arc::weak_count(token) > 0 && project.track(id).is_some());
    }

    pub(crate) fn reset(&mut self) {
        self.import_targets.clear();
        self.session.fetch_add(1, Ordering::Relaxed);
        self.pending.clear();
        self.pending_tempo.clear();
        self.jobs = 0;
        self.pending_samples.clear();
    }

    pub(crate) fn is_loading(&self) -> bool {
        self.jobs > 0
    }

    /// Shows the loading state for a screenshot: a real decode of a short
    /// file is over before the picture is taken.
    pub(crate) fn hold_loading(&mut self) {
        self.jobs += 1;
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

    pub(crate) fn cancel_sample_load(&mut self, target: SampleTarget) {
        self.pending_samples.remove(&target);
    }

    pub(crate) fn request_sample(
        &mut self,
        project: &Project,
        target: SampleTarget,
        path: PathBuf,
    ) -> bool {
        let Some(uid) = target.uid(project) else {
            return false;
        };
        self.sample_generation = self.sample_generation.wrapping_add(1);
        let generation = self.sample_generation;
        if !self.request(path, MediaUse::DeviceSample { target, generation }) {
            return false;
        }
        self.pending_samples
            .insert(target, PendingSample { uid, generation });
        true
    }

    pub(crate) fn retain_sample_targets(&mut self, project: &Project) {
        self.pending_samples
            .retain(|&target, request| target.uid(project) == Some(request.uid));
    }
}

impl DawApp {
    pub(crate) fn sync_audio_clips_to_engine(&mut self) {
        if self.playback_blocked_over_budget() {
            return;
        }
        self.audio_cache.retain_project_media_in(
            &self.project,
            self.doc.path.as_deref().and_then(Path::parent),
        );
        for reference in self.project.tracks.iter().flat_map(|t| t.all_media_paths()) {
            let path = Path::new(reference);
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
        self.import_audio_files(vec![path], ui_time);
    }

    /// Imports at the playhead, on the selected track.
    pub(crate) fn import_audio_files(&mut self, paths: Vec<PathBuf>, ui_time: f64) {
        let Some(track_id) = self.active_track_id() else {
            self.set_status("Select a track to import audio", true, ui_time);
            return;
        };
        let tick = self
            .project
            .signature_map()
            .floor(self.transport.playhead_tick, self.timeline.snap);
        self.import_audio_files_at(paths, track_id, tick);
    }

    /// Imports onto one track, one file after the other from `tick`.
    pub(crate) fn import_audio_files_at(&mut self, paths: Vec<PathBuf>, track_id: u64, tick: u64) {
        self.import_fitted(paths, None, track_id, tick);
    }

    /// Imports a sample at the playhead, fitted to the song when `fit` says how.
    pub(crate) fn import_sample(&mut self, path: PathBuf, fit: Option<SampleFacts>, ui_time: f64) {
        let Some(track_id) = self.active_track_id() else {
            self.set_status("Select a track to import audio", true, ui_time);
            return;
        };
        let tick = self
            .project
            .signature_map()
            .floor(self.transport.playhead_tick, self.timeline.snap);
        self.import_fitted(vec![path], fit, track_id, tick);
    }

    pub(crate) fn import_fitted(
        &mut self,
        paths: Vec<PathBuf>,
        fit: Option<SampleFacts>,
        track_id: u64,
        tick: u64,
    ) {
        let Some(track) = self.project.track(track_id) else {
            self.set_status(
                "Import cancelled: track no longer exists",
                true,
                self.last_ui_time,
            );
            return;
        };
        if track.is_frozen() {
            self.set_status(
                "Unfreeze the track before importing audio",
                true,
                self.last_ui_time,
            );
            return;
        }
        let destination = Arc::downgrade(
            self.media_loader
                .import_targets
                .entry(track_id)
                .or_default(),
        );
        // Lengths are known once decoded, which happens in this order.
        let next_tick = Arc::new(AtomicU64::new(tick));
        for path in paths {
            self.media_loader.request(
                path,
                MediaUse::Import {
                    track_id,
                    next_tick: Arc::clone(&next_tick),
                    destination: destination.clone(),
                    fit,
                },
            );
        }
    }

    pub(crate) fn import_audio_new_track(&mut self, path: PathBuf, tick: u64) {
        self.media_loader
            .request(path, MediaUse::ImportNewTrack { tick, fit: None });
    }

    pub(crate) fn import_sample_new_track(
        &mut self,
        path: PathBuf,
        fit: Option<SampleFacts>,
        tick: u64,
    ) {
        self.media_loader
            .request(path, MediaUse::ImportNewTrack { tick, fit });
    }

    pub(crate) fn is_soundfont_reference(&self, path: &Path) -> bool {
        self.project
            .tracks
            .iter()
            .flat_map(|track| track.clap_instrument.iter().chain(&track.clap_effects))
            .chain(&self.project.master_effects)
            .any(|cfg| uses_soundfont(cfg, path))
    }

    pub(crate) fn relink_audio(&mut self, previous: PathBuf, path: PathBuf) {
        let usage = if self.is_soundfont_reference(&previous) {
            MediaUse::RelinkSoundFont { previous }
        } else {
            MediaUse::Relink { previous }
        };
        self.media_loader.request(path, usage);
    }

    fn finish_soundfont_relink(
        &mut self,
        previous: &Path,
        path: &Path,
        validated: Result<(), &'static str>,
        ui_time: f64,
    ) {
        if !self.is_soundfont_reference(previous) {
            // The slots using the missing bank may have changed while validation ran.
            return;
        }
        if let Err(error) = validated {
            self.set_status(format!("SoundFont not relinked: {error}"), true, ui_time);
            return;
        }
        if previous == path {
            // GM opens its bank on activation. Reloading an identical ODSF blob
            // is intentionally a no-op, even though the file now exists.
            let failures = self.snapshot_clap_states_into_project();
            if self.poll_snapshot_failed(&failures) {
                return;
            }
            self.update_dirty_state();
            if let Some(ch) = &mut self.audio.engine {
                for (&slot, rec) in &self.clap.mounted {
                    if uses_soundfont(&rec.config, previous)
                        && self.clap.instances.contains_key(&rec.instance_id)
                        && let std::collections::hash_map::Entry::Vacant(entry) =
                            self.clap.restarting.entry(rec.instance_id)
                    {
                        // The callback returns the old node for safe main-thread
                        // reactivation; the usual restart path preserves isolation.
                        entry.insert(slot);
                        ch.clap_cmd_tx
                            .send(daw_engine::clap_host::ClapTrackCommand::SetNode {
                                track_id: slot.0,
                                role: slot.1,
                                node: None,
                            });
                    }
                }
            }
        } else {
            // Do not merge the finished async repair into a fader gesture.
            if self.edits.dragging() {
                self.edits.end_drag(&self.project);
            }
            self.edit(crate::edit::Sync::CLAP, |app| {
                daw_engine::sample_refs::relink_project_soundfont(&mut app.project, previous, path);
            });
            if self.edits.last_edit_rejected() {
                return;
            }
        }
        self.files.media_scan = None;
        self.clear_missing_export_error();
        self.set_status(
            format!("Relinked SoundFont: {}", path.display()),
            false,
            ui_time,
        );
    }

    pub(crate) fn poll_media(&mut self, ui_time: f64) {
        let mut changed = false;
        while let Ok(reply) = self.media_loader.replies.try_recv() {
            let (request, decoded) = match reply {
                Reply::Audio { request, decoded } => (request, decoded),
                Reply::SoundFont {
                    session,
                    previous,
                    path,
                    validated,
                } => {
                    if session == self.media_loader.session.load(Ordering::Relaxed) {
                        self.media_loader.jobs -= 1;
                        self.finish_soundfont_relink(&previous, &path, validated, ui_time);
                    }
                    continue;
                }
            };
            let Request {
                session,
                path,
                usage,
            } = request;
            if session != self.media_loader.session.load(Ordering::Relaxed) {
                continue;
            }
            self.media_loader.jobs -= 1;
            if let MediaUse::Reference(generation) = usage {
                self.finish_reference(path, generation, decoded, ui_time);
                continue;
            }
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
            // A newer selection may already be playing (including a cache
            // hit). Drop stale failures as well as successes, and never
            // consume a newer request when an older reply arrives first.
            if let MediaUse::DeviceSample { target, generation } = usage {
                let Some(pending) = self.media_loader.pending_samples.get(&target) else {
                    continue;
                };
                if generation != pending.generation {
                    continue;
                }
                let uid = pending.uid;
                self.media_loader.pending_samples.remove(&target);
                if target.uid(&self.project) != Some(uid) {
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
                    if matches!(usage, MediaUse::Preview { .. })
                        && self.samples.preview_pending.as_deref() == Some(path.as_path())
                    {
                        self.samples.preview_pending = None;
                    }
                    continue;
                }
            };

            match usage {
                MediaUse::Reference(_) | MediaUse::RelinkSoundFont { .. } => unreachable!(),
                MediaUse::Session => {}
                MediaUse::DeviceSample { target, .. } => {
                    self.audio_cache.insert(path.clone(), Arc::clone(&buffer));
                    match target {
                        SampleTarget::Sampler(track_id, role) => {
                            self.apply_sampler_sample(track_id, role, &path, &buffer, ui_time);
                        }
                        SampleTarget::DrumPad(track_id, pad) => {
                            self.apply_drum_pad_sample(track_id, pad, &path, &buffer, ui_time);
                        }
                    }
                    continue;
                }
                MediaUse::Preview { on_bar, .. } => {
                    if self.samples.preview_pending.as_deref() == Some(path.as_path()) {
                        self.samples.preview_pending = None;
                        self.send_command(if on_bar {
                            Command::PreviewOnBar(Arc::clone(&buffer))
                        } else {
                            Command::PreviewAudio(Some(Arc::clone(&buffer)))
                        });
                        self.samples.previewing = Some(path.clone());
                    }
                    // Audition buffers never enter the session cache.
                    continue;
                }
                MediaUse::ImportNewTrack { tick, fit } => {
                    if self.project.tracks.len() >= daw_core::MAX_TRACKS {
                        continue;
                    }
                    if self.edits.dragging() {
                        self.edits.end_drag(&self.project);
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
                        if let Some(fit) = &fit {
                            facts::fit_clip(clip, fit, &tempo);
                        }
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
                MediaUse::Import {
                    track_id,
                    next_tick,
                    destination,
                    fit,
                } => {
                    let tick = next_tick.load(Ordering::Relaxed);
                    if destination.upgrade().is_none()
                        || !self
                            .project
                            .track(track_id)
                            .is_some_and(daw_core::Track::accepts_clips)
                    {
                        self.set_status(
                            format!("Import cancelled: the original track for {} is no longer available", path.display()),
                            true,
                            ui_time,
                        );
                        continue;
                    }
                    if self.edits.dragging() {
                        self.edits.end_drag(&self.project);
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
                        if let Some(fit) = &fit {
                            facts::fit_clip(clip, fit, &tempo);
                        }
                    }
                    if !self.commit_edit(&before, crate::edit::Sync::NONE) {
                        continue;
                    }
                    next_tick.store(tick.saturating_add(length_ticks), Ordering::Relaxed);
                    self.selected_track_id = Some(track_id);
                    self.selected_clip = Some(SelectedClip::Audio(id));
                    self.bottom_tab = crate::BottomTab::PianoRoll;
                    self.set_status(format!("Imported {name}"), false, ui_time);
                }
                MediaUse::Relink { previous } => {
                    if !references(&self.project, &previous) {
                        continue;
                    }
                    let short = daw_engine::sample_refs::short_refs(
                        &self.project,
                        &previous,
                        buffer.frame_count(),
                    );
                    let note = short_sample_note(short, path != previous);
                    if path != previous {
                        if self.edits.dragging() {
                            self.edits.end_drag(&self.project);
                        }
                        let failures = self.snapshot_clap_states_into_project();
                        if self.poll_snapshot_failed(&failures) {
                            continue;
                        }
                        let before = self.project.clone();
                        let relinked_samples = relink_pcm_paths(
                            &mut self.project,
                            &previous,
                            &path,
                            buffer.duration_secs(),
                            buffer.frame_count(),
                        );
                        if self.project == before {
                            self.set_status(
                                format!("Not relinked to {}{note}", path.display()),
                                true,
                                ui_time,
                            );
                            continue;
                        }
                        // Cache the replacement before the CLAP resync so
                        // expansion reuses this decode instead of
                        // synchronously re-decoding the file on the UI
                        // thread (matching DeviceSample).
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
                    if path == previous {
                        // A file restored in place has an identical compact
                        // state blob, so ordinary state sync would skip it.
                        self.audio_cache.insert(path.clone(), Arc::clone(&buffer));
                        let mut failed = false;
                        for rec in self.clap.mounted.values() {
                            let cfg = &rec.config;
                            if !daw_engine::sample_refs::sample_ref_paths(
                                &cfg.plugin_id,
                                &cfg.state_blob,
                            )
                            .iter()
                            .any(|reference| Path::new(reference) == path)
                            {
                                continue;
                            }
                            let expanded = daw_engine::sample_refs::expand_for_plugin_reporting(
                                &cfg.plugin_id,
                                &cfg.state_blob,
                                &mut self.audio_cache,
                            );
                            if !expanded.is_ok_and(|(state, _)| {
                                self.clap
                                    .instances
                                    .get_mut(&rec.instance_id)
                                    .is_some_and(|instance| instance.load_state(&state).is_ok())
                            }) {
                                failed = true;
                            }
                        }
                        if failed {
                            self.audio_cache
                                .record_failure(path.clone(), "Instrument reload failed".into());
                            self.set_status(
                                if short.silent > 0 {
                                    format!("Found {}{note}", path.display())
                                } else {
                                    "The file was found but an instrument could not reload it. Retry Locate File.".into()
                                },
                                true,
                                ui_time,
                            );
                            continue;
                        }
                    }
                    self.files.media_scan = None;
                    self.clear_missing_export_error();
                    self.set_status(
                        format!("Loaded {}{note}", path.display()),
                        short.silent > 0,
                        ui_time,
                    );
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

/// Shared path rewrite: single-file and folder repair preserve clip placement,
/// active take and device settings, only updating obsolete media windows.
pub(crate) fn relink_pcm_paths(
    project: &mut Project,
    previous: &Path,
    path: &Path,
    new_duration: f64,
    frames: usize,
) -> usize {
    let new_path = path.to_string_lossy().into_owned();

    let relink = |clip: &mut daw_core::AudioClip| {
        if Path::new(&clip.file_path) == previous {
            clip.file_path = new_path.clone();
            // Refresh a stale/absent duration against
            // the newly linked file's actual length.
            let refresh = match clip.source_window_secs {
                None => true,
                Some(duration) => clip.offset_secs + duration > new_duration,
            };
            if refresh {
                clip.source_window_secs = Some((new_duration - clip.offset_secs).max(0.0));
            }
        }
        for take in &mut clip.takes {
            if Path::new(&take.file_path) == previous {
                take.file_path = new_path.clone();
            }
        }
    };
    for track in project.tracks.iter_mut().filter(|track| {
        track
            .all_media_paths()
            .any(|media| Path::new(media) == previous)
    }) {
        let track = &mut **track;
        track
            .audio_clips
            .iter_mut()
            .chain(&mut track.frozen)
            .for_each(relink);
        track.version_clips_mut().for_each(relink);
    }
    // Sampler / drum rack references point at the same missing file: relink
    // them too.
    daw_engine::sample_refs::relink_project_pcm(project, previous, path, frames)
}

/// What to add to a status line when a file is too short for the parts that
/// samplers and drum pads play. `relinked`: the ones it can't serve were left
/// on their missing file. Empty when it fits all of them.
pub(crate) fn short_sample_note(
    short: daw_engine::sample_refs::ShortRefs,
    relinked: bool,
) -> String {
    let parts = |n: usize| match n {
        1 => "1 sampler or drum pad".to_owned(),
        n => format!("{n} samplers or drum pads"),
    };
    let mut note = String::new();
    if short.silent > 0 {
        note += &format!(
            ". Too short for {}: {}",
            parts(short.silent),
            if relinked {
                "still linked to the missing file"
            } else {
                "silent until you locate a longer file"
            }
        );
    }
    if short.cut > 0 {
        note += &format!(". Shorter than before: cuts off {}", parts(short.cut));
    }
    note
}

fn uses_soundfont(cfg: &daw_core::ClapPluginConfig, path: &Path) -> bool {
    cfg.plugin_id == daw_plugins::GM_PLAYER_ID
        && daw_plugins::gm_soundfont_path(&cfg.state_blob)
            .as_deref()
            .is_some_and(|stored| Path::new(stored) == path)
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
    use daw_engine::clap_host::ClapPluginRole::Instrument;

    // Keep the real selection and poll paths, but deliver decoder replies
    // in a controlled order without sleeps or worker scheduling assumptions.
    fn sampler_fixture() -> (DawApp, Receiver<Request>, Sender<Reply>) {
        let mut app = DawApp::new();
        let (tx, requests) = mpsc::channel();
        let (replies, rx) = mpsc::channel();
        app.media_loader.requests = tx;
        app.media_loader.replies = rx;
        app.project.add_track("Second sampler").unwrap();
        for t in app.project.tracks.iter_mut().take(2) {
            t.clap_instrument = Some(daw_core::ClapPluginConfig {
                plugin_id: daw_plugins::SAMPLER_ID.into(),
                bundle_path: daw_core::BUILTIN_CLAP_BUNDLE.into(),
                ..Default::default()
            });
        }
        app.project.normalize_plugin_refs();
        (app, requests, replies)
    }

    fn sampler_audio() -> Arc<DecodedAudio> {
        Arc::new(DecodedAudio::from_channels(
            8_000,
            vec![0.1; 16],
            vec![0.1; 16],
            vec![],
        ))
    }

    fn sample_path(app: &DawApp, track: u64) -> Option<String> {
        let config = app.project.track(track)?.clap_instrument.as_ref()?;
        daw_engine::sample_refs::sampler_sample_ref(&config.state_blob).map(|sample| sample.path)
    }

    #[test]
    fn sampler_cached_choice_supersedes_pending_decode_and_its_error() {
        let (mut app, requests, replies) = sampler_fixture();
        let track = app.project.tracks[0].id;
        app.audio_cache.insert("new.wav", sampler_audio());
        for path in ["old.wav", "missing.wav", "new.wav"] {
            app.load_sample_into_sampler(track, Instrument, path.into(), 0.);
        }
        assert_eq!(sample_path(&app, track).as_deref(), Some("new.wav"));
        let status = app.status_messages_for_test();
        for decoded in [Ok(sampler_audio()), Err("missing".into())] {
            replies
                .send(Reply::Audio {
                    request: requests.try_recv().unwrap(),
                    decoded,
                })
                .unwrap();
        }
        app.poll_media(0.);
        assert_eq!(sample_path(&app, track).as_deref(), Some("new.wav"));
        assert_eq!(app.status_messages_for_test(), status);
        assert_eq!(app.edits.undo_len(), 1);
        assert!(!app.media_loader.is_loading());
    }

    #[test]
    fn sampler_latest_choice_wins_per_slot_even_if_replies_are_reversed() {
        let (mut app, requests, replies) = sampler_fixture();
        let a = app.project.tracks[0].id;
        let b = app.project.tracks[1].id;
        for (track, path) in [(a, "old.wav"), (b, "other.wav"), (a, "new.wav")] {
            app.load_sample_into_sampler(track, Instrument, path.into(), 0.);
        }
        for request in requests.try_iter().collect::<Vec<_>>().into_iter().rev() {
            replies
                .send(Reply::Audio {
                    request,
                    decoded: Ok(sampler_audio()),
                })
                .unwrap();
        }
        app.poll_media(0.);
        assert_eq!(sample_path(&app, a).as_deref(), Some("new.wav"));
        assert_eq!(sample_path(&app, b).as_deref(), Some("other.wav"));
        assert_eq!(app.edits.undo_len(), 2);
        assert!(!app.media_loader.is_loading());
    }

    #[test]
    fn sampler_skips_superseded_reply_even_when_latest_decode_fails() {
        let (mut app, requests, replies) = sampler_fixture();
        let track = app.project.tracks[0].id;
        for path in ["old.wav", "missing.wav"] {
            app.load_sample_into_sampler(track, Instrument, path.into(), 0.);
        }
        for decoded in [Ok(sampler_audio()), Err("missing".into())] {
            replies
                .send(Reply::Audio {
                    request: requests.try_recv().unwrap(),
                    decoded,
                })
                .unwrap();
            app.poll_media(0.);
            assert!(sample_path(&app, track).is_none());
        }
        assert!(
            app.status_messages_for_test()
                .iter()
                .any(|msg| msg.contains("Could not load missing.wav"))
        );
        assert_eq!(app.edits.undo_len(), 0);
        assert!(!app.media_loader.is_loading());
    }

    #[test]
    fn sampler_decode_cannot_target_a_replacement_sampler() {
        let (mut app, requests, replies) = sampler_fixture();
        let track = app.project.tracks[0].id;
        app.load_sample_into_sampler(track, Instrument, "old.wav".into(), 0.);
        app.project
            .track_mut(track)
            .unwrap()
            .clap_instrument
            .as_mut()
            .unwrap()
            .uid = 0;
        app.project.normalize_plugin_refs();
        replies
            .send(Reply::Audio {
                request: requests.try_recv().unwrap(),
                decoded: Ok(sampler_audio()),
            })
            .unwrap();
        app.poll_media(0.);
        assert!(sample_path(&app, track).is_none());
        assert_eq!(app.edits.undo_len(), 0);
        assert!(!app.media_loader.is_loading());
    }

    #[test]
    fn sampler_undo_does_not_revive_a_decode_on_uid_reuse() {
        let (mut app, requests, replies) = sampler_fixture();
        let track = app.project.tracks[0].id;
        let attach = |app: &mut DawApp| {
            app.edit(crate::edit::Sync::PLUGINS, |app| {
                let slot = &mut app.project.track_mut(track).unwrap().clap_instrument;
                *slot = Some(daw_core::ClapPluginConfig {
                    plugin_id: daw_plugins::SAMPLER_ID.into(),
                    bundle_path: daw_core::BUILTIN_CLAP_BUNDLE.into(),
                    ..Default::default()
                });
            });
            app.project
                .track(track)
                .unwrap()
                .clap_instrument
                .as_ref()
                .unwrap()
                .uid
        };
        app.project.track_mut(track).unwrap().clap_instrument = None;
        let old_uid = attach(&mut app);
        app.load_sample_into_sampler(track, Instrument, "old.wav".into(), 0.);
        app.perform_undo(0.);
        assert_eq!(attach(&mut app), old_uid);
        replies
            .send(Reply::Audio {
                request: requests.try_recv().unwrap(),
                decoded: Ok(sampler_audio()),
            })
            .unwrap();
        app.poll_media(0.);
        assert!(sample_path(&app, track).is_none());
        assert!(!app.media_loader.is_loading());
    }

    #[test]
    fn release_regression_locate_queued_soundfont_never_changes_the_next_song() {
        let dir = tempfile::tempdir().unwrap();
        let previous = dir.path().join("shared missing.sf2");
        let replacement = dir.path().join("old song.sf2");
        let song = dir.path().join("other.overdaw.json");
        std::fs::write(
            &replacement,
            include_bytes!("../../daw-engine/tests/fixtures/two-banks.sf2"),
        )
        .unwrap();
        let mut app = DawApp::new();
        let track = app.project.tracks[0].id;
        app.project.track_mut(track).unwrap().clap_instrument = Some(daw_core::ClapPluginConfig {
            plugin_id: daw_plugins::GM_PLAYER_ID.into(),
            bundle_path: daw_core::BUILTIN_CLAP_BUNDLE.into(),
            state_blob: daw_plugins::pack_gm_state(
                &previous.to_string_lossy(),
                0,
                false,
                1,
                0.,
                0.,
                0.,
            )
            .into(),
            ..Default::default()
        });
        app.project.normalize_plugin_refs();
        // Both songs intentionally share the same track ID and missing path.
        app.project.save_to_file(&song).unwrap();
        app.relink_audio(previous.clone(), replacement.clone());
        let ready = app
            .media_loader
            .replies
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        app.request_project_action(crate::project_files::ProjectAction::Open(song.clone()), 1.);
        assert_eq!(app.doc.path.as_deref(), Some(song.as_path()));
        let (tx, rx) = mpsc::channel();
        tx.send(ready).ok().unwrap();
        app.media_loader.replies = rx;
        app.poll_media(2.);
        let slot = app
            .project
            .track(track)
            .unwrap()
            .clap_instrument
            .as_ref()
            .unwrap();
        assert_eq!(
            daw_plugins::gm_soundfont_path(&slot.state_blob)
                .map(PathBuf::from)
                .as_deref(),
            Some(previous.as_path())
        );
        assert_eq!(app.edits.undo_len(), 0);
        assert!(!app.media_loader.is_loading());
        assert!(app.audio_cache.get_cached(&replacement).is_none());
    }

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
                recording_gaps: Vec::new(),
                recording_errors: 0,
                name: "Take 1".to_owned(),
                file_path: "present.wav".to_owned(),
                offset_secs: 0.0,
            },
            daw_core::AudioTake {
                recording_gaps: Vec::new(),
                recording_errors: 0,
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
    fn relink_same_path_reloads_a_silent_drum_pad() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("kick.wav");
        let mut app = crate::DawApp::new();
        let track = app.project.tracks[0].id;
        let slot = (track, daw_engine::clap_host::ClapPluginRole::Instrument);
        app.project.track_mut(track).unwrap().clap_instrument = Some(daw_core::ClapPluginConfig {
            plugin_id: daw_plugins::DRUM_RACK_ID.into(),
            bundle_path: daw_core::BUILTIN_CLAP_BUNDLE.into(),
            state_blob: daw_engine::sample_refs::set_pad_sample_ref(
                &[],
                0,
                &daw_plugins::DrumPadMeta::default(),
                daw_engine::sample_refs::SampleRef::whole(path.to_string_lossy()),
            )
            .into(),
            ..Default::default()
        });
        app.project.normalize_plugin_refs();
        let mut engine = crate::edit::tests::attach_engine(&mut app);
        app.sync_clap_plugins_at_rate(48_000, None, false);
        engine.render_interleaved_f32(&mut [0.; 512], 2);
        let id = app.clap.mounted[&slot].instance_id;
        let frames = |app: &mut crate::DawApp| {
            daw_plugins::parse_pad_metas(
                &app.clap
                    .instances
                    .get_mut(&id)
                    .unwrap()
                    .save_state()
                    .unwrap(),
            )[0]
            .frame_count
        };
        assert_eq!(frames(&mut app), 0);
        daw_engine::write_recording_wav(&path, 8_000, &[0.1; 1600]).unwrap();
        app.relink_audio(path.clone(), path.clone());
        for _ in 0..300 {
            app.poll_media(0.);
            if app.audio_cache.get_cached(&path).is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(frames(&mut app), 800);
        assert!(app.audio_cache.cached_failure(&path).is_none());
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

    fn instrument(app: &mut crate::DawApp, plugin_id: &str, state: Vec<u8>) -> u64 {
        let track = app.project.add_track("Device").unwrap();
        app.project.track_mut(track).unwrap().clap_instrument = Some(daw_core::ClapPluginConfig {
            plugin_id: plugin_id.to_owned(),
            state_blob: state.into(),
            ..Default::default()
        });
        track
    }

    fn window(path: &Path, start_frame: u32, frames: u32) -> daw_engine::sample_refs::SampleRef {
        daw_engine::sample_refs::SampleRef {
            path: path.to_string_lossy().into_owned(),
            start_frame,
            frames,
        }
    }

    fn relink_and_wait(app: &mut crate::DawApp, missing: &Path, replacement: &Path) {
        app.relink_audio(missing.to_owned(), replacement.to_owned());
        drain_imports(app);
    }

    #[test]
    fn relinking_an_identical_file_keeps_every_drum_slice() {
        let dir = tempfile::tempdir().unwrap();
        let replacement = dir.path().join("loop.wav");
        let missing = dir.path().join("gone").join("loop.wav");
        daw_engine::write_recording_wav(&replacement, 8_000, &[0.1; 16_000]).unwrap();
        let mut app = crate::DawApp::new();
        let slices = [(0, 3_000), (3_000, 1_000), (4_000, 4_000)];
        let mut state = Vec::new();
        for (pad, &(start, frames)) in slices.iter().enumerate() {
            let meta = daw_plugins::DrumPadMeta {
                name: format!("Slice {}", pad + 1),
                ..Default::default()
            };
            state = daw_engine::sample_refs::set_pad_sample_ref(
                &state,
                pad,
                &meta,
                window(&missing, start, frames),
            );
        }
        let track = instrument(&mut app, daw_plugins::DRUM_RACK_ID, state);
        relink_and_wait(&mut app, &missing, &replacement);
        let cfg = app.project.track(track).unwrap().clap_instrument.clone();
        for (pad, &(start, frames)) in slices.iter().enumerate() {
            assert_eq!(
                daw_engine::sample_refs::pad_sample_ref(&cfg.as_ref().unwrap().state_blob, pad),
                Some(window(&replacement, start, frames)),
                "pad {pad}"
            );
        }
        assert_eq!(
            app.status_messages_for_test().last().unwrap().as_str(),
            format!("Loaded {}", replacement.display())
        );
    }

    #[test]
    fn a_replacement_too_short_for_the_sampler_is_refused_with_a_reason() {
        let dir = tempfile::tempdir().unwrap();
        let replacement = dir.path().join("short.wav");
        let missing = dir.path().join("loop.wav");
        daw_engine::write_recording_wav(&replacement, 8_000, &[0.1; 4_000]).unwrap();
        let mut app = crate::DawApp::new();
        let state = daw_engine::sample_refs::pack_sampler_ref_state(
            &[],
            &window(&missing, 2_000, 1_000),
            Some((36, &[(0, 1_000)])),
        );
        let track = instrument(&mut app, daw_plugins::SAMPLER_ID, state);
        let before = app.project.clone();
        let undo = app.edits.undo_len();
        relink_and_wait(&mut app, &missing, &replacement);
        assert_eq!(app.project, before);
        assert_eq!(app.edits.undo_len(), undo);
        let statuses = app.status_messages_for_test();
        let status = statuses.last().unwrap();
        assert!(status.starts_with("Not relinked to "), "{status}");
        assert!(status.contains("Too short for 1 sampler"), "{status}");

        // A clip of the same file can still use it. The sampler stays missing.
        let clip = app
            .project
            .add_audio_clip(track, "Loop", missing.to_string_lossy(), 0, 960)
            .unwrap();
        relink_and_wait(&mut app, &missing, &replacement);
        let clip = app.project.audio_clip(track, clip).unwrap();
        assert_eq!(Path::new(&clip.file_path), replacement);
        assert!(references(&app.project, &missing));
        let statuses = app.status_messages_for_test();
        let status = statuses.last().unwrap();
        assert!(status.starts_with("Loaded "), "{status}");
        assert!(
            status.contains("still linked to the missing file"),
            "{status}"
        );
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

    fn drain_imports(app: &mut DawApp) {
        for _ in 0..300 {
            app.poll_media(0.1);
            if !app.media_loader.is_loading() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("media loader did not drain");
    }

    #[test]
    fn a_fitted_loop_follows_the_song_and_undoes_in_one_step() {
        let dir = tempfile::tempdir().unwrap();
        // Two bars at 100 BPM.
        let path = dir.path().join("Keys 100bpm.wav");
        daw_engine::write_recording_wav(&path, 8_000, &vec![0.1; 2 * 38_400]).unwrap();
        let fit = SampleFacts {
            seconds: 4.8,
            bpm: Some(100.0),
            ..Default::default()
        };
        let mut app = DawApp::new();
        app.project = crate::empty_project();
        app.project.transport.bpm = 125.0;
        let track = app.project.tracks[0].id;
        let two_bars = 8 * u64::from(daw_core::PPQ);
        for (fit, length) in [(Some(fit), two_bars), (None, 10 * u64::from(daw_core::PPQ))] {
            let before = app.project.tracks.clone();
            app.import_fitted(vec![path.clone()], fit, track, two_bars);
            drain_imports(&mut app);
            let clip = &app.project.tracks[0].audio_clips[0];
            assert_eq!(
                (clip.follow_tempo, clip.length_ticks),
                (fit.is_some(), length)
            );
            app.perform_undo(0.0);
            assert_eq!(app.project.tracks, before);
        }
    }

    #[derive(Debug)]
    struct Dropped(PathBuf);

    impl eframe::egui::DroppedFile for Dropped {
        fn path(&self) -> &Path {
            &self.0
        }

        fn bytes(&self) -> Result<Vec<u8>, String> {
            std::fs::read(&self.0).map_err(|err| err.to_string())
        }
    }

    #[test]
    fn files_dropped_together_do_not_cover_each_other() {
        let dir = tempfile::tempdir().unwrap();
        // One, two and three seconds: 1920 ticks each second at 120 BPM.
        let mut paths: Vec<_> = (1..=3)
            .map(|secs| {
                let path = dir.path().join(format!("loop {secs}.wav"));
                daw_engine::write_recording_wav(&path, 8_000, &vec![0.1; 16_000 * secs]).unwrap();
                path
            })
            .collect();
        // A file that won't open takes no room.
        let broken = dir.path().join("broken.wav");
        std::fs::write(&broken, "not audio").unwrap();
        paths.insert(1, broken);
        let drop_on = |target: Option<u64>| {
            let mut app = DawApp::new();
            app.project = crate::empty_project();
            app.project.transport.bpm = 120.0;
            let track = app.project.tracks[0].id;
            app.selected_track_id = Some(track);
            if target.is_some() {
                app.timeline.file_drop_target = Some((track, 960));
            } else {
                app.timeline.file_drop_new_track_tick = Some(960);
            }
            let ctx = eframe::egui::Context::default();
            ctx.input_mut(|input| {
                input.raw.dropped_files = paths
                    .iter()
                    .map(|path| Arc::new(Dropped(path.clone())) as _)
                    .collect();
            });
            app.handle_dropped_files(&ctx, 0.0);
            drain_imports(&mut app);
            app
        };
        let spans = |track: &daw_core::Track| -> Vec<(u64, u64)> {
            track
                .audio_clips
                .iter()
                .map(|clip| (clip.start_tick, clip.end_tick()))
                .collect()
        };

        let app = drop_on(Some(0));
        assert_eq!(
            spans(&app.project.tracks[0]),
            [(960, 2_880), (2_880, 6_720), (6_720, 12_480)]
        );
        // On empty space each gets its own track, side by side.
        let app = drop_on(None);
        let new: Vec<_> = app.project.tracks[1..].iter().map(|t| spans(t)).collect();
        assert_eq!(
            new,
            [[(960, 2_880)], [(960, 4_800)], [(960, 6_720)]].map(Vec::from)
        );
    }

    #[test]
    fn pending_import_cannot_follow_a_reused_track_id_after_undo() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source.wav");
        daw_engine::write_recording_wav(&path, 8_000, &[0.1; 1600]).unwrap();
        let mut app = DawApp::new();
        let add = |app: &mut DawApp| app.project.add_track("Guitar").unwrap();
        let old = app.edit(crate::edit::Sync::TRACKS, add);
        app.import_audio_files_at(vec![path.clone()], old, 0);
        // Even a fast decode cannot apply until the next poll.
        app.perform_undo(0.);
        assert!(app.project.track(old).is_none());
        let new = app.edit(crate::edit::Sync::TRACKS, add);
        assert_eq!(old, new, "the new track must exercise ID reuse");
        let before = app.project.clone();
        // A fresh drop on the replacement is still valid, even for the same WAV.
        app.import_audio_files_at(vec![path], new, 960);
        drain_imports(&mut app);
        let clips = &app.project.track(new).unwrap().audio_clips;
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].start_tick, 960);
        assert!(
            app.status_messages_for_test()
                .iter()
                .any(|message| message.contains("Import cancelled"))
        );
        app.perform_undo(0.2);
        assert_eq!(
            app.project, before,
            "only the fresh drop should be undoable"
        );
    }

    #[test]
    fn pending_imports_survive_history_changes_only_for_surviving_tracks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source.wav");
        daw_engine::write_recording_wav(&path, 8_000, &[0.1; 1600]).unwrap();
        let mut app = DawApp::new();
        let stable = app.project.tracks[0].id;
        let initial = app.project.track(stable).unwrap().audio_clips.len();
        let removed = app.edit(crate::edit::Sync::TRACKS, |app| {
            app.project.add_track("Temporary").unwrap()
        });
        app.edit(crate::edit::Sync::NONE, |app| app.project.add_marker(960));
        app.import_audio_files_at(vec![path.clone()], stable, 0);
        app.import_audio_files_at(vec![path.clone()], removed, 240);
        app.import_audio_files_at(vec![path], stable, 480);
        app.jump_history(-2, 0.);
        assert!(app.project.track(removed).is_none());
        app.perform_redo(0.);
        assert!(app.project.track(removed).is_some());
        drain_imports(&mut app);
        assert_eq!(
            app.project.track(stable).unwrap().audio_clips.len(),
            initial + 2
        );
        assert!(app.project.track(removed).unwrap().audio_clips.is_empty());
    }
}
