//! One active batch with opt-in alternatives. The project shares unchanged tracks
//! with history, and the resolved result survives catalog and selection changes.
use super::*;
pub(super) mod summary;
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
    description: String,
    warnings: Vec<String>,
}

impl BatchPreview {
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn description(&self) -> &str {
        &self.description
    }
    pub fn warnings(&self) -> &[String] {
        &self.warnings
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
    alternative: bool,
    description: &str,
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
    let mut warnings = Vec::new();
    let removed = changes
        .iter()
        .filter(|c| c.kind == ChangeKind::Remove)
        .count();
    if removed > 0 {
        warnings.push(format!(
            "Removes {removed} track or clip entries. Review the affected material."
        ));
    }
    for change in &changes {
        if let (Some(t), Some(c)) = (change.track_id, change.clip_id)
            && let (Some(a), Some(b)) = (before.clip(t, c), after.clip(t, c))
            && (a.takes.len() > b.takes.len()
                || a.trimmed_takes.len() > b.trimmed_takes.len()
                || a.control_events.len() > b.control_events.len()
                || a.trimmed_notes.len() > b.trimmed_notes.len()
                || a.trimmed_control_events.len() > b.trimmed_control_events.len())
        {
            warnings.push(format!(
                "Clip #{c} loses takes, controller events or trimmed material."
            ));
            if warnings.len() >= 8 {
                break;
            }
        }
    }
    result["warnings"] = json!(warnings);
    result["description"] = json!(description);
    if let Some(check) = super::beat_report::preview_check(&before, &after) {
        result["beat_check"] = check;
    }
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
    if !alternative {
        host.memory().expire_others();
    }
    if let Some(old) = host.batch_preview().take() {
        if alternative {
            let m = host.memory();
            if m.others.len() >= 3 {
                let removed = m.others.remove(0);
                m.remember(&removed, "replaced");
            }
            m.others.push(old);
        } else {
            host.memory().remember(&old, "replaced");
        }
    }
    *host.batch_preview() = Some(BatchPreview {
        changes,
        description: description.into(),
        warnings,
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
    let preview = find(host, id).ok_or(STALE)?;
    if id != preview.id || actions != preview.actions {
        return Err(STALE.into());
    }
    accept_preview(host, id)
}

/// Desktop approval is tied to the ID that was visible when clicked.
/// Added to every applied preview's result.
pub const APPLIED_NEXT: &str = "Applied. Before you finish, bounce_and_analyze this version: it runs beat_report on the notes and measures the loudness. Fix what it reports, and bounce again after any later change.";

pub fn accept_preview(host: &mut impl LiveHostBackend, id: &str) -> Result<Value, String> {
    host.prepare_preview()?;
    select_preview(host, id)?;
    let revision = host.edit_revision();
    let mut preview = host.batch_preview().take().ok_or(STALE)?;
    let label = preview.label.clone();
    let receipt = (preview.id.clone(), label.clone());
    let result = host.mutate_project(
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
    );
    // The edit changed the song: any earlier bounce no longer describes it.
    let result = result.map(|mut v| {
        if let Value::Object(map) = &mut v {
            map.insert("next".into(), json!(APPLIED_NEXT));
        }
        v
    });
    let state = if result.is_ok() { "applied" } else { "failed" };
    let m = host.memory();
    m.record(receipt.0, receipt.1, state);
    if result.is_ok() {
        m.expire_others()
    } else {
        *host.batch_preview() = host.memory().others.pop();
    }
    result
}

#[derive(Default)]
pub struct SessionMemory {
    pub(super) sample_paths: std::collections::VecDeque<String>,
    pub(super) context: std::collections::VecDeque<(String, Project)>,
    others: Vec<BatchPreview>,
    history: std::collections::VecDeque<(String, String, &'static str)>,
}

impl SessionMemory {
    fn record(&mut self, id: String, label: String, status: &'static str) {
        self.history.push_front((id, label, status));
        self.history.truncate(24);
    }
    fn remember(&mut self, p: &BatchPreview, status: &'static str) {
        self.record(p.id.clone(), p.label.clone(), status)
    }
    fn expire_others(&mut self) {
        for p in std::mem::take(&mut self.others) {
            self.remember(&p, "replaced");
        }
    }
    pub fn alternatives(&self) -> &[BatchPreview] {
        &self.others
    }
    pub fn history(&self) -> impl Iterator<Item = &(String, String, &'static str)> {
        self.history.iter()
    }
}
impl BatchPreview {
    pub fn projects(&self) -> (&Project, &Project) {
        (&self.before, &self.after)
    }
}
pub(super) fn required_id(a: &Map<String, Value>) -> Result<&str, String> {
    a.get("preview_id")
        .and_then(Value::as_str)
        .ok_or("preview_id required".into())
}
fn find<'a>(host: &'a mut impl LiveHostBackend, id: &str) -> Option<&'a BatchPreview> {
    if host.batch_preview().as_ref().is_some_and(|p| p.id == id) {
        return host.batch_preview().as_ref();
    }
    host.memory().others.iter().find(|p| p.id == id)
}
pub fn select_preview(host: &mut impl LiveHostBackend, id: &str) -> Result<(), String> {
    if host.batch_preview().as_ref().is_some_and(|p| p.id == id) {
        return Ok(());
    }
    let others = &mut host.memory().others;
    let i = others.iter().position(|p| p.id == id).ok_or(STALE)?;
    let p = others.remove(i);
    if let Some(old) = host.batch_preview().replace(p) {
        host.memory().others.push(old);
    }
    Ok(())
}
pub fn discard_preview(host: &mut impl LiveHostBackend, id: &str) -> Result<(), String> {
    select_preview(host, id)?;
    let p = host.batch_preview().take().ok_or(STALE)?;
    host.memory().remember(&p, "discarded");
    *host.batch_preview() = host.memory().others.pop();
    Ok(())
}
pub(super) fn status(
    host: &mut impl LiveHostBackend,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    let rev = host.edit_revision();
    let project = host.project().clone();
    let describe = |p: &BatchPreview| json!({"preview_id":p.id,"label":p.label,"status":if p.is_current(rev,&project){"pending"}else{"stale"},"change_count":p.changes.len()});
    if args.contains_key("preview_id") {
        let id = required_id(args)?;
        if let Some(p) = find(host, id) {
            let mut row = describe(p);
            row["description"] = json!(p.description);
            row["warnings"] = json!(p.warnings);
            let (offset, limit) = page_args(args, 32, 128);
            row["changes"] = json!(
                p.changes
                    .iter()
                    .skip(offset)
                    .take(limit)
                    .collect::<Vec<_>>()
            );
            return Ok(row);
        }
        let (_, label, state) = host
            .memory()
            .history
            .iter()
            .find(|r| r.0 == id)
            .ok_or(STALE)?;
        return Ok(json!({"preview_id":id,"label":label,"status":state}));
    }
    let mut pending = host
        .batch_preview()
        .iter()
        .map(describe)
        .collect::<Vec<_>>();
    pending.extend(host.memory().others.iter().map(describe));
    Ok(json!({"previews":pending}))
}
