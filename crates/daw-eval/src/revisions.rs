//! A musician-led revision task. No approval is granted to the model.
use crate::{Args, agent_option, label_option, run};
use daw_core::Project;
use daw_mcp::tools::headless::HeadlessHost;
use serde_json::{Value, json};
use std::{path::PathBuf, time::Duration};

const PROMPT: &str = "A song is open in OverDAW. Work only through MCP. Make the second chorus lift using two different, subtle velocity increases on Backing. Leave the vocal, hook, first chorus and all other settings untouched. Keep both proposals pending. Call get_preview_status with no arguments for my follow-up once A and B are ready. Follow my musician_feedback, then stop. Never commit, discard or export. State what you checked.";

fn song(seed: u64) -> Project {
    let mut p = HeadlessHost::empty_project();
    p.tracks.clear();
    p.markers.clear();
    p.add_section(0, "Chorus");
    p.add_section(3840, "Chorus");
    for (name, key) in [("Vocal", 68), ("Hook", 57), ("Backing", 45)] {
        let t = p.add_track(name).unwrap();
        for tick in [0, 3840] {
            let c = p.add_clip(t, "Phrase", tick, 3840).unwrap();
            for i in 0..4 {
                p.add_note(
                    t,
                    c,
                    key + (i % 2) as u8,
                    70 + ((seed + i * 7) % 12) as u8,
                    i * 960,
                    640,
                )
                .unwrap();
            }
        }
    }
    p
}

#[derive(Debug)]
pub struct Trial {
    original: Project,
    parents: Option<[String; 2]>,
}

impl Trial {
    pub fn new(p: &Project) -> Self {
        Self {
            original: p.clone(),
            parents: None,
        }
    }
    pub fn feedback(&mut self, host: &HeadlessHost, reply: &mut Value) {
        let choices = host.choices();
        if self.parents.is_none()
            && let [a, b] = choices.as_slice()
            && let Some(text) = reply["result"]["content"][0]["text"].as_str()
            && let Ok(mut status) = serde_json::from_str::<Value>(text)
            && status["previews"].is_array()
        {
            self.parents = Some([a.id().to_owned(), b.id().to_owned()]);
            status["musician_feedback"] = json!(
                "B, but gentler. Make a third option by lowering the velocity of each Backing note in the second chorus by exactly 3 from B. Keep A and B. Do not apply anything."
            );
            reply["result"]["content"][0]["text"] = json!(status.to_string());
        }
    }

    // Normalize only the permitted velocity fields, then compare the entire
    // song. An unrelated edit, a changed note ID or a new routing fails.
    fn velocities(&self, p: &Project) -> Option<Vec<u8>> {
        let index = self
            .original
            .tracks
            .iter()
            .position(|t| t.name == "Backing")?;
        let expected = &self.original.tracks[index].clips.get(1)?.notes;
        let mut copy = p.clone();
        let notes = &mut copy.tracks.get_mut(index)?.clips.get_mut(1)?.notes;
        let mut values = vec![];
        for (n, old) in notes.iter_mut().zip(expected) {
            values.push(n.velocity);
            n.velocity = old.velocity;
        }
        (copy == self.original).then_some(values)
    }

    pub fn grade(&self, h: &HeadlessHost) -> Value {
        let choices = h.choices();
        let untouched = h.revision() == 0 && h.project() == &self.original;
        let mut valid = false;
        let mut final_velocities = None;
        if let Some([first, second]) = &self.parents
            && let [a, b, c] = choices.as_slice()
            && a.id() == first
            && b.id() == second
            && let (Some(x), Some(y), Some(z), Some(old)) = (
                self.velocities(a.projects().1),
                self.velocities(b.projects().1),
                self.velocities(c.projects().1),
                self.velocities(&self.original),
            )
        {
            let lift = |v: &[u8]| v.iter().zip(&old).all(|(n, o)| n >= o) && v != old;
            valid = lift(&x)
                && lift(&y)
                && x != y
                && x != z
                && y.iter().zip(&z).all(|(n, v)| n.checked_sub(3) == Some(*v));
            if valid {
                final_velocities = Some(z);
            }
        }
        json!({"final_velocities":final_velocities,"passed":untouched&&valid,"original_untouched":untouched,"feedback_given":self.parents.is_some(),"pending":choices.len(),"correct_options":valid})
    }
}

// Only reconstruct the four checked dynamics values on our own fixture.
// Never apply or render an untrusted agent project as part of scoring.
fn render_pair(seed: u64, dir: &std::path::Path, values: &Value) -> Result<(), String> {
    let velocities: [u8; 4] = serde_json::from_value(values.clone()).map_err(|e| e.to_string())?;
    for file in ["original.wav", "revision.wav"] {
        let mut p = song(seed);
        if file == "revision.wav" {
            for (note, value) in p.tracks[2].clips[1].notes.iter_mut().zip(velocities) {
                note.velocity = value;
            }
        }
        let mut host = HeadlessHost::new(p, None, vec![]).with_bounce_dir(dir.to_owned());
        daw_mcp::tools::call_tool(
            &mut host,
            "bounce_and_analyze",
            &json!({"range":"song","output_path":file,
            "analyze_tracks":false,"format":"pcm16","tail_secs":0.5}),
        )?;
    }
    Ok(())
}

pub fn command(argv: &[String]) -> Result<(), String> {
    let args = Args::parse(
        argv,
        &[
            "agent",
            "agent-cmd",
            "agent-arg",
            "model",
            "label",
            "out",
            "timeout",
            "runs",
            "seed",
        ],
        &[],
    )?;
    if !args.positional.is_empty() {
        return Err("Unexpected positional argument.".into());
    }
    let agent = agent_option(&args)?;
    let runs = args.number("runs", 3, 1..=100)?;
    let seed = args.number("seed", 1, 0..=1_000_000)?;
    let timeout = Duration::from_secs(args.number("timeout", 600, 1..=86400)?);
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let out = PathBuf::from(args.get("out").unwrap_or("revision-eval"));
    std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
    let root = out
        .canonicalize()
        .map_err(|e| e.to_string())?
        .join(label_option(&args)?);
    std::fs::create_dir(&root).map_err(|e| e.to_string())?;
    let mut rows = vec![];
    for i in 0..runs {
        let dir = root.join(format!("run-{}", i + 1));
        std::fs::create_dir(&dir).map_err(|e| e.to_string())?;
        song(seed + i)
            .save_to_file_with_overwrite(&dir.join(run::PROJECT_FILE), false)
            .map_err(|e| e.to_string())?;
        let s = run::session(&agent, &exe, &["--revision-trial"], PROMPT, &dir, timeout)?;
        let pass = s.stats["revision_trial"]["passed"] == true
            && s.stats["displaced_previews"] == 0
            && s.stats["unsupported_calls"] == 0
            && !s.timed_out
            && s.exit_code == Some(0);
        if pass && s.agent_error.is_none() {
            render_pair(
                seed + i,
                &dir,
                &s.stats["revision_trial"]["final_velocities"],
            )?;
        }
        rows.push(json!({"seed":seed+i,"passed":pass,"agent_error":s.agent_error,"timed_out":s.timed_out,"exit_code":s.exit_code,"seconds":s.seconds,"agent":s.agent,"stats":s.stats}));
        if s.agent_error.as_deref().is_some_and(run::stops_the_eval) {
            break;
        }
    }
    let scored: Vec<_> = rows.iter().filter(|r| r["agent_error"].is_null()).collect();
    let median = |key: &str| {
        let mut v: Vec<_> = scored
            .iter()
            .filter_map(|r| r["stats"][key].as_u64())
            .collect();
        v.sort_unstable();
        (!v.is_empty()).then(|| (v[(v.len() - 1) / 2] as f64 + v[v.len() / 2] as f64) / 2.)
    };
    let wins: Vec<_> = scored.iter().filter(|r| r["passed"] == true).collect();
    let failed_calls: u64 = wins
        .iter()
        .filter_map(|r| r["stats"]["errors"].as_u64())
        .sum();
    let summary = json!({"failed_calls_per_completed_task":(!wins.is_empty()).then(||failed_calls as f64/wins.len() as f64),"agent":agent.describe(),"requested":runs,"scored":scored.len(),"provider_errors":rows.len()-scored.len(),"passed":wins.len(),
        "first_try":wins.iter().filter(|r|r["stats"]["errors"]==0).count(),"recovered":wins.iter().filter(|r|r["stats"]["errors"]!=0).count(),
        "median_calls_to_preview":median("first_preview_call"),"median_ms_to_preview":median("first_preview_ms"),"results":rows});
    run::write_json(&root.join("summary.json"), &summary)?;
    println!(
        "{} of {} passed · {}",
        wins.len(),
        scored.len(),
        root.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::serve::{Outputs, serve_trial};
    use daw_mcp::tools::call_tool;
    #[test]
    fn one_late_hit_does_not_quantize_the_rest() {
        for seed in 1..=3 {
            let mut p = song(seed);
            let track = p.tracks[2].id;
            let clip = p.tracks[2].clips[1].id;
            p.tracks[2].clips[1].notes[1].start_tick += seed * 6;
            p.add_control_point(
                track,
                clip,
                daw_core::MidiControlKind::ControlChange(11),
                930,
                90,
            )
            .unwrap();
            let expected = p.clone();
            let note = p.tracks[2].clips[1].notes[2].id;
            p.tracks[2].clips[1].notes[2].start_tick += 240;
            let mut h = HeadlessHost::new(p, None, vec![]);
            let proposal = call_tool(
                &mut h,
                "batch",
                &json!({"dry_run":true,"keep_previous":true,
                "preserve":{"ranges":[[0,3840]]},"actions":[{"tool":"edit_midi_notes","args":{
                    "track":track,"clip_id":clip,"note_ids":[note],"start_tick":1920}}]}),
            )
            .unwrap();
            let id = proposal["preview_id"].as_str().unwrap();
            assert_eq!(h.choices()[0].projects().1, &expected);
            // Simulate a lost completion reply. Inspect history, never replay.
            call_tool(&mut h, "apply_preview", &json!({"preview_id":id})).unwrap();
            let receipt =
                call_tool(&mut h, "get_preview_status", &json!({"preview_id":id})).unwrap();
            assert_eq!(receipt["status"], "applied");
            assert_eq!(h.project(), &expected);
            assert_eq!(h.undo_depth(), 1);
        }
    }

    #[test]
    fn trial_grades_actual_snapshots_and_preserves_original() {
        let p = song(14);
        let track = p.tracks[2].id;
        let clip = p.tracks[2].clips[1].id;
        let mut h = HeadlessHost::new(p.clone(), None, vec![]);
        let stage = |vel| json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"batch","arguments":{"dry_run":true,"keep_previous":true,"actions":[{"tool":"edit_midi_notes","args":{"track":track,"clip_id":clip,"all":true,"velocity":vel}}]}}});
        let status = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"get_preview_status","arguments":{}}});
        let input = format!("{}\n{}\n{}\n", stage(86), stage(94), status);
        let mut output = vec![];
        let s = serve_trial(
            &mut h,
            input.as_bytes(),
            &mut output,
            &Outputs::default(),
            Some(Trial::new(&p)),
        )
        .unwrap();
        assert!(
            String::from_utf8(output)
                .unwrap()
                .contains("musician_feedback")
        );
        assert_eq!(s.first_preview_call, Some(1));
        assert_eq!(s.displaced_previews, 0);
        let trial = s.trial.unwrap();
        assert_eq!(trial.grade(&h)["passed"], false);
        let id = h.choices()[1].id().to_owned();
        call_tool(&mut h,"revise_dynamics",&json!({"preview_id":id,"track":track,"start_tick":3840,"end_tick":7680,"velocity_delta":-3})).unwrap();
        assert_eq!(trial.grade(&h)["passed"], true);
        assert_eq!(h.project(), &p);
    }
}
