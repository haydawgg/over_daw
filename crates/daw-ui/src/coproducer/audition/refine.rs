//! Verify a private revision while the last approved-for-listening set
//! stays available. Only replace its slot once both audio guards pass.
use super::*;
use daw_mcp::tools::{MidiVoice, Refinement};

struct Outcome {
    winner: Option<(Comparison, Refinement)>,
    attempts: Vec<Value>,
}

pub(super) struct Pending {
    index: usize,
    rx: mpsc::Receiver<Result<Outcome, String>>,
    cancel: Arc<AtomicBool>,
}
impl Drop for Pending {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}
#[derive(Default)]
pub(super) struct State {
    pub pending: Option<Pending>,
    pub report: Value,
}

impl DawApp {
    pub(super) fn refine_with(
        &mut self,
        ctx: &egui::Context,
        args: &Value,
        render: fn(McpBounce, &AtomicBool) -> Result<Value, String>,
    ) -> Result<Value, String> {
        self.coproducer_mutation_guard()?;
        let id = args["preview_id"].as_str().ok_or("Choose a combination.")?;
        self.check_direction(id)?;
        let a = self
            .coproducer
            .audition
            .as_ref()
            .filter(|a| a.compare_all)
            .ok_or("Compare all before refining.")?;
        let index = a.index(id).ok_or("Combination expired")?;
        let active = self
            .coproducer
            .preview
            .as_ref()
            .ok_or("Preview unavailable")?;
        let choices = self.coproducer.memory.directions(active);
        if !a
            .ids
            .iter()
            .map(String::as_str)
            .eq(choices.iter().map(|p| p.id()))
        {
            return Err("Compare all directions again.".into());
        }
        let parent = choices[index - 1];
        let range = a.range;
        let search = args.get("goal").and_then(Value::as_str);
        let audio = a
            .result
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .ok_or("Wait for verification.")?;
        let source_media = audio.media.clone();
        let accepted: Vec<_> = audio.versions.iter().map(|v| v.blocked.is_none()).collect();
        let (trials, edit, baseline) = if let Some(goal) = search {
            let baseline = audio.versions[index].mix["performance"][goal]
                .as_f64()
                .ok_or("Insufficient audio for this goal.")?;
            let trials = parent.performance_trials(
                args["track"].as_u64().ok_or("Choose track.")?,
                args["clip_id"].as_u64().ok_or("Choose clip.")?,
                range,
                goal,
                args["max_iterations"].as_u64().unwrap_or(2),
            )?;
            (trials, range, baseline)
        } else {
            if parent.combined_range() != Some(a.range) {
                return Err("Choose a verified combination to refine.".into());
            }
            let meter = self.project.signature_map();
            let start = args
                .get("start")
                .map(|v| daw_mcp::music::parse_position(v, &meter))
                .transpose()?
                .unwrap_or(a.range[0]);
            let end = if let Some(bars) = args.get("bars") {
                // Count the first partial bar once, just as in the inclusive bar picker.
                meter.shift_bars(
                    meter.bar_tick(meter.bar_index(start)),
                    bars.as_i64()
                        .filter(|v| (1..=8).contains(v))
                        .ok_or("Choose 1–8 bars.")?,
                )
            } else {
                a.range[1]
            };
            let track = args["track"].as_u64().ok_or("Choose a MIDI track.")?;
            let voice: MidiVoice = serde_json::from_value(args["voice"].clone())
                .map_err(|_| "Choose one part to refine.")?;
            let method = args["method"]
                .as_str()
                .ok_or("Choose a refinement method.")?;
            let revision = parent.refine(track, voice, [start, end], method, args.get("notes"))?;
            (vec![revision], [start, end], 0.)
        };
        let mut report = trials[0].report().clone();
        let goal = search.map(str::to_owned);
        let mut projects = vec![parent.projects().0.clone()];
        let mut briefs = Vec::new();
        for p in choices {
            let target = p.id() == id;
            projects.push(p.projects().1.clone());
            briefs.push(critique::Brief {
                focus: p.part_feedback().cloned(),
                combination: p.combined_range().is_some(),
                letter: p.direction(),
                exact: true,
                goals: p.intent().to_vec(),
                preserve: p.preserve().clone(),
                proposal: p.original_proposal().clone(),
                locked_parent: if target {
                    Some((parent.projects().1.clone(), edit))
                } else {
                    p.locked_parent().cloned()
                },
            });
        }
        let origin = self.doc.path.clone();
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let cache = self.coproducer.render_cache.for_worker(render);
        let wake = ctx.clone();
        let run = move || -> Result<Outcome, String> {
            let mut attempts = Vec::new();
            for trial in trials {
                if flag.load(Ordering::Relaxed) {
                    return Err("Revision cancelled.".into());
                }
                projects[index] = trial.project().clone();
                briefs[index - 1].proposal = trial.project().clone();
                briefs[index - 1].focus = trial.report().get("feedback").cloned();
                let audio = render_comparison(
                    projects.clone(),
                    Some(briefs.clone()),
                    origin.clone(),
                    range,
                    &flag,
                    cache.clone(),
                    render,
                )?;
                if let Some(goal) = &goal {
                    if source_media.stale()
                        || audio.media.changed_since(&source_media).next().is_some()
                    {
                        return Err(media::STALE.into());
                    }
                    let candidate = &audio.versions[index];
                    let value = candidate.mix["performance"][goal].as_f64();
                    let mut reason = performance::blocker(candidate, goal);
                    if accepted
                        .iter()
                        .zip(&audio.versions)
                        .enumerate()
                        .any(|(i, (&ok, v))| i != index && ok && v.blocked.is_some())
                    {
                        reason = Some("Would invalidate another verified choice.".into());
                    }
                    attempts.push(json!({
                        "step":trial.report()["step"], "value":value,
                        "baseline":baseline, "blocker":reason
                    }));
                    // Prefer the smallest verified change that meets the goal.
                    if reason.is_some()
                        || value.is_none_or(|v| v - baseline < performance::threshold(goal))
                    {
                        continue;
                    }
                }
                return Ok(Outcome {
                    winner: Some((audio, trial)),
                    attempts,
                });
            }
            Ok(Outcome {
                winner: None,
                attempts,
            })
        };
        std::thread::Builder::new()
            .name("coproducer-refine".into())
            .spawn(move || {
                let _ = tx.send(run());
                wake.request_repaint();
            })
            .map_err(|e| e.to_string())?;
        let state = &mut self.coproducer.audition.as_mut().unwrap().refine;
        report["status"] = json!("rendering");
        state.report = report;
        state.report["preview_id"] = json!(id);
        state.pending = Some(Pending { index, rx, cancel });
        Ok(state.report.clone())
    }
}

impl Audition {
    pub(super) fn poll_revision(
        &mut self,
        active: &mut daw_mcp::tools::BatchPreview,
        memory: &mut daw_mcp::tools::SessionMemory,
    ) -> bool {
        let Some(job) = self.refine.pending.as_ref() else {
            return false;
        };
        let result = match job.rx.try_recv() {
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(_) => Err("Revision worker stopped.".into()),
            Ok(r) => r,
        };
        let job = self.refine.pending.take().unwrap();
        let installed = result.and_then(|outcome| {
            let Some((audio, revision)) = outcome.winner else {
                self.refine.report["attempts"] = json!(outcome.attempts);
                return Ok(None);
            };
            self.refine.report = revision.report().clone();
            if !outcome.attempts.is_empty() {
                self.refine.report["attempts"] = json!(outcome.attempts);
            }
            if let Some(reason) = &audio.versions[job.index].blocked {
                return Err(reason.clone());
            }
            let new = memory.install_refinement(active, revision)?;
            self.ids[job.index - 1] = new.clone();
            self.parts = None;
            self.result = Some(Ok(audio));
            Ok(Some(new))
        });
        match installed {
            Ok(None) => {
                self.refine.report["status"] = json!("unchanged");
                self.refine.report["reason"] =
                    json!("No verified improvement. The parent is still available.");
                false
            }
            Ok(Some(id)) => {
                self.refine.report["status"] = json!("ready");
                self.refine.report["preview_id"] = json!(id);
                true
            }
            Err(reason) => {
                self.refine.report["status"] = json!("failed");
                self.refine.report["reason"] = json!(reason);
                false
            }
        }
    }
}

#[derive(Clone)]
struct Choice {
    track: u64,
    voice: MidiVoice,
    first: u64,
    last: u64,
    method: &'static str,
}

pub(super) fn panel(
    ui: &mut egui::Ui,
    preview: &daw_mcp::tools::BatchPreview,
    range: [u64; 2],
) -> Option<Value> {
    let key = ui
        .scope_id()
        .with(("lock-refine", preview.direction(), range));
    let mut request = None;
    egui::CollapsingHeader::new("Lock and refine")
        .id_salt(key)
        .show(ui, |ui| {
            let project = preview.projects().1;
            let meter = project.signature_map();
            let first = meter.bar_index(range[0]) + 1;
            let last = meter.bar_index(range[1] - 1) + 1;
            let tracks: Vec<_> = preview
                .part_tracks()
                .into_iter()
                .filter_map(|id| project.track(id))
                .filter(|t| !t.clips.is_empty())
                .collect();
            let Some(t) = tracks.first() else {
                ui.weak("Choose a combination with MIDI notes.");
                return;
            };
            let mut pick = ui.data(|d| d.get_temp::<Choice>(key)).unwrap_or(Choice {
                track: t.id,
                voice: MidiVoice::Bass,
                first,
                last,
                method: "sparser",
            });
            if !tracks.iter().any(|t| t.id == pick.track) {
                pick.track = t.id;
            }
            ui.small("Choose one part to change. All other parts, tracks and bars stay locked.");
            ui.horizontal_wrapped(|ui| {
                for t in tracks {
                    ui.selectable_value(&mut pick.track, t.id, &t.name);
                }
            });
            ui.horizontal_wrapped(|ui| {
                ui.label("Refine");
                for v in [MidiVoice::Melody, MidiVoice::Bass, MidiVoice::Chords] {
                    ui.selectable_value(&mut pick.voice, v, format!("{v:?}"));
                }
            });
            ui.horizontal_wrapped(|ui| {
                ui.label("Bars");
                ui.add(crate::theme::boxed(
                    egui::DragValue::new(&mut pick.first).range(first..=last),
                ));
                pick.last = pick.last.max(pick.first);
                ui.label("through");
                ui.add(crate::theme::boxed(
                    egui::DragValue::new(&mut pick.last).range(pick.first..=last),
                ));
            });
            ui.horizontal_wrapped(|ui| {
                for (method, label) in [
                    ("sparser", "Fewer attacks"),
                    ("syncopate", "Syncopate"),
                    ("softer", "Softer"),
                    ("stronger", "Stronger"),
                ] {
                    ui.selectable_value(&mut pick.method, method, label);
                }
            });
            if ui.button("Preview revision").clicked() {
                let start = meter.bar_tick(pick.first - 1).max(range[0]);
                let mut args = json!({
                    "action":"refine", "preview_id":preview.id(), "track":pick.track,
                    "voice":pick.voice, "method":pick.method, "start":{"ticks":start}
                });
                if pick.last < last {
                    args["bars"] = json!(pick.last - pick.first + 1);
                }
                request = Some(args);
            }
            ui.data_mut(|d| d.insert_temp(key, pick));
        });
    request
}
