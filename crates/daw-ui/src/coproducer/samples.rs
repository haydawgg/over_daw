//! Resolve pad media off the UI thread, before the single undoable mutation.
//! A batch has one worker and one shared decoded-frame budget.
use super::*;
use std::collections::BTreeSet;
use std::path::PathBuf;

type Samples = Vec<(PathBuf, Arc<DecodedAudio>)>;

pub(super) struct PendingSamples {
    pub env: LiveRpcEnvelope,
    pub result: mpsc::Receiver<Result<Samples, String>>,
}

fn sample_paths(name: &str, args: &Value) -> BTreeSet<PathBuf> {
    let mut paths = BTreeSet::new();
    let mut collect = |name: &str, args: &Value| {
        if name == "load_drum_rack_pad"
            && args.get("clear").and_then(Value::as_bool) != Some(true)
            && let Some(path) = args.get("sample_path").and_then(Value::as_str)
            && !path.trim().is_empty()
        {
            paths.insert(PathBuf::from(path.trim()));
        }
    };
    if name == "batch" {
        if let Some(actions) = args.get("actions").and_then(Value::as_array) {
            for action in actions {
                if let Some(tool) = action.get("tool").and_then(Value::as_str) {
                    collect(tool, &action["args"]);
                }
            }
        }
    } else {
        collect(name, args);
    }
    paths
}

fn decode(paths: BTreeSet<PathBuf>) -> Result<Samples, String> {
    let mut remaining = daw_plugins::MAX_RACK_TOTAL_FRAMES;
    let mut samples = Vec::new();
    for path in paths {
        if !path.is_file() {
            return Err(format!("Sample is not a regular file: {}", path.display()));
        }
        let audio = daw_engine::audio_file::decode_audio_file_limited(
            &path,
            remaining.min(daw_plugins::MAX_PAD_FRAMES),
        )
        .map_err(|err| format!("Could not decode {}: {err}", path.display()))?;
        remaining -= audio.left_slice().len();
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
    ) -> Result<Option<mpsc::Receiver<Result<Samples, String>>>, String> {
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
        let mut paths = sample_paths(name, args);
        paths.retain(|p| self.audio_cache.get_cached(p).is_none());
        if paths.is_empty() {
            return Ok(None);
        }
        if paths.len() > daw_plugins::PAD_COUNT {
            return Err(format!(
                "Load at most {} new samples per request",
                daw_plugins::PAD_COUNT
            ));
        }
        let (tx, rx) = mpsc::channel();
        let wake = ctx.clone();
        std::thread::Builder::new()
            .name("overdaw-mcp-samples".into())
            .spawn(move || {
                let _ = tx.send(decode(paths));
                wake.request_repaint();
            })
            .map_err(|err| format!("Could not start sample worker: {err}"))?;
        Ok(Some(rx))
    }
}
