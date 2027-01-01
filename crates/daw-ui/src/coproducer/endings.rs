//! A local trial owns an otherwise empty set of preview slots. All edits still
//! go through the MCP batch, listening, verification and Undo paths.
use super::*;
use daw_mcp::tools::{call_tool, discard_preview};

#[derive(Default)]
pub(super) struct Endings {
    tonic: String,
    minor: bool,
    message: Option<String>,
}

#[derive(Clone, Copy)]
pub(super) enum Kind {
    Ending,
    Variation,
    Transition,
    Energy,
}

pub(super) struct Trial {
    ids: Vec<String>,
    pub(super) range: [u64; 2],
    label: String,
    kind: Kind,
}

struct Target {
    track: u64,
    clip: u64,
    start: u64,
    bars: u64,
    label: String,
}

impl DawApp {
    fn ending_target(&self) -> Result<Target, String> {
        let (Some(track), Some(SelectedClip::Midi(clip))) =
            (self.selected_track_id, self.selected_clip)
        else {
            return Err("Select a single-line MIDI clip to try another ending.".into());
        };
        let source = self
            .project
            .clip(track, clip)
            .ok_or("Select a MIDI clip on this track.")?;
        if source.pattern.is_some() || source.looped || source.muted || !source.takes.is_empty() {
            return Err("Select unmuted, unlooped MIDI without a drum pattern or takes.".into());
        }
        let meter = self.project.signature_map();
        let last = meter.bar_index(
            source
                .start_tick
                .saturating_add(source.length_ticks)
                .saturating_sub(1),
        );
        let first = last
            .saturating_sub(1)
            .max(meter.bar_index(source.start_tick));
        let name = self
            .project
            .track(track)
            .map_or("Track", |t| t.name.as_str());
        Ok(Target {
            track,
            clip,
            start: meter.bar_tick(first),
            bars: last - first + 1,
            label: format!("{name} · {} · bars {}–{}", source.name, first + 1, last + 1),
        })
    }

    fn try_endings(
        &mut self,
        ctx: &egui::Context,
        render: audition::Renderer,
    ) -> Result<(), String> {
        self.coproducer_mutation_guard()?;
        if self.transport.playing_target(&self.project.transport) {
            return Err("Pause playback before trying endings.".into());
        }
        if self.coproducer.preview.is_some()
            || self.coproducer.media_check.is_some()
            || self.coproducer.samples.is_some()
        {
            return Err("Finish the pending review before trying endings.".into());
        }
        let target = self.ending_target()?;
        let mut request = json!({"track":target.track,"clip_id":target.clip,"start":{"ticks":target.start},"bars":target.bars});
        let key = self.coproducer.endings.tonic.trim();
        if !key.is_empty() {
            request["key"] = json!(key);
            request["mode"] = json!(if self.coproducer.endings.minor {
                "minor"
            } else {
                "major"
            });
        }
        let ui_time = self.last_ui_time;
        let mut host = DawAppMcpAdapter { app: self, ui_time };
        let ideas = call_tool(&mut host, "suggest_phrase_contour", &request)?;
        let candidates = ideas["candidates"]
            .as_array()
            .filter(|v| !v.is_empty())
            .ok_or("No distinct endings available. Try another clip or key.")?;
        self.compare_local(
            ctx,
            render,
            Kind::Ending,
            target.label,
            (target.start, target.bars),
            candidates.iter().map(|c| &c["batch"]),
        )
    }

    // Local comparisons reserve the empty set together. Every direction must
    // pass the full-song check without automatic repair before it can be kept.
    pub(super) fn compare_local<'a>(
        &mut self,
        ctx: &egui::Context,
        render: audition::Renderer,
        kind: Kind,
        label: String,
        (start, bars): (u64, u64),
        batches: impl Iterator<Item = &'a Value>,
    ) -> Result<(), String> {
        self.idea_guard()?;
        let range = [
            start,
            self.project.signature_map().shift_bars(start, bars as i64),
        ];
        let ui_time = self.last_ui_time;
        let mut host = DawAppMcpAdapter { app: self, ui_time };
        let mut ids = Vec::new();
        for batch in batches.take(if matches!(kind, Kind::Transition) {
            3
        } else {
            2
        }) {
            let mut batch = batch.clone();
            batch["dry_run"] = json!(true);
            batch["keep_previous"] = json!(true);
            match call_tool(&mut host, "batch", &batch) {
                Ok(result) => {
                    let id = result["preview_id"].as_str().expect("dry-run batch ID");
                    ids.push(id.to_owned());
                    if let Some(preview) = host.batch_preview() {
                        preview.require_comparison();
                    }
                }
                Err(reason) => {
                    for id in ids {
                        let _ = discard_preview(&mut host, &id);
                    }
                    return Err(reason);
                }
            }
        }
        let id = ids.first().ok_or("No distinct alternatives available.")?;
        let args = json!({"action":"prepare","preview_id":id,"compare_all":true,
            "matched":true,"start":{"ticks":start},"bars":bars});
        self.coproducer.trial = Some(Trial {
            ids,
            range,
            label,
            kind,
        });
        if let Err(reason) = self.audition_with(ctx, &args, render) {
            self.keep_original();
            return Err(reason);
        }
        self.coproducer.review_local_preview();
        Ok(())
    }

    pub(super) fn keep_original(&mut self) {
        let Some(trial) = self.coproducer.trial.take() else {
            return;
        };
        self.cancel_audition();
        let ui_time = self.last_ui_time;
        for id in trial.ids {
            let _ = discard_preview(&mut DawAppMcpAdapter { app: self, ui_time }, &id);
            self.coproducer.reviewed_media.remove(&id);
        }
    }

    pub(super) fn expire_trial(&mut self) {
        let Some(kind) = self.coproducer.trial.as_ref().map(|trial| trial.kind) else {
            return;
        };
        let Some(p) = self.coproducer.preview.as_ref() else {
            self.coproducer.trial = None;
            return;
        };
        if !p.is_current(
            (self.doc.generation, self.edits.history().revision()),
            &self.project,
        ) {
            self.keep_original();
            match kind {
                Kind::Ending => {
                    self.coproducer.endings.message =
                        Some("Song changed. Try the ending again on the current clip.".into())
                }
                Kind::Variation | Kind::Transition | Kind::Energy => self.set_status(
                    "Song changed. Choose a fresh arrangement idea.",
                    true,
                    self.last_ui_time,
                ),
            }
        }
    }

    pub(super) fn draw_endings(&mut self, ui: &mut egui::Ui) {
        if let Some(trial) = &self.coproducer.trial {
            ui.separator();
            ui.label(theme::micro_heading(match trial.kind {
                Kind::Ending => "Choose an ending",
                Kind::Variation => "Choose a variation",
                Kind::Energy => "Compare energy ideas",
                Kind::Transition => "Choose a transition",
            }));
            ui.label(&trial.label);
            ui.small("Compare at matched volume. Apply one verified version or keep the original phrase.");
            if ui
                .add_enabled(
                    self.coproducer.media_check.is_none(),
                    egui::Button::new("Keep Original"),
                )
                .clicked()
            {
                self.keep_original();
            }
            return;
        }
        if self.coproducer.preview.is_some() {
            return;
        }
        ui.separator();
        ui.label(theme::micro_heading("Try another ending"));
        match self.ending_target() {
            Ok(t) => {
                ui.label(t.label);
            }
            Err(e) => {
                ui.weak(e);
                return;
            }
        }
        ui.small(
            "Compare up to two changes to the last note. OverDAW checks the full song locally.",
        );
        let view = &mut self.coproducer.endings;
        ui.horizontal_wrapped(|ui| {
            ui.label("Key");
            ui.add(
                egui::TextEdit::singleline(&mut view.tonic)
                    .hint_text("Auto")
                    .char_limit(2)
                    .desired_width(64.),
            );
            ui.add_enabled_ui(!view.tonic.trim().is_empty(), |ui| {
                ui.selectable_value(&mut view.minor, false, "Major");
                ui.selectable_value(&mut view.minor, true, "Minor");
            });
        });
        let blocker = self.coproducer_mutation_guard().err().or_else(|| {
            self.transport
                .playing_target(&self.project.transport)
                .then(|| "Pause playback to compare.".to_owned())
        });
        if ui
            .add_enabled(blocker.is_none(), egui::Button::new("Try another ending"))
            .clicked()
        {
            self.coproducer.endings.message = self.try_endings(ui.ctx(), audition::offline).err();
        }
        if let Some(message) = blocker
            .as_ref()
            .or(self.coproducer.endings.message.as_ref())
        {
            ui.colored_label(theme::role::SOLO, message);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daw_mcp::tools::accept_preview;

    fn fixture() -> (DawApp, egui::Context, u64, u64) {
        let mut app = DawApp::new();
        let ctx = egui::Context::default();
        app.coproducer.enabled = false;
        app.coproducer.read_only = false;
        app.poll_coproducer(&ctx, 0.);
        let track = app.project.tracks[0].id;
        let clip = app.project.add_clip(track, "Lead", 0, 3840).unwrap();
        app.project.add_note(track, clip, 60, 80, 0, 240).unwrap();
        app.project.add_note(track, clip, 64, 80, 960, 240).unwrap();
        app.selected_clip = Some(SelectedClip::Midi(clip));
        app.selected_track_id = Some(track);
        app.coproducer.endings.tonic = "C".into();
        (app, ctx, track, clip)
    }

    #[test]
    fn local_endings_verify_the_last_note_and_allow_undo_without_a_server() {
        let (mut app, ctx, t, c) = fixture();
        let before = app.project.clone();
        app.try_endings(&ctx, |job, _| {
            daw_mcp::analysis::bounce_and_analyze_project(&job.project, None, &job.args)
        })
        .unwrap();
        assert!(!app.coproducer.is_running());
        let trial = app.coproducer.trial.as_ref().unwrap();
        let ids = trial.ids.clone();
        assert_eq!(ids.len(), 2);
        assert_eq!(trial.range, [0, 3840]);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(180);
        loop {
            app.poll_coproducer(&ctx, 0.);
            let report = app.verification_status(&ids[0]).unwrap();
            if report["state"] != "checking" {
                assert_eq!(report["state"], "verified", "{report}");
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(app.project, before);
        let previews = app
            .coproducer
            .memory
            .directions(app.coproducer.preview.as_ref().unwrap());
        let mut notes = vec![];
        for p in previews {
            let after = p.projects().1;
            let ending = after.clip(t, c).unwrap().notes[1];
            notes.push(ending);
            let mut expected = before.clone();
            expected.clip_mut(t, c).unwrap().notes[1] = ending;
            assert_eq!(after, &expected);
            assert!(app.check_direction(p.id()).is_ok());
        }
        assert_ne!(notes[0], notes[1]);
        let mut host = DawAppMcpAdapter {
            app: &mut app,
            ui_time: 0.,
        };
        accept_preview(&mut host, &ids[0]).unwrap();
        assert_eq!(host.app.edits.undo_len(), 1);
        host.undo().unwrap();
        assert_eq!(app.project, before);
        app.poll_coproducer(&ctx, 0.);
        assert!(app.coproducer.trial.is_none());
    }

    #[test]
    fn keep_original_and_stale_trials_leave_the_song_and_other_proposals_alone() {
        let (mut app, ctx, t, c) = fixture();
        let before = app.project.clone();
        let render: audition::Renderer = |_, _| Err("Cancelled".into());
        app.try_endings(&ctx, render).unwrap();
        let context = daw_mcp::tools::call_tool(
            &mut DawAppMcpAdapter {
                app: &mut app,
                ui_time: 0.,
            },
            "get_overdaw_context",
            &json!({}),
        )
        .unwrap();
        for key in [
            "can_apply",
            "can_stage",
            "can_analyze",
            "can_compare",
            "can_discard",
        ] {
            assert_eq!(context["access"][key], false);
        }
        app.keep_original();
        assert!(app.coproducer.preview.is_none());
        assert!(app.coproducer.memory.alternatives().is_empty());
        assert_eq!(app.project, before);
        app.try_endings(&ctx, render).unwrap();
        app.project.master_volume = 0.42;
        app.poll_coproducer(&ctx, 0.);
        assert!(app.coproducer.preview.is_none());
        assert_eq!(app.project.master_volume, 0.42);
        assert_eq!(app.edits.undo_len(), 0);
        app.project.add_note(t, c, 67, 80, 960, 240).unwrap();
        assert!(app.try_endings(&ctx, render).is_err());
        assert!(app.coproducer.preview.is_none());
        let mut host = DawAppMcpAdapter {
            app: &mut app,
            ui_time: 0.,
        };
        let staged = call_tool(
            &mut host,
            "batch",
            &json!({"dry_run":true,"actions":[{"tool":"create_track","args":{"name":"Other"}}]}),
        )
        .unwrap();
        assert!(app.try_endings(&ctx, render).is_err());
        assert_eq!(
            app.coproducer.preview.as_ref().unwrap().id(),
            staged["preview_id"]
        );
    }

    #[test]
    fn disconnecting_ai_clients_keeps_the_choices_and_another_song_clears_them() {
        let (mut app, ctx, _, _) = fixture();
        let render: audition::Renderer = |_, _| Err("Cancelled".into());
        // A local comparison is open while a client is connected.
        app.coproducer.enabled = true;
        app.ensure_coproducer_at(&ctx, || None);
        app.try_endings(&ctx, render).unwrap();
        let ids = |app: &DawApp| -> Vec<String> {
            let Some(active) = app.coproducer.preview.as_ref() else {
                return Vec::new();
            };
            let all = app.coproducer.memory.directions(active);
            all.iter().map(|p| p.id().to_owned()).collect()
        };
        let kept = ids(&app);
        assert_eq!(kept.len(), 2);
        let token = app.coproducer.token().unwrap().to_owned();
        // "Allow AI clients" is unticked, then the desktop keeps running.
        app.coproducer.enabled = false;
        app.stop_coproducer_server();
        app.poll_coproducer(&ctx, 1.);
        assert!(!app.coproducer.is_running());
        assert_eq!(ids(&app), kept);
        assert!(app.coproducer.trial.is_some());
        assert!(app.coproducer.audition.is_some());
        assert_eq!(app.coproducer.endings.tonic, "C");
        // Reconnecting gives new credentials and still finds them.
        app.coproducer.enabled = true;
        app.ensure_coproducer_at(&ctx, || None);
        assert_ne!(app.coproducer.token().unwrap(), token);
        assert_eq!(ids(&app), kept);
        // The setting changed elsewhere: the next frame disconnects too.
        app.coproducer.enabled = false;
        app.poll_coproducer(&ctx, 2.);
        assert!(!app.coproducer.is_running());
        assert_eq!(ids(&app), kept);
        app.doc.generation += 1;
        app.poll_coproducer(&ctx, 3.);
        assert!(ids(&app).is_empty());
        assert!(app.coproducer.trial.is_none());
        assert!(app.coproducer.audition.is_none());
    }

    #[test]
    fn the_empty_key_box_shows_all_of_auto() {
        let (mut app, _, _, _) = fixture();
        app.coproducer.endings.tonic.clear();
        let ctx = egui::Context::default();
        theme::install(&ctx);
        for width in [260., 420.] {
            let mut shapes = Vec::new();
            for _ in 0..3 {
                let raw = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 600.),
                    )),
                    ..Default::default()
                };
                let mut out = ctx.run_ui(raw, |ui| app.draw_endings(ui));
                out.textures_delta.clear();
                shapes = out.shapes;
            }
            let hint = shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.text() == "Auto" => Some(&t.galley),
                    _ => None,
                })
                .expect("Key hint");
            assert!(!hint.elided, "cut off at {width} wide");
        }
    }
}
