//! A host owns at most one staged batch. The project shares unchanged tracks
//! with history, and the resolved result survives catalog and selection changes.
use super::*;
mod summary;
pub use summary::{ChangeKind, PreviewChange};

const STALE: &str = "Batch preview is stale or unavailable. Request a new dry_run.";

pub struct BatchPreview {
    id: String,
    revision: (u64, u64),
    before: Project,
    after: Project,
    actions: Vec<Value>,
    result: Value,
    focus: Option<(u64, Option<u64>)>,
    sync: EditSync,
    label: String,
    changes: Vec<PreviewChange>,
    skipped: Vec<String>,
}

impl BatchPreview {
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn label(&self) -> &str {
        &self.label
    }
    pub fn changes(&self) -> &[PreviewChange] {
        &self.changes
    }
    pub fn skipped(&self) -> &[String] {
        &self.skipped
    }

    /// Also compare the model for changes outside history, e.g. device snapshots.
    pub fn is_current(&self, revision: (u64, u64), project: &Project) -> bool {
        self.revision == revision && !daw_core::edit::undoable_change(&self.before, project)
    }
}

pub(super) fn stage(
    host: &mut impl LiveHostBackend,
    actions: &[Value],
    sync: EditSync,
    label: String,
    execute: impl FnOnce(&mut Project, &mut Option<(u64, Option<u64>)>) -> Result<Value, String>,
) -> Result<Value, String> {
    let before = host.project().clone();
    let mut after = before.clone();
    let mut focus = None;
    let mut result = execute(&mut after, &mut focus)?;
    after.normalize_derived_state();
    after.edit_budget_error(&before)?;
    let id = crate::generate_session_token().map_err(|e| format!("Cannot create preview: {e}"))?;
    let changes = summary::changes(&before, &after);
    let skipped = result["results"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(i, row)| {
            let reason = row["skipped"].as_str()?;
            let tool = row["tool"].as_str()?.replace('_', " ");
            Some(format!("{} · {tool} — {reason}", i + 1))
        })
        .collect();
    // Keep the response bounded when a single delete removes thousands
    // of clips. The desktop keeps the full list.
    result["change_count"] = json!(changes.len());
    result["changes"] = json!(changes.iter().take(MAX_BATCH_ACTIONS).collect::<Vec<_>>());
    *host.batch_preview() = Some(BatchPreview {
        changes,
        skipped,
        id: id.clone(),
        revision: host.edit_revision(),
        before,
        after,
        actions: actions.to_vec(),
        result: result.clone(),
        focus,
        sync,
        label,
    });
    result["dry_run"] = json!(true);
    result["preview_id"] = json!(id);
    Ok(result)
}

/// Commit the exact resolved batch once. Never re-resolve names or positions
/// against a newer project. Keep live playback moving across the snapshot swap.
pub fn apply_batch_preview(
    host: &mut impl LiveHostBackend,
    id: &str,
    actions: &[Value],
) -> Result<Value, String> {
    let preview = host.batch_preview().as_ref().ok_or(STALE)?;
    if id != preview.id || actions != preview.actions {
        return Err(STALE.into());
    }
    accept_preview(host, id)
}

/// Desktop approval is tied to the ID that was visible when clicked.
pub fn accept_preview(host: &mut impl LiveHostBackend, id: &str) -> Result<Value, String> {
    if host.batch_preview().as_ref().is_none_or(|p| p.id != id) {
        return Err(STALE.into());
    }
    host.prepare_preview()?;
    let revision = host.edit_revision();
    let mut preview = host.batch_preview().take().ok_or(STALE)?;
    let label = preview.label.clone();
    host.mutate_project(
        preview.sync,
        &label,
        Box::new(move |project, focus| {
            if !preview.is_current(revision, project) {
                return Err(STALE.into());
            }
            preview.after.transport.playing = project.transport.playing;
            preview.after.transport.playhead_tick = project.transport.playhead_tick;
            *project = preview.after;
            *focus = preview.focus;
            Ok(preview.result)
        }),
    )
}
