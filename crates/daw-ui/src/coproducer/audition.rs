//! Render the original and up to four staged directions offline. Never swap the live project.
mod cache;
pub(super) mod media;
pub(super) use cache::Cache;
mod combine;
mod critique;
mod parts;
mod performance;
mod protection;
mod refine;
use super::*;
use crate::plugin_worker::{McpBounce, mcp_bounce_controlled};
use daw_core::Command;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

const RATE: u32 = daw_engine::export::COMPARISON_SAMPLE_RATE;
const MAX_SECS: u32 = daw_engine::export::MAX_COMPARISON_SECS;
const MAX_FRAMES: usize = daw_engine::export::MAX_COMPARISON_FRAMES as usize;
struct RenderedVersion {
    review: critique::Review,
    raw: Arc<DecodedAudio>,
    matched: Arc<DecodedAudio>,
    mix: Value,
    gain_db: f64,
    blocked: Option<String>,
    repair: Option<daw_mcp::tools::DirectionRepair>,
    replaced_id: Option<String>,
}

struct Comparison {
    media: Arc<media::Media>,
    render_stats: Value,
    // Index zero is always the original. Directions follow in letter order.
    versions: Vec<RenderedVersion>,
    metric: &'static str,
    protected: bool,
}

pub(super) struct Audition {
    refine: refine::State,
    parts: Option<parts::Parts>,
    ids: Vec<String>,
    compare_all: bool,
    cancel: Arc<AtomicBool>,
    rx: mpsc::Receiver<Result<Comparison, String>>,
    result: Option<Result<Comparison, String>>,
    pub(super) matched: bool,
    range: [u64; 2],
}
impl Drop for Audition {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed)
    }
}

pub(super) fn attenuate(audio: &Arc<DecodedAudio>, db: f64) -> Arc<DecodedAudio> {
    if db >= 0. {
        return Arc::clone(audio);
    }
    let gain = 10f32.powf(db as f32 / 20.);
    let scale = |x: &[f32]| x.iter().map(|s| s * gain).collect();
    Arc::new(DecodedAudio::from_channels(
        audio.sample_rate,
        scale(audio.left_slice()),
        scale(audio.right_slice()),
        Vec::new(),
    ))
}
pub(super) type Renderer = fn(McpBounce, &AtomicBool) -> Result<Value, String>;
pub(super) fn offline(job: McpBounce, cancel: &AtomicBool) -> Result<Value, String> {
    if job.args.contains_key("capture_frames") {
        return crate::plugin_worker::comparison_bounce(job, cancel);
    }
    mcp_bounce_controlled(job, Some(cancel))
}

// Keep concurrent native instances bounded, even on high-core machines.
// A cache hit needs no process and should not contend for the same LRU.
fn worker_limit(projects: &[Project]) -> usize {
    if projects.iter().all(cache::reproducible) {
        1
    } else {
        std::thread::available_parallelism().map_or(1, |n| n.get().saturating_sub(1).clamp(1, 3))
    }
}

fn ordered<I: Sync, T: Send>(
    indices: &[I],
    work: impl Fn(&I) -> Result<T, String> + Sync,
) -> Result<Vec<T>, String> {
    if indices.len() <= 1 {
        return indices.iter().map(work).collect();
    }
    std::thread::scope(|scope| {
        let handles = indices
            .iter()
            .map(|i| {
                let work = &work;
                std::thread::Builder::new()
                    .name("comparison-bounce".into())
                    .spawn_scoped(scope, move || work(i))
                    .map_err(|e| e.to_string())
            })
            .collect::<Result<Vec<_>, _>>()?;
        handles
            .into_iter()
            .map(|h| h.join().map_err(|_| "Comparison worker stopped.")?)
            .collect()
    })
}

fn render_comparison(
    mut projects: Vec<Project>,
    briefs: Option<Vec<critique::Brief>>,
    origin: Option<PathBuf>,
    range: [u64; 2],
    cancel: &AtomicBool,
    cache: Option<Cache>,
    worker: impl Fn(McpBounce, &AtomicBool) -> Result<Value, String> + Sync,
) -> Result<Comparison, String> {
    let start = std::time::Instant::now();
    let run = cache::Run::new(cache);
    let render = |job, cancel: &AtomicBool| run.bounce(job, cancel, &worker);
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let media = Arc::new(media::Media::capture(
        projects.iter().chain(
            briefs
                .iter()
                .flatten()
                .filter_map(|b| b.locked_parent.as_ref().map(|(p, _)| p)),
        ),
        origin.as_deref(),
        cancel,
    )?);
    let protected = briefs.is_some();
    let mut blocked = if let Some(briefs) = &briefs {
        protection::verify(
            &mut projects,
            briefs,
            range,
            origin.clone(),
            dir.path(),
            cancel,
            &render,
        )?
    } else {
        (0..projects.len())
            .map(|_| protection::Verdict::default())
            .collect()
    };
    let phrases: Vec<_> = projects
        .iter()
        .map(|p| critique::Phrase::read(p, range))
        .collect();
    // An ordinary A/B audition, an out-of-song selection, or a rejected
    // candidate without a guard render still needs a separate playback WAV.
    let missing: Vec<_> = blocked
        .iter()
        .enumerate()
        .filter_map(|(i, v)| v.captured.is_none().then_some(i))
        .collect();
    for chunk in missing.chunks(worker_limit(&projects)) {
        let batch = ordered(chunk, |&i| {
            let mut project = projects[i].clone();
            if cancel.load(Ordering::Relaxed) {
                return Err("Audition cancelled".into());
            }
            let path = dir.path().join(format!("{i}.wav"));
            let args = json!({"output_path":path,"range":"loop","format":"float32","sample_rate":RATE,"tail_secs":0.0,"analyze_tracks":false});
            project.transport.loop_region = daw_core::LoopRegion {
                enabled: true,
                start_tick: range[0],
                end_tick: range[1],
            };
            let report = render(
                McpBounce {
                    project,
                    origin: origin.clone(),
                    args: args.as_object().unwrap().clone(),
                },
                cancel,
            )?;
            if report["partial"] == true || report["latency_capped"] == true {
                return Err("Incomplete preview. Check missing media and plug-in latency.".into());
            }
            let audio = daw_engine::audio_file::decode_audio_file_limited(&path, MAX_FRAMES)
                .map_err(|e| e.to_string())?;
            Ok((audio, report["mix"].clone()))
        })?;
        for (&i, pair) in chunk.iter().zip(batch) {
            blocked[i].captured = Some(pair);
        }
    }
    // No further render or media read takes place after this receipt check.
    media.recheck(cancel)?;
    let (sources, reports): (Vec<_>, Vec<_>) = blocked
        .iter_mut()
        .map(|v| {
            v.captured
                .take()
                .expect("every version has a playback render")
        })
        .unzip();
    // A blank project or a silent breakdown must not prevent matching the
    // audible options. Never amplify a source or match to the noise floor.
    let audible = |r: &Value| r["rms_dbfs"].as_f64().is_some_and(|x| x > -90.);
    let metric = if reports
        .iter()
        .filter(|r| audible(r))
        .all(|r| r["integrated_lufs"].is_number())
    {
        "integrated_lufs"
    } else {
        "rms_dbfs"
    };
    let levels: Vec<_> = reports
        .iter()
        .map(|r| r[metric].as_f64().filter(|x| *x > -90.))
        .collect();
    let target = levels.iter().flatten().copied().reduce(f64::min);
    let mut versions: Vec<_> = sources
        .into_iter()
        .zip(reports)
        .zip(levels)
        .zip(blocked)
        .map(|(((raw, mix), level), blocked)| {
            let gain_db = match (target, level) {
                (Some(t), Some(x)) => t - x,
                _ => 0.,
            };
            RenderedVersion {
                review: critique::Review {
                    intent: blocked.intent,
                    // Headroom applies to ordinary and grouped auditions alike.
                    notes: (mix["true_peak_over"] == true)
                        .then(|| "Inter-sample peak exceeds 0 dBTP. Lower the output and verify a fresh bounce.".to_owned())
                        .into_iter()
                        .collect(),
                    ..Default::default()
                },
                matched: attenuate(&raw, gain_db),
                raw,
                mix,
                gain_db,
                blocked: blocked.blocked,
                repair: blocked.repair,
                replaced_id: None,
            }
        })
        .collect();
    for v in &mut versions {
        performance::measure(v);
        v.mix["texture"] = daw_mcp::analysis::comparison::texture(&v.raw);
    }
    critique::review(&mut versions, &phrases, briefs.as_deref(), &projects, range);
    Ok(Comparison {
        render_stats: run.stats(start),
        versions,
        metric,
        protected,
        media,
    })
}

// Default reviews follow the exact active loop (including pickups and short loops).
// Explicit bar choices intentionally override that boundary.
fn listen_window(
    meter: &daw_core::SignatureMap,
    lr: daw_core::LoopRegion,
    cue: u64,
    explicit_start: Option<u64>,
    bars: Option<i64>,
) -> [u64; 2] {
    let start = explicit_start.unwrap_or_else(|| {
        if lr.enabled {
            lr.start_tick
        } else {
            meter.bar_tick(meter.bar_index(cue))
        }
    });
    let end = meter.shift_bars(start, bars.unwrap_or(2));
    [
        start,
        if lr.enabled && explicit_start.is_none() && bars.is_none() {
            end.min(lr.end_tick)
        } else {
            end
        },
    ]
}

/// Only an explicit musician selection may override the default range. If a
/// listen already exists, that exact interval wins over the editable bar fields.
fn dock_prepare_window(
    args: &mut Value,
    locked: bool,
    custom: Option<(u64, u64)>,
    heard: Option<[u64; 2]>,
) -> Option<[u64; 2]> {
    if args["action"] != "prepare" {
        return None;
    }
    if heard.is_none()
        && !locked
        && let Some((bar, bars)) = custom
    {
        args["start"] = json!({"bar":bar});
        args["bars"] = json!(bars);
    }
    heard
}

fn musical_range(project: &Project, [start, end]: [u64; 2]) -> Value {
    let meter = project.signature_map();
    json!({
        "start":daw_mcp::music::format_bar_beat_sixteenth(start,&meter),
        "end_exclusive":daw_mcp::music::format_bar_beat_sixteenth(end,&meter),
        "first_bar":meter.bar_index(start)+1,
        "last_bar":meter.bar_index(end.saturating_sub(1))+1,
    })
}

impl Audition {
    /// Real pending render work, not time elapsed since the last client request.
    pub(super) fn background_task(&self) -> Option<&'static str> {
        if self.refine.pending.is_some() {
            Some("Verifying a revision")
        } else if self.result.is_none() {
            Some("Rendering an audio comparison")
        } else if self.parts.as_ref().is_some_and(parts::Parts::is_rendering) {
            Some("Rendering isolated parts")
        } else {
            None
        }
    }

    fn index(&self, id: &str) -> Option<usize> {
        self.ids.iter().position(|v| v == id).map(|i| i + 1)
    }
}

#[derive(serde::Serialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub(super) enum Verification {
    Unchecked,
    Required,
    Checking,
    Verified,
    Blocked { reason: String },
}

impl DawApp {
    pub(super) fn verification(
        &self,
        preview: &daw_mcp::tools::BatchPreview,
        current: bool,
    ) -> Verification {
        if !current {
            return Verification::Blocked {
                reason: "Song changed. Request a fresh preview.".into(),
            };
        }
        let id = preview.id();
        let comparison = self
            .coproducer
            .audition
            .as_ref()
            .filter(|a| a.index(id).is_some());
        if preview.grouped() {
            match comparison {
                None if !preview.outdated_parts()
                    && !self
                        .coproducer
                        .reviewed_media
                        .get(id)
                        .is_some_and(|m| m.stale()) =>
                {
                    return Verification::Required;
                }
                Some(a)
                    if a.result.is_none()
                        || (a.refine.pending.is_some() && a.refine.report["parent_id"] == id) =>
                {
                    return Verification::Checking;
                }
                _ => {}
            }
        }
        match self.check_direction(id) {
            Err(reason) => Verification::Blocked { reason },
            Ok(()) if preview.grouped() => Verification::Verified,
            Ok(()) => Verification::Unchecked,
        }
    }

    pub(super) fn verification_status(&self, id: &str) -> Option<Value> {
        let preview = self
            .coproducer
            .preview
            .iter()
            .chain(self.coproducer.memory.alternatives())
            .find(|p| p.id() == id)?;
        let current = preview.is_current(
            (self.doc.generation, self.edits.history().revision()),
            &self.project,
        );
        let mut status = json!(self.verification(preview, current));
        status["required"] = json!(preview.grouped());
        if let Some(a) = self
            .coproducer
            .audition
            .as_ref()
            .filter(|a| a.index(id).is_some())
        {
            status["range"] = json!(a.range);
            status["musical_range"] = musical_range(&self.project, a.range);
        }
        Some(status)
    }

    pub(super) fn poll_reviewed_reloads(&mut self) {
        if self.media_loader.is_loading() {
            return;
        }
        self.coproducer.refresh_in_flight = false;
        if self.coproducer.refresh_paths.is_empty()
            || self.coproducer_mutation_guard().is_err()
            || self.transport.playing_target(&self.project.transport)
        {
            return;
        }
        if let Some(path) = self.coproducer.refresh_paths.pop_first() {
            self.audio_cache.invalidate_source(&path);
            // Existing restore-in-place path refreshes decoded clips, stretched
            // audio and mounted sampler/SoundFont state. It adds no edit step.
            self.relink_audio(path.clone(), path);
            self.coproducer.refresh_in_flight = true;
        }
    }
    pub(super) fn listening_excerpt(
        &mut self,
        args: &Value,
        ui_time: f64,
    ) -> Result<Arc<daw_mcp::analysis::listening::Excerpt>, String> {
        if let Some(id) = args["preview_id"].as_str() {
            if args.get("job_id").is_some() || args.get("track").is_some() {
                return Err("Choose one preview or job".into());
            }
            self.poll_audition();
            self.check_direction(id)?;
            let a = self
                .coproducer
                .audition
                .as_ref()
                .ok_or("Prepare the preview first")?;
            let direction = a.index(id).ok_or("Preview expired")?;
            let i = match args["version"].as_str() {
                Some("original") => 0,
                Some("proposed") => direction,
                _ => return Err("Specify original or proposed".into()),
            };
            let audio = a
                .result
                .as_ref()
                .ok_or("Wait for the comparison")?
                .as_ref()
                .map_err(Clone::clone)?;
            // Native-only comparisons can have no external media. Otherwise
            // require the exact receipt just verified by the RPC worker.
            if audio.media.stale()
                || (!audio.media.is_empty()
                    && !self
                        .coproducer
                        .checked_media
                        .as_ref()
                        .is_some_and(|m| Arc::ptr_eq(m, &audio.media)))
            {
                return Err(media::STALE.into());
            }
            return daw_mcp::analysis::listening::Excerpt::capture(&audio.versions[i].matched)
                .map(Arc::new);
        }
        let id = args["job_id"].as_str().ok_or("Supply job_id")?;
        daw_mcp::analysis::jobs::excerpt(
            &mut DawAppMcpAdapter { app: self, ui_time },
            id,
            args["track"].as_u64(),
        )
    }

    pub(super) fn check_direction(&self, id: &str) -> Result<(), String> {
        let state = &self.coproducer;
        let preview = state
            .preview
            .iter()
            .chain(state.memory.alternatives())
            .find(|p| p.id() == id)
            .ok_or("Preview unavailable")?;
        if preview.outdated_parts() {
            return Err(parts::OUTDATED.into());
        }
        if state.reviewed_media.get(id).is_some_and(|m| m.stale()) {
            return Err(media::STALE.into());
        }
        if !state.refresh_paths.is_empty() || state.refresh_in_flight {
            return Err("Wait for the updated source audio to finish loading.".into());
        }
        if !preview.grouped() {
            return Ok(());
        }
        let missing = "Compare the selected bars before applying this direction.";
        let a = state.audition.as_ref().ok_or(missing)?;
        if a.refine.pending.is_some() && a.refine.report["parent_id"] == id {
            return Err("Wait for the revision check before applying.".into());
        }
        let i = a.index(id).ok_or(missing)?;
        let audio = a
            .result
            .as_ref()
            .ok_or("Checking the rest of the song…")?
            .as_ref()
            .map_err(Clone::clone)?;
        if !audio.protected {
            return Err(missing.into());
        }
        if let Some(reason) = &audio.versions[i].blocked {
            return Err(reason.clone());
        }
        Ok(())
    }

    // The browser and take editor use the same voice. Only stop our own audio.
    fn playing_direction(&self) -> Option<usize> {
        let a = self.coproducer.audition.as_ref()?;
        if let Some(parts) = &a.parts
            && parts.playing(&self.audio.preview_voice).is_some()
        {
            return a.index(&parts.id);
        }
        let audio = self
            .coproducer
            .audition
            .as_ref()?
            .result
            .as_ref()?
            .as_ref()
            .ok()?;
        audio.versions.iter().position(|v| {
            self.audio.preview_voice.ptr_eq(&Arc::downgrade(&v.raw))
                || self.audio.preview_voice.ptr_eq(&Arc::downgrade(&v.matched))
        })
    }

    pub(super) fn cancel_audition(&mut self) {
        if self.playing_direction().is_some() {
            self.send_command(Command::PreviewAudio(None));
        }
        self.coproducer.audition = None;
    }
    pub(super) fn poll_audition(&mut self) {
        let playing = self.playing_direction();
        let Some(a) = &mut self.coproducer.audition else {
            return;
        };
        let Some(active) = self.coproducer.preview.as_ref() else {
            self.cancel_audition();
            return;
        };
        let others = self.coproducer.memory.alternatives();
        if self.coproducer.read_only
            || self.recording.timing_locked()
            || self.transport.playing_target(&self.project.transport)
            || a.index(active.id()).is_none()
            || (a.ids.len() > 1 && others.iter().any(|p| a.index(p.id()).is_none()))
            || !active.is_current(
                (self.doc.generation, self.edits.history().revision()),
                &self.project,
            )
        {
            self.cancel_audition();
            return;
        }
        let mut stop = false;
        if a.ids.len() > others.len() + 1 {
            if a.refine.pending.take().is_some() {
                a.refine.report["status"] = json!("failed");
                a.refine.report["reason"] = json!("Directions changed. Refine again.");
            }
            // Discarding one option leaves the others valid. Keep the same
            // gain target, so removing a quiet option cannot raise playback.
            let Some(Ok(audio)) = &mut a.result else {
                self.cancel_audition();
                return;
            };
            for i in (0..a.ids.len()).rev() {
                if a.ids[i] != active.id() && !others.iter().any(|p| p.id() == a.ids[i]) {
                    stop |= playing == Some(i + 1);
                    if a.parts.as_ref().is_some_and(|p| p.id == a.ids[i]) {
                        a.parts = None;
                    }
                    a.ids.remove(i);
                    let removed = audio.versions.remove(i + 1).review.letter;
                    for v in &mut audio.versions {
                        v.review.peers.retain(|(letter, _)| *letter != removed);
                    }
                }
            }
        }
        if a.result.is_none() {
            a.result = match a.rx.try_recv() {
                Ok(Ok(mut audio)) => {
                    let Some(active) = self.coproducer.preview.as_mut() else {
                        return;
                    };
                    for (id, v) in a.ids.iter_mut().zip(audio.versions.iter_mut().skip(1)) {
                        if let Some(repair) = v.repair.take() {
                            match self.coproducer.memory.install_repair(active, id, repair) {
                                Ok(new) => v.replaced_id = Some(std::mem::replace(id, new)),
                                Err(e) => {
                                    a.result = Some(Err(plain_text(&e)));
                                    return;
                                }
                            }
                        }
                    }
                    Some(Ok(audio))
                }
                Ok(Err(e)) => Some(Err(e)),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(_) => Some(Err("Audition worker stopped".into())),
            };
        }
        if let Some(active) = self.coproducer.preview.as_mut()
            && a.poll_revision(active, &mut self.coproducer.memory)
        {
            stop |= playing.is_some();
        }
        if let Some(parts) = &mut a.parts {
            parts.poll();
        }
        if let Some(Ok(audio)) = &mut a.result {
            // Keep receipts on ordinary (non-grouped) previews too. Stopping
            // playback or closing the comparison must not bypass Apply checks.
            self.coproducer.reviewed_media.retain(|id, _| {
                self.coproducer
                    .preview
                    .iter()
                    .chain(self.coproducer.memory.alternatives())
                    .any(|p| p.id() == id)
            });
            if !audio.media.is_empty() {
                for id in &a.ids {
                    if self
                        .coproducer
                        .reviewed_media
                        .get(id)
                        .is_some_and(|m| Arc::ptr_eq(m, &audio.media))
                    {
                        continue;
                    }
                    if let Some(previous) = self
                        .coproducer
                        .reviewed_media
                        .insert(id.clone(), audio.media.clone())
                    {
                        self.coproducer
                            .refresh_paths
                            .extend(audio.media.changed_since(&previous).cloned());
                    }
                }
            }
            for p in self
                .coproducer
                .preview
                .iter()
                .chain(self.coproducer.memory.alternatives())
            {
                if p.outdated_parts()
                    && let Some(i) = a.ids.iter().position(|id| id == p.id())
                {
                    audio.versions[i + 1].blocked = Some(parts::OUTDATED.into());
                }
            }
        }
        if stop {
            self.send_command(Command::PreviewAudio(None));
        }
    }
    pub(super) fn audition(&mut self, ctx: &egui::Context, args: &Value) -> Result<Value, String> {
        self.audition_with(ctx, args, offline)
    }

    pub(super) fn audition_with(
        &mut self,
        ctx: &egui::Context,
        args: &Value,
        render: fn(McpBounce, &AtomicBool) -> Result<Value, String>,
    ) -> Result<Value, String> {
        self.audition_in_window(ctx, args, render, None)
    }

    // The dock can upgrade a quick listen to protected verification. Reuse the
    // precise interval that the musician heard, not a reconstructed bar count.
    fn audition_in_window(
        &mut self,
        ctx: &egui::Context,
        args: &Value,
        render: Renderer,
        heard_window: Option<[u64; 2]>,
    ) -> Result<Value, String> {
        let id = args["preview_id"].as_str().ok_or("preview_id required")?;
        let action = args["action"].as_str().ok_or("action required")?;
        self.poll_audition();
        if self
            .coproducer
            .audition
            .as_ref()
            .is_some_and(|a| a.refine.pending.is_some())
            && matches!(action, "refine" | "correct" | "prepare")
        {
            return Err("A refinement is being verified. Wait or stop the comparison.".into());
        }
        if action == "refine" {
            return self.refine_with(ctx, args, render);
        }
        if matches!(action, "parts" | "correct") {
            return self.review_parts(ctx, args, render);
        }
        if action == "prepare" {
            self.coproducer_mutation_guard()?;
            if self.transport.playing_target(&self.project.transport) {
                return Err("Pause playback before preparing a comparison".into());
            }
            let ui_time = self.last_ui_time;
            let mut adapter = DawAppMcpAdapter { app: self, ui_time };
            adapter.prepare_preview()?;
            let active = self
                .coproducer
                .preview
                .as_ref()
                .ok_or("No preview available")?;
            let mut directions = self.coproducer.memory.directions(active);
            let preview = directions
                .iter()
                .copied()
                .find(|p| p.id() == id)
                .ok_or("Preview unavailable. Request a new dry run.")?;
            if args["compare_all"] != true {
                directions.retain(|p| p.id() == id);
            }
            let revision = (self.doc.generation, self.edits.history().revision());
            if directions
                .iter()
                .any(|p| !p.is_current(revision, &self.project))
            {
                return Err("Song changed. Discard stale directions and preview again.".into());
            }
            let ids: Vec<_> = directions.iter().map(|p| p.id().to_owned()).collect();
            let a = preview.projects().0;
            let meter = a.signature_map();
            let explicit_start = args
                .get("start")
                .map(|v| daw_mcp::music::parse_position(v, &meter))
                .transpose()?;
            let bars = args
                .get("bars")
                .map(|v| {
                    v.as_i64()
                        .filter(|x| (1..=8).contains(x))
                        .ok_or("Choose 1 to 8 bars")
                })
                .transpose()?;
            let cue = directions
                .iter()
                .filter_map(|p| p.listen_tick())
                .min()
                .unwrap_or(self.transport.playhead_tick);
            let [start, end] = heard_window.unwrap_or_else(|| {
                listen_window(&meter, a.transport.loop_region, cue, explicit_start, bars)
            });
            let locked = directions.iter().find_map(|p| p.combined_range()).or(self
                .coproducer
                .trial
                .as_ref()
                .map(|t| t.range));
            let [start, end] = if let Some(range) = locked {
                if (heard_window.is_some() || explicit_start.is_some() || bars.is_some())
                    && [start, end] != range
                {
                    return Err(
                        "This comparison uses a fixed range. Discard it to change bars.".into(),
                    );
                }
                range
            } else {
                [start, end]
            };
            let versions = std::iter::once(a).chain(directions.iter().map(|p| p.projects().1));
            for p in versions.clone() {
                let tempo = p.tempo_map();
                let frames = tempo
                    .tick_to_sample(end, RATE)
                    .saturating_sub(tempo.tick_to_sample(start, RATE));
                if frames == 0 || frames > MAX_FRAMES as u64 {
                    return Err(format!("Choose a range of up to {} minutes", MAX_SECS / 60));
                }
            }
            let range = [start, end];
            let compare_all = args["compare_all"] == true;
            let briefs = (preview.grouped() || compare_all).then(|| {
                directions
                    .iter()
                    .map(|p| critique::Brief {
                        focus: p.part_feedback().cloned(),
                        combination: p.combined_range().is_some(),
                        locked_parent: p.locked_parent().cloned(),
                        // Locked ranges include local trials. A client in
                        // Propose only must also leave every existing ID intact.
                        // Keep a verified performance revision exact even when
                        // the musician later compares a different bar range.
                        exact: locked.is_some()
                            || p.locked_parent().is_some()
                            || self.coproducer.propose_only,
                        letter: p.direction(),
                        goals: p.intent().to_vec(),
                        preserve: p.preserve().clone(),
                        proposal: p.original_proposal().clone(),
                    })
                    .collect()
            });
            let projects = versions.cloned().collect();
            let origin = self.doc.path.clone();
            let (tx, rx) = mpsc::channel();
            let cancel = Arc::new(AtomicBool::new(false));
            let flag = Arc::clone(&cancel);
            let cache = self.coproducer.render_cache.for_worker(render);
            let wake = ctx.clone();
            std::thread::Builder::new()
                .name("coproducer-audition".into())
                .spawn(move || {
                    let result =
                        render_comparison(projects, briefs, origin, range, &flag, cache, render);
                    let _ = tx.send(result);
                    wake.request_repaint();
                })
                .map_err(|e| e.to_string())?;
            // In a group, the required request ID only identifies the set.
            if compare_all {
                // A full-song range check must also gate Apply while the single
                // candidate is rendering, after cancellation, or on failure.
                // All retained alternatives have already been marked grouped.
                if let Some(active) = &mut self.coproducer.preview {
                    active.require_comparison();
                }
            } else {
                daw_mcp::tools::select_preview(&mut DawAppMcpAdapter { app: self, ui_time }, id)?;
            }
            self.cancel_audition();
            self.coproducer.audition = Some(Audition {
                refine: Default::default(),
                parts: None,
                ids: ids.clone(),
                compare_all,
                rx,
                cancel,
                result: None,
                matched: args["matched"].as_bool().unwrap_or(true),
                range,
            });
            self.coproducer.panel_open = true;
            return Ok(
                json!({"status":"rendering","range":range,"musical_range":musical_range(&self.project,range),"preview_ids":ids}),
            );
        }
        let a = self
            .coproducer
            .audition
            .as_ref()
            .ok_or("Prepare this preview first")?;
        // A client may still be polling with the original ID. Never allow
        // playback or approval via a superseded ID.
        let selected = a
            .index(id)
            .or_else(|| {
                if action != "status" {
                    return None;
                }
                if a.refine.report["parent_id"] == id {
                    return a.index(a.refine.report["preview_id"].as_str()?);
                }
                a.result
                    .as_ref()?
                    .as_ref()
                    .ok()?
                    .versions
                    .iter()
                    .position(|v| v.replaced_id.as_deref() == Some(id))
            })
            .ok_or("Prepare this preview first")?;
        if action == "stop_playback" {
            if self.playing_direction().is_some() {
                self.send_command(Command::PreviewAudio(None));
            }
            return Ok(json!({"status":"playback_stopped","comparison_retained":true}));
        }
        if action == "stop" {
            self.cancel_audition();
            return Ok(json!({"status":"stopped"}));
        }
        if action == "status" {
            if !self.coproducer.refresh_paths.is_empty() || self.coproducer.refresh_in_flight {
                return Ok(
                    json!({"status":"rendering","reason":"Reloading changed source audio","range":a.range,"preview_ids":a.ids}),
                );
            }
            if a.refine.pending.is_some() && a.refine.report["parent_id"] == id {
                return Ok(
                    json!({"status":"rendering","refinement":a.refine.report,"range":a.range,"preview_ids":a.ids}),
                );
            }
            return Ok(match &a.result {
                None => {
                    json!({"status":"rendering","range":a.range,"musical_range":musical_range(&self.project,a.range),"preview_ids":a.ids})
                }
                Some(Ok(audio)) => {
                    let active = self.coproducer.preview.as_ref().ok_or("Preview expired")?;
                    let choices = self.coproducer.memory.directions(active);
                    let directions = a
                        .ids
                        .iter()
                        .enumerate()
                        .map(|(i, id)| {
                            let direction =
                                choices.iter().find(|p| p.id() == id).map(|p| p.direction());
                            json!({
                                "direction":direction,"preview_id":id,
                                "available_tracks":choices.iter().find(|p|p.id()==id).map(|p|p.part_tracks()),
                                "beat_check":choices.iter().find(|p|p.id()==id).and_then(|p|p.beat_check()),
                                "requires_override":choices.iter().find(|p|p.id()==id).map(|p|p.required_overrides()),
                                "outside_range_checked":audio.protected,
                                "replaces_preview_id":audio.versions[i+1].replaced_id,
                                "repair":audio.versions[i+1].replaced_id.as_ref().and_then(|_|choices.iter().find(|p|p.id()==id).map(|p|p.description())),
                                "apply_blocker":audio.versions[i+1].blocked,
                                "critique":audio.versions[i+1].review.feedback(),
                                "musical_changes":audio.versions[i+1].review.changes,
                                "diversity":audio.versions[i+1].review.diversity(),
                                "intent":audio.versions[i+1].review.intent,
                                "before_after":daw_mcp::analysis::comparison::delta(&audio.versions[0].mix,&audio.versions[i+1].mix,[audio.versions[0].gain_db,audio.versions[i+1].gain_db]),
                                "mix":audio.versions[i+1].mix,"gain_db":audio.versions[i+1].gain_db
                            })
                        })
                        .collect::<Vec<_>>();
                    let original = &audio.versions[0];
                    let mut comparison = json!({"original":original.mix,"render_stats":audio.render_stats,
                        "original_silent":original.mix["peak_amplitude"].as_f64().is_some_and(|x|x<1e-5),
                        "original_gain_db":original.gain_db, "match_metric":audio.metric,
                        "directions":directions});
                    // Legacy pair clients expect the original/proposed two-element gain array.
                    if !a.compare_all {
                        let proposed = &audio.versions[selected];
                        comparison["proposed"] = proposed.mix.clone();
                        comparison["gain_db"] = json!([original.gain_db, proposed.gain_db]);
                    }
                    json!({"status":"ready","range":a.range,"musical_range":musical_range(&self.project,a.range),"preview_ids":a.ids,
                        "selected_preview_id":active.id(),"comparison":comparison,"refinement":a.refine.report,"parts":a.parts.as_ref().map(|p|p.status(&self.audio.preview_voice))})
                }
                Some(Err(e)) => json!({"status":"failed","reason":e}),
            });
        }
        self.coproducer_mutation_guard()?;
        let index = match action {
            "original" => 0,
            "proposed" | "solo" => selected,
            _ => return Err("Invalid audition action".into()),
        };
        let audio = a
            .result
            .as_ref()
            .ok_or("Still rendering")?
            .as_ref()
            .map_err(Clone::clone)?;
        if self.audio.engine.is_none() {
            return Err("Audio engine offline".into());
        }
        let matched = args
            .get("matched")
            .and_then(Value::as_bool)
            .unwrap_or(a.matched);
        let solo = action == "solo";
        // Every version of one prepared comparison has the same start and end.
        // Don't restart the phrase when switching original <-> proposal; a second
        // click on the same mix still replays it from the beginning.
        let playing = self.playing_direction();
        let switching = playing.is_some_and(|from| from != index)
            || playing == Some(selected)
                && (solo
                    || action == "proposed"
                        && a.parts
                            .as_ref()
                            .is_some_and(|p| p.playing(&self.audio.preview_voice).is_some()));
        let voice = if solo {
            let parts = a
                .parts
                .as_ref()
                .filter(|p| p.id == id)
                .ok_or("Prepare parts for this direction first.")?;
            parts.buffer(args, matched)?
        } else {
            let v = &audio.versions[index];
            Arc::clone(if matched { &v.matched } else { &v.raw })
        };
        if action != "original" {
            let ui_time = self.last_ui_time;
            daw_mcp::tools::select_preview(&mut DawAppMcpAdapter { app: self, ui_time }, id)?;
        }
        self.stop_sample_preview();
        self.send_command(if switching {
            Command::SwitchPreview(voice)
        } else {
            Command::PreviewAudio(Some(voice))
        });
        Ok(
            json!({"playing":action,"voice":args.get("voice"),"aligned_switch":switching,"matched":matched,"selected_preview_id":self.coproducer.preview.as_ref().map(|p|p.id())}),
        )
    }

    pub(super) fn draw_production_status(&mut self, ui: &mut egui::Ui) {
        let tick = self.transport.playhead_tick;
        let sections = self.project.sections();
        let section = sections
            .iter()
            .find(|s| (s.start_tick..s.end_tick).contains(&tick))
            .map_or("Arrangement", |s| s.name.as_str());
        let track = self
            .selected_track_id
            .and_then(|id| self.project.track(id))
            .map_or("No track selected", |t| t.name.as_str());
        ui.label(format!(
            "{section}  ·  {}  ·  {track}",
            self.project.signature_map().position(tick)
        ));
        if let Err(reason) = self.coproducer_mutation_guard() {
            ui.weak(reason);
        }
        if self.coproducer.samples.is_some() || self.coproducer.bounce.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(if self.coproducer.samples.is_some() {
                    "Preparing samples…"
                } else {
                    "Analyzing mix…"
                });
            });
        }
    }

    /// Keep the selected comparison available when scrolling through review details.
    pub(super) fn audition_transport(&mut self, ui: &mut egui::Ui) {
        let Some(active) = self.coproducer.preview.as_ref() else {
            return;
        };
        let Some(a) = self.coproducer.audition.as_ref() else {
            return;
        };
        let Some(index) = a.ids.iter().position(|id| id == active.id()) else {
            return;
        };
        if !matches!(a.result, Some(Ok(_))) {
            return;
        }
        let playing = self.playing_direction();
        let enabled = self.coproducer_mutation_guard().is_ok()
            && !self.transport.playing_target(&self.project.transport)
            && active.is_current(
                (self.doc.generation, self.edits.history().revision()),
                &self.project,
            );
        let mut action = None;
        ui.push_id(("compare", active.id()), |ui| {
            ui.horizontal_wrapped(|ui| {
                for (label, name, slot) in [
                    ("Original", "original", 0),
                    ("Proposed", "proposed", index + 1),
                ] {
                    if ui
                        .add_enabled(
                            enabled,
                            theme::Button::new(label)
                                .with_icon(theme::Icon::Play)
                                .toggled(
                                    playing == Some(slot),
                                    theme::role::PLAY,
                                    theme::OnStyle::Tint,
                                )
                                .acts(),
                        )
                        .clicked()
                    {
                        action = Some(name);
                    }
                }
                if ui
                    .add_enabled(
                        playing.is_some(),
                        theme::Button::new("Stop").with_icon(theme::Icon::Stop),
                    )
                    .clicked()
                {
                    action = Some("stop_playback");
                }
            })
        });
        if let Some(name) = action {
            let args = json!({"action":name,"matched":a.matched,"preview_id":active.id()});
            if let Err(e) = self.audition(ui.ctx(), &args) {
                let e = plain_text(&e);
                self.coproducer.record_activity(&e);
                self.set_status(e, true, self.last_ui_time);
            }
        }
    }

    pub(super) fn draw_audition(&mut self, ui: &mut egui::Ui) {
        let Some(active) = self.coproducer.preview.as_ref() else {
            return;
        };
        let directions = self.coproducer.memory.directions(active);
        let multiple = directions.len() > 1;
        let id = active.id();
        let revision = (self.doc.generation, self.edits.history().revision());
        let enabled = self.coproducer_mutation_guard().is_ok()
            && !self.transport.playing_target(&self.project.transport);
        let mut action = None;
        let mut verify = multiple || active.grouped();
        let mut matched = true;
        ui.separator();
        ui.label(theme::micro_heading(if multiple {
            "Choose your direction"
        } else {
            "Listen before applying"
        }));
        if directions.len() == 4 {
            ui.colored_label(
                theme::role::SOLO,
                "4 of 4 · Discard one to try another or combine directions.",
            );
        }
        let mut tracks = active.changes().iter().filter_map(|c| c.track_id);
        if let Some(first) = tracks.next() {
            let name = active
                .projects()
                .1
                .track(first)
                .or_else(|| self.project.track(first))
                .map_or("Track", |t| t.name.as_str());
            let more = if tracks.any(|t| t != first) {
                " and other tracks"
            } else {
                ""
            };
            ui.small(format!("{name}{more}"))
                .on_hover_text(format!("Track #{first}"));
        }
        let meter = self.project.signature_map();
        let lr = self.project.transport.loop_region;
        let first_edit = directions.iter().filter_map(|p| p.listen_tick()).min();
        let default_window = listen_window(
            &meter,
            lr,
            first_edit.unwrap_or(self.transport.playhead_tick),
            None,
            None,
        );
        let default_bar = meter.bar_index(default_window[0]).saturating_add(1);
        let key = ui.scope_id().with(("audition-range", directions[0].id()));
        let mut custom = ui.data(|d| d.get_temp::<(u64, u64)>(key));
        let (mut bar, mut bars) = custom.unwrap_or((default_bar, 2));
        let trial = self.coproducer.trial.is_some();
        let locked = trial || directions.iter().any(|p| p.combined_range().is_some());
        if self.coproducer.audition.is_none() && !locked {
            if lr.enabled && custom.is_none() {
                ui.horizontal_wrapped(|ui| {
                    let fmt = |tick| daw_mcp::music::format_bar_beat_sixteenth(tick, &meter);
                    ui.small(format!(
                        "From active loop · {} to {} (exclusive)",
                        fmt(default_window[0]),
                        fmt(default_window[1])
                    ));
                    if ui.add(theme::Button::new("Choose bars…").small()).clicked() {
                        custom = Some((bar, bars));
                    }
                });
            } else {
                let initial = (bar, bars);
                ui.horizontal_wrapped(|ui| {
                    ui.label("Listen from");
                    ui.add(crate::theme::boxed(
                        egui::DragValue::new(&mut bar)
                            .prefix("bar ")
                            .range(1..=1_000_000),
                    ));
                    ui.add(crate::theme::boxed(
                        egui::DragValue::new(&mut bars).suffix(" bars").range(1..=8),
                    ));
                    if let Some(tick) = first_edit {
                        let cue = meter.bar_index(tick).saturating_add(1);
                        if ui
                            .add_enabled(
                                bar != cue,
                                egui::Button::new(format!("First edit · bar {cue}")),
                            )
                            .on_hover_text(
                                "Start the comparison at the earliest changed clip or MIDI event",
                            )
                            .clicked()
                        {
                            bar = cue;
                        }
                    }
                });
                if (bar, bars) != initial {
                    custom = Some((bar, bars));
                }
                let source = if custom.is_some() {
                    "Custom range"
                } else if first_edit.is_some() {
                    "From first edit"
                } else {
                    "From playhead"
                };
                ui.horizontal_wrapped(|ui| {
                    ui.small(format!("{source} · bars {bar}–{}", bar + bars - 1));
                    if lr.enabled
                        && ui
                            .add(theme::Button::new("Use active loop").small())
                            .clicked()
                    {
                        custom = None;
                    }
                });
            }
            ui.data_mut(|d| {
                if let Some(range) = custom {
                    d.insert_temp(key, range);
                } else {
                    d.remove::<(u64, u64)>(key);
                }
            });
            if !enabled {
                ui.small(
                    self.coproducer_mutation_guard()
                        .err()
                        .unwrap_or_else(|| "Pause playback to compare.".into()),
                );
            }
        }
        let playing = self.playing_direction();
        let range = self.coproducer.audition.as_ref().map(|a| a.range);
        let mut ready = None;
        let refining = self
            .coproducer
            .audition
            .as_ref()
            .is_some_and(|a| a.refine.pending.is_some());
        if let Some(a) = &self.coproducer.audition {
            let r = &a.refine.report;
            if refining {
                ui.horizontal_wrapped(|ui| {
                    ui.spinner();
                    ui.label("Checking locked notes and protected audio…");
                });
            } else if r["preview_id"] == id {
                if let Some(reason) = r["reason"].as_str() {
                    ui.colored_label(
                        theme::role::SOLO,
                        format!("Kept the previous combination. {reason}"),
                    );
                } else {
                    ui.colored_label(
                        theme::role::ONLINE,
                        "Revision verified · review before applying",
                    );
                }
            }
        }
        let mut review = None;
        ui.horizontal_wrapped(|ui| {
            if let Some(a) = self.coproducer.audition.as_mut() {
                match &a.result {
                    None => {
                        ui.spinner();
                        ui.label(if active.grouped() {
                            "Checking the song outside the selected bars…"
                        } else {
                            "Rendering comparison…"
                        });
                    }
                    Some(Err(e)) => {
                        ui.colored_label(theme::role::DANGER, e);
                    }
                    Some(Ok(audio)) => {
                        crate::theme::checkbox(ui, &mut a.matched, "Match loudness");
                        matched = a.matched;
                        if audio.protected {
                            ui.label(format!(
                                "Editable bars {}–{}",
                                meter.bar_index(a.range[0]) + 1,
                                meter.bar_index(a.range[1].saturating_sub(1)) + 1
                            ));
                        } else {
                            ui.weak(format!(
                                "Bars {}–{} · other bars unchecked",
                                meter.bar_index(a.range[0]) + 1,
                                meter.bar_index(a.range[1].saturating_sub(1)) + 1
                            ));
                            if ui.add_enabled(enabled, egui::Button::new("Verify other bars"))
                                .on_hover_text("Check the full song outside this passage. Edit mode may repair and replace the preview.")
                                .clicked()
                            {
                                verify = true;
                                action = Some(("prepare", id));
                            }
                        }
                        ready = Some((a.ids.as_slice(), audio));
                        review = a.parts.as_ref();
                    }
                }
                if ui.button("Stop & clear").clicked() {
                    action = Some(("stop", a.ids[0].as_str()))
                }
            } else {
                if !verify && ui.add_enabled(enabled, egui::Button::new("Quick listen"))
                    .on_hover_text("Hear this passage without checking the rest of the song.")
                    .clicked()
                {
                    action = Some(("prepare", id));
                }
                let label = if multiple { "Compare all" } else { "Verify other bars" };
                if ui.add_enabled(enabled, egui::Button::new(label)).clicked() {
                    verify = true;
                    action = Some(("prepare", id));
                }
                ui.small(if trial || self.coproducer.propose_only {
                    "Verification renders the full song. Blocked versions stay unchanged."
                } else {
                    "Verification renders the full song and takes longer. Review any repaired version before applying."
                });
            }
        });
        if let Some((ids, audio)) = ready {
            ui.collapsing("Technical details", |ui| {
                let stats = &audio.render_stats;
                ui.small(format!(
                    "{:.2} s · {} renders reused",
                    stats["elapsed_ms"].as_f64().unwrap_or_default() / 1000.,
                    stats["reused"]
                ));
                for (i, v) in audio.versions.iter().enumerate() {
                    ui.horizontal_wrapped(|ui| {
                        if i == 0 {
                            ui.weak("Original");
                        } else if multiple
                            && let Some(p) = directions.iter().find(|p| p.id() == ids[i - 1])
                        {
                            ui.weak(format!("Version {}", p.direction()));
                        } else {
                            ui.weak("Proposed");
                        }
                        show_peak(ui, &v.mix);
                        if let (Some(lufs), Some(crest)) = (
                            v.mix["integrated_lufs"].as_f64(),
                            v.mix["crest_factor_db"].as_f64(),
                        ) {
                            ui.small(format!(
                                "{lufs:.1} LUFS · {crest:.1} dB crest · monitor {:+.1} dB",
                                v.gain_db
                            ));
                        }
                    });
                }
            });
        }
        for p in &directions {
            let letter = p.direction();
            let title = p.label().trim_start_matches("Co-Producer: ");
            ui.push_id(p.id(), |ui| {
                ui.horizontal_wrapped(|ui| {
                    let current = p.is_current(revision, &self.project);
                    if let Some((ids, audio)) = ready
                        && let Some(index) = ids.iter().position(|x| x == p.id())
                    {
                        if multiple
                            && ui
                                .add_enabled(
                                    enabled && current,
                                    theme::Button::new(letter)
                                        .with_icon(theme::Icon::Play)
                                        .toggled(
                                            playing == Some(index + 1),
                                            theme::role::PLAY,
                                            theme::OnStyle::Tint,
                                        )
                                        .acts(),
                                )
                                .clicked()
                        {
                            action = Some(("proposed", p.id()));
                        }
                        if audio.versions[index + 1].replaced_id.is_some() {
                            ui.colored_label(theme::role::ONLINE, "Repaired · rechecked");
                        }
                        let review = &audio.versions[index + 1].review;
                        if let Some((peer, c)) = review.nearest() {
                            ui.small(format!("Mix contrast {}/100 vs {peer}", c.score)).on_hover_text("Lowest contrast with another usable direction. Higher means more different, not better.");
                        }
                        if audio.protected && audio.versions[index + 1].blocked.is_some() {
                            ui.colored_label(theme::role::DANGER, "Blocked");
                        }
                    }
                    if multiple
                        && ui
                            .radio(p.id() == id, format!("{letter} · {title}"))
                            .clicked()
                    {
                        action = Some(("review", p.id()));
                    }
                    if !current {
                        ui.colored_label(theme::role::SOLO, "Stale");
                    }
                });
                if p.id() == id
                    && let Some((ids, audio)) = ready
                    && let Some(i) = ids.iter().position(|x| x == id)
                {
                    let v = &audio.versions[i + 1];
                    if let Some(reason) = &v.blocked {
                        ui.colored_label(theme::role::DANGER, reason);
                    } else if !p.intent().is_empty() && v.review.intent["preserved"] == true {
                        ui.colored_label(theme::role::ONLINE, format!("{} musical goals met", p.intent().len()));
                    }
                    for note in v.review.feedback() {
                        ui.small(note);
                    }
                }
            });
        }
        if !trial
            && let (Some((ids, _)), Some(range)) = (ready, range)
            && ids.iter().any(|x| x == id)
            && !active.outdated_parts()
        {
            let mut request = None;
            ui.add_enabled_ui(enabled && !refining, |ui| {
                if active.combined_range().is_some() {
                    request = refine::panel(ui, active, range);
                }
                ui.horizontal_wrapped(|ui| {
                    for track in active.part_tracks() {
                        let Some(t) = active.projects().1.track(track) else {
                            continue;
                        };
                        if t.clips.is_empty()
                            || active
                                .projects()
                                .0
                                .track(track)
                                .is_some_and(|old| old.clips == t.clips)
                        {
                            continue;
                        }
                        let selected = review.is_some_and(|p| p.id == id && p.track == track);
                        if ui
                            .selectable_label(
                                selected,
                                format!("Solo & correct · {} · {}", active.direction(), t.name),
                            )
                            .clicked()
                            && !selected
                        {
                            request = Some(json!({"action":"parts","track":track,"preview_id":id}));
                        }
                    }
                });
                if let Some(parts) = review.filter(|p| p.id == id) {
                    let playing = parts.playing(&self.audio.preview_voice);
                    if request.is_none() {
                        request = parts.panel(ui, &self.project, range, playing);
                    }
                }
            });
            if let Some(mut args) = request {
                args["matched"] = json!(matched);
                if let Err(e) = self.audition(ui.ctx(), &args) {
                    let e = plain_text(&e);
                    self.coproducer.record_activity(&e);
                    self.set_status(e, true, self.last_ui_time);
                }
                return;
            }
        }
        if !trial
            && let (Some((ids, audio)), Some(range)) = (ready, range)
            && ids.len() == directions.len()
            && multiple
            && let Some(parts) =
                combine::picker(ui, &self.project, &directions, audio, range, enabled)
        {
            self.request_combination(ui.ctx(), json!({"parts":parts}));
            return;
        }
        let Some((name, target)) = action else { return };
        let target = target.to_owned();
        if name == "review" {
            if self
                .coproducer
                .audition
                .as_ref()
                .is_some_and(|a| a.index(&target).is_none())
            {
                self.cancel_audition();
            } else if playing.is_some() && target != id {
                self.send_command(Command::PreviewAudio(None));
            }
            let ui_time = self.last_ui_time;
            let _ = daw_mcp::tools::select_preview(
                &mut DawAppMcpAdapter { app: self, ui_time },
                &target,
            );
            return;
        }
        let mut args =
            json!({"action":name,"matched":matched,"preview_id":target,"compare_all":verify});
        let heard_window = dock_prepare_window(&mut args, locked, custom, range);
        if let Err(e) = self.audition_in_window(ui.ctx(), &args, offline, heard_window) {
            let e = plain_text(&e);
            self.coproducer.record_activity(&e);
            self.set_status(e, true, self.last_ui_time);
        }
    }
}

fn show_peak(ui: &mut egui::Ui, mix: &Value) {
    if mix["peak_amplitude"].as_f64().is_some_and(|x| x < 1e-5) {
        ui.weak("Silent in this range");
    } else if let Some(peak) = mix["peak_dbfs"].as_f64() {
        if let Some(tp) = mix["true_peak_dbtp"].as_f64() {
            ui.small(format!("Sample {peak:.1} dBFS · True {tp:.2} dBTP"));
        } else {
            ui.small(format!("Sample peak {peak:.1} dBFS"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daw_mcp::tools::call_tool_with_discovery;
    #[test]
    fn audition_renders_real_audio_matches_levels_and_releases_files() {
        let a = Project::demo_4bar();
        let mut b = a.clone();
        b.master_volume *= 0.5;
        let files = std::sync::Mutex::new(Vec::new());
        let audio = render_comparison(
            vec![a, b],
            None,
            None,
            [0, 3840],
            &AtomicBool::new(false),
            None,
            |job, _| {
                files
                    .lock()
                    .unwrap()
                    .push(PathBuf::from(job.args["output_path"].as_str().unwrap()));
                daw_mcp::analysis::bounce_and_analyze_project(&job.project, None, &job.args)
            },
        )
        .unwrap();
        // A level-only edit has no in-range MIDI note changes.
        assert!(audio.versions[1].review.changes.is_empty());
        assert!(!audio.protected);
        let files = files.into_inner().unwrap();
        assert_eq!(files.len(), 2);
        assert!(files.iter().all(|path| !path.exists()));
        let peak = |a: &DecodedAudio| a.left_slice().iter().map(|x| x.abs()).fold(0f32, f32::max);
        assert!(peak(&audio.versions[0].raw) > peak(&audio.versions[1].raw) * 1.9);
        assert!((peak(&audio.versions[0].matched) - peak(&audio.versions[1].matched)).abs() < 0.01);
        assert_eq!(
            audio.versions[0].raw.frame_count(),
            audio.versions[1].raw.frame_count()
        );
        assert!(
            render_comparison(
                vec![Project::default(), Project::default()],
                None,
                None,
                [0, 960],
                &AtomicBool::new(true),
                None,
                |_, _| panic!("cancelled jobs must not launch")
            )
            .is_err()
        );
    }

    #[test]
    fn pending_audition_stops_on_edit_and_locked_desktop_cannot_launch() {
        let mut app = DawApp::new();
        app.coproducer.read_only = false;
        let ctx = egui::Context::default();
        let mut host = DawAppMcpAdapter {
            app: &mut app,
            ui_time: 1.,
        };
        let proposal = call_tool_with_discovery(
            &mut host,
            "batch",
            &json!({"dry_run":true,"actions":[{"tool":"create_track","args":{"name":"Choir"}}]}),
        )
        .unwrap();
        let id = proposal["preview_id"].as_str().unwrap();
        let before = app.project.clone();
        app.coproducer.read_only = true;
        assert!(
            app.audition(&ctx, &json!({"action":"prepare","preview_id":id}))
                .is_err()
        );
        assert!(app.coproducer.audition.is_none());
        app.coproducer.read_only = false;
        let cancel = Arc::new(AtomicBool::new(false));
        let (_tx, rx) = mpsc::channel();
        app.coproducer.audition = Some(Audition {
            refine: Default::default(),
            parts: None,
            ids: vec![id.into()],
            compare_all: false,
            cancel: cancel.clone(),
            rx,
            result: None,
            matched: true,
            range: [0, 960],
        });
        assert_eq!(
            app.audition(&ctx, &json!({"action":"status","preview_id":id}))
                .unwrap()["status"],
            "rendering"
        );
        assert_eq!(app.project, before);
        assert_eq!(app.edits.undo_len(), 0);
        app.project.master_volume = 0.37;
        app.poll_audition();
        assert!(app.coproducer.audition.is_none());
        assert!(cancel.load(Ordering::Relaxed));
    }

    #[test]
    fn eight_bars_fit_at_every_tempo_and_much_longer_ranges_do_not() {
        let mut app = DawApp::new();
        app.coproducer.read_only = false;
        let ctx = egui::Context::default();
        let render: Renderer = |_, _| Err("Cancelled".into());
        let mut prepare = |bpm: f64, numerator: u8| {
            app.project.transport.bpm = bpm;
            app.project.transport.time_signature.numerator = numerator;
            let staged = call_tool_with_discovery(
                &mut DawAppMcpAdapter { app: &mut app, ui_time: 1. },
                "batch",
                &json!({"dry_run":true,"actions":[{"tool":"create_track","args":{"name":"Choir"}}]}),
            )
            .unwrap();
            let args = json!({"action":"prepare","preview_id":staged["preview_id"],"start":{"bar":1},"bars":8});
            let result = app.audition_with(&ctx, &args, render);
            app.cancel_audition();
            result
        };
        for bpm in [120., 60., 40., daw_core::MIN_BPM] {
            prepare(bpm, 4).unwrap_or_else(|e| panic!("{bpm}: {e}"));
        }
        let error = prepare(daw_core::MIN_BPM, 12).unwrap_err();
        assert!(error.contains("up to 2 minutes"), "{error}");
    }

    #[test]
    fn audition_range_prefers_explicit_start_then_loop_then_first_edit() {
        let ctx = egui::Context::default();
        let mut app = DawApp::new();
        app.coproducer.read_only = false;
        let track = app.project.add_track("Lead").unwrap();
        let clip = app.project.add_clip(track, "Lead", 0, 16 * 3840).unwrap();
        let note = app
            .project
            .add_note(track, clip, 64, 100, 8 * 3840 + 120, 480)
            .unwrap();
        for (looped, explicit, expected) in [(false, false, 8), (true, false, 4), (true, true, 1)] {
            app.project.transport.loop_region = daw_core::LoopRegion {
                enabled: looped,
                start_tick: 4 * 3840,
                end_tick: 6 * 3840,
            };
            let proposal=call_tool_with_discovery(&mut DawAppMcpAdapter{app:&mut app,ui_time:1.},"batch",
                &json!({"dry_run":true,"actions":[{"tool":"edit_midi_notes","args":{"track":track,"clip_id":clip,"note_ids":[note],"velocity":80}}]})).unwrap();
            let mut args = json!({"action":"prepare","preview_id":proposal["preview_id"]});
            if explicit {
                args["start"] = json!({"bar":2});
            }
            let result = app
                .audition_with(&ctx, &args, |_, _| Err("Range test only".into()))
                .unwrap();
            assert_eq!(result["range"][0], expected * 3840);
            assert_eq!(result["musical_range"]["first_bar"], expected + 1);
            assert_eq!(result["musical_range"]["last_bar"], expected + 2);
            app.cancel_audition();
        }
    }

    #[test]
    fn dock_verification_preserves_the_exact_heard_sub_bar_loop() {
        let ctx = egui::Context::default();
        let mut app = DawApp::new();
        app.coproducer.read_only = false;
        let window = [8640, 10560]; // bar 3, beats two to four, end exclusive
        app.project.transport.loop_region = daw_core::LoopRegion {
            enabled: true,
            start_tick: window[0],
            end_tick: window[1],
        };
        let proposal = call_tool_with_discovery(
            &mut DawAppMcpAdapter {
                app: &mut app,
                ui_time: 1.,
            },
            "batch",
            &json!({"dry_run":true,"actions":[{"tool":"create_track","args":{"name":"Kite"}}]}),
        )
        .unwrap();
        let mut args = json!({"action":"prepare","preview_id":proposal["preview_id"]});
        // Initial dock render: the default must not inject bar 3/bars 2.
        let heard = dock_prepare_window(&mut args, false, None, None);
        assert!(args.get("start").is_none() && args.get("bars").is_none());
        let quick = app
            .audition_in_window(&ctx, &args, |_, _| Err("Range only".into()), heard)
            .unwrap();
        assert_eq!(quick["range"], json!(window));
        // Upgrading a quick listen to protection keeps its exact heard interval,
        // even when it cannot be expressed as an integer number of bars.
        args["compare_all"] = json!(true);
        let heard = dock_prepare_window(&mut args, false, Some((3, 2)), Some(window));
        assert!(args.get("start").is_none() && args.get("bars").is_none());
        let protected = app
            .audition_in_window(&ctx, &args, |_, _| Err("Range only".into()), heard)
            .unwrap();
        assert_eq!(protected["range"], quick["range"]);
        assert_eq!(protected["musical_range"]["end_exclusive"], "3.4.1");
        app.cancel_audition();
        // Explicitly requesting full bars still overrides the active loop.
        let heard = dock_prepare_window(&mut args, false, Some((3, 2)), None);
        assert_eq!(args["start"], json!({"bar":3}));
        assert_eq!(args["bars"], 2);
        let custom = app
            .audition_in_window(&ctx, &args, |_, _| Err("Range only".into()), heard)
            .unwrap();
        assert_eq!(custom["range"], json!([7680, 15360]));
    }

    #[test]
    fn single_audition_reports_the_note_move_in_the_selected_bar_without_protecting_it() {
        let mut app = DawApp::new();
        app.coproducer.read_only = false;
        let track = app.project.add_track("Answering bell").unwrap();
        let clip = app.project.add_clip(track, "Response", 3840, 7680).unwrap();
        // The same note also moves in bar 3; only audition bar 2.
        let heard = app.project.add_note(track, clip, 67, 80, 960, 240).unwrap();
        let outside = app
            .project
            .add_note(track, clip, 67, 80, 4800, 240)
            .unwrap();
        let before = app.project.clone();
        let r = call_tool_with_discovery(&mut DawAppMcpAdapter { app: &mut app, ui_time: 1. }, "batch",
            &json!({"dry_run":true,"actions":[{"tool":"edit_midi_notes","args":{"track":track,"clip_id":clip,"note_ids":[heard,outside],"start_delta_ticks":480}}]})).unwrap();
        let id = &r["preview_id"];
        let ctx = egui::Context::default();
        app.audition_with(
            &ctx,
            &json!({"action":"prepare","preview_id":id,"start":"2.1.1","bars":1}),
            |job, _| daw_mcp::analysis::bounce_and_analyze_project(&job.project, None, &job.args),
        )
        .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(180);
        loop {
            let status = app
                .audition(&ctx, &json!({"action":"status","preview_id":id}))
                .unwrap();
            if status["status"] != "rendering" {
                assert_eq!(status["status"], "ready", "{status}");
                let d = &status["comparison"]["directions"][0];
                assert_eq!(d["outside_range_checked"], false);
                assert_eq!(
                    app.verification_status(id.as_str().unwrap()).unwrap()["state"],
                    "unchecked"
                );
                assert!(d["apply_blocker"].is_null());
                let changes = d["musical_changes"].as_array().unwrap();
                assert_eq!(changes.len(), 1, "{d}");
                let row = &changes[0];
                assert_eq!(row["track"], track);
                assert_eq!(row["reference"], "original");
                assert_eq!(row["range"], json!([3840, 7680]));
                assert_eq!(row["removed_attacks"], json!(["2.2.1"]));
                assert_eq!(row["added_attacks"], json!(["2.2.3"]));
                let notes = d["critique"].as_array().unwrap();
                assert_eq!(
                    notes
                        .iter()
                        .filter(|n| n
                            .as_str()
                            .is_some_and(|t| t.contains("G4 moved from 2.2.1 to 2.2.3")))
                        .count(),
                    1
                );
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(app.project, before);
        assert_eq!(app.edits.undo_len(), 0);
    }

    #[test]
    fn explicit_single_direction_comparison_enforces_protection_before_apply() {
        let mut app = DawApp::new();
        app.coproducer.read_only = false;
        let t = app.project.tracks[0].id;
        let c = app
            .project
            .add_clip(t, "Protected ending", 0, 11520)
            .unwrap();
        let a = app.project.add_note(t, c, 60, 80, 0, 480).unwrap();
        let b = app.project.add_note(t, c, 64, 90, 3840, 480).unwrap();
        let base = app.project.clone();
        let ctx = egui::Context::default();
        let call = |app: &mut DawApp, name: &str, args: Value| {
            call_tool_with_discovery(&mut DawAppMcpAdapter { app, ui_time: 1. }, name, &args)
        };
        let r=call(&mut app,"batch",json!({"dry_run":true,"keep_previous":true,"actions":[{"tool":"edit_midi_notes","args":{"track":t,"clip_id":c,"note_ids":[a,b],"velocity":65}}]})).unwrap();
        let old = &r["preview_id"];
        app.audition_with(&ctx,&json!({"action":"prepare","preview_id":old,"compare_all":true,"start":"2.1.1","bars":1}),|j,_|daw_mcp::analysis::bounce_and_analyze_project(&j.project,None,&j.args)).unwrap();
        assert!(call(&mut app, "apply_preview", json!({"preview_id":old})).is_err());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(180);
        let status = loop {
            let v = app
                .audition(&ctx, &json!({"action":"status","preview_id":old}))
                .unwrap();
            if v["status"] != "rendering" {
                break v;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        let row = &status["comparison"]["directions"][0];
        let report = call(
            &mut app,
            "get_preview_status",
            json!({"preview_id":row["preview_id"]}),
        )
        .unwrap();
        assert_eq!(report["verification"]["state"], "verified");
        assert_eq!(report["verification"]["musical_range"]["first_bar"], 2);
        assert_eq!(row["outside_range_checked"], true, "{status}");
        assert!(row["apply_blocker"].is_null(), "{row}");
        assert_eq!(&row["replaces_preview_id"], old, "{row}");
        assert!(call(&mut app, "apply_preview", json!({"preview_id":old})).is_err());
        assert_eq!(app.project, base);
        call(
            &mut app,
            "apply_preview",
            json!({"preview_id":row["preview_id"]}),
        )
        .unwrap();
        let notes = &app.project.clip(t, c).unwrap().notes;
        assert_eq!((notes[0].velocity, notes[1].velocity), (80, 65));
    }

    #[test]
    fn missing_explicit_goal_blocks_even_a_single_desktop_preview() {
        let mut app = DawApp::new();
        app.coproducer.read_only = false;
        let track = app.project.tracks[0].id;
        let clip = app.project.add_clip(track, "Hook", 0, 3840).unwrap();
        let note = app.project.add_note(track, clip, 64, 80, 0, 240).unwrap();
        let ctx = egui::Context::default();
        let before = app.project.clone();
        let r=call_tool_with_discovery(&mut DawAppMcpAdapter {app:&mut app,ui_time:1.},"batch",
            &json!({"dry_run":true,"intent":[{"track":track,"goal":"sparser"}],
            "actions":[{"tool":"edit_midi_notes","args":{"track":track,"clip_id":clip,"note_ids":[note],"velocity":95}}]})).unwrap();
        let id = &r["preview_id"];
        app.audition_with(
            &ctx,
            &json!({"action":"prepare","preview_id":id,"bars":1}),
            |job, _| daw_mcp::analysis::bounce_and_analyze_project(&job.project, None, &job.args),
        )
        .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(180);
        loop {
            let status = app
                .audition(&ctx, &json!({"action":"status","preview_id":id}))
                .unwrap();
            if status["status"] != "rendering" {
                let row = &status["comparison"]["directions"][0];
                assert_eq!(row["intent"]["preserved"], false);
                assert_eq!(row["intent"]["goals"][0]["met"], false);
                assert!(row["apply_blocker"].is_string());
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            call_tool_with_discovery(
                &mut DawAppMcpAdapter {
                    app: &mut app,
                    ui_time: 1.
                },
                "apply_preview",
                &json!({"preview_id":id})
            )
            .is_err()
        );
        assert_eq!(app.project, before);
    }

    #[test]
    fn repairs_are_rechecked_and_only_new_ids_can_commit() {
        let mut app = DawApp::new();
        app.coproducer.read_only = false;
        let track = app.project.tracks[0].id;
        let clip = app.project.add_clip(track, "Song", 0, 11520).unwrap();
        let verse = app.project.add_note(track, clip, 60, 90, 0, 480).unwrap();
        let hook = app
            .project
            .add_note(track, clip, 64, 85, 3840, 480)
            .unwrap();
        let before = app.project.clone();
        let ctx = egui::Context::default();
        let call = |app: &mut DawApp, tool: &str, args: Value| {
            call_tool_with_discovery(&mut DawAppMcpAdapter { app, ui_time: 1. }, tool, &args)
        };
        let mut ids = vec![];
        for (targets, velocity) in [
            (vec![hook], 100),
            (vec![verse, hook], 65),
            (vec![verse], 72),
        ] {
            let r=call(&mut app,"batch",json!({"dry_run":true,"keep_previous":true,"label":format!("Hook {velocity}"),"actions":[
                {"tool":"edit_midi_notes","args":{"track":track,"clip_id":clip,"note_ids":targets,"velocity":velocity}}
            ]})).unwrap();
            ids.push(r["preview_id"].clone());
        }
        app.audition_with(&ctx,&json!({"action":"prepare","preview_id":ids[1],"compare_all":true,"start":{"bar":2},"bars":1}),
            |job,_|daw_mcp::analysis::bounce_and_analyze_project(&job.project,None,&job.args)).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(180);
        let status = loop {
            let r = app
                .audition(&ctx, &json!({"action":"status","preview_id":ids[1]}))
                .unwrap();
            if r["status"] != "rendering" {
                break r;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert_eq!(status["status"], "ready", "{status}");
        let rows = status["comparison"]["directions"].as_array().unwrap();
        assert_eq!(rows[0]["preview_id"], ids[0]);
        for i in [1, 2] {
            assert_eq!(rows[i]["replaces_preview_id"], ids[i], "{status}");
            assert!(rows[i]["apply_blocker"].is_null());
            assert!(call(&mut app, "apply_preview", json!({"preview_id":ids[i]})).is_err());
        }
        let previews = call(&mut app, "get_preview_status", json!({})).unwrap();
        assert!(
            previews["previews"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["label"].as_str().unwrap().ends_with("Hook 65 (repaired)"))
        );
        assert_eq!(app.project, before);
        assert_eq!(app.edits.undo_len(), 0);
        let receipt = call(
            &mut app,
            "apply_preview",
            json!({"preview_id":rows[1]["preview_id"]}),
        )
        .unwrap();
        assert_eq!(receipt["repaired"], true);
        let notes = &app.project.clip(track, clip).unwrap().notes;
        assert_eq!(notes[0], before.clip(track, clip).unwrap().notes[0]);
        assert_eq!(notes[1].velocity, 65);
        assert!(app.perform_undo(2.));
        assert_eq!(app.project, before);
    }

    #[test]
    fn three_directions_share_one_render_set_and_only_the_choice_is_undoable() {
        let mut app = DawApp::new();
        let track = app.project.tracks[0].id;
        app.coproducer.read_only = false;
        let _engine = crate::edit::tests::attach_engine(&mut app);
        let ctx = egui::Context::default();
        let before = app.project.clone();
        let mut ids = Vec::new();
        for (label, velocity) in [("Soft", 25), ("Medium", 60), ("Loud", 120)] {
            let result = call_tool_with_discovery(
                &mut DawAppMcpAdapter {
                    app: &mut app,
                    ui_time: 1.,
                },
                "batch",
                &json!({"dry_run":true,"keep_previous":!ids.is_empty(),"label":label,
                "actions":[{"tool":"write_midi_notes","args":{"track":track,"clip_start":"2.1.1","clip_length":"1 bar","notes":[{"pitch":64,"start":"1.1.1","duration":"1/4","velocity":velocity}]}}]}),
            )
            .unwrap();
            ids.push(result["preview_id"].as_str().unwrap().to_owned());
        }
        assert!(
            call_tool_with_discovery(
                &mut DawAppMcpAdapter {
                    app: &mut app,
                    ui_time: 1.
                },
                "apply_preview",
                &json!({"preview_id":ids[1]})
            )
            .is_err()
        );
        let args = json!({"preview_id":ids[1],"action":"prepare","compare_all":true,"start":{"bar":2},"bars":1});
        daw_mcp::validate::validate_tool_args("audition_preview", args.as_object().unwrap())
            .unwrap();
        let response = app
            .audition_with(&ctx, &args, |job, _| {
                daw_mcp::analysis::bounce_and_analyze_project(&job.project, None, &job.args)
            })
            .unwrap();
        assert_eq!(response["preview_ids"], json!(ids));
        assert_eq!(response["range"], json!([3840, 7680]));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(180);
        let status = loop {
            let s = app
                .audition(&ctx, &json!({"action":"status","preview_id":ids[2]}))
                .unwrap();
            if s["status"] != "rendering" {
                break s;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert_eq!(status["status"], "ready", "{status}");
        let directions = &status["comparison"]["directions"];
        assert_eq!(directions[0]["gain_db"], 0.);
        assert!(
            directions[2]["gain_db"].as_f64().unwrap() < -10.,
            "{status}"
        );
        assert_eq!(status["selected_preview_id"], ids[2]);
        assert!(status["comparison"].get("proposed").is_none());
        assert!(status["comparison"].get("gain_db").is_none());
        assert_eq!(status["comparison"]["original_gain_db"], 0.);
        assert_eq!(status["comparison"]["original_silent"], true);
        for i in [2, 0, 1] {
            app.audition(&ctx, &json!({"action":"proposed","preview_id":ids[i]}))
                .unwrap();
            let active = app.coproducer.preview.as_ref().unwrap();
            assert_eq!(active.id(), ids[i]);
            assert_eq!(app.coproducer.memory.directions(active)[i].id(), ids[i]);
            assert_eq!(app.playing_direction(), Some(i + 1));
        }
        let voice = app.audio.preview_voice.clone();
        // A bad range must not switch the selected option or stop playback.
        assert!(
            app.audition(
                &ctx,
                &json!({"action":"prepare","preview_id":ids[0],"bars":9})
            )
            .is_err()
        );
        assert_eq!(app.coproducer.preview.as_ref().unwrap().id(), ids[1]);
        call_tool_with_discovery(
            &mut DawAppMcpAdapter {
                app: &mut app,
                ui_time: 1.,
            },
            "discard_preview",
            &json!({"preview_id":ids[0]}),
        )
        .unwrap();
        app.poll_audition();
        assert_eq!(app.playing_direction(), Some(1));
        assert!(app.audio.preview_voice.ptr_eq(&voice));
        let status = app
            .audition(&ctx, &json!({"action":"status","preview_id":ids[1]}))
            .unwrap();
        assert_eq!(status["preview_ids"], json!([ids[1], ids[2]]));
        assert_eq!(status["selected_preview_id"], ids[1]);
        assert_eq!(status["comparison"]["directions"][0]["direction"], "B");
        let remaining = &status["comparison"]["directions"][0];
        assert_eq!(
            directions[1]["diversity"]["pairs"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(remaining["diversity"]["nearest"], "C");
        assert_eq!(
            remaining["diversity"]["pairs"],
            json!([directions[1]["diversity"]["pairs"][1]])
        );
        assert!(remaining["diversity"]["score"].as_u64().unwrap() < 15);
        for (key, value) in directions[1].as_object().unwrap() {
            if !matches!(key.as_str(), "critique" | "diversity") {
                assert_eq!(remaining[key], *value);
            }
        }
        assert!(
            app.audition(&ctx, &json!({"action":"proposed","preview_id":ids[0]}))
                .is_err()
        );
        app.audition(&ctx, &json!({"action":"original","preview_id":ids[1]}))
            .unwrap();
        assert_eq!(app.playing_direction(), Some(0));
        let pending = call_tool_with_discovery(
            &mut DawAppMcpAdapter {
                app: &mut app,
                ui_time: 1.,
            },
            "get_preview_status",
            &json!({}),
        )
        .unwrap();
        assert_eq!(pending["previews"][0]["direction"], "B");
        assert_eq!(pending["previews"][0]["selected"], true);
        assert_eq!(pending["selected_preview_id"], ids[1]);
        assert_eq!(pending["previews"][0]["preview_id"], ids[1]);
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            app.draw_coproducer_window(ui.ctx())
        });
        output.textures_delta.clear();
        assert_eq!(app.project, before);
        assert_eq!(app.edits.undo_len(), 0);
        call_tool_with_discovery(
            &mut DawAppMcpAdapter {
                app: &mut app,
                ui_time: 2.,
            },
            "apply_preview",
            &json!({"preview_id":ids[1]}),
        )
        .unwrap();
        app.poll_audition();
        assert!(app.coproducer.audition.is_none());
        assert!(app.coproducer.memory.alternatives().is_empty());
        assert_eq!(app.project.tracks[0].clips[0].notes[0].velocity, 60);
        assert_eq!(app.edits.undo_len(), 1);
        assert!(app.perform_undo(3.));
        assert_eq!(app.project, before);
    }
}
