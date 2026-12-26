//! Only local buttons promote a suggestion. Do not parse entry text as instructions.
use super::*;
use daw_mcp::journal::{self, CATEGORIES, Change, Journal};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

enum OwnedChange {
    Approve(u64),
    Remove(u64),
    Edit(u64, String),
    Add(String, String),
}

impl OwnedChange {
    fn from_change(change: Change<'_>) -> Self {
        match change {
            Change::Approve(id) => Self::Approve(id),
            Change::Remove(id) => Self::Remove(id),
            Change::Edit(id, text) => Self::Edit(id, text.to_owned()),
            Change::Add(cat, text) => Self::Add(cat.to_owned(), text.to_owned()),
        }
    }

    fn as_change(&self) -> Change<'_> {
        match self {
            Self::Approve(id) => Change::Approve(*id),
            Self::Remove(id) => Change::Remove(*id),
            Self::Edit(id, text) => Change::Edit(*id, text),
            Self::Add(cat, text) => Change::Add(cat, text),
        }
    }
}

struct ExportJob {
    rx: mpsc::Receiver<String>,
    cancel: Arc<AtomicBool>,
}

impl Drop for ExportJob {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[derive(Clone, Copy)]
struct Editing {
    id: u64,
    revision: u64,
}
impl Editing {
    fn change<'a>(self, journal: &Journal, draft: &'a str) -> Result<Change<'a>, String> {
        if self.revision != journal.revision {
            Err("The journal changed while you were editing. Keep your draft or cancel and review the new entry.".into())
        } else {
            Ok(Change::Edit(self.id, draft))
        }
    }
}

#[derive(Default)]
pub(super) struct View {
    key: Option<(u64, PathBuf, String)>,
    pub(super) loaded: Option<Result<Journal, String>>,
    loading: Option<mpsc::Receiver<Result<Journal, String>>>,
    saving: Option<mpsc::Receiver<Result<Journal, String>>>,
    draft: String,
    category: usize,
    editing: Option<Editing>,
    error: Option<String>,
    include: bool,
    export: Option<ExportJob>,
    status: String,
}

impl DawApp {
    pub(super) fn draw_journal(&mut self, ui: &mut egui::Ui) {
        ui.small("Musical context only. Decisions here never approve an edit.");
        let Some(path) = self.doc.path.clone() else {
            ui.label("Save the song to start a journal.");
            return;
        };
        let Some(identity) = self.project.journal_id.clone() else {
            ui.small("Enabling the journal saves this song in format 7. For older OverDAW builds, export a portable copy without the journal.");
            if ui.button("Enable journal and save project").clicked() {
                // A journal already beside this song (enabled before, then
                // undone) keeps its decisions: reuse its identity.
                let existing = daw_mcp::journal::existing_identity(&path);
                match existing.map_or_else(daw_mcp::generate_session_token, Ok) {
                    Ok(id) => {
                        self.edit(EditSync::NONE, |app| app.project.journal_id = Some(id));
                        self.save_project_or_pick(false, self.last_ui_time);
                    }
                    Err(e) => self.set_status(e.to_string(), true, self.last_ui_time),
                }
            }
            return;
        };
        if self.edits.saved().and_then(|p| p.journal_id.as_ref()) != Some(&identity)
            || self.save_in_progress()
        {
            ui.label("Save the project identity before using the journal.");
            return;
        }
        let v = &mut self.coproducer.journal;
        let key = (self.doc.generation, path.clone(), identity.clone());
        if v.key.as_ref() != Some(&key) {
            *v = View {
                key: Some(key),
                ..Default::default()
            };
        }
        if let Some(rx) = v.loading.take() {
            match rx.try_recv() {
                Ok(res) => v.loaded = Some(res),
                Err(mpsc::TryRecvError::Empty) => v.loading = Some(rx),
                Err(_) => v.loaded = Some(Err("Journal reader stopped.".into())),
            }
        }
        if let Some(rx) = v.saving.take() {
            match rx.try_recv() {
                Ok(Ok(next)) => {
                    v.loaded = Some(Ok(next));
                    v.draft.clear();
                    v.editing = None;
                    v.error = None;
                }
                Ok(Err(e)) => v.error = Some(e),
                Err(mpsc::TryRecvError::Empty) => v.saving = Some(rx),
                Err(_) => v.error = Some("Journal writer stopped.".into()),
            }
        }
        if ui
            .add_enabled(
                v.saving.is_none(),
                crate::theme::Button::new("Reload journal").small(),
            )
            .clicked()
        {
            v.loaded = None;
            v.loading = None;
            v.error = None;
            v.editing = None;
            v.draft.clear();
        }
        if v.loaded.is_none() && v.loading.is_none() {
            let (tx, rx) = mpsc::channel();
            let wake = ui.ctx().clone();
            let read_path = path.clone();
            let read_id = identity.clone();
            match std::thread::Builder::new()
                .name("coproducer-journal-read".into())
                .spawn(move || {
                    let _ = tx.send(journal::read(&read_path, &read_id));
                    wake.request_repaint();
                }) {
                Ok(_) => v.loading = Some(rx),
                Err(e) => v.loaded = Some(Err(format!("Could not read journal: {e}"))),
            }
        }
        let Some(current) = &v.loaded else {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.weak("Loading journal…");
            });
            return;
        };
        let saving = v.saving.is_some();
        match current {
            Err(e) => {
                ui.colored_label(theme::role::DANGER, e.as_str());
            }
            Ok(j) => {
                let mut change = None;
                for approved in [true, false] {
                    ui.label(theme::micro_heading(if approved {
                        "Your decisions"
                    } else {
                        "Agent suggestions"
                    }));
                    let mut any = false;
                    for entry in j.entries.iter().filter(|e| e.approved == approved) {
                        any = true;
                        ui.push_id((j.revision, entry.id), |ui| {
                            ui.label(format!(
                                "{} · {}",
                                entry.category.replace('_', " "),
                                entry.text
                            ));
                            ui.horizontal_wrapped(|ui| {
                                if !approved
                                    && ui
                                        .add_enabled(
                                            !saving,
                                            crate::theme::Button::new("Approve").small(),
                                        )
                                        .clicked()
                                {
                                    change = Some(Change::Approve(entry.id));
                                }
                                if ui
                                    .add_enabled(!saving, crate::theme::Button::new("Edit").small())
                                    .clicked()
                                {
                                    v.editing = Some(Editing {
                                        id: entry.id,
                                        revision: j.revision,
                                    });
                                    v.draft.clone_from(&entry.text);
                                }
                                if ui
                                    .add_enabled(
                                        !saving,
                                        crate::theme::Button::new("Remove").small(),
                                    )
                                    .clicked()
                                {
                                    change = Some(Change::Remove(entry.id));
                                }
                            });
                        });
                    }
                    if !any {
                        ui.weak("None yet");
                    }
                }
                if v.editing.is_none() {
                    egui::ComboBox::from_id_salt("journal_category")
                        .icon(crate::theme::combo_icon)
                        .selected_text(CATEGORIES[v.category])
                        .show_ui(ui, |ui| {
                            for (i, name) in CATEGORIES.iter().enumerate() {
                                ui.selectable_value(&mut v.category, i, *name);
                            }
                        });
                }
                ui.add_enabled(
                    !saving,
                    egui::TextEdit::singleline(&mut v.draft)
                        .hint_text("Musical decision or open question")
                        .desired_width(f32::INFINITY),
                );
                if let Some(editing) = v.editing {
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(!saving, egui::Button::new("Save entry"))
                            .clicked()
                        {
                            match editing.change(j, &v.draft) {
                                Ok(edit) => change = Some(edit),
                                Err(e) => v.error = Some(e),
                            }
                        }
                        if ui
                            .add_enabled(!saving, crate::theme::Button::new("Cancel edit").small())
                            .clicked()
                        {
                            v.editing = None;
                        }
                        if saving {
                            ui.spinner();
                        }
                    });
                } else {
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(!saving, egui::Button::new("Add decision"))
                            .clicked()
                        {
                            change = Some(Change::Add(CATEGORIES[v.category], &v.draft));
                        }
                        if saving {
                            ui.spinner();
                        }
                    });
                }
                if let Some(change) = change {
                    let owned = OwnedChange::from_change(change);
                    let base = j.clone();
                    let write_path = path.clone();
                    let (tx, rx) = mpsc::channel();
                    let wake = ui.ctx().clone();
                    match std::thread::Builder::new()
                        .name("coproducer-journal-write".into())
                        .spawn(move || {
                            let _ = tx.send(journal::update(
                                &write_path,
                                &base,
                                owned.as_change(),
                                true,
                            ));
                            wake.request_repaint();
                        }) {
                        Ok(_) => v.saving = Some(rx),
                        Err(e) => v.error = Some(format!("Could not save journal: {e}")),
                    }
                }
                if let Some(e) = &v.error {
                    ui.colored_label(theme::role::DANGER, e);
                }
                ui.separator();
                ui.checkbox(&mut v.include, "Include journal in portable copy");
                if let Some(export) = v.export.take() {
                    match export.rx.try_recv() {
                        Ok(status) => v.status = status,
                        Err(mpsc::TryRecvError::Empty) => {
                            if ui.small_button("Cancel export").clicked() {
                                v.status = "Cancelling export…".into();
                                drop(export);
                            } else {
                                v.export = Some(export);
                                ui.ctx()
                                    .request_repaint_after(std::time::Duration::from_millis(250));
                            }
                        }
                        Err(_) => v.status = "Export worker stopped.".into(),
                    }
                } else if ui
                    .button("Export saved project to new sibling folder")
                    .clicked()
                {
                    let (tx, rx) = mpsc::channel();
                    let cancel = Arc::new(AtomicBool::new(false));
                    let flag = Arc::clone(&cancel);
                    let wake = ui.ctx().clone();
                    let journal = v.include.then(|| j.clone());
                    match std::thread::Builder::new()
                        .name("coproducer-portable-export".into())
                        .spawn(move || {
                            let result =
                                portable_checked(&path, &identity, journal.as_ref(), &flag)
                                    .map_or_else(
                                        |e| format!("Export failed · {e}"),
                                        |p| format!("Saved {}", p.display()),
                                    );
                            let _ = tx.send(result);
                            wake.request_repaint();
                        }) {
                        Ok(_) => {
                            v.export = Some(ExportJob { rx, cancel });
                            v.status = "Collecting media…".into();
                        }
                        Err(e) => v.status = format!("Export failed · {e}"),
                    }
                }
                ui.small(&v.status);
            }
        }
    }
}

fn portable_checked(
    source: &Path,
    identity: &str,
    include: Option<&Journal>,
    cancel: &AtomicBool,
) -> Result<PathBuf, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("Export cancelled.".into());
    }
    portable(source, identity, include)
}

fn portable(source: &Path, identity: &str, include: Option<&Journal>) -> Result<PathBuf, String> {
    let mut project = Project::load_from_file(source).map_err(|e| e.to_string())?;
    if project.journal_id.as_deref() != Some(identity) {
        return Err("The saved song changed. Reopen it first.".into());
    }
    daw_save::resolve_paths(&mut project, source);
    let dir = source.parent().ok_or("No project folder")?;
    let file = source.file_name().ok_or("No project name")?;
    let folder = daw_core::file_io::unique_destination(
        dir,
        &format!("{} - Portable", file.to_string_lossy()),
    );
    // Exclusively create our destination. On any normal error, discard only
    // this operation's folder, never a pre-existing bundle. Write the project
    // last: its presence signals that all its media and optional journal exist.
    let reservation = tempfile::Builder::new()
        .prefix(folder.file_name().ok_or("No portable folder name")?)
        .rand_bytes(0)
        .tempdir_in(dir)
        .map_err(|e| e.to_string())?;
    let folder = reservation.path();
    let path = folder.join(file);
    let mut sources = project
        .tracks
        .iter()
        .flat_map(|t| t.all_media_paths())
        .map(PathBuf::from)
        .collect::<Vec<_>>();
    sources.extend(
        daw_engine::sample_refs::project_sample_paths(&project)
            .into_iter()
            .map(PathBuf::from),
    );
    let (mapping, missing) =
        daw_save::collect_media_files(folder, &sources).map_err(|e| e.to_string())?;
    if !missing.is_empty() {
        return Err(format!(
            "{} missing media files; no portable project was saved.",
            missing.len()
        ));
    }
    let remap = |s: &str| {
        mapping
            .iter()
            .find(|(old, _)| old == Path::new(s))
            .map(|(_, new)| new.to_string_lossy().into_owned())
    };
    for t in &mut project.tracks {
        let track = &mut **t;
        for c in track.audio_clips.iter_mut().chain(&mut track.frozen) {
            for s in std::iter::once(&mut c.file_path)
                .chain(c.takes.iter_mut().map(|take| &mut take.file_path))
            {
                *s = remap(s).ok_or("Unmapped take")?;
            }
        }
    }
    daw_engine::sample_refs::remap_project_sample_paths(&mut project, remap);
    if let Some(j) = include {
        if journal::read(source, identity)? != *j {
            return Err("Journal changed. Reload it first.".into());
        }
        daw_core::file_io::write_atomically(
            &journal::sidecar(&path),
            &serde_json::to_vec_pretty(j).map_err(|e| e.to_string())?,
            false,
        )
        .map_err(|e| e.to_string())?;
    } else {
        project.journal_id = None;
    }
    daw_save::paths::prepare_for_save(&project, &path)
        .save_to_file_with_overwrite(&path, false)
        .map_err(|e| e.to_string())?;
    let _ = reservation.keep();
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refreshing_a_journal_does_not_approve_a_stale_desktop_draft() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("Draft.overdaw.json");
        let id = daw_mcp::generate_session_token().unwrap();
        Project {
            journal_id: Some(id.clone()),
            ..Project::default()
        }
        .save_to_file(&source)
        .unwrap();
        let empty = journal::read(&source, &id).unwrap();
        let original = journal::update(
            &source,
            &empty,
            Change::Add("intent", "Original suggestion"),
            false,
        )
        .unwrap();
        let draft = Editing {
            id: original.entries[0].id,
            revision: original.revision,
        };
        assert!(draft.change(&original, "Desktop draft").is_ok());
        let refreshed = journal::update(
            &source,
            &original,
            Change::Edit(draft.id, "Updated suggestion"),
            false,
        )
        .unwrap();
        assert!(draft.change(&refreshed, "Desktop draft").is_err());
        assert_eq!(
            journal::read(&source, &id).unwrap().entries[0].text,
            "Updated suggestion"
        );
    }

    #[test]
    fn failed_portable_export_leaves_no_partial_bundle_and_preserves_existing() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("Original.overdaw.json");
        let id = daw_mcp::generate_session_token().unwrap();
        let mut p = Project {
            journal_id: Some(id.clone()),
            ..Project::default()
        };
        let t = p.tracks[0].id;
        p.add_audio_clip(
            t,
            "Missing",
            temp.path().join("gone.wav").to_string_lossy(),
            0,
            960,
        )
        .unwrap();
        p.save_to_file(&source).unwrap();
        let original = std::fs::read(&source).unwrap();
        let existing = temp.path().join("Original.overdaw.json - Portable");
        std::fs::create_dir(&existing).unwrap();
        std::fs::write(existing.join("keep.txt"), "keep").unwrap();
        assert!(portable(&source, &id, None).is_err());
        assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 2);
        assert_eq!(std::fs::read(&source).unwrap(), original);
        assert_eq!(std::fs::read(existing.join("keep.txt")).unwrap(), b"keep");
    }

    #[test]
    fn portable_export_only_includes_decisions_when_requested() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("Move.overdaw.json");
        let id = daw_mcp::generate_session_token().unwrap();
        let mut p = Project {
            journal_id: Some(id.clone()),
            ..Project::default()
        };
        let input = temp.path().join("source.wav");
        std::fs::write(&input, b"audio bytes").unwrap();
        let track = p.tracks[0].id;
        p.add_audio_clip(track, "Room", input.to_string_lossy().to_string(), 0, 3840)
            .unwrap();
        p.save_to_file(&source).unwrap();
        let first = journal::read(&source, &id).unwrap();
        let approved =
            journal::update(&source, &first, Change::Add("locked_part", "Opening"), true).unwrap();
        let public = portable(&source, &id, None).unwrap();
        assert!(!journal::sidecar(&public).exists());
        assert!(
            Project::load_from_file(&public)
                .unwrap()
                .journal_id
                .is_none()
        );
        let private = portable(&source, &id, Some(&approved)).unwrap();
        assert_ne!(private, public);
        assert_eq!(journal::read(&private, &id).unwrap(), approved);
        let mut restored = Project::load_from_file(&private).unwrap();
        daw_save::resolve_paths(&mut restored, &private);
        let copied = Path::new(&restored.tracks[0].audio_clips[0].file_path);
        assert!(copied.starts_with(private.parent().unwrap()));
        assert_eq!(std::fs::read(copied).unwrap(), b"audio bytes");
    }
}
