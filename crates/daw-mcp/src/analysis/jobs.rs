//! Session-owned, bounded checkpoints. Only explicit listening jobs retain short in-memory excerpts.
use super::outside::{self, Tap};
use super::*;
use crate::tools::LiveHostBackend;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    io::Read,
    sync::Mutex,
    time::Instant,
};

#[derive(Clone)]
pub(super) struct Measured {
    pub row: TrackAnalysisDto,
    pub review: Option<review::Stem>,
    pub windows: Option<Vec<SpectrumWindow>>,
}
/// The Master under `None`, then tracks and buses by ID.
pub(super) type Views = BTreeMap<Option<u64>, Arc<view::Grid>>;
#[derive(Default)]
struct State {
    gaps: outside::Gaps,
    excerpts: BTreeMap<Option<u64>, Arc<listening::Excerpt>>,
    views: Views,
    phase: &'static str,
    planned: Vec<u64>,
    active: Option<u64>,
    digest: Option<[u8; 32]>,
    master: Option<(ExportSummary, MixAnalysisDto, Value)>,
    stems: BTreeMap<u64, Measured>,
    report: Option<Arc<Value>>,
    error: Option<String>,
    cached: bool,
    reused_master: bool,
    elapsed: Option<f64>,
}
pub(super) struct Worker {
    pub cancel: Arc<AtomicBool>,
    /// Renders whatever needs other companies' plug-ins.
    pub outside: Option<Arc<dyn outside::OutsideRenderer>>,
    state: Mutex<State>,
}
impl Worker {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn master(&self) -> Option<(ExportSummary, MixAnalysisDto, Value)> {
        self.lock().master.clone()
    }
    pub fn save_master(&self, s: ExportSummary, m: MixAnalysisDto, sections: Value) {
        self.lock().master = Some((s, m, sections));
    }
    /// What the job could not measure so far. A resumed job keeps it, as it
    /// keeps the Master that was rendered without those parts.
    pub fn gaps(&self) -> outside::Gaps {
        self.lock().gaps.clone()
    }
    pub fn save_gaps(&self, gaps: &outside::Gaps) {
        self.lock().gaps = gaps.clone();
    }
    /// The renderer for `tap` when it can't be rendered inside the app.
    pub fn outside(&self, p: &Project, tap: Tap) -> Option<&dyn outside::OutsideRenderer> {
        self.outside.as_deref().filter(|_| outside::needed(p, tap))
    }
    pub fn capture(&self, track: Option<u64>, audio: &DecodedAudio) -> Result<(), String> {
        let excerpt = listening::Excerpt::capture(audio)?;
        self.lock().excerpts.insert(track, Arc::new(excerpt));
        Ok(())
    }
    /// Keep a level grid for `view_audio` while the job has room for it. A
    /// track that does not fit is left out; `view_audio` names those kept.
    pub fn keep_view(&self, track: Option<u64>, audio: &DecodedAudio) -> Result<(), String> {
        let grid = view::Grid::measure(audio, &self.cancel)?;
        let views = &mut self.lock().views;
        let used: usize = views.values().map(|g| g.bytes()).sum();
        if used + grid.bytes() <= view::JOB_BYTES {
            views.insert(track, Arc::new(grid));
        }
        Ok(())
    }
    pub fn plan(&self, ids: Vec<u64>) {
        self.lock().planned = ids;
    }
    pub fn begin(&self, id: u64) {
        self.lock().active = Some(id);
    }
    pub fn stem(&self, id: u64) -> Option<Measured> {
        self.lock().stems.get(&id).cloned()
    }
    pub fn save_stem(&self, s: Measured) {
        self.lock().stems.insert(s.row.track_id, s);
    }
}

struct Job {
    id: String,
    snapshot: Project,
    steady: Steady,
    path: Option<PathBuf>,
    revision: (u64, u64),
    args: Map<String, Value>,
    work: Arc<Worker>,
    started: Instant,
}
impl Drop for Job {
    fn drop(&mut self) {
        self.work.cancel.store(true, Ordering::Release);
    }
}

#[derive(Default)]
pub struct Jobs(VecDeque<Job>);

impl Jobs {
    /// The desktop can follow selection without an edit. Only synchronize
    /// those arm flags, never other changes in the live project.
    pub(crate) fn sync_followed_arming(&mut self, live: &Project) {
        for job in &mut self.0 {
            for track in &mut job.snapshot.tracks {
                if let Some(current) = live.track(track.id)
                    && track.armed != current.armed
                {
                    track.armed = current.armed;
                }
            }
        }
    }

    /// Snapshot for the desktop review panel. Measurements remain explicitly
    /// historical until result verifies the current media bytes.
    pub fn latest(&self, revision: (u64, u64)) -> Option<(Value, Option<Arc<Value>>)> {
        let job = self.0.front()?;
        let mut status = job.status(false).ok()?;
        if job.revision != revision || status["status"] == "stale" {
            status["status"] = json!("stale");
            // A check that never finished has no passage to repeat.
            status["can_recheck"] = json!(job.work.lock().report.is_some());
            return Some((status, None));
        }
        let report = job.work.lock().report.clone();
        Some((status, report))
    }
}
/// Hash actual bytes, including compact sampler, soundfont and pad references.
/// Project equality separately covers automation, routing, plugin state and timing.
fn digest(p: &Project, path: Option<&Path>, cancel: &AtomicBool) -> Result<[u8; 32], String> {
    let samples = daw_engine::sample_refs::project_sample_paths(p);
    let mut files = BTreeSet::new();
    for name in p
        .tracks
        .iter()
        .flat_map(|t| t.all_media_paths())
        .chain(samples.iter().map(String::as_str))
        .filter(|s| !s.is_empty())
    {
        files.insert(
            path.and_then(Path::parent)
                .unwrap_or(Path::new("."))
                .join(name),
        );
    }
    let mut hash = Sha256::new();
    let mut buf = vec![0; 131072];
    for file in files {
        let metadata = match file.metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                hash.update([0]);
                continue;
            }
            Err(e) => return Err(e.to_string()),
            Ok(m) if m.is_file() => m,
            _ => return Err("Expected regular audio media".into()),
        };
        hash.update([1]);
        hash.update(metadata.len().to_le_bytes());
        let mut f = std::fs::File::open(&file).map_err(|e| e.to_string())?;
        loop {
            if cancel.load(Ordering::Acquire) {
                return Err("cancelled".into());
            }
            let n = f.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            hash.update(&buf[..n]);
        }
        let end = file.metadata().map_err(|e| e.to_string())?;
        if end.len() != metadata.len() || end.modified().ok() != metadata.modified().ok() {
            return Err("Media changed while hashing".into());
        }
    }
    Ok(hash.finalize().into())
}

pub(super) fn render_batch(
    p: &Project,
    scratch: &Path,
    cfg: ExportConfig,
    opts: ExportOptions<'_>,
    tracks: &[&daw_core::Track],
    worker: &Worker,
) -> BTreeMap<u64, Result<ExportSummary, ExportError>> {
    std::thread::scope(|scope| {
        let handles: Vec<_> = tracks
            .iter()
            .filter(|t| !worker.lock().stems.contains_key(&t.id))
            .take(3)
            .map(|t| {
                let id = t.id;
                let tap = Tap::of(t);
                let out = scratch.join(format!("track-{id}.wav"));
                let render = move || match worker.outside(p, tap) {
                    Some(renderer) => renderer.render(p, &out, cfg, opts, tap),
                    None => outside::render_in_process(p, &out, cfg, opts, tap),
                };
                (id, scope.spawn(render))
            })
            .collect();
        handles
            .into_iter()
            .map(|(id, h)| (id, h.join().expect("native stem worker panicked")))
            .collect()
    })
}
fn run(
    w: &Worker,
    mut p: Project,
    path: Option<&Path>,
    mut args: Map<String, Value>,
    prior: Option<(Arc<Worker>, bool)>,
) -> Result<Arc<Value>, String> {
    let bytes = digest(&p, path, &w.cancel)?;
    {
        let mut s = w.lock();
        if s.digest.is_some_and(|v| v != bytes) {
            return Err("stale".into());
        }
        s.digest = Some(bytes);
    }
    if let Some((last, exact)) = prior {
        let previous = last.lock();
        if previous.digest == Some(bytes)
            && previous.phase == "complete"
            && let Some(report) = &previous.report
        {
            let mut state = w.lock();
            state.master = previous.master.clone();
            state.reused_master = state.master.is_some();
            if exact {
                state.excerpts.clone_from(&previous.excerpts);
                state.views.clone_from(&previous.views);
                state.cached = true;
                state.planned = previous.planned.clone();
                return Ok(report.clone());
            }
        }
    }
    let original = p.clone();
    if let (Some(start), Some(end)) = (args.remove("start_tick"), args.remove("end_tick")) {
        let region = &mut p.transport.loop_region;
        region.enabled = true;
        region.start_tick = start.as_u64().unwrap();
        region.end_tick = end.as_u64().unwrap();
        args.insert("range".into(), json!("loop"));
    }
    let report = bounce_with_stem_renderers(
        &p,
        path,
        &args,
        None,
        Some(w),
        export_tracks_to_wav,
        daw_engine::export_diagnostic_tracks_to_wav,
    )?;
    if digest(&original, path, &w.cancel)? != bytes {
        return Err("stale".into());
    }
    Ok(Arc::new(report))
}
impl Job {
    fn is_current(
        &self,
        revision: (u64, u64),
        p: &Project,
        now: &Steady,
        path: Option<&Path>,
    ) -> bool {
        self.revision == revision
            && same_song(&self.snapshot, &self.steady, p, now)
            && self.path.as_deref() == path
    }
    fn launch(&mut self, prior: Option<(Arc<Worker>, bool)>) -> Result<(), String> {
        let w = self.work.clone();
        w.cancel.store(false, Ordering::Release);
        {
            let mut s = w.lock();
            s.phase = "pending";
            s.error = None;
            s.elapsed = None;
            s.active = None;
        }
        let p = self.snapshot.clone();
        let path = self.path.clone();
        let args = self.args.clone();
        self.started = Instant::now();
        let start = self.started;
        std::thread::Builder::new()
            .name("overdaw-analysis".into())
            .spawn(move || {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run(&w, p, path.as_deref(), args, prior)
                }))
                .unwrap_or_else(|_| Err("Analysis worker stopped unexpectedly".into()));
                let mut s = w.lock();
                s.elapsed = Some(start.elapsed().as_secs_f64());
                s.active = None;
                if s.phase == "stale" {
                    return;
                }
                if w.cancel.load(Ordering::Acquire) {
                    s.phase = "cancelled";
                    return;
                }
                match outcome {
                    Err(e) if e == "stale" => s.phase = "stale",
                    Err(e) => {
                        s.error = Some(e);
                        s.phase = "failed";
                    }
                    Ok(v) => {
                        s.phase = if v["partial"] == true {
                            "partial"
                        } else if v["stem_coverage"]["failed"] != 0 {
                            "failed"
                        } else {
                            "complete"
                        };
                        s.report = Some(v);
                        if s.phase != "failed" {
                            s.stems.clear();
                        }
                    }
                }
            })
            .map_err(|e| {
                self.work.lock().phase = "failed";
                e.to_string()
            })?;
        Ok(())
    }
    fn status(&self, result: bool) -> Result<Value, String> {
        let s = self.work.lock();
        let measured = s
            .report
            .as_ref()
            .and_then(|r| r["stem_coverage"]["measured_ids"].as_array())
            .map(|v| v.iter().filter_map(Value::as_u64).collect::<Vec<_>>())
            .unwrap_or_else(|| s.stems.keys().copied().collect());
        let outstanding: Vec<_> = s
            .planned
            .iter()
            .filter(|id| !measured.contains(id))
            .collect();
        let mut out = json!({"job_id":self.id,"status":s.phase,"elapsed_seconds":s.elapsed.unwrap_or_else(||self.started.elapsed().as_secs_f64()),
            "cache_hit":s.cached,"master_cache_hit":s.reused_master,"error":s.error,"active_track":s.active,"master_done":s.master.is_some()||s.report.is_some(),
            "measured_ids":measured,"outstanding_ids":outstanding,"eligible":s.planned.len(),
            "cancel_requested":self.work.cancel.load(Ordering::Acquire)});
        if result
            && s.phase != "stale"
            && let Some(report) = &s.report
        {
            if Some(digest(
                &self.snapshot,
                self.path.as_deref(),
                &self.work.cancel,
            )?) != s.digest
            {
                drop(s);
                self.work.lock().phase = "stale";
                out["status"] = json!("stale");
            } else {
                out["report"] = report.as_ref().clone();
            }
        }
        Ok(out)
    }
}

/// For work that loads a song's plug-ins inside the app, which is limited to
/// OverDAW's own. Names a plug-in that stops it and a way round that the app
/// offers. Plug-ins that are bypassed or frozen never load, so they pass.
pub fn require_native(p: &Project) -> Result<(), String> {
    let mut others = outside::all(p);
    let Some((place, fx)) = others.next() else {
        return Ok(());
    };
    let name = outside::name(fx);
    let more = match others.count() {
        0 => String::new(),
        n => format!(" and {n} more"),
    };
    Err(format!(
        "This doesn't work with other companies' plug-ins yet, and the song has {name} on {place}{more}. \
         Right-click a track and choose Bounce in Place to turn it into audio without its plug-ins, \
         or bypass the plug-in. Undo brings it back afterwards."
    ))
}

/// Parameter values of other companies' plug-ins that have active
/// automation, without the automated ones, by track and plug-in.
///
/// Playback moves an automated value inside the plug-in's saved state, which
/// only the plug-in can read. Its remaining values tell a knob turned by the
/// user from a song that merely played.
type Steady = BTreeMap<(u64, u64), Vec<(u32, u64)>>;

fn steady(host: &mut impl LiveHostBackend, p: &Project) -> Steady {
    let mut steady = Steady::new();
    for (track, role, cfg, lanes) in outside::automated(p) {
        let Ok(params) = host.list_slot_params(track, role) else {
            // Not running, so nothing moves its state either.
            continue;
        };
        let values = params
            .iter()
            .filter(|param| !param.readonly && !lanes.contains(&param.id))
            .map(|param| (param.id, param.value.to_bits()))
            .collect();
        steady.insert((track, cfg.uid), values);
    }
    steady
}

/// The song with the saved value of every automated plug-in parameter blanked.
/// Playback writes the lane's current value into the plug-in's saved state,
/// so that value depends on where playback stopped. A render takes it from
/// the lane instead, which the comparison still covers.
fn without_automated_values(p: &Project, steady: &Steady) -> Project {
    fn blank(
        track: u64,
        cfg: &mut daw_core::ClapPluginConfig,
        lanes: &[daw_core::ParamLane],
        steady: &Steady,
    ) {
        if cfg.uid == 0 {
            return;
        }
        if steady.contains_key(&(track, cfg.uid)) {
            cfg.state_blob = Vec::new().into();
            return;
        }
        if !daw_engine::clap_host::is_builtin_bundle(Path::new(&cfg.bundle_path)) {
            return;
        }
        for lane in lanes {
            if lane.plugin_uid == cfg.uid
                && lane.lane.is_active()
                && let Some(state) =
                    crate::plugins::with_odp1_value(&cfg.state_blob, lane.param_id, 0.)
            {
                cfg.state_blob = state.into();
            }
        }
    }
    let mut p = p.clone();
    for track in &mut p.tracks {
        if track.param_automation.iter().any(|l| l.lane.is_active()) {
            let track = &mut **track;
            for cfg in track
                .clap_instrument
                .iter_mut()
                .chain(&mut track.clap_effects)
            {
                blank(track.id, cfg, &track.param_automation, steady);
            }
        }
    }
    for cfg in &mut p.master_effects {
        blank(
            daw_core::MASTER_BUS_ID,
            cfg,
            &p.master_param_automation,
            steady,
        );
    }
    p
}
fn same_song(a: &Project, a_steady: &Steady, b: &Project, b_steady: &Steady) -> bool {
    a == b
        || a_steady == b_steady
            && without_automated_values(a, a_steady) == without_automated_values(b, b_steady)
}

/// Whether an analysis of the current song is still running. A run of an
/// earlier version is retired here: its result can't be used, and waiting for
/// it would keep the edited song from being checked.
fn busy(
    jobs: &VecDeque<Job>,
    revision: (u64, u64),
    p: &Project,
    now: &Steady,
    path: Option<&Path>,
) -> bool {
    let mut busy = false;
    for job in jobs {
        let mut state = job.work.lock();
        if state.phase != "pending" {
            continue;
        }
        if job.is_current(revision, p, now, path) {
            busy = true;
        } else {
            state.phase = "stale";
            job.work.cancel.store(true, Ordering::Release);
        }
    }
    busy
}

/// A finished job, under the same project, revision and media checks as its
/// final analysis result.
fn finished<'a>(host: &'a mut impl LiveHostBackend, id: &str) -> Result<&'a Job, String> {
    let status = request(
        host,
        json!({"action":"result","job_id":id}).as_object().unwrap(),
    )?;
    if status["status"] != "complete" {
        return Err(format!("Analysis is {}", status["status"]));
    }
    host.memory()
        .analysis
        .0
        .iter()
        .find(|j| j.id == id)
        .ok_or_else(|| "Unknown or expired analysis job".into())
}

/// The song as the job rendered it, its tick range and the grids it kept.
pub(super) fn grids(
    host: &mut impl LiveHostBackend,
    id: &str,
) -> Result<(Project, (u64, u64), Views), String> {
    let job = finished(host, id)?;
    let state = job.work.lock();
    let render = &state.report.as_ref().ok_or("No report")?["render"];
    let tick = |k: &str| render[k].as_u64().ok_or("The render has no range");
    Ok((
        job.snapshot.clone(),
        (tick("start_tick")?, tick("end_tick")?),
        state.views.clone(),
    ))
}

pub fn excerpt(
    host: &mut impl LiveHostBackend,
    id: &str,
    track: Option<u64>,
) -> Result<Arc<listening::Excerpt>, String> {
    let job = finished(host, id)?;
    job.work.lock().excerpts.get(&track).cloned().ok_or_else(|| {
        "Start analysis_job with performance_excerpt:true. For a stem request exactly one stem_track_ids entry.".into()
    })
}

pub fn request(
    host: &mut impl LiveHostBackend,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    let action = args["action"].as_str().ok_or("action required")?;
    // Reuse settings only. Never reuse a stale report or quietly follow a
    // changed loop after an edit. A fresh job gets its own ID and media digest.
    if action == "recheck" {
        if args.len() != 2 {
            return Err("Use recheck with only job_id.".into());
        }
        let generation = host.edit_revision().0;
        let path = host.project_path().map(Path::to_owned);
        let mut settings = {
            let job = host
                .memory()
                .analysis
                .0
                .iter()
                .find(|j| {
                    args.get("job_id").and_then(Value::as_str) == Some(&j.id)
                        && j.revision.0 == generation
                        && j.path == path
                })
                .ok_or("Unknown analysis for this document.")?;
            let state = job.work.lock();
            let report = state
                .report
                .as_ref()
                .ok_or("Complete the original measurement first.")?;
            let mut settings = job.args.clone();
            settings.remove("range");
            for key in ["start_tick", "end_tick"] {
                settings.insert(key.into(), report["render"][key].clone());
            }
            settings
        };
        settings.insert("action".into(), json!("start"));
        settings.insert("fresh".into(), json!(true));
        let mut result = request(host, &settings)?;
        result["rechecked_job_id"] = args["job_id"].clone();
        result["revision"] = json!(host.edit_revision());
        return Ok(result);
    }
    if matches!(action, "start" | "result" | "resume") {
        host.prepare_analysis()?;
    }
    let revision = host.edit_revision();
    let path = host.project_path().map(Path::to_owned);
    let outside = host.outside_renderer();
    let mut p = host.project().clone();
    // Offline bounds never depend on the live cursor. Seeking a cue must
    // not invalidate its own measurements. Loop, tempo and meter still count.
    p.transport.playhead_tick = 0;
    p.transport.playing = false;
    let now = steady(host, &p);
    let jobs = &mut host.memory().analysis.0;
    if action == "start" {
        if args.contains_key("job_id") {
            return Err("start generates a job_id".into());
        }
        if busy(jobs, revision, &p, &now, path.as_deref()) {
            return Err("An analysis is already running".into());
        }
        if outside.is_none() {
            require_native(&p)?;
        }
        let mut settings = args.clone();
        settings.remove("action");
        let fresh = settings.remove("fresh") == Some(json!(true));
        settings.entry("musical_review").or_insert(json!(true));
        if settings.get("analyze_tracks") != Some(&json!(false))
            && !settings.contains_key("stem_track_ids")
        {
            settings.entry("stem_scope").or_insert(json!("tracks"));
        }
        if settings.contains_key("start_tick") || settings.contains_key("end_tick") {
            let tick = |k: &str| {
                settings
                    .get(k)
                    .and_then(Value::as_u64)
                    .ok_or("Supply both start_tick and end_tick")
            };
            let (a, b) = (tick("start_tick")?, tick("end_tick")?);
            if settings.contains_key("range") || a >= b || p.tempo_map().tick_to_seconds(b) > 86400.
            {
                return Err("Use an increasing section within 24 hours without range".into());
            }
        }
        // Even if the requested diagnostic subset or creative brief changes,
        // an identical render can supply Master statistics and section energy.
        let compatible = |j: &&Job| {
            !fresh
                && (["performance_excerpt", "view"]
                    .iter()
                    .all(|k| settings.get(*k) != Some(&Value::Bool(true)))
                    || j.args == settings)
                && same_song(&j.snapshot, &j.steady, &p, &now)
                && j.path == path
                && j.work.lock().phase == "complete"
                && [
                    "range",
                    "start_tick",
                    "end_tick",
                    "sample_rate",
                    "tail_secs",
                    "auto_plugin_tail",
                    "format",
                    "allow_missing_media",
                    "musical_review",
                ]
                .iter()
                .all(|k| j.args.get(*k) == settings.get(*k))
        };
        let previous = jobs
            .iter()
            .filter(compatible)
            .max_by_key(|j| j.args == settings)
            .map(|j| (j.work.clone(), j.args == settings));
        let mut job = Job {
            id: crate::generate_session_token().map_err(|e| e.to_string())?,
            snapshot: p,
            steady: now,
            path,
            revision,
            args: settings,
            work: Arc::new(Worker {
                cancel: Arc::default(),
                outside,
                state: Mutex::default(),
            }),
            started: Instant::now(),
        };
        job.launch(previous)?;
        jobs.push_front(job);
        jobs.truncate(4);
        return jobs[0].status(false);
    }
    if args.len() != 2 {
        return Err("Only action and job_id apply here".into());
    }
    if action == "resume" && busy(jobs, revision, &p, &now, path.as_deref()) {
        return Err("Another analysis is running".into());
    }
    let job = jobs
        .iter_mut()
        .find(|j| args.get("job_id").and_then(Value::as_str) == Some(&j.id))
        .ok_or("Unknown or expired analysis job")?;
    if !job.is_current(revision, &p, &now, path.as_deref()) {
        job.work.lock().phase = "stale";
        job.work.cancel.store(true, Ordering::Release);
    }
    match action {
        "cancel" if job.work.lock().phase == "pending" => {
            job.work.cancel.store(true, Ordering::Release)
        }
        "resume" if matches!(job.work.lock().phase, "cancelled" | "failed") => {
            job.work.lock().report = None;
            job.launch(None)?;
        }
        "resume" if job.work.lock().phase != "stale" => {
            return Err("Resume a cancelled or failed job".into());
        }
        _ => (),
    }
    job.status(action == "result")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::{call_tool, tests::TestHost};
    fn call(h: &mut TestHost, a: Value) -> Value {
        call_tool(h, "analysis_job", &a).unwrap()
    }
    fn finish(h: &mut TestHost, id: &Value) -> Value {
        for _ in 0..3000 {
            let v = call(h, json!({"action":"status","job_id":id}));
            if v["status"] != "pending" {
                return call(h, json!({"action":"result","job_id":id}));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("timeout")
    }
    #[test]
    fn performance_excerpt_is_explicit_cached_and_bound_to_the_song() {
        let mut h = TestHost::default();
        let t = h.project.tracks[0].id;
        let mut args = json!({"action":"start","start_tick":0,"end_tick":480,"stem_track_ids":[t],"tail_secs":0});
        let mut previous = Value::Null;
        for i in 0..3 {
            if i > 0 {
                args["performance_excerpt"] = json!(true);
            }
            let job = call(&mut h, args.clone());
            let id = &job["job_id"];
            let report = finish(&mut h, id);
            assert_eq!(report["status"], "complete", "{report}");
            let source = json!({"job_id":id,"track":t});
            let stats = call_tool(&mut h, "analyze_performance", &source);
            if i == 0 {
                assert!(stats.is_err());
                continue;
            }
            let stats = stats.unwrap();
            assert!(stats["frames"].as_u64().unwrap() > 0);
            assert!(stats.get("data").is_none());
            assert!(call_tool(&mut h, "listen_to_track", &source).is_err());
            assert!(excerpt(&mut h, id.as_str().unwrap(), None).is_ok());
            if i == 2 {
                assert_eq!(report["cache_hit"], true);
                assert_eq!(stats, previous);
                h.project.add_track("Edit").unwrap();
                assert!(call_tool(&mut h, "analyze_performance", &source).is_err());
            }
            previous = stats;
        }
    }

    #[test]
    fn all_pages_match_fresh_and_edits_expire() {
        let mut h = TestHost::default();
        for i in 0..17 {
            h.project.add_track(format!("Layer {i}")).unwrap();
        }
        let args = json!({"action":"start","start_tick":120,"end_tick":360,"tail_secs":0,"stem_render_mode":"full_graph"});
        let first = call(&mut h, args.clone());
        let cold = finish(&mut h, &first["job_id"]);
        assert_eq!(cold["status"], "complete", "{cold}");
        assert!(cold["measured_ids"].as_array().unwrap().len() > 16);
        assert_eq!(cold["report"]["partial"], false);
        assert!(cold["report"].get("wav_path").is_none());
        let second = call(&mut h, args.clone());
        let warm = finish(&mut h, &second["job_id"]);
        assert_eq!(warm["cache_hit"], true);
        let subset = call(
            &mut h,
            json!({"action":"start","start_tick":120,"end_tick":360,"tail_secs":0,"stem_track_ids":[1]}),
        );
        let sub = finish(&mut h, &subset["job_id"]);
        assert_eq!(sub["master_cache_hit"], true);
        assert_eq!(sub["cache_hit"], false);
        assert_eq!(sub["report"]["mix"], warm["report"]["mix"]);
        let mut fresh = args;
        fresh["fresh"] = json!(true);
        let third = call(&mut h, fresh);
        assert_eq!(warm["report"], finish(&mut h, &third["job_id"])["report"]);
        h.project.master_volume = 0.321;
        let stale = finish(&mut h, &second["job_id"]);
        assert_eq!(stale["status"], "stale");
        assert!(stale.get("report").is_none());
        let again = call(
            &mut h,
            json!({"action":"recheck","job_id":second["job_id"]}),
        );
        let report = finish(&mut h, &again["job_id"]);
        assert_eq!(report["status"], "complete", "{report}");
        assert_eq!(report["cache_hit"], false);
        assert_ne!(again["job_id"], second["job_id"]);
        assert_eq!(report["report"]["render"]["start_tick"], 120);
        assert_eq!(report["report"]["render"]["end_tick"], 360);
    }
    #[test]
    fn a_muted_track_is_not_limited_coverage() {
        let mut h = TestHost::default();
        let muted = h.project.tracks[0].id;
        let heard = h.project.add_track("Keys").unwrap();
        let clip = h.project.add_clip(heard, "Riff", 0, 1920).unwrap();
        h.project.add_note(heard, clip, 60, 90, 0, 480).unwrap();
        h.project.track_mut(muted).unwrap().muted = true;
        let mut coverage = |extra: Value| {
            let mut args = json!({"action":"start","start_tick":0,"end_tick":480,"tail_secs":0});
            args.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let job = call(&mut h, args);
            let result = finish(&mut h, &job["job_id"]);
            assert_eq!(result["status"], "complete", "{result}");
            result["report"]["musical_review"]["audio_coverage"].clone()
        };
        let whole = coverage(json!({}));
        assert_eq!(whole["inaudible_tracks_skipped"], json!([muted]));
        assert_eq!(whole["unmeasured_count"], 0);
        assert_eq!(whole["limited"], false, "{whole}");
        let part = coverage(json!({"stem_track_ids":[muted]}));
        assert_eq!(part["unmeasured_count"], 1);
        assert_eq!(part["limited"], true, "{part}");
    }
    #[test]
    fn only_a_finished_check_offers_a_recheck() {
        let mut h = TestHost::default();
        for finished in [false, true] {
            let job = call(
                &mut h,
                json!({"action":"start","start_tick":0,"end_tick":240,"tail_secs":0}),
            );
            if finished {
                assert_eq!(finish(&mut h, &job["job_id"])["status"], "complete");
            } else {
                call(&mut h, json!({"action":"cancel","job_id":job["job_id"]}));
                finish(&mut h, &job["job_id"]);
            }
            call_tool(
                &mut h,
                "set_tempo_meter_loop",
                &json!({"bpm":if finished {90} else {80}}),
            )
            .unwrap();
            let revision = h.edit_revision();
            let (status, _) = h.memory().analysis.latest(revision).unwrap();
            assert_eq!(status["status"], "stale");
            assert_eq!(status["can_recheck"], finished);
            let recheck = json!({"action":"recheck","job_id":job["job_id"]});
            assert_eq!(
                call_tool(&mut h, "analysis_job", &recheck).is_ok(),
                finished
            );
        }
    }
    #[test]
    fn same_size_replacement_expires_cached_media() {
        let dir = tempfile::tempdir().unwrap();
        let media = dir.path().join("detector.wav");
        let mut h = TestHost::default();
        let audio = |v| DecodedAudio::from_channels(48000, vec![v; 6000], vec![v; 6000], vec![]);
        daw_engine::write_audio_buffer_wav(&media, &audio(0.1)).unwrap();
        let track = h.project.tracks[0].id;
        call_tool(
            &mut h,
            "mount_plugin",
            &json!({"track":track,"plugin":"drum_rack"}),
        )
        .unwrap();
        call_tool(
            &mut h,
            "load_drum_rack_pad",
            &json!({"track":track,"pad":0,"sample_path":media}),
        )
        .unwrap();
        let job = call(
            &mut h,
            json!({"action":"start","start_tick":0,"end_tick":240,"tail_secs":0}),
        );
        let id = &job["job_id"];
        assert_eq!(finish(&mut h, id)["status"], "complete");
        let size = media.metadata().unwrap().len();
        daw_engine::write_audio_buffer_wav(&media, &audio(0.2)).unwrap();
        assert_eq!(size, media.metadata().unwrap().len());
        let stale = finish(&mut h, id);
        assert_eq!(stale["status"], "stale");
        assert!(stale.get("report").is_none());
    }
    #[test]
    fn automatic_record_arm_follows_selection_without_expiring_analysis() {
        let mut h = TestHost::default();
        let start = call(
            &mut h,
            json!({"action":"start","start_tick":0,"end_tick":240,"analyze_tracks":false,"tail_secs":0}),
        );
        let id = &start["job_id"];
        assert_eq!(finish(&mut h, id)["status"], "complete");
        h.project.tracks[0].armed = !h.project.tracks[0].armed;
        let live = h.project.clone();
        h.memory().sync_followed_arming(&live);
        assert_eq!(finish(&mut h, id)["status"], "complete");
        h.project.tracks[0].muted = true;
        assert_eq!(finish(&mut h, id)["status"], "stale");
    }

    #[test]
    fn cancel_resume_same_id() {
        let mut h = TestHost::default();
        let start = call(
            &mut h,
            json!({"action":"start","start_tick":0,"end_tick":480}),
        );
        let id = &start["job_id"];
        call(&mut h, json!({"action":"cancel","job_id":id}));
        assert_eq!(finish(&mut h, id)["status"], "cancelled");
        call(&mut h, json!({"action":"resume","job_id":id}));
        assert_eq!(finish(&mut h, id)["status"], "complete");
    }
    #[test]
    fn an_edit_during_a_check_lets_the_new_version_be_checked() {
        let mut h = TestHost::default();
        let args = json!({"action":"start","range":"song"});
        let first = call(&mut h, args.clone());
        // The same song is already being checked.
        let again = call_tool(&mut h, "analysis_job", &args).unwrap_err();
        assert!(again.contains("already running"), "{again}");

        h.project.master_volume = 0.321;
        let second = call(&mut h, args);
        assert_eq!(second["status"], "pending");
        let old = call(&mut h, json!({"action":"status","job_id":first["job_id"]}));
        assert_eq!(old["status"], "stale");
        assert_eq!(old["cancel_requested"], true, "the old run stops working");
        assert_eq!(finish(&mut h, &second["job_id"])["status"], "complete");
    }
    #[test]
    fn only_values_an_active_lane_drives_are_left_out_of_the_comparison() {
        let mut song = Project::demo_4bar();
        let state = |feedback, spread| {
            daw_plugins::preset_state(daw_plugins::DELAY_ID, &[(1, feedback), (2, spread)])
                .unwrap()
                .into()
        };
        let delay = daw_core::ClapPluginConfig {
            bundle_path: daw_core::BUILTIN_CLAP_BUNDLE.to_owned(),
            plugin_id: daw_plugins::DELAY_ID.to_owned(),
            state_blob: state(0.1, 0.5),
            ..Default::default()
        };
        let mut lane = daw_core::ParamLane {
            plugin_uid: 0,
            slot: 1,
            param_id: 1,
            name: "Feedback".into(),
            min: 0.,
            max: 0.95,
            stepped: false,
            lane: daw_core::AutomationLane {
                enabled: true,
                points: vec![],
            },
        };
        lane.lane.insert_point(0, 0.1);
        let track = song.track_mut(song.tracks[0].id).unwrap();
        track.clap_effects.push(delay.clone());
        track.param_automation.push(lane.clone());
        song.master_effects.push(delay);
        song.master_param_automation.push(lane);
        song.normalize_plugin_refs();
        assert_eq!(song.master_param_automation.len(), 1);
        let unchanged = |edit: &dyn Fn(&mut Project)| {
            let mut p = song.clone();
            edit(&mut p);
            same_song(&song, &Steady::new(), &p, &Steady::new())
        };
        assert!(unchanged(
            &|p| p.tracks[0].clap_effects[0].state_blob = state(0.7, 0.5)
        ));
        assert!(unchanged(
            &|p| p.master_effects[0].state_blob = state(0.7, 0.5)
        ));
        assert!(!unchanged(
            &|p| p.tracks[0].clap_effects[0].state_blob = state(0.1, 0.6)
        ));
        assert!(!unchanged(
            &|p| p.master_effects[0].state_blob = state(0.1, 0.6)
        ));
        assert!(!unchanged(&|p| p.tracks[0].param_automation[0]
            .lane
            .points[0]
            .value = 0.2));
        // A switched-off lane leaves the saved value in charge.
        song.tracks[0].param_automation[0].lane.enabled = false;
        let mut p = song.clone();
        p.tracks[0].clap_effects[0].state_blob = state(0.7, 0.5);
        assert!(!same_song(&song, &Steady::new(), &p, &Steady::new()));
    }
    #[test]
    fn other_companies_plugins_are_named_with_a_way_round() {
        let mut h = TestHost::default();
        let plugin = |name: &str| daw_core::ClapPluginConfig {
            plugin_id: "com.vendor.device".into(),
            plugin_name: name.into(),
            bundle_path: "/plugins/Vendor.clap".into(),
            ..Default::default()
        };
        h.project.tracks[0].name = "Kick".into();
        h.project.tracks[0]
            .clap_effects
            .push(plugin("Vendor Reverb"));
        let refusal = |h: &mut TestHost| {
            call_tool(h, "analysis_job", &json!({"action":"start"})).unwrap_err()
        };
        let one = refusal(&mut h);
        assert!(one.contains("has Vendor Reverb on Kick. "), "{one}");
        assert!(one.contains("Bounce in Place"), "{one}");
        h.project.master_effects.push(plugin("Vendor Limiter"));
        assert!(refusal(&mut h).contains("on Kick and 1 more. "));
        h.project.tracks[0].clap_effects.clear();
        h.project.master_effects[0].plugin_name.clear();
        assert!(refusal(&mut h).contains("com.vendor.device on the master. "));
    }
}
