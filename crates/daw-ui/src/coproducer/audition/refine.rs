//! Verify a private revision while the last approved-for-listening set
//! stays available. Only replace its slot once both audio guards pass.
use super::*;
use daw_mcp::tools::{MidiVoice, Refinement};

pub(super) struct Pending {
    index: usize,
    range: [u64; 2],
    projects: Vec<Project>,
    briefs: Vec<critique::Brief>,
    revision: Option<Refinement>,
    rx: mpsc::Receiver<Result<Comparison, String>>,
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
        let has_existing = a
            .result
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .is_some_and(|c| c.versions.len() == a.ids.len() + 1);
        if !has_existing {
            return Err("Compare all directions again.".into());
        }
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
        let range = a.range;
        let base = parent.projects().0.clone();
        let mut projects = vec![base.clone()];
        let mut briefs = Vec::new();
        for p in choices {
            let target = p.id() == id;
            projects.push(
                if target {
                    revision.project()
                } else {
                    p.projects().1
                }
                .clone(),
            );
            briefs.push(critique::Brief {
                focus: if target {
                    revision.report().get("feedback").cloned()
                } else {
                    p.part_feedback().cloned()
                },
                combination: p.combined_range().is_some(),
                letter: p.direction(),
                exact: true,
                goals: p.intent().to_vec(),
                proposal: if target {
                    revision.project()
                } else {
                    p.original_proposal()
                }
                .clone(),
                locked_parent: if target {
                    Some((parent.projects().1.clone(), [start, end]))
                } else {
                    p.locked_parent().cloned()
                },
            });
        }
        // Only render and verify [original, revised]; untouched siblings keep
        // their already-verified RenderedVersion entries when splicing below.
        let worker_projects = vec![base, projects[index].clone()];
        let worker_briefs = vec![briefs[index - 1].clone()];
        let origin = self.doc.path.clone();
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let cache = self.coproducer.render_cache.for_worker(render);
        let wake = ctx.clone();
        std::thread::Builder::new()
            .name("coproducer-refine".into())
            .spawn(move || {
                let result = render_comparison(
                    worker_projects,
                    Some(worker_briefs),
                    origin,
                    range,
                    &flag,
                    cache,
                    render,
                );
                let _ = tx.send(result);
                wake.request_repaint();
            })
            .map_err(|e| e.to_string())?;
        let state = &mut self.coproducer.audition.as_mut().unwrap().refine;
        state.report = revision.report().clone();
        state.report["status"] = json!("rendering");
        state.report["preview_id"] = json!(id);
        state.pending = Some(Pending {
            index,
            range,
            projects,
            briefs,
            revision: Some(revision),
            rx,
            cancel,
        });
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
        let mut job = self.refine.pending.take().unwrap();
        let installed = result.and_then(|mut revised_cmp| {
            if let Some(reason) = &revised_cmp.versions[1].blocked {
                return Err(reason.clone());
            }
            if !matches!(
                self.result.as_ref(),
                Some(Ok(audio)) if audio.versions.len() == job.projects.len()
            ) {
                return Err("Compare all directions again.".into());
            }
            let new = memory.install_refinement(active, job.revision.take().unwrap())?;
            let Some(Ok(mut audio)) = self.result.take() else {
                unreachable!();
            };
            let revised_ver = revised_cmp.versions.pop().unwrap();
            let orig_ver = revised_cmp.versions.pop().unwrap();
            audio.versions[0] = orig_ver;
            audio.versions[job.index] = revised_ver;
            // Recompute loudness-matching gains across the spliced set without
            // re-rendering untouched sibling directions.
            let audible = |r: &Value| r["rms_dbfs"].as_f64().is_some_and(|x| x > -90.);
            let metric = if audio
                .versions
                .iter()
                .filter(|v| audible(&v.mix))
                .all(|v| v.mix["integrated_lufs"].is_number())
            {
                "integrated_lufs"
            } else {
                "rms_dbfs"
            };
            let levels: Vec<_> = audio
                .versions
                .iter()
                .map(|v| v.mix[metric].as_f64().filter(|x| *x > -90.))
                .collect();
            let target = levels.iter().flatten().copied().reduce(f64::min);
            for (v, level) in audio.versions.iter_mut().zip(levels) {
                let gain_db = match (target, level) {
                    (Some(t), Some(x)) => t - x,
                    _ => 0.,
                };
                if (v.gain_db - gain_db).abs() > f64::EPSILON {
                    v.gain_db = gain_db;
                    v.matched = attenuate(&v.raw, gain_db);
                }
            }
            let phrases: Vec<_> = job
                .projects
                .iter()
                .map(|p| critique::Phrase::read(p, job.range))
                .collect();
            critique::review(
                &mut audio.versions,
                &phrases,
                Some(&job.briefs),
                &job.projects,
                job.range,
            );
            audio.metric = metric;
            audio.render_stats = revised_cmp.render_stats;
            audio.media = Arc::new(audio.media.merged(&revised_cmp.media));
            self.ids[job.index - 1] = new.clone();
            self.parts = None;
            self.result = Some(Ok(audio));
            Ok(new)
        });
        match installed {
            Ok(id) => {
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
                ui.add(egui::DragValue::new(&mut pick.first).range(first..=last));
                pick.last = pick.last.max(pick.first);
                ui.label("through");
                ui.add(egui::DragValue::new(&mut pick.last).range(pick.first..=last));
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
