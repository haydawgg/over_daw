//! Preview, validate and apply a folder repair without blocking the UI.
//! No filename guesses or mutations are made until the user approves.
use super::*;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Pcm,
    SoundFont,
    Mixed,
}
type Refs = BTreeMap<PathBuf, Kind>;

fn reference_kinds(project: &Project) -> Refs {
    let mut refs = Refs::new();
    let mut add = |path: &str, kind: Kind| {
        refs.entry(PathBuf::from(path))
            .and_modify(|old| {
                if *old != kind {
                    *old = Kind::Mixed;
                }
            })
            .or_insert(kind);
    };
    for path in project.tracks.iter().flat_map(|t| t.all_media_paths()) {
        add(path, Kind::Pcm);
    }
    for cfg in project
        .tracks
        .iter()
        .flat_map(|t| t.clap_instrument.iter().chain(&t.clap_effects))
        .chain(&project.master_effects)
    {
        let kind = if cfg.plugin_id == daw_plugins::GM_PLAYER_ID {
            Kind::SoundFont
        } else {
            Kind::Pcm
        };
        for path in daw_engine::sample_refs::sample_ref_paths(&cfg.plugin_id, &cfg.state_blob) {
            add(&path, kind);
        }
    }
    refs
}

#[derive(Clone, PartialEq, Eq)]
struct Candidate {
    path: PathBuf,
    bytes: u64,
    modified: Option<SystemTime>,
}
impl Candidate {
    fn read(path: PathBuf) -> std::io::Result<Self> {
        let md = std::fs::symlink_metadata(&path)?;
        if !md.is_file() {
            return Err(std::io::Error::other("Not a regular file"));
        }
        Ok(Self {
            path,
            bytes: md.len(),
            modified: md.modified().ok(),
        })
    }
}
struct Row {
    source: PathBuf,
    candidate: Result<Candidate, String>,
    selected: bool,
}
struct Plan {
    root: PathBuf,
    refs: Refs,
    rows: Vec<Row>,
}
struct AudioInfo {
    duration: f64,
    frames: usize,
    cached: Option<Arc<daw_core::DecodedAudio>>,
}
struct Prepared {
    source: PathBuf,
    destination: Candidate,
    audio: Option<AudioInfo>,
}
struct Validated {
    refs: Refs,
    prepared: Vec<Prepared>,
}

struct Job<T> {
    rx: Receiver<Result<T, String>>,
    cancel: Arc<AtomicBool>,
}
impl<T> Drop for Job<T> {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}
impl<T: Send + 'static> Job<T> {
    fn start(f: impl FnOnce(&AtomicBool) -> Result<T, String> + Send + 'static) -> Self {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancel);
        let _ = std::thread::Builder::new()
            .name("overdaw-locate-folder".into())
            .spawn(move || {
                let _ = tx.send(f(&flag));
            });
        Self { rx, cancel }
    }
    fn poll(&self) -> Option<Result<T, String>> {
        match self.rx.try_recv() {
            Ok(value) => Some(value),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                Some(Err("Folder worker stopped. No files were relinked.".into()))
            }
        }
    }
}
pub(super) struct FolderRelink(State);
enum State {
    Scanning(Job<Plan>),
    Preview(Plan),
    Validating(Job<Validated>),
    Message(String),
}
fn cancel_check(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        Err("Folder search cancelled.".into())
    } else {
        Ok(())
    }
}

fn plan(
    root: PathBuf,
    targets: Vec<PathBuf>,
    refs: Refs,
    cancel: &AtomicBool,
) -> Result<Plan, String> {
    // Exact native filename matching. Never follow directory links or
    // select the first of several matches. Reject a partial tree scan.
    let mut hits: BTreeMap<OsString, (usize, Option<Candidate>)> = targets
        .iter()
        .filter_map(|p| p.file_name().map(|n| (n.to_owned(), (0, None))))
        .collect();
    let mut ref_counts = BTreeMap::new();
    for name in refs.keys().filter_map(|path| path.file_name()) {
        *ref_counts.entry(name.to_owned()).or_insert(0usize) += 1;
    }
    let mut dirs = vec![root.clone()];
    let mut entries = 0usize;
    while let Some(dir) = dirs.pop() {
        cancel_check(cancel)?;
        let incomplete = |e: std::io::Error| {
            format!(
                "Could not fully check {}: {e}. Nothing relinked.",
                dir.display()
            )
        };
        for entry in std::fs::read_dir(&dir).map_err(incomplete)? {
            cancel_check(cancel)?;
            entries += 1;
            if entries > 100_000 {
                return Err(
                    "Folder too large to verify completely. Choose a smaller folder.".into(),
                );
            }
            let entry = entry.map_err(incomplete)?;
            let ty = entry.file_type().map_err(incomplete)?;
            if ty.is_dir() {
                dirs.push(entry.path());
            }
            if (ty.is_file() || ty.is_symlink())
                && let Some((count, only)) = hits.get_mut(&entry.file_name())
            {
                *count += 1;
                // A same-name symlink is ambiguous too, but never selectable.
                *only = if *count == 1 && ty.is_file() {
                    Some(Candidate::read(entry.path()).map_err(incomplete)?)
                } else {
                    None
                };
            }
        }
    }
    let rows = targets
        .into_iter()
        .map(|source| {
            let candidate = (|| {
                let name = source
                    .file_name()
                    .ok_or_else(|| "No filename to match".to_owned())?;
                if ref_counts.get(name) != Some(&1) {
                    return Err("Ambiguous: another project source uses this filename".into());
                }
                if refs.get(&source) == Some(&Kind::Mixed) {
                    return Err("Used as both audio and a SoundFont; locate individually".into());
                }
                if !matches!(source.try_exists(), Ok(false)) {
                    return Err(
                        "Original is present or inaccessible; verify with Locate File".into(),
                    );
                }
                match hits.get(name) {
                    Some((1, Some(c))) if c.path.to_str().is_some() => Ok(c.clone()),
                    Some((n, _)) if *n > 1 => {
                        Err(format!("Ambiguous: {n} entries share this name"))
                    }
                    Some((1, _)) => {
                        Err("Match is a link or unrepresentable path; use Locate File".into())
                    }
                    _ => Err("No exact filename match".into()),
                }
            })();
            Row {
                source,
                selected: candidate.is_ok(),
                candidate,
            }
        })
        .collect();
    Ok(Plan { root, refs, rows })
}

fn prepare(previous: Plan, cancel: &AtomicBool) -> Result<Validated, String> {
    let selected: BTreeMap<_, _> = previous
        .rows
        .into_iter()
        .filter(|r| r.selected)
        .filter_map(|r| Some((r.source, r.candidate.ok()?)))
        .collect();
    // Re-index after explicit approval; a late duplicate or altered
    // candidate invalidates consent, rather than silently changing it.
    let again = plan(
        previous.root,
        selected.keys().cloned().collect(),
        previous.refs,
        cancel,
    )?;
    let mut prepared = Vec::new();
    let mut cache_budget = 64 * 1024 * 1024;
    for row in again.rows {
        cancel_check(cancel)?;
        let Some(c) = row
            .candidate
            .ok()
            .filter(|c| selected.get(&row.source) == Some(c))
        else {
            return Err(format!(
                "Match for {} changed. No files relinked; search again.",
                row.source.display()
            ));
        };
        let invalid = |why: String| {
            format!(
                "Could not validate {}: {why}. Nothing relinked.",
                c.path.display()
            )
        };
        let audio = match again.refs.get(&row.source) {
            Some(Kind::SoundFont) => {
                daw_plugins::gm_player::validate_soundfont(&c.path)
                    .map_err(|e| invalid(e.into()))?;
                None
            }
            Some(Kind::Pcm) => {
                let buffer =
                    daw_engine::decode_audio_file(&c.path).map_err(|e| invalid(e.to_string()))?;
                let bytes = buffer.approx_bytes();
                let frames = buffer.frame_count();
                let duration = buffer.duration_secs();
                let cached = (bytes <= cache_budget).then(|| {
                    cache_budget -= bytes;
                    buffer
                });
                Some(AudioInfo {
                    duration,
                    frames,
                    cached,
                })
            }
            _ => return Err("Media reference changed. Search again.".into()),
        };
        if !Candidate::read(c.path.clone()).is_ok_and(|actual| actual == c) {
            return Err(invalid("File changed during validation".into()));
        }
        prepared.push(Prepared {
            source: row.source,
            destination: c,
            audio,
        });
    }
    Ok(Validated {
        refs: again.refs,
        prepared,
    })
}

impl DawApp {
    pub(super) fn start_folder_relink(&mut self, root: PathBuf, mut targets: Vec<PathBuf>) {
        let refs = reference_kinds(&self.project);
        targets.sort();
        targets.dedup();
        targets.retain(|p| refs.contains_key(p));
        self.files.folder_relink = Some(FolderRelink(State::Scanning(Job::start(move |cancel| {
            plan(root, targets, refs, cancel)
        }))));
    }
    fn confirm_folder_relink(&mut self) {
        if let Some(FolderRelink(State::Preview(plan))) = self.files.folder_relink.take() {
            self.files.folder_relink =
                Some(FolderRelink(State::Validating(Job::start(move |cancel| {
                    prepare(plan, cancel)
                }))));
        }
    }
    fn commit_folder_relink(&mut self, validated: Validated) -> Result<(), String> {
        if validated.prepared.is_empty() {
            return Err("No matches selected.".into());
        }
        if self.edits.batch_open()
            || self.edits.dragging()
            || self.files.saving.is_some()
            || self.recording.session.is_some()
            || self.recording.is_finalizing()
            || self.files.pending_action.is_some()
            || self.files.collecting.is_some()
            || self.files.export.is_running()
            || self.edits.param_gesture().is_some()
        {
            return Err("An edit, recording, save or export is in progress. Nothing relinked; finish it and try again.".into());
        }
        let failures = self.snapshot_clap_states_into_project();
        if self.poll_snapshot_failed(&failures) {
            return Err("Could not preserve live plug-in settings. Nothing relinked.".into());
        }
        if reference_kinds(&self.project) != validated.refs {
            return Err(
                "Project media changed since preview. Nothing relinked; search again.".into(),
            );
        }
        // A completed worker can sit in the result queue before the UI
        // applies it. Never attach stale cached PCM or replace a source
        // that has appeared in the meantime.
        if validated.prepared.iter().any(|item| {
            !matches!(item.source.try_exists(), Ok(false))
                || !Candidate::read(item.destination.path.clone())
                    .is_ok_and(|c| c == item.destination)
        }) {
            return Err(
                "A media file changed since validation. Nothing relinked; search again.".into(),
            );
        }
        let before = self.project.clone();
        let mut count = 0;
        let mut short = daw_engine::sample_refs::ShortRefs::default();
        for item in validated.prepared {
            let prior = self.project.clone();
            if let Some(info) = item.audio {
                let item_short =
                    daw_engine::sample_refs::short_refs(&self.project, &item.source, info.frames);
                short.silent += item_short.silent;
                short.cut += item_short.cut;
                crate::media::relink_pcm_paths(
                    &mut self.project,
                    &item.source,
                    &item.destination.path,
                    info.duration,
                    info.frames,
                );
                if let Some(buffer) = info.cached {
                    self.audio_cache.insert(item.destination.path, buffer);
                }
            } else {
                daw_engine::sample_refs::relink_project_soundfont(
                    &mut self.project,
                    &item.source,
                    &item.destination.path,
                );
            }
            count += usize::from(self.project != prior);
        }
        let note = crate::media::short_sample_note(short, true);
        if count == 0 {
            return Err(format!("Nothing relinked{note}."));
        }
        if !self.commit_labeled_edit(
            &before,
            crate::edit::Sync::AUDIO | crate::edit::Sync::CLAP,
            Some("Relink missing media"),
        ) {
            return Err("Folder repair was not applied.".into());
        }
        self.files.media_scan = None;
        self.clear_missing_export_error();
        self.set_status(
            format!(
                "Relinked {}{note}. Undo restores the previous paths.",
                crate::theme::counted(count, "source")
            ),
            short.silent > 0,
            self.last_ui_time,
        );
        Ok(())
    }
    pub(super) fn poll_folder_relink(&mut self, ctx: &egui::Context) {
        let Some(FolderRelink(state)) = &self.files.folder_relink else {
            return;
        };
        let next = match state {
            State::Scanning(job) => job
                .poll()
                .map(|r| Some(r.map_or_else(State::Message, State::Preview))),
            State::Validating(job) => job.poll().map(|r| {
                r.and_then(|validated| self.commit_folder_relink(validated))
                    .err()
                    .map(State::Message)
            }),
            _ => return,
        };
        if let Some(state) = next {
            self.files.folder_relink = state.map(FolderRelink);
        } else {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
    }
    pub(super) fn draw_folder_relink(&mut self, ui: &mut egui::Ui) -> bool {
        let Some(FolderRelink(state)) = self.files.folder_relink.as_mut() else {
            return false;
        };
        let mut apply = false;
        match state {
            State::Scanning(_) => {
                ui.label("Searching this folder and its subfolders…");
            }
            State::Validating(_) => {
                ui.label("Validating selected files. Nothing changed yet.");
            }
            State::Message(message) => {
                ui.colored_label(ui.visuals().warn_fg_color, &*message);
            }
            State::Preview(plan) => {
                ui.strong("Preview folder matches");
                ui.label(format!("Search folder: {}", plan.root.display()));
                ui.label("Only checked, unique filenames will be relinked. Verify the paths. Unmatched or ambiguous sources stay untouched.");
                egui::ScrollArea::vertical()
                    .max_height(260.)
                    .show(ui, |ui| {
                        for row in &mut plan.rows {
                            match &row.candidate {
                                Ok(c) => {
                                    crate::theme::checkbox(
                                        ui,
                                        &mut row.selected,
                                        row.source.display().to_string(),
                                    );
                                    ui.label(format!("→ {}", c.path.display()));
                                }
                                Err(reason) => {
                                    ui.label(row.source.display().to_string());
                                    ui.weak(reason);
                                }
                            }
                            ui.separator();
                        }
                    });
                let n = plan.rows.iter().filter(|r| r.selected).count();
                apply = ui
                    .add_enabled(
                        n > 0,
                        crate::theme::Button::primary(format!(
                            "Relink {}",
                            crate::theme::counted(n, "source")
                        )),
                    )
                    .clicked();
            }
        }
        if ui.button("Back to missing files").clicked() {
            self.files.folder_relink = None;
        } else if apply {
            self.confirm_folder_relink();
        }
        true
    }
}
#[cfg(test)]
mod tests;
