//! Collect All: the app's side of `daw_save::CollectJob`.
//!
//! Copying runs on its own thread while the song stays open for editing.
//! When it ends, the song as it is by then gets the new paths.

use super::*;

/// A Collect All that is copying.
pub(super) struct Collecting {
    job: daw_save::CollectJob,
    /// The song file the copies are for.
    song: PathBuf,
    generation: u64,
    // Earlier passes are still provisional until every new source is copied.
    staged: Vec<daw_save::Collected>,
}

impl Collecting {
    pub(super) fn copying_finished(&self) -> bool {
        self.job.is_finished()
    }
}

/// Every audio file the project plays, without repeats.
fn media_sources(project: &Project) -> Vec<PathBuf> {
    let mut seen = std::collections::HashSet::new();
    project
        .tracks
        .iter()
        .flat_map(|track| track.media_clips())
        .flat_map(|clip| {
            std::iter::once(&clip.file_path).chain(clip.takes.iter().map(|take| &take.file_path))
        })
        .map(PathBuf::from)
        // Sampler / drum rack sample files are project media too.
        .chain(
            daw_engine::sample_refs::project_sample_paths(project)
                .into_iter()
                .map(PathBuf::from),
        )
        .filter(|path| seen.insert(path.clone()))
        .collect()
}

fn remap_media(project: &mut Project, mapping: &[(PathBuf, PathBuf)]) {
    let mapping: std::collections::HashMap<&Path, String> = mapping
        .iter()
        .map(|(source, copy)| (source.as_path(), copy.to_string_lossy().into_owned()))
        .collect();
    let rewrite = |reference: &mut String| {
        if let Some(copy) = mapping.get(Path::new(reference.as_str())) {
            reference.clone_from(copy);
        }
    };
    for track in &mut project.tracks {
        let track = &mut **track;
        for clip in track.audio_clips.iter_mut().chain(&mut track.frozen) {
            rewrite(&mut clip.file_path);
            for take in &mut clip.takes {
                rewrite(&mut take.file_path);
            }
        }
    }
    daw_engine::sample_refs::remap_project_sample_paths(project, |reference| {
        mapping.get(Path::new(reference)).cloned()
    });
}

impl DawApp {
    /// Copies every referenced audio file into `<project_dir>/Media/`
    /// (de-duplicated by file name), rewrites the clips to point at the
    /// copies as one undo step, and saves. For an unsaved project the save
    /// picker runs first and the collection follows the save.
    pub(crate) fn collect_all_media(&mut self, ui_time: f64) {
        if self.files.collecting.is_some() {
            self.set_status("Collect All is already copying", false, ui_time);
            return;
        }
        if !self.settle_prior_saves(ui_time) {
            return;
        }
        if self.recording.is_finalizing() {
            self.set_status(
                "Wait for recording to finish before collecting media",
                true,
                ui_time,
            );
            return;
        }
        let Some(song) = self.doc.path.clone() else {
            // Only this picker can request collection. Cancellation, a bad
            // suffix or a failed writer no longer arms a later ordinary save.
            self.files.picker = Some(FilePicker::CollectProject(self.doc.generation));
            return;
        };
        let Some(folder) = song.parent().map(Path::to_path_buf) else {
            self.set_status(
                "Project folder is unknown; save the project first",
                true,
                ui_time,
            );
            return;
        };
        let sources = media_sources(&self.project);
        if sources.is_empty() {
            self.set_status("This project references no audio files", false, ui_time);
            return;
        }
        self.files.collecting = Some(Collecting {
            job: daw_save::CollectJob::start(folder, sources, self.files.background_saves),
            song,
            generation: self.doc.generation,
            staged: Vec::new(),
        });
        if self.files.background_saves {
            self.set_status("Copying media into the song's folder…", false, ui_time);
        } else {
            self.poll_collecting(ui_time);
        }
    }

    /// Share of a running Collect All that is copied.
    pub(crate) fn collect_progress(&self) -> Option<f32> {
        self.files.collecting.as_ref().map(|c| c.job.progress())
    }

    pub(crate) fn cancel_collecting(&mut self) {
        if let Some(collecting) = &self.files.collecting {
            collecting.job.cancel();
        }
    }

    /// Points the song at a finished collection's copies and saves it.
    pub(super) fn poll_collecting(&mut self, ui_time: f64) {
        if !self
            .files
            .collecting
            .as_ref()
            .is_some_and(Collecting::copying_finished)
        {
            return;
        }
        // The song is about to change: not under a drag, and not while a
        // take is on its way in.
        if self.edits.dragging() || self.recording.is_finalizing() {
            return;
        }
        let Some(Collecting {
            job,
            song,
            generation,
            mut staged,
        }) = self.files.collecting.take()
        else {
            return;
        };
        match job.finish() {
            Ok(collected) => staged.push(collected),
            Err(err) => {
                for pass in staged {
                    pass.discard();
                }
                if err.kind() == std::io::ErrorKind::Interrupted {
                    let message = if self.doc.path.as_ref() != Some(&song)
                        || self.save_path_change_pending()
                    {
                        "Collect All cancelled by Save As. Choose Collect All again for the new file"
                    } else {
                        "Collect All cancelled"
                    };
                    self.set_status(message, false, ui_time);
                } else {
                    self.set_status(format!("Collect All failed: {err}"), true, ui_time);
                }
                return;
            }
        }
        if generation != self.doc.generation || self.doc.path.as_ref() != Some(&song) {
            for pass in staged {
                pass.discard();
            }
            self.set_status(
                "Nothing collected: the song moved to another file meanwhile. \
                 Choose Collect All again",
                true,
                ui_time,
            );
            return;
        }
        // Keep the live project untouched across passes. Cancellation or a
        // failed copy can then roll back just our files, without undoing edits.
        let asked: std::collections::HashSet<_> = staged
            .iter()
            .flat_map(|pass| {
                pass.mapping
                    .iter()
                    .map(|(source, _)| source)
                    .chain(&pass.missing)
            })
            .collect();
        let late: Vec<_> = media_sources(&self.project)
            .into_iter()
            .filter(|path| !asked.contains(path))
            .collect();
        if !late.is_empty() {
            let folder = song
                .parent()
                .expect("checked at collection start")
                .to_owned();
            self.files.collecting = Some(Collecting {
                job: daw_save::CollectJob::start(folder, late, self.files.background_saves),
                song,
                generation,
                staged,
            });
            return;
        }
        let mut mapping = Vec::new();
        let mut missing = Vec::new();
        for pass in staged {
            mapping.extend(pass.mapping);
            missing.extend(pass.missing);
        }
        if mapping.is_empty() {
            self.set_status(
                "None of the referenced media files exist on disk",
                true,
                ui_time,
            );
            return;
        }
        let before = self.project.clone();
        remap_media(&mut self.project, &mapping);
        self.commit_edit(&before, crate::edit::Sync::CLAP);
        self.sync_audio_clips_to_engine();
        // The copy is complete even if the project save is asynchronous.
        // Errors persist in the status bar across the later "Saved" notice.
        if let Some(first) = missing.first() {
            self.set_status(
                format!(
                    "Collected {} into Media/, but {} missing (first: {})",
                    crate::theme::counted(mapping.len(), "media file"),
                    if missing.len() == 1 {
                        "1 referenced file is".to_owned()
                    } else {
                        format!("{} referenced files are", missing.len())
                    },
                    first.display()
                ),
                true,
                ui_time,
            );
        }
        self.start_save(song, self.replace_known(), false, false, ui_time);
        if missing.is_empty() && !self.edits.is_dirty() {
            self.set_status(
                format!(
                    "Collected {} into Media/",
                    crate::theme::counted(mapping.len(), "media file")
                ),
                false,
                ui_time,
            );
        }
    }
}
