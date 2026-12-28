//! Local, selection-driven suggestions. Only an explicit preview request crosses
//! into the normal batch/review path, after the editor commits this frame.
use super::*;
use daw_core::{Clip, MidiNote, Track};
use daw_mcp::tools::{call_tool, discard_preview};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Focus {
    document: u64,
    revision: u64,
    track: Option<u64>,
    clip: Option<SelectedClip>,
}

#[derive(Clone, PartialEq)]
struct Idea {
    title: &'static str,
    reason: String,
    change: String,
    action: Value,
}

struct Passage {
    name: String,
    accent: egui::Color32,
    location: String,
    detail: String,
    start: u64,
    bars: u64,
    ideas: Vec<Idea>,
}

#[derive(Default)]
pub(super) struct Sidebar {
    cached: Option<(Focus, Result<Passage, &'static str>)>,
    hidden: Vec<usize>,
    request: Option<(Focus, usize)>,
    error: Option<String>,
}

fn analyze(project: &Project, focus: Focus) -> Result<Passage, &'static str> {
    let select = "Select a MIDI or audio clip in the arrangement to see ideas.";
    let track = project.track(focus.track.ok_or(select)?).ok_or(select)?;
    if track.is_frozen()
        || track.muted
        || (project.tracks.iter().any(|t| t.solo) && !Track::solo_audible(track, &project.tracks))
    {
        return Err("Select an audible, unfrozen track to compare changes.");
    }
    let selected = focus.clip.ok_or(select)?;
    let (name, color, start, length) = match selected {
        SelectedClip::Midi(id) => {
            let c = project.clip(track.id, id).ok_or(select)?;
            if c.muted
                || c.looped
                || c.pattern.is_some()
                || !c.takes.is_empty()
                || c.offset_ticks != 0
                || !c.trimmed_notes.is_empty()
            {
                return Err(
                    "Choose unmuted MIDI without loops, step patterns, trimmed starts or alternate takes.",
                );
            }
            (&c.name, c.color, c.start_tick, c.length_ticks)
        }
        SelectedClip::Audio(id) => {
            let c = project.audio_clip(track.id, id).ok_or(select)?;
            if track.edit_group != 0 || c.muted || c.looped || !c.takes.is_empty() {
                return Err("Choose unmuted audio without edit groups, loops or alternate takes.");
            }
            (&c.name, c.color, c.start_tick, c.length_ticks)
        }
    };
    let meter = project.signature_map();
    let end = start.saturating_add(length);
    let last = meter.bar_index(end.saturating_sub(1));
    let first = last.saturating_sub(1).max(meter.bar_index(start));
    let from = meter.bar_tick(first);
    let bar_label = if first == last {
        format!("Bar {}", last + 1)
    } else {
        format!("Bars {}–{}", first + 1, last + 1)
    };
    let marker = |at| project.markers.iter().rev().find(|m| m.tick <= at);
    let next = marker(end)
        .filter(|m| m.tick == end)
        .map(|m| m.name.as_str());
    let location = match marker(end.saturating_sub(1)) {
        Some(m) if m.tick > from.max(start) => format!("{bar_label} · ends in {}", m.name),
        Some(m) => format!("{bar_label} · {}", m.name),
        None => bar_label,
    };
    let mut passage = Passage {
        name: name.clone(),
        accent: crate::clip_accent_color(track, color),
        location,
        detail: track.name.clone(),
        start: from,
        bars: last - first + 1,
        ideas: Vec::new(),
    };
    match selected {
        SelectedClip::Midi(id) => {
            let c = project.clip(track.id, id).ok_or(select)?;
            midi_ideas(&mut passage, track.id, c, &meter, next)?;
        }
        SelectedClip::Audio(id) => {
            let c = project.audio_clip(track.id, id).ok_or(select)?;
            passage.detail.push_str(" · Audio");
            let available = length
                .saturating_sub(c.fade_in_ticks)
                .min(end.saturating_sub(from));
            if c.fade_out_ticks == 0 && available >= 8 {
                let ticks =
                    (available / 4).min(meter.at(end.saturating_sub(1)).ticks_per_beat() / 2);
                passage.ideas.push(Idea {
                    title: "Soften the cut",
                    reason: match next {
                        Some(section) => format!("The clip ends at {section} with no fade. Try easing the tail into the change."),
                        None => "The clip has no fade out. Try a gentler release at the cut.".into(),
                    },
                    change: format!("Fade out · {ticks} ticks"),
                    action: json!({"tool":"edit_audio_clips","args":{"track":track.id,"clip_id":id,"operation":"fade","fade_out":{"ticks":ticks}}}),
                });
            }
        }
    }
    Ok(passage)
}

fn midi_ideas(
    p: &mut Passage,
    track: u64,
    clip: &Clip,
    meter: &daw_core::SignatureMap,
    next: Option<&str>,
) -> Result<(), &'static str> {
    // Bound the work even for dense imported files. Notes need not be sorted.
    if clip.notes.len() > 16384 {
        return Err("Select a shorter MIDI clip to get ideas.");
    }
    let local_start = p.start.saturating_sub(clip.start_tick);
    let mut notes: Vec<_> = clip
        .notes
        .iter()
        .filter(|n| n.start_tick >= local_start && n.start_tick < clip.length_ticks)
        .collect();
    notes.sort_unstable_by_key(|n| (n.start_tick, n.id));
    let Some(&last) = notes.last() else {
        return Err("No MIDI notes start in the closing bars. Select another clip.");
    };
    let low = notes.iter().map(|n| n.velocity).min().unwrap();
    let high = notes.iter().map(|n| n.velocity).max().unwrap();
    let count = notes.len();
    let unit = if count == 1 { "note" } else { "notes" };
    let range = if low == high {
        low.to_string()
    } else {
        format!("{low}–{high}")
    };
    p.detail
        .push_str(&format!(" · {count} {unit} · velocity {range}"));
    let action = |n: &MidiNote, key: &str, value: i64| {
        json!({"tool":"edit_midi_notes","args":{
            "track":track, "clip":clip.id, "note_ids":[n.id], (key):value
        }})
    };
    let tick = |n: &MidiNote| clip.start_tick.saturating_add(n.start_tick);
    let editable = |n: &MidiNote| n.end_tick() <= clip.length_ticks;
    let first = notes[0];
    if notes.len() >= 2
        && low == high
        && high <= 115
        && editable(first)
        && tick(first) == meter.bar_tick(meter.bar_index(tick(first)))
        && notes[1].start_tick != first.start_tick
    {
        p.ideas.push(Idea {
            title: "Accent the downbeat",
            reason: format!(
                "All {} notes have the same velocity. Give the first beat a little more weight.",
                notes.len()
            ),
            change: format!("First note velocity · {high} → {}", high + 12),
            action: action(first, "velocity", i64::from(high) + 12),
        });
    }
    let beat = meter.at(tick(last)).ticks_per_beat();
    if let Some(previous) = notes.iter().rev().nth(1)
        && previous.start_tick < last.start_tick
        && editable(last)
    {
        if let Some(section) = next
            && clip.length_ticks - last.start_tick <= beat * 2
            && last.velocity <= 115
            && last.velocity < high
        {
            p.ideas.push(Idea {
                title: "Lift the pickup",
                reason: format!("The last note has lower velocity than the peak of {high}. Give it a push into {section}."),
                change: format!("Last note velocity · {} → {}",last.velocity, last.velocity + 12),
                action: action(last, "velocity", i64::from(last.velocity) + 12),
            });
        }
        let ahead = beat / 2;
        if tick(last) == meter.beat_tick(meter.beat_index(tick(last)))
            && last.start_tick >= ahead
            && clip.control_events.is_empty()
            && notes.len() <= 256
            && clip.notes.iter().all(|n| {
                n.id == last.id
                    || n.start_tick >= clip.length_ticks
                    || n.end_tick() <= last.start_tick - ahead
            })
        {
            p.ideas.push(Idea {
                title: "Anticipate the final note",
                reason: "The last note lands on a beat with space before it. Move it half a beat earlier for a syncopated finish.".into(),
                change: format!("Last note · −{ahead} ticks"),
                action: action(last, "start_delta_ticks", -(ahead as i64)),
            });
        }
    }
    if let Some(pair) = notes.windows(2).find(|w| {
        w[0].pitch == w[1].pitch
            && w[0].channel == w[1].channel
            && w[0].end_tick() == w[1].start_tick
            && w[0].duration_ticks >= 8
            && editable(w[0])
    }) {
        let note = pair[0];
        let gap = (note.duration_ticks / 4).min(meter.at(tick(note)).ticks_per_beat() / 8);
        p.ideas.push(Idea {
            title: "Separate repeated notes",
            reason: format!("Two notes at MIDI pitch {} touch. Shorten the first to give the next attack some space.",note.pitch),
            change: format!("New gap · {gap} ticks"),
            action: action(note, "duration_ticks", (note.duration_ticks - gap) as i64),
        });
    }
    // When there's no stronger recommendation, bring out the pulse by
    // contrasting a weak offbeat against the beat immediately following it.
    if p.ideas.is_empty()
        && let Some(pair) = notes.windows(2).find(|w| {
            let on = tick(w[1]);
            let off = tick(w[0]);
            let half = meter.at(on).ticks_per_beat() / 2;
            editable(w[0])
                && w[0].velocity >= 32
                && w[0].velocity < w[1].velocity
                && meter.beat_tick(meter.beat_index(on)) == on
                && off < on
                && on - off <= half
                && meter.beat_tick(meter.beat_index(off)) != off
        })
    {
        let v = pair[0].velocity;
        p.ideas.push(Idea {
            title: "Soften the offbeat",
            reason: "A softer note leads into a stronger beat. Pull it back to make the pulse stand out.".into(),
            change: format!("Offbeat velocity · {v} → {}", v - 12),
            action: action(pair[0],"velocity",i64::from(v)-12),
        });
    }
    Ok(())
}

impl DawApp {
    fn idea_focus(&self) -> Focus {
        Focus {
            document: self.doc.generation,
            revision: self.edits.history().revision(),
            track: self.selected_track_id,
            clip: self.selected_clip,
        }
    }

    pub(super) fn idea_guard(&self) -> Result<(), String> {
        self.coproducer_mutation_guard()?;
        if self.transport.playing_target(&self.project.transport) {
            return Err("Pause playback to preview an idea.".into());
        }
        if self.coproducer.preview.is_some()
            || self.coproducer.media_check.is_some()
            || self.coproducer.samples.is_some()
            || self.coproducer.trial.is_some()
        {
            return Err("Finish the current review before previewing another idea.".into());
        }
        Ok(())
    }

    pub(crate) fn draw_clip_ideas(&mut self, ui: &mut egui::Ui) {
        if !self.coproducer.ideas_open {
            return;
        }
        let focus = self.idea_focus();
        let blocked = self.idea_guard().err();
        let pending = self.coproducer.preview.is_some();
        let sidebar = &mut self.coproducer.ideas;
        if sidebar.cached.as_ref().map(|c| c.0) != Some(focus) {
            *sidebar = Sidebar {
                cached: Some((focus, analyze(&self.project, focus))),
                ..Default::default()
            };
        }
        let mut open = true;
        let mut review = false;
        let mut content = |ui: &mut egui::Ui| {
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.add_space(6.);
                    ui.horizontal(|ui| {
                        ui.label(theme::micro_heading("Co-Producer").color(theme::role::ACCENT));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            review = ui
                                .add(
                                    theme::Button::new(if pending {
                                        "Review edit"
                                    } else {
                                        "Controls"
                                    })
                                    .small(),
                                )
                                .clicked();
                        });
                    });
                    ui.add_space(8.);
                    ui.horizontal(|ui| {
                        ui.selectable_value(&mut self.coproducer.arrangement_open, false, "Clip");
                        ui.selectable_value(
                            &mut self.coproducer.arrangement_open,
                            true,
                            "Arrangement",
                        );
                    });
                    ui.add_space(8.);
                    if self.coproducer.arrangement_open {
                        self.coproducer.arrangement.draw(
                            ui,
                            &self.project,
                            (focus.document, focus.revision),
                            blocked.as_deref(),
                        );
                    } else {
                        sidebar.draw(ui, blocked.as_deref());
                    }
                    ui.add_space(10.);
                    ui.separator();
                    ui.weak("Ideas are generated locally. Only Apply changes the song.");
                });
        };
        // Keep the arrangement usable on narrow screens or with the library open.
        let available = ui.available_width();
        if available >= 680. {
            egui::Panel::right("coproducer_ideas")
                .default_size(300.)
                .min_size(246.)
                .max_size(380_f32.min(available - 420.))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(theme::heading("Production ideas"));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add(
                                    theme::Button::new("×")
                                        .small()
                                        .kind(theme::Kind::Ghost)
                                        .tooltip("Close production ideas"),
                                )
                                .clicked()
                            {
                                open = false;
                            }
                        });
                    });
                    content(ui);
                });
        } else if !self.coproducer.panel_open {
            egui::Window::new("Production ideas")
                .open(&mut open)
                .default_width(280.)
                .default_pos(egui::pos2(
                    (ui.ctx().content_rect().right() - 300.).max(8.),
                    100.,
                ))
                .default_height(470.)
                .show(ui.ctx(), content);
        }
        self.coproducer.ideas_open = open;
        self.coproducer.panel_open |= review;
    }

    pub(crate) fn preview_requested_idea(&mut self, ctx: &egui::Context) {
        self.preview_requested_arrangement(ctx);
        if let Some((focus, index)) = self.coproducer.ideas.request.take() {
            self.coproducer.ideas.error =
                self.stage_idea(ctx, focus, index, audition::offline).err();
        }
    }

    fn stage_idea(
        &mut self,
        ctx: &egui::Context,
        focus: Focus,
        index: usize,
        render: audition::Renderer,
    ) -> Result<(), String> {
        self.idea_guard()?;
        let stale = "The selection changed. Choose an idea again.";
        if self.idea_focus() != focus {
            return Err(stale.into());
        }
        let fresh = analyze(&self.project, focus)?;
        let Some((key, Ok(shown))) = &self.coproducer.ideas.cached else {
            return Err(stale.into());
        };
        let idea = fresh.ideas.get(index).ok_or(stale)?;
        if *key != focus
            || shown.ideas.get(index) != Some(idea)
            || shown.start != fresh.start
            || shown.bars != fresh.bars
        {
            self.coproducer.ideas.cached = None;
            return Err(stale.into());
        }
        let description = format!(
            "{} · {}. {} {}",
            fresh.name, fresh.location, idea.reason, idea.change
        );
        let args = json!({
            "label":idea.title, "description":description,
            "dry_run":true, "keep_previous":true, "actions":[idea.action]
        });
        let ui_time = self.last_ui_time;
        let result = call_tool(&mut DawAppMcpAdapter { app: self, ui_time }, "batch", &args)?;
        let id = result["preview_id"]
            .as_str()
            .ok_or("No preview was staged.")?;
        let listen = json!({"action":"prepare","preview_id":id,"matched":true,"start":{"ticks":fresh.start},"bars":fresh.bars});
        if let Err(error) = self.audition_with(ctx, &listen, render) {
            let _ = discard_preview(&mut DawAppMcpAdapter { app: self, ui_time }, id);
            return Err(error);
        }
        self.coproducer.panel_open = true;
        Ok(())
    }
}

impl Sidebar {
    fn draw(&mut self, ui: &mut egui::Ui, blocked: Option<&str>) {
        let Some((focus, result)) = &self.cached else {
            return;
        };
        let passage = match result {
            Ok(p) => p,
            Err(message) => {
                ui.label(*message);
                return;
            }
        };
        ui.label(theme::micro_heading(&passage.location));
        ui.label(
            egui::RichText::new(&passage.name)
                .size(20.)
                .strong()
                .color(passage.accent),
        );
        ui.label(egui::RichText::new(&passage.detail).color(theme::palette::TEXT_MUTED));
        ui.add_space(12.);
        if let Some(msg) = blocked {
            ui.label(msg);
        }
        if let Some(error) = &self.error {
            ui.colored_label(theme::role::DANGER, error);
        }
        if passage.ideas.is_empty() {
            ui.weak("No suggestions for this passage. Try a different clip.");
        }
        for (index, idea) in passage.ideas.iter().enumerate() {
            if self.hidden.contains(&index) {
                continue;
            }
            ui.push_id((focus, index), |ui| {
                egui::Frame::new()
                    .fill(theme::palette::CARD)
                    .corner_radius(9)
                    .inner_margin(12)
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.label(theme::heading(idea.title));
                        ui.add_space(4.);
                        ui.label(&idea.reason);
                        ui.add_space(5.);
                        ui.colored_label(theme::role::ACCENT, &idea.change);
                        ui.add_space(8.);
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(
                                    blocked.is_none(),
                                    theme::Button::primary("Preview")
                                        .tooltip("Prepare a matched comparison with the original"),
                                )
                                .clicked()
                            {
                                self.request = Some((*focus, index));
                            }
                            if ui
                                .add(theme::Button::new("Dismiss").kind(theme::Kind::Ghost))
                                .clicked()
                            {
                                self.hidden.push(index);
                            }
                        });
                    });
            });
            ui.add_space(8.);
        }
        if !self.hidden.is_empty() && ui.button("Restore dismissed ideas").clicked() {
            self.hidden.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daw_mcp::tools::accept_preview;

    fn fixture() -> (DawApp, egui::Context) {
        let mut app = DawApp::new();
        app.project = Project::from_json(include_str!(
            "../../../../docs/live-views/glass-transit.overdaw.json"
        ))
        .unwrap();
        app.selected_track_id = Some(43);
        app.selected_clip = Some(SelectedClip::Midi(44));
        let ctx = egui::Context::default();
        theme::install(&ctx);
        ctx.enable_accesskit();
        app.coproducer.enabled = false;
        app.coproducer.read_only = false;
        app.coproducer.propose_only = true;
        app.coproducer.ideas_open = true;
        app.poll_coproducer(&ctx, 0.);
        (app, ctx)
    }

    fn draw(app: &mut DawApp, ctx: &egui::Context, width: f32) -> Vec<String> {
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 720.),
                )),
                ..Default::default()
            },
            |ui| app.draw_clip_ideas(ui),
        );
        out.textures_delta.clear();
        out.platform_output
            .accesskit_update
            .unwrap()
            .nodes
            .iter()
            .filter_map(|(_, n)| n.label().or(n.value()).map(str::to_owned))
            .collect()
    }

    #[test]
    fn follows_selection_and_dismissal_without_staging_on_wide_or_small_layouts() {
        for width in [1120., 360.] {
            let (mut app, ctx) = fixture();
            let before = app.project.clone();
            draw(&mut app, &ctx, width);
            let names = draw(&mut app, &ctx, width);
            assert!(names.iter().any(|s| s == "Lift the pickup"), "{names:?}");
            app.coproducer.ideas.hidden.push(0);
            let names = draw(&mut app, &ctx, width);
            assert!(!names.iter().any(|s| s == "Lift the pickup"));
            app.selected_clip = Some(SelectedClip::Midi(48));
            let names = draw(&mut app, &ctx, width);
            assert!(names.iter().any(|s| s == "Kick · Climb"), "{names:?}");
            assert!(app.coproducer.ideas.hidden.is_empty());
            assert!(app.coproducer.preview.is_none());
            assert_eq!(app.project, before);
        }
    }

    #[test]
    fn section_pickup_renders_selected_bar_and_applies_as_one_undo() {
        let (mut app, ctx) = fixture();
        let before = app.project.clone();
        draw(&mut app, &ctx, 1120.);
        let focus = app.idea_focus();
        let render: audition::Renderer =
            |job, _| daw_mcp::analysis::bounce_and_analyze_project(&job.project, None, &job.args);
        app.stage_idea(&ctx, focus, 0, render).unwrap();
        assert!(app.coproducer.panel_open && !app.coproducer.is_running());
        let preview = app.coproducer.preview.as_ref().unwrap();
        assert!(preview.description().contains("Climb"));
        let id = preview.id().to_owned();
        let mut expected = before.clone();
        expected.clip_mut(43, 44).unwrap().notes[2].velocity = 84;
        assert_eq!(preview.projects().1, &expected);
        for verify in [false, true] {
            if verify {
                app.audition_with(
                    &ctx,
                    &json!({"action":"prepare","preview_id":id,
                    "compare_all":true,"start":{"ticks":0},"bars":1}),
                    render,
                )
                .unwrap();
            }
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(45);
            loop {
                let status = app
                    .audition(&ctx, &json!({"action":"status","preview_id":id}))
                    .unwrap();
                if status["status"] != "rendering" {
                    assert_eq!(status["status"], "ready", "{status}");
                    assert_eq!(status["range"], json!([0, 3840]));
                    assert_eq!(status["comparison"]["original_silent"], false);
                    assert_eq!(
                        status["comparison"]["directions"][0]["outside_range_checked"],
                        verify
                    );
                    break;
                }
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert_eq!(app.project, before);
        }
        assert_eq!(app.verification_status(&id).unwrap()["state"], "verified");
        let mut host = DawAppMcpAdapter {
            app: &mut app,
            ui_time: 0.,
        };
        accept_preview(&mut host, &id).unwrap();
        assert_eq!(host.app.project, expected);
        assert_eq!(host.app.edits.undo_len(), 1);
        host.undo().unwrap();
        assert_eq!(app.project, before);
    }

    #[test]
    fn guards_against_retargeting_read_only_and_overwriting_other_previews() {
        let (mut app, ctx) = fixture();
        let focus = app.idea_focus();
        let before = app.project.clone();
        draw(&mut app, &ctx, 1120.);
        let render: audition::Renderer = |_, _| Err("Cancelled".into());
        app.coproducer.read_only = true;
        assert!(app.stage_idea(&ctx, focus, 0, render).is_err());
        app.coproducer.read_only = false;
        app.selected_clip = Some(SelectedClip::Midi(48));
        assert!(app.stage_idea(&ctx, focus, 0, render).is_err());
        app.selected_clip = focus.clip;
        assert!(app.coproducer.preview.is_none());
        app.stage_idea(&ctx, focus, 1, render).unwrap();
        let preview = app.coproducer.preview.as_ref().unwrap();
        let id = preview.id().to_owned();
        let mut expected = before.clone();
        expected.clip_mut(43, 44).unwrap().notes[2].start_tick = 2400;
        assert_eq!(preview.projects().1, &expected);
        assert!(app.stage_idea(&ctx, focus, 0, render).is_err());
        assert_eq!(app.coproducer.preview.as_ref().unwrap().id(), id);
        assert_eq!(app.project, before);
    }

    #[test]
    fn audio_fade_preserves_the_attack_and_skips_grouped_or_already_faded_clips() {
        let (mut app, ctx) = fixture();
        let id = app
            .project
            .add_audio_clip(43, "Tail", "tail.wav", 0, 3840)
            .unwrap();
        app.project.audio_clip_mut(43, id).unwrap().fade_in_ticks = 96;
        app.selected_clip = Some(SelectedClip::Audio(id));
        let focus = app.idea_focus();
        let before = app.project.clone();
        draw(&mut app, &ctx, 1120.);
        app.stage_idea(&ctx, focus, 0, |_, _| Err("Cancelled".into()))
            .unwrap();
        let mut expected = before.clone();
        expected.audio_clip_mut(43, id).unwrap().fade_out_ticks = 480;
        assert_eq!(
            app.coproducer.preview.as_ref().unwrap().projects().1,
            &expected
        );
        assert_eq!(app.project, before);
        assert!(analyze(&expected, focus).unwrap().ideas.is_empty());
        app.project.track_mut(43).unwrap().edit_group = 1;
        assert!(analyze(&app.project, focus).is_err());
    }

    #[test]
    fn offbeat_contrast_uses_the_softer_note_before_the_beat() {
        let (mut app, _) = fixture();
        app.selected_track_id = Some(62);
        app.selected_clip = Some(SelectedClip::Midi(70));
        let p = analyze(&app.project, app.idea_focus()).unwrap();
        assert_eq!(p.ideas.len(), 1);
        assert_eq!(p.ideas[0].title, "Soften the offbeat");
        assert_eq!(p.ideas[0].action["args"]["velocity"], 60);
        assert_eq!(p.ideas[0].action["args"]["note_ids"], json!([71]));
    }

    #[test]
    fn closing_bars_follow_meter_and_skip_loops() {
        let (mut app, _) = fixture();
        app.project.transport.time_signature.numerator = 3;
        let id = app.project.add_clip(43, "Long", 11520, 8640).unwrap();
        app.project.add_note(43, id, 64, 105, 0, 480).unwrap();
        let downbeat = app.project.add_note(43, id, 64, 84, 2880, 960).unwrap();
        app.project.add_note(43, id, 64, 84, 3840, 960).unwrap();
        app.selected_clip = Some(SelectedClip::Midi(id));
        let focus = app.idea_focus();
        let p = analyze(&app.project, focus).unwrap();
        assert_eq!((p.start, p.bars), (14400, 2));
        assert_eq!(p.ideas.len(), 2);
        assert_eq!(p.ideas[0].action["args"]["note_ids"], json!([downbeat]));
        assert_eq!(p.ideas[0].action["args"]["velocity"], 96);
        assert_eq!(p.ideas[1].action["args"]["duration_ticks"], 840);
        app.project.clip_mut(43, id).unwrap().looped = true;
        assert!(analyze(&app.project, focus).is_err());
    }
}
