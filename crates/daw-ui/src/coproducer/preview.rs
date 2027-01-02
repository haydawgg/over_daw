//! The review panel and MCP share the same single-use staged edit.
use super::*;
use daw_mcp::tools::{ChangeKind, PreviewChange, accept_reviewed_preview};

impl DawApp {
    pub(crate) fn sync_review_marks(&mut self) {
        let review = &mut self.piano_roll.review;
        let Some(preview) = self.coproducer.preview.as_ref().filter(|preview| {
            self.coproducer.visible()
                && self.coproducer.tab == ProducerTab::Review
                && preview.is_current(
                    (self.doc.generation, self.edits.history().revision()),
                    &self.project,
                )
        }) else {
            if !review.id.is_empty() {
                *review = Default::default();
                self.timeline.review_clips.clear();
            }
            return;
        };
        if review.id != preview.id() {
            self.timeline.review_clips = preview
                .changes()
                .iter()
                .filter_map(|r| r.track_id.zip(r.clip_id))
                .collect();
        }
        // A selection elsewhere must not lose the way back to a staged note.
        // The painter still checks the clip key, so marks cannot leak onto another clip.
        let key = match (self.selected_track_id, self.selected_clip) {
            (Some(t), Some(crate::SelectedClip::Midi(c))) => Some((t, c)),
            _ => None,
        }
        .filter(|key| self.timeline.review_clips.contains(key))
        .or_else(|| {
            preview
                .changes()
                .iter()
                .filter_map(|r| r.track_id.zip(r.clip_id))
                .find(|&(t, c)| self.project.clip(t, c).is_some())
        });
        if review.id == preview.id() && review.clip == key {
            return;
        }
        *review = crate::piano_roll::NoteReview {
            id: preview.id().to_owned(),
            clip: key,
            ..Default::default()
        };
        let Some((track, clip)) = key else {
            return;
        };
        let (before, after) = preview.projects();
        let Some(source) = before.clip(track, clip) else {
            return;
        };
        let mut next: std::collections::HashMap<_, _> = after
            .clip(track, clip)
            .into_iter()
            .flat_map(|c| &c.notes)
            .map(|n| (n.id, n))
            .collect();
        for note in &source.notes {
            match next.remove(&note.id) {
                None => review.removed.push(*note),
                Some(n) if n == note => {}
                Some(n)
                    if (n.start_tick, n.pitch, n.duration_ticks)
                        == (note.start_tick, note.pitch, note.duration_ticks) =>
                {
                    review.changed.push(*n)
                }
                Some(n) => {
                    review.removed.push(*note);
                    review.proposed.push(*n);
                }
            }
        }
        review.proposed.extend(next.into_values().copied());
    }

    fn preview_blocker(&self, preview: &daw_mcp::tools::BatchPreview) -> Option<String> {
        let current = preview.is_current(
            (self.doc.generation, self.edits.history().revision()),
            &self.project,
        );
        if !current {
            Some("The song changed. Ask for a fresh preview.".to_owned())
        } else if preview.changes().is_empty() {
            Some("No changes to apply.".to_owned())
        } else {
            self.coproducer_mutation_guard()
                .and_then(|_| self.check_direction(preview.id()))
                .err()
        }
    }

    pub(super) fn draw_batch_preview(&mut self, ui: &mut egui::Ui) {
        let Some(preview) = self.coproducer.preview.as_ref() else {
            return;
        };
        let expected = preview.id().to_owned();
        let clip_only = preview.exclusively_clip_edits();
        ui.add(
            egui::Label::new(
                theme::heading(preview.label().trim_start_matches("Co-Producer: ")).size(20.),
            )
            .truncate(),
        );
        ui.add_space(3.);
        let marks = &self.piano_roll.review;
        let target = (self.timeline.review_clips.len() == 1 && marks.id == expected)
            .then(|| self.timeline.review_clips.iter().next().copied())
            .flatten()
            .filter(|(track, _)| preview.changes().iter().all(|c| c.track_id == Some(*track)))
            .and_then(|(track, id)| {
                let (clip, name) = if let Some(c) = self.project.clip(track, id) {
                    (crate::SelectedClip::Midi(id), &c.name)
                } else {
                    (
                        crate::SelectedClip::Audio(id),
                        &self.project.audio_clip(track, id)?.name,
                    )
                };
                let track_name = &self.project.track(track)?.name;
                let label = if name.is_empty() {
                    track_name.clone()
                } else if name.starts_with(track_name) {
                    name.clone()
                } else {
                    format!("{track_name} · {name}")
                };
                Some((track, clip, label))
            });
        let mut reviewed = false;
        self.audition_transport(ui);
        let marks = &self.piano_roll.review;
        if marks.id == expected && !self.timeline.review_clips.is_empty() {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(
                    theme::role::SOLO,
                    format!("Clips marked  {}", self.timeline.review_clips.len()),
                );
                for (notes, label, color) in [
                    (&marks.changed, "changed", theme::role::SOLO),
                    (&marks.removed, "before", theme::role::DANGER),
                    (&marks.proposed, "after", theme::role::ONLINE),
                ] {
                    if !notes.is_empty() {
                        ui.colored_label(color, format!("{} {label}", notes.len()));
                    }
                }
            });
            let first = marks
                .changed
                .iter()
                .chain(&marks.proposed)
                .chain(&marks.removed)
                .map(|n| n.start_tick)
                .min();
            let mut jump = None;
            if let Some((track, clip, name)) = &target {
                let viewing = self
                    .selected_track_id
                    .zip(self.selected_clip)
                    .filter(|selected| *selected != (*track, *clip))
                    .and_then(|(t, c)| {
                        let clip_name = match c {
                            crate::SelectedClip::Midi(id) => &self.project.clip(t, id)?.name,
                            crate::SelectedClip::Audio(id) => &self.project.audio_clip(t, id)?.name,
                        };
                        let track_name = &self.project.track(t)?.name;
                        Some(if clip_name.is_empty() {
                            track_name
                        } else {
                            clip_name
                        })
                    });
                if let Some(viewing) = viewing {
                    let banner = if clip_only {
                        format!("Staged for {name} · viewing {viewing}")
                    } else {
                        format!("Includes {name} · viewing {viewing}")
                    };
                    egui::Frame::new()
                        .fill(theme::alpha(theme::role::SOLO, 24))
                        .inner_margin(4.)
                        .corner_radius(crate::theme::radius::XS)
                        .show(ui, |ui| {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(&banner)
                                        .strong()
                                        .color(theme::role::SOLO),
                                )
                                .truncate(),
                            )
                            .on_hover_text(&banner);
                        });
                } else if ui
                    .add(egui::Button::new(name).truncate())
                    .on_hover_text(format!("Show {name}"))
                    .clicked()
                {
                    jump = Some((*track, *clip));
                }
                if viewing.is_some()
                    && first.is_none()
                    && ui
                        .add(crate::theme::Button::new("Show staged clip").small())
                        .clicked()
                {
                    jump = Some((*track, *clip));
                }
            }
            let note = marks.clip.zip(first);
            if let Some(((track, clip), _)) = note
                && ui
                    .add(crate::theme::Button::new("Show first note change").small())
                    .clicked()
            {
                jump = Some((track, crate::SelectedClip::Midi(clip)));
            }
            if let Some((track, clip)) = jump {
                self.selected_track_id = Some(track);
                self.selected_clip = Some(clip);
                self.timeline.selection = vec![(track, clip)];
                self.set_desk_open(false);
                self.reveal_timeline();
                self.bottom_tab = crate::BottomTab::PianoRoll;
                self.piano_roll.reveal = note;
            }
        }
        // Details may be long. Leave a stable, always-visible decision row.
        egui::ScrollArea::vertical()
            .id_salt(("review", &expected))
            .max_height((ui.available_height() - 52.).max(48.))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if let Some(err) = &self.coproducer.last_error {
                    ui.colored_label(theme::role::DANGER, err);
                }
                if let Some(p) = self.coproducer.preview.as_ref() && !p.description().is_empty() {
                    ui.label(p.description());
                }
                self.draw_endings(ui);
                self.draw_audition(ui);
                let rev=(self.doc.generation,self.edits.history().revision());
                if self.coproducer.trial.is_none()
                    && let Some((status,Some(report)))=self.coproducer.memory.analysis.latest(rev)
                    && status["status"]=="complete"
                    && let Some(p)=self.coproducer.preview.as_ref().filter(|p|p.is_current(rev,&self.project))
                    && let Some(args)=bounce::review_panel(ui,&self.project,&report,Some(bounce::Listen::to(p)))
                {
                    let ui_time=self.last_ui_time;
                    let verified=daw_mcp::tools::call_tool(&mut DawAppMcpAdapter{app:self,ui_time},"analysis_job",&json!({"action":"result","job_id":status["job_id"]}));
                    self.coproducer.last_error=verified.and_then(|v|{
                        if v["status"]!="complete" {return Err("Check this passage again before listening.".into());}
                        self.audition(ui.ctx(),&args).map(|_|())
                    }).err().map(|e|plain_text(&e));
                }
                let Some(preview) = &self.coproducer.preview else {
                    return;
                };
                let revision = (self.doc.generation, self.edits.history().revision());
                let current = preview.is_current(revision, &self.project);
                let blocked = self.preview_blocker(preview);
                // A press on an earlier preview must never release on a new Apply.
                let id = preview.id().to_owned();
                let overrides = preview.required_overrides();
                reviewed = overrides.is_empty();

                ui.push_id(&id, |ui| {
                    ui.separator();
                    if let Some(check) = preview.beat_check() {
                        let partial = check["coverage"] == "partial";
                        ui.label(theme::micro_heading("Musical advisories"));
                        ui.colored_label(
                            if partial {
                                theme::role::SOLO
                            } else {
                                theme::role::accent()
                            },
                            format!(
                                "{} new · {} resolved · {} MIDI & layout check",
                                check["introduced_total"],
                                check["resolved_total"],
                                if partial { "Partial" } else { "Complete" }
                            ),
                        );
                        for (caption, key) in
                            [("New", "introduced_codes"), ("Resolved", "resolved_codes")]
                        {
                            let names = check[key]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(|v| v.as_str())
                                .collect::<Vec<_>>();
                            if !names.is_empty() {
                                ui.small(format!("{caption} · {}", names.join(", ")));
                            }
                        }
                        if partial {
                            ui.label("Some bars or events were skipped. Check shorter windows before deciding.");
                        }
                    }
                    if !overrides.is_empty() {
                        let key = ui.scope_id().with("musical_review");
                        reviewed = ui.data(|d| d.get_temp(key)).unwrap_or(false);
                        crate::theme::checkbox(
 ui,
                            &mut reviewed,
                            format!("I reviewed and accept {}", overrides.join(", ")),
                        );
                        ui.data_mut(|d| d.insert_temp(key, reviewed));
                    }
                    for message in preview.warnings() {
                        ui.colored_label(theme::role::DANGER, message);
                    }
                    ui.add_space(3.0);
                    let height = (ui.ctx().content_rect().height() * 0.44).clamp(96., 380.);
                    egui::Frame::new()
                        .fill(theme::palette::well())
                        .corner_radius(crate::theme::radius::MD)
                        .inner_margin(10)
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            egui::ScrollArea::vertical()
                                .max_height(height)
                                .auto_shrink([false, true])
                                .show(ui, |ui| {
                                    ui.spacing_mut().interact_size.y = 18.;
                                    ui.spacing_mut().item_spacing.y = 3.;
                                    for (index, row) in preview.changes().iter().enumerate() {
                                        if index > 0 && row.clip_id.is_none() {
                                            ui.separator();
                                        }
                                        change_row(ui, row);
                                    }
                                    if !preview.skipped().is_empty() {
                                        ui.add_space(5.);
                                        ui.colored_label(theme::role::SOLO, "Skipped");
                                        for reason in preview.skipped() {
                                            ui.small(reason);
                                        }
                                    } else if preview.changes().is_empty() {
                                        ui.weak("The actions cancel each other out.");
                                    }
                                });
                        });
                    if let Some(reason) = &blocked {
                        ui.colored_label(theme::role::DANGER, format!("Apply blocked · {reason}"));
                    }
                    use super::audition::Verification;
                    match self.verification(preview, current) {
                        Verification::Verified => {
                            ui.colored_label(
                                theme::role::ONLINE,
                                "Verified · other bars unchanged",
                            );
                        }
                        Verification::Unchecked => {
                            ui.weak("Other bars unchecked");
                        }
                        Verification::Checking => {
                            ui.weak("Checking other bars…");
                        }
                        Verification::Required => {
                            ui.weak("Verification required before Apply");
                        }
                        Verification::Blocked { .. } => {
                            ui.weak("Resolve the blocker and verify again.");
                        }
                    }
                });
            });
        let Some(preview) = self
            .coproducer
            .preview
            .as_ref()
            .filter(|p| p.id() == expected)
        else {
            return;
        };
        let id = expected;
        let overrides = preview.required_overrides();
        let blocked = self.preview_blocker(preview);
        let apply_label = if self.coproducer.memory.alternatives().is_empty() {
            if let Some((_, _, name)) = target {
                if clip_only {
                    format!("Apply to {name}")
                } else {
                    "Apply all changes".to_owned()
                }
            } else {
                "Apply".to_owned()
            }
        } else {
            format!("Apply {}", preview.direction())
        };
        let (mut apply, mut discard) = (false, false);
        ui.separator();
        ui.push_id(("decision", &id), |ui| {
            ui.horizontal_wrapped(|ui| {
                let shown = theme::fit_label(
                    ui,
                    &apply_label,
                    theme::typography::body_medium(),
                    (ui.available_width() - 110.).max(72.),
                );
                let button = theme::Button::primary(shown)
                    .accessible_label(&apply_label)
                    .tooltip(format!("{apply_label} · One undo step"));
                apply = ui
                    .add_enabled(blocked.is_none() && reviewed, button)
                    .clicked();
                discard = ui.add(theme::Button::new("Discard")).clicked();
                if blocked.is_none() && ui.available_size_before_wrap().x >= 100. {
                    ui.weak("One undo step");
                }
            });
        });
        if discard {
            let ui_time = self.last_ui_time;
            let _ =
                daw_mcp::tools::discard_preview(&mut DawAppMcpAdapter { app: self, ui_time }, &id);
            self.poll_audition();
            self.coproducer.record_activity("Preview discarded");
        } else if apply {
            if self.coproducer.media_check.is_some() {
                return;
            }
            if let Some(media) = self.coproducer.reviewed_media.get(&id).cloned() {
                self.start_media_check(
                    ui.ctx(),
                    id.clone(),
                    media,
                    audition::media::Request::Desktop(id, overrides),
                );
                return;
            }
            let ui_time = self.last_ui_time;
            let mut adapter = DawAppMcpAdapter { app: self, ui_time };
            if let Err(error) = accept_reviewed_preview(&mut adapter, &id, &overrides) {
                let error = plain_text(&error);
                self.coproducer.record_activity(&error);
                self.set_status(error, true, ui_time);
            } else {
                self.cancel_audition();
            }
        }
    }
}

fn change_row(ui: &mut egui::Ui, row: &PreviewChange) {
    let (action, color) = match row.kind {
        ChangeKind::Add => ("Add", theme::role::ONLINE),
        ChangeKind::Edit => ("Edit", theme::role::accent()),
        ChangeKind::Remove => ("Remove", theme::role::DANGER),
    };
    let target = match (row.track_id, row.clip_id) {
        (_, Some(id)) => Some(("Clip", id)),
        (Some(id), _) => Some(("Track", id)),
        _ => None,
    };
    ui.horizontal_wrapped(|ui| {
        if row.clip_id.is_some() {
            ui.add_space(14.);
        }
        ui.colored_label(color, action);
        ui.label(egui::RichText::new(&row.name).strong());
        if let Some((kind, id)) = target {
            ui.weak(kind).on_hover_text(format!("{kind} #{id}"));
        }
    });
    for detail in &row.details {
        ui.horizontal_wrapped(|ui| {
            ui.add_space(if row.clip_id.is_some() { 28. } else { 14. });
            ui.label(egui::RichText::new(detail).color(theme::palette::text_muted()));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::super::recorded_take_tests::rpc;
    use super::*;

    #[test]
    fn single_preview_offers_both_actions_and_cancellation_keeps_verification_required() {
        let mut app = DawApp::new();
        app.project = Project::from_json(include_str!(
            "../../../../docs/live-views/glass-transit.overdaw.json"
        ))
        .unwrap();
        let before = app.project.clone();
        let ctx = egui::Context::default();
        theme::install(&ctx);
        ctx.enable_accesskit();
        app.coproducer.enabled = true;
        app.coproducer.read_only = false;
        app.coproducer.propose_only = true;
        app.ensure_coproducer_at(&ctx, || None);
        let p=rpc(&mut app,&ctx,"batch",json!({"dry_run":true,"actions":[{"tool":"set_track_mix","args":{"track":103,"pan":0.27}}]})).unwrap();
        let id = &p["preview_id"];
        let controls = |app: &mut DawApp| {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(360., 720.),
                    )),
                    ..Default::default()
                },
                |ui| {
                    egui::CentralPanel::default().show(ui, |ui| app.draw_batch_preview(ui));
                },
            );
            out.textures_delta.clear();
            out.platform_output
                .accesskit_update
                .unwrap()
                .nodes
                .iter()
                .filter_map(|(_, n)| n.label().or(n.value()).map(str::to_owned))
                .collect::<Vec<_>>()
        };
        controls(&mut app);
        let names = controls(&mut app);
        assert!(names.iter().any(|n| n == "Quick listen"), "{names:?}");
        assert!(names.iter().any(|n| n == "Verify other bars"));
        let prepare = json!({"action":"prepare","preview_id":id,"compare_all":true,"start":{"bar":2},"bars":1});
        app.audition_with(&ctx, &prepare, |_, _| Err("Stopped".into()))
            .unwrap();
        app.cancel_audition();
        let status = rpc(&mut app, &ctx, "get_preview_status", json!({})).unwrap();
        assert_eq!(status["previews"][0]["verification"]["state"], "required");
        let names = controls(&mut app);
        assert!(!names.iter().any(|n| n == "Quick listen"));
        assert!(names.iter().any(|n| n == "Verify other bars"));
        assert!(app.check_direction(id.as_str().unwrap()).is_err());
        assert_eq!(app.project, before);
        assert_eq!(app.edits.undo_len(), 0);
    }
}
