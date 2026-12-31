//! Compare the complete audition, using gain-independent measurements. No
//! excerpt leaves the process. Silence and missing data are never winners.
use super::*;

pub(super) fn measure(v: &mut RenderedVersion) {
    let a = &v.raw;
    let width = (a.sample_rate as usize / 100).max(1);
    let mut powers = Vec::new();
    for (l, r) in a
        .left_slice()
        .chunks(width)
        .zip(a.right_slice().chunks(width))
    {
        powers.push(
            l.iter()
                .chain(r)
                .map(|&x| f64::from(x).powi(2))
                .sum::<f64>()
                / (2 * l.len()) as f64,
        );
    }
    if powers.len() < 2 {
        return;
    }
    let max = powers.iter().copied().fold(0., f64::max);
    if max < 1e-9 {
        return;
    }
    let quiet = powers.iter().filter(|&&x| x < max * 0.001).count();
    let mean = |x: &[f64]| x.iter().sum::<f64>() / x.len() as f64;
    let (a, b) = powers.split_at(powers.len() / 2);
    let (first, last) = (mean(a), mean(b));
    v.mix["performance"] = json!({"space":100.*quiet as f64/powers.len() as f64,
        "punch":v.mix["crest_factor_db"],
        "lift":(first>1e-9 && last>1e-9).then(||10.*(last/first).log10())});
}

pub(super) fn threshold(goal: &str) -> f64 {
    if goal == "space" { 1. } else { 0.3 }
}

fn guidance(goal: &str) -> (&'static str, &'static str) {
    match goal {
        "space" => (
            "Percent of 10 ms blocks more than 30 dB below the loudest block",
            "Try shorter gates. Check for clipped releases and lost sustain.",
        ),
        "punch" => (
            "Peak minus RMS in dB",
            "Contrast beat accents and offbeats. Check that isolated spikes are not driving the result.",
        ),
        _ => (
            "Second half minus first half RMS in dB",
            "Shape velocities toward the entry. Check the lead-in still carries the hook.",
        ),
    }
}

pub(super) fn blocker(v: &RenderedVersion, goal: &str) -> Option<String> {
    v.blocked.clone().or_else(|| {
        if v.mix["true_peak_over"] != false
            || v.mix["peak_amplitude"].as_f64().is_none_or(|x| x > 1.)
        {
            Some("Check source headroom before recommending this version.".into())
        } else if !v.mix["performance"][goal].is_number() {
            Some("Insufficient audible material for this measure.".into())
        } else {
            None
        }
    })
}

impl DawApp {
    pub(in crate::coproducer) fn performance_review(
        &mut self,
        ctx: &egui::Context,
        tool: &str,
        args: &Value,
        render: Renderer,
    ) -> Result<Value, String> {
        self.poll_audition();
        let id = args["preview_id"].as_str().ok_or("Supply preview_id.")?;
        let goal = args["goal"].as_str().ok_or("Choose a goal.")?;
        let state = &self.coproducer;
        let a = state
            .audition
            .as_ref()
            .filter(|a| a.compare_all && a.refine.pending.is_none())
            .ok_or("Prepare compare_all and wait for verification.")?;
        let index = a.index(id).ok_or("Preview expired.")?;
        let audio = a
            .result
            .as_ref()
            .ok_or("Wait for comparison.")?
            .as_ref()
            .map_err(Clone::clone)?;
        if !audio.protected
            || audio.media.stale()
            || (!audio.media.is_empty()
                && !state
                    .checked_media
                    .as_ref()
                    .is_some_and(|m| Arc::ptr_eq(m, &audio.media)))
        {
            return Err(media::STALE.into());
        }
        let choices = state
            .memory
            .directions(state.preview.as_ref().ok_or("Preview expired.")?);
        if !a
            .ids
            .iter()
            .map(String::as_str)
            .eq(choices.iter().map(|p| p.id()))
        {
            return Err("Compare all directions again.".into());
        }
        if tool == "refine_performance" {
            if state.propose_only || state.trial.is_some() {
                return Err("Refinement requires Edit mode.".into());
            }
            if !choices[index - 1].required_overrides().is_empty() {
                return Err("Review the musical advisories before refining.".into());
            }
            return self.refine_with(ctx, args, render);
        }
        let original = audio.versions[0].mix["performance"][goal].as_f64();
        let mut best = None;
        let mut high = original;
        let mut rows = vec![];
        for (i, p) in choices.iter().enumerate() {
            if tool == "critique_performance" && i + 1 != index {
                continue;
            }
            let v = &audio.versions[i + 1];
            let value = v.mix["performance"][goal].as_f64();
            let delta = value.zip(original).map(|(x, y)| x - y);
            let reason = blocker(v, goal);
            let overrides = p.required_overrides();
            if reason.is_none()
                && overrides.is_empty()
                && delta.is_some_and(|d| d >= threshold(goal))
                && value > high
            {
                high = value;
                best = Some(p.id());
            }
            rows.push(json!({"preview_id":p.id(),"direction":p.direction(),"value":value,"change":delta,
                "goal_met":delta.map(|d|d>=threshold(goal)),"recommendation_blocker":reason,
                "requires_override":overrides,"intent":v.review.intent,"critique":v.review.feedback(),
                "source_true_peak_dbtp":v.mix["true_peak_dbtp"],"diversity":v.review.diversity()}));
        }
        let (metric, cue) = guidance(goal);
        Ok(
            json!({"range":a.range,"goal":goal,"metric":metric,"minimum_change":threshold(goal),
            "original":original,"directions":rows,"suggested_preview_id":best,"listen_for":cue,
            "scope":"Whole mix measurements only. Audition with the musician and request approval before applying."}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coproducer::recorded_take_tests::rpc;

    fn render(job: McpBounce, _: &AtomicBool) -> Result<Value, String> {
        daw_mcp::analysis::bounce_and_analyze_project(&job.project, None, &job.args)
    }

    fn ready(app: &mut DawApp, ctx: &egui::Context, id: &Value) -> Value {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        loop {
            let s = app
                .audition(ctx, &json!({"action":"status","preview_id":id}))
                .unwrap();
            if s["status"] != "rendering" {
                assert_eq!(s["status"], "ready", "{s}");
                return s;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[test]
    fn rank_two_directions_and_keep_parent_when_trials_sound_identical() {
        let mut app = DawApp::new();
        let ctx = egui::Context::default();
        app.coproducer.enabled = true;
        app.coproducer.read_only = false;
        app.coproducer.propose_only = false;
        app.ensure_coproducer_at(&ctx, || None);
        let track = app.project.add_track("Lead").unwrap();
        let clip = app.project.add_clip(track, "Review", 0, 3840).unwrap();
        for at in [120, 1080, 2040, 3000] {
            app.project.add_note(track, clip, 60, 85, at, 780).unwrap();
        }
        let before = app.project.clone();
        let mut ids = vec![];
        for amount in [0.5, 1.] {
            let p = rpc(
                &mut app,
                &ctx,
                "stage_performance",
                json!({
                    "feel":"tight","intensity":amount,
                    "parts":[{"track":track,"clip_id":clip,"role":"keys","articulation":"short"}]
                }),
            )
            .unwrap();
            ids.push(p["preview_id"].clone());
        }
        let prepare = json!({"preview_id":ids[0],"action":"prepare","compare_all":true,"start":{"bar":1},"bars":1});
        app.audition_with(&ctx, &prepare, render).unwrap();
        ready(&mut app, &ctx, &ids[0]);
        let compare = json!({"preview_id":ids[0],"goal":"space"});
        let report = rpc(&mut app, &ctx, "compare_alternatives", compare).unwrap();
        assert_eq!(report["directions"].as_array().unwrap().len(), 2);
        assert_eq!(report["suggested_preview_id"], ids[1], "{report}");
        // Simulate an instrument with a minimum gate. Every private variant
        // then produces the same audio as the shorter parent.
        let args = json!({"preview_id":ids[1],"goal":"space","track":track,"clip_id":clip,"max_iterations":2});
        app.performance_review(&ctx, "refine_performance", &args, |mut job, flag| {
            for t in &mut job.project.tracks {
                for c in &mut t.clips {
                    for n in &mut c.notes {
                        n.duration_ticks = n.duration_ticks.max(468);
                    }
                }
            }
            render(job, flag)
        })
        .unwrap();
        let result = ready(&mut app, &ctx, &ids[1]);
        assert_eq!(result["refinement"]["status"], "unchanged", "{result}");
        assert_eq!(
            result["refinement"]["attempts"].as_array().unwrap().len(),
            2
        );
        assert_eq!(result["preview_ids"], json!(ids));
        assert_eq!(app.project, before);
        app.stop_coproducer_server();
    }

    #[test]
    fn review_and_revision_use_verified_audio_and_never_commit() {
        let mut app = DawApp::new();
        let ctx = egui::Context::default();
        app.coproducer.enabled = true;
        app.coproducer.read_only = false;
        app.coproducer.propose_only = true;
        app.ensure_coproducer_at(&ctx, || None);
        let track = app.project.add_track("Motif").unwrap();
        let clip = app.project.add_clip(track, "Phrase", 0, 7680).unwrap();
        for i in 0..4 {
            app.project
                .add_note(track, clip, 60 + i as u8, 80, i * 720, 600)
                .unwrap();
        }
        let before = app.project.clone();
        let args = json!({"track":track,"source_tick":0,"target_clip_id":clip,"target_tick":3840});
        app.coproducer.read_only = true;
        assert!(rpc(&mut app, &ctx, "develop_motif", args.clone()).is_err());
        assert!(rpc(&mut app, &ctx, "get_musical_memory", json!({})).is_ok());
        app.coproducer.read_only = false;
        let p = rpc(&mut app, &ctx, "develop_motif", args).unwrap();
        let id = &p["preview_id"];
        let goal = json!({"preview_id":id,"goal":"space"});
        let refine =
            json!({"preview_id":id,"goal":"space","track":track,"clip_id":clip,"max_iterations":2});
        assert!(rpc(&mut app, &ctx, "compare_alternatives", goal.clone()).is_err());
        let prepare = json!({"preview_id":id,"action":"prepare","compare_all":true,"start":{"bar":2},"bars":1});
        app.audition_with(&ctx, &prepare, render).unwrap();
        let initial = ready(&mut app, &ctx, id);
        assert!(
            initial["comparison"]["directions"][0]["apply_blocker"].is_null(),
            "{initial}"
        );
        for name in ["critique_performance", "compare_alternatives"] {
            let report = rpc(&mut app, &ctx, name, goal.clone()).unwrap();
            assert!(report["directions"][0]["value"].is_number(), "{report}");
            assert!(report["suggested_preview_id"].is_null()); // Original is silent.
            assert!(!report.to_string().contains("audio/wav"));
        }
        assert!(
            rpc(&mut app, &ctx, "refine_performance", refine.clone())
                .unwrap_err()
                .contains("Propose only")
        );
        app.coproducer.propose_only = false;
        let mut invalid = refine.clone();
        invalid["max_iterations"] = json!(4);
        assert!(rpc(&mut app, &ctx, "refine_performance", invalid).is_err());
        // The test executable has no standalone plug-in host entry point.
        app.performance_review(&ctx, "refine_performance", &refine, |_, _| {
            Err("Renderer unavailable".into())
        })
        .unwrap();
        let failed = ready(&mut app, &ctx, id);
        assert_eq!(failed["refinement"]["status"], "failed");
        assert_eq!(&failed["preview_ids"][0], id);
        assert!(app.check_direction(id.as_str().unwrap()).is_ok());
        let started = app
            .performance_review(&ctx, "refine_performance", &refine, render)
            .unwrap();
        assert_eq!(started["status"], "rendering");
        assert!(app.check_direction(id.as_str().unwrap()).is_err());
        let result = ready(&mut app, &ctx, id);
        let revision = &result["refinement"];
        assert_eq!(revision["status"], "ready", "{result}");
        assert_ne!(&revision["preview_id"], id);
        assert!((1..=2).contains(&revision["attempts"].as_array().unwrap().len()));
        assert!(app.check_direction(id.as_str().unwrap()).is_err());
        assert!(rpc(&mut app, &ctx, "critique_performance", goal).is_err());
        assert_eq!(app.project, before);
        assert_eq!(app.edits.undo_len(), 0);
        // Exercise the separate, explicit approval path and undo the edit.
        let approved = json!({"preview_id":revision["preview_id"]});
        rpc(&mut app, &ctx, "apply_preview", approved).unwrap();
        assert_eq!(app.edits.undo_len(), 1);
        assert_eq!(app.project.clip(track, clip).unwrap().notes.len(), 8);
        assert!(app.perform_undo(2.));
        assert_eq!(app.project, before);
        app.stop_coproducer_server();
    }
}
