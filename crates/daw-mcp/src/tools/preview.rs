//! A host owns at most one staged batch. The project shares unchanged tracks
//! with history, and the resolved result survives catalog and selection changes.
use super::*;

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
}

impl BatchPreview {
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
    *host.batch_preview() = Some(BatchPreview {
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
