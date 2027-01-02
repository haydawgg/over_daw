//! One active batch with opt-in alternatives. The project shares unchanged tracks
//! with history, and the resolved result survives catalog and selection changes.
use super::*;
mod arrival;
mod combine;
pub(super) mod constraints;
pub use constraints::Preserve;
mod feedback;
mod refine;
pub use feedback::{PhraseNote, phrase_feedback};
mod roles;
pub use combine::{DirectionPart, MidiVoice, PartNote, RoleOverride, stage_combination};
pub use refine::Refinement;
pub use roles::NoteRemap;
pub(super) use roles::Roles;
pub(super) mod summary;
pub use summary::{ChangeKind, PreviewChange};

pub(super) type Policy = std::collections::BTreeSet<String>;

fn stale() -> String {
    crate::protocol::recovery("stale_preview", STALE, Some("preview_id"))
}
const STALE: &str = "Batch preview is stale or unavailable. Request a new dry_run.";

#[derive(Clone, Copy, Debug, serde::Deserialize, serde::Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MusicalGoal {
    Rhythm,
    Melody,
    Denser,
    Sparser,
    Higher,
    Lower,
    Stronger,
    Softer,
}

#[derive(Clone, Copy, Debug, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct MusicalIntent {
    pub track: u64,
    pub goal: MusicalGoal,
}

#[derive(Default)]
pub(super) struct Brief {
    pub policy: Policy,
    pub preserve: Preserve,
    pub description: String,
    pub intent: Vec<MusicalIntent>,
}

pub struct BatchPreview {
    preserve: Preserve,
    policy: Policy,
    outdated_parts: bool,
    roles: Roles,
    combined_range: Option<[u64; 2]>,
    locked_parent: Option<(Project, [u64; 2])>,
    intent: Vec<MusicalIntent>,
    // A second comparison must not progressively dilute the first proposal.
    original_proposal: Option<Project>,
    id: String,
    order: u64,
    direction: char,
    grouped: bool,
    listen_tick: Option<u64>,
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
    media_receipt: MediaReceipt,
}

fn classify(result: &mut Value, policy: &Policy) {
    let check = &result["beat_check"];
    let mut required: Vec<_> = check["introduced_codes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|code| policy.contains(*code))
        .collect();
    if !policy.is_empty() && check["coverage"] == "partial" {
        required.push("partial_coverage");
    }
    result["musical_review_policy"] = json!({"block_new_codes":policy,"requires_override":required,
        "coverage":check.get("coverage").and_then(Value::as_str).unwrap_or("unchanged")});
}

impl BatchPreview {
    pub fn beat_check(&self) -> Option<&Value> {
        self.result.get("beat_check").filter(|v| v.is_object())
    }
    pub fn required_overrides(&self) -> Vec<String> {
        self.result["musical_review_policy"]["requires_override"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    }

    pub fn part_feedback(&self) -> Option<&Value> {
        self.result["refinement"].get("feedback")
    }
    pub fn locked_parent(&self) -> Option<&(Project, [u64; 2])> {
        self.locked_parent.as_ref()
    }
    pub fn combined_range(&self) -> Option<[u64; 2]> {
        self.combined_range
    }
    pub fn intent(&self) -> &[MusicalIntent] {
        &self.intent
    }
    /// What an automatic repair of this proposal must leave alone.
    pub fn preserve(&self) -> &Preserve {
        &self.preserve
    }
    pub fn original_proposal(&self) -> &Project {
        self.original_proposal.as_ref().unwrap_or(&self.after)
    }
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn listen_tick(&self) -> Option<u64> {
        self.listen_tick
    }
    /// An explicit protected comparison stays required for this proposal even if
    /// it was the only staged direction or that comparison is later cancelled.
    pub fn require_comparison(&mut self) {
        self.grouped = true;
    }
    /// Remains true even after the other directions are discarded.
    pub fn grouped(&self) -> bool {
        self.grouped
    }
    pub fn direction(&self) -> char {
        self.direction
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
    /// A clip-specific approval label is a promise about the entire batch,
    /// not merely the number of clip rectangles marked on the timeline. Be
    /// conservative for unfamiliar actions and combined/refined proposals.
    pub fn exclusively_clip_edits(&self) -> bool {
        self.combined_range.is_none()
            && self.original_proposal.is_none()
            && !self.actions.is_empty()
            && self.actions.iter().all(|a| match a["tool"].as_str() {
                Some(
                    "edit_midi_notes"
                    | "quantize_notes"
                    | "transform_notes"
                    | "edit_midi_expression"
                    | "write_pitch_glide",
                ) => true,
                // Only the local clip fade is guaranteed not to restructure
                // the timeline, change sources, or extend another clip.
                Some("edit_audio_clips") => a["args"]["operation"] == "fade",
                _ => false,
            })
    }

    pub fn skipped(&self) -> &[String] {
        &self.skipped
    }

    /// Also compare the model for changes outside history, e.g. device snapshots.
    pub fn is_current(&self, revision: (u64, u64), project: &Project) -> bool {
        self.revision == revision && !daw_core::edit::undoable_change(&self.before, project)
    }

    /// Sync auto-followed Record Arm flags so selecting another track header
    /// does not falsely mark a pending preview stale or revert the armed track on Apply.
    pub fn sync_followed_arming(&mut self, live: &Project) {
        for track in &live.tracks {
            if let Some(t) = self.before.tracks.iter_mut().find(|t| t.id == track.id) {
                t.armed = track.armed;
            }
            if let Some(t) = self.after.tracks.iter_mut().find(|t| t.id == track.id) {
                t.armed = track.armed;
            }
            if let Some((parent, _)) = &mut self.locked_parent
                && let Some(t) = parent.tracks.iter_mut().find(|t| t.id == track.id)
            {
                t.armed = track.armed;
            }
        }
    }
}

#[derive(Clone)]
struct MediaReceipt {
    folder: std::path::PathBuf,
    // Keep the spelling the project used, not only the path found at staging.
    // A native literal filename can appear or disappear before approval,
    // changing which recording the legacy-compatible lookup would render.
    sources: Vec<(String, Option<[u8; 32]>)>,
}

fn file_digest(path: &std::path::Path) -> Result<Option<[u8; 32]>, String> {
    use sha2::{Digest, Sha256};
    let error =
        || "Could not verify source audio. Check the file and stage a new preview.".to_owned();
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        _ => return Err(error()),
    }
    // Stream large recordings instead of allocating the entire file on Apply.
    let mut file = std::fs::File::open(path).map_err(|_| error())?;
    let mut hash = Sha256::new();
    std::io::copy(&mut file, &mut hash).map_err(|_| error())?;
    Ok(Some(hash.finalize().into()))
}

fn resolve_receipt_path(folder: &std::path::Path, reference: &str) -> std::path::PathBuf {
    if daw_core::file_io::is_foreign_absolute(reference)
        && std::path::Path::new(reference).is_relative()
    {
        return std::path::PathBuf::from(reference);
    }
    daw_core::file_io::project_media_path(folder, reference)
}

fn capture_changed_media_receipt(
    before: &Project,
    after: &Project,
    origin: Option<&std::path::Path>,
) -> Result<MediaReceipt, String> {
    let raw_root = origin
        .and_then(std::path::Path::parent)
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    let root = std::path::absolute(raw_root).unwrap_or_else(|_| raw_root.to_owned());
    let mut paths = std::collections::BTreeSet::new();
    // A note/mix/automation edit may change existing media without changing
    // the clip or plug-in state. A group/return mix or an insert's sidechain
    // can also depend on audio on an *unchanged* upstream track. Use the
    // same transitive dependency closure as native track/stem rendering.
    // A local preview does not bind unrelated mix tracks or certify a
    // full-mix audition. An actual master processing edit (or tempo/meter
    // edit affecting timeline alignment/warping), however, targets the
    // complete Master render rather than a single track strip.
    let mut edited: Vec<_> = after
        .tracks
        .iter()
        .filter(|t| before.track(t.id) != Some(t))
        .map(|t| t.id)
        .collect();
    let changed_vcas: std::collections::HashSet<u64> = edited
        .iter()
        .copied()
        .filter(|id| {
            after.track(*id).is_some_and(daw_core::Track::is_vca)
                || before.track(*id).is_some_and(daw_core::Track::is_vca)
        })
        .collect();
    if !changed_vcas.is_empty() {
        for t in &after.tracks {
            if t.vca.is_some_and(|vca| changed_vcas.contains(&vca)) && !edited.contains(&t.id) {
                edited.push(t.id);
            }
        }
        for t in &before.tracks {
            if t.vca.is_some_and(|vca| changed_vcas.contains(&vca))
                && after.track(t.id).is_some()
                && !edited.contains(&t.id)
            {
                edited.push(t.id);
            }
        }
    }
    let dependencies: std::collections::HashSet<_> =
        daw_engine::export::audible_dependency_ids(after, &edited)
            .into_iter()
            .collect();
    for t in after.tracks.iter().filter(|t| dependencies.contains(&t.id)) {
        for c in t.audio_clips.iter().chain(&t.frozen) {
            if !c.file_path.is_empty() {
                paths.insert(c.file_path.clone());
            }
        }
        for cfg in t.clap_instrument.iter().chain(&t.clap_effects) {
            for name in daw_engine::sample_refs::sample_ref_paths(&cfg.plugin_id, &cfg.state_blob) {
                if !name.is_empty() {
                    paths.insert(name);
                }
            }
        }
    }
    let timing_changed = before.transport.bpm != after.transport.bpm
        || before.tempo_points != after.tempo_points
        || before.transport.time_signature != after.transport.time_signature
        || before.signature_points != after.signature_points;
    if timing_changed
        || before.master_volume != after.master_volume
        || before.master_mono != after.master_mono
        || before.master_effects != after.master_effects
        || before.master_volume_automation != after.master_volume_automation
        || before.master_param_automation != after.master_param_automation
    {
        // Match the offline Master renderer's own source selection. A
        // muted/non-solo/monitor-only source does not suddenly become part
        // of a master fader receipt. Keep local edited-track coverage above,
        // including its conservative coverage of dormant project media.
        let master_ids = daw_engine::export::master_render_dependency_ids(after);
        for t in after.tracks.iter().filter(|t| master_ids.contains(&t.id)) {
            for c in t
                .playback_audio_clips()
                .iter()
                .filter(|c| !c.muted && c.gain > 0.0)
            {
                if !c.file_path.is_empty() {
                    paths.insert(c.file_path.clone());
                }
            }
            if !t.is_frozen() {
                for cfg in t
                    .clap_instrument
                    .iter()
                    .chain(&t.clap_effects)
                    .filter(|cfg| !cfg.bypassed)
                {
                    for name in
                        daw_engine::sample_refs::sample_ref_paths(&cfg.plugin_id, &cfg.state_blob)
                    {
                        if !name.is_empty() {
                            paths.insert(name);
                        }
                    }
                }
            }
        }
        for cfg in after.master_effects.iter().filter(|cfg| !cfg.bypassed) {
            for name in daw_engine::sample_refs::sample_ref_paths(&cfg.plugin_id, &cfg.state_blob) {
                if !name.is_empty() {
                    paths.insert(name);
                }
            }
        }
    }
    let sources = paths
        .into_iter()
        .map(|name| {
            let digest = file_digest(&resolve_receipt_path(&root, &name))?;
            Ok::<_, String>((name, digest))
        })
        .collect::<Result<_, _>>()?;
    Ok(MediaReceipt {
        folder: root,
        sources,
    })
}

fn verify_media_receipt(receipt: &MediaReceipt) -> Result<(), String> {
    for (reference, expected) in &receipt.sources {
        let path = resolve_receipt_path(&receipt.folder, reference);
        if file_digest(&path)? != *expected {
            return Err(
                "Source audio changed since this preview was staged. Run a new dry run to pick up the updated file.".into(),
            );
        }
    }
    Ok(())
}

pub(super) fn stage(
    host: &mut impl LiveHostBackend,
    actions: &[Value],
    sync: EditSync,
    label: String,
    alternative: bool,
    brief: Brief,
    execute: impl FnOnce(
        &mut Project,
        &mut Option<(u64, Option<u64>)>,
        &mut Roles,
    ) -> Result<Value, String>,
) -> Result<Value, String> {
    stage_checked(
        host,
        actions,
        sync,
        label,
        alternative,
        (brief, |_: &Project, _: &Project| Ok(())),
        execute,
    )
}

/// Validate an opt-in invariant on the exact resolved project, before the
/// alternative is installed or any previous preview is displaced.
pub(super) fn stage_checked<E, V>(
    host: &mut impl LiveHostBackend,
    actions: &[Value],
    sync: EditSync,
    label: String,
    alternative: bool,
    (brief, validate): (Brief, V),
    execute: E,
) -> Result<Value, String>
where
    E: FnOnce(&mut Project, &mut Option<(u64, Option<u64>)>, &mut Roles) -> Result<Value, String>,
    V: FnOnce(&Project, &Project) -> Result<(), String>,
{
    // Check before taking the selected preview or changing any receipts.
    if alternative && host.memory().others.len() >= 3 {
        let mut occupied: Vec<_> = host
            .memory()
            .others
            .iter()
            .map(|p| (p.direction(), p.id().to_owned()))
            .collect();
        if let Some(p) = host.batch_preview() {
            occupied.push((p.direction(), p.id().to_owned()));
        }
        occupied.sort_unstable();
        return Err(json!({
            "code":"preview_capacity",
            "message":if host.session_access()["mode"]=="propose_only" {"All four directions are in use. Only the musician can discard one."} else {"All four directions are in use. Ask which one to discard before staging another."},
            "next_read":"get_preview_status","retry_safe":false,
            "occupied":occupied.into_iter().map(|(direction,preview_id)|json!({ "direction":direction,"preview_id":preview_id })).collect::<Vec<_>>()
        }).to_string());
    }
    let before = host.project().clone();
    let mut after = before.clone();
    let mut focus = None;
    let mut roles = Roles::default();
    let mut result = execute(&mut after, &mut focus, &mut roles)?;
    if !daw_core::edit::undoable_change(&before, &after) {
        result["listen_tick"] = Value::Null;
        result["warnings"] = json!([]);
        result["description"] = json!(brief.description);
        result["intent"] = json!(brief.intent);
        result["change_count"] = json!(0);
        result["changes"] = json!([]);
        result["dry_run"] = json!(true);
        result["staged"] = json!(false);
        result["preview_id"] = Value::Null;
        return Ok(result);
    }
    // Show and compare what an accepted preview will really change.
    let news = after.follow_linked_phrases(&before);
    super::add_phrase_news(&mut result, &news);
    after.normalize_derived_state();
    validate(&before, &after)?;
    brief.preserve.check(&before, &after)?;
    if !brief.preserve.empty() {
        result["preserve"] = json!(brief.preserve);
    }
    roles.prune(&after);
    result["remembered_notes"] = json!(roles.len());
    after.edit_budget_error(&before)?;
    let id = crate::generate_session_token().map_err(|e| format!("Cannot create preview: {e}"))?;
    let changes = summary::changes(&before, &after);
    let listen_tick = changes.iter().filter_map(|c| c.listen_tick).min();
    result["listen_tick"] = json!(listen_tick);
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
    if !news.unlinked.is_empty() {
        warnings.extend(news.message());
    }
    result["warnings"] = json!(warnings);
    result["description"] = json!(brief.description);
    result["intent"] = json!(brief.intent);
    if let Some(check) = super::beat_report::preview_check(&before, &after) {
        result["beat_check"] = check;
    }
    classify(&mut result, &brief.policy);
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
    // A valid no-op batch must not erase previously staged directions or
    // occupy a choice slot with an un-applicable preview.
    if changes.is_empty() && !daw_core::edit::undoable_change(&before, &after) {
        result["dry_run"] = json!(true);
        result["staged"] = json!(false);
        result["preview_id"] = Value::Null;
        return Ok(result);
    }
    let media_receipt = capture_changed_media_receipt(&before, &after, host.project_path())?;
    if !alternative {
        host.memory().expire_others();
    }
    if let Some(mut old) = host.batch_preview().take() {
        if alternative {
            let m = host.memory();
            old.grouped = true;
            m.others.push(old);
            m.others.sort_unstable_by_key(|p| p.order);
        } else {
            host.memory().remember(&old, "replaced");
        }
    }
    // Keep surviving letters stable after discard. Only the ID
    // authorizes a commit, since a new proposal may reuse a vacant letter.
    let others = &host.memory().others;
    let grouped = !others.is_empty() || !brief.intent.is_empty();
    let direction = ('A'..='D')
        .find(|c| others.iter().all(|p| p.direction != *c))
        .expect("at most three retained alternatives");
    result["direction"] = json!(direction);
    let order = host.memory().next_order;
    host.memory().next_order += 1;
    *host.batch_preview() = Some(BatchPreview {
        policy: brief.policy,
        preserve: brief.preserve,
        outdated_parts: false,
        roles,
        combined_range: None,
        locked_parent: None,
        order,
        direction,
        grouped,
        listen_tick,
        changes,
        description: brief.description,
        intent: brief.intent,
        original_proposal: None,
        warnings,
        skipped,
        media_receipt,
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
    let preview = find(host, id).ok_or_else(stale)?;
    if id != preview.id || actions != preview.actions {
        return Err(stale());
    }
    accept_preview(host, id)
}

/// Desktop approval is tied to the ID that was visible when clicked.
/// Added to every applied preview's result.
pub const APPLIED_NEXT: &str = "Applied. For a prior analysis_job, recheck the same job_id on this revision. If permitted, bounce_and_analyze this version: it runs beat_report on the notes and measures the loudness. Review musical advisories in context and bounce again after any later change.";

pub fn accept_preview(host: &mut impl LiveHostBackend, id: &str) -> Result<Value, String> {
    accept_reviewed_preview(host, id, &[])
}

pub fn accept_reviewed_preview(
    host: &mut impl LiveHostBackend,
    id: &str,
    reviewed: &[String],
) -> Result<Value, String> {
    let (required, receipt) = {
        let p = find(host, id).ok_or_else(stale)?;
        p.preserve.check(&p.before, &p.after)?;
        (p.required_overrides(), p.media_receipt.clone())
    };
    if required != reviewed {
        return Err(format!(
            "Review new musical advisories with the user. To override after approval, supply override_codes exactly {required:?} for this preview."
        ));
    }
    host.prepare_preview()?;
    host.check_preview_apply(id)?;
    verify_media_receipt(&receipt)?;
    select_preview(host, id)?;
    let revision = host.edit_revision();
    let mut preview = host.batch_preview().take().ok_or_else(stale)?;
    preview.result["overridden_codes"] = json!(reviewed);
    let label = preview.label.clone();
    let receipt = (preview.id.clone(), label.clone());
    let result = host.mutate_project(
        preview.sync,
        &label,
        Box::new(move |project, focus| {
            if !preview.is_current(revision, project) {
                return Err(stale());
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
    pub analysis: crate::analysis::jobs::Jobs,
    pub(super) design: Option<super::sound_design::Task>,
    pub(super) midi_export: Option<super::interchange::Export>,
    pub(crate) journal_scope: Option<crate::journal::Scope>,
    pub(super) sample_paths: std::collections::VecDeque<String>,
    pub(super) context: std::collections::VecDeque<super::context::Snapshot>,
    next_order: u64,
    others: Vec<BatchPreview>,
    history: std::collections::VecDeque<(String, String, &'static str)>,
}

impl SessionMemory {
    /// A Save As changes the saved file's scope even when the open document
    /// and history are unchanged. Tokens must not revive after A → B → A.
    pub fn invalidate_file_scope(&mut self, active: &mut Option<BatchPreview>) {
        self.analysis = Default::default();
        self.design = None;
        self.journal_scope = None;
        self.midi_export = None;
        self.context.clear();
        if let Some(preview) = active.take() {
            self.remember(&preview, "replaced");
        }
        self.expire_others();
    }

    /// Sync auto-followed Record Arm flags across retained pending alternatives.
    pub fn sync_followed_arming(&mut self, live: &Project) {
        self.analysis.sync_followed_arming(live);
        for p in &mut self.others {
            p.sync_followed_arming(live);
        }
    }

    /// Drops the tokens and cursors a client was given. Proposals stay: they
    /// wait for the musician, not for the client that made them.
    pub fn forget_client(&mut self) {
        self.design = None;
        self.journal_scope = None;
        self.midi_export = None;
        self.context.clear();
        self.sample_paths.clear();
    }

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
    /// Selecting a proposal swaps the active slot. Keep the display in letter order.
    pub fn directions<'a>(&'a self, active: &'a BatchPreview) -> Vec<&'a BatchPreview> {
        let mut all: Vec<_> = self.others.iter().chain(std::iter::once(active)).collect();
        all.sort_unstable_by_key(|p| p.direction);
        all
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
    let i = others.iter().position(|p| p.id == id).ok_or_else(stale)?;
    let p = others.remove(i);
    if let Some(old) = host.batch_preview().replace(p) {
        host.memory().others.push(old);
    }
    Ok(())
}
pub fn discard_preview(host: &mut impl LiveHostBackend, id: &str) -> Result<(), String> {
    select_preview(host, id)?;
    let p = host.batch_preview().take().ok_or_else(stale)?;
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
    let selected = host.batch_preview().as_ref().map(|p| p.id.clone());
    let describe = |p: &BatchPreview| {
        json!({
            "beat_check":p.beat_check(),"musical_review_policy":p.result["musical_review_policy"],
            "preview_id":p.id, "label":p.label, "description":p.description, "intent":p.intent,
            "direction":p.direction, "listen_tick":p.listen_tick, "selected":selected.as_deref()==Some(p.id()),
            "status":if p.is_current(rev,&project){"pending"}else{"stale"},
            "preserve":(!p.preserve.empty()).then_some(&p.preserve),"parent_preview_id":p.result.get("parent_preview_id"),"revision_delta":p.result.get("revision_delta"),
            "refinement":p.result.get("refinement"),"combined_from":p.result.get("combined_from"),"combined_range":p.combined_range,
            "outdated_parts":p.outdated_parts,"remembered_notes":p.roles.len(),"change_count":p.changes.len()
        })
    };
    if args.contains_key("preview_id") {
        let id = required_id(args)?;
        if let Some(p) = find(host, id) {
            let mut row = describe(p);
            row["warnings"] = json!(p.warnings);
            let (offset, limit) = page_args(args, 32, 128);
            if let Some(track) = args.get("role_track").and_then(Value::as_u64) {
                let range = if let Some(v) = args.get("role_range") {
                    serde_json::from_value::<[u64; 2]>(v.clone())
                        .map_err(|_| "role_range needs two ticks")?
                } else {
                    p.combined_range.unwrap_or([0, u64::MAX])
                };
                if range[0] >= range[1] {
                    return Err("Invalid role_range".into());
                }
                row["roles"] = p.role_page(track, range, offset, limit)?;
            }
            row["changes"] = json!(
                p.changes
                    .iter()
                    .skip(offset)
                    .take(limit)
                    .collect::<Vec<_>>()
            );
            if let Some(check) = host.preview_verification(id) {
                row["verification"] = check;
            }
            return Ok(row);
        }
        let (_, label, state) = host
            .memory()
            .history
            .iter()
            .find(|r| r.0 == id)
            .ok_or_else(stale)?;
        return Ok(json!({"preview_id":id,"label":label,"status":state}));
    }
    let mut pending: Vec<_> = host.batch_preview().iter().map(describe).collect();
    pending.extend(host.memory().others.iter().map(describe));
    pending.sort_by(|a, b| a["direction"].as_str().cmp(&b["direction"].as_str()));
    for row in &mut pending {
        if let Some(id) = row["preview_id"].as_str()
            && let Some(check) = host.preview_verification(id)
        {
            row["verification"] = check;
        }
    }
    Ok(json!({"previews":pending,"selected_preview_id":selected}))
}

/// Prepared off-thread. A repair always gets a fresh approval ID and fresh
/// change list. Replaying the original batch must never commit a repair.
pub struct DirectionRepair {
    remap: Option<NoteRemap>,
    id: String,
    project: Project,
    description: String,
    changes: Vec<PreviewChange>,
    result: Value,
}

impl DirectionRepair {
    pub fn with_remap(mut self, map: NoteRemap) -> Self {
        self.remap = Some(map);
        self
    }

    pub fn new(before: &Project, project: Project, description: String) -> Result<Self, String> {
        let id = crate::generate_session_token().map_err(|e| e.to_string())?;
        let changes = summary::changes(before, &project);
        let mut result = json!({"ok":true,"repaired":true,"description":description,
            "changes":changes.iter().take(MAX_BATCH_ACTIONS).collect::<Vec<_>>(),
            "change_count":changes.len(),"listen_tick":changes.iter().filter_map(|c|c.listen_tick).min()});
        if let Some(check) = super::beat_report::preview_check(before, &project) {
            result["beat_check"] = check;
        }
        Ok(Self {
            remap: None,
            id,
            project,
            description,
            changes,
            result,
        })
    }
}

impl SessionMemory {
    pub fn install_repair(
        &mut self,
        active: &mut BatchPreview,
        old: &str,
        repair: DirectionRepair,
    ) -> Result<String, String> {
        let p = if active.id == old {
            active
        } else {
            self.others
                .iter_mut()
                .find(|p| p.id == old)
                .ok_or_else(stale)?
        };
        p.preserve.check(&p.before, &repair.project)?;
        let receipt = (p.id.clone(), p.label.clone());
        p.id = repair.id;
        p.original_proposal.get_or_insert_with(|| p.after.clone());
        if let Some(remap) = repair.remap {
            p.roles = remap.transfer(&p.roles);
        }
        p.after = repair.project;
        p.roles.prune(&p.after);
        p.description = repair.description;
        if !p.label.ends_with(" (repaired)") {
            p.label.push_str(" (repaired)");
        }
        p.changes = repair.changes;
        p.listen_tick = p.changes.iter().filter_map(|c| c.listen_tick).min();
        p.result = repair.result;
        p.result["parent_preview_id"] = json!(old);
        if !p.preserve.empty() {
            p.result["preserve"] = json!(p.preserve);
        }
        classify(&mut p.result, &p.policy);
        p.result["direction"] = json!(p.direction);
        p.result["remembered_notes"] = json!(p.roles.len());
        p.actions.clear();
        p.skipped.clear();
        p.warnings.clear();
        p.focus = None;
        p.sync = EditSync::SEQUENCE | EditSync::AUDIO;
        let id = p.id.clone();
        self.record(receipt.0, receipt.1, "repaired");
        Ok(id)
    }
}
