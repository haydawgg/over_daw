//! A one-shot, private-by-default option scoped to the selected Save As path.
use super::*;

pub(super) struct SaveJournalChoice {
    source: PathBuf,
    identity: String,
    generation: u64,
    destination: PathBuf,
    overwrite: bool,
    before_action: bool,
    include: bool,
}

impl DawApp {
    pub(super) fn choose_save_journal(
        &mut self,
        destination: PathBuf,
        overwrite: bool,
        before_action: bool,
        ui_time: f64,
    ) {
        if !self.settle_prior_saves(ui_time) {
            return;
        }
        if let (Some(source), Some(identity)) = (&self.doc.path, &self.project.journal_id)
            && source != &destination
        {
            self.files.save_journal = Some(SaveJournalChoice {
                source: source.clone(),
                identity: identity.clone(),
                generation: self.doc.generation,
                destination,
                overwrite,
                before_action,
                include: false,
            });
        } else {
            self.save_project_as(destination, overwrite, before_action, ui_time);
        }
    }

    pub(super) fn draw_save_journal(&mut self, ctx: &egui::Context, ui_time: f64) {
        let Some(choice) = self.files.save_journal.as_mut() else {
            return;
        };
        let mut proceed = None;
        let modal = egui::Modal::new(egui::Id::unique("save_as_creative_journal")).show(ctx, |ui| {
            ui.set_width(420.);
            ui.label(crate::theme::heading("Save As · Creative Journal").size(15.));
            ui.add_space(4.);
            ui.label(format!("Saving as {}", media_name(&choice.destination)));
            crate::theme::checkbox(ui, &mut choice.include, "Copy Creative Journal");
            ui.small("Off by default: the copy starts with an empty journal. On: the new song gets a separate copy of your current decisions and suggestions.");
            ui.small("The original journal is not changed. A destination with its own journal is never replaced.");
            ui.add_space(12.);
            crate::theme::footer(ui, |ui| {
                use crate::theme::Button;
                if ui.add(Button::primary("Save As")).clicked() {
                    proceed = Some(true);
                }
                if ui.add(Button::new("Cancel")).clicked() {
                    proceed = Some(false);
                }
            });
        });
        if proceed.is_none()
            && self
                .focus
                .modal_should_close(&modal, crate::modal_focus::Modal::Files)
        {
            proceed = Some(false);
        }
        if let Some(proceed) = proceed {
            self.resolve_save_journal(proceed, ui_time);
        }
    }

    fn resolve_save_journal(&mut self, proceed: bool, ui_time: f64) {
        let Some(choice) = self.files.save_journal.take() else {
            return;
        };
        if !proceed {
            return;
        }
        if self.doc.generation != choice.generation
            || self.doc.path.as_ref() != Some(&choice.source)
            || self.project.journal_id.as_ref() != Some(&choice.identity)
        {
            self.set_status("Project changed. Choose Save As again.", true, ui_time);
            return;
        }
        self.save_project_as_with_journal(
            choice.destination,
            choice.overwrite,
            choice.before_action,
            choice.include,
            ui_time,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daw_mcp::journal::{self, Change};

    fn source(app: &mut DawApp, dir: &Path) -> (PathBuf, String, journal::Journal) {
        let path = dir.join("original.overdaw.json");
        let id = daw_mcp::generate_session_token().unwrap();
        app.project.journal_id = Some(id.clone());
        app.save_project_as(path.clone(), false, false, 0.);
        let empty = journal::read(&path, &id).unwrap();
        let decision = journal::update(
            &path,
            &empty,
            Change::Add("intent", "Keep original edit"),
            true,
        )
        .unwrap();
        let with_suggestion = journal::update(
            &path,
            &decision,
            Change::Add("question", "Review later"),
            false,
        )
        .unwrap();
        (path, id, with_suggestion)
    }

    #[test]
    fn save_as_journal_choice_is_one_shot_and_defaults_private() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = DawApp::new();
        let (original, id, before) = source(&mut app, dir.path());
        let cancelled = dir.path().join("cancelled.overdaw.json");
        app.choose_save_journal(cancelled.clone(), false, false, 1.);
        assert!(app.files.modal_open());
        let choice = app.files.save_journal.as_mut().unwrap();
        assert!(!choice.include);
        choice.include = true;
        app.resolve_save_journal(false, 1.);
        assert_eq!(app.doc.path.as_ref(), Some(&original));
        assert!(!cancelled.exists());
        assert!(!journal::sidecar(&cancelled).exists());

        let blank = dir.path().join("blank.overdaw.json");
        app.choose_save_journal(blank.clone(), false, false, 2.);
        assert!(!app.files.save_journal.as_ref().unwrap().include);
        app.resolve_save_journal(true, 2.);
        assert_eq!(app.doc.path.as_ref(), Some(&blank));
        assert!(journal::read(&blank, &id).is_err());
        assert!(
            journal::read(&blank, app.project.journal_id.as_ref().unwrap())
                .unwrap()
                .entries
                .is_empty()
        );
        assert!(!journal::sidecar(&blank).exists());
        assert_eq!(journal::read(&original, &id).unwrap(), before);
    }

    #[test]
    fn save_as_journal_copy_reopens_independently_and_expires_old_scope() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = DawApp::new();
        let (original, id, before) = source(&mut app, dir.path());
        let copy = dir.path().join("private-copy.overdaw.json");
        let call = |app: &mut DawApp, args: serde_json::Value| {
            daw_mcp::tools::call_tool_with_discovery(
                &mut crate::coproducer::DawAppMcpAdapter { app, ui_time: 0. },
                "session_journal",
                &args,
            )
        };
        let read = call(&mut app, serde_json::json!({"operation":"read"})).unwrap();
        let old_token = read["journal_token"].clone();
        app.choose_save_journal(copy.clone(), false, false, 1.);
        app.files.save_journal.as_mut().unwrap().include = true;
        app.resolve_save_journal(true, 1.);
        assert_eq!(app.doc.path.as_ref(), Some(&copy));
        let copy_id = app.project.journal_id.clone().unwrap();
        assert_ne!(id, copy_id);
        assert!(journal::read(&copy, &id).is_err());
        let copied = journal::read(&copy, &copy_id).unwrap();
        assert_eq!(copied.entries, before.entries);
        let old = serde_json::json!({"operation":"add","category":"key","text":"Old request","revision":before.revision,"journal_token":old_token});
        assert!(call(&mut app, old).is_err());
        let changed = journal::update(
            &copy,
            &copied,
            Change::Edit(before.entries[0].id, "Copy-only decision"),
            true,
        )
        .unwrap();
        assert_eq!(journal::read(&original, &id).unwrap(), before);
        app.apply_project_action(ProjectAction::Open(original.clone()), 2.);
        assert_eq!(journal::read(&original, &id).unwrap(), before);
        app.apply_project_action(ProjectAction::Open(copy.clone()), 3.);
        assert_eq!(journal::read(&copy, &copy_id).unwrap(), changed);
    }

    #[test]
    fn journal_scope_does_not_revive_after_saving_back_to_original_path() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = DawApp::new();
        let original = dir.path().join("A.overdaw.json");
        let copy = dir.path().join("B.overdaw.json");
        let id = daw_mcp::generate_session_token().unwrap();
        app.project.journal_id = Some(id.clone());
        app.save_project_as(original.clone(), false, false, 0.);
        let call = |app: &mut DawApp, args: serde_json::Value| {
            daw_mcp::tools::call_tool_with_discovery(
                &mut crate::coproducer::DawAppMcpAdapter { app, ui_time: 0. },
                "session_journal",
                &args,
            )
        };
        let read = call(&mut app, serde_json::json!({"operation":"read"})).unwrap();
        app.save_project_as(copy, false, false, 1.);
        app.save_project_as(original.clone(), true, false, 2.);
        assert_eq!(app.doc.path.as_ref(), Some(&original));
        assert_eq!(
            journal::read(&original, app.project.journal_id.as_ref().unwrap())
                .unwrap()
                .revision,
            0
        );
        let stale = serde_json::json!({"operation":"add","category":"key","text":"Stale request","revision":read["revision"],"journal_token":read["journal_token"]});
        assert!(call(&mut app, stale).is_err());
        let now = call(&mut app, serde_json::json!({"operation":"read"})).unwrap();
        assert_ne!(read["journal_token"], now["journal_token"]);
    }

    #[test]
    fn save_as_same_song_does_not_fork_and_aliases_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = DawApp::new();
        let (original, id, before) = source(&mut app, dir.path());
        app.choose_save_journal(original.clone(), true, false, 1.);
        assert!(app.files.save_journal.is_none());
        assert_eq!(journal::read(&original, &id).unwrap(), before);
        let alias = dir.path().join("alias.overdaw.json");
        std::fs::hard_link(&original, &alias).unwrap();
        app.choose_save_journal(alias.clone(), true, false, 2.);
        app.files.save_journal.as_mut().unwrap().include = true;
        app.resolve_save_journal(true, 2.);
        assert_eq!(app.doc.path.as_ref(), Some(&original));
        assert!(!journal::sidecar(&alias).exists());
        assert_eq!(journal::read(&original, &id).unwrap(), before);
    }

    #[test]
    fn save_as_journal_occupied_or_failed_destinations_keep_original_and_dirty_edits() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = DawApp::new();
        let (original, id, before) = source(&mut app, dir.path());
        let original_bytes = std::fs::read(&original).unwrap();
        let occupied = dir.path().join("occupied.overdaw.json");
        std::fs::write(&occupied, b"keep project").unwrap();
        std::fs::write(journal::sidecar(&occupied), b"keep journal").unwrap();
        for include in [false, true] {
            app.choose_save_journal(occupied.clone(), true, false, 1.);
            app.files.save_journal.as_mut().unwrap().include = include;
            app.resolve_save_journal(true, 1.);
            assert_eq!(app.doc.path.as_ref(), Some(&original));
            assert_eq!(std::fs::read(&occupied).unwrap(), b"keep project");
            assert_eq!(
                std::fs::read(journal::sidecar(&occupied)).unwrap(),
                b"keep journal"
            );
        }
        app.edit(daw_core::EditSync::NONE, |app| {
            app.project.transport.bpm = 80.
        });
        let refused = dir.path().join("refused.overdaw.json");
        std::fs::write(&refused, b"keep other project").unwrap();
        app.choose_save_journal(refused.clone(), false, false, 2.);
        app.files.save_journal.as_mut().unwrap().include = true;
        app.resolve_save_journal(true, 2.);
        assert_eq!(app.doc.path.as_ref(), Some(&original));
        assert!(!journal::sidecar(&refused).exists());
        assert!(app.edits.is_dirty());
        assert_eq!(std::fs::read(&original).unwrap(), original_bytes);
        assert_eq!(journal::read(&original, &id).unwrap(), before);
    }

    #[test]
    fn saving_over_a_song_with_a_journal_never_exposes_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = DawApp::new();
        let (theirs, id, journal) = source(&mut owner, dir.path());
        let song = std::fs::read(&theirs).unwrap();
        let untouched = |app: &DawApp| {
            assert_ne!(app.doc.path.as_ref(), Some(&theirs));
            assert_eq!(std::fs::read(&theirs).unwrap(), song);
            assert_eq!(journal::read(&theirs, &id).unwrap(), journal);
            let shown = app.status_messages_for_test();
            assert!(
                shown
                    .iter()
                    .any(|m| m.contains("already has a Creative Journal")),
                "{shown:?}"
            );
        };
        // A new song without a journal. Enabling one later would find theirs.
        let mut app = DawApp::new();
        app.choose_save_journal(theirs.clone(), true, false, 1.);
        untouched(&app);
        // The same song once it has a file of its own.
        let own = dir.path().join("own.overdaw.json");
        app.choose_save_journal(own.clone(), false, false, 2.);
        assert_eq!(app.doc.path.as_ref(), Some(&own));
        app.choose_save_journal(theirs.clone(), true, false, 3.);
        assert_eq!(app.doc.path.as_ref(), Some(&own));
        untouched(&app);
        // An untitled recovery of a sibling copy shares the journal identity,
        // so it would open their journal at once.
        let mut recovered = DawApp::new();
        recovered.project.journal_id = Some(id.clone());
        recovered.choose_save_journal(theirs.clone(), true, false, 4.);
        untouched(&recovered);
        // Saving a song onto its own file is not a Save As.
        let undone = journal::sidecar(&own);
        std::fs::copy(journal::sidecar(&theirs), &undone).unwrap();
        app.edit(daw_core::EditSync::NONE, |app| {
            app.project.transport.bpm = 81.
        });
        app.save_project_or_pick(false, 5.);
        assert!(!app.edits.is_dirty());
    }
}
