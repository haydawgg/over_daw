//! Derive tracks from the arranged clip, retaining ownership of temporary
//! WAVs on the worker until the UI accepts the complete result.
use super::*;
use crate::{CommandId, SelectedClip, edit::Sync, recording::reserve_render_path};
use daw_core::{AudioClip, DecodedAudio, TempoMap};
use daw_engine::sample_refs::{SampleRef, set_pad_sample_ref};
use daw_transcribe::{
    check_cancelled, ingest,
    review::{clip_audio, into_decoded_stereo},
    stems::{LocalOnnxSeparator, StemSeparator},
};
use std::sync::mpsc::{self, TryRecvError};
use tempfile::TempPath;

struct Target {
    track: u64,
    clip: AudioClip,
    tempo: TempoMap,
    generation: u64,
    origin: Option<PathBuf>,
}

pub(super) struct Job {
    target: Arc<Target>,
    cancel: Arc<AtomicBool>,
    result: Receiver<Result<Output, String>>,
}

impl Job {
    pub(super) fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel();
    }
}

struct Staged {
    path: TempPath,
    audio: Arc<DecodedAudio>,
}

struct Output {
    files: Vec<Staged>,
    kind: Tracks,
    status: String,
}

enum Tracks {
    Stems(Vec<MidiStemKind>),
    Rack(ClapPluginConfig, Vec<(u64, u64)>),
}

impl Target {
    fn stage(&self, audio: DecodedAudio, tag: &str) -> Result<Staged, String> {
        let file = reserve_render_path(self.origin.as_deref(), &self.clip.name, tag)
            .map_err(|e| format!("Could not create {tag} in the recordings folder: {e}"))?;
        daw_engine::write_audio_buffer_wav(&file, &audio)
            .map_err(|e| format!("Could not write {tag} audio: {e}"))?;
        Ok(Staged {
            path: file,
            audio: Arc::new(audio),
        })
    }

    fn render(
        &self,
        source: &Arc<DecodedAudio>,
        action: CommandId,
        cancel: &AtomicBool,
    ) -> Result<Output, String> {
        let audio =
            clip_audio(&self.clip, &self.tempo, source, cancel).map_err(|e| e.to_string())?;
        if action == CommandId::SliceToDrumRack {
            return self.rack(
                into_decoded_stereo(audio).map_err(|e| e.to_string())?,
                cancel,
            );
        }
        let mix =
            ingest::resample_with_cancel(&audio, ingest::SEPARATION_SAMPLE_RATE, 2, Some(cancel))
                .map_err(|e| e.to_string())?;
        drop(audio);
        if action == CommandId::ExtractGuitar {
            #[cfg(not(feature = "onnx"))]
            return Err("Guitar extraction is not included in this version".into());
            #[cfg(feature = "onnx")]
            {
                let guitar = daw_transcribe::stems_guitar::extract_guitar(&mix, cancel)
                    .map_err(|e| e.to_string())?;
                drop(mix);
                check_cancelled(cancel).map_err(|e| e.to_string())?;
                let file = self.stage(
                    into_decoded_stereo(guitar).map_err(|e| e.to_string())?,
                    "Guitar",
                )?;
                return Ok(Output {
                    files: vec![file],
                    kind: Tracks::Stems(vec![MidiStemKind::Guitar]),
                    status: "Extracted guitar · becruily Mel-Band RoFormer (noncommercial)".into(),
                });
            }
        }
        let separator = LocalOnnxSeparator::new();
        let mut stems = separator
            .separate(&mix, &MidiStemKind::ALL, cancel, &|_| {})
            .map_err(|e| e.to_string())?;
        for stem in &mut stems {
            separator
                .prepare_playback(&mix, stem.kind, &mut stem.audio, cancel)
                .map_err(|e| e.to_string())?;
        }
        drop(mix);
        if stems.is_empty() {
            return Err("The separator produced no stems".into());
        }
        let mut files = Vec::new();
        let mut kinds = Vec::new();
        for stem in stems {
            check_cancelled(cancel).map_err(|e| e.to_string())?;
            if stem.audio.channel_count() != 2 || stem.audio.frames() == 0 {
                return Err("The separator returned invalid audio".into());
            }
            files.push(self.stage(
                into_decoded_stereo(stem.audio).map_err(|e| e.to_string())?,
                &format!("{:?}", stem.kind),
            )?);
            kinds.push(stem.kind);
        }
        Ok(Output {
            status: format!(
                "Created {} stems · {}",
                files.len(),
                separator.effective_label()
            ),
            files,
            kind: Tracks::Stems(kinds),
        })
    }

    fn rack(&self, audio: DecodedAudio, cancel: &AtomicBool) -> Result<Output, String> {
        let hits = daw_engine::detect_transients(&audio, 0.5);
        if hits.is_empty() {
            return Err("No transients detected in this clip".into());
        }
        check_cancelled(cancel).map_err(|e| e.to_string())?;
        let file = self.stage(audio, "Slices")?;
        let audio = &file.audio;
        let mut state = daw_plugins::preset_state(daw_plugins::DRUM_RACK_ID, &[])
            .ok_or("Drum Rack unavailable")?;
        let mut notes = Vec::new();
        let base = self.tempo.tick_to_seconds(self.clip.start_tick);
        let tick = |frame: usize| {
            self.tempo
                .seconds_to_tick(base + frame as f64 / f64::from(audio.sample_rate))
                .saturating_sub(self.clip.start_tick)
                .min(self.clip.length_ticks)
        };
        let mut remaining = daw_plugins::MAX_RACK_TOTAL_FRAMES;
        let mut shortened = false;
        for (pad, &start) in hits.iter().take(daw_plugins::PAD_COUNT).enumerate() {
            let end = hits
                .get(pad + 1)
                .copied()
                .unwrap_or(audio.left_slice().len());
            let frames = (end - start)
                .min(daw_plugins::MAX_PAD_FRAMES)
                .min(remaining);
            if frames == 0 {
                break;
            }
            remaining -= frames;
            shortened |= frames < end - start;
            let meta = daw_plugins::DrumPadMeta {
                name: format!("Slice {}", pad + 1),
                sample_rate: audio.sample_rate,
                ..Default::default()
            };
            state = set_pad_sample_ref(
                &state,
                pad,
                &meta,
                SampleRef {
                    path: file.path.to_string_lossy().into_owned(),
                    start_frame: start as u32,
                    frames: frames as u32,
                },
            );
            let at = tick(start).min(self.clip.length_ticks - 1);
            notes.push((at, tick(start + frames).saturating_sub(at).max(1)));
        }
        let status = format!(
            "Mapped {} of {} transients to Drum Rack{}",
            notes.len(),
            hits.len(),
            if shortened {
                " (long slices trimmed to pad limits)"
            } else {
                ""
            }
        );
        let config = ClapPluginConfig {
            bundle_path: daw_engine::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
            plugin_id: daw_plugins::DRUM_RACK_ID.to_owned(),
            plugin_name: "OverDAW Drum Rack".into(),
            state_blob: state.into(),
            ..Default::default()
        };
        Ok(Output {
            files: vec![file],
            kind: Tracks::Rack(config, notes),
            status,
        })
    }
}

impl DawApp {
    pub(crate) fn start_clip_tracks(&mut self, id: CommandId, now: f64) {
        if self.audio_to_midi.is_running() || self.audio_to_midi.review.is_some() {
            self.audio_to_midi.open = true;
            return;
        }
        let (Some(track), Some(SelectedClip::Audio(cid))) =
            (self.selected_track_id, self.selected_clip)
        else {
            return;
        };
        let Some(clip) = self.project.audio_clip(track, cid).cloned() else {
            return;
        };
        let Some(source) = self
            .audio_cache
            .get_cached(std::path::Path::new(&clip.file_path))
            .cloned()
        else {
            self.set_status("The clip is missing or still loading", true, now);
            return;
        };
        let split = id == CommandId::SplitIntoStems;
        let required = if split { MidiStemKind::ALL.len() } else { 1 };
        if self.project.tracks.len() + required > daw_core::MAX_TRACKS {
            self.set_status(
                format!("This action needs {required} free track slots"),
                true,
                now,
            );
            return;
        }
        let target = Arc::new(Target {
            track,
            clip,
            tempo: self.project.tempo_map(),
            generation: self.doc.generation,
            origin: self.doc.path.clone(),
        });
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, result) = mpsc::channel();
        let input = target.clone();
        let flag = cancel.clone();
        if let Err(e) = std::thread::Builder::new()
            .name("overdaw-clip-tracks".into())
            .spawn(move || {
                let _ = tx.send(input.render(&source, id, &flag));
            })
        {
            self.set_status(e.to_string(), true, now);
            return;
        }
        let panel = &mut self.audio_to_midi;
        panel.clip_tracks = Some(Job {
            target,
            cancel,
            result,
        });
        panel.open = true;
        panel.error = None;
        panel.stage = if id == CommandId::ExtractGuitar {
            "Extracting guitar…"
        } else if split {
            "Splitting into stems…"
        } else {
            "Slicing to Drum Rack…"
        }
        .into();
    }

    pub(super) fn poll_clip_tracks(&mut self, now: f64) {
        let Some(job) = self.audio_to_midi.clip_tracks.as_ref() else {
            return;
        };
        if self.edits.dragging() {
            return;
        }
        let result = match job.result.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("Audio processing worker stopped".into()),
        };
        let job = self.audio_to_midi.clip_tracks.take().unwrap();
        self.audio_to_midi.open = false;
        self.audio_to_midi.stage.clear();
        if job.cancel.load(Ordering::Relaxed) || job.target.generation != self.doc.generation {
            self.set_status("Audio processing cancelled", false, now);
            return;
        }
        match result.and_then(|output| self.commit_clip_tracks(&job.target, output)) {
            Ok(message) => self.set_undoable_status(message, now),
            Err(message) => self.set_status(message, true, now),
        }
    }

    fn commit_clip_tracks(&mut self, target: &Target, output: Output) -> Result<String, String> {
        let clip = &target.clip;
        if self.project.audio_clip(target.track, clip.id) != Some(clip)
            || self
                .project
                .track(target.track)
                .is_none_or(|t| t.is_frozen())
            || self.project.tempo_map() != target.tempo
            || self.doc.path != target.origin
        {
            return Err("The source clip, tempo or project changed. Run the action again.".into());
        }
        if self.recording.session.is_some() || self.recording.is_finalizing() {
            return Err("Finish recording before creating tracks".into());
        }
        self.snapshot_clap_states_into_project();
        let mut project = self.project.clone();
        let full = "No free track slots";
        let selected = match output.kind {
            Tracks::Stems(kinds) => {
                let mut first = None;
                for (kind, file) in kinds.into_iter().zip(&output.files) {
                    let name = format!("{} · {}", clip.name, kind.track_name());
                    let tid = project.add_track(name.clone()).ok_or(full)?;
                    let cid = project
                        .add_audio_clip(
                            tid,
                            name,
                            file.path.to_string_lossy(),
                            clip.start_tick,
                            clip.length_ticks,
                        )
                        .ok_or(full)?;
                    project.audio_clip_mut(tid, cid).unwrap().gain = 1.;
                    first.get_or_insert((tid, SelectedClip::Audio(cid)));
                }
                first.ok_or("No stems")?
            }
            Tracks::Rack(config, triggers) => {
                let tid = project
                    .add_track(format!("{} · Drum Rack", clip.name))
                    .ok_or(full)?;
                project.track_mut(tid).unwrap().clap_instrument = Some(config);
                let cid = project
                    .add_clip(tid, "Slices", clip.start_tick, clip.length_ticks)
                    .ok_or(full)?;
                let notes = triggers
                    .into_iter()
                    .enumerate()
                    .map(|(pad, (start_tick, duration_ticks))| daw_core::MidiNote {
                        id: project.allocate_id(),
                        pitch: daw_plugins::RACK_BASE_KEY + pad as u8,
                        velocity: 127,
                        start_tick,
                        duration_ticks,
                        channel: None,
                    })
                    .collect();
                project.clip_mut(tid, cid).unwrap().notes = notes;
                (tid, SelectedClip::Midi(cid))
            }
        };
        // Keep the original as a muted alternative so playback doesn't double.
        project
            .audio_clip_mut(target.track, clip.id)
            .ok_or("Source clip is locked")?
            .muted = true;
        let mut kept = Vec::new();
        let cleanup = |paths: Vec<(PathBuf, Arc<DecodedAudio>)>| {
            for (path, _) in paths {
                let _ = std::fs::remove_file(path);
            }
        };
        for file in output.files {
            match file.path.keep() {
                Ok(path) => kept.push((path, file.audio)),
                Err(error) => {
                    cleanup(kept);
                    return Err(error.to_string());
                }
            }
        }
        let before = std::mem::replace(&mut self.project, project);
        if !self.commit_edit(&before, Sync::NONE) {
            cleanup(kept);
            return Err("Project limits prevented adding the generated tracks".into());
        }
        for (path, audio) in kept {
            self.audio_cache.insert(path, audio);
        }
        self.selected_track_id = Some(selected.0);
        self.selected_clip = Some(selected.1);
        self.timeline.selection = vec![selected];
        self.apply_sync(Sync::TRACKS);
        Ok(output.status)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (DawApp, tempfile::TempDir, u64, u64) {
        let mut app = DawApp::new();
        let dir = tempfile::tempdir().unwrap();
        app.doc.path = Some(dir.path().join("song.overdaw"));
        let tid = app.project.tracks[0].id;
        let cid = app
            .project
            .add_audio_clip(tid, "Beat", "beat.wav", 3840, 1920)
            .unwrap();
        let mut data = vec![0.; 44100];
        data[1024] = 1.;
        data[16384] = 1.;
        app.audio_cache.insert(
            "beat.wav",
            Arc::new(DecodedAudio::from_channels(
                44100,
                data.clone(),
                data,
                vec![],
            )),
        );
        app.selected_track_id = Some(tid);
        app.selected_clip = Some(SelectedClip::Audio(cid));
        (app, dir, tid, cid)
    }

    fn finish(app: &mut DawApp) {
        let job = app
            .audio_to_midi
            .clip_tracks
            .as_mut()
            .expect("clip worker queued");
        // The real separator renders and writes six WAVs. Test the resulting
        // edit, not whether all that work fits a five-second runner budget.
        let result = job
            .result
            .recv_timeout(std::time::Duration::from_secs(120))
            .expect("clip worker must deliver its result");
        let (tx, ready) = mpsc::channel();
        tx.send(result).unwrap();
        job.result = ready;
        app.poll_audio_to_midi(1.);
        assert!(!app.audio_to_midi.is_running(), "clip result consumed");
    }

    #[test]
    fn rack_references_rendered_windows_and_undo_restores_original() {
        let (mut app, _dir, tid, cid) = fixture();
        let count = app.project.tracks.len();
        let before = app.edits.undo_len();
        app.run_command(CommandId::SliceToDrumRack, &egui::Context::default(), 0.);
        finish(&mut app);
        assert_eq!(app.edits.undo_len(), before + 1);
        assert!(app.project.audio_clip(tid, cid).unwrap().muted);
        let rack = app.project.tracks.last().unwrap();
        let cfg = rack.clap_instrument.as_ref().unwrap();
        assert_eq!(cfg.plugin_id, daw_plugins::DRUM_RACK_ID);
        let pad = |p| daw_engine::sample_refs::pad_sample_ref(&cfg.state_blob, p).unwrap();
        assert_eq!(pad(0).start_frame + pad(0).frames, pad(1).start_frame);
        assert!(std::path::Path::new(&pad(1).path).exists());
        assert_eq!(rack.clips[0].start_tick, 3840);
        assert_eq!(rack.clips[0].notes.len(), 2);
        assert_eq!(rack.clips[0].notes[1].pitch, 37);
        app.perform_undo(2.);
        assert_eq!(app.project.tracks.len(), count);
        assert!(!app.project.audio_clip(tid, cid).unwrap().muted);
    }

    #[test]
    fn cancelled_or_stale_rack_removes_staged_media() {
        for cancel in [true, false] {
            let (mut app, _dir, tid, cid) = fixture();
            let before = app.edits.undo_len();
            app.run_command(CommandId::SliceToDrumRack, &egui::Context::default(), 0.);
            if cancel {
                app.audio_to_midi.cancel();
            } else {
                app.project.audio_clip_mut(tid, cid).unwrap().gain = 0.25;
            }
            finish(&mut app);
            assert_eq!(app.edits.undo_len(), before);
            let dir = crate::recording::recordings_dir(app.doc.path.as_deref());
            assert!(!dir.exists() || dir.read_dir().unwrap().next().is_none());
        }
    }

    #[test]
    fn staging_failure_preserves_source_and_history() {
        let (mut app, _dir, tid, cid) = fixture();
        let dir = crate::recording::recordings_dir(app.doc.path.as_deref());
        std::fs::write(&dir, b"existing file").unwrap();
        let before = app.edits.undo_len();
        app.run_command(CommandId::SliceToDrumRack, &egui::Context::default(), 0.);
        finish(&mut app);
        assert_eq!(app.edits.undo_len(), before);
        assert!(!app.project.audio_clip(tid, cid).unwrap().muted);
        assert_eq!(std::fs::read(&dir).unwrap(), b"existing file");
        assert!(
            app.status_messages_for_test()
                .iter()
                .any(|m| m.contains("recordings folder"))
        );
    }

    #[cfg(feature = "onnx")]
    #[test]
    #[ignore = "requires the separately installed noncommercial guitar model"]
    fn extract_guitar_creates_one_aligned_track_and_undo_restores_mix() {
        let (mut app, _dir, tid, cid) = fixture();
        let count = app.project.tracks.len();
        app.run_command(CommandId::ExtractGuitar, &egui::Context::default(), 0.);
        finish(&mut app);
        assert_eq!(
            app.project.tracks.len(),
            count + 1,
            "{:?}",
            app.audio_to_midi.error
        );
        let clip = &app.project.tracks[count].audio_clips[0];
        assert_eq!((clip.start_tick, clip.length_ticks), (3840, 1920));
        assert!(std::path::Path::new(&clip.file_path).exists());
        assert!(app.project.audio_clip(tid, cid).unwrap().muted);
        app.perform_undo(2.);
        assert_eq!(app.project.tracks.len(), count);
        assert!(!app.project.audio_clip(tid, cid).unwrap().muted);
    }

    #[cfg(not(feature = "onnx"))]
    #[test]
    fn split_adds_aligned_stems_as_one_edit() {
        let (mut app, _dir, tid, cid) = fixture();
        let count = app.project.tracks.len();
        let before = app.edits.undo_len();
        app.run_command(CommandId::SplitIntoStems, &egui::Context::default(), 0.);
        finish(&mut app);
        assert_eq!(app.edits.undo_len(), before + 1);
        assert_eq!(app.project.tracks.len(), count + 6);
        assert!(app.project.audio_clip(tid, cid).unwrap().muted);
        for track in app.project.tracks.iter().skip(count) {
            let clip = &track.audio_clips[0];
            assert_eq!((clip.start_tick, clip.length_ticks), (3840, 1920));
            assert!(std::path::Path::new(&clip.file_path).exists());
        }
        app.perform_undo(2.);
        assert_eq!(app.project.tracks.len(), count);
    }
}
