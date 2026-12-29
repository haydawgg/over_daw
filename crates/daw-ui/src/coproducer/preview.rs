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
        let key = match (self.selected_track_id, self.selected_clip) {
            (Some(t), Some(crate::SelectedClip::Midi(c))) => Some((t, c)),
            _ => None,
        };
        if review.id == preview.id() && review.clip == key {
            return;
        }
        self.timeline.review_clips = preview
            .changes()
            .iter()
            .filter_map(|r| r.track_id.zip(r.clip_id))
            .collect();
        *review = crate::piano_roll::NoteReview {
            id: preview.id().to_owned(),
            clip: key,
            ..Default::default()
        };
        let Some((track, clip)) = key.filter(|key| self.timeline.review_clips.contains(key)) else {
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
        let Some(expected) = self.coproducer.preview.as_ref().map(|p| p.id().to_owned()) else {
            return;
        };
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
            if let (Some(key), Some(tick)) = (marks.clip, first)
                && ui.small_button("Show first note change").clicked()
            {
                self.reveal_timeline();
                self.bottom_tab = crate::BottomTab::PianoRoll;
                self.piano_roll.reveal = Some((key, tick));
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
                self.draw_endings(ui);
                self.draw_audition(ui);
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
                    ui.label(theme::micro_heading("Pending edit"));
                    ui.label(theme::heading(
                        preview.label().trim_start_matches("Co-Producer: "),
                    ));
                    if !preview.description().is_empty() {
                        ui.label(preview.description());
                    }
                    if let Some(check) = preview.beat_check() {
                        let partial = check["coverage"] == "partial";
                        ui.label(theme::micro_heading("Musical advisories"));
                        ui.colored_label(
                            if partial {
                                theme::role::SOLO
                            } else {
                                theme::role::ACCENT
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
                        ui.checkbox(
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
                        .fill(theme::palette::WELL)
                        .corner_radius(8)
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
            "Apply".to_string()
        } else {
            format!("Apply {}", preview.direction())
        };
        let (mut apply, mut discard) = (false, false);
        ui.separator();
        ui.push_id(("decision", &id), |ui| {
            ui.horizontal_wrapped(|ui| {
                apply = ui
                    .add_enabled(
                        blocked.is_none() && reviewed,
                        theme::Button::primary(apply_label),
                    )
                    .clicked();
                discard = ui.add(theme::Button::new("Discard")).clicked();
                if blocked.is_none() {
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
        ChangeKind::Edit => ("Edit", theme::role::ACCENT),
        ChangeKind::Remove => ("Remove", theme::role::DANGER),
    };
    let target = match (row.track_id, row.clip_id) {
        (_, Some(id)) => format!("Clip #{id}"),
        (Some(id), _) => format!("Track #{id}"),
        _ => String::new(),
    };
    ui.horizontal_wrapped(|ui| {
        if row.clip_id.is_some() {
            ui.add_space(14.);
        }
        ui.colored_label(color, action);
        ui.label(egui::RichText::new(&row.name).strong());
        ui.weak(target);
    });
    for detail in &row.details {
        ui.horizontal_wrapped(|ui| {
            ui.add_space(if row.clip_id.is_some() { 28. } else { 14. });
            ui.label(egui::RichText::new(detail).color(theme::palette::TEXT_MUTED));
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
