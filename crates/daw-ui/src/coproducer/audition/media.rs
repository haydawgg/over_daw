//! Bind an audition to the external media bytes used by its renders. Hashes
//! are private/session-local, never serialized or sent to the MCP client.
use super::*;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::{File, Metadata},
    io::Read,
    time::SystemTime,
};

pub(crate) const STALE: &str =
    "Audition media changed. Prepare and listen to a fresh comparison before applying.";
#[derive(Clone, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    change: (u64, u64, i64, i64),
    #[cfg(windows)]
    created: u64,
}
impl From<&Metadata> for Stamp {
    fn from(m: &Metadata) -> Self {
        Self {
            len: m.len(),
            modified: m.modified().ok(),
            #[cfg(unix)]
            change: {
                use std::os::unix::fs::MetadataExt;
                (m.dev(), m.ino(), m.ctime(), m.ctime_nsec())
            },
            #[cfg(windows)]
            created: {
                use std::os::windows::fs::MetadataExt;
                m.creation_time()
            },
        }
    }
}
type DigestBytes = [u8; 32];
type StampSet = Vec<Option<Stamp>>;
// A parked/muted source missing at review time must stay missing. The
// renderer remains the authority on whether a missing input is actually used.
fn read(path: &Path, cancel: &AtomicBool) -> Result<(Option<DigestBytes>, Option<Stamp>), String> {
    // Refuse non-regular media before open (e.g. a replaced FIFO must not stall a worker).
    match std::fs::metadata(path) {
        Ok(m) if !m.is_file() => {
            return Err(format!("Expected a regular audio file: {}", path.display()));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((None, None)),
        Err(e) => return Err(format!("Cannot verify {}: {e}", path.display())),
    }
    let mut f = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((None, None)),
        Err(e) => return Err(format!("Cannot verify {}: {e}", path.display())),
    };
    let meta = f.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err(format!("Expected regular audio file: {}", path.display()));
    }
    let stamp = Stamp::from(&meta);
    let mut hash = Sha256::new();
    let mut buf = vec![0; 128 * 1024];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("Audition cancelled".into());
        }
        let n = f
            .read(&mut buf)
            .map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    if std::fs::metadata(path)
        .ok()
        .as_ref()
        .map(Stamp::from)
        .as_ref()
        != Some(&stamp)
    {
        return Err(STALE.into());
    }
    Ok((Some(hash.finalize().into()), Some(stamp)))
}

#[derive(Default)]
pub(crate) struct Media {
    entries: Vec<(PathBuf, Option<DigestBytes>)>,
    stamps: StampSet,
    invalid: AtomicBool,
    changed: std::sync::Mutex<BTreeSet<PathBuf>>,
}
impl Media {
    pub(super) fn capture<'a>(
        projects: impl Iterator<Item = &'a Project>,
        origin: Option<&Path>,
        cancel: &AtomicBool,
    ) -> Result<Self, String> {
        let mut paths = BTreeSet::new();
        for p in projects {
            let samples = daw_engine::sample_refs::project_sample_paths(p);
            for name in p
                .tracks
                .iter()
                .flat_map(|t| {
                    t.playback_audio_clips()
                        .iter()
                        .map(|c| c.file_path.as_str())
                })
                .chain(samples.iter().map(String::as_str))
                .filter(|s| !s.is_empty())
            {
                let path = Path::new(name);
                paths.insert(if path.is_absolute() {
                    path.into()
                } else {
                    origin
                        .and_then(Path::parent)
                        .unwrap_or(Path::new("."))
                        .join(path)
                });
                if paths.len() > 8192 {
                    return Err("Too many unique assets to verify this comparison.".into());
                }
            }
        }
        let mut entries = Vec::with_capacity(paths.len());
        let mut stamps = Vec::with_capacity(paths.len());
        for p in paths {
            let (digest, stamp) = read(&p, cancel)?;
            entries.push((p, digest));
            stamps.push(stamp);
        }
        Ok(Self {
            entries,
            stamps,
            invalid: AtomicBool::new(false),
            changed: Default::default(),
        })
    }
    pub(super) fn changed_since<'a>(
        &'a self,
        previous: &'a Self,
    ) -> impl Iterator<Item = &'a PathBuf> {
        self.entries.iter().filter_map(move |(p, hash)| {
            previous
                .entries
                .binary_search_by(|(old, _)| old.cmp(p))
                .ok()
                .filter(|i| previous.entries[*i].1 != *hash)
                .map(|_| p)
        })
    }
    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    pub(super) fn merged(&self, other: &Self) -> Self {
        let mut by_path = std::collections::BTreeMap::new();
        for ((p, h), s) in self.entries.iter().zip(&self.stamps) {
            by_path.insert(p.clone(), (*h, s.clone()));
        }
        // Prefer freshly verified entries from the refined render when paths overlap.
        for ((p, h), s) in other.entries.iter().zip(&other.stamps) {
            by_path.insert(p.clone(), (*h, s.clone()));
        }
        let mut entries = Vec::with_capacity(by_path.len());
        let mut stamps = Vec::with_capacity(by_path.len());
        for (p, (h, s)) in by_path {
            entries.push((p, h));
            stamps.push(s);
        }
        Self {
            entries,
            stamps,
            invalid: AtomicBool::new(self.stale() || other.stale()),
            changed: Default::default(),
        }
    }
    pub(super) fn stale(&self) -> bool {
        self.invalid.load(Ordering::Relaxed)
    }
    fn fail<T>(&self) -> Result<T, String> {
        self.invalid.store(true, Ordering::Relaxed);
        Err(STALE.to_owned())
    }
    fn verify(&self, cancel: &AtomicBool) -> Result<StampSet, String> {
        if self.stale() {
            return Err(STALE.into());
        }
        let mut stamps = vec![];
        for (path, expected) in &self.entries {
            let (actual, stamp) = match read(path, cancel) {
                Ok(v) => v,
                Err(e) => {
                    if !cancel.load(Ordering::Relaxed) {
                        self.invalid.store(true, Ordering::Relaxed);
                    }
                    return Err(e);
                }
            };
            if actual != *expected {
                if let Ok(mut files) = self.changed.lock() {
                    files.insert(path.clone());
                }
                return self.fail();
            }
            stamps.push(stamp);
        }
        Ok(stamps)
    }
    // Cover replacement while the worker result was queued. This is only
    // called at a user operation boundary, never in the draw loop.
    fn check_stamps(&self, stamps: &StampSet) -> Result<(), String> {
        if self
            .entries
            .iter()
            .zip(stamps)
            .any(|((p, _), s)| std::fs::metadata(p).ok().as_ref().map(Stamp::from) != *s)
        {
            return self.fail();
        }
        Ok(())
    }
    pub(super) fn check_current_stamps(&self) -> Result<(), String> {
        if self.stale() {
            return Err(STALE.into());
        }
        self.check_stamps(&self.stamps)
    }
    pub(super) fn recheck(&self, cancel: &AtomicBool) -> Result<(), String> {
        self.check_stamps(&self.verify(cancel)?)
    }
}

pub(crate) enum Request {
    Desktop(String, Vec<String>),
    /// The desktop "Preview combination" button, with its `parts` arguments.
    Combine(Value),
    Rpc(LiveRpcEnvelope),
}
pub(crate) struct Pending {
    request: Request,
    checks: Vec<(String, Arc<Media>)>,
    rx: mpsc::Receiver<Result<Vec<StampSet>, String>>,
    cancel: Arc<AtomicBool>,
}

pub(in crate::coproducer) fn cancel_pending(p: &mut Option<Pending>) {
    if let Some(p) = p.take() {
        p.cancel.store(true, Ordering::Relaxed);
    }
}
impl DawApp {
    pub(in crate::coproducer) fn verify_apply_media(&self, id: &str) -> Result<(), String> {
        if let Some(media) = self.coproducer.reviewed_media.get(id) {
            if media.stale() {
                return Err(STALE.into());
            }
            if !self
                .coproducer
                .checked_media
                .as_ref()
                .is_some_and(|m| Arc::ptr_eq(m, media))
            {
                media.recheck(&AtomicBool::new(false))?;
            }
        }
        Ok(())
    }
    /// Fast metadata-only check for polling and in-place A/B playback switches.
    /// Committing actions still run full SHA-256 verification via `media_for_rpc`.
    pub(in crate::coproducer) fn check_stamps_for_rpc(
        &self,
        tool: Option<&str>,
        args: &Value,
    ) -> Result<(), (String, String)> {
        let fast = match tool {
            Some("get_preview_status") => true,
            Some("audition_preview") => {
                if args["action"] == "status"
                    && self.coproducer.audition.as_ref().is_some_and(|a| {
                        args["preview_id"]
                            .as_str()
                            .is_some_and(|id| a.index(id).is_some())
                            && !matches!(a.result, Some(Ok(_)))
                    })
                {
                    return Ok(());
                }
                matches!(
                    args["action"].as_str(),
                    Some("status" | "original" | "proposed" | "solo")
                )
            }
            _ => false,
        };
        if !fast {
            return Ok(());
        }
        let Some(id) = args["preview_id"].as_str() else {
            return Ok(());
        };
        if let Some(media) = self.coproducer.reviewed_media.get(id)
            && let Err(e) = media.check_current_stamps()
        {
            return Err((id.to_owned(), e));
        }
        Ok(())
    }
    pub(in crate::coproducer) fn media_for_rpc(
        &self,
        tool: Option<&str>,
        args: &Value,
    ) -> Vec<(String, Arc<Media>)> {
        let mut checks: Vec<(String, Arc<Media>)> = Vec::new();
        let mut push = |id: &str| {
            if let Some(media) = self.coproducer.reviewed_media.get(id)
                && !checks.iter().any(|(_, m)| Arc::ptr_eq(m, media))
            {
                checks.push((id.to_owned(), media.clone()));
            }
        };
        match tool {
            Some("apply_preview") => {
                if let Some(id) = args["preview_id"].as_str() {
                    push(id);
                }
            }
            Some("batch") if args.get("preview_id").is_some() => {
                if let Some(id) = args["preview_id"].as_str() {
                    push(id);
                }
            }
            Some("combine_directions") => {
                if let Some(parts) = args["parts"].as_array() {
                    for part in parts {
                        if let Some(id) = part["preview_id"].as_str() {
                            push(id);
                        }
                    }
                }
            }
            Some("audition_preview")
                if matches!(
                    args["action"].as_str(),
                    Some("parts" | "correct" | "refine")
                ) =>
            {
                if let Some(id) = args["preview_id"].as_str() {
                    push(id);
                }
            }
            _ => {}
        }
        checks
    }
    pub(in crate::coproducer) fn start_media_check(
        &mut self,
        ctx: &egui::Context,
        checks: Vec<(String, Arc<Media>)>,
        request: Request,
    ) {
        let (tx, rx) = mpsc::channel();
        let list: Vec<Arc<Media>> = checks.iter().map(|(_, m)| m.clone()).collect();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let wake = ctx.clone();
        if let Err(e) = std::thread::Builder::new()
            .name("coproducer-check-media".into())
            .spawn(move || {
                let mut stamps = Vec::with_capacity(list.len());
                let res = (|| {
                    for m in &list {
                        stamps.push(m.verify(&flag)?);
                    }
                    Ok(stamps)
                })();
                let _ = tx.send(res);
                wake.request_repaint();
            })
        {
            let e = format!("Could not verify source audio: {e}");
            match request {
                Request::Rpc(env) => reject(env, e),
                Request::Desktop(..) | Request::Combine(_) => {
                    self.set_status(e, true, self.last_ui_time);
                }
            }
            return;
        }
        self.coproducer.media_check = Some(Pending {
            request,
            checks,
            rx,
            cancel,
        });
    }
    pub(in crate::coproducer) fn poll_media_check(
        &mut self,
        ctx: &egui::Context,
        ui_time: f64,
    ) -> bool {
        let Some(pending) = self.coproducer.media_check.take() else {
            return false;
        };
        let checked = match pending.rx.try_recv() {
            Ok(r) => r.and_then(|stamps| {
                for ((_, media), s) in pending.checks.iter().zip(&stamps) {
                    media.check_stamps(s)?;
                }
                Ok(())
            }),
            Err(mpsc::TryRecvError::Empty) => {
                self.coproducer.media_check = Some(pending);
                return true;
            }
            Err(_) => Err("Source verification worker stopped".into()),
        };
        let checked = checked.and_then(|_| {
            if pending.checks.iter().all(|(id, media)| {
                self.coproducer
                    .reviewed_media
                    .get(id)
                    .is_some_and(|m| Arc::ptr_eq(m, media))
            }) {
                Ok(())
            } else {
                Err("Comparison changed. Review the current direction.".into())
            }
        });
        if checked.is_err() {
            for (_, media) in &pending.checks {
                if let Ok(mut paths) = media.changed.lock() {
                    self.coproducer.refresh_paths.append(&mut paths);
                }
            }
        }
        if checked.is_ok()
            && let Some((_, last)) = pending.checks.last()
        {
            self.coproducer.checked_media = Some(last.clone());
        }
        let primary_id = pending
            .checks
            .first()
            .map(|(id, _)| id.as_str())
            .unwrap_or("");
        match pending.request {
            Request::Rpc(env) if env.try_start() => match checked {
                Ok(()) => self.dispatch_verified_rpc(ctx, env, ui_time),
                Err(e)
                    if env.request.params["name"] == "get_preview_status"
                        || (env.request.params["name"] == "audition_preview"
                            && env.request.params["arguments"]["action"] == "status") =>
                {
                    let _ = env.reply_tx.send(Some(tool_call_response(
                        env.request.id.unwrap_or(Value::Null),
                        Ok(json!({"status":"stale","preview_id":primary_id,"reason":e})),
                    )));
                }
                Err(e) => reject(env, e),
            },
            Request::Rpc(_) => {}
            Request::Combine(args) => {
                if let Err(e) = checked.and_then(|()| self.combine_directions(ctx, &args).map(drop))
                {
                    self.coproducer.record_activity(&e);
                    self.set_status(e, true, ui_time);
                }
            }
            Request::Desktop(id, overrides) => match checked.and_then(|()| {
                daw_mcp::tools::accept_reviewed_preview(
                    &mut DawAppMcpAdapter { app: self, ui_time },
                    &id,
                    &overrides,
                )
                .map(|_| ())
            }) {
                Ok(()) => self.cancel_audition(),
                Err(e) => {
                    self.coproducer.record_activity(&e);
                    self.set_status(e, true, ui_time);
                }
            },
        }
        self.coproducer.checked_media = None;
        ctx.request_repaint();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn desktop_apply_still_revalidates_after_stopping_an_ordinary_audition() {
        use daw_mcp::tools::call_tool_with_discovery;
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("take.wav");
        let write = |sign: f32| {
            let mut w = hound::WavWriter::create(
                &p,
                hound::WavSpec {
                    channels: 2,
                    sample_rate: 48000,
                    bits_per_sample: 16,
                    sample_format: hound::SampleFormat::Int,
                },
            )
            .unwrap();
            for i in 0..6000 {
                let v = (sign * 10000. * (i as f32 * 0.02).sin()) as i16;
                w.write_sample(v).unwrap();
                w.write_sample(v).unwrap()
            }
            w.finalize().unwrap()
        };
        write(1.);
        let mut app = DawApp::new();
        app.coproducer.read_only = false;
        let t = app.project.tracks[0].id;
        let c = app
            .project
            .add_audio_clip(t, "Vocal", p.display().to_string(), 0, 960)
            .unwrap();
        let call = |app: &mut DawApp, name: &str, args: Value| {
            call_tool_with_discovery(&mut DawAppMcpAdapter { app, ui_time: 0. }, name, &args)
        };
        let preview=call(&mut app,"batch",json!({"dry_run":true,"actions":[{"tool":"edit_audio_clips","args":{"track":t,"clip_id":c,"operation":"gain","gain":0.7}}]})).unwrap();
        let id = preview["preview_id"].as_str().unwrap();
        let ctx = egui::Context::default();
        app.audition_with(
            &ctx,
            &json!({"action":"prepare","preview_id":id,"bars":1}),
            |job, _| daw_mcp::analysis::bounce_and_analyze_project(&job.project, None, &job.args),
        )
        .unwrap();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !app.coproducer.reviewed_media.contains_key(id) {
            app.poll_audition();
            assert!(
                std::time::Instant::now() < until,
                "audition failed or timed out"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        app.cancel_audition();
        write(-1.);
        let before = app.project.clone();
        let msg = call(&mut app, "apply_preview", json!({"preview_id":id})).unwrap_err();
        assert!(msg.contains("fresh comparison"), "{msg}");
        assert_eq!(app.project, before);
        assert_eq!(app.edits.undo_len(), 0);
    }
    #[test]
    fn equal_length_equal_mtime_overwrite_invalidates_approval_until_fresh_review() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vocal.wav");
        std::fs::write(&path, b"take-one").unwrap();
        let oldtime = std::fs::metadata(&path).unwrap().modified().unwrap();
        let cancel = AtomicBool::new(false);
        let fresh = || {
            let (digest, stamp) = read(&path, &cancel).unwrap();
            Media {
                entries: vec![(path.clone(), digest)],
                stamps: vec![stamp],
                invalid: AtomicBool::new(false),
                changed: Default::default(),
            }
        };
        let guard = fresh();
        guard.recheck(&cancel).unwrap();
        std::fs::write(&path, b"take-two").unwrap();
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(oldtime)
            .unwrap();
        assert!(
            guard
                .recheck(&cancel)
                .unwrap_err()
                .contains("fresh comparison")
        );
        assert!(guard.stale());
        std::fs::write(&path, b"take-one").unwrap();
        assert!(guard.recheck(&cancel).is_err());
        fresh().recheck(&cancel).unwrap();
        std::fs::remove_file(&path).unwrap();
        let missing = fresh();
        std::fs::write(path, b"restored").unwrap();
        assert!(missing.recheck(&cancel).is_err());
    }

    #[test]
    fn media_merged_preserves_both_receipts_and_fast_stamps() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.wav");
        let b = dir.path().join("b.wav");
        std::fs::write(&a, b"alpha").unwrap();
        std::fs::write(&b, b"bravo").unwrap();
        let cancel = AtomicBool::new(false);
        let read_one = |p: &Path| {
            let (d, s) = read(p, &cancel).unwrap();
            Media {
                entries: vec![(p.to_path_buf(), d)],
                stamps: vec![s],
                invalid: AtomicBool::new(false),
                changed: Default::default(),
            }
        };
        let m1 = read_one(&a);
        let m2 = read_one(&b);
        let merged = m1.merged(&m2);
        assert_eq!(merged.entries.len(), 2);
        merged.check_current_stamps().unwrap();
        std::fs::write(&b, b"bravo-longer").unwrap();
        assert!(merged.check_current_stamps().is_err());
        assert!(merged.stale());
    }
}
