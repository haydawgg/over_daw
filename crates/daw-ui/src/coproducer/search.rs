//! A read-only search must not run a directory iterator in the app's frame loop.
use super::{DawApp, LiveRpcEnvelope, Map, Value, egui, reject, tool_call_response};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};

pub(super) struct PendingSearch {
    cancel: Arc<AtomicBool>,
    generation: u64,
    result: mpsc::Receiver<(LiveRpcEnvelope, Result<Value, String>)>,
}
impl Drop for PendingSearch {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

impl DawApp {
    pub(super) fn poll_sample_search(&mut self) {
        let Some(pending) = self.coproducer.search.as_ref() else {
            return;
        };
        if pending.generation != self.doc.generation {
            self.coproducer.search = None;
            return;
        }
        match pending.result.try_recv() {
            Ok((env, reply)) if env.try_start() => {
                if let Ok(ref value) = reply {
                    self.coproducer.memory.remember_sample_search(value);
                }
                let _ = env.reply_tx.send(Some(tool_call_response(
                    env.request.id.unwrap_or(Value::Null),
                    reply,
                )));
            }
            Err(mpsc::TryRecvError::Empty) => return,
            _ => {}
        }
        self.coproducer.search = None;
    }

    pub(super) fn start_sample_search(&mut self, env: LiveRpcEnvelope, ctx: &egui::Context) {
        if !env.is_pending() {
            return;
        }
        if self.coproducer.search.is_some() {
            return reject(env, "A sample search is already running".into());
        }
        let args = match env.request.params.get("arguments") {
            Some(Value::Object(args)) => args.clone(),
            None | Some(Value::Null) => Map::new(),
            _ => return reject(env, "tool arguments must be a JSON object".into()),
        };
        let cached = if args
            .get("folder")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
            || args.get("favorites_only") == Some(&Value::Bool(true))
        {
            vec![]
        } else {
            self.samples.files.clone()
        };
        let folders = self.samples.folders.clone();
        let favorites = self.samples.favorites.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let abort = Arc::clone(&cancel);
        let (tx, result) = mpsc::channel();
        let wake = ctx.clone();
        let reply = env.reply_tx.clone();
        let id = env.request.id.clone().unwrap_or(Value::Null);
        match std::thread::Builder::new()
            .name("overdaw-sample-search".into())
            .spawn(move || {
                let data = daw_mcp::tools::search_sample_library_cancellable(
                    &folders,
                    &cached,
                    &favorites,
                    &args,
                    || abort.load(Ordering::Acquire) || !env.is_pending(),
                );
                let _ = tx.send((env, data));
                wake.request_repaint();
            }) {
            Ok(_) => {
                self.coproducer.search = Some(PendingSearch {
                    generation: self.doc.generation,
                    cancel,
                    result,
                })
            }
            Err(e) => {
                let _ = reply.send(Some(tool_call_response(
                    id,
                    Err(format!("Could not start sample search: {e}")),
                )));
            }
        }
    }
}
