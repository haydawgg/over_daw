//! Resolve sample media off the UI thread, before the single undoable mutation.
//! A batch has one worker and one shared decoded-frame budget.
use super::*;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

type Samples = Vec<(PathBuf, Arc<DecodedAudio>)>;
pub(super) type PreparedSamples = (mpsc::Receiver<Result<Samples, String>>, CancelGuard);

pub(super) struct CancelGuard(Arc<AtomicBool>);

impl Drop for CancelGuard {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

pub(super) struct PendingSamples {
    pub env: LiveRpcEnvelope,
    pub result: mpsc::Receiver<Result<Samples, String>>,
    pub _cancel: CancelGuard,
}

fn sample_paths(
    name: &str,
    args: &Value,
    memory: &daw_mcp::tools::SessionMemory,
) -> Result<BTreeMap<PathBuf, usize>, String> {
    let mut paths = BTreeMap::<PathBuf, usize>::new();
    let mut collect = |name: &str, args: &Value| -> Result<(), String> {
        let (path, limit) = match name {
            "load_sampler_instrument" | "place_audio_sample" => (
                memory
                    .timeline_sample_path(args.as_object().ok_or("Expected sample arguments")?)?,
                if name == "load_sampler_instrument" {
                    daw_plugins::sampler::MAX_SAMPLE_FRAMES
                } else {
                    daw_plugins::MAX_RACK_TOTAL_FRAMES
                },
            ),
            "load_drum_rack_pad" if args.get("clear").and_then(Value::as_bool) != Some(true) => {
                let Some(p) = args
                    .get("sample_path")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    return Ok(());
                };
                (p, daw_plugins::MAX_PAD_FRAMES)
            }
            _ => return Ok(()),
        };
        paths
            .entry(PathBuf::from(path))
            .and_modify(|n| *n = (*n).min(limit))
            .or_insert(limit);
        Ok(())
    };
    if name == "batch" {
        if let Some(actions) = args.get("actions").and_then(Value::as_array) {
            for action in actions {
                if let Some(tool) = action.get("tool").and_then(Value::as_str) {
                    collect(tool, &action["args"])?;
                }
            }
        }
    } else {
        collect(name, args)?;
    }
    Ok(paths)
}

fn decode(
    paths: BTreeMap<PathBuf, usize>,
    mut remaining: usize,
    cancel: &AtomicBool,
) -> Result<Samples, String> {
    let mut samples = Vec::new();
    for (path, limit) in paths {
        if cancel.load(Ordering::Relaxed) {
            return Err("Sample decode cancelled".into());
        }
        if !path.is_file() {
            return Err(format!("Sample is not a regular file: {}", path.display()));
        }
        let audio = daw_engine::audio_file::decode_audio_file_limited(&path, remaining.min(limit))
            .map_err(|err| format!("Could not decode {}: {err}", path.display()))?;
        remaining -= audio.frame_count();
        samples.push((path, audio));
    }
    Ok(samples)
}

impl DawApp {
    pub(super) fn prepare_samples(
        &self,
        ctx: &egui::Context,
        name: &str,
        args: &Value,
    ) -> Result<Option<PreparedSamples>, String> {
        self.coproducer_mutation_guard()?;
        if name == "batch" {
            if let Some(actions) = args.get("actions").and_then(Value::as_array)
                && actions.len() > daw_mcp::tools::MAX_BATCH_ACTIONS
            {
                return Err(format!(
                    "batch `actions` exceeds the limit of {} actions",
                    daw_mcp::tools::MAX_BATCH_ACTIONS
                ));
            }
            if let Some(dry_run) = args.get("dry_run")
                && !dry_run.is_boolean()
            {
                return Err("batch `dry_run` must be a boolean".into());
            }
        }
        // Apply uses the already resolved project, never re-open its media.
        if name == "batch" && args.get("preview_id").is_some() {
            return Ok(None);
        }
        let paths = sample_paths(name, args, &self.coproducer.memory)?;
        if paths.len() > daw_plugins::PAD_COUNT {
            return Err(format!(
                "Load at most {} distinct samples per request",
                daw_plugins::PAD_COUNT
            ));
        }
        // Cached inputs are subject to the same per-file and per-request
        // bounds as a fresh decode, even when a batch mixes pads and clips.
        let mut budget = daw_plugins::MAX_RACK_TOTAL_FRAMES;
        let mut uncached = BTreeMap::new();
        for (path, cap) in paths {
            if let Some(audio) = self.audio_cache.get_cached(&path) {
                let n = audio.frame_count();
                if n > cap.min(budget) {
                    return Err("Combined or per-file sample frame budget exceeded".into());
                }
                budget -= n;
            } else {
                uncached.insert(path, cap);
            }
        }
        if uncached.is_empty() {
            return Ok(None);
        }
        if budget == 0 {
            return Err("Combined sample frame budget exceeded".into());
        }
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancel);
        let wake = ctx.clone();
        std::thread::Builder::new()
            .name("overdaw-mcp-samples".into())
            .spawn(move || {
                let _ = tx.send(decode(uncached, budget, &flag));
                wake.request_repaint();
            })
            .map_err(|err| format!("Could not start sample worker: {err}"))?;
        Ok(Some((rx, CancelGuard(cancel))))
    }
}
